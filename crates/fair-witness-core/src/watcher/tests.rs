use std::collections::BTreeSet;
use std::process::Command;
use std::time::SystemTime;

use notify_debouncer_full::notify::EventKind;
#[cfg(target_os = "linux")]
use notify_debouncer_full::notify::RecursiveMode;
use notify_debouncer_full::notify::event::{ModifyKind, RenameMode};

use super::fixtures::{CARGO_TAG, DEBOUNCE, write};
use super::set::LONGEST_SET;
use super::*;

/// Generous, so that a slow machine still delivers the first batch in time.
const FIRST_BATCH: Duration = Duration::from_secs(5);
/// Every change a test makes happens before it drains, so a batch that comes this long
/// after the last one belongs to no test.
const QUIET: Duration = Duration::from_millis(250);

fn watch(root: &Path) -> FolderWatcher {
    FolderWatcher::new(root, DEBOUNCE).unwrap()
}

#[cfg(target_os = "linux")]
fn running(watcher: &mut FolderWatcher) -> &mut Debouncer<RecommendedWatcher, RecommendedCache> {
    match &mut watcher.watching {
        Watching::On(debouncer) => debouncer,
        Watching::Stopping { reason, .. } | Watching::Stopped(reason) => {
            panic!("watching stopped: {reason}")
        }
    }
}

async fn drain(watcher: &mut FolderWatcher) -> Vec<Change> {
    let mut changes = Vec::new();
    let mut wait = FIRST_BATCH;
    while let Ok(batch) = tokio::time::timeout(wait, watcher.next()).await {
        changes.extend(batch.expect("watching failed"));
        wait = QUIET;
    }
    changes
}

fn created(changes: &[Change]) -> Vec<PathBuf> {
    let mut paths: Vec<PathBuf> = changes
        .iter()
        .filter_map(|change| match change {
            Change::Created(path) => Some(path.clone()),
            _ => None,
        })
        .collect();
    paths.sort();
    paths
}

fn git(dir: &Path, args: &[&str]) {
    let mut command = Command::new("git");
    // A git hook or `git rebase --exec` running the tests sets variables such as GIT_DIR,
    // which would point these commands at that repository instead of `dir`.
    for (name, _) in std::env::vars_os() {
        if name.to_string_lossy().starts_with("GIT_") {
            command.env_remove(name);
        }
    }
    let status = command
        .args(["-c", "user.name=Test", "-c", "user.email=test@example.org"])
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .status()
        .unwrap();
    assert!(status.success(), "git {args:?} failed");
}

#[tokio::test]
async fn skips_a_commit_in_a_git_repository() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    fs::write(root.join("notes.txt"), "a").unwrap();
    git(root, &["init", "-q"]);
    let mut watcher = watch(root);

    git(root, &["add", "."]);
    git(root, &["commit", "-qm", "Add notes"]);
    fs::write(root.join("results.csv"), "x").unwrap();

    assert_eq!(
        drain(&mut watcher).await,
        [Change::Created(PathBuf::from("results.csv"))]
    );
}

#[tokio::test]
async fn skips_folders_tools_fill_and_files_the_researcher_ignores() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    fs::create_dir(root.join(".fair-witness")).unwrap();
    fs::write(root.join(".fair-witness/ignore"), "scratch/\n").unwrap();
    let mut watcher = watch(root);

    for path in [
        ".venv/lib/site.py",
        "node_modules/plot/index.js",
        "analysis/__pycache__/clean.pyc",
        "analysis/.ipynb_checkpoints/explore.ipynb",
        "data/.a.csv.swp",
        "data/a.csv",
        ".DS_Store",
        "scratch/tmp.csv",
        ".fair-witness/madmp.json",
        "data/.fair-witness/log/x",
    ] {
        let path = root.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "x").unwrap();
    }

    assert_eq!(
        created(&drain(&mut watcher).await),
        ["analysis", "data", "data/a.csv"].map(PathBuf::from),
    );
}

#[tokio::test]
async fn skips_folders_tools_tag_as_caches() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    write(root, ".pytest_cache/CACHEDIR.TAG", CARGO_TAG);
    let mut watcher = watch(root);

    write(root, ".pytest_cache/v/cache/lastfailed", "{}");
    fs::create_dir(root.join("target")).unwrap();
    write(root, "target/CACHEDIR.TAG", CARGO_TAG);
    write(root, "target/debug/app", "x");
    write(root, "data/a.csv", "a");

    assert_eq!(
        created(&drain(&mut watcher).await),
        ["data", "data/a.csv"].map(PathBuf::from),
    );
}

#[tokio::test]
async fn stops_reporting_a_folder_once_it_is_tagged_as_a_cache() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    let mut watcher = watch(root);

    write(root, "target/debug/app", "x");
    assert_eq!(
        created(&drain(&mut watcher).await),
        ["target", "target/debug", "target/debug/app"].map(PathBuf::from),
    );
    write(root, "target/CACHEDIR.TAG", CARGO_TAG);
    write(root, "target/debug/app", "y");
    write(root, "target/debug/build.log", "y");
    write(root, "results.csv", "x");

    assert_eq!(
        drain(&mut watcher).await,
        [Change::Created(PathBuf::from("results.csv"))]
    );
}

#[tokio::test]
async fn stops_reporting_a_folder_once_it_holds_a_python_venv_config() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    let mut watcher = watch(root);

    write(root, "envs/analysis/bin/python", "x");
    assert_eq!(
        created(&drain(&mut watcher).await),
        [
            "envs",
            "envs/analysis",
            "envs/analysis/bin",
            "envs/analysis/bin/python"
        ]
        .map(PathBuf::from),
    );
    write(root, "envs/analysis/pyvenv.cfg", "home = /usr/bin\n");
    write(root, "envs/analysis/bin/python", "y");
    write(root, "envs/analysis/lib/site.py", "y");
    write(root, "results.csv", "x");

    assert_eq!(
        drain(&mut watcher).await,
        [Change::Created(PathBuf::from("results.csv"))]
    );
}

#[tokio::test]
async fn reports_a_folder_whose_tag_is_removed_as_created() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    write(root, "data/CACHEDIR.TAG", CARGO_TAG);
    write(root, "data/a.csv", "a");
    write(root, "data/b.csv", "b");
    let mut watcher = watch(root);

    fs::remove_file(root.join("data/CACHEDIR.TAG")).unwrap();
    assert_eq!(
        created(&drain(&mut watcher).await),
        ["data", "data/a.csv", "data/b.csv"].map(PathBuf::from),
    );
    fs::write(root.join("data/a.csv"), "c").unwrap();
    fs::remove_file(root.join("data/b.csv")).unwrap();

    assert_eq!(
        drain(&mut watcher).await,
        [
            Change::Changed(PathBuf::from("data/a.csv")),
            Change::Deleted(PathBuf::from("data/b.csv")),
        ]
    );
}

#[tokio::test]
async fn reports_a_file_moved_into_an_ignored_folder_as_deleted() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    fs::create_dir(root.join("data")).unwrap();
    fs::create_dir(root.join("node_modules")).unwrap();
    fs::write(root.join("data/a.csv"), "a").unwrap();
    let mut watcher = watch(root);

    fs::rename(root.join("data/a.csv"), root.join("node_modules/a.csv")).unwrap();

    assert_eq!(
        drain(&mut watcher).await,
        [Change::Deleted(PathBuf::from("data/a.csv"))]
    );
}

#[tokio::test]
async fn stops_watching_files_a_renamed_folder_brings_under_a_rule() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    fs::create_dir(root.join(".fair-witness")).unwrap();
    fs::write(root.join(".fair-witness/ignore"), "archive/*.csv\n").unwrap();
    fs::create_dir(root.join("data")).unwrap();
    fs::write(root.join("data/a.csv"), "a").unwrap();
    fs::write(root.join("data/notes.txt"), "a").unwrap();
    let mut watcher = watch(root);

    fs::rename(root.join("data"), root.join("archive")).unwrap();
    assert_eq!(
        drain(&mut watcher).await,
        [Change::Renamed {
            from: PathBuf::from("data"),
            to: PathBuf::from("archive"),
        }]
    );
    fs::write(root.join("archive/a.csv"), "b").unwrap();
    fs::write(root.join("archive/notes.txt"), "b").unwrap();

    assert_eq!(
        drain(&mut watcher).await,
        [Change::Changed(PathBuf::from("archive/notes.txt"))]
    );
}

#[tokio::test]
async fn reports_files_written_into_a_new_folder_once_each() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    let mut watcher = watch(root);

    fs::create_dir_all(root.join("data/raw")).unwrap();
    fs::write(root.join("data/a.csv"), "a").unwrap();
    fs::write(root.join("data/raw/b.csv"), "b").unwrap();

    assert_eq!(
        created(&drain(&mut watcher).await),
        ["data", "data/a.csv", "data/raw", "data/raw/b.csv"].map(PathBuf::from),
    );
}

