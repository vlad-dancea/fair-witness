//! `fair-witness record`, `record status` and `record stop` as a participant runs them.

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
    let here = root.path().canonicalize().unwrap();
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
        format!("Asked the recording of {} to stop.\n", here.display())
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
