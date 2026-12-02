use std::fs;

use super::*;
use crate::testing::GitRepo;

fn created(path: &str) -> Change {
    Change::Created(path.into())
}

fn changed(path: &str) -> Change {
    Change::Changed(path.into())
}

fn deleted(path: &str) -> Change {
    Change::Deleted(path.into())
}

fn renamed(from: &str, to: &str) -> Change {
    Change::Renamed {
        from: from.into(),
        to: to.into(),
    }
}

/// A repository with every kind of commit a replay meets, and the id of each commit on its
/// first-parent line, oldest first, with the changes it made.
struct Studied {
    repo: GitRepo,
    line: Vec<(String, Vec<Change>)>,
}

impl Studied {
    /// Commits what the repository holds now, which `changes` lists in the order git gives.
    fn commit(&mut self, message: &str, changes: Vec<Change>) {
        self.line.push((self.repo.commit(message), changes));
    }
}

fn studied() -> Studied {
    let mut studied = Studied {
        repo: GitRepo::new(),
        line: Vec::new(),
    };
    let repo = &studied.repo;
    repo.write("data/a.csv", "id\n1\n");
    repo.write("notes.txt", "notes\n");
    repo.write(".gitignore", "*.log\n");
    repo.write(".venv/lib.py", "x = 1\n");
    studied.commit(
        "Add the data",
        vec![
            created(".gitignore"),
            created(".venv/lib.py"),
            created("data/a.csv"),
            created("notes.txt"),
        ],
    );

    let repo = &studied.repo;
    repo.write("data/a.csv", "id\n1\n2\n");
    repo.write("data/b.csv", "id\n7\n");
    studied.commit(
        "Change a file and add one",
        vec![changed("data/a.csv"), created("data/b.csv")],
    );

    studied.repo.git(["mv", "data/b.csv", "data/c.csv"]);
    studied.commit("Rename a file", vec![renamed("data/b.csv", "data/c.csv")]);

    fs::remove_file(studied.repo.path().join("notes.txt")).unwrap();
    studied.commit("Delete a file", vec![deleted("notes.txt")]);

    studied.repo.git(["mv", "data/c.csv", ".venv/c.csv"]);
    studied.commit(
        "Move a file into the venv",
        vec![renamed("data/c.csv", ".venv/c.csv")],
    );

    let repo = &studied.repo;
    repo.git(["checkout", "--quiet", "-b", "side"]);
    repo.write("side.txt", "from the side\n");
    repo.commit("Work on the side");
    repo.git(["checkout", "--quiet", "main"]);
    repo.write("main.txt", "on main\n");
    studied.commit("Work on main", vec![created("main.txt")]);
    let repo = &studied.repo;
    repo.git([
        "merge",
        "--quiet",
        "--no-ff",
        "--message",
        "Merge side",
        "side",
    ]);
    // A merge brings in what the side branch did, as a change of the first parent.
    let merge = repo.git(["rev-parse", "HEAD"]);
    studied.line.push((merge, vec![created("side.txt")]));

    let repo = &studied.repo;
    repo.write("blob.bin", [0, 159, 146, 150]);
    // Git lists a path by the bytes of its name, so `blob.bin` comes before `link`.
    let mut changes = vec![created("blob.bin")];
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink("data/a.csv", repo.path().join("link")).unwrap();
        changes.push(created("link"));
    }
    // A submodule is no file of the folder, so the sets do not name it.
    fs::create_dir_all(repo.path().join("vendor/lib")).unwrap();
    let main = repo.git(["rev-parse", "HEAD"]);
    repo.git([
        "update-index",
        "--add",
        "--cacheinfo",
        &format!("160000,{main},vendor/lib"),
    ]);
    studied.commit("Add a binary file, a symlink and a submodule", changes);

    studied.commit("Change nothing", Vec::new());
    studied
}

fn replayed(source: &GitRepo, range: &Range) -> Vec<(String, Vec<Change>)> {
    let history = History::open(source.path().to_str().unwrap(), range).unwrap();
    history
        .commits()
        .iter()
        .map(|commit| {
            history.check_out(commit).unwrap();
            (commit.id.clone(), history.changes(commit).unwrap())
        })
        .collect()
}

#[test]
fn lists_the_first_parent_line_with_what_each_commit_changed() {
    let Studied { repo, line } = studied();

    let first = replayed(&repo, &Range::default());
    let second = replayed(&repo, &Range::default());

    assert_eq!(first, line);
    assert_eq!(second, line, "a second replay sees the same");
}

#[test]
fn replays_only_the_commits_after_from_up_to_and_including_to() {
    let Studied { repo, line } = studied();
    let id = |at: usize| Some(line[at].0.clone());

    let range = Range {
        from: id(1),
        to: id(4),
    };

    assert_eq!(replayed(&repo, &range), line[2..5]);
    // Any revision git knows names the end, and the first commit after `from` is measured against
    // `from`, not against the start of the history.
    let range = Range {
        from: id(5),
        to: Some("main~1".to_string()),
    };
    assert_eq!(replayed(&repo, &range), line[6..8]);
}

#[test]
fn checks_out_each_commit_without_the_history_or_what_the_next_adds() {
    let Studied { repo, line } = studied();
    let history = History::open(repo.path().to_str().unwrap(), &Range::default()).unwrap();
    let on_disk = |path: &str| history.root().join(path).exists();

    history.check_out(&history.commits()[1]).unwrap();
    assert_eq!(
        fs::read(history.root().join("data/a.csv")).unwrap(),
        b"id\n1\n2\n"
    );
    assert!(on_disk("notes.txt") && !on_disk("data/c.csv"));
    history.check_out(&history.commits()[3]).unwrap();
    assert!(!on_disk("notes.txt") && on_disk("data/c.csv"));
    // The folder is no repository, so a model that reads it cannot read what comes later.
    assert!(!on_disk(".git"));
    assert_eq!(history.commit_count(), line.len());
}

#[test]
fn names_the_source_or_the_revision_that_git_does_not_know() {
    let Studied { repo, .. } = studied();
    let source = repo.path().to_str().unwrap();
    let nowhere = tempfile::tempdir().unwrap();
    let not_a_repository = nowhere.path().to_str().unwrap();
    let open = |source: &str, range: Range| History::open(source, &range).err().unwrap();

    let no_repository = open(not_a_repository, Range::default()).to_string();
    let no_end = open(
        source,
        Range {
            from: None,
            to: Some("nowhere".to_string()),
        },
    );
    let no_start = open(
        source,
        Range {
            from: Some("--output=x".to_string()),
            to: None,
        },
    );

    assert!(
        no_repository.starts_with(&format!("could not clone {not_a_repository}: ")),
        "{no_repository}"
    );
    assert_eq!(
        no_end.to_string(),
        format!("`nowhere` is not a commit in {source}")
    );
    assert_eq!(
        no_start.to_string(),
        format!("`--output=x` is not a commit in {source}")
    );
}

#[test]
fn writes_nothing_into_the_repository_it_replays() {
    let Studied { repo, .. } = studied();
    let before = repo.git(["for-each-ref", "--format=%(refname) %(objectname)"]);
    let files = fs::read_dir(repo.path().join(".git")).unwrap().count();

    replayed(&repo, &Range::default());

    assert_eq!(
        repo.git(["for-each-ref", "--format=%(refname) %(objectname)"]),
        before
    );
    assert_eq!(
        fs::read_dir(repo.path().join(".git")).unwrap().count(),
        files
    );
    assert_eq!(repo.git(["worktree", "list"]).lines().count(), 1);
    assert_eq!(repo.git(["status", "--porcelain"]), "");
}