#[tokio::test]
async fn reports_a_folder_moved_in_from_outside_with_its_contents() {
    let root = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    fs::create_dir(outside.path().join("survey")).unwrap();
    fs::write(outside.path().join("survey/answers.csv"), "x").unwrap();
    let root = root.path();
    let mut watcher = watch(root);

    fs::rename(outside.path().join("survey"), root.join("survey")).unwrap();

    assert_eq!(
        created(&drain(&mut watcher).await),
        ["survey", "survey/answers.csv"].map(PathBuf::from),
    );
}

#[tokio::test]
async fn reports_a_renamed_folder_as_one_rename() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    fs::create_dir(root.join("data")).unwrap();
    fs::write(root.join("data/a.csv"), "a").unwrap();
    let mut watcher = watch(root);

    fs::rename(root.join("data"), root.join("dataset")).unwrap();

    assert_eq!(
        drain(&mut watcher).await,
        [Change::Renamed {
            from: PathBuf::from("data"),
            to: PathBuf::from("dataset"),
        }],
    );
}

#[tokio::test]
async fn reports_a_deleted_folder() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    fs::create_dir(root.join("data")).unwrap();
    fs::write(root.join("data/a.csv"), "a").unwrap();
    let mut watcher = watch(root);

    fs::remove_dir_all(root.join("data")).unwrap();

    let changes = drain(&mut watcher).await;
    assert!(
        changes.contains(&Change::Deleted(PathBuf::from("data"))),
        "{changes:?}"
    );
    assert!(created(&changes).is_empty(), "{changes:?}");
}

#[cfg(unix)]
#[tokio::test]
async fn skips_changes_behind_a_link_to_a_folder_outside_the_project() {
    let share = tempfile::tempdir().unwrap();
    let campaign = share.path().join("campaign");
    fs::create_dir_all(campaign.join("day-01")).unwrap();
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    std::os::unix::fs::symlink(&campaign, root.join("raw")).unwrap();
    let mut watcher = watch(root);

    // In a folder that was there when watching started, and in one made since.
    fs::write(campaign.join("day-01/samples.csv"), "a").unwrap();
    fs::create_dir(campaign.join("day-02")).unwrap();
    fs::write(root.join("notes.md"), "Day 2 is on the share.").unwrap();

    assert_eq!(
        drain(&mut watcher).await,
        [Change::Created(PathBuf::from("notes.md"))]
    );
}

/// Asserts that the watcher of a project folder stops once `go`, called `way`, moved or
/// deleted it.
async fn assert_stops_once(way: &str, go: impl FnOnce(&Path)) {
    let parent = tempfile::tempdir().unwrap();
    let root = parent.path().join("lab/project");
    fs::create_dir_all(&root).unwrap();
    let mut watcher = watch(&root);
    // Lets the events of reading the folder at the start pass, so that only `go` can stop it.
    assert!(
        tokio::time::timeout(QUIET, watcher.next()).await.is_err(),
        "{way}"
    );

    go(&root);

    let next = tokio::time::timeout(FIRST_BATCH, watcher.next()).await;
    assert!(matches!(next, Ok(Err(WatchError::Gone))), "{way}: {next:?}");
}

#[tokio::test]
async fn stops_once_the_project_folder_is_moved_or_deleted() {
    assert_stops_once("moved", |root| {
        fs::rename(root, root.with_file_name("moved")).unwrap();
    })
    .await;
    assert_stops_once("deleted", |root| fs::remove_dir_all(root).unwrap()).await;
    // No event says that a folder above it moved.
    assert_stops_once("moved with its parent", |root| {
        let parent = root.parent().unwrap();
        fs::rename(parent, parent.with_file_name("moved")).unwrap();
    })
    .await;
    assert_stops_once("moved with its parent and then changed", |root| {
        let parent = root.parent().unwrap();
        let moved = parent.with_file_name("moved");
        fs::rename(parent, &moved).unwrap();
        fs::write(moved.join("project/notes.md"), "a").unwrap();
    })
    .await;
    assert_stops_once("moved with its parent and replaced", |root| {
        let parent = root.parent().unwrap();
        let moved = parent.with_file_name("moved");
        fs::rename(parent, &moved).unwrap();
        fs::create_dir_all(root).unwrap();
        fs::write(root.join("notes.md"), "new").unwrap();
        fs::write(moved.join("project/notes.md"), "a").unwrap();
    })
    .await;
}

#[tokio::test]
async fn drops_the_set_it_holds_once_another_folder_takes_the_project_folders_place() {
    // Long enough that the set is surely held, and not yet complete, when the folder moves.
    let debounce = Duration::from_millis(400);
    let parent = tempfile::tempdir().unwrap();
    let lab = parent.path().join("lab");
    let root = lab.join("project");
    fs::create_dir_all(&root).unwrap();
    let mut watcher = FolderWatcher::new(&root, debounce).unwrap();

    fs::write(root.join("results.csv"), "a").unwrap();
    assert!(
        tokio::time::timeout(debounce * 2, watcher.next())
            .await
            .is_err()
    );
    // No event says so, since the watches went with the folder.
    fs::rename(&lab, parent.path().join("moved")).unwrap();
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join("results.csv"), "someone else's").unwrap();

    let next = tokio::time::timeout(FIRST_BATCH, watcher.next()).await;
    assert!(matches!(next, Ok(Err(WatchError::Gone))), "{next:?}");
}

#[tokio::test]
async fn drops_the_set_it_holds_once_the_project_folder_goes_without_an_event() {
    let debounce = Duration::from_millis(400);
    let parent = tempfile::tempdir().unwrap();
    let lab = parent.path().join("lab");
    let root = lab.join("project");
    fs::create_dir_all(&root).unwrap();
    let mut watcher = FolderWatcher::new(&root, debounce).unwrap();
    // So that no event comes from the file system but the one sent here.
    let (batches, events) = mpsc::unbounded_channel();
    watcher.events = events;

    write(&root, "results.csv", "a");
    let create = notify::Event::new(EventKind::Create(notify::event::CreateKind::File))
        .add_path(root.join("results.csv"));
    let batch = vec![DebouncedEvent::new(create, Instant::now())];
    batches.send((Instant::now(), Ok(batch))).unwrap();
    // Long enough that the set is held, and not yet complete, when the folder moves.
    assert!(
        tokio::time::timeout(debounce, watcher.next())
            .await
            .is_err()
    );
    fs::rename(&lab, parent.path().join("moved")).unwrap();

    let next = tokio::time::timeout(FIRST_BATCH, watcher.next()).await;
    assert!(matches!(next, Ok(Err(WatchError::Gone))), "{next:?}");
}

#[cfg(unix)]
#[tokio::test]
async fn keeps_watching_a_project_folder_closed_to_the_user_for_a_while() {
    use std::os::unix::fs::PermissionsExt;

    let parent = tempfile::tempdir().unwrap();
    let lab = parent.path().join("lab");
    let root = lab.join("project");
    fs::create_dir_all(&root).unwrap();
    let mut watcher = watch(&root);

    // The batch with the write comes while nobody can look into the project folder.
    fs::write(root.join("notes.md"), "a").unwrap();
    fs::set_permissions(&lab, fs::Permissions::from_mode(0o000)).unwrap();
    let next = tokio::time::timeout(QUIET, watcher.next()).await;
    fs::set_permissions(&lab, fs::Permissions::from_mode(0o755)).unwrap();

    assert!(!matches!(next, Ok(Err(WatchError::Gone))), "{next:?}");
}

#[tokio::test]
async fn looks_through_the_folder_again_when_the_system_dropped_events() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    for path in [
        "data/kept.csv",
        "data/edited.csv",
        "data/old/a.csv",
        "cache/a.csv",
    ] {
        write(root, path, "a");
    }
    let mut watcher = watch(root);
    let (batches, events) = mpsc::unbounded_channel();
    watcher.events = events;
    // So that the files are older than the set the dropped events belong to.
    tokio::time::sleep(DEBOUNCE * 4).await;

    // What the dropped events were about. A folder tagged as a cache is left out, as when
    // the tag's event comes, and nothing in it was deleted.
    write(root, "cache/CACHEDIR.TAG", CARGO_TAG);
    fs::remove_dir_all(root.join("data/old")).unwrap();
    write(root, "data/new/b.csv", "b");
    fs::write(root.join("data/edited.csv"), "b").unwrap();
    // notify finds the notice only after the events queued before it, and a file's time can be
    // older than its event, so the notice can come more than a debounce after a dropped write.
    tokio::time::sleep(DEBOUNCE * 2).await;
    let dropped = notify::Event::new(EventKind::Other).set_flag(notify::event::Flag::Rescan);
    let batch = vec![DebouncedEvent::new(dropped, Instant::now())];
    batches.send((Instant::now(), Ok(batch))).unwrap();

    let mut next = async || {
        let next = tokio::time::timeout(FIRST_BATCH, watcher.next()).await;
        next.expect("nothing in time")
    };
    let warning = next().await;
    assert!(
        matches!(&warning, Err(WatchError::Failed(errors)) if errors == &[MISSED]),
        "{warning:?}"
    );
    let path = PathBuf::from;
    assert_eq!(
        next().await.unwrap(),
        [
            Change::Deleted(path("data/old")),
            Change::Created(path("data/new")),
            Change::Created(path("data/new/b.csv")),
            Change::Changed(path("data/edited.csv")),
        ]
    );
    let known: BTreeSet<PathBuf> = ["data", "data/edited.csv", "data/kept.csv", "data/new"]
        .into_iter()
        .chain(["data/new/b.csv"])
        .map(|path| root.join(path))
        .chain([root.to_path_buf()])
        .collect();
    assert_eq!(watcher.known.paths(), &known);

    // When nothing differs, as when the dropped events were reads, there is nothing to say.
    let dropped = notify::Event::new(EventKind::Other).set_flag(notify::event::Flag::Rescan);
    let batch = vec![DebouncedEvent::new(dropped, Instant::now())];
    batches.send((Instant::now(), Ok(batch))).unwrap();
    let next = tokio::time::timeout(QUIET, watcher.next()).await;
    assert!(next.is_err(), "{next:?}");
}

