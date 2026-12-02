use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use tokio::sync::Notify;
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};

use crate::dmp::{Dmp, DmpSource};
use crate::project::{self, Project};
use crate::review::Reviewer;
use crate::state::{FolderState, StateKeeper};
use crate::watcher::{self, Change, FolderWatcher, WatchError};

mod event;
#[cfg(test)]
mod fixtures;
mod retry;
mod review_loop;

use event::Events;
pub use event::{Event, Record};
pub use retry::RETRY_WAITS;
use retry::{FailedSets, Undecided};
use review_loop::{ReviewLoop, move_past_unreviewed};

/// Watches a project folder and, given a DMP, reviews each change set against it.
pub struct Session {
    project: Project,
    debounce: Duration,
    review: Option<ReviewSettings>,
    dmp_source: Option<Arc<dyn DmpSource>>,
    retry_waits: Vec<Duration>,
    another_model: Arc<Notify>,
    log: Option<PathBuf>,
    state: Option<Arc<StateKeeper>>,
}

struct ReviewSettings {
    dmp: Dmp,
    reviewer: Arc<dyn Reviewer>,
}

impl Session {
    /// A session that reports changes without reviewing them.
    pub fn new(project: Project) -> Self {
        Self {
            project,
            debounce: watcher::DEBOUNCE,
            review: None,
            dmp_source: None,
            retry_waits: RETRY_WAITS.to_vec(),
            another_model: Arc::default(),
            log: None,
            state: None,
        }
    }

    /// Takes changes as one change set once the folder has been quiet for `debounce`.
    pub fn debounce(self, debounce: Duration) -> Self {
        Self { debounce, ..self }
    }

    /// Reviews each change set against `dmp` with `reviewer`.
    pub fn reviewing(self, dmp: Dmp, reviewer: Arc<dyn Reviewer>) -> Self {
        Self {
            review: Some(ReviewSettings { dmp, reviewer }),
            ..self
        }
    }

    /// Asks `source` for the DMP before each review, and goes on with the one it has when that
    /// fails.
    pub fn following(self, source: Arc<dyn DmpSource>) -> Self {
        Self {
            dmp_source: Some(source),
            ..self
        }
    }

    /// Waits `waits` before the further attempts at a failed set instead of `RETRY_WAITS`.
    pub fn retry_waits(self, waits: Vec<Duration>) -> Self {
        Self {
            retry_waits: waits,
            ..self
        }
    }

    /// Sends every failed set again when `another_model` is notified, with its waits from the
    /// start, since what failed may have been the model.
    pub fn trying_again_on(self, another_model: Arc<Notify>) -> Self {
        Self {
            another_model,
            ..self
        }
    }

    /// Also adds every event to the file at `path`, as a line of JSON.
    pub fn logging_to(self, path: PathBuf) -> Self {
        Self {
            log: Some(path),
            ..self
        }
    }

    /// Reports what changed since the last run as a first set of its own, and has `state` move
    /// past each set once it is decided. The caller saves `state` when it stops, since the session
    /// only saves it now and then.
    pub fn keeping_state(self, state: Arc<StateKeeper>) -> Self {
        Self {
            state: Some(state),
            ..self
        }
    }

    /// Starts watching. The session runs until the receiver is dropped or watching stops, and
    /// drops the review in progress and the failed sets then. Where the state is kept, they come
    /// back at the next start, since it has not moved past them.
    pub fn start(self) -> Result<UnboundedReceiver<Record>> {
        let Self {
            project,
            debounce,
            review,
            dmp_source,
            retry_waits,
            another_model,
            log,
            state,
        } = self;
        let mut watcher = FolderWatcher::new(project.root(), debounce)?;
        // The rules the watcher read when it started, so that the model may read exactly what
        // the watcher reports.
        let filter = watcher.filter().clone();
        // Only a state has any use for it, and it can be large.
        let kept = state
            .clone()
            .map(|state| (state, watcher.take_first_look()));
        let log = log.as_deref().map(project::append_private).transpose()?;
        let (sender, received) = mpsc::unbounded_channel();
        let events = Arc::new(Events::new(sender, log));
        let (queue, queued) = mpsc::unbounded_channel();
        let review_loop = review.map(|ReviewSettings { dmp, reviewer }| ReviewLoop {
            reviewer,
            dmp,
            dmp_source,
            root: project.root().to_path_buf(),
            filter: filter.clone(),
            events: events.clone(),
            state: state.clone(),
            failed: FailedSets::new(retry_waits),
            another_model,
        });
        let reviews = tokio::spawn({
            let events = events.clone();
            let state = state.clone();
            async move {
                let reviewing = async {
                    match review_loop {
                        Some(mut review_loop) => review_loop.run(queued).await,
                        None => move_past_unreviewed(queued, state.as_deref(), &filter).await,
                    }
                };
                tokio::select! {
                    () = reviewing => {}
                    () = events.sender.closed() => {}
                    () = save_state_when_due(state.clone(), &events) => {}
                }
            }
        });
        // The watcher runs in a task of its own, so that a long review holds up neither the
        // watcher's timing of the next set nor its look at the files the next events name,
        // which may be gone by the time the review ends.
        tokio::spawn(async move {
            let stopped = tokio::select! {
                stopped = watch(watcher, kept, &events, &queue) => stopped,
                () = events.sender.closed() => None,
                // The reviews are gone only after a panic, and then the session ends at once
                // rather than look as if it still reviewed.
                () = queue.closed() => None,
            };
            if let Some(error) = stopped {
                if let Some(state) = &state {
                    state.stop_saving();
                }
                // No review can read the folder any more, and why watching stopped comes last.
                reviews.abort();
                let _ = reviews.await;
                events.send(Event::WatchStopped { error });
            }
        });
        Ok(received)
    }
}

