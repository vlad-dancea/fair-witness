use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use anyhow::anyhow;
use serde_json::{Value, json};
use tokio::sync::mpsc::UnboundedReceiver;

use super::fixtures::{Scripted, describe, descriptions, down, fine, refused, statuses};
use super::{Event, Record, ReviewOptions, Session};
use crate::dmp::{DamapDmp, Dmp, DmpOrigin, DmpVersion};
use crate::model::{Effort, ModelChoice};
use crate::project::{Credentials, DamapLogin, Project};
use crate::review::{
    FileTypes, Input, ModelReviewer, PreFilter, ReviewFuture, Reviewer, Step, StepFuture,
    StepOutcome, StepRun, Trace,
};
use crate::state::StateKeeper;
use crate::testing::{
    Download, Reply, api, empty_dmp, fake_damap, fake_model, held, no_answer, rda_dmp,
    too_many_requests, tool_call,
};

/// Long enough for the watcher to wait out its debounce and the review to finish.
const PATIENCE: Duration = Duration::from_secs(10);

async fn until_decided(events: &mut UnboundedReceiver<Record>) -> Vec<Record> {
    let mut seen = Vec::new();
    loop {
        let event = tokio::time::timeout(PATIENCE, events.recv())
            .await
            .expect("no verdict in time")
            .expect("the session stopped");
        let decided = matches!(
            event.event,
            Event::Verdict { .. } | Event::ReviewFailed { .. }
        );
        seen.push(event);
        if decided {
            return seen;
        }
    }
}

/// Reads events until the one that `describe` gives as `wanted`, and gives back what it read.
async fn until(events: &mut UnboundedReceiver<Record>, wanted: &str) -> Vec<Record> {
    let mut seen = Vec::new();
    loop {
        let event = tokio::time::timeout(PATIENCE, events.recv())
            .await
            .unwrap_or_else(|_| panic!("no {wanted:?} in time"))
            .expect("the session stopped");
        let found = describe(&event.event) == wanted;
        seen.push(event);
        if found {
            return seen;
        }
    }
}

fn reviewer(endpoint: String) -> Arc<dyn Reviewer> {
    let choice = ModelChoice {
        model: "test".to_string(),
        effort: Effort::default(),
    };
    Arc::new(ModelReviewer::new(&api(&endpoint, None), choice).unwrap())
}

struct Panics;

impl Reviewer for Panics {
    fn review<'a>(&'a self, _: &'a Input<'a>, _: &'a (dyn Fn(Trace) + Sync)) -> ReviewFuture<'a> {
        Box::pin(async { panic!("the reviewer panicked, as this test wants") })
    }
}

#[tokio::test]
async fn ends_when_a_review_panics() {
    let root = tempfile::tempdir().unwrap();
    let mut events = Session::new(Project::new(root.path().to_path_buf()))
        .debounce(Duration::from_millis(50))
        .reviewing(ReviewOptions::new(empty_dmp(), Arc::new(Panics)))
        .start()
        .unwrap();

    // Nothing changes after the first set, so only the session's end can end the events.
    fs::write(root.path().join("results.csv"), "a").unwrap();
    let mut seen = Vec::new();
    while let Some(record) = tokio::time::timeout(PATIENCE, events.recv())
        .await
        .expect("the session went on after its review panicked")
    {
        seen.push(describe(&record.event));
    }

    assert_eq!(
        seen,
        [
            r#"#1 changes [Created("results.csv")]"#,
            "#1 reviewing",
            "#1 DMP File ec89159f21fc",
        ]
    );
}

/// A reviewer that never decides, as a slow model.
struct Stalls;

impl Reviewer for Stalls {
    fn review<'a>(&'a self, _: &'a Input<'a>, _: &'a (dyn Fn(Trace) + Sync)) -> ReviewFuture<'a> {
        Box::pin(std::future::pending())
    }
}

#[tokio::test]
async fn ends_with_why_once_the_project_folder_is_moved() {
    let parent = tempfile::tempdir().unwrap();
    let root = parent.path().join("project");
    fs::create_dir(&root).unwrap();
    let mut events = Session::new(Project::new(root.clone()))
        .debounce(Duration::from_millis(50))
        .reviewing(ReviewOptions::new(empty_dmp(), Arc::new(Stalls)))
        .start()
        .unwrap();

    fs::write(root.join("results.csv"), "a").unwrap();
    let mut seen: Vec<String> = until(&mut events, "#1 reviewing")
        .await
        .iter()
        .map(|record| describe(&record.event))
        .collect();
    fs::rename(&root, parent.path().join("moved")).unwrap();
    // The review in progress never decides, so only the session's end can end the events.
    while let Some(record) = tokio::time::timeout(PATIENCE, events.recv())
        .await
        .expect("the session went on after its folder moved")
    {
        seen.push(describe(&record.event));
    }

    assert_eq!(
        seen,
        [
            r#"#1 changes [Created("results.csv")]"#,
            "#1 reviewing",
            "#1 DMP File ec89159f21fc",
            "watching stopped: the project folder was moved or deleted, so it is no longer \
             watched; start `fair-witness run` again in its new place",
        ]
    );
}

