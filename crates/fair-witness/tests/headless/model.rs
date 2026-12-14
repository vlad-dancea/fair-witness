//! Reviews with the fake model: verdicts, failures that go away, and the start-up model check.

use fair_witness_core::project::Project;
use fair_witness_core::testing::{
    EFFORT_REFUSED, Reply, asking_to_wait, bad_request, failure, fake_model, one_token,
    too_many_requests, tool_call,
};
use serde_json::{Value, json};

use super::harness::*;

#[test]
fn prints_the_events_of_a_folder_that_was_never_set_up() {
    let parent = tempfile::tempdir().unwrap();
    let parent = fair_witness_core::canonicalize(parent.path()).unwrap();
    // The current folder is set up, and `..` must not lead back to it.
    let current = parent.join("current");
    Project::new(current.clone()).create().unwrap();
    let project = parent.join("sibling");
    std::fs::create_dir(&project).unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    let dmp_file = elsewhere.path().join("dmp.json");
    std::fs::write(&dmp_file, DMP).unwrap();
    let (endpoint, server) = fake_model(vec![
        one_token(),
        tool_call(
            "report_verdict",
            json!({
                "contradicts": true,
                "updates": [{ "field": "dataset[0].personal_data", "value": "yes" }],
                "explanation": "Patient names, but the DMP says no personal data."
            }),
        ),
    ]);

    let run = Run::start(
        &current,
        &[
            "--project",
            "../sibling",
            "--dmp-file",
            path(&dmp_file),
            "--ai-url",
            &endpoint,
            "--model",
            "test",
            "--effort",
            "ultra",
        ],
    );
    assert_eq!(
        run.stderr_until("Comparing"),
        [
            format!("Watching {}", project.display()),
            format!("Comparing changes with the DMP in {}.", dmp_file.display()),
        ]
    );
    std::fs::write(project.join("patients.csv"), "name\nAnna Muster\n").unwrap();
    let events = run.events_until_verdict();

    let kinds: Vec<&str> = events
        .iter()
        .map(|e| e["event"].as_str().unwrap())
        .collect();
    assert_eq!(
        kinds,
        [
            "changes",
            "reviewing",
            "trace",
            "trace",
            "trace",
            "trace",
            "trace",
            "trace",
            "step",
            "verdict"
        ]
    );
    assert_eq!(
        events[0],
        json!({ "event": "changes", "set": 1, "changes": [{ "created": "patients.csv" }] })
    );
    assert_eq!(events[2]["trace"]["dmp_version"]["origin"], "file");
    assert_eq!(events[8]["step"], "model");
    assert_eq!(
        events[9],
        json!({
            "event": "verdict",
            "set": 1,
            "step": "model",
            "verdict": {
                "contradicts": true,
                "updates": [{ "field": "dataset[0].personal_data", "value": "yes" }],
                "explanation": "Patient names, but the DMP says no personal data."
            }
        })
    );
    assert!(!project.join(".fair-witness").exists());
    let requests = server.join().unwrap();
    // The first request checks the model and effort.
    assert_eq!(requests[0].1["max_tokens"], 1);
    assert!(requests[1].1.to_string().contains("Soil samples"));
    assert_eq!(requests[1].1["reasoning_effort"], "ultra");
    assert_eq!(run.stop(), Some(0));
    assert!(!project.join(".fair-witness").exists());
}

#[test]
fn logs_what_the_pre_filter_by_file_type_would_decide_and_has_the_model_review_regardless() {
    let (root, dmp_file) = unset_folder_with_a_dmp();
    let (endpoint, server) = fake_model(vec![no_contradiction("Only code.")]);

    let run = Run::start(
        root.path(),
        &[
            "--dmp-file",
            &dmp_file,
            "--ai-url",
            &endpoint,
            "--model",
            "test",
            "--skip-model-check",
            "--shadow",
            "file-types",
        ],
    );
    run.stderr_until("Comparing");
    std::fs::write(root.path().join("fit.py"), "print('fit')\n").unwrap();
    let events = run.events_until_verdict();

    let mut steps: Vec<Value> = events
        .iter()
        .filter(|event| event["event"] == "step")
        .cloned()
        .collect();
    for step in &mut steps {
        let elapsed = step.as_object_mut().unwrap().remove("elapsed_ms");
        assert!(elapsed.is_some_and(|elapsed| elapsed.is_u64()), "{step}");
    }
    assert_eq!(
        steps,
        [
            json!({
                "event": "step",
                "set": 1,
                "step": "file-types",
                "shadow": true,
                "outcome": { "decided": {
                    "contradicts": false,
                    "explanation": "Every change is to analysis code, notes, figures or folders, \
                                    or is a rename that keeps the file type, which a DMP does not \
                                    cover."
                } }
            }),
            json!({
                "event": "step",
                "set": 1,
                "step": "model",
                "outcome": { "decided": { "contradicts": false, "explanation": "Only code." } },
                "measures": { "tokens_in": 1, "tokens_out": 1 }
            }),
        ]
    );
    assert_eq!(events.last().unwrap()["step"], "model");
    assert_eq!(server.join().unwrap().len(), 1);
    assert_eq!(run.stop(), Some(0));
}

