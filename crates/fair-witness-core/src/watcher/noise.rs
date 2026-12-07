use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::Read;
use std::path::Path;

use anyhow::{Context, Result};
use ignore::Match;
use ignore::gitignore::{Gitignore, GitignoreBuilder};

use crate::project::{DIR_NAME, IGNORE_FILE};

/// Folders tools fill on their own and files editors, office suites,
/// browsers, sync clients, build tools and file managers leave behind. The
/// project's `.gitignore` is deliberately not read: data kept out of git is
/// often exactly the data the DMP is about.
const BUILT_IN: &[&str] = &[
    // `ReadBoundary` keeps `.git` out of the watcher, but `NoiseRules::is_noise` judges recorded
    // paths without it.
    ".git",
    ".venv/",
    "venv/",
    "__pycache__/",
    "node_modules/",
    ".ipynb_checkpoints/",
    "*.swp",
    "*.swo",
    "*.swx",
    "*~",
    ".#*",
    // Escaped, because a line starting with `#` is a comment.
    r"\#*#",
    ".DS_Store",
    // The locks LibreOffice and Microsoft Office keep next to an open
    // document.
    ".~lock.*#",
    "~$*",
    // Downloads still being written, by browsers and by the ownCloud and
    // Nextcloud clients, which rename each into place once it is complete.
    "*.part",
    "*.crdownload",
    ".*.~*",
    // The journal and logs of the ownCloud and Nextcloud clients, which they
    // rewrite on every sync. The patterns are the ones the clients skip.
    ".sync_*.db*",
    "._sync_*.db*",
    ".csync_journal.db*",
    ".owncloudsync.log*",
    ".nextcloudsync.log*",
    ".nextcloudpermissions.log*",
    // The rest are the patterns that the default exclude lists of at least two families of
    // other tools agree on, without those that could hide research data. Order matters: a
    // `!` line for a folder makes the pattern before it match files only, so that a folder
    // named like the file, such as `model.o/`, stays research data.
    //
    // Compiled programs, libraries and object files, from C, Java, Emacs Lisp, gettext and
    // libtool.
    "*.a",
    "!*.a/",
    "*.class",
    "!*.class/",
    "*.elc",
    "!*.elc/",
    "*.gmo",
    "!*.gmo/",
    "*.la",
    "!*.la/",
    "*.lo",
    "!*.lo/",
    "*.loT",
    "!*.loT/",
    // The saved firmware settings of a VMware virtual machine.
    "*.nvram",
    "!*.nvram/",
    // Object files.
    "*.o",
    "!*.o/",
    // What `patch` and merge tools leave when a change does not apply cleanly.
    "*.orig",
    "!*.orig/",
    "*.rej",
    "!*.rej/",
    // Shared libraries.
    "*.so",
    "!*.so/",
    // Emacs locks are links, never folders.
    "!.#*/",
    // The macOS Finder's metadata, also in lower case and with a suffix that sync clients add.
    ".DS_Store*",
    "!.DS_Store*/",
    ".ds_store",
    "!.ds_store/",
    // Emacs auto-save files are never folders.
    r"!\#*#/",
    // What autoconf, a `configure` script and libtool write while they build.
    "autom4te",
    "!autom4te/",
    "confdefs.h",
    "!confdefs.h/",
    "config.status",
    "!config.status/",
    "confstat",
    "!confstat/",
    "conftest",
    "!conftest/",
    // The folder settings of Windows Explorer.
    "desktop.ini",
    "!desktop.ini/",
    "libtool",
    "!libtool/",
    // The thumbnail cache of Windows Explorer.
    "thumbs.db",
    "!thumbs.db/",
    // Temporary files of Microsoft Office.
    "~*.tmp",
    "!~*.tmp/",
    // Files that Syncthing is still downloading.
    "~syncthing~*",
    "!~syncthing~*/",
    // Compiled Python.
    "*.pyc",
    "*.pyo",
    // Swap files of Kate and of Vim beyond the three above.
    ".*.kate-swp",
    ".*.sw?",
    // The resource forks that macOS writes on drives without its own file system.
    "._*",
    // The folders of Bazaar, Mercurial, Jujutsu and Subversion.
    ".bzr",
    ".hg",
    ".jj/",
    ".svn",
    // Temporary files of LibreOffice and of other office suites.
    ".~*",
    // Syncthing's marker, ignore file and old versions at the top of a synced folder.
    "/.stfolder",
    "/.stignore",
    "/.stversions",
    // The folders of CVS and darcs, the Windows thumbnail cache and compiled Python by their
    // usual capitalisation and form.
    "CVS",
    "Thumbs.db",
    "__pycache__",
    "_darcs",
    // Where crash reporters collect core dumps.
    "core-dumps/",
];

/// A file that makes the folder holding it noise, whatever the folder is called, unless a rule
/// matches the folder.
struct Marker {
    name: &'static str,
    /// Whether the file at this path counts. It must not block, so it opens only a regular file.
    counts: fn(&Path) -> bool,
}