/// A copy whose create was dropped still keeps its set open while it is written, as one
/// whose create came does.
#[tokio::test]
async fn keeps_a_copy_found_by_looking_again_in_one_set_while_it_is_written() {
    use std::io::Write;

    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    let debounce = Duration::from_millis(200);
    let mut watcher = FolderWatcher::new(root, debounce).unwrap();
    let (batches, events) = mpsc::unbounded_channel();
    watcher.events = events;
    let writer = std::thread::spawn({
        let path = root.join("interview.mp4");
        move || {
            let mut video = fs::File::create(path).unwrap();
            let started = Instant::now();
            while started.elapsed() < debounce * 5 {
                video.write_all(&[0; 4096]).unwrap();
                std::thread::sleep(debounce / 10);
            }
        }
    });
    tokio::time::sleep(debounce).await;
    // The debouncer hands the notice on a debounce after it came.
    let dropped = notify::Event::new(EventKind::Other).set_flag(notify::event::Flag::Rescan);
    let batch = vec![DebouncedEvent::new(dropped, Instant::now() - debounce)];
    batches.send((Instant::now(), Ok(batch))).unwrap();

    let mut sets = Vec::new();
    while let Ok(next) = tokio::time::timeout(debounce * 10, watcher.next()).await {
        match next {
            Ok(set) => sets.push((set, writer.is_finished())),
            Err(WatchError::Failed(errors)) => assert_eq!(errors, [MISSED]),
            Err(stopped) => panic!("{stopped:?}"),
        }
    }
    writer.join().unwrap();

    assert_eq!(
        sets,
        [(vec![Change::Created(PathBuf::from("interview.mp4"))], true)]
    );
}

// Only on inotify does the watcher start anew.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn stops_once_it_cannot_watch_the_folder_again_after_dropped_events() {
    use std::os::unix::fs::PermissionsExt;

    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    write(root, "raw/a.csv", "a");
    let mut watcher = watch(root);
    let (batches, events) = mpsc::unbounded_channel();
    watcher.events = events;

    // inotify cannot watch a folder the user cannot read.
    fs::set_permissions(root, fs::Permissions::from_mode(0o000)).unwrap();
    let dropped = notify::Event::new(EventKind::Other).set_flag(notify::event::Flag::Rescan);
    let later = watcher.watched + DEBOUNCE * 2;
    tokio::time::sleep_until(later.into()).await;
    let batch = vec![DebouncedEvent::new(dropped, later)];
    batches.send((Instant::now(), Ok(batch))).unwrap();
    let next = tokio::time::timeout(FIRST_BATCH, watcher.next()).await;
    fs::set_permissions(root, fs::Permissions::from_mode(0o755)).unwrap();

    let Ok(Err(WatchError::Stopped(error))) = next else {
        panic!("{next:?}");
    };
    assert_eq!(
        error,
        format!(
            "could not watch {} again after the system dropped events, so the project folder \
             is no longer watched: Permission denied (os error 13)",
            root.display()
        )
    );
    assert!(matches!(watcher.watching, Watching::Stopped(_)));
}

// Only on inotify does the watcher start anew.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn names_a_folder_it_cannot_watch_again_after_dropped_events_and_goes_on() {
    use std::os::unix::fs::PermissionsExt;

    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    write(root, "raw/a.csv", "a");
    let mut watcher = watch(root);
    let raw = root.join("raw");

    // inotify cannot watch a folder the user cannot read.
    fs::set_permissions(&raw, fs::Permissions::from_mode(0o000)).unwrap();
    write(root, "notes.md", "a");
    let later = watcher.watched + DEBOUNCE * 2;
    assert_eq!(
        watcher.rescan(Instant::now(), later),
        [Change::Created(PathBuf::from("notes.md"))]
    );
    let failed = tokio::time::timeout(FIRST_BATCH, async {
        loop {
            if let Err(error) = watcher.next().await {
                return error;
            }
        }
    })
    .await;
    fs::set_permissions(&raw, fs::Permissions::from_mode(0o755)).unwrap();

    let Ok(WatchError::Failed(errors)) = failed else {
        panic!("{failed:?}");
    };
    assert_eq!(
        errors,
        [format!(
            "could not watch {}, so changes in it go unseen: Permission denied (os error 13)",
            raw.display()
        )]
    );
    assert!(matches!(watcher.watching, Watching::On(_)));
}

const ERROR_NETNAME_DELETED: i32 = 64;

fn with_results_csv_created_and_queued(root: &Path) -> (FolderWatcher, UnboundedSender<Delivery>) {
    let mut watcher = watch(root);
    let (batches, events) = mpsc::unbounded_channel();
    watcher.events = events;
    write(root, "results.csv", "a");
    let create = notify::Event::new(EventKind::Create(notify::event::CreateKind::File))
        .add_path(root.join("results.csv"));
    let batch = vec![DebouncedEvent::new(create, Instant::now())];
    batches.send((Instant::now(), Ok(batch))).unwrap();
    (watcher, batches)
}

#[tokio::test]
async fn says_why_it_stopped_when_the_project_folder_cannot_be_reached_any_more() {
    let parent = tempfile::tempdir().unwrap();
    let root = parent.path().join("share");
    std::fs::create_dir(&root).unwrap();
    let mut watcher = watch(&root);
    watcher.backend = WatcherKind::ReadDirectoryChangesWatcher;
    let (batches, events) = mpsc::unbounded_channel();
    watcher.events = events;
    write(&root, "results.csv", "a");

    // The debouncer hands the error on first and the event it still holds after it.
    let error = notify::Error::io(io::Error::from_raw_os_error(ERROR_NETNAME_DELETED))
        .add_path(root.clone());
    batches.send((Instant::now(), Err(vec![error]))).unwrap();
    let create = notify::Event::new(EventKind::Create(notify::event::CreateKind::File))
        .add_path(root.join("results.csv"));
    let batch = vec![DebouncedEvent::new(create, Instant::now())];
    batches.send((Instant::now(), Ok(batch))).unwrap();
    // As a share that went away, the folder can no longer be found, and no event says so.
    std::fs::remove_dir_all(&root).unwrap();

    // The file can no longer be read either, so no set comes before the reason.
    let next = tokio::time::timeout(FIRST_BATCH, watcher.next()).await;
    assert!(matches!(next, Ok(Err(WatchError::Stopped(_)))), "{next:?}");
}

#[tokio::test]
async fn stops_once_the_system_stops_watching_the_project_folder() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    let (mut watcher, batches) = with_results_csv_created_and_queued(root);
    watcher.backend = WatcherKind::ReadDirectoryChangesWatcher;

    let failed = || io::Error::from_raw_os_error(ERROR_NETNAME_DELETED);
    let error = notify::Error::io(failed()).add_path(root.to_path_buf());
    batches.send((Instant::now(), Err(vec![error]))).unwrap();

    let mut next = async || {
        let next = tokio::time::timeout(FIRST_BATCH, watcher.next()).await;
        next.expect("nothing in time")
    };
    assert_eq!(
        next().await.unwrap(),
        [Change::Created(PathBuf::from("results.csv"))]
    );
    let Err(WatchError::Stopped(reason)) = next().await else {
        panic!("watching went on");
    };
    assert_eq!(
        reason,
        format!(
            "the system stopped reporting file events in {}: {}; start `fair-witness run` again",
            root.display(),
            failed()
        )
    );
}