#[test]
fn reaches_a_verdict_after_a_failure_that_goes_away() {
    let (root, dmp_file) = unset_folder_with_a_dmp();
    let replies: Vec<Reply> = vec![
        one_token().into(),
        asking_to_wait(
            "0",
            failure("503 Service Unavailable", "The model is loading."),
        ),
        no_contradiction("Soil samples, as planned.").into(),
    ];
    let (endpoint, server) = fake_model(replies);

    let run = Run::start(
        root.path(),
        &[
            "--dmp-file",
            &dmp_file,
            "--ai-url",
            &endpoint,
            "--model",
            "test",
        ],
    );
    run.stderr_until("Comparing");
    std::fs::write(root.path().join("samples.csv"), "ph\n6.5\n").unwrap();
    let events = run.events_until_verdict();

    assert!(
        events.contains(&json!({
            "event": "trace",
            "set": 1,
            "trace": { "retrying": {
                "turn": 1,
                "retry": 1,
                "wait_ms": 0,
                "why": "the API answered 503 Service Unavailable: The model is loading."
            } }
        })),
        "{events:?}"
    );
    assert_eq!(
        events.last().unwrap(),
        &json!({
            "event": "verdict",
            "set": 1,
            "step": "model",
            "verdict": { "contradicts": false, "explanation": "Soil samples, as planned." }
        })
    );
    assert_eq!(server.join().unwrap().len(), 3);
    assert_eq!(run.stop(), Some(0));
}

#[test]
fn stops_when_the_api_refuses_the_model_and_effort() {
    let (root, dmp_file) = unset_folder_with_a_dmp();
    let (endpoint, server) = fake_model(vec![
        bad_request(EFFORT_REFUSED),
        bad_request(EFFORT_REFUSED),
    ]);

    let mut run = Run::start(
        root.path(),
        &[
            "--dmp-file",
            &dmp_file,
            "--ai-url",
            &endpoint,
            "--model",
            "test",
            "--effort",
            "high",
        ],
    );

    assert_eq!(run.exit_code(), Some(2));
    assert_eq!(
        run.stderr_until("Pass another").join("\n"),
        format!(
            "error: {endpoint} refuses test (high effort): {EFFORT_REFUSED}\nPass another model \
             with --model or another effort with --effort, or choose a model with \
             `fair-witness setup`"
        )
    );
    assert_eq!(server.join().unwrap().len(), 2);
}

#[test]
fn starts_when_the_model_cannot_be_checked() {
    let (root, dmp_file) = unset_folder_with_a_dmp();
    let endpoint = format!("http://{}/v1", hangs_up());

    let run = Run::start(
        root.path(),
        &[
            "--dmp-file",
            &dmp_file,
            "--ai-url",
            &endpoint,
            "--model",
            "test",
        ],
    );

    let status = run.stderr_until("Warning:");
    assert_eq!(
        status[..2],
        [
            format!("Watching {}", root.path().display()),
            format!("Comparing changes with the DMP in {dmp_file}."),
        ]
    );
    assert!(
        status[2].starts_with(
            "Warning: could not check test, so the reviews will show whether the API takes it: \
             could not reach the API: "
        ),
        "{}",
        status[2]
    );
    assert_eq!(run.stop(), Some(0));
}

#[test]
fn says_in_the_failed_event_when_a_set_goes_again_and_ends_with_its_verdict() {
    let (root, dmp_file) = unset_folder_with_a_dmp();
    let replies: Vec<Reply> = vec![
        one_token().into(),
        too_many_requests(Some("86400"), "Daily quota exceeded."),
        no_contradiction("Soil samples, as planned.").into(),
    ];
    let (endpoint, server) = fake_model(replies);

    let run = Run::start(
        root.path(),
        &[
            "--dmp-file",
            &dmp_file,
            "--ai-url",
            &endpoint,
            "--model",
            "test",
            "--retry-wait-ms=20",
        ],
    );
    run.stderr_until("Comparing");
    std::fs::write(root.path().join("samples.csv"), "ph\n6.5\n").unwrap();
    let events = run.events_until_verdict();

    let of_the_set: Vec<&Value> = events
        .iter()
        // The steps hold how long they took.
        .filter(|event| !matches!(event["event"].as_str(), Some("trace" | "step")))
        .collect();
    assert_eq!(
        of_the_set,
        [
            &json!({ "event": "changes", "set": 1, "changes": [{ "created": "samples.csv" }] }),
            &json!({ "event": "reviewing", "set": 1 }),
            &json!({
                "event": "review_failed",
                "set": 1,
                "error": "the model test answered 429 Too Many Requests and asks to wait 86400 s, \
                          longer than fair-witness waits (60 s): the API answered 429 Too Many \
                          Requests: Daily quota exceeded.",
                "attempt": 1,
                "retry_in_ms": 20
            }),
            &json!({ "event": "reviewing", "set": 1 }),
            &json!({
                "event": "verdict",
                "set": 1,
                "step": "model",
                "verdict": { "contradicts": false, "explanation": "Soil samples, as planned." }
            }),
        ]
    );
    assert_eq!(server.join().unwrap().len(), 3);
    assert_eq!(run.stop(), Some(0));
}
