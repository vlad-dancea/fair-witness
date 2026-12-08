//! `fair-witness record`, `record status` and `record stop` as a participant runs them.

use std::collections::HashSet;
use std::fs;
use std::path::Path;
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::harness::{PATIENCE, Run};

fn fair_witness(here: &Path, arguments: &[&str]) -> (Option<i32>, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_fair-witness"))
        .current_dir(here)
        .args(arguments)
        .output()
        .unwrap();
    (
        output.status.code(),
        String::from_utf8(output.stdout).unwrap(),
    )
}

#[test]
#[cfg(target_os = "linux")] // The events of one write differ on each system.
fn records_a_folder_that_was_never_set_up_until_record_stop() {
    let root = tempfile::tempdir().unwrap();
    let here = fair_witness_core::canonicalize(root.path()).unwrap();
    let events = here.join(".fair-witness/recording/events.jsonl");
    let mut recorder = Run::record(&here);
    let started = recorder.stderr_until("Recording");

    let (code, status) = fair_witness(&here, &["record", "status"]);
    fs::write(here.join("data.csv"), "1,2\n").unwrap();
    let deadline = Instant::now() + PATIENCE;
    while !fs::read_to_string(&events).unwrap().contains("data.csv") {
        assert!(Instant::now() < deadline, "no event for data.csv in time");
        thread::sleep(Duration::from_millis(20));
    }
    let (stop_code, stopped) = fair_witness(&here, &["record", "stop"]);

    assert_eq!(
        started,
        [format!(
            "Recording every file event in {} to {}. Stop with Ctrl+C or `fair-witness record \
             stop`.",
            here.display(),
            events.display()
        )]
    );
    assert_eq!(code, Some(0));
    assert_eq!(
        status.lines().next(),
        Some(format!("A recording of {} is running.", here.display()).as_str())
    );
    assert_eq!(stop_code, Some(0));
    assert_eq!(
        stopped,
        format!("Stopped the recording of {}.\n", here.display())
    );
    assert_eq!(recorder.exit_code(), Some(0));
    let lines: Vec<Value> = fs::read_to_string(&events)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let records: Vec<_> = lines
        .iter()
        .map(|line| {
            let record = line["record"].as_str().unwrap();
            match line["path"].as_str() {
                Some(path) => format!("{record} {} {path}", line["event"].as_str().unwrap()),
                None => record.to_string(),
            }
        })
        .collect();
    assert_eq!(
        records,
        [
            "start",
            "event create_file data.csv",
            "event write data.csv",
            "event close_write data.csv",
            "stop",
        ]
    );
    assert_eq!(lines[0]["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(lines[4]["reason"], "stopped");
    let (_, status) = fair_witness(&here, &["record", "status"]);
    assert_eq!(
        status.lines().next(),
        Some(format!("No recording of {} is running.", here.display()).as_str())
    );
}

/// Waits until the recording names `path`, rewriting `ready` meanwhile, since a system may need a
/// moment after `record` starts before it reports events.
fn wait_for_path(here: &Path, events: &Path, path: &str) {
    let named = format!("\"path\":\"{path}\"");
    let deadline = Instant::now() + PATIENCE;
    while !fs::read_to_string(events)
        .unwrap_or_default()
        .contains(&named)
    {
        assert!(Instant::now() < deadline, "no event for {path} in time");
        if path == "ready" {
            fs::write(here.join("ready"), "").unwrap();
        }
        thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn records_a_short_lived_file_and_an_ignored_path_on_every_system() {
    let root = tempfile::tempdir().unwrap();
    let here = fair_witness_core::canonicalize(root.path()).unwrap();
    fs::create_dir(here.join("node_modules")).unwrap();
    let events = here.join(".fair-witness/recording/events.jsonl");
    let mut recorder = Run::record(&here);
    recorder.stderr_until("Recording");
    wait_for_path(&here, &events, "ready");

    fs::write(here.join("brief.tmp"), "x").unwrap();
    fs::remove_file(here.join("brief.tmp")).unwrap();
    fs::write(here.join("node_modules/x.js"), "x").unwrap();
    fs::write(here.join("last"), "").unwrap();
    wait_for_path(&here, &events, "last");
    let (stop_code, _) = fair_witness(&here, &["record", "stop"]);

    assert_eq!(stop_code, Some(0));
    assert_eq!(recorder.exit_code(), Some(0));
    let lines: Vec<Value> = fs::read_to_string(&events)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let of = |path: &str| -> Vec<(String, String)> {
        lines
            .iter()
            .filter(|line| line["path"] == path)
            .map(|line| {
                (
                    line["event"].as_str().unwrap().to_string(),
                    line["entry"].as_str().unwrap().to_string(),
                )
            })
            .collect()
    };
    let brief = of("brief.tmp");
    assert!(
        brief.iter().any(|(event, _)| event.starts_with("create")),
        "{brief:?}"
    );
    assert!(
        brief
            .iter()
            .any(|(event, entry)| event.starts_with("remove") && entry == "gone"),
        "{brief:?}"
    );
    assert!(!of("node_modules/x.js").is_empty(), "{lines:#?}");
    assert!(
        !lines.iter().any(|line| line["path"]
            .as_str()
            .is_some_and(|path| path.contains(".fair-witness"))),
        "{lines:#?}"
    );
    assert_eq!(lines[0]["record"], "start");
    assert_eq!(lines[0]["os"], std::env::consts::OS);
    assert_eq!(lines.last().unwrap()["reason"], "stopped");
}

#[test]
fn names_a_marker_made_before_it_starts_on_every_system() {
    let root = tempfile::tempdir().unwrap();
    let here = fair_witness_core::canonicalize(root.path()).unwrap();
    fs::create_dir_all(here.join("env/lib")).unwrap();
    fs::write(here.join("env/pyvenv.cfg"), "home = /usr/bin\n").unwrap();
    let events = here.join(".fair-witness/recording/events.jsonl");
    let mut recorder = Run::record(&here);
    recorder.stderr_until("Recording");
    wait_for_path(&here, &events, "ready");
    let (stop_code, _) = fair_witness(&here, &["record", "stop"]);

    assert_eq!(stop_code, Some(0));
    assert_eq!(recorder.exit_code(), Some(0));
    let lines: Vec<Value> = fs::read_to_string(&events)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let before_events: Vec<String> = lines
        .iter()
        .take_while(|line| line["record"] != "event")
        .map(|line| match line["path"].as_str() {
            Some(path) => format!("{} {path}", line["record"].as_str().unwrap()),
            None => line["record"].as_str().unwrap().to_string(),
        })
        .collect();
    assert_eq!(before_events, ["start", "marker env/pyvenv.cfg"]);
    assert_eq!(lines[0]["format"], 2);
}

/// How many files the burst writes and renames, more than any system keeps events for at once.
const BURST: usize = 5000;
/// Threads that write at once, so that events come faster than `record` takes them.
const WRITERS: usize = 8;

#[test]
fn records_every_file_of_a_burst_or_a_gap() {
    let root = tempfile::tempdir().unwrap();
    let here = fair_witness_core::canonicalize(root.path()).unwrap();
    let events = here.join(".fair-witness/recording/events.jsonl");
    let mut recorder = Run::record(&here);
    recorder.stderr_until("Recording");
    wait_for_path(&here, &events, "ready");

    // Long names in one folder fill the buffer that Windows holds a watch's events in, 64 KB in
    // notify 9, with about 150 of them. A rename is quick and makes two events.
    let names: Vec<String> = (0..BURST)
        .map(|i| format!("{i:05}-{}", "x".repeat(200)))
        .collect();
    let started = Instant::now();
    thread::scope(|scope| {
        for share in names.chunks(BURST.div_ceil(WRITERS)) {
            let here = &here;
            scope.spawn(move || {
                for name in share {
                    fs::write(here.join(name), "1,2\n").unwrap();
                }
                for name in share {
                    fs::rename(here.join(name), here.join(format!("{name}.csv"))).unwrap();
                }
            });
        }
    });
    let took = started.elapsed();
    let written = Instant::now();
    fs::write(here.join("last"), "").unwrap();
    // A watch that stopped never reports `last`, so the assertion below says what is missing.
    let deadline = Instant::now() + PATIENCE;
    while !fs::read_to_string(&events)
        .unwrap()
        .contains("\"path\":\"last\"")
        && Instant::now() < deadline
    {
        thread::sleep(Duration::from_millis(50));
    }
    let caught_up = written.elapsed();
    let (stop_code, _) = fair_witness(&here, &["record", "stop"]);

    assert_eq!(stop_code, Some(0));
    assert_eq!(recorder.exit_code(), Some(0));
    let lines: Vec<Value> = fs::read_to_string(&events)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let recorded: HashSet<&str> = lines
        .iter()
        .filter_map(|line| line["path"].as_str())
        .collect();
    let missing: Vec<String> = names
        .iter()
        .map(|name| format!("{name}.csv"))
        .filter(|name| !recorded.contains(name.as_str()))
        .collect();
    let gaps: Vec<&Value> = lines
        .iter()
        .filter(|line| line["record"] == "gap")
        .collect();
    eprintln!(
        "{BURST} files written and renamed in {took:?}, recorded up to the last one \
         {caught_up:?} later, {} lines, {} files missing, {} gaps, the first {:?}",
        lines.len(),
        missing.len(),
        gaps.len(),
        gaps.first()
    );
    assert!(
        missing.is_empty() || !gaps.is_empty(),
        "{} of {BURST} files are missing from the recording, which has no gap, such as {:?}",
        missing.len(),
        &missing[..missing.len().min(2)]
    );
    // Windows holds the events in a buffer that `record` empties faster than this burst fills
    // it. inotify and FSEvents can still drop events of a burst this fast.
    if cfg!(windows) {
        assert!(
            missing.is_empty(),
            "{} of {BURST} files are missing from the recording on Windows, with {} gaps",
            missing.len(),
            gaps.len()
        );
    }
}

/// How Windows ends `record` when the user signs out or shuts down.
#[cfg(windows)]
mod windows {
    use std::fs;

    use serde_json::Value;
    use windows_sys::Win32::Foundation::{HWND, LPARAM, TRUE};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        ENDSESSION_LOGOFF, EnumWindows, GetWindowThreadProcessId, PostMessageW, WM_ENDSESSION,
    };
    use windows_sys::core::BOOL;

    use crate::harness::Run;

    #[test]
    fn writes_its_stop_line_when_the_user_signs_out() {
        let root = tempfile::tempdir().unwrap();
        let here = fair_witness_core::canonicalize(root.path()).unwrap();
        let mut recorder = Run::record(&here);
        recorder.stderr_until("Recording");

        let windows = end_session(recorder.child.id());

        assert!(windows > 0, "record has no window to learn of a sign-out");
        assert_eq!(recorder.exit_code(), Some(0));
        let events = fs::read_to_string(here.join(".fair-witness/recording/events.jsonl")).unwrap();
        let last: Value = serde_json::from_str(events.lines().last().unwrap()).unwrap();
        assert_eq!(
            (&last["record"], &last["reason"]),
            (&"stop".into(), &"stopped".into())
        );
    }

    /// Posts `WM_ENDSESSION` to each top-level window of process `id`, as Windows sends it once
    /// the user agreed to sign out, and returns how many there were.
    fn end_session(id: u32) -> usize {
        struct Ending {
            id: u32,
            windows: usize,
        }
        unsafe extern "system" fn each(window: HWND, ending: LPARAM) -> BOOL {
            // SAFETY: `ending` is the `Ending` that `EnumWindows` was given, alive until it
            // returns.
            let ending = unsafe { &mut *(ending as *mut Ending) };
            let mut owner = 0;
            // SAFETY: `window` is a window Windows enumerates, and `owner` is valid.
            unsafe { GetWindowThreadProcessId(window, &mut owner) };
            if owner == ending.id {
                // SAFETY: posting does not wait for the window, which may belong to any process.
                unsafe { PostMessageW(window, WM_ENDSESSION, 1, ENDSESSION_LOGOFF as LPARAM) };
                ending.windows += 1;
            }
            TRUE
        }
        let mut ending = Ending { id, windows: 0 };
        // SAFETY: `ending` outlives the enumeration, and `each` only reads it as an `Ending`.
        unsafe { EnumWindows(Some(each), &mut ending as *mut Ending as LPARAM) };
        ending.windows
    }
}