#[tokio::test]
async fn hands_on_a_change_the_debouncer_holds_when_the_system_stops_watching() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    let mut watcher = watch(root);
    watcher.backend = WatcherKind::ReadDirectoryChangesWatcher;

    // The debouncer holds the write's events for a debounce, and the error comes before then.
    write(root, "results.csv", "a");
    let failed = notify::Error::io(io::Error::from_raw_os_error(ERROR_NETNAME_DELETED))
        .add_path(root.to_path_buf());
    watcher
        .sender
        .send((Instant::now(), Err(vec![failed])))
        .unwrap();

    let mut next = async || {
        let next = tokio::time::timeout(FIRST_BATCH, watcher.next()).await;
        next.expect("nothing in time")
    };
    assert_eq!(
        next().await.unwrap(),
        [Change::Created(PathBuf::from("results.csv"))]
    );
    assert!(matches!(next().await, Err(WatchError::Stopped(_))));
}

/// Gives back every change set up to the stop, and fails if watching does not stop.
async fn until_stopped(watcher: &mut FolderWatcher) -> Vec<Change> {
    let mut changes = Vec::new();
    loop {
        match tokio::time::timeout(FIRST_BATCH, watcher.next()).await {
            Ok(Ok(batch)) => changes.extend(batch),
            Ok(Err(WatchError::Stopped(_))) => return changes,
            next => panic!("watching did not stop: {next:?}"),
        }
    }
}

/// A watcher on the Windows backend that has taken in an error saying the system stopped
/// watching `root`, and the sender of the batches it reads.
async fn stopping(root: &Path) -> (FolderWatcher, UnboundedSender<Delivery>) {
    let mut watcher = watch(root);
    watcher.backend = WatcherKind::ReadDirectoryChangesWatcher;
    let (batches, events) = mpsc::unbounded_channel();
    watcher.events = events;
    let error = notify::Error::io(io::Error::from_raw_os_error(ERROR_NETNAME_DELETED))
        .add_path(root.to_path_buf());
    batches.send((Instant::now(), Err(vec![error]))).unwrap();
    // Too short for the stop, which waits two debounces after the error.
    let next = tokio::time::timeout(DEBOUNCE, watcher.next()).await;
    assert!(next.is_err(), "{next:?}");
    (watcher, batches)
}

#[tokio::test]
async fn hands_on_a_batch_that_waited_in_the_channel_when_the_system_stops_watching() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    let (mut watcher, batches) = stopping(root).await;

    // As when `run` was busy for longer than the stop waits, and the batch waited for it.
    tokio::time::sleep(DEBOUNCE * 2).await;
    write(root, "results.csv", "a");
    let create = notify::Event::new(EventKind::Create(notify::event::CreateKind::File))
        .add_path(root.join("results.csv"));
    let batch = vec![DebouncedEvent::new(create, Instant::now())];
    batches.send((Instant::now(), Ok(batch))).unwrap();

    assert_eq!(
        until_stopped(&mut watcher).await,
        [Change::Created(PathBuf::from("results.csv"))]
    );
}

#[tokio::test]
async fn settles_a_rename_over_a_file_when_the_system_stops_watching() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    for name in ["draft.csv", "final.csv"] {
        fs::write(root.join(name), name).unwrap();
    }
    let (mut watcher, batches) = stopping(root).await;

    // Whether the rename replaced the file is settled only after the stop was first due.
    fs::rename(root.join("draft.csv"), root.join("final.csv")).unwrap();
    let rename = notify::Event::new(EventKind::Modify(ModifyKind::Name(RenameMode::Both)))
        .add_path(root.join("draft.csv"))
        .add_path(root.join("final.csv"));
    let batch = vec![DebouncedEvent::new(rename, Instant::now())];
    batches.send((Instant::now(), Ok(batch))).unwrap();

    let mut changes = until_stopped(&mut watcher).await;
    changes.sort_by_key(|change| format!("{change:?}"));
    let path = PathBuf::from;
    assert_eq!(
        changes,
        [
            Change::Changed(path("final.csv")),
            Change::Renamed {
                from: path("draft.csv"),
                to: path("final.csv"),
            },
        ]
    );
}

#[tokio::test]
async fn names_a_folder_the_system_stops_watching_in_the_project_and_goes_on() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    let (mut watcher, batches) = with_results_csv_created_and_queued(root);

    let raw = root.join("raw");
    let failed = || io::Error::from_raw_os_error(ERROR_NETNAME_DELETED);
    let error = notify::Error::io(failed()).add_path(raw.clone());
    batches.send((Instant::now(), Err(vec![error]))).unwrap();

    let mut next = async || {
        let next = tokio::time::timeout(FIRST_BATCH, watcher.next()).await;
        next.expect("nothing in time")
    };
    let Err(WatchError::Failed(errors)) = next().await else {
        panic!("no error for the folder");
    };
    assert_eq!(
        errors,
        [format!(
            "could not watch {}, so changes in it go unseen: {}",
            raw.display(),
            failed()
        )]
    );
    assert_eq!(
        next().await.unwrap(),
        [Change::Created(PathBuf::from("results.csv"))]
    );
    assert!(matches!(watcher.watching, Watching::On(_)));
}

#[tokio::test]
async fn counts_files_written_since_the_held_set_began_when_the_system_dropped_events() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    for name in ["a.csv", "b.csv"] {
        write(root, name, "a");
    }
    let mut watcher = watch(root);
    let (batches, events) = mpsc::unbounded_channel();
    watcher.events = events;
    tokio::time::sleep(DEBOUNCE * 4).await;

    let began = Instant::now();
    // A write whose event was dropped.
    fs::write(root.join("b.csv"), "b").unwrap();
    tokio::time::sleep(DEBOUNCE * 2).await;
    // The notice comes more than a debounce after the held set's last event, as when notify
    // was busy, so its batch does not join the set.
    let edit = notify::Event::new(EventKind::Modify(ModifyKind::Any)).add_path(root.join("a.csv"));
    let dropped = notify::Event::new(EventKind::Other).set_flag(notify::event::Flag::Rescan);
    for event in [
        DebouncedEvent::new(edit, began),
        DebouncedEvent::new(dropped, Instant::now()),
    ] {
        batches.send((Instant::now(), Ok(vec![event]))).unwrap();
    }

    let mut next = async || {
        let next = tokio::time::timeout(FIRST_BATCH, watcher.next()).await;
        next.expect("nothing in time")
    };
    assert_eq!(
        next().await.unwrap(),
        [Change::Changed(PathBuf::from("a.csv"))]
    );
    let warning = next().await;
    assert!(
        matches!(&warning, Err(WatchError::Failed(errors)) if errors == &[MISSED]),
        "{warning:?}"
    );
    assert_eq!(
        next().await.unwrap(),
        [Change::Changed(PathBuf::from("b.csv"))]
    );
}

// Only inotify watches each folder, so only there can one go unwatched.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn watches_anew_when_the_dropped_events_changed_nothing_it_sees() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    write(root, "raw/a.csv", "a");
    let mut watcher = watch(root);
    // As if the folder had been deleted and restored with its old names and times while the
    // events were dropped, which leaves it unwatched.
    let debouncer = running(&mut watcher);
    debouncer.unwatch(root).unwrap();
    debouncer.watch(root, RecursiveMode::NonRecursive).unwrap();
    write(root, "notes.md", "a");

    // As when notify's own first look at every folder overflowed the queue, also when the
    // look finds a change.
    let started = watcher.watched;
    assert_eq!(
        watcher.rescan(Instant::now(), started),
        [Change::Created(PathBuf::from("notes.md"))]
    );
    assert_eq!(watcher.watched, started);
    let later = started + DEBOUNCE * 2;
    assert_eq!(watcher.rescan(Instant::now(), later), []);
    assert!(watcher.watched > started);
    fs::write(root.join("raw/a.csv"), "b").unwrap();
    assert_eq!(
        drain(&mut watcher).await,
        [Change::Changed(PathBuf::from("raw/a.csv"))]
    );
}

