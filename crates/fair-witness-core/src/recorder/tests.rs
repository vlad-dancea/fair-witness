#![cfg(target_os = "linux")]

use std::fs;
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

use super::*;

const PATIENCE: Duration = Duration::from_secs(10);

fn recording(root: &Path) -> Recording {
    Recording::of(&Project::new(root.to_path_buf()))
}

fn recorder(root: &Path) -> Recorder {
    Recorder::new(recording(root), "1.2.3")
}

/// Fills the recording with `alive` lines up to at most `bytes`, less than one line short.
fn fill(root: &Path, bytes: u64) {
    let time: jiff::Timestamp = "2026-12-03T10:00:00Z".parse().unwrap();
    let mut line = serde_json::to_string(&Line {
        time,
        session: time,
        record: Record::Alive,
    })
    .unwrap();
    line.push('\n');
    let events = recording(root).events();
    fs::create_dir_all(events.parent().unwrap()).unwrap();
    fs::write(events, line.repeat(bytes as usize / line.len())).unwrap();
}

/// Every line of the recording, which all have to read as lines.
fn lines(root: &Path) -> Vec<Line> {
    fs::read_to_string(recording(root).events())
        .unwrap_or_default()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap_or_else(|e| panic!("{line}: {e}")))
        .collect()
}

type Seen = (EventName, String, Entry, Option<u64>);

fn events(lines: &[Line]) -> Vec<Seen> {
    lines
        .iter()
        .filter_map(|line| match &line.record {
            Record::Event {
                event,
                path,
                entry,
                size,
                ..
            } => Some((*event, path.clone(), *entry, *size)),
            _ => None,
        })
        .collect()
}

fn wait_for(root: &Path, done: impl Fn(&[Seen]) -> bool) -> Vec<Line> {
    let deadline = Instant::now() + PATIENCE;
    loop {
        let lines = lines(root);
        if done(&events(&lines)) {
            return lines;
        }
        assert!(
            Instant::now() < deadline,
            "not in time: {:#?}",
            events(&lines)
        );
        thread::sleep(Duration::from_millis(20));
    }
}

fn stop(running: Running) -> StopReason {
    running.stopper.stop();
    running.ended.join().unwrap().unwrap()
}

fn of(events: &[Seen], path: &str) -> Vec<Seen> {
    events
        .iter()
        .filter(|seen| seen.1 == path)
        .cloned()
        .collect()
}

fn names(events: &[Seen], path: &str) -> Vec<EventName> {
    of(events, path).iter().map(|seen| seen.0).collect()
}

#[test]
fn records_a_file_that_lives_for_milliseconds_and_the_names_of_a_rename() {
    let root = tempfile::tempdir().unwrap();
    let running = recorder(root.path()).start().unwrap();

    fs::write(root.path().join("brief.tmp"), "").unwrap();
    fs::remove_file(root.path().join("brief.tmp")).unwrap();
    fs::write(root.path().join("a.csv"), "1,2\n").unwrap();
    fs::rename(root.path().join("a.csv"), root.path().join("b.csv")).unwrap();
    let lines = wait_for(root.path(), |events| {
        !of(events, "b.csv").is_empty()
            && names(events, "brief.tmp").contains(&EventName::CloseWrite)
    });
    stop(running);

    let events = events(&lines);
    let brief = of(&events, "brief.tmp");
    // A child process that a test running alongside starts holds a copy of each open file until
    // it starts its program, so the system can report the last close after the removal.
    let opened_and_removed: Vec<_> = brief
        .iter()
        .filter(|seen| seen.0 != EventName::CloseWrite)
        .cloned()
        .collect();
    assert_eq!(opened_and_removed.len(), 2, "{brief:#?}");
    assert_eq!(opened_and_removed[0].0, EventName::CreateFile);
    assert_eq!(
        opened_and_removed[1],
        (
            EventName::RemoveFile,
            "brief.tmp".to_string(),
            Entry::Gone,
            None
        )
    );
    assert_eq!(brief.len(), 3, "{brief:#?}");
    let renamed: Vec<_> = lines
        .iter()
        .filter_map(|line| match &line.record {
            Record::Event {
                event: event @ (EventName::RenameFrom | EventName::RenameTo),
                path,
                entry,
                size,
                tracker,
                ..
            } => Some((*event, path.as_str(), *entry, *size, tracker.is_some())),
            _ => None,
        })
        .collect();
    assert_eq!(
        renamed,
        [
            (EventName::RenameFrom, "a.csv", Entry::Gone, None, true),
            (EventName::RenameTo, "b.csv", Entry::File, Some(4), true),
        ]
    );
}