/// Saves the state now and then, and says when that fails. It never ends.
async fn save_state_when_due(state: Option<Arc<StateKeeper>>, events: &Events) {
    match state {
        Some(state) => {
            let report = |error| events.send(Event::StateProblem { error });
            state.save_when_due(report).await;
        }
        None => std::future::pending().await,
    }
}

/// Numbers each change set the watcher ends, reports it and queues it for review, and gives
/// the error that stopped watching, if one did.
async fn watch(
    mut watcher: FolderWatcher,
    kept: Option<(Arc<StateKeeper>, FolderState)>,
    events: &Events,
    queue: &UnboundedSender<(usize, Undecided)>,
) -> Option<String> {
    let mut set = 0;
    if let Some((state, first_look)) = kept {
        // In the background, since the session is up by now, and a large state on a slow drive
        // takes a while to read. Later changes wait as events, so that nothing falls in between.
        let (filter, root_id) = (watcher.filter().clone(), watcher.root_id());
        let started =
            tokio::task::spawn_blocking(move || state.start(first_look, &filter, root_id)).await;
        let started = started.unwrap_or_default();
        for error in started.problems {
            events.send(Event::StateProblem { error });
        }
        if !started.changes.is_empty() {
            set += 1;
            if !report_set(events, queue, set, started.changes, true) {
                return None;
            }
        }
    }
    loop {
        let changes = match watcher.next().await {
            Ok(changes) => changes,
            Err(WatchError::Failed(errors)) => {
                events.send(Event::WatchErrors { set, errors });
                continue;
            }
            Err(WatchError::Gone) => {
                return Some(
                    "the project folder was moved or deleted, so it is no longer watched; start \
                     `fair-witness run` again in its new place"
                        .to_string(),
                );
            }
            Err(WatchError::Stopped(error)) => return Some(error),
        };
        set += 1;
        if !report_set(events, queue, set, changes, false) {
            return None;
        }
    }
}