// Only inotify watches each folder, so only there can a new one go unwatched.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn watches_the_folders_made_while_the_system_dropped_events() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    write(root, "old/a.csv", "a");
    let mut watcher = watch(root);
    // As if the events of these changes had been dropped, and with them those that would
    // have had the new folders watched.
    let debouncer = running(&mut watcher);
    debouncer.unwatch(root).unwrap();
    write(root, "raw/a.csv", "a");
    // A folder made again where the watcher knows one.
    fs::remove_dir_all(root.join("old")).unwrap();
    write(root, "old/b.csv", "b");
    let debouncer = running(&mut watcher);
    debouncer.watch(root, RecursiveMode::NonRecursive).unwrap();

    let path = PathBuf::from;
    assert_eq!(
        watcher.rescan(Instant::now(), Instant::now() + DEBOUNCE * 2),
        [
            Change::Deleted(path("old/a.csv")),
            Change::Created(path("old/b.csv")),
            Change::Created(path("raw")),
            Change::Created(path("raw/a.csv")),
        ]
    );
    assert!(!watcher.missed);
    fs::write(root.join("raw/a.csv"), "b").unwrap();
    fs::write(root.join("old/b.csv"), "c").unwrap();
    assert_eq!(
        drain(&mut watcher).await,
        [
            Change::Changed(path("raw/a.csv")),
            Change::Changed(path("old/b.csv")),
        ]
    );
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn names_the_folder_the_limit_and_the_command_when_the_system_allows_no_more_watches() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    let mut watcher = watch(root);
    let (batches, events) = mpsc::unbounded_channel();
    watcher.events = events;
    let raw = root.join("raw");
    let full = notify::Error::new(notify::ErrorKind::MaxFilesWatch).add_path(raw.clone());
    batches.send((Instant::now(), Err(vec![full]))).unwrap();
    let reached = |setting: &str, what: &str| {
        let current: u64 = fs::read_to_string(format!("/proc/sys/fs/inotify/{setting}"))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        format!(
            "the limit of {current} {what} per user (fs.inotify.{setting}) is reached. Raise \
             it with `sudo sysctl fs.inotify.{setting}={}` and start `fair-witness run` again",
            current * 2
        )
    };

    let next = tokio::time::timeout(FIRST_BATCH, watcher.next()).await;
    let Ok(Err(WatchError::Failed(errors))) = next else {
        panic!("{next:?}");
    };
    assert_eq!(
        errors,
        [format!(
            "could not watch {}, so changes in it go unseen: {}",
            raw.display(),
            reached("max_user_watches", "watched folders")
        )]
    );
    // As starting to watch fails when the system allows no more inotify instances.
    let too_many = notify::Error::io(io::Error::from_raw_os_error(24));
    assert_eq!(
        not_started(too_many, root, RESTART).to_string(),
        format!(
            "could not watch {}: {}",
            root.display(),
            reached("max_user_instances", "inotify instances")
        )
    );
}

#[tokio::test]
async fn reports_an_edited_file_as_changed() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    fs::write(root.join("notes.txt"), "a").unwrap();
    let mut watcher = watch(root);

    fs::write(root.join("notes.txt"), "b").unwrap();

    assert_eq!(
        drain(&mut watcher).await,
        [Change::Changed(PathBuf::from("notes.txt"))]
    );
}

#[tokio::test]
async fn keeps_changes_less_than_the_debounce_apart_in_one_set() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    let debounce = Duration::from_millis(300);
    let mut watcher = FolderWatcher::new(root, debounce).unwrap();

    // The debouncer hands on the first files before the last ones are written.
    let names: Vec<String> = (1..=10).map(|run| format!("run-{run}.csv")).collect();
    for name in &names {
        fs::write(root.join(name), "x").unwrap();
        tokio::time::sleep(debounce / 4).await;
    }

    let set = tokio::time::timeout(FIRST_BATCH, watcher.next()).await;
    assert_eq!(
        set.unwrap().unwrap(),
        names
            .iter()
            .map(|name| Change::Created(PathBuf::from(name)))
            .collect::<Vec<_>>()
    );
}

/// How a folder that a log is appended to every debounce / 10 fared, with the longest time
/// between two of its writes.
struct Appended {
    set: Result<Report, tokio::time::error::Elapsed>,
    waited: Duration,
    longest_gap: Duration,
}

/// Appends to a log until the watcher reports a set, or ten seconds pass. The writer sleeps
/// for `pause` once, as a runner that stops it for a while does.
async fn append_until_a_set_ends(debounce: Duration, pause: Duration) -> Appended {
    use std::io::Write;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    fs::write(root.join("run.log"), "").unwrap();
    let mut watcher = FolderWatcher::new(root, debounce).unwrap();

    let writing = Arc::new(AtomicBool::new(true));
    let writer = std::thread::spawn({
        let log = root.join("run.log");
        let writing = writing.clone();
        // The debouncer holds back the writes to a file that stays open until they pause, so
        // each write opens it again, as `>>` in a shell loop does.
        move || {
            let mut before = Instant::now();
            let mut longest_gap = Duration::ZERO;
            let mut writes = 0;
            while writing.load(Ordering::Relaxed) {
                let mut file = fs::OpenOptions::new().append(true).open(&log).unwrap();
                file.write_all(b"step\n").unwrap();
                let now = Instant::now();
                longest_gap = longest_gap.max(now - before);
                before = now;
                writes += 1;
                std::thread::sleep(debounce / 10);
                if writes == 5 {
                    std::thread::sleep(pause);
                }
            }
            // The gap after the last write counts too, as when the set ended during it.
            longest_gap.max(before.elapsed())
        }
    });
    let started = Instant::now();
    let set = tokio::time::timeout(Duration::from_secs(10), watcher.next()).await;
    let waited = started.elapsed();
    writing.store(false, Ordering::Relaxed);
    let longest_gap = writer.join().unwrap();
    Appended {
        set,
        waited,
        longest_gap,
    }
}

#[tokio::test]
async fn ends_a_set_in_a_folder_that_keeps_changing() {
    let debounce = Duration::from_millis(100);
    // A set ends early when the folder is quiet for a debounce, so a runner that stops the
    // writer for that long fails the test through no fault of the watcher. The writer times
    // its own gaps, and a run with a long one proves nothing and is run again.
    const RUNS: usize = 5;
    for _ in 0..RUNS {
        let Appended {
            set,
            waited,
            longest_gap,
        } = append_until_a_set_ends(debounce, Duration::ZERO).await;
        if longest_gap > debounce / 2 {
            continue;
        }
        assert_eq!(
            set.expect("no set while the folder kept changing").unwrap(),
            [Change::Changed(PathBuf::from("run.log"))]
        );
        assert!(waited >= debounce * LONGEST_SET, "{waited:?}");
        return;
    }
    panic!("the writer stopped for over half a debounce in each of {RUNS} runs");
}

/// What makes `ends_a_set_in_a_folder_that_keeps_changing` run again: a writer that stops
/// for long enough ends the set, and its own gaps say so.
#[tokio::test]
async fn ends_a_set_in_a_folder_that_stops_changing_for_a_while() {
    let debounce = Duration::from_millis(100);

    let run = append_until_a_set_ends(debounce, debounce * 5).await;

    assert!(run.longest_gap > debounce / 2, "{:?}", run.longest_gap);
    assert!(run.waited < debounce * LONGEST_SET, "{:?}", run.waited);
    assert_eq!(
        run.set.unwrap().unwrap(),
        [Change::Changed(PathBuf::from("run.log"))]
    );
}

#[tokio::test]
async fn keeps_a_new_file_in_one_set_while_it_is_written() {
    use std::io::Write;

    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    // Long enough that a busy machine does not pause the writes for that long.
    let debounce = Duration::from_millis(200);
    let mut watcher = FolderWatcher::new(root, debounce).unwrap();

    // As a copy writes a large file, for five debounces, opening it for each write while the
    // session waits for the set. The debouncer drops the writes while it still holds the
    // file's create.
    let writer = std::thread::spawn({
        let video = root.join("interview.mp4");
        move || {
            let started = Instant::now();
            while started.elapsed() < debounce * 5 {
                let mut file = fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&video)
                    .unwrap();
                file.write_all(&[0; 4096]).unwrap();
                drop(file);
                std::thread::sleep(debounce / 10);
            }
        }
    });
    // Long enough for the set to come a few debounces after the writes, and a second one.
    let mut sets = Vec::new();
    while let Ok(set) = tokio::time::timeout(debounce * 10, watcher.next()).await {
        sets.push(set.unwrap());
    }
    writer.join().unwrap();

    assert_eq!(sets, [[Change::Created(PathBuf::from("interview.mp4"))]]);
}

#[tokio::test]
async fn keeps_a_new_file_held_open_in_one_set_while_it_is_written() {
    use std::io::Write;

    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    let debounce = Duration::from_millis(200);
    let mut watcher = FolderWatcher::new(root, debounce).unwrap();

    // As `cp` writes, keeping the file open for five debounces. The debouncer then hands on
    // none of the writes until they pause, while the session waits for the set.
    let writer = std::thread::spawn({
        let path = root.join("interview.mp4");
        move || {
            let mut video = fs::File::create(path).unwrap();
            let started = Instant::now();
            while started.elapsed() < debounce * 5 {
                video.write_all(&[0; 4096]).unwrap();
                std::thread::sleep(debounce / 10);
            }
        }
    });
    let mut sets = Vec::new();
    // Long enough for the set to come a few debounces after the writes, and a second one.
    while let Ok(set) = tokio::time::timeout(debounce * 10, watcher.next()).await {
        sets.push(set.unwrap());
    }
    writer.join().unwrap();

    assert_eq!(sets, [[Change::Created(PathBuf::from("interview.mp4"))]]);
}

