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
/// first-parent line, oldest first, with the changes it made that a review may see.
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
    // The venv is left out, as `run` leaves it out.
    studied.commit(
        "Add the data",
        vec![
            created(".gitignore"),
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
    studied.commit("Move a file into the venv", vec![deleted("data/c.csv")]);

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
    #[cfg_attr(not(unix), expect(unused_mut, reason = "only Unix adds the link"))]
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
    let history =
        History::open(source.path().to_str().unwrap(), range, HiddenPaths::none()).unwrap();
    (0..history.commit_count())
        .map(|at| {
            let CommitChanges {
                commit, changes, ..
            } = history.check_out(at).unwrap();
            (commit, changes)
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
    let Studied { repo, .. } = studied();
    let history = History::open(
        repo.path().to_str().unwrap(),
        &Range::default(),
        HiddenPaths::none(),
    )
    .unwrap();
    let on_disk = |path: &str| history.root().join(path).exists();

    history.check_out(1).unwrap();
    assert_eq!(
        fs::read(history.root().join("data/a.csv")).unwrap(),
        b"id\n1\n2\n"
    );
    assert!(on_disk("notes.txt") && !on_disk("data/c.csv"));
    history.check_out(3).unwrap();
    assert!(!on_disk("notes.txt") && on_disk("data/c.csv"));
    // The folder is no repository, so a model that reads it cannot read what comes later.
    assert!(!on_disk(".git"));
}

#[test]
fn names_the_source_or_the_revision_that_git_does_not_know() {
    let Studied { repo, .. } = studied();
    let source = repo.path().to_str().unwrap();
    let nowhere = tempfile::tempdir().unwrap();
    let not_a_repository = nowhere.path().to_str().unwrap();
    let open = |source: &str, range: Range| {
        History::open(source, &range, HiddenPaths::none())
            .err()
            .unwrap()
    };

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

/// What marks a folder as a cache, as the Cache Directory Tagging Specification has it.
const CACHE_TAG: &str = "Signature: 8a477f597d28d172789f06886806bc55\n# A cache.\n";

#[test]
fn skips_what_a_commit_deletes_from_a_cache_as_the_cache_was_before_it() {
    let repo = GitRepo::new();
    let mut line = Vec::new();
    repo.write("data/a.csv", "id\n");
    repo.write("cache/CACHEDIR.TAG", CACHE_TAG);
    repo.write("cache/part.bin", "part");
    repo.write("cache/other.bin", "other");
    line.push((
        repo.commit("Add data and a cache"),
        vec![created("data/a.csv")],
    ));

    repo.git(["mv", "cache/part.bin", "data/part.bin"]);
    line.push((
        repo.commit("Move a file out of the cache"),
        vec![created("data/part.bin")],
    ));

    repo.write("scratch/CACHEDIR.TAG", CACHE_TAG);
    repo.write("scratch/tmp.bin", "tmp");
    line.push((repo.commit("Add another cache"), Vec::new()));

    fs::remove_dir_all(repo.path().join("scratch")).unwrap();
    line.push((repo.commit("Delete the other cache"), Vec::new()));

    // The cache is no cache any more once its tag is gone, but its files went with it.
    repo.git(["mv", "cache/other.bin", "data/other.bin"]);
    fs::remove_file(repo.path().join("cache/CACHEDIR.TAG")).unwrap();
    line.push((
        repo.commit("Move the last file out and delete the tag"),
        vec![created("data/other.bin")],
    ));

    assert_eq!(replayed(&repo, &Range::default()), line);
    // The first commit of a range is measured against its parent, which then is not checked out
    // yet, so that its folder has to be, to tell that it held a cache.
    let range = Range {
        from: Some(line[2].0.clone()),
        to: Some(line[3].0.clone()),
    };
    assert_eq!(replayed(&repo, &range), line[3..4]);
}

#[test]
fn reports_a_file_that_becomes_a_submodule_as_deleted_and_one_that_stops_being_one_as_created() {
    let repo = GitRepo::new();
    let mut line = Vec::new();
    repo.write("a.txt", "a\n");
    repo.write("b.txt", "b\n");
    let first = repo.commit("Add two files");
    line.push((first.clone(), vec![created("a.txt"), created("b.txt")]));
    let point_at = |commit: &str| {
        repo.git(["rm", "--cached", "--quiet", "a.txt"]);
        repo.git([
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("160000,{commit},a.txt"),
        ]);
    };

    fs::remove_file(repo.path().join("a.txt")).unwrap();
    fs::create_dir(repo.path().join("a.txt")).unwrap();
    point_at(&first);
    let submodule = repo.commit("Make a.txt a submodule");
    line.push((submodule.clone(), vec![deleted("a.txt")]));

    // A submodule that moves to another commit is no change of a file.
    point_at(&submodule);
    line.push((repo.commit("Move the submodule"), Vec::new()));

    fs::remove_dir(repo.path().join("a.txt")).unwrap();
    repo.write("a.txt", "again\n");
    line.push((
        repo.commit("Make a.txt a file again"),
        vec![created("a.txt")],
    ));

    assert_eq!(replayed(&repo, &Range::default()), line);
}

#[test]
fn shows_a_url_without_its_user_info_and_a_path_as_given() {
    let cases = [
        ("https://user:token@host/x.git", "https://host/x.git"),
        (
            "https://token@host:8443/x.git?a=1",
            "https://host:8443/x.git?a=1",
        ),
        // An `@` that a password should have escaped.
        ("https://user:p@ss@host/x.git", "https://host/x.git"),
        ("ssh://git@host/x.git", "ssh://host/x.git"),
        // A URL that a parser refuses is still not echoed with its token.
        (
            "file://user:token@localhost/tmp/x",
            "file://localhost/tmp/x",
        ),
        (
            "https://user:token@host:port/x.git",
            "https://host:port/x.git",
        ),
        ("https://host/x.git", "https://host/x.git"),
        ("git@github.com:me/x.git", "git@github.com:me/x.git"),
        ("me@host:dir/with://colons", "me@host:dir/with://colons"),
        ("/home/me/a@b/repo", "/home/me/a@b/repo"),
        ("../repo", "../repo"),
        ("C:\\work\\repo", "C:\\work\\repo"),
    ];

    for (source, shown) in cases {
        assert_eq!(super::shown(source), shown, "{source}");
    }
}

#[test]
fn leaves_the_token_of_a_url_out_of_the_error_for_a_repository_it_cannot_clone() {
    let error = History::open(
        "https://user:s3cr3t@127.0.0.1:9/x.git",
        &Range::default(),
        HiddenPaths::none(),
    )
    .err()
    .unwrap()
    .to_string();

    assert!(
        error.starts_with("could not clone https://127.0.0.1:9/x.git: "),
        "{error}"
    );
    assert!(!error.contains("s3cr3t"), "{error}");
}

#[test]
fn leaves_hidden_paths_out_of_the_changes_and_names_them_apart() {
    let repo = GitRepo::new();
    repo.write("data/a.csv", "id\n1\n");
    repo.write("dmp/plan.json", "{}\n");
    repo.commit("Add the data and the plan");
    repo.write("notes.md", "notes\n");
    repo.git(["mv", "data/a.csv", "dmp/a.csv"]);
    repo.commit("Move the data into the plan's folder");
    repo.git(["mv", "dmp/plan.json", "plan.json"]);
    repo.commit("Move the plan out of its folder");
    let hidden = HiddenPaths::new(vec!["dmp/".to_string(), "*.md".to_string()]).unwrap();
    let history = History::open(repo.path().to_str().unwrap(), &Range::default(), hidden).unwrap();

    let commits: Vec<(Vec<Change>, Vec<PathBuf>)> = (0..history.commit_count())
        .map(|at| {
            let CommitChanges {
                changes, hidden, ..
            } = history.check_out(at).unwrap();
            (changes, hidden)
        })
        .collect();

    let paths = |paths: &[&str]| paths.iter().map(PathBuf::from).collect::<Vec<_>>();
    assert_eq!(
        commits,
        [
            (vec![created("data/a.csv")], paths(&["dmp/plan.json"])),
            // A rename into a hidden folder is a deletion, as one into an ignored folder.
            (
                vec![deleted("data/a.csv")],
                paths(&["dmp/a.csv", "notes.md"])
            ),
            // A rename out of one is a creation that names no hidden path.
            (vec![created("plan.json")], paths(&["dmp/plan.json"])),
        ]
    );
    // The reviews' filter hides them too, so no tool lists or reads them.
    assert!(
        history
            .filter()
            .skips_relative(Path::new("dmp/plan.json"), false)
    );
    assert!(history.filter().skips_relative(Path::new("dmp"), true));
    assert!(!history.filter().skips_relative(Path::new("data"), true));
}