const MARKERS: &[Marker] = &[
    // A cache, as the Cache Directory Tagging Specification
    // (https://bford.info/cachedir/) describes.
    Marker {
        name: "CACHEDIR.TAG",
        counts: is_cache_tag,
    },
    // A Python virtual environment, as PEP 405 describes. `python -m venv`, virtualenv and uv
    // write it, and only a regular file counts, as for a cache tag.
    Marker {
        name: "pyvenv.cfg",
        counts: is_regular_file,
    },
];

/// A tag only counts when it starts with this, so that a file that happens to
/// have the name does not hide a folder.
const CACHE_TAG_SIGNATURE: &[u8] = b"Signature: 8a477f597d28d172789f06886806bc55";

/// Rules in the syntax of a `.gitignore` for the paths that are not research data, such as
/// editor swap files. They judge a path relative to the project folder by its name alone, so
/// they work without the folder, as on a list of recorded paths.
#[derive(Clone)]
pub struct NoiseRules {
    rules: Gitignore,
}

impl NoiseRules {
    pub fn new<'a>(patterns: impl IntoIterator<Item = &'a str>) -> Result<Self> {
        let mut builder = GitignoreBuilder::new("");
        for pattern in patterns {
            builder.add_line(None, pattern)?;
        }
        Self::build(&builder)
    }

    /// The rules fair-witness uses when a project adds none.
    pub fn built_in() -> Self {
        Self::new(BUILT_IN.iter().copied()).expect("the built-in rules are valid")
    }

    /// The built-in rules, then the project's `.fair-witness/ignore`, which can add rules or
    /// undo built-in ones with `!`, including the `MARKERS`.
    pub(crate) fn of_project(root: &Path) -> Result<Self> {
        let mut builder = GitignoreBuilder::new("");
        for rule in BUILT_IN {
            builder.add_line(None, rule)?;
        }
        let file = root.join(DIR_NAME).join(IGNORE_FILE);
        if file.is_file()
            && let Some(e) = builder.add(&file)
        {
            // The error names the file and the line.
            return Err(e).context("an ignore rule is invalid");
        }
        Self::build(&builder)
    }

    fn build(builder: &GitignoreBuilder) -> Result<Self> {
        let rules = builder
            .build()
            .context("could not build the ignore rules")?;
        Ok(Self { rules })
    }

    /// Whether `relative`, a path relative to the project folder, is noise by its name.
    /// Unlike the watcher, it does not look for `MARKERS`, which are on the disk.
    pub fn is_noise(&self, relative: &Path, is_dir: bool) -> bool {
        self.is_noise_where(relative, is_dir, |_| false)
    }

    /// Like `is_noise`, where a folder that no rule matches is also noise when `is_marked`
    /// says it is.
    pub(super) fn is_noise_where(
        &self,
        relative: &Path,
        is_dir: bool,
        is_marked: impl Fn(&Path) -> bool,
    ) -> bool {
        if relative.as_os_str().is_empty() {
            return false;
        }
        let skips_folder = |folder: &Path| match self.rules.matched(folder, true) {
            Match::Ignore(_) => true,
            Match::Whitelist(_) => false,
            Match::None => is_marked(folder),
        };
        // As in git, a file in an ignored folder stays ignored even if a rule
        // re-includes the file, which `matched_path_or_any_parents` allows.
        let mut folders: Vec<&Path> = relative.ancestors().skip(1).collect();
        folders.pop();
        folders.iter().rev().any(|folder| skips_folder(folder))
            || if is_dir {
                skips_folder(relative)
            } else {
                self.rules.matched(relative, false).is_ignore()
            }
    }
}

/// Whether `folder` holds one of the `MARKERS`. It reads the disk on every call, because a tool
/// can mark a folder after creating it.
pub(super) fn is_marked(folder: &Path) -> bool {
    MARKERS
        .iter()
        .any(|marker| (marker.counts)(&folder.join(marker.name)))
}

pub(crate) fn counts_as_marker(path: &Path) -> bool {
    MARKERS
        .iter()
        .any(|marker| path.file_name() == Some(OsStr::new(marker.name)) && (marker.counts)(path))
}

/// Whether a file of this name can mark its folder.
pub(super) fn is_marker(name: &OsStr) -> bool {
    MARKERS.iter().any(|marker| name == marker.name)
}

/// A link does not count, and opening a named pipe would wait for a writer and stop the watcher.
fn is_regular_file(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_file())
}