#[tokio::test]
async fn collects_the_changes_made_during_a_review_in_sets_of_their_own() {
    let root = tempfile::tempdir().unwrap();
    let in_line = |explanation: &str| -> Reply {
        let verdict = json!({ "contradicts": false, "explanation": explanation });
        tool_call("report_verdict", verdict).into()
    };
    let (release, released) = std::sync::mpsc::channel();
    let (endpoint, server) = fake_model(vec![
        held(in_line("Results, as planned."), released),
        in_line("New results, as planned."),
        in_line("Nothing is left to check."),
    ]);
    let mut events = Session::new(Project::new(root.path().to_path_buf()))
        .debounce(Duration::from_millis(50))
        .reviewing(ReviewOptions::new(empty_dmp(), reviewer(endpoint)))
        .start()
        .unwrap();
    let results = root.path().join("results.csv");

    // The researcher edits the file and then deletes it while the model takes its time with
    // the first set.
    fs::write(&results, "a").unwrap();
    let mut seen = until(&mut events, "#1 request 1").await;
    fs::write(&results, "b").unwrap();
    seen.extend(until(&mut events, r#"#2 changes [Changed("results.csv")]"#).await);
    fs::remove_file(&results).unwrap();
    seen.extend(until(&mut events, r#"#3 changes [Deleted("results.csv")]"#).await);
    release.send(()).unwrap();
    seen.extend(
        until(
            &mut events,
            "#3 verdict: contradicts false []: Nothing is left to check.",
        )
        .await,
    );

    assert_eq!(
        seen.iter()
            .map(|record| describe(&record.event))
            .collect::<Vec<_>>(),
        [
            r#"#1 changes [Created("results.csv")]"#,
            "#1 reviewing",
            "#1 DMP File ec89159f21fc",
            "#1 setup with DMP {\n  \"dmp\": {}\n}",
            "#1 model test",
            "#1 prompt created: results.csv",
            "#1 request 1",
            r#"#2 changes [Changed("results.csv")]"#,
            r#"#3 changes [Deleted("results.csv")]"#,
            "#1 reply 1: report_verdict",
            "#1 model decided: contradicts false",
            "#1 verdict: contradicts false []: Results, as planned.",
            "#2 reviewing",
            "#2 DMP File ec89159f21fc",
            "#2 prompt changed: results.csv (gone since, so it can no longer be read)",
            "#2 request 1",
            "#2 reply 1: report_verdict",
            "#2 model decided: contradicts false",
            "#2 verdict: contradicts false []: New results, as planned.",
            "#3 reviewing",
            "#3 DMP File ec89159f21fc",
            "#3 prompt deleted: results.csv",
            "#3 request 1",
            "#3 reply 1: report_verdict",
            "#3 model decided: contradicts false",
            "#3 verdict: contradicts false []: Nothing is left to check.",
        ]
    );
    assert_eq!(server.join().unwrap().len(), 3);
    assert!(seen.is_sorted_by_key(|record| record.time));
}

#[tokio::test]
async fn reviews_each_change_set_and_logs_its_numbered_events() {
    let root = tempfile::tempdir().unwrap();
    let (endpoint, server) = fake_model(vec![
        tool_call(
            "report_verdict",
            json!({ "contradicts": false, "explanation": "Notes are not data." }),
        ),
        tool_call("read_file", json!({ "path": "patients.csv" })),
        tool_call(
            "report_verdict",
            json!({
                "contradicts": true,
                "updates": [{ "field": "dataset[0].personal_data", "value": "yes" }],
                "explanation": "Patient names, but the DMP says no personal data."
            }),
        ),
    ]);
    let project = Project::new(root.path().to_path_buf());
    let log = project.run_log().unwrap().events;
    let mut events = Session::new(project)
        .debounce(Duration::from_millis(50))
        .reviewing(ReviewOptions::new(empty_dmp(), reviewer(endpoint)))
        .logging_to(log.clone())
        .start()
        .unwrap();

    fs::write(root.path().join("notes.txt"), "Ask about consent").unwrap();
    let mut seen = until_decided(&mut events).await;
    fs::write(root.path().join("patients.csv"), "name\nAnna Muster\n").unwrap();
    seen.extend(until_decided(&mut events).await);

    assert_eq!(
        seen.iter()
            .map(|record| describe(&record.event))
            .collect::<Vec<_>>(),
        [
            r#"#1 changes [Created("notes.txt")]"#,
            "#1 reviewing",
            "#1 DMP File ec89159f21fc",
            "#1 setup with DMP {\n  \"dmp\": {}\n}",
            "#1 model test",
            "#1 prompt created: notes.txt",
            "#1 request 1",
            "#1 reply 1: report_verdict",
            "#1 model decided: contradicts false",
            "#1 verdict: contradicts false []: Notes are not data.",
            r#"#2 changes [Created("patients.csv")]"#,
            "#2 reviewing",
            "#2 DMP File ec89159f21fc",
            "#2 prompt created: patients.csv",
            "#2 request 1",
            "#2 reply 1: read_file",
            "#2 read_file: name\nAnna Muster\n",
            "#2 request 2",
            "#2 reply 2: report_verdict",
            "#2 model decided: contradicts true",
            "#2 verdict: contradicts true [dataset[0].personal_data = \"yes\"]: \
             Patient names, but the DMP says no personal data.",
        ]
    );
    assert_eq!(server.join().unwrap().len(), 3);
    assert!(seen.is_sorted_by_key(|record| record.time));
    let logged: Vec<Record> = fs::read_to_string(&log)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(logged, seen);
    let last = fs::read_to_string(&log).unwrap();
    let last: Value = serde_json::from_str(last.lines().last().unwrap()).unwrap();
    assert_eq!(
        last["verdict"]["updates"],
        json!([{ "field": "dataset[0].personal_data", "value": "yes" }])
    );
    let mut first = serde_json::to_value(&seen[0]).unwrap();
    let time = first.as_object_mut().unwrap().remove("time").unwrap();
    assert_eq!(time, json!(seen[0].time.to_string()));
    assert_eq!(
        first,
        json!({ "event": "changes", "set": 1, "changes": [{ "created": "notes.txt" }] })
    );
    let mut reply = serde_json::to_value(&seen[7].event).unwrap();
    reply["trace"]["reply"]
        .as_object_mut()
        .unwrap()
        .remove("elapsed_ms")
        .unwrap();
    assert_eq!(
        reply,
        json!({ "event": "trace", "set": 1, "trace": { "reply": {
            "turn": 1,
            "calls": [["report_verdict", {
                "contradicts": false, "explanation": "Notes are not data."
            }]],
            "stop_reason": "tool_calls",
            "tokens_in": 1,
            "tokens_out": 1
        } } })
    );
}

#[tokio::test]
async fn fails_a_change_set_the_api_does_not_answer_and_reviews_the_next() {
    let root = tempfile::tempdir().unwrap();
    let (endpoint, server) = fake_model(vec![
        no_answer(),
        tool_call(
            "report_verdict",
            json!({ "contradicts": false, "explanation": "Survey answers, as planned." }),
        )
        .into(),
    ]);
    let reviewer = ModelReviewer::with_timeouts(
        &api(&endpoint, None),
        ModelChoice {
            model: "test".to_string(),
            effort: Effort::default(),
        },
        Duration::from_secs(1),
        Duration::from_secs(2),
    )
    .unwrap();
    let mut events = Session::new(Project::new(root.path().to_path_buf()))
        .debounce(Duration::from_millis(50))
        .reviewing(ReviewOptions::new(empty_dmp(), Arc::new(reviewer)))
        .start()
        .unwrap();

    fs::write(root.path().join("notes.txt"), "Ask about consent").unwrap();
    let mut seen = until_decided(&mut events).await;
    fs::write(root.path().join("survey.csv"), "age\n42\n").unwrap();
    seen.extend(until_decided(&mut events).await);

    assert_eq!(
        seen.iter()
            .map(|record| describe(&record.event))
            .collect::<Vec<_>>(),
        [
            r#"#1 changes [Created("notes.txt")]"#,
            "#1 reviewing",
            "#1 DMP File ec89159f21fc",
            "#1 setup with DMP {\n  \"dmp\": {}\n}",
            "#1 model test",
            "#1 prompt created: notes.txt",
            "#1 request 1",
            "#1 request 1 waits 2000 ms: the API did not answer within 1 s",
            "#1 failed: the model test gave no verdict within 2 s",
            "#1 model failed: the model test gave no verdict within 2 s",
            "#1 attempt 1 failed, again in 60000 ms: the model test gave no verdict within 2 s",
            r#"#2 changes [Created("survey.csv")]"#,
            "#2 reviewing",
            "#2 DMP File ec89159f21fc",
            "#2 prompt created: survey.csv",
            "#2 request 1",
            "#2 reply 1: report_verdict",
            "#2 model decided: contradicts false",
            "#2 verdict: contradicts false []: Survey answers, as planned.",
        ]
    );
    assert_eq!(server.join().unwrap().len(), 2);
}

/// What the fake API answers when the day's quota is used up, which fails a review at once.
fn out_of_quota() -> Reply {
    too_many_requests(Some("86400"), "Daily quota exceeded.")
}

const OUT_OF_QUOTA: &str = "the model test answered 429 Too Many Requests and asks to wait \
                            86400 s, longer than fair-witness waits (60 s): the API answered \
                            429 Too Many Requests: Daily quota exceeded.";

fn in_line(explanation: &str) -> Reply {
    let verdict = json!({ "contradicts": false, "explanation": explanation });
    tool_call("report_verdict", verdict).into()
}

#[tokio::test]
async fn reviews_a_failed_set_again_under_its_number_once_a_later_set_gets_its_verdict() {
    let root = tempfile::tempdir().unwrap();
    let (endpoint, server) = fake_model(vec![
        out_of_quota(),
        in_line("Survey answers, as planned."),
        in_line("Notes are not data."),
    ]);
    let mut events = Session::new(Project::new(root.path().to_path_buf()))
        .debounce(Duration::from_millis(50))
        .reviewing(ReviewOptions::new(empty_dmp(), reviewer(endpoint)))
        .start()
        .unwrap();

    fs::write(root.path().join("notes.txt"), "Ask about consent").unwrap();
    let mut seen = until_decided(&mut events).await;
    fs::write(root.path().join("survey.csv"), "age\n42\n").unwrap();
    seen.extend(
        until(
            &mut events,
            "#1 verdict: contradicts false []: Notes are not data.",
        )
        .await,
    );

    assert_eq!(
        descriptions(&seen),
        [
            r#"#1 changes [Created("notes.txt")]"#.to_string(),
            "#1 reviewing".to_string(),
            "#1 DMP File ec89159f21fc".to_string(),
            "#1 setup with DMP {\n  \"dmp\": {}\n}".to_string(),
            "#1 model test".to_string(),
            "#1 prompt created: notes.txt".to_string(),
            "#1 request 1".to_string(),
            "#1 failed: the API answered 429 Too Many Requests: Daily quota exceeded.".to_string(),
            format!("#1 model failed: {OUT_OF_QUOTA}"),
            format!("#1 attempt 1 failed, again in 60000 ms: {OUT_OF_QUOTA}"),
            r#"#2 changes [Created("survey.csv")]"#.to_string(),
            "#2 reviewing".to_string(),
            "#2 DMP File ec89159f21fc".to_string(),
            "#2 prompt created: survey.csv".to_string(),
            "#2 request 1".to_string(),
            "#2 reply 1: report_verdict".to_string(),
            "#2 model decided: contradicts false".to_string(),
            "#2 verdict: contradicts false []: Survey answers, as planned.".to_string(),
            "#1 reviewing".to_string(),
            "#1 DMP File ec89159f21fc".to_string(),
            "#1 prompt created: notes.txt".to_string(),
            "#1 request 1".to_string(),
            "#1 reply 1: report_verdict".to_string(),
            "#1 model decided: contradicts false".to_string(),
            "#1 verdict: contradicts false []: Notes are not data.".to_string(),
        ]
    );
    assert_eq!(server.join().unwrap().len(), 3);
}

#[tokio::test]
async fn settles_a_failed_set_when_a_newer_verdict_covers_all_its_paths() {
    let root = tempfile::tempdir().unwrap();
    let (endpoint, server) = fake_model(vec![
        out_of_quota(),
        in_line("New results, as planned."),
        in_line("Notes are not data."),
    ]);
    let mut events = Session::new(Project::new(root.path().to_path_buf()))
        .debounce(Duration::from_millis(50))
        .reviewing(ReviewOptions::new(empty_dmp(), reviewer(endpoint)))
        .start()
        .unwrap();
    let results = root.path().join("results.csv");

    fs::write(&results, "a").unwrap();
    until_decided(&mut events).await;
    fs::write(&results, "b").unwrap();
    until(
        &mut events,
        "#2 verdict: contradicts false []: New results, as planned.",
    )
    .await;
    let settled = events.recv().await.unwrap();
    fs::write(root.path().join("notes.txt"), "Ask about consent").unwrap();
    let next = until(
        &mut events,
        "#3 verdict: contradicts false []: Notes are not data.",
    )
    .await;

    assert_eq!(settled.event, Event::Settled { set: 1, by: 2 });
    assert_eq!(settled.event.decided_set(), Some(1));
    assert_eq!(
        descriptions(&next),
        [
            r#"#3 changes [Created("notes.txt")]"#,
            "#3 reviewing",
            "#3 DMP File ec89159f21fc",
            "#3 prompt created: notes.txt",
            "#3 request 1",
            "#3 reply 1: report_verdict",
            "#3 model decided: contradicts false",
            "#3 verdict: contradicts false []: Notes are not data.",
        ]
    );
    assert_eq!(server.join().unwrap().len(), 3);
}

#[tokio::test]
async fn reviews_only_what_a_newer_verdict_left_of_a_failed_set() {
    let root = tempfile::tempdir().unwrap();
    let (endpoint, server) = fake_model(vec![
        out_of_quota(),
        in_line("New results, as planned."),
        in_line("Notes are not data."),
    ]);
    let mut events = Session::new(Project::new(root.path().to_path_buf()))
        .debounce(Duration::from_millis(50))
        .reviewing(ReviewOptions::new(empty_dmp(), reviewer(endpoint)))
        .start()
        .unwrap();
    let results = root.path().join("results.csv");

    fs::write(&results, "a").unwrap();
    fs::write(root.path().join("notes.txt"), "Ask about consent").unwrap();
    until_decided(&mut events).await;
    fs::write(&results, "b").unwrap();
    let seen = until(
        &mut events,
        "#1 verdict: contradicts false []: Notes are not data.",
    )
    .await;

    assert!(
        descriptions(&seen).contains(&"#1 prompt created: notes.txt".to_string()),
        "{seen:?}"
    );
    let requests = server.join().unwrap();
    let prompt = requests[2].1["messages"][1]["content"].as_str().unwrap();
    assert!(prompt.ends_with("created: notes.txt"), "{prompt}");
    assert!(!prompt.contains("results.csv"), "{prompt}");
}

fn set_up_folder() -> (tempfile::TempDir, Project) {
    let root = tempfile::tempdir().unwrap();
    let project = Project::new(root.path().to_path_buf());
    project.create().unwrap();
    (root, project)
}

fn keeping_session(
    project: &Project,
    reviewer: Option<Arc<dyn Reviewer>>,
) -> (Arc<StateKeeper>, UnboundedReceiver<Record>) {
    let state = Arc::new(StateKeeper::new(project.clone()));
    let mut session = Session::new(project.clone())
        .debounce(Duration::from_millis(50))
        .keeping_state(state.clone());
    if let Some(reviewer) = reviewer {
        session = session.reviewing(ReviewOptions::new(empty_dmp(), reviewer));
    }
    (state, session.start().unwrap())
}

/// Stops a session as `run` does.
fn stop(state: &StateKeeper, events: UnboundedReceiver<Record>) {
    drop(events);
    state.save().unwrap();
}

/// Runs a session long enough to save its first state, with nothing to report, and stops it.
async fn first_run(project: &Project) {
    let (state, events) = keeping_session(project, None);
    tokio::time::timeout(PATIENCE, async {
        while !matches!(project.folder_state(), Ok(Some(_))) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("no first state in time");
    stop(&state, events);
}

#[tokio::test]
async fn reports_what_changed_between_two_sessions_once_as_a_set_of_its_own() {
    let (root, project) = set_up_folder();
    let root = root.path();
    for path in ["same.csv", "edited.csv", "deleted.csv"] {
        fs::write(root.join(path), "old").unwrap();
    }
    first_run(&project).await;

    fs::write(root.join("created.csv"), "new").unwrap();
    fs::write(root.join("edited.csv"), "edited").unwrap();
    fs::remove_file(root.join("deleted.csv")).unwrap();
    let (endpoint, server) = fake_model(vec![in_line("All as planned.")]);
    let (state, mut events) = keeping_session(&project, Some(reviewer(endpoint)));
    let seen = until(
        &mut events,
        "#1 verdict: contradicts false []: All as planned.",
    )
    .await;
    stop(&state, events);

    assert_eq!(
        seen.iter()
            .map(|record| describe(&record.event))
            .filter(|event| event.contains("changes") || event.contains("prompt"))
            .collect::<Vec<_>>(),
        [
            r#"#1 changes since the last run [Deleted("deleted.csv"), Created("created.csv"), Changed("edited.csv")]"#,
            "#1 prompt deleted: deleted.csv",
        ]
    );
    let requests = server.join().unwrap();
    let prompt = requests[0].1["messages"][1]["content"].as_str().unwrap();
    assert!(
        prompt.ends_with(
            "What changed in the project folder since fair-witness last ran, while it was \
             not watching:\n\
             deleted: deleted.csv\n\
             created: created.csv\n\
             changed: edited.csv"
        ),
        "{prompt}"
    );

    // Nothing changed since, so the next change is the first thing to report.
    let (state, mut events) = keeping_session(&project, None);
    fs::write(root.join("later.csv"), "new").unwrap();
    until(&mut events, r#"#1 changes [Created("later.csv")]"#).await;
    stop(&state, events);
}

#[tokio::test]
async fn reports_nothing_the_first_time_and_nothing_new_in_a_set_with_no_review_to_wait_for() {
    let (root, project) = set_up_folder();
    let root = root.path();
    fs::write(root.join("there-before.csv"), "old").unwrap();

    let (state, mut events) = keeping_session(&project, None);
    fs::write(root.join("first.csv"), "new").unwrap();
    // There is no earlier state to differ from, so the first thing to report is this.
    until(&mut events, r#"#1 changes [Created("first.csv")]"#).await;
    tokio::time::timeout(PATIENCE, async {
        while !state.has_moved_past(Path::new("first.csv")) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the state did not move");
    stop(&state, events);

    let (state, mut events) = keeping_session(&project, None);
    fs::write(root.join("second.csv"), "new").unwrap();
    until(&mut events, r#"#1 changes [Created("second.csv")]"#).await;
    stop(&state, events);
}

#[tokio::test]
async fn brings_back_a_set_whose_review_failed_at_the_next_start() {
    let (root, project) = set_up_folder();
    let root = root.path();
    first_run(&project).await;

    let (state, mut events) = keeping_session(&project, Some(Scripted::new([refused()])));
    fs::write(root.join("a.csv"), "a").unwrap();
    until_decided(&mut events).await;
    stop(&state, events);

    let (state, mut events) = keeping_session(&project, Some(Scripted::new([fine()])));
    let seen = until(&mut events, "#1 verdict: contradicts false []: Fine.").await;
    stop(&state, events);

    assert_eq!(
        describe(&seen[0].event),
        r#"#1 changes since the last run [Created("a.csv")]"#
    );
    // Decided now, so that the next start has nothing left to report.
    let (state, mut events) = keeping_session(&project, None);
    fs::write(root.join("later.csv"), "new").unwrap();
    until(&mut events, r#"#1 changes [Created("later.csv")]"#).await;
    stop(&state, events);
}

#[tokio::test]
async fn brings_back_the_set_under_review_and_the_sets_queued_behind_it_as_one() {
    let (root, project) = set_up_folder();
    let root = root.path();
    first_run(&project).await;

    let (state, mut events) = keeping_session(&project, Some(Arc::new(Stalls)));
    fs::write(root.join("under-review.csv"), "a").unwrap();
    until(&mut events, "#1 reviewing").await;
    fs::write(root.join("queued.csv"), "b").unwrap();
    until(&mut events, r#"#2 changes [Created("queued.csv")]"#).await;
    stop(&state, events);

    let (state, mut events) = keeping_session(&project, None);
    until(
        &mut events,
        r#"#1 changes since the last run [Created("queued.csv"), Created("under-review.csv")]"#,
    )
    .await;
    stop(&state, events);
}

#[tokio::test]
async fn sees_an_edit_during_a_review_as_new_at_the_next_start() {
    let (root, project) = set_up_folder();
    let root = root.path();
    first_run(&project).await;

    let (release, released) = std::sync::mpsc::channel();
    let (endpoint, _server) = fake_model(vec![held(in_line("Results, as planned."), released)]);
    let (state, mut events) = keeping_session(&project, Some(reviewer(endpoint)));
    let results = root.join("results.csv");
    fs::write(&results, "a").unwrap();
    until(&mut events, "#1 request 1").await;
    fs::write(&results, "edited during the review").unwrap();
    release.send(()).unwrap();
    until(
        &mut events,
        "#1 verdict: contradicts false []: Results, as planned.",
    )
    .await;
    stop(&state, events);

    let (state, mut events) = keeping_session(&project, None);
    until(
        &mut events,
        r#"#1 changes since the last run [Changed("results.csv")]"#,
    )
    .await;
    stop(&state, events);
}

#[tokio::test]
async fn moves_past_a_settled_set_with_the_verdict_that_covered_it() {
    let (root, project) = set_up_folder();
    let root = root.path();
    first_run(&project).await;

    let results = root.join("results.csv");
    let scripted = Scripted::new([down(), fine()]);
    let (state, mut events) = keeping_session(&project, Some(scripted));
    fs::write(&results, "a").unwrap();
    until_decided(&mut events).await;
    fs::write(&results, "b").unwrap();
    until(&mut events, "#1 settled by #2").await;
    stop(&state, events);

    let (state, mut events) = keeping_session(&project, None);
    fs::write(root.join("later.csv"), "new").unwrap();
    until(&mut events, r#"#1 changes [Created("later.csv")]"#).await;
    stop(&state, events);
}

#[tokio::test]
async fn warns_about_a_state_it_cannot_read_and_starts_over() {
    let (root, project) = set_up_folder();
    let root = root.path();
    fs::write(root.join(".fair-witness/state.json"), "not json").unwrap();
    fs::write(root.join("there-before.csv"), "old").unwrap();

    let (state, mut events) = keeping_session(&project, None);
    let warned = tokio::time::timeout(PATIENCE, events.recv())
        .await
        .unwrap()
        .unwrap();
    fs::write(root.join("later.csv"), "new").unwrap();
    until(&mut events, r#"#1 changes [Created("later.csv")]"#).await;
    stop(&state, events);

    let Event::StateProblem { error } = warned.event else {
        panic!("{warned:?}");
    };
    assert!(
        error.starts_with(
            "could not read what the folder looked like when `run` last stopped, so what \
             changed since then is not reported and this run starts over: "
        ),
        "{error}"
    );
    assert!(matches!(project.folder_state(), Ok(Some(_))));
}

#[tokio::test]
async fn saves_nothing_over_a_folder_that_took_the_place_of_the_one_watched() {
    let parent = tempfile::tempdir().unwrap();
    let root = parent.path().join("project");
    let project = Project::new(root.clone());
    project.create().unwrap();
    first_run(&project).await;
    let saved = fs::read(root.join(".fair-witness/state.json")).unwrap();

    let (state, mut events) = keeping_session(&project, None);
    fs::write(root.join("a.csv"), "a").unwrap();
    until(&mut events, r#"#1 changes [Created("a.csv")]"#).await;
    fs::rename(&root, parent.path().join("moved")).unwrap();
    project.create().unwrap();
    while let Some(record) = tokio::time::timeout(PATIENCE, events.recv())
        .await
        .expect("the session went on after its folder moved")
    {
        let _ = record;
    }
    state.save().unwrap();

    assert!(!root.join(".fair-witness/state.json").exists());
    assert_eq!(
        fs::read(parent.path().join("moved/.fair-witness/state.json")).unwrap(),
        saved
    );
}

#[tokio::test]
async fn reviews_each_set_against_the_plan_as_damap_has_it_then() {
    let root = tempfile::tempdir().unwrap();
    let project = Project::new(root.path().to_path_buf());
    let before = json!({
        "dmp": {
            "project": [{ "title": "Soil samples" }],
            "dataset": [{ "personal_data": "no" }],
            "modified": "2026-11-06T09:00:00Z",
        },
        "id": "3",
    });
    let after = json!({
        "dmp": {
            "project": [{ "title": "Soil samples" }],
            "dataset": [{ "personal_data": "yes" }],
            "modified": "2026-11-07T10:00:00Z",
        },
        "id": "3",
    });
    let damap = fake_damap(vec![
        Download::Gives("first", before.clone()),
        Download::Gives("second", after.clone()),
    ]);
    project
        .save_credentials(&Credentials {
            damap: Some(DamapLogin {
                url: damap.url.clone(),
                login_server: Some(damap.login_server.clone()),
                refresh_token: "saved".to_string(),
            }),
            ai: None,
        })
        .unwrap();
    let (endpoint, server) = fake_model(vec![
        in_line("Against the plan before the edit."),
        in_line("Against the plan after the edit."),
    ]);
    let first = Dmp::from_rda(
        &rda_dmp(before),
        DmpOrigin::Downloaded,
        "Comparing changes with project #3 - Soil samples.".to_string(),
    );
    let mut events = Session::new(project.clone())
        .debounce(Duration::from_millis(50))
        .reviewing(
            ReviewOptions::new(first.clone(), reviewer(endpoint))
                .dmp_source(Arc::new(DamapDmp::new(project, damap.url.clone(), 3))),
        )
        .start()
        .unwrap();

    fs::write(root.path().join("notes.txt"), "Ask about consent").unwrap();
    let mut seen = until_decided(&mut events).await;
    fs::write(root.path().join("survey.csv"), "age\n42\n").unwrap();
    seen.extend(until_decided(&mut events).await);

    let requests = server.join().unwrap();
    let prompt = |index: usize| requests[index].1["messages"][1]["content"].to_string();
    assert!(
        prompt(0).contains(r#"\"personal_data\": \"no\""#),
        "{}",
        prompt(0)
    );
    assert!(
        prompt(1).contains(r#"\"personal_data\": \"yes\""#),
        "{}",
        prompt(1)
    );
    let new = Dmp::from_rda(&rda_dmp(after), DmpOrigin::Downloaded, String::new());
    let versions: Vec<&DmpVersion> = seen
        .iter()
        .filter_map(|record| match &record.event {
            Event::Trace {
                trace: Trace::DmpVersion(version),
                ..
            } => Some(version),
            _ => None,
        })
        .collect();
    assert_eq!(versions, [&first.version, &new.version]);
    assert_eq!(statuses(&seen), [(first.status.clone(), None)]);
    let setups: Vec<&str> = seen
        .iter()
        .filter_map(|record| match &record.event {
            Event::Trace {
                trace: Trace::Setup { dmp, .. },
                ..
            } => Some(dmp.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(setups, [first.text.as_str(), new.text.as_str()]);
    assert_eq!(
        damap.token_requests.join().unwrap().len(),
        2,
        "refreshes once before each review"
    );
}

/// A pre-filter named `.0` that gives what `.1` makes.
pub(super) struct Gives(
    pub(super) &'static str,
    pub(super) fn() -> anyhow::Result<StepOutcome>,
);

impl Step for Gives {
    fn name(&self) -> &'static str {
        self.0
    }

    fn run<'a>(&'a self, _: &'a Input<'a>) -> StepFuture<'a> {
        let outcome = (self.1)();
        Box::pin(async move { StepRun::from(outcome) })
    }
}

/// Reviews a new `analysis.py` with `pre_filters` and a model that finds nothing wrong, and gives
/// back what the session reported until the set was decided and the requests the model got.
async fn review_code_with(
    pre_filters: Vec<PreFilter>,
    replies: usize,
) -> (Vec<String>, Vec<Value>) {
    let root = tempfile::tempdir().unwrap();
    let verdict = json!({ "contradicts": false, "explanation": "Code is not data." });
    let (endpoint, server) = fake_model(vec![tool_call("report_verdict", verdict); replies]);
    let mut events = Session::new(Project::new(root.path().to_path_buf()))
        .debounce(Duration::from_millis(50))
        .reviewing(ReviewOptions::new(empty_dmp(), reviewer(endpoint)).pre_filters(pre_filters))
        .start()
        .unwrap();

    fs::write(root.path().join("analysis.py"), "print('fit')\n").unwrap();
    let seen = until_decided(&mut events).await;

    let asked = server
        .join()
        .unwrap()
        .into_iter()
        .map(|(_, body)| body)
        .collect();
    (descriptions(&seen), asked)
}

#[tokio::test]
async fn logs_what_shadow_steps_decided_and_asks_the_model_the_same_as_without_them() {
    let (plain, asked) = review_code_with(Vec::new(), 1).await;
    let shadows = vec![
        PreFilter::Shadow(Arc::new(FileTypes)),
        PreFilter::Shadow(Arc::new(Gives("finds", || {
            Ok(StepOutcome::Undecided {
                finding: Some("a finding the model must not see".to_string()),
            })
        }))),
        PreFilter::Shadow(Arc::new(Gives("fails", || Err(anyhow!("Jev is down"))))),
    ];

    let (shadowed, asked_with_shadows) = review_code_with(shadows, 1).await;

    assert_eq!(asked_with_shadows, asked);
    let mut expected = plain.clone();
    let after_dmp = 1 + expected
        .iter()
        .position(|line| line.starts_with("#1 DMP"))
        .unwrap();
    expected.splice(
        after_dmp..after_dmp,
        [
            "#1 file-types in shadow decided: contradicts false".to_string(),
            r#"#1 finds in shadow undecided: Some("a finding the model must not see")"#.to_string(),
            "#1 fails in shadow failed: Jev is down".to_string(),
        ],
    );
    assert_eq!(shadowed, expected);
    assert_eq!(
        shadowed[shadowed.len() - 2..],
        [
            "#1 model decided: contradicts false",
            "#1 verdict: contradicts false []: Code is not data.",
        ]
    );
}

#[tokio::test]
async fn names_the_pre_filter_that_decided_and_asks_the_model_nothing() {
    let (seen, asked) = review_code_with(vec![PreFilter::Deciding(Arc::new(FileTypes))], 0).await;

    assert!(asked.is_empty(), "{asked:?}");
    assert_eq!(
        seen[seen.len() - 2..],
        [
            "#1 file-types decided: contradicts false",
            "#1 verdict by file-types: contradicts false []: Every change is to analysis \
             code, notes, figures or folders, or is a rename that keeps the file type, which a \
             DMP does not cover.",
        ]
    );
}