/// Reports change set `set` and queues it for review, and gives false when no review is left to
/// take it.
fn report_set(
    events: &Events,
    queue: &UnboundedSender<(usize, Undecided)>,
    set: usize,
    changes: Vec<Change>,
    since_last_run: bool,
) -> bool {
    events.send(Event::Changes {
        set,
        changes: changes.clone(),
        since_last_run,
    });
    queue
        .send((set, Undecided::new(changes, since_last_run)))
        .is_ok()
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;
    use std::sync::Arc;
    use std::time::Duration;

    use serde_json::json;
    use tokio::sync::mpsc::UnboundedReceiver;

    use super::fixtures::{Scripted, describe, descriptions, down, fine, refused, statuses};
    use super::{Event, Record, Session};
    use crate::dmp::{DamapDmp, Dmp, DmpOrigin, DmpVersion};
    use crate::model::{Effort, ModelChoice};
    use crate::project::{Credentials, DamapLogin, Project};
    use crate::review::{Input, ModelReviewer, ReviewFuture, Reviewer, Trace};
    use crate::state::StateKeeper;
    use crate::testing::{
        Download, Reply, api, empty_dmp, fake_damap, fake_model, held, no_answer,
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

    /// A reviewer with a bug that makes it panic.
    struct Panics;

    impl Reviewer for Panics {
        fn review<'a>(
            &'a self,
            _: &'a Input<'a>,
            _: &'a (dyn Fn(Trace) + Sync),
        ) -> ReviewFuture<'a> {
            Box::pin(async { panic!("the reviewer panicked, as this test wants") })
        }
    }

    #[tokio::test]
    async fn ends_when_a_review_panics() {
        let root = tempfile::tempdir().unwrap();
        let mut events = Session::new(Project::new(root.path().to_path_buf()))
            .debounce(Duration::from_millis(50))
            .reviewing(empty_dmp(), Arc::new(Panics))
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
                "#1 DMP File 44136fa355b3",
            ]
        );
    }

    /// A reviewer that never decides, as a slow model.
    struct Stalls;

    impl Reviewer for Stalls {
        fn review<'a>(
            &'a self,
            _: &'a Input<'a>,
            _: &'a (dyn Fn(Trace) + Sync),
        ) -> ReviewFuture<'a> {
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
            .reviewing(empty_dmp(), Arc::new(Stalls))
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
                "#1 DMP File 44136fa355b3",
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
            .reviewing(empty_dmp(), reviewer(endpoint))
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
                "#3 verdict: contradicts false (None): Nothing is left to check.",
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
                "#1 DMP File 44136fa355b3",
                "#1 setup with DMP {}",
                "#1 model test",
                "#1 prompt created: results.csv",
                "#1 request 1",
                r#"#2 changes [Changed("results.csv")]"#,
                r#"#3 changes [Deleted("results.csv")]"#,
                "#1 reply 1: report_verdict",
                "#1 verdict: contradicts false (None): Results, as planned.",
                "#2 reviewing",
                "#2 DMP File 44136fa355b3",
                "#2 prompt changed: results.csv (gone since, so it can no longer be read)",
                "#2 request 1",
                "#2 reply 1: report_verdict",
                "#2 verdict: contradicts false (None): New results, as planned.",
                "#3 reviewing",
                "#3 DMP File 44136fa355b3",
                "#3 prompt deleted: results.csv",
                "#3 request 1",
                "#3 reply 1: report_verdict",
                "#3 verdict: contradicts false (None): Nothing is left to check.",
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
                    "dmp_field": "dataset[0].personal_data",
                    "explanation": "Patient names, but the DMP says no personal data."
                }),
            ),
        ]);
        let project = Project::new(root.path().to_path_buf());
        let log = project.run_log().unwrap().events;
        let mut events = Session::new(project)
            .debounce(Duration::from_millis(50))
            .reviewing(empty_dmp(), reviewer(endpoint))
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
                "#1 DMP File 44136fa355b3",
                "#1 setup with DMP {}",
                "#1 model test",
                "#1 prompt created: notes.txt",
                "#1 request 1",
                "#1 reply 1: report_verdict",
                "#1 verdict: contradicts false (None): Notes are not data.",
                r#"#2 changes [Created("patients.csv")]"#,
                "#2 reviewing",
                "#2 DMP File 44136fa355b3",
                "#2 prompt created: patients.csv",
                "#2 request 1",
                "#2 reply 1: read_file",
                "#2 read_file: name\nAnna Muster\n",
                "#2 request 2",
                "#2 reply 2: report_verdict",
                "#2 verdict: contradicts true (Some(\"dataset[0].personal_data\")): \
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
            .reviewing(empty_dmp(), Arc::new(reviewer))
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
                "#1 DMP File 44136fa355b3",
                "#1 setup with DMP {}",
                "#1 model test",
                "#1 prompt created: notes.txt",
                "#1 request 1",
                "#1 request 1 waits 2000 ms: the API did not answer within 1 s",
                "#1 failed: the model test gave no verdict within 2 s",
                "#1 attempt 1 failed, again in 60000 ms: the model test gave no verdict within 2 s",
                r#"#2 changes [Created("survey.csv")]"#,
                "#2 reviewing",
                "#2 DMP File 44136fa355b3",
                "#2 prompt created: survey.csv",
                "#2 request 1",
                "#2 reply 1: report_verdict",
                "#2 verdict: contradicts false (None): Survey answers, as planned.",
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
            .reviewing(empty_dmp(), reviewer(endpoint))
            .start()
            .unwrap();

        fs::write(root.path().join("notes.txt"), "Ask about consent").unwrap();
        let mut seen = until_decided(&mut events).await;
        fs::write(root.path().join("survey.csv"), "age\n42\n").unwrap();
        seen.extend(
            until(
                &mut events,
                "#1 verdict: contradicts false (None): Notes are not data.",
            )
            .await,
        );

        assert_eq!(
            descriptions(&seen),
            [
                r#"#1 changes [Created("notes.txt")]"#.to_string(),
                "#1 reviewing".to_string(),
                "#1 DMP File 44136fa355b3".to_string(),
                "#1 setup with DMP {}".to_string(),
                "#1 model test".to_string(),
                "#1 prompt created: notes.txt".to_string(),
                "#1 request 1".to_string(),
                "#1 failed: the API answered 429 Too Many Requests: Daily quota exceeded."
                    .to_string(),
                format!("#1 attempt 1 failed, again in 60000 ms: {OUT_OF_QUOTA}"),
                r#"#2 changes [Created("survey.csv")]"#.to_string(),
                "#2 reviewing".to_string(),
                "#2 DMP File 44136fa355b3".to_string(),
                "#2 prompt created: survey.csv".to_string(),
                "#2 request 1".to_string(),
                "#2 reply 1: report_verdict".to_string(),
                "#2 verdict: contradicts false (None): Survey answers, as planned.".to_string(),
                "#1 reviewing".to_string(),
                "#1 DMP File 44136fa355b3".to_string(),
                "#1 prompt created: notes.txt".to_string(),
                "#1 request 1".to_string(),
                "#1 reply 1: report_verdict".to_string(),
                "#1 verdict: contradicts false (None): Notes are not data.".to_string(),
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
            .reviewing(empty_dmp(), reviewer(endpoint))
            .start()
            .unwrap();
        let results = root.path().join("results.csv");

        fs::write(&results, "a").unwrap();
        until_decided(&mut events).await;
        fs::write(&results, "b").unwrap();
        until(
            &mut events,
            "#2 verdict: contradicts false (None): New results, as planned.",
        )
        .await;
        let settled = events.recv().await.unwrap();
        // The next set goes straight to the model, with nothing for the settled set before it.
        fs::write(root.path().join("notes.txt"), "Ask about consent").unwrap();
        let next = until(
            &mut events,
            "#3 verdict: contradicts false (None): Notes are not data.",
        )
        .await;

        assert_eq!(settled.event, Event::Settled { set: 1, by: 2 });
        assert_eq!(settled.event.decided_set(), Some(1));
        assert_eq!(
            descriptions(&next),
            [
                r#"#3 changes [Created("notes.txt")]"#,
                "#3 reviewing",
                "#3 DMP File 44136fa355b3",
                "#3 prompt created: notes.txt",
                "#3 request 1",
                "#3 reply 1: report_verdict",
                "#3 verdict: contradicts false (None): Notes are not data.",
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
            .reviewing(empty_dmp(), reviewer(endpoint))
            .start()
            .unwrap();
        let results = root.path().join("results.csv");

        fs::write(&results, "a").unwrap();
        fs::write(root.path().join("notes.txt"), "Ask about consent").unwrap();
        until_decided(&mut events).await;
        fs::write(&results, "b").unwrap();
        let seen = until(
            &mut events,
            "#1 verdict: contradicts false (None): Notes are not data.",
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

    /// A folder that is set up, as a session that keeps its state needs.
    fn set_up_folder() -> (tempfile::TempDir, Project) {
        let root = tempfile::tempdir().unwrap();
        let project = Project::new(root.path().to_path_buf());
        project.create().unwrap();
        (root, project)
    }

    /// A session of `project` that keeps its state, with `reviewer` to review if there is one.
    fn keeping_session(
        project: &Project,
        reviewer: Option<Arc<dyn Reviewer>>,
    ) -> (Arc<StateKeeper>, UnboundedReceiver<Record>) {
        let state = Arc::new(StateKeeper::new(project.clone()));
        let mut session = Session::new(project.clone())
            .debounce(Duration::from_millis(50))
            .keeping_state(state.clone());
        if let Some(reviewer) = reviewer {
            session = session.reviewing(empty_dmp(), reviewer);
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
            "#1 verdict: contradicts false (None): All as planned.",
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
            // The look at a set's paths comes right after the set, with no review to wait for.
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
        let seen = until(&mut events, "#1 verdict: contradicts false (None): Fine.").await;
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
            "#1 verdict: contradicts false (None): Results, as planned.",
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
            "project": [{ "title": "Soil samples" }],
            "dataset": [{ "personal_data": "no" }],
        });
        let after = json!({
            "project": [{ "title": "Soil samples" }],
            "dataset": [{ "personal_data": "yes" }],
            "modified": "2026-11-07T10:00:00.000+00:00",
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
        let first = Dmp::from_madmp(
            &before,
            DmpOrigin::Downloaded,
            "Comparing changes with project #3 - Soil samples.".to_string(),
        )
        .unwrap();
        let mut events = Session::new(project.clone())
            .debounce(Duration::from_millis(50))
            .reviewing(first.clone(), reviewer(endpoint))
            .following(Arc::new(DamapDmp::new(project, damap.url.clone(), 3)))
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
        let new = Dmp::from_madmp(&after, DmpOrigin::Downloaded, String::new()).unwrap();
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
}