#[tokio::test]
async fn counts_writes_to_a_new_file_only_until_its_create_is_handed_on() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    let mut watcher = watch(root);
    let (batches, events) = mpsc::unbounded_channel();
    watcher.events = events;
    fs::write(root.join("results.csv"), "x").unwrap();

    // The watcher handles both batches late, once the file holds the second write. That
    // write came after a pause longer than the debounce, though less than a debounce after
    // the debouncer handed the create on, so it starts a set of its own.
    let start = Instant::now() - DEBOUNCE * 10;
    let event = |kind, time| {
        DebouncedEvent::new(
            notify::Event::new(kind).add_path(root.join("results.csv")),
            time,
        )
    };
    let create = event(EventKind::Create(notify::event::CreateKind::File), start);
    let edit = event(EventKind::Modify(ModifyKind::Any), start + DEBOUNCE * 3 / 2);
    batches.send((start + DEBOUNCE, Ok(vec![create]))).unwrap();
    batches
        .send((start + DEBOUNCE * 3, Ok(vec![edit])))
        .unwrap();

    let first = tokio::time::timeout(FIRST_BATCH, watcher.next()).await;
    let second = tokio::time::timeout(FIRST_BATCH, watcher.next()).await;
    assert_eq!(
        [first.unwrap().unwrap(), second.unwrap().unwrap()],
        [
            [Change::Created(PathBuf::from("results.csv"))],
            [Change::Changed(PathBuf::from("results.csv"))],
        ]
    );
}

#[tokio::test]
async fn ends_a_set_with_a_file_dated_in_the_future_in_time() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    let mut watcher = watch(root);

    // As an archive extracted with the dates it was made with, by a clock that ran ahead.
    let file = fs::File::create(root.join("results.csv")).unwrap();
    file.set_modified(SystemTime::now() + Duration::from_secs(3600))
        .unwrap();
    drop(file);
    let started = Instant::now();
    let set = tokio::time::timeout(FIRST_BATCH, watcher.next()).await;

    assert_eq!(
        set.unwrap().unwrap(),
        [Change::Created(PathBuf::from("results.csv"))]
    );
    assert!(started.elapsed() < DEBOUNCE * 10, "{:?}", started.elapsed());
}

/// The sets `watcher` gives while `write` runs on a thread, until none comes for `wait`.
async fn sets_while(
    watcher: &mut FolderWatcher,
    wait: Duration,
    write: impl FnOnce() + Send + 'static,
) -> Vec<Vec<Change>> {
    let writer = std::thread::spawn(write);
    let mut sets = Vec::new();
    while let Ok(set) = tokio::time::timeout(wait, watcher.next()).await {
        sets.push(set.unwrap());
    }
    writer.join().unwrap();
    sets
}

#[tokio::test]
async fn keeps_a_copy_in_one_set_while_ignored_files_keep_coming() {
    use std::io::Write;

    let root = tempfile::tempdir().unwrap();
    let root = root.path().to_path_buf();
    let debounce = Duration::from_millis(200);
    let mut watcher = FolderWatcher::new(&root, debounce).unwrap();

    // Batches of the ignored files keep coming, so the watcher must look at the copy by the
    // clock, not when the batches pause.
    let sets = sets_while(&mut watcher, debounce * 15, move || {
        let mut copy = fs::File::create(root.join("video.mp4")).unwrap();
        let started = Instant::now();
        let mut swap = 0;
        while started.elapsed() < debounce * 10 {
            copy.write_all(&[0; 4096]).unwrap();
            swap += 1;
            fs::write(root.join(format!(".notes-{swap}.swp")), "x").unwrap();
            std::thread::sleep(debounce / 20);
        }
    })
    .await;

    assert_eq!(sets, [[Change::Created(PathBuf::from("video.mp4"))]]);
}

#[tokio::test]
async fn ends_a_set_once_its_growing_file_is_in_a_cache() {
    use std::io::Write;

    let root = tempfile::tempdir().unwrap();
    let root = root.path().to_path_buf();
    let debounce = Duration::from_millis(200);
    let mut watcher = FolderWatcher::new(&root, debounce).unwrap();

    // The log's folder is tagged as a cache while the log grows, so the log stops counting
    // and the second file, after a pause longer than the debounce, starts a set of its own.
    let sets = sets_while(&mut watcher, debounce * 15, move || {
        fs::write(root.join("results.csv"), "x").unwrap();
        fs::create_dir(root.join("data")).unwrap();
        let mut log = fs::File::create(root.join("data/run.log")).unwrap();
        let started = Instant::now();
        let (mut tagged, mut second) = (false, false);
        while started.elapsed() < debounce * 10 {
            if !tagged && started.elapsed() > debounce * 5 / 2 {
                fs::write(root.join("data/CACHEDIR.TAG"), CARGO_TAG).unwrap();
                tagged = true;
            }
            if !second && started.elapsed() > debounce * 6 {
                fs::write(root.join("notes.txt"), "y").unwrap();
                second = true;
            }
            log.write_all(b"step\n").unwrap();
            std::thread::sleep(debounce / 10);
        }
    })
    .await;

    assert_eq!(sets.len(), 2, "{sets:?}");
    assert_eq!(sets[1], [Change::Created(PathBuf::from("notes.txt"))]);
}

#[tokio::test]
async fn keeps_a_file_in_one_set_when_its_folder_is_renamed_while_it_is_written() {
    use std::io::Write;

    let root = tempfile::tempdir().unwrap();
    let root = root.path().to_path_buf();
    let debounce = Duration::from_millis(200);
    let mut watcher = FolderWatcher::new(&root, debounce).unwrap();

    // The writes go on through the open file after its folder gets another name.
    let sets = sets_while(&mut watcher, debounce * 15, move || {
        fs::create_dir(root.join("data")).unwrap();
        let mut log = fs::File::create(root.join("data/run.log")).unwrap();
        let started = Instant::now();
        let mut renamed = false;
        while started.elapsed() < debounce * 10 {
            if !renamed && started.elapsed() > debounce * 5 / 2 {
                fs::rename(root.join("data"), root.join("runs")).unwrap();
                renamed = true;
            }
            log.write_all(b"step\n").unwrap();
            std::thread::sleep(debounce / 10);
        }
    })
    .await;

    assert_eq!(sets.len(), 1, "{sets:?}");
}

#[tokio::test]
async fn keeps_a_file_in_one_set_when_its_existing_folder_is_renamed_while_it_grows() {
    use std::io::Write;

    let root = tempfile::tempdir().unwrap();
    let root = root.path().to_path_buf();
    fs::create_dir(root.join("data")).unwrap();
    fs::write(root.join("data/run.log"), "start\n").unwrap();
    let debounce = Duration::from_millis(200);
    let mut watcher = FolderWatcher::new(&root, debounce).unwrap();

    // The log grows through its open file before and after its folder gets another name.
    let sets = sets_while(&mut watcher, debounce * 15, move || {
        let mut log = fs::OpenOptions::new()
            .append(true)
            .open(root.join("data/run.log"))
            .unwrap();
        let started = Instant::now();
        let mut renamed = false;
        while started.elapsed() < debounce * 10 {
            if !renamed && started.elapsed() > debounce * 5 / 2 {
                fs::rename(root.join("data"), root.join("runs")).unwrap();
                renamed = true;
            }
            log.write_all(b"step\n").unwrap();
            std::thread::sleep(debounce / 10);
        }
    })
    .await;

    assert_eq!(sets.len(), 1, "{sets:?}");
}

#[tokio::test]
async fn keeps_a_file_sized_in_advance_in_one_set_while_it_is_written() {
    use std::io::{Seek, SeekFrom, Write};

    let root = tempfile::tempdir().unwrap();
    let root = root.path().to_path_buf();
    let debounce = Duration::from_millis(200);
    let mut watcher = FolderWatcher::new(&root, debounce).unwrap();

    // As a download that sets the file's size first and then fills it in, so the size never
    // changes while it is written.
    let sets = sets_while(&mut watcher, debounce * 15, move || {
        let mut file = fs::File::create(root.join("reads.fastq.gz")).unwrap();
        file.set_len(1 << 20).unwrap();
        let started = Instant::now();
        let mut offset = 0;
        while started.elapsed() < debounce * 8 {
            file.seek(SeekFrom::Start(offset)).unwrap();
            file.write_all(&[1; 4096]).unwrap();
            offset = (offset + 4096) % (1 << 20);
            std::thread::sleep(debounce / 10);
        }
    })
    .await;

    assert_eq!(sets, [[Change::Created(PathBuf::from("reads.fastq.gz"))]]);
}

#[tokio::test]
async fn keeps_no_set_open_for_a_file_that_is_only_touched() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path().to_path_buf();
    let debounce = Duration::from_millis(200);
    let mut watcher = FolderWatcher::new(&root, debounce).unwrap();

    // A new time alone writes nothing, so the second file, after a pause longer than the
    // debounce, starts a set of its own.
    let sets = sets_while(&mut watcher, debounce * 15, move || {
        fs::write(root.join("notes.txt"), "x").unwrap();
        let started = Instant::now();
        let mut second = false;
        while started.elapsed() < debounce * 8 {
            if !second && started.elapsed() > debounce * 6 {
                fs::write(root.join("results.csv"), "y").unwrap();
                second = true;
            }
            // Both times, as `touch` sets them, which the kernel reports as a change to
            // the file's metadata, not as a write.
            let now = SystemTime::now();
            let times = fs::FileTimes::new().set_accessed(now).set_modified(now);
            let notes = fs::File::open(root.join("notes.txt")).unwrap();
            notes.set_times(times).unwrap();
            std::thread::sleep(debounce / 10);
        }
    })
    .await;

    assert_eq!(
        sets,
        [
            [Change::Created(PathBuf::from("notes.txt"))],
            [Change::Created(PathBuf::from("results.csv"))],
        ]
    );
}