#[test]
fn records_what_the_live_watcher_skips_but_not_its_own_files() {
    let root = tempfile::tempdir().unwrap();
    fs::create_dir_all(root.path().join("node_modules")).unwrap();
    fs::create_dir_all(root.path().join(".git")).unwrap();
    let running = recorder(root.path()).start().unwrap();

    fs::write(root.path().join("node_modules/x.js"), "x").unwrap();
    fs::write(root.path().join(".git/HEAD"), "ref").unwrap();
    fs::write(root.path().join(".fair-witness/ignore"), "*.log\n").unwrap();
    fs::write(root.path().join("last"), "").unwrap();
    let lines = wait_for(root.path(), |events| {
        !of(events, "last").is_empty()
            && ["node_modules/x.js", ".git/HEAD"]
                .iter()
                .all(|path| names(events, path).contains(&EventName::CloseWrite))
    });
    stop(running);

    let events = events(&lines);
    let written = [
        EventName::CreateFile,
        EventName::Write,
        EventName::CloseWrite,
    ];
    assert_eq!(names(&events, "node_modules/x.js"), written);
    assert_eq!(names(&events, ".git/HEAD"), written);
    let own: Vec<_> = events
        .iter()
        .filter(|seen| seen.1.contains(".fair-witness"))
        .collect();
    assert_eq!(own, [] as [&Seen; 0]);
}

#[test]
fn records_the_files_of_a_new_folder_and_of_a_folder_moved_in() {
    let root = tempfile::tempdir().unwrap();
    let elsewhere = tempfile::tempdir_in(root.path().parent().unwrap()).unwrap();
    fs::create_dir_all(elsewhere.path().join("moved/deep")).unwrap();
    fs::write(elsewhere.path().join("moved/deep/old.csv"), "1").unwrap();
    let running = recorder(root.path()).start().unwrap();

    fs::create_dir_all(root.path().join("new/sub")).unwrap();
    fs::write(root.path().join("new/sub/early.csv"), "12").unwrap();
    fs::rename(elsewhere.path().join("moved"), root.path().join("moved")).unwrap();
    wait_for(root.path(), |events| !of(events, "moved").is_empty());
    fs::write(root.path().join("moved/deep/later.csv"), "123").unwrap();
    let lines = wait_for(root.path(), |events| {
        names(events, "moved/deep/later.csv").contains(&EventName::CloseWrite)
            && !of(events, "new/sub/early.csv").is_empty()
    });
    stop(running);

    let events = events(&lines);
    // The file comes as an event if the folder's watch was in place in time, or else as found.
    let early = of(&events, "new/sub/early.csv");
    assert!(
        early
            .iter()
            .any(|seen| matches!(seen.0, EventName::Found | EventName::CreateFile)),
        "{events:#?}"
    );
    assert_eq!(names(&events, "moved"), [EventName::RenameTo]);
    assert_eq!(names(&events, "moved/deep"), [EventName::Found]);
    assert_eq!(
        of(&events, "moved/deep/old.csv"),
        [(
            EventName::Found,
            "moved/deep/old.csv".to_string(),
            Entry::File,
            Some(1)
        )]
    );
    assert_eq!(
        names(&events, "moved/deep/later.csv"),
        [
            EventName::CreateFile,
            EventName::Write,
            EventName::CloseWrite
        ]
    );
}

#[test]
fn records_a_folder_it_cannot_watch_as_a_gap_and_watches_the_rest() {
    use std::os::unix::fs::PermissionsExt;

    let root = tempfile::tempdir().unwrap();
    let private = root.path().join("private");
    fs::create_dir(&private).unwrap();
    fs::create_dir(root.path().join("open")).unwrap();
    fs::set_permissions(&private, fs::Permissions::from_mode(0o000)).unwrap();
    if fs::read_dir(&private).is_ok() {
        // Running as root, which reads any folder.
        return;
    }
    let running = recorder(root.path()).start().unwrap();

    fs::write(root.path().join("open/data.csv"), "").unwrap();
    let lines = wait_for(root.path(), |events| {
        !of(events, "open/data.csv").is_empty()
    });
    stop(running);
    fs::set_permissions(&private, fs::Permissions::from_mode(0o755)).unwrap();

    let gaps: Vec<_> = lines
        .iter()
        .filter(|line| matches!(line.record, Record::Gap { .. }))
        .map(|line| &line.record)
        .collect();
    assert_eq!(
        gaps,
        [&Record::Gap {
            reason: GapReason::Unwatched,
            path: Some("private".to_string()),
            message: "Permission denied (os error 13)".to_string(),
        }]
    );
}

