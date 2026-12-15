//! A git repository's first-parent history, turned into the change sets that a replay reviews.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use anyhow::{Context, Result, anyhow, bail};
use tempfile::TempDir;

use crate::watcher::{Change, Filter, HiddenPaths, NoiseRules};

/// What git reads as an empty file.
#[cfg(windows)]
const NULL_DEVICE: &str = "NUL";
#[cfg(not(windows))]
const NULL_DEVICE: &str = "/dev/null";

/// What git reads besides the repository. A user's configuration and attributes files can change
/// how git checks files out, such as to CRLF line ends, and what it reports, so that two machines
/// would replay one repository differently. `XDG_CONFIG_HOME` is where git looks for the user's
/// attributes file, which `GIT_CONFIG_GLOBAL` does not cover.
const FIXED_ENVIRONMENT: [(&str, &str); 6] = [
    ("GIT_CONFIG_NOSYSTEM", "1"),
    ("GIT_CONFIG_GLOBAL", NULL_DEVICE),
    ("GIT_ATTR_NOSYSTEM", "1"),
    ("XDG_CONFIG_HOME", NULL_DEVICE),
    ("GIT_TERMINAL_PROMPT", "0"),
    ("LC_ALL", "C"),
];

/// What a git process that runs fair-witness, such as a hook, sets to point its children at its own
/// repository, index or configuration, which a replay must not touch or read.
const INHERITED_ENVIRONMENT: [&str; 9] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_COMMON_DIR",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_NAMESPACE",
    "GIT_CONFIG_PARAMETERS",
    "GIT_CONFIG_COUNT",
];

/// The mode that git lists for a submodule, which is a commit and no file of the folder.
const SUBMODULE: &str = "160000";
/// The mode that git lists for a side of a change that has no path, such as the old side of a
/// creation.
const ABSENT: &str = "000000";

/// The commits that `git rev-list --first-parent from..to` lists, which is every commit on the
/// first-parent line after `from` up to and including `to`.
#[derive(Debug, Clone, Default)]
pub struct Range {
    /// Where the replay starts, after this commit, or at the first commit of the history without
    /// one.
    pub from: Option<String>,
    /// Where the replay ends, at this commit, or at `HEAD` without one.
    pub to: Option<String>,
}

/// A git repository's first-parent history, cloned into a temporary folder of its own, with a
/// folder that the commits are checked out in and the rules for which of their paths a review may
/// see.
pub(crate) struct History {
    /// Removes the folder that holds `git` and `work` when the history is dropped.
    _temp: TempDir,
    /// The bare clone.
    git: PathBuf,
    /// Where a commit is checked out. It has no `.git`, so a model that reads it cannot read the
    /// history or the commits to come.
    work: PathBuf,
    /// The rules that `run` applies to a project without a `.fair-witness/ignore`, and the paths
    /// that the replay hides. A commit's own ignore file is not read, so that no commit can
    /// change which of its paths a review may read.
    filter: Filter,
    /// What `open` was given as fair-witness shows it, which is without the user info of a URL.
    source: String,
    /// Oldest first.
    commits: Vec<Commit>,
}

struct Commit {
    id: String,
    /// The first parent, which the changes are measured against, so that a merge shows what it
    /// brought in. A root commit has none.
    parent: Option<String>,
}

/// What a commit changed that a review may see, in the folder that holds the commit.
pub(crate) struct CommitChanges {
    pub(crate) commit: String,
    pub(crate) changes: Vec<Change>,
    /// The paths of the commit's changes that the replay hides, in git's order, which a review
    /// never sees.
    pub(crate) hidden: Vec<PathBuf>,
}

impl History {
    /// Blocks while git clones `source`, a path or URL that `git clone` takes, and lists the
    /// commits in `range`, whose reviews never see the paths in `hidden`.
    pub(crate) fn open(source: &str, range: &Range, hidden: HiddenPaths) -> Result<Self> {
        let temp = tempfile::tempdir().context("could not make a folder for the history")?;
        let work = temp.path().join("work");
        std::fs::create_dir(&work).context("could not make a folder for the history")?;
        let filter = Filter::with(&work, NoiseRules::built_in()).hiding(hidden);
        let clone = temp.path().join("git");
        let shown = shown(source);
        let mut command = git();
        command
            .args(["clone", "--bare", "--quiet", "--"])
            .arg(source)
            .arg(&clone);
        run(&format!("clone {shown}"), command)?;

        let to = commit_of(&clone, &shown, range.to.as_deref().unwrap_or("HEAD"))?;
        let from = range
            .from
            .as_deref()
            .map(|from| commit_of(&clone, &shown, from))
            .transpose()?;
        let mut list = git_in(&clone);
        list.args(["rev-list", "--first-parent", "--reverse", "--parents"])
            .arg(&to);
        if let Some(from) = from {
            list.arg(format!("^{from}"));
        }
        let listed = run(&format!("list the commits of {shown}"), list)?;
        let commits = parse_commits(&listed)?;
        Ok(Self {
            _temp: temp,
            git: clone,
            work,
            filter,
            source: shown,
            commits,
        })
    }