#[tokio::test]
async fn starts_a_new_set_for_a_write_after_a_pause() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    let debounce = Duration::from_millis(200);
    let mut watcher = FolderWatcher::new(root, debounce).unwrap();

    // The second write comes while the first set is still held, but after the folder was
    // quiet for longer than a debounce, so looking at the file must not join them.
    let writer = std::thread::spawn({
        let path = root.join("notes.txt");
        move || {
            fs::write(&path, "a").unwrap();
            std::thread::sleep(debounce * 3 / 2);
            fs::write(&path, "b").unwrap();
        }
    });
    let mut sets = Vec::new();
    while let Ok(set) = tokio::time::timeout(debounce * 10, watcher.next()).await {
        sets.push(set.unwrap());
    }
    writer.join().unwrap();

    assert_eq!(
        sets,
        [
            [Change::Created(PathBuf::from("notes.txt"))],
            [Change::Changed(PathBuf::from("notes.txt"))],
        ]
    );
}

#[tokio::test]
async fn reports_a_file_replaced_by_a_rename_as_changed() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    let outside = tempfile::tempdir().unwrap();
    for name in ["saved.csv", "moved.csv"] {
        fs::write(root.join(name), "a").unwrap();
    }
    let mut watcher = watch(root);

    // As `sed -i` saves: it reads the old file, writes a new one and renames that over it.
    fs::read(root.join("saved.csv")).unwrap();
    fs::write(root.join(".saved.csv.tmp"), "b").unwrap();
    fs::rename(root.join(".saved.csv.tmp"), root.join("saved.csv")).unwrap();
    // As a file manager replaces a file with one moved in from elsewhere.
    fs::write(outside.path().join("moved.csv"), "b").unwrap();
    fs::rename(outside.path().join("moved.csv"), root.join("moved.csv")).unwrap();

    let mut changes = drain(&mut watcher).await;
    changes.sort_by(|a, b| a.path().cmp(b.path()));
    assert_eq!(
        changes,
        ["moved.csv", "saved.csv"].map(|name| Change::Changed(PathBuf::from(name)))
    );
}

#[tokio::test]
async fn reports_a_file_renamed_over_another_as_replacing_it() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    for name in ["draft.csv", "final.csv", "old.csv", "new.csv", "notes.csv"] {
        fs::write(root.join(name), name).unwrap();
    }
    let mut watcher = watch(root);

    // Once with events of its own on the file that is replaced, and once without.
    fs::read(root.join("final.csv")).unwrap();
    fs::rename(root.join("draft.csv"), root.join("final.csv")).unwrap();
    fs::rename(root.join("new.csv"), root.join("old.csv")).unwrap();
    // From a name the watcher leaves out, as an editor's backup.
    fs::write(root.join("notes.csv~"), "b").unwrap();
    tokio::time::sleep(DEBOUNCE * 2).await;
    fs::rename(root.join("notes.csv~"), root.join("notes.csv")).unwrap();

    let mut changes = drain(&mut watcher).await;
    changes.sort_by_key(|change| format!("{change:?}"));
    let path = PathBuf::from;
    assert_eq!(
        changes,
        [
            Change::Changed(path("final.csv")),
            Change::Changed(path("notes.csv")),
            Change::Changed(path("old.csv")),
            Change::Renamed {
                from: path("draft.csv"),
                to: path("final.csv"),
            },
            Change::Renamed {
                from: path("new.csv"),
                to: path("old.csv"),
            },
        ]
    );
}

#[tokio::test]
async fn reports_a_swap_through_a_temporary_name_as_two_renames() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    for name in ["site-a.csv", "site-b.csv"] {
        fs::write(root.join(name), name).unwrap();
    }
    let mut watcher = watch(root);

    fs::rename(root.join("site-a.csv"), root.join("swap.tmp")).unwrap();
    fs::rename(root.join("site-b.csv"), root.join("site-a.csv")).unwrap();
    fs::rename(root.join("swap.tmp"), root.join("site-b.csv")).unwrap();

    let mut changes = drain(&mut watcher).await;
    changes.sort_by_key(|change| format!("{change:?}"));
    let path = PathBuf::from;
    assert_eq!(
        changes,
        [
            Change::Renamed {
                from: path("site-a.csv"),
                to: path("site-b.csv"),
            },
            Change::Renamed {
                from: path("site-b.csv"),
                to: path("site-a.csv"),
            },
        ]
    );
}

#[tokio::test]
async fn keeps_a_new_folder_in_one_set_while_it_fills() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    let debounce = Duration::from_millis(100);
    let mut watcher = FolderWatcher::new(root, debounce).unwrap();

    // As a slow unzip or a download into a new folder. Walking the folder when it appears
    // finds the first files before their creates come, and those creates still show that
    // the folder is busy.
    let writer = std::thread::spawn({
        let folder = root.join("stream");
        move || {
            fs::create_dir(&folder).unwrap();
            for i in 0..80 {
                fs::write(folder.join(format!("f-{i:02}.csv")), "x").unwrap();
                std::thread::sleep(debounce / 8);
            }
        }
    });
    let mut sets = Vec::new();
    // Long enough for the set to come after ten debounces of writes, and a second one.
    while let Ok(set) = tokio::time::timeout(debounce * 20, watcher.next()).await {
        sets.push(set.unwrap());
    }
    writer.join().unwrap();

    assert_eq!(sets.len(), 1, "{sets:?}");
    assert_eq!(created(&sets[0]).len(), 81);
}

#[tokio::test]
async fn reports_a_file_as_deleted_when_the_file_renamed_over_it_moves_on() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    // A folder whose name sorts before the files, which the look for what is missing skips.
    write(root, "a/notes.csv", "n");
    for name in ["read.csv", "unread.csv"] {
        fs::write(root.join(name), "old").unwrap();
        fs::write(root.join(format!("{name}.new~")), "new").unwrap();
    }
    let mut watcher = watch(root);

    // A backup is renamed over a file the watcher knows and moves on to another backup name,
    // all within a debounce, once after something read the file and once without. Both
    // backup names are ignored, so only the file the watcher knew is left to report, and it
    // is gone. The debouncer joins the renames into one between the backup names and says
    // that the file is gone only when it has events of its own, from a read in the same
    // debounce, which can also come in an earlier batch.
    fs::read(root.join("read.csv")).unwrap();
    for name in ["read.csv", "unread.csv"] {
        fs::rename(root.join(format!("{name}.new~")), root.join(name)).unwrap();
        fs::rename(root.join(name), root.join(format!("{name}.old~"))).unwrap();
    }

    let mut changes = drain(&mut watcher).await;
    changes.sort_by_key(|change| format!("{change:?}"));
    assert_eq!(
        changes,
        ["read.csv", "unread.csv"].map(|name| Change::Deleted(PathBuf::from(name)))
    );
}

#[tokio::test]
async fn reports_a_replaced_file_where_its_folder_went() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    for name in ["read.csv", "unread.csv"] {
        write(root, &format!("data/{name}"), "old");
        write(root, &format!("data/{name}~"), "new");
    }
    let mut watcher = watch(root);

    // A backup is renamed over a file the watcher knows, once after something read it and
    // once without, and the folder gets another name, all within a debounce. Either way the
    // file changed where it was, and the folder's rename takes it along.
    fs::read(root.join("data/read.csv")).unwrap();
    for name in ["read.csv", "unread.csv"] {
        let file = root.join("data").join(name);
        fs::rename(file.with_file_name(format!("{name}~")), file).unwrap();
    }
    fs::rename(root.join("data"), root.join("renamed")).unwrap();

    let mut changes = drain(&mut watcher).await;
    changes.sort_by_key(|change| format!("{change:?}"));
    let path = PathBuf::from;
    assert_eq!(
        changes,
        [
            Change::Changed(path("data/read.csv")),
            Change::Changed(path("data/unread.csv")),
            Change::Renamed {
                from: path("data"),
                to: path("renamed"),
            },
        ]
    );
}

#[cfg(unix)]
#[tokio::test]
async fn reports_a_file_replaced_by_a_link_that_points_nowhere_as_changed() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    for name in ["read.csv", "unread.csv"] {
        fs::write(root.join(name), "x").unwrap();
    }
    for name in ["read.csv~", "unread.csv~"] {
        std::os::unix::fs::symlink(root.join("nowhere"), root.join(name)).unwrap();
    }
    let mut watcher = watch(root);

    // Once with events of its own on the file that is replaced, and once without.
    fs::read(root.join("read.csv")).unwrap();
    fs::rename(root.join("read.csv~"), root.join("read.csv")).unwrap();
    fs::rename(root.join("unread.csv~"), root.join("unread.csv")).unwrap();

    let mut changes = drain(&mut watcher).await;
    changes.sort_by_key(|change| format!("{change:?}"));
    assert_eq!(
        changes,
        ["read.csv", "unread.csv"].map(|name| Change::Changed(PathBuf::from(name)))
    );
}