/// The `marker` lines of each session in the recording, with the session's place.
fn markers(lines: &[Line]) -> Vec<(usize, String)> {
    let mut sessions = 0;
    let mut markers = Vec::new();
    for line in lines {
        match &line.record {
            Record::Start { .. } => sessions += 1,
            Record::Marker { path } => markers.push((sessions, path.clone())),
            _ => {}
        }
    }
    // The walk lists folders in the order the system gives.
    markers.sort();
    markers
}

#[test]
fn names_each_marker_there_when_a_session_starts_before_any_event() {
    use std::os::unix::fs::symlink;

    let root = tempfile::tempdir().unwrap();
    let tagged = b"Signature: 8a477f597d28d172789f06886806bc55\n# a cache tag\n";
    for folder in ["env", "target", "fake", "data/pyvenv.cfg", "linked", "late"] {
        fs::create_dir_all(root.path().join(folder)).unwrap();
    }
    fs::write(root.path().join("env/pyvenv.cfg"), "home = /usr/bin\n").unwrap();
    fs::write(root.path().join("target/CACHEDIR.TAG"), tagged).unwrap();
    fs::write(root.path().join("fake/CACHEDIR.TAG"), "no signature").unwrap();
    symlink(
        root.path().join("env/pyvenv.cfg"),
        root.path().join("linked/pyvenv.cfg"),
    )
    .unwrap();
    fs::create_dir_all(root.path().join(".fair-witness/cache")).unwrap();
    fs::write(root.path().join(".fair-witness/cache/CACHEDIR.TAG"), tagged).unwrap();

    let first = recorder(root.path()).start().unwrap();
    fs::write(root.path().join("late/pyvenv.cfg"), "").unwrap();
    wait_for(root.path(), |events| {
        names(events, "late/pyvenv.cfg").contains(&EventName::CloseWrite)
    });
    stop(first);
    let second = recorder(root.path()).start().unwrap();
    stop(second);

    let lines = lines(root.path());
    assert_eq!(
        markers(&lines),
        [
            (1, "env/pyvenv.cfg".to_string()),
            (1, "target/CACHEDIR.TAG".to_string()),
            (2, "env/pyvenv.cfg".to_string()),
            (2, "late/pyvenv.cfg".to_string()),
            (2, "target/CACHEDIR.TAG".to_string()),
        ]
    );
    let records: Vec<_> = lines.iter().map(|line| line.record.name()).collect();
    let first_event = records.iter().position(|name| *name == "event").unwrap();
    assert_eq!(
        records[..first_event],
        ["start", "marker", "marker"],
        "{records:?}"
    );
}

#[test]
fn writes_no_gap_for_a_folder_that_is_gone_before_its_walk() {
    let root = tempfile::tempdir().unwrap();
    let (mut session, _stopper) = recorder(root.path()).open().unwrap();
    fs::write(root.path().join("now_a_file"), "").unwrap();

    session
        .walk(root.path().join("brief"), Writes::Nothing)
        .unwrap();
    session
        .walk(root.path().join("brief"), Writes::Found)
        .unwrap();
    session
        .walk(root.path().join("now_a_file"), Writes::Nothing)
        .unwrap();
    session.writer.flush().unwrap();

    let records: Vec<_> = lines(root.path())
        .into_iter()
        .map(|line| line.record.name())
        .collect();
    assert_eq!(records, ["start"]);
}