    /// The source that was opened, as fair-witness shows it.
    pub(crate) fn source(&self) -> &str {
        &self.source
    }

    /// The folder that each commit is checked out in, which is the project folder of its review.
    pub(crate) fn root(&self) -> &Path {
        &self.work
    }

    pub(crate) fn commit_count(&self) -> usize {
        self.commits.len()
    }

    /// The rules for which paths of `root` a review may see.
    pub(crate) fn filter(&self) -> &Filter {
        &self.filter
    }

    /// Makes `root` hold commit number `at`, which is counted from 0 in the order of the history,
    /// and nothing else that git put there before, and lists the changes of the commit against its
    /// first parent, or against nothing for a root commit, in git's order and without what the
    /// filter skips.
    pub(crate) fn check_out(&self, at: usize) -> Result<CommitChanges> {
        let commit = &self.commits[at];
        // The folder holds the commit before this one, which is its first parent, except at the
        // start of a range that begins inside the history.
        if at == 0
            && let Some(parent) = &commit.parent
        {
            self.git_checkout(parent)?;
        }
        let changes = self.changes(commit)?;
        let hidden = changes
            .iter()
            .flat_map(|change| match change {
                Change::Renamed { from, to } => vec![from, to],
                Change::Created(path) | Change::Changed(path) | Change::Deleted(path) => {
                    vec![path]
                }
            })
            .filter(|path| self.filter.hides_relative(path, false))
            .cloned()
            .collect();
        // What a commit deletes or moves away is judged while the folder still holds it. The
        // filter reads a folder's markers, such as `CACHEDIR.TAG` and `pyvenv.cfg`, from the disk,
        // and the checkout takes them away with the folder, which would make the files of a
        // deleted cache or venv look like research data.
        let leaves_skipped: Vec<bool> = changes
            .iter()
            .map(|change| match change {
                Change::Deleted(path) | Change::Renamed { from: path, .. } => self.skips(path),
                Change::Created(_) | Change::Changed(_) => false,
            })
            .collect();
        self.git_checkout(&commit.id)?;
        let changes = changes
            .into_iter()
            .zip(leaves_skipped)
            .filter_map(|(change, leaves_skipped)| self.visible(change, leaves_skipped))
            .collect();
        Ok(CommitChanges {
            commit: commit.id.clone(),
            changes,
            hidden,
        })
    }

    fn skips(&self, path: &Path) -> bool {
        self.filter.skips_relative(path, false)
    }

    /// The change as a review sees it, which is nothing for a path that the filter skips and a
    /// creation or a deletion for a rename into or out of one. `leaves_skipped` says whether the
    /// path that the change deletes or moves away was skipped before the commit, which is judged
    /// by the folder as it was then, and the path that it creates, changes or moves to is judged
    /// by the folder now.
    fn visible(&self, change: Change, leaves_skipped: bool) -> Option<Change> {
        match change {
            Change::Deleted(_) => (!leaves_skipped).then_some(change),
            Change::Renamed { from, to } => match (leaves_skipped, self.skips(&to)) {
                (false, false) => Some(Change::Renamed { from, to }),
                (true, false) => Some(Change::Created(to)),
                (false, true) => Some(Change::Deleted(from)),
                (true, true) => None,
            },
            Change::Created(_) | Change::Changed(_) => {
                (!self.skips(change.path())).then_some(change)
            }
        }
    }

    fn git_checkout(&self, id: &str) -> Result<()> {
        let mut checkout = git_in(&self.git);
        checkout
            .arg("--work-tree")
            .arg(&self.work)
            .args(["checkout", "--quiet", "--force", "--detach"])
            .arg(id)
            .arg("--");
        run(&format!("check out commit {}", short(id)), checkout)?;
        Ok(())
    }

    fn changes(&self, commit: &Commit) -> Result<Vec<Change>> {
        let mut diff = git_in(&self.git);
        // Pinned, since the renames git finds depend on its limit and its settings.
        diff.args([
            "diff-tree",
            "-r",
            "-z",
            "--raw",
            "--no-commit-id",
            "-M50%",
            "-l1000",
        ]);
        match &commit.parent {
            Some(parent) => diff.arg(parent),
            None => diff.arg("--root"),
        };
        diff.arg(&commit.id);
        let raw = run(
            &format!("list the changes of commit {}", short(&commit.id)),
            diff,
        )?;
        parse_changes(&raw).with_context(|| {
            format!(
                "could not read the changes of commit {} from git",
                short(&commit.id)
            )
        })
    }
}

/// `source` as fair-witness shows it, which for a URL is without its user info, since that can hold
/// a token. A path, and an scp-style `user@host:path`, stay as given. The text is cut and not
/// parsed, since a URL that a parser refuses, such as one with a bad port, would be shown whole.
fn shown(source: &str) -> String {
    let Some((scheme, rest)) = source.split_once("://") else {
        return source.to_string();
    };
    let is_scheme = scheme.starts_with(|c: char| c.is_ascii_alphabetic())
        && scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c));
    let (authority, tail) = rest.split_at(rest.find(['/', '?', '#']).unwrap_or(rest.len()));
    match authority.rsplit_once('@') {
        Some((_, host)) if is_scheme => format!("{scheme}://{host}{tail}"),
        _ => source.to_string(),
    }
}