#[tokio::test]
async fn keeps_a_new_file_where_a_replaced_one_moved_away_from() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    write(root, "data/b.csv", "b");
    write(root, "data/a.csv~", "a");
    let mut watcher = watch(root);

    // The replaced file moves away with its folder, and a new folder of that name gets a new
    // file of that name, all within a debounce. The new file is another one.
    fs::read(root.join("data/b.csv")).unwrap();
    fs::rename(root.join("data/a.csv~"), root.join("data/b.csv")).unwrap();
    fs::rename(root.join("data"), root.join("renamed")).unwrap();
    write(root, "data/b.csv", "new");

    let mut changes = drain(&mut watcher).await;
    changes.sort_by_key(|change| format!("{change:?}"));
    let path = PathBuf::from;
    assert_eq!(
        changes,
        [
            Change::Changed(path("data/b.csv")),
            Change::Created(path("data")),
            Change::Created(path("data/b.csv")),
            Change::Renamed {
                from: path("data"),
                to: path("renamed"),
            },
        ]
    );
}

#[tokio::test]
async fn reports_a_file_renamed_over_another_as_replacing_it_when_its_name_is_reused() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    for name in ["draft.csv", "final.csv"] {
        fs::write(root.join(name), name).unwrap();
    }
    let mut watcher = watch(root);

    // The draft replaces the final version, and a new draft starts right away.
    fs::rename(root.join("draft.csv"), root.join("final.csv")).unwrap();
    fs::write(root.join("draft.csv"), "next").unwrap();

    let mut changes = drain(&mut watcher).await;
    changes.sort_by_key(|change| format!("{change:?}"));
    let path = PathBuf::from;
    assert_eq!(
        changes,
        [
            Change::Changed(path("final.csv")),
            Change::Created(path("draft.csv")),
            Change::Renamed {
                from: path("draft.csv"),
                to: path("final.csv"),
            },
        ]
    );
}

#[tokio::test]
async fn tells_a_replacement_from_a_swap_whatever_batches_their_renames_come_in() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    for name in ["draft.csv", "final.csv", "site-a.csv", "site-b.csv"] {
        fs::write(root.join(name), name).unwrap();
    }
    let mut watcher = watch(root);
    let (batches, events) = mpsc::unbounded_channel();
    watcher.events = events;

    // The draft replaces the final version and a new draft starts, and two sites swap names
    // through a temporary one.
    fs::rename(root.join("draft.csv"), root.join("final.csv")).unwrap();
    fs::write(root.join("draft.csv"), "next").unwrap();
    fs::rename(root.join("site-a.csv"), root.join("swap.tmp")).unwrap();
    fs::rename(root.join("site-b.csv"), root.join("site-a.csv")).unwrap();
    fs::rename(root.join("swap.tmp"), root.join("site-b.csv")).unwrap();
    // The debouncer joins the swap into two renames. Its tick can hand on the rename onto the
    // final version before the new draft's create, and the swap's renames one at a time, so
    // that the first batch alone cannot tell the replacement from the swap.
    let start = Instant::now() - DEBOUNCE * 10;
    let event = |kind, names: &[&str], quarters: u32| {
        let event = names.iter().fold(notify::Event::new(kind), |event, name| {
            event.add_path(root.join(name))
        });
        DebouncedEvent::new(event, start + DEBOUNCE * quarters / 4)
    };
    let rename = EventKind::Modify(ModifyKind::Name(RenameMode::Both));
    let create = EventKind::Create(notify::event::CreateKind::File);
    for batch in [
        vec![
            event(rename, &["draft.csv", "final.csv"], 0),
            event(rename, &["site-a.csv", "site-b.csv"], 0),
        ],
        vec![
            event(create, &["draft.csv"], 1),
            event(rename, &["site-b.csv", "site-a.csv"], 1),
        ],
    ] {
        batches.send((Instant::now(), Ok(batch))).unwrap();
    }

    let path = PathBuf::from;
    assert_eq!(
        watcher.next().await.unwrap(),
        [
            Change::Renamed {
                from: path("draft.csv"),
                to: path("final.csv"),
            },
            Change::Renamed {
                from: path("site-a.csv"),
                to: path("site-b.csv"),
            },
            Change::Created(path("draft.csv")),
            Change::Renamed {
                from: path("site-b.csv"),
                to: path("site-a.csv"),
            },
            Change::Changed(path("final.csv")),
        ]
    );
}

#[tokio::test]
async fn keeps_a_rename_whose_event_comes_after_a_change_beside_it() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    fs::write(root.join("notes.csv"), "a").unwrap();
    let mut watcher = watch(root);
    let (batches, events) = mpsc::unbounded_channel();
    watcher.events = events;

    fs::write(root.join("results.csv"), "x").unwrap();
    fs::rename(root.join("notes.csv"), root.join("notes-2026.csv")).unwrap();
    // The new file's create comes in a batch before the rename, when notes.csv is already
    // gone from the folder.
    let start = Instant::now() - DEBOUNCE * 10;
    let create = notify::Event::new(EventKind::Create(notify::event::CreateKind::File))
        .add_path(root.join("results.csv"));
    let rename = notify::Event::new(EventKind::Modify(ModifyKind::Name(RenameMode::Both)))
        .add_path(root.join("notes.csv"))
        .add_path(root.join("notes-2026.csv"));
    for batch in [
        DebouncedEvent::new(create, start),
        DebouncedEvent::new(rename, start + DEBOUNCE / 4),
    ] {
        batches.send((Instant::now(), Ok(vec![batch]))).unwrap();
    }

    assert_eq!(
        watcher.next().await.unwrap(),
        [
            Change::Created(PathBuf::from("results.csv")),
            Change::Renamed {
                from: PathBuf::from("notes.csv"),
                to: PathBuf::from("notes-2026.csv"),
            },
        ]
    );
}

#[tokio::test]
async fn sorts_changes_into_sets_by_when_the_files_were_written() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    for name in ["a.csv", "b.csv", "c.csv"] {
        fs::write(root.join(name), "a").unwrap();
    }
    let mut watcher = watch(root);
    let (batches, events) = mpsc::unbounded_channel();
    watcher.events = events;

    // These all waited in the channel, as while the watcher handles a large batch.
    let start = Instant::now() - DEBOUNCE * 10;
    let event = |kind, name: &str, quarters: u32| {
        let event = notify::Event::new(kind).add_path(root.join(name));
        DebouncedEvent::new(event, start + DEBOUNCE * quarters / 4)
    };
    let edit = EventKind::Modify(ModifyKind::Any);
    let read = EventKind::Access(notify::event::AccessKind::Read);
    for batch in [
        vec![event(edit, "a.csv", 0)],
        vec![event(edit, "b.csv", 2)],
        // A debounce and a half after the last edit, so c.csv starts the next set even
        // though b.csv was read before a debounce had passed.
        vec![event(read, "b.csv", 5), event(edit, "c.csv", 8)],
    ] {
        batches.send((Instant::now(), Ok(batch))).unwrap();
    }

    assert_eq!(
        watcher.next().await.unwrap(),
        ["a.csv", "b.csv"].map(|name| Change::Changed(PathBuf::from(name)))
    );
    assert_eq!(
        watcher.next().await.unwrap(),
        [Change::Changed(PathBuf::from("c.csv"))]
    );
}

#[tokio::test]
async fn lists_a_file_written_again_in_a_set_once() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    fs::write(root.join("notes.txt"), "a").unwrap();
    let mut watcher = watch(root);
    let (batches, events) = mpsc::unbounded_channel();
    watcher.events = events;
    fs::write(root.join("results.csv"), "x").unwrap();

    let start = Instant::now() - DEBOUNCE * 10;
    let event = |kind, name: &str, time| {
        DebouncedEvent::new(notify::Event::new(kind).add_path(root.join(name)), time)
    };
    let create = EventKind::Create(notify::event::CreateKind::File);
    let edit = EventKind::Modify(ModifyKind::Any);
    for batch in [
        vec![
            event(create, "results.csv", start),
            event(edit, "notes.txt", start),
        ],
        vec![
            event(edit, "results.csv", start + DEBOUNCE / 2),
            event(edit, "notes.txt", start + DEBOUNCE / 2),
        ],
    ] {
        batches.send((Instant::now(), Ok(batch))).unwrap();
    }

    assert_eq!(
        watcher.next().await.unwrap(),
        [
            Change::Created(PathBuf::from("results.csv")),
            Change::Changed(PathBuf::from("notes.txt")),
        ]
    );
}