fn is_cache_tag(path: &Path) -> bool {
    if !is_regular_file(path) {
        return false;
    }
    // In case a link or a pipe took its place since.
    #[cfg(unix)]
    let tag = {
        use rustix::fs::{Mode, OFlags};
        let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
        rustix::fs::open(path, flags, Mode::empty()).map(File::from)
    };
    #[cfg(not(unix))]
    let tag = File::open(path);
    let Ok(tag) = tag else {
        return false;
    };
    if !tag.metadata().is_ok_and(|metadata| metadata.is_file()) {
        return false;
    }
    let mut start = Vec::with_capacity(CACHE_TAG_SIGNATURE.len());
    tag.take(CACHE_TAG_SIGNATURE.len() as u64)
        .read_to_end(&mut start)
        .is_ok()
        && start == CACHE_TAG_SIGNATURE
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_setup_template_adds_no_ignore_rules() {
        let root = tempfile::tempdir().unwrap();
        crate::project::Project::new(root.path().to_path_buf())
            .create()
            .unwrap();

        let rules = NoiseRules::of_project(root.path()).unwrap().rules;
        let built_in = NoiseRules::built_in().rules;

        assert_eq!(
            (rules.num_ignores(), rules.num_whitelists()),
            (built_in.num_ignores(), built_in.num_whitelists())
        );
    }

    #[test]
    fn judges_recorded_paths_by_a_list_of_patterns_without_a_folder() {
        let built_in = NoiseRules::built_in();
        let derived = NoiseRules::new(["*.log", "scratch/", "!.ipynb_checkpoints/"]).unwrap();
        let paths = [
            ("analysis/.ipynb_checkpoints/model-checkpoint.ipynb", false),
            ("analysis/model.ipynb", false),
            ("analysis/.model.ipynb.swp", false),
            ("scratch", true),
            ("scratch/run-3.csv", false),
            ("logs/run-3.log", false),
            ("data/campaign-2026-04.csv", false),
        ];
        let noise = |rules: &NoiseRules| -> Vec<&str> {
            paths
                .iter()
                .filter(|(path, is_dir)| rules.is_noise(Path::new(path), *is_dir))
                .map(|(path, _)| *path)
                .collect()
        };

        assert_eq!(
            noise(&built_in),
            [
                "analysis/.ipynb_checkpoints/model-checkpoint.ipynb",
                "analysis/.model.ipynb.swp",
            ]
        );
        assert_eq!(
            noise(&derived),
            ["scratch", "scratch/run-3.csv", "logs/run-3.log"]
        );
    }

    #[test]
    fn skips_what_office_browsers_and_sync_clients_write_beside_the_data() {
        let rules = NoiseRules::built_in();
        let paths = [
            "reports/.~lock.summary.odt#",
            "reports/~$summary.docx",
            "reports/summary.odt",
            "reports/summary.docx",
            "downloads/era5-2026-10.nc.part",
            "downloads/era5-2026-10.nc.crdownload",
            "downloads/era5-2026-10.nc",
            "data/.campaign-2026-04.csv.~3fa2b1c",
            "data/campaign-2026-04.csv",
            ".sync_3c1a2b4d5e6f.db",
            ".sync_3c1a2b4d5e6f.db-wal",
            ".sync_3c1a2b4d5e6f.db-shm",
            "._sync_3c1a2b4d5e6f.db",
            ".csync_journal.db-wal",
            ".owncloudsync.log",
            ".nextcloudsync.log.1",
            ".nextcloudpermissions.log",
            "data/sync_status.db",
        ];

        let kept: Vec<&str> = paths
            .into_iter()
            .filter(|path| !rules.is_noise(Path::new(path), false))
            .collect();

        assert_eq!(
            kept,
            [
                "reports/summary.odt",
                "reports/summary.docx",
                "downloads/era5-2026-10.nc",
                "data/campaign-2026-04.csv",
                "data/sync_status.db",
            ]
        );
    }

    #[test]
    fn skips_build_output_and_system_files_but_keeps_data_named_like_them() {
        let rules = NoiseRules::built_in();
        let paths = [
            ("model.o", false),
            ("model.o", true),
            ("model.o/weights.csv", false),
            ("results.orig", false),
            ("results.orig.csv", false),
            ("src/Analysis.class", false),
            ("scripts/__pycache__/clean.cpython-312.pyc", false),
            ("scripts/clean.pyc", false),
            ("photos/Thumbs.db", false),
            ("photos/._site-04.jpg", false),
            ("photos/site-04.jpg", false),
            ("archive/.hg/store/data", false),
            ("archive/.svn", true),
            ("archive/hg-export.csv", false),
            (".stversions/data.csv", false),
            ("survey/.stversions/answers.csv", false),
            ("conftest", true),
            ("conftest/cases.csv", false),
        ];

        let kept: Vec<(&str, bool)> = paths
            .into_iter()
            .filter(|(path, is_dir)| !rules.is_noise(Path::new(path), *is_dir))
            .collect();

        assert_eq!(
            kept,
            [
                ("model.o", true),
                ("model.o/weights.csv", false),
                ("results.orig.csv", false),
                ("photos/site-04.jpg", false),
                ("archive/hg-export.csv", false),
                ("survey/.stversions/answers.csv", false),
                ("conftest", true),
                ("conftest/cases.csv", false),
            ]
        );
    }

    #[test]
    fn refuses_an_invalid_pattern() {
        let error = NoiseRules::new(["data/[z-a].csv"]).err().unwrap();
        assert_eq!(
            format!("{error:#}"),
            "error parsing glob 'data/[z-a].csv': invalid range; 'z' > 'a'"
        );
    }
}