fn short(id: &str) -> &str {
    id.get(..12).unwrap_or(id)
}

/// A git command that reads nothing from the user's setup and does not ask for an HTTPS login,
/// though ssh can still ask for a passphrase on the terminal.
pub(crate) fn git() -> Command {
    let mut command = Command::new("git");
    for name in INHERITED_ENVIRONMENT {
        command.env_remove(name);
    }
    command
        .envs(FIXED_ENVIRONMENT)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command
}

fn git_in(clone: &Path) -> Command {
    let mut command = git();
    command.arg("--git-dir").arg(clone);
    command
}

/// Runs `command`, which `what` describes, and gives what it wrote to stdout.
fn run(what: &str, mut command: Command) -> Result<Vec<u8>> {
    let output = capture(&mut command)?;
    if output.status.success() {
        return Ok(output.stdout);
    }
    let said = String::from_utf8_lossy(&output.stderr);
    let said = said.trim();
    if said.is_empty() {
        bail!("could not {what}: git exited with {}", output.status);
    }
    bail!("could not {what}: {said}");
}

fn capture(command: &mut Command) -> Result<Output> {
    command.output().map_err(|e| match e.kind() {
        ErrorKind::NotFound => anyhow!(
            "`replay` needs git, which is not installed or not on the PATH; install it and try \
             again"
        ),
        _ => anyhow::Error::new(e).context("could not run git"),
    })
}

/// The full id of the commit that `rev` names in the clone, so that nothing the user typed reaches
/// another git command.
fn commit_of(clone: &Path, source: &str, rev: &str) -> Result<String> {
    let mut resolve = git_in(clone);
    resolve
        .args(["rev-parse", "--verify", "--quiet", "--end-of-options"])
        .arg(format!("{rev}^{{commit}}"));
    let output = capture(&mut resolve)?;
    if !output.status.success() {
        bail!("`{rev}` is not a commit in {source}");
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

/// Reads the lines of `git rev-list --parents`, which hold a commit and then its parents.
fn parse_commits(listed: &[u8]) -> Result<Vec<Commit>> {
    let listed = std::str::from_utf8(listed).context("git listed commits in an unexpected form")?;
    Ok(listed
        .lines()
        .filter_map(|line| {
            let mut ids = line.split_whitespace();
            Some(Commit {
                id: ids.next()?.to_string(),
                parent: ids.next().map(str::to_string),
            })
        })
        .collect())
}

/// Reads the output of `git diff-tree -r -z --raw`, which holds for each file a line
/// `:oldmode newmode oldid newid status`, then the path, and for a rename a second path, each
/// ended by a NUL byte.
fn parse_changes(raw: &[u8]) -> Result<Vec<Change>> {
    let mut changes = Vec::new();
    let mut parts = raw.split(|byte| *byte == 0);
    while let Some(line) = parts.next() {
        if line.is_empty() {
            continue;
        }
        let line = std::str::from_utf8(line).context("a line is not text")?;
        let fields: Vec<&str> = line
            .strip_prefix(':')
            .unwrap_or_default()
            .split(' ')
            .collect();
        let [old_mode, new_mode, _old_id, _new_id, status] = fields[..] else {
            bail!("unexpected line {line:?}");
        };
        let from = path(parts.next().context("a path is missing")?)?;
        let renamed = match status.chars().next() {
            Some('A' | 'M' | 'T' | 'D') => false,
            Some('R') => true,
            _ => bail!("unexpected status {status} for {}", from.display()),
        };
        let to = if renamed {
            path(parts.next().context("a path is missing")?)?
        } else {
            from.clone()
        };
        // A checkout leaves the path of a submodule as an empty folder, so a submodule is no file
        // of the folder. A path that becomes one stops being a file, and one that stops being one
        // starts being a file.
        match (is_file(old_mode), is_file(new_mode)) {
            (false, false) => {}
            (false, true) => changes.push(Change::Created(to)),
            (true, false) => changes.push(Change::Deleted(from)),
            (true, true) if renamed => changes.push(Change::Renamed { from, to }),
            (true, true) => changes.push(Change::Changed(to)),
        }
    }
    Ok(changes)
}

/// Whether a path of this mode is a file, a symlink or the like, as the checkout writes it.
fn is_file(mode: &str) -> bool {
    mode != SUBMODULE && mode != ABSENT
}

#[cfg(unix)]
fn path(bytes: &[u8]) -> Result<PathBuf> {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    Ok(PathBuf::from(OsStr::from_bytes(bytes)))
}

#[cfg(not(unix))]
fn path(bytes: &[u8]) -> Result<PathBuf> {
    Ok(PathBuf::from(
        std::str::from_utf8(bytes).context("a path is not UTF-8")?,
    ))
}

#[cfg(test)]
mod tests;