#[test]
fn appends_each_session_after_a_line_cut_short() {
    let root = tempfile::tempdir().unwrap();
    let first = recorder(root.path()).start().unwrap();
    assert_eq!(stop(first), StopReason::Stopped);
    let events = recording(root.path()).events();
    let mut cut = fs::read(&events).unwrap();
    cut.extend_from_slice(br#"{"time":"2026-"#);
    fs::write(&events, cut).unwrap();
    // A session is named by its start to the millisecond, and a new process takes longer than
    // that to start.
    thread::sleep(Duration::from_millis(2));

    let second = recorder(root.path()).start().unwrap();
    assert_eq!(stop(second), StopReason::Stopped);

    let text = fs::read_to_string(&events).unwrap();
    let (lines, bad): (Vec<_>, Vec<_>) = text
        .lines()
        .map(|line| serde_json::from_str::<Line>(line).map_err(|_| line))
        .partition(Result::is_ok);
    assert_eq!(bad, [Err(r#"{"time":"2026-"#)]);
    let lines: Vec<Line> = lines.into_iter().map(Result::unwrap).collect();
    let sessions: Vec<_> = lines
        .iter()
        .filter(|line| matches!(line.record, Record::Start { .. } | Record::Stop { .. }))
        .map(|line| (line.time == line.session, &line.record))
        .collect();
    let Record::Start { storage, .. } = &lines[0].record else {
        panic!("{:?} is not a start line", lines[0]);
    };
    let start = Record::Start {
        format: FORMAT,
        version: "1.2.3".to_string(),
        os: "linux".to_string(),
        backend: "inotify".to_string(),
        storage: storage.clone(),
    };
    let stopped = Record::Stop {
        reason: StopReason::Stopped,
    };
    assert_eq!(
        sessions,
        [
            (true, &start),
            (false, &stopped),
            (true, &start),
            (false, &stopped)
        ]
    );
    let first = lines.first().unwrap().session;
    let last = lines.last().unwrap().session;
    assert!(first < last);
}

#[test]
fn says_it_is_alive_and_stops_when_the_folder_goes() {
    let parent = tempfile::tempdir().unwrap();
    let root = parent.path().join("project");
    fs::create_dir(&root).unwrap();
    let running = recorder(&root)
        .alive_every(Duration::from_millis(50))
        .start()
        .unwrap();
    let log = parent.path().join("events.jsonl");
    let recording = recording(&root);
    let deadline = Instant::now() + PATIENCE;
    while !fs::read_to_string(recording.events())
        .unwrap()
        .contains(r#""record":"alive""#)
    {
        assert!(Instant::now() < deadline, "no alive line in time");
        thread::sleep(Duration::from_millis(20));
    }

    fs::rename(recording.events(), &log).unwrap();
    fs::remove_dir_all(&root).unwrap();

    assert_eq!(
        running.ended.join().unwrap().unwrap(),
        StopReason::FolderGone
    );
    let last: Line =
        serde_json::from_str(fs::read_to_string(&log).unwrap().lines().last().unwrap()).unwrap();
    assert_eq!(
        last.record,
        Record::Stop {
            reason: StopReason::FolderGone
        }
    );
}

#[test]
fn records_what_is_queued_before_it_stops() {
    use notify::event::{CreateKind, Event, EventKind};

    let parent = tempfile::tempdir().unwrap();
    let root = crate::canonicalize(parent.path()).unwrap().join("project");
    fs::create_dir(&root).unwrap();
    let files: Vec<_> = (0..5).map(|n| format!("{n}.csv")).collect();
    for file in &files {
        fs::write(root.join(file), "").unwrap();
    }
    let (session, stopper) = recorder(&root).alive_every(Duration::ZERO).open().unwrap();
    for file in &files {
        let created = Event::new(EventKind::Create(CreateKind::File)).add_path(root.join(file));
        stopper
            .0
            .send(Message::Arrival(Arrival::now(Ok(created))))
            .unwrap();
    }
    let log = parent.path().join("events.jsonl");
    fs::rename(recording(&root).events(), &log).unwrap();
    fs::remove_dir_all(&root).unwrap();

    assert_eq!(session.run().unwrap(), StopReason::FolderGone);
    let lines: Vec<Line> = fs::read_to_string(&log)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let events = events(&lines);
    for file in &files {
        assert_eq!(
            names(&events, file).first(),
            Some(&EventName::CreateFile),
            "{events:#?}"
        );
    }
    assert_eq!(
        lines.last().unwrap().record,
        Record::Stop {
            reason: StopReason::FolderGone
        }
    );
}

#[test]
fn stops_at_its_size_limit_and_does_not_start_over_it() {
    let root = tempfile::tempdir().unwrap();
    fill(root.path(), MB - 2000);
    let running = recorder(root.path()).max_size(1).start().unwrap();

    for n in 0..200 {
        if running.ended.is_finished() {
            break;
        }
        fs::write(root.path().join(format!("{n}.csv")), "").unwrap();
        thread::sleep(Duration::from_millis(5));
    }
    let reason = running.ended.join().unwrap().unwrap();
    let again = recorder(root.path()).max_size(1).start();

    assert_eq!(reason, StopReason::SizeLimit);
    let last = lines(root.path()).pop().unwrap();
    assert_eq!(
        last.record,
        Record::Stop {
            reason: StopReason::SizeLimit
        }
    );
    assert_eq!(
        again.err().unwrap().to_string(),
        format!(
            "{} has reached its limit of 1 MB; move it away, or start again with a larger \
             --max-size",
            recording(root.path()).events().display()
        )
    );
}

#[test]
fn passes_its_size_limit_by_at_most_the_line_that_reached_it_and_the_stop_line() {
    let root = tempfile::tempdir().unwrap();
    let elsewhere = tempfile::tempdir_in(root.path().parent().unwrap()).unwrap();
    fs::create_dir(elsewhere.path().join("many")).unwrap();
    for n in 0..200 {
        fs::write(elsewhere.path().join(format!("many/{n}.csv")), "").unwrap();
    }
    fill(root.path(), MB - 1000);
    let running = recorder(root.path()).max_size(1).start().unwrap();

    fs::rename(elsewhere.path().join("many"), root.path().join("many")).unwrap();

    assert_eq!(
        running.ended.join().unwrap().unwrap(),
        StopReason::SizeLimit
    );
    let text = fs::read_to_string(recording(root.path()).events()).unwrap();
    let last_two: usize = text.lines().rev().take(2).map(|line| line.len() + 1).sum();
    assert!(
        ((text.len() - last_two) as u64) < MB,
        "{} bytes, the last two lines {last_two}",
        text.len()
    );
}

#[test]
fn writes_a_failed_stop_line_when_recording_fails() {
    let root = tempfile::tempdir().unwrap();
    let running = recorder(root.path()).start().unwrap();

    // The recorder fails to remove a folder where the stop request goes.
    fs::create_dir(root.path().join(".fair-witness/recording/stop")).unwrap();

    assert!(running.ended.join().unwrap().is_err());
    let last = lines(root.path()).pop().unwrap();
    assert_eq!(
        last.record,
        Record::Stop {
            reason: StopReason::Failed
        }
    );
}

#[test]
fn stops_with_an_error_once_the_system_stops_watching_the_project_folder() {
    let root = tempfile::tempdir().unwrap();
    let root = crate::canonicalize(root.path()).unwrap();
    let alive_every = Duration::from_millis(50);
    let (mut session, stopper) = recorder(&root).alive_every(alive_every).open().unwrap();
    session.backend = WatcherKind::ReadDirectoryChangesWatcher;
    let before = lines(&root).len();
    // As notify on Windows reports a failed read of its one watch, which it then drops.
    let failed = notify::Error::io(io::Error::from_raw_os_error(5)).add_path(root.clone());
    stopper
        .0
        .send(Message::Arrival(Arrival::now(Err(failed))))
        .unwrap();
    // A recorder that went on after the error would write `alive` lines until this stop.
    let later = thread::spawn(move || {
        thread::sleep(alive_every * 4);
        stopper.stop();
    });

    let ended = session.run();
    later.join().unwrap();

    let after: Vec<Record> = lines(&root)
        .split_off(before)
        .into_iter()
        .map(|line| line.record)
        .collect();
    assert_eq!(
        after,
        [Record::Stop {
            reason: StopReason::Failed
        }]
    );
    assert_eq!(
        ended.unwrap_err().to_string(),
        format!(
            "the system stopped reporting file events in {}: Input/output error (os error 5); \
             start the recording again with `fair-witness record`",
            root.display()
        )
    );
}

#[test]
fn starts_while_a_status_check_holds_the_lock_for_a_moment() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join(".fair-witness/recording");
    fs::create_dir_all(&dir).unwrap();
    let held = File::create(dir.join("lock")).unwrap();
    held.try_lock().unwrap();
    let checking = thread::spawn(move || {
        thread::sleep(Duration::from_millis(20));
        drop(held);
    });

    let running = recorder(root.path()).start();
    checking.join().unwrap();

    assert_eq!(stop(running.unwrap()), StopReason::Stopped);
}

#[test]
fn says_whether_it_runs_and_stops_on_request() {
    let root = tempfile::tempdir().unwrap();
    let recording = recording(root.path());
    assert!(!recording.status().unwrap().running);
    assert!(!recording.request_stop().unwrap());
    let running = recorder(root.path()).start().unwrap();

    let status = recording.status().unwrap();
    let second = recorder(root.path()).start();
    assert!(recording.request_stop().unwrap());

    assert!(status.running);
    assert!(status.size.is_some_and(|size| size > 0), "{status:?}");
    assert!(second.is_err());
    assert_eq!(running.ended.join().unwrap().unwrap(), StopReason::Stopped);
    let status = recording.status().unwrap();
    assert!(!status.running);
    assert_eq!(
        status.last.map(|line| line.record),
        Some(Record::Stop {
            reason: StopReason::Stopped
        })
    );
}
