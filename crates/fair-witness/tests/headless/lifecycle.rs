//! Exit codes, stopping, being killed, and what a run finds after a stop.

use std::net::TcpListener;

use fair_witness_core::project::{Config, DamapConfig, Project};
use fair_witness_core::testing::fake_model;
use serde_json::{Value, json};

use super::harness::*;

#[test]
fn exits_with_2_when_it_cannot_start() {
    let root = tempfile::tempdir().unwrap();
    let mut run = Run::start(root.path(), &[]);
    assert_eq!(run.exit_code(), Some(2));
    assert_eq!(
        run.stderr_until("error:"),
        ["error: this folder is not set up yet; run `fair-witness setup` first"]
    );
}

#[test]
fn exits_with_1_when_the_project_folder_is_deleted() {
    let parent = tempfile::tempdir().unwrap();
    let root = parent.path().join("project");
    std::fs::create_dir(&root).unwrap();
    let config = Config {
        damap: DamapConfig {
            frontend_url: "https://damap.example.org".to_string(),
            dmp_id: None,
        },
        ai: None,
    };
    Project::new(root.clone()).save_config(&config).unwrap();
    // Started outside the project folder, since Windows deletes no folder a process is in.
    let mut run = Run::start(parent.path(), &["--project", "project"]);
    run.stderr_until("Changes are not checked.");
    // Saved in the background, and a folder that is being written to may not delete in one go.
    until_state_is_saved(&root);

    std::fs::remove_dir_all(&root).unwrap();

    assert_eq!(run.exit_code(), Some(1));
    let error = "the project folder was moved or deleted, so it is no longer watched; start \
                 `fair-witness run` again in its new place";
    assert_eq!(run.stderr_until("error:"), [format!("error: {error}")]);
    // The reason is also the last event, so a script reading only stdout learns it.
    let last: Value = serde_json::from_str(&run.stdout.iter().last().unwrap()).unwrap();
    assert_eq!(last["event"], "watch_stopped");
    assert_eq!(last["error"], error);
}

#[test]
fn stops_while_it_waits_for_damap() {
    let root = tempfile::tempdir().unwrap();
    // Takes the connection but never answers, as a DAMAP that hangs would.
    let damap = TcpListener::bind("127.0.0.1:0").unwrap();
    let config = Config {
        damap: DamapConfig {
            frontend_url: format!("http://{}", damap.local_addr().unwrap()),
            dmp_id: Some(3),
        },
        ai: None,
    };
    Project::new(root.path().to_path_buf())
        .save_config(&config)
        .unwrap();

    let run = Run::start(
        root.path(),
        &["--ai-url", "http://127.0.0.1:9/v1", "--model", "test"],
    );

    assert_eq!(run.stop(), Some(0));
}

#[test]
fn reports_what_changed_while_it_was_stopped_once_and_tells_the_model() {
    let (root, dmp_file) = set_up_folder_with_a_dmp();
    let root = root.path();
    std::fs::write(root.join("edited.csv"), "old").unwrap();
    std::fs::write(root.join("deleted.csv"), "old").unwrap();
    let (endpoint, server) = fake_model(vec![
        no_contradiction("All as planned."),
        no_contradiction("Later too."),
    ]);
    let arguments = [
        "--dmp-file",
        &dmp_file,
        "--ai-url",
        &endpoint,
        "--model",
        "test",
        "--skip-model-check",
    ];

    // The first run has nothing to compare with, and reports nothing.
    let run = Run::start(root, &arguments);
    #[cfg_attr(
        not(unix),
        expect(unused_variables, reason = "only Unix checks the file's mode")
    )]
    let state = until_state_is_saved(root);
    assert_eq!(run.stop(), Some(0));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&state).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    assert!(
        std::fs::read_to_string(root.join(".fair-witness/.gitignore"))
            .unwrap()
            .lines()
            .any(|line| line == "state.json")
    );

    std::fs::write(root.join("created.csv"), "new").unwrap();
    std::fs::write(root.join("edited.csv"), "edited").unwrap();
    std::fs::remove_file(root.join("deleted.csv")).unwrap();
    let run = Run::start(root, &arguments);
    let events = run.events_until_verdict();
    assert_eq!(run.stop(), Some(0));
    assert_eq!(
        events[0],
        json!({
            "event": "changes",
            "set": 1,
            "changes": [
                { "deleted": "deleted.csv" },
                { "created": "created.csv" },
                { "changed": "edited.csv" }
            ],
            "since_last_run": true
        })
    );

    // Its verdict moved the state, so the next start has nothing to report.
    let run = Run::start(root, &arguments);
    run.stderr_until("Comparing");
    std::fs::write(root.join("later.csv"), "new").unwrap();
    let events = run.events_until_verdict();
    assert_eq!(run.stop(), Some(0));
    assert_eq!(
        events[0],
        json!({ "event": "changes", "set": 1, "changes": [{ "created": "later.csv" }] })
    );
    let requests = server.join().unwrap();
    let prompt = requests[0].1["messages"][1]["content"].as_str().unwrap();
    assert!(
        prompt.contains("since fair-witness last ran, while it was not watching:"),
        "{prompt}"
    );
    let prompt = requests[1].1["messages"][1]["content"].as_str().unwrap();
    assert!(
        prompt.ends_with("in the project folder:\ncreated: later.csv"),
        "{prompt}"
    );
}

#[test]
fn loses_nothing_when_it_is_killed() {
    let (root, dmp_file) = set_up_folder_with_a_dmp();
    let root = root.path();
    let (endpoint, _server) = fake_model(vec![
        no_contradiction("Decided, but not saved yet."),
        no_contradiction("Decided again."),
    ]);
    let arguments = [
        "--dmp-file",
        &dmp_file,
        "--ai-url",
        &endpoint,
        "--model",
        "test",
        "--skip-model-check",
    ];
    let mut run = Run::start(root, &arguments);
    until_state_is_saved(root);
    std::fs::write(root.join("reviewed.csv"), "a").unwrap();
    run.events_until_verdict();
    std::fs::write(root.join("not-reviewed.csv"), "b").unwrap();

    // SIGKILL, where `run` can save nothing.
    run.child.kill().unwrap();
    run.child.wait().unwrap();

    // The verdict came within the minute the state is not saved for, so it is reported again.
    let run = Run::start(root, &arguments);
    let events = run.events_until_verdict();
    assert_eq!(run.stop(), Some(0));
    assert_eq!(
        events[0],
        json!({
            "event": "changes",
            "set": 1,
            "changes": [{ "created": "not-reviewed.csv" }, { "created": "reviewed.csv" }],
            "since_last_run": true
        })
    );
}
