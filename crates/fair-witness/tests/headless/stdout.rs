//! What happens when nobody reads the events on stdout.

use std::io::Read;
use std::path::Path;
use std::thread;
use std::time::Duration;

use fair_witness_core::testing::{fake_model, one_token};
use serde_json::{Value, json};

use super::harness::*;

/// Starts watching `project` against a DMP larger than a pipe holds, which the first trace
/// event of a review carries. Nothing reads stdout.
fn start_with_a_large_dmp(project: &Path) -> Run {
    let elsewhere = tempfile::tempdir().unwrap();
    let dmp_file = elsewhere.path().join("dmp.json");
    let title = "x".repeat(1 << 20);
    std::fs::write(&dmp_file, json!({ "dmp": { "title": title } }).to_string()).unwrap();
    let (endpoint, _server) =
        fake_model(vec![one_token(), no_contradiction("Notes are not data.")]);
    let run = Run::start_unread(
        project,
        &[
            "--dmp-file",
            path(&dmp_file),
            "--ai-url",
            &endpoint,
            "--model",
            "test",
        ],
        &[],
    );
    run.stderr_until("Comparing");
    run
}

/// Starts reviewing a change and reads the first part of the event that carries the large DMP,
/// so that the writer is stuck in the middle of it once nothing reads any more.
fn stuck_writing(project: &Path, run: &mut Run) -> Vec<u8> {
    std::fs::write(project.join("notes.txt"), "Ask about consent").unwrap();
    let mut read = vec![0; 128 << 10];
    run.unread.as_mut().unwrap().read_exact(&mut read).unwrap();
    read
}

#[test]
fn stops_with_whole_lines_when_its_events_are_read_late() {
    let project = tempfile::tempdir().unwrap();
    let mut run = start_with_a_large_dmp(project.path());
    let mut stdout = stuck_writing(project.path(), &mut run);

    drop(run.stdin.take());
    // Time to see that stdin closed while still in the middle of a line.
    thread::sleep(Duration::from_millis(300));
    run.unread.take().unwrap().read_to_end(&mut stdout).unwrap();

    assert_eq!(run.exit_code(), Some(0));
    let events: Vec<Value> = String::from_utf8(stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let large = events
        .iter()
        .filter(|event| event.to_string().len() > 1 << 20);
    assert_eq!(large.count(), 1);
}

#[test]
fn stops_when_nobody_reads_its_events() {
    let project = tempfile::tempdir().unwrap();
    let mut run = start_with_a_large_dmp(project.path());
    stuck_writing(project.path(), &mut run);
    drop(run.stdin.take());

    assert_eq!(run.exit_code(), Some(1));
    assert_eq!(
        run.stderr_until("error:").pop().unwrap(),
        "error: stopped before writing every event, since stdout was not read"
    );
}

#[test]
fn stops_when_its_events_are_not_read_while_it_runs() {
    let project = tempfile::tempdir().unwrap();
    let mut run = start_with_a_large_dmp(project.path());
    stuck_writing(project.path(), &mut run);

    // Stdin stays open, so only the 30 seconds that the writer stays behind stop it.
    assert_eq!(
        run.exit_code_within(Duration::from_secs(30) + PATIENCE),
        Some(1)
    );
    assert_eq!(
        run.stderr_until("error:").pop().unwrap(),
        "error: stopped, since stdout was not read fast enough for 30s"
    );
}
