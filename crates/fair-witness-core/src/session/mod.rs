use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Result, anyhow};
use tokio::sync::Notify;
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};
use tokio::time::Instant;

use crate::dmp::{Dmp, DmpSource, kept_warning};
use crate::project::{self, Project};
use crate::review::{Input, Refused, Reviewer, Trace, Verdict, spoken};
use crate::state::{FolderState, StateKeeper};
use crate::watcher::{self, Change, Filter, FolderWatcher, WatchError};

mod event;
#[cfg(test)]
mod fixtures;

use event::Events;
pub use event::{Event, Record};

/// How long a change set whose review failed waits before each further attempt. Its reviews have
/// already waited out what goes away within minutes, so these outlast an API that is down for
/// half an hour, without asking again and again one that stays down.
pub const RETRY_WAITS: [Duration; 5] = [
    Duration::from_secs(60),
    Duration::from_secs(2 * 60),
    Duration::from_secs(5 * 60),
    Duration::from_secs(15 * 60),
    Duration::from_secs(15 * 60),
];

/// How long asking for the DMP may hold up a review, for all its requests together, since each has
/// a limit of 15 s of its own.
const DMP_WITHIN: Duration = Duration::from_secs(20);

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
        let mut watcher = FolderWatcher::new(self.project.root(), self.debounce)?;
        // The rules the watcher read when it started, so that the model may read exactly what
        // the watcher reports.
        let filter = watcher.filter().clone();
        // Only a state has any use for it, and it can be large.
        let first_look = self.state.is_some().then_some(watcher.take_first_look());
        let log = self
            .log
            .as_deref()
            .map(project::append_private)
            .transpose()?;
        let (sender, received) = mpsc::unbounded_channel();
        let events = Arc::new(Events::new(sender, log));
        let (queue, queued) = mpsc::unbounded_channel();
        let state = self.state.clone();
        let reviews = tokio::spawn({
            let events = events.clone();
            let state = state.clone();
            async move {
                tokio::select! {
                    () = self.review_queued(queued, &filter, &events) => {}
                    () = events.sender.closed() => {}
                    () = save_state_when_due(state, &events) => {}
                }
            }
        });
        // The watcher runs in a task of its own, so that a long review holds up neither the
        // watcher's timing of the next set nor its look at the files the next events name,
        // which may be gone by the time the review ends.
        tokio::spawn(async move {
            let stopped = tokio::select! {
                stopped = watch(watcher, first_look, state.clone(), &events, &queue) => stopped,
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

    // Reviews run one after another, so a review that newer changes make moot still finishes, and
    // the sets that came meanwhile wait in `queued`. A failed set that is due goes first, the
    // oldest of them, and until then it holds up nothing. A review stays limited by its timeout,
    // so the sets in `queued` always get their turn.
    async fn review_queued(
        &self,
        mut queued: UnboundedReceiver<(usize, Undecided)>,
        filter: &Filter,
        events: &Events,
    ) {
        let Some(settings) = &self.review else {
            // With no review to wait for, the state moves as soon as a set is reported.
            while let Some((set, undecided)) = queued.recv().await {
                if let Some(state) = &self.state {
                    state.before_review(set, &undecided.changes, filter).await;
                    state.decided(set);
                }
            }
            return;
        };
        let mut failed = FailedSets::new(self.retry_waits.clone());
        let mut dmp = settings.dmp.clone();
        let mut more_to_come = true;
        loop {
            // A model chosen during the last review counts before the next one starts, or a set
            // that the new model refuses would go again for a choice it was already refused under.
            tokio::select! {
                biased;
                () = self.another_model.notified() => failed.start_over(),
                () = std::future::ready(()) => {}
            }
            let (set, undecided) = match failed.take_due(Instant::now()) {
                Some(due) => due,
                None => {
                    let next_due = failed.next_due();
                    if !more_to_come && next_due.is_none() {
                        return;
                    }
                    tokio::select! {
                        biased;
                        () = self.another_model.notified() => {
                            failed.start_over();
                            continue;
                        }
                        () = sleep_until(next_due) => continue,
                        next = queued.recv(), if more_to_come => match next {
                            Some(next) => next,
                            None => {
                                more_to_come = false;
                                continue;
                            }
                        },
                    }
                }
            };
            match self
                .review_set(settings, &mut dmp, set, &undecided, filter, events)
                .await
            {
                Ok(verdict) => {
                    if let Some(state) = &self.state {
                        state.decided(set);
                    }
                    events.send(Event::Verdict { set, verdict });
                    failed.settle(set, &undecided.changes, events);
                }
                Err(e) => events.send(failed.add(set, undecided, &e)),
            }
        }
    }

    async fn review_set(
        &self,
        settings: &ReviewSettings,
        dmp: &mut Dmp,
        set: usize,
        undecided: &Undecided,
        filter: &Filter,
        events: &Events,
    ) -> Result<Verdict> {
        if let Some(state) = &self.state {
            state.before_review(set, &undecided.changes, filter).await;
        }
        events.send(Event::Reviewing { set });
        if let Some(source) = &self.dmp_source {
            bring_up_to_date(dmp, source.as_ref(), events).await;
        }
        let trace = |trace| events.send(Event::Trace { set, trace });
        trace(Trace::DmpVersion(dmp.version.clone()));
        let root = self.project.root();
        let input = Input {
            root,
            filter,
            dmp: &dmp.text,
            changes: &undecided.changes,
            since_last_run: undecided.since_last_run,
        };
        settings.reviewer.review(&input, &trace).await
    }
}

/// Asks `source` for the DMP as it is now and reports what that changes for the reviews. When it
/// gives none, `dmp` stands, since a DMP that cannot be fetched never fails a review.
async fn bring_up_to_date(dmp: &mut Dmp, source: &dyn DmpSource, events: &Events) {
    let fetched = tokio::time::timeout(DMP_WITHIN, source.fetch())
        .await
        .unwrap_or_else(|_| Err(anyhow!("no answer within {}", spoken(DMP_WITHIN))));
    let next = fetched.unwrap_or_else(|e| {
        let warning = kept_warning(dmp.version.origin, &e);
        tracing::warn!("{warning}");
        Dmp {
            warning: Some(warning),
            ..dmp.clone()
        }
    });
    if next.version != dmp.version || next.status != dmp.status || next.warning != dmp.warning {
        events.send(Event::DmpStatus {
            status: next.status.clone(),
            version: next.version.clone(),
            warning: next.warning.clone(),
        });
    }
    *dmp = next;
}

/// Resolves at `due`, and without one never.
async fn sleep_until(due: Option<Instant>) {
    match due {
        Some(due) => tokio::time::sleep_until(due).await,
        None => std::future::pending().await,
    }
}

/// A change set on its way to a verdict.
struct Undecided {
    /// What is left of it, without what a newer set's verdict covered.
    changes: Vec<Change>,
    /// Whether the changes were made since the last run, as the model is told.
    since_last_run: bool,
    /// How many of its reviews failed.
    failures: usize,
    /// How many of the waits it has had.
    waited: usize,
    /// When it goes again by itself, if it does.
    due: Option<Instant>,
}

impl Undecided {
    fn new(changes: Vec<Change>, since_last_run: bool) -> Self {
        Self {
            changes,
            since_last_run,
            failures: 0,
            waited: 0,
            due: None,
        }
    }
}

/// The change sets whose reviews failed, oldest first, which never merge, so that each number
/// keeps one verdict.
struct FailedSets {
    waits: Vec<Duration>,
    sets: BTreeMap<usize, Undecided>,
}

impl FailedSets {
    fn new(waits: Vec<Duration>) -> Self {
        Self {
            waits,
            sets: BTreeMap::new(),
        }
    }

    /// Takes the oldest set that is due at `now`.
    fn take_due(&mut self, now: Instant) -> Option<(usize, Undecided)> {
        let set = self
            .sets
            .iter()
            .find(|(_, undecided)| undecided.due.is_some_and(|due| due <= now))
            .map(|(set, _)| *set)?;
        self.sets.remove_entry(&set)
    }

    fn next_due(&self) -> Option<Instant> {
        self.sets.values().filter_map(|set| set.due).min()
    }

    /// Keeps `set` for its next attempt after a review that failed with `error`, and gives the
    /// event that says so. A refusal gets no timed attempts, since it would only come back.
    fn add(&mut self, set: usize, mut undecided: Undecided, error: &anyhow::Error) -> Event {
        undecided.failures += 1;
        let wait = match error.downcast_ref::<Refused>() {
            Some(_) => None,
            None => self.waits.get(undecided.waited).copied(),
        };
        undecided.waited += usize::from(wait.is_some());
        undecided.due = wait.map(|wait| Instant::now() + wait);
        let attempt = undecided.failures;
        self.sets.insert(set, undecided);
        Event::ReviewFailed {
            set,
            error: format!("{error:#}"),
            attempt,
            retry_in_ms: wait.map(|wait| u64::try_from(wait.as_millis()).unwrap_or(u64::MAX)),
        }
    }

    /// Takes in the verdict on the set `by`, for `changes`. A review reads the folder as it is
    /// then, so the verdict also covers those paths in older sets, and it shows that the API
    /// works again, so the waits end. A refusal stays, since a verdict does not lift it.
    fn settle(&mut self, by: usize, changes: &[Change], events: &Events) {
        let covered: HashSet<&Path> = changes.iter().flat_map(Change::paths).collect();
        self.sets.retain(|&set, undecided| {
            if set > by {
                return true;
            }
            undecided
                .changes
                .retain(|change| !change.paths().iter().all(|path| covered.contains(path)));
            if undecided.changes.is_empty() {
                events.send(Event::Settled { set, by });
            }
            !undecided.changes.is_empty()
        });
        let now = Instant::now();
        for undecided in self.sets.values_mut() {
            if undecided.due.is_some() {
                undecided.due = Some(now);
            }
        }
    }

    /// Makes every set due at once, with all its waits still to come.
    fn start_over(&mut self) {
        let now = Instant::now();
        for undecided in self.sets.values_mut() {
            undecided.waited = 0;
            undecided.due = Some(now);
        }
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
    first_look: Option<FolderState>,
    state: Option<Arc<StateKeeper>>,
    events: &Events,
    queue: &UnboundedSender<(usize, Undecided)>,
) -> Option<String> {
    let mut set = 0;
    if let (Some(state), Some(first_look)) = (state, first_look) {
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
            events.send(Event::Changes {
                set,
                changes: started.changes.clone(),
                since_last_run: true,
            });
            if queue
                .send((set, Undecided::new(started.changes, true)))
                .is_err()
            {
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
        events.send(Event::Changes {
            set,
            changes: changes.clone(),
            since_last_run: false,
        });
        if queue.send((set, Undecided::new(changes, false))).is_err() {
            return None;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::fs;
    use std::sync::Mutex;

    use serde_json::json;

    use super::fixtures::{describe, descriptions};
    use super::*;
    use crate::dmp::{DamapDmp, DmpFuture, DmpOrigin, DmpVersion};
    use crate::model::{Effort, ModelChoice};
    use crate::project::{Credentials, DamapLogin};
    use crate::review::{ModelReviewer, ReviewFuture};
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

    #[test]
    fn covers_a_rename_only_with_both_its_names() {
        let changed = |path: &str| Change::Changed(path.into());
        let renamed = Change::Renamed {
            from: "a.csv".into(),
            to: "b.csv".into(),
        };
        let (sender, mut received) = mpsc::unbounded_channel();
        let events = Events::new(sender, None);
        let mut failed = FailedSets::new(Vec::new());
        failed.add(
            2,
            Undecided::new(vec![renamed.clone()], false),
            &anyhow::anyhow!("down"),
        );

        failed.settle(3, &[changed("b.csv")], &events);
        assert_eq!(failed.sets[&2].changes, [renamed]);
        // A verdict on an older set covers nothing of a newer one.
        failed.settle(1, &[changed("a.csv"), changed("b.csv")], &events);
        assert!(received.try_recv().is_err());

        failed.settle(3, &[changed("a.csv"), changed("b.csv")], &events);
        assert!(failed.sets.is_empty());
        assert_eq!(
            received.try_recv().unwrap().event,
            Event::Settled { set: 2, by: 3 }
        );
    }

    /// A reviewer that gives `answers` in turn and then fails, and notes when it was asked about what.
    struct Scripted {
        answers: Mutex<VecDeque<Result<Verdict>>>,
        asked: Mutex<Vec<(Instant, Vec<Change>)>>,
    }

    impl Scripted {
        fn new(answers: impl IntoIterator<Item = Result<Verdict>>) -> Arc<Self> {
            Arc::new(Self {
                answers: Mutex::new(answers.into_iter().collect()),
                asked: Mutex::default(),
            })
        }

        /// The paths it was asked about, in turn.
        fn paths(&self) -> Vec<String> {
            let asked = self.asked.lock().unwrap();
            asked
                .iter()
                .map(|(_, changes)| changes[0].path().display().to_string())
                .collect()
        }

        /// How long after the first time it was asked each later time was.
        fn since_first(&self) -> Vec<Duration> {
            let asked = self.asked.lock().unwrap();
            asked
                .iter()
                .map(|(at, _)| at.duration_since(asked[0].0))
                .collect()
        }
    }

    impl Reviewer for Scripted {
        fn review<'a>(
            &'a self,
            input: &'a Input<'a>,
            _: &'a (dyn Fn(Trace) + Sync),
        ) -> ReviewFuture<'a> {
            self.asked
                .lock()
                .unwrap()
                .push((Instant::now(), input.changes.to_vec()));
            let answer = self.answers.lock().unwrap().pop_front();
            Box::pin(async { answer.unwrap_or_else(|| Err(anyhow::anyhow!("the API is down"))) })
        }
    }

    fn fine() -> Result<Verdict> {
        Ok(Verdict {
            contradicts: false,
            dmp_field: None,
            explanation: "Fine.".to_string(),
        })
    }

    fn down() -> Result<Verdict> {
        Err(anyhow::anyhow!("the API is down"))
    }

    fn refused() -> Result<Verdict> {
        Err(anyhow::Error::new(Refused("the key expired".to_string())).context("the model failed"))
    }

    /// Change set `set`, which creates `path`.
    fn created(set: usize, path: &str) -> (usize, Undecided) {
        (
            set,
            Undecided::new(vec![Change::Created(path.into())], false),
        )
    }

    /// What the reviews of a session report and what feeds them, without a watcher, so that a test
    /// can run in paused time, where the waits take no time.
    struct Reviews {
        session: Session,
        filter: Filter,
        events: Events,
        reported: UnboundedReceiver<Record>,
        _root: tempfile::TempDir,
    }

    impl Reviews {
        fn new(scripted: Arc<Scripted>) -> Self {
            let root = tempfile::tempdir().unwrap();
            let (sender, reported) = mpsc::unbounded_channel();
            Self {
                session: Session::new(Project::new(root.path().to_path_buf()))
                    .reviewing(empty_dmp(), scripted),
                filter: Filter::new(root.path()).unwrap(),
                events: Events::new(sender, None),
                reported,
                _root: root,
            }
        }

        /// Reviews what `queued` holds, with the channel still open while `meanwhile` runs, so that
        /// only the waits can decide what goes next.
        async fn run(
            &self,
            queued: UnboundedReceiver<(usize, Undecided)>,
            meanwhile: impl Future<Output = ()>,
        ) {
            tokio::select! {
                () = self.session.review_queued(queued, &self.filter, &self.events) => {
                    panic!("the reviews ended while more could come");
                }
                () = meanwhile => {}
            }
        }

        /// The attempts that failed so far, with the wait each announced.
        fn failures(&mut self) -> Vec<(usize, usize, Option<u64>)> {
            let mut failures = Vec::new();
            while let Ok(record) = self.reported.try_recv() {
                if let Event::ReviewFailed {
                    set,
                    attempt,
                    retry_in_ms,
                    ..
                } = record.event
                {
                    failures.push((set, attempt, retry_in_ms));
                }
            }
            failures
        }
    }

    const DAY: Duration = Duration::from_secs(24 * 60 * 60);

    #[tokio::test(start_paused = true)]
    async fn stops_after_five_more_attempts_at_the_set_waits() {
        let scripted = Scripted::new([]);
        let mut reviews = Reviews::new(scripted.clone());
        let (queue, queued) = mpsc::unbounded_channel();
        queue.send(created(1, "a.csv")).unwrap();
        // Also when no more sets can come, as after watching ended without an error.
        drop(queue);

        reviews
            .session
            .review_queued(queued, &reviews.filter, &reviews.events)
            .await;

        let minutes = |minutes: u64| Duration::from_secs(minutes * 60);
        assert_eq!(
            scripted.since_first(),
            [
                minutes(0),
                minutes(1),
                minutes(3),
                minutes(8),
                minutes(23),
                minutes(38)
            ]
        );
        assert_eq!(
            reviews.failures(),
            [
                (1, 1, Some(60_000)),
                (1, 2, Some(120_000)),
                (1, 3, Some(300_000)),
                (1, 4, Some(900_000)),
                (1, 5, Some(900_000)),
                (1, 6, None),
            ]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn makes_the_waiting_sets_due_at_once_oldest_first_with_any_verdict() {
        let scripted = Scripted::new([down(), down(), fine(), fine(), fine()]);
        let mut reviews = Reviews::new(scripted.clone());
        let (queue, queued) = mpsc::unbounded_channel();
        for (set, path) in [(1, "a.csv"), (2, "b.csv"), (3, "c.csv")] {
            queue.send(created(set, path)).unwrap();
        }

        reviews.run(queued, tokio::time::sleep(DAY)).await;

        assert_eq!(
            scripted.paths(),
            ["a.csv", "b.csv", "c.csv", "a.csv", "b.csv"]
        );
        assert_eq!(scripted.since_first(), [Duration::ZERO; 5]);
        assert_eq!(
            reviews.failures(),
            [(1, 1, Some(60_000)), (2, 1, Some(60_000))]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn holds_up_no_newer_set_while_a_failed_one_waits() {
        let scripted = Scripted::new([down(), fine(), fine()]);
        let reviews = Reviews::new(scripted.clone());
        let (queue, queued) = mpsc::unbounded_channel();
        queue.send(created(1, "a.csv")).unwrap();

        reviews
            .run(queued, async {
                // Well before the first wait ends.
                tokio::time::sleep(Duration::from_secs(1)).await;
                queue.send(created(2, "b.csv")).unwrap();
                tokio::time::sleep(DAY).await;
            })
            .await;

        assert_eq!(scripted.paths(), ["a.csv", "b.csv", "a.csv"]);
        assert_eq!(
            scripted.since_first(),
            [
                Duration::ZERO,
                Duration::from_secs(1),
                Duration::from_secs(1)
            ]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn sends_a_refused_set_again_only_when_a_model_is_chosen() {
        let scripted = Scripted::new([refused(), fine(), fine()]);
        let another_model = Arc::new(Notify::new());
        let mut reviews = Reviews::new(scripted.clone());
        reviews.session = reviews.session.trying_again_on(another_model.clone());
        let (queue, queued) = mpsc::unbounded_channel();
        queue.send(created(1, "a.csv")).unwrap();

        let paths = Mutex::new(Vec::new());
        reviews
            .run(queued, async {
                tokio::time::sleep(DAY).await;
                paths.lock().unwrap().push(scripted.paths());
                // A verdict from the same model does not lift it either.
                queue.send(created(2, "b.csv")).unwrap();
                tokio::time::sleep(DAY).await;
                paths.lock().unwrap().push(scripted.paths());
                another_model.notify_one();
                tokio::time::sleep(DAY).await;
            })
            .await;

        assert_eq!(
            paths.into_inner().unwrap(),
            [vec!["a.csv"], vec!["a.csv", "b.csv"]]
        );
        assert_eq!(scripted.paths(), ["a.csv", "b.csv", "a.csv"]);
        assert_eq!(reviews.failures(), [(1, 1, None)]);
    }

    /// `scripted`, during whose call number `call` a model is chosen.
    struct ModelChosenDuring {
        scripted: Arc<Scripted>,
        call: usize,
        another_model: Arc<Notify>,
    }

    impl Reviewer for ModelChosenDuring {
        fn review<'a>(
            &'a self,
            input: &'a Input<'a>,
            trace: &'a (dyn Fn(Trace) + Sync),
        ) -> ReviewFuture<'a> {
            if self.scripted.asked.lock().unwrap().len() + 1 == self.call {
                self.another_model.notify_one();
            }
            self.scripted.review(input, trace)
        }
    }

    #[tokio::test(start_paused = true)]
    async fn sends_a_set_again_only_once_for_a_model_chosen_during_another_review() {
        let scripted = Scripted::new([down(), down(), down(), refused(), refused()]);
        let another_model = Arc::new(Notify::new());
        let chooses = ModelChosenDuring {
            scripted: scripted.clone(),
            call: 3,
            another_model: another_model.clone(),
        };
        let mut reviews = Reviews::new(scripted.clone());
        reviews.session = reviews
            .session
            .reviewing(empty_dmp(), Arc::new(chooses))
            .trying_again_on(another_model);
        let (queue, queued) = mpsc::unbounded_channel();
        queue.send(created(1, "a.csv")).unwrap();
        queue.send(created(2, "b.csv")).unwrap();

        reviews.run(queued, tokio::time::sleep(DAY)).await;

        // A minute on, both sets are due, and the model is chosen during the first set's attempt.
        // Each then goes once under it and is refused, which nothing is left to lift.
        assert_eq!(
            scripted.paths(),
            ["a.csv", "b.csv", "a.csv", "a.csv", "b.csv"]
        );
        assert_eq!(
            reviews.failures(),
            [
                (1, 1, Some(60_000)),
                (2, 1, Some(60_000)),
                (1, 2, Some(120_000)),
                (1, 3, None),
                (2, 2, None),
            ]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn gives_a_set_that_ran_out_of_attempts_its_waits_again_with_another_model() {
        let scripted = Scripted::new([]);
        let another_model = Arc::new(Notify::new());
        let mut reviews = Reviews::new(scripted.clone());
        reviews.session = reviews.session.trying_again_on(another_model.clone());
        let (queue, queued) = mpsc::unbounded_channel();
        queue.send(created(1, "a.csv")).unwrap();

        reviews
            .run(queued, async {
                tokio::time::sleep(DAY).await;
                another_model.notify_one();
                tokio::time::sleep(Duration::from_secs(1)).await;
            })
            .await;

        // Attempts count on, so that a reader sees how many there were, and the waits start over.
        assert_eq!(reviews.failures()[6..], [(1, 7, Some(60_000))]);
        assert_eq!(
            scripted.since_first()[6],
            DAY,
            "goes again as soon as the model is chosen"
        );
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

    /// A source that gives `answers` in turn, and then the last DMP it gave.
    struct ScriptedDmp {
        answers: Mutex<VecDeque<Result<Dmp>>>,
    }

    impl DmpSource for ScriptedDmp {
        fn fetch(&self) -> DmpFuture<'_> {
            let answer = self.answers.lock().unwrap().pop_front();
            Box::pin(async { answer.unwrap_or_else(|| Ok(plan("the last"))) })
        }
    }

    /// A DMP with the plan `text`.
    fn plan(text: &str) -> Dmp {
        let status = format!("Comparing changes with {text}.");
        Dmp::from_madmp(&json!({ "plan": text }), DmpOrigin::Downloaded, status).unwrap()
    }

    /// A reviewer that decides each set is fine and notes the DMP it was given.
    #[derive(Default)]
    struct NotesDmp {
        given: Mutex<Vec<String>>,
    }

    impl Reviewer for NotesDmp {
        fn review<'a>(
            &'a self,
            input: &'a Input<'a>,
            _: &'a (dyn Fn(Trace) + Sync),
        ) -> ReviewFuture<'a> {
            self.given.lock().unwrap().push(input.dmp.to_string());
            Box::pin(async { fine() })
        }
    }

    /// Reviews `sets` new change sets with `source` behind the DMP `first`, and gives back the
    /// DMP each review was given and all that was reported, in paused time.
    async fn review_with(
        first: Dmp,
        source: Arc<dyn DmpSource>,
        sets: usize,
    ) -> (Vec<String>, Vec<Record>) {
        let root = tempfile::tempdir().unwrap();
        let scripted = Arc::new(NotesDmp::default());
        let session = Session::new(Project::new(root.path().to_path_buf()))
            .reviewing(first, scripted.clone())
            .following(source);
        let filter = Filter::new(root.path()).unwrap();
        let (sender, mut reported) = mpsc::unbounded_channel();
        let events = Events::new(sender, None);
        let (queue, queued) = mpsc::unbounded_channel();
        for set in 1..=sets {
            queue.send(created(set, "a.csv")).unwrap();
        }
        drop(queue);

        session.review_queued(queued, &filter, &events).await;

        let mut records = Vec::new();
        while let Ok(record) = reported.try_recv() {
            records.push(record);
        }
        let given = scripted.given.lock().unwrap().clone();
        (given, records)
    }

    /// What `DmpStatus` events said, as `(status, warning)`.
    fn statuses(records: &[Record]) -> Vec<(String, Option<String>)> {
        records
            .iter()
            .filter_map(|record| match &record.event {
                Event::DmpStatus {
                    status, warning, ..
                } => Some((status.clone(), warning.clone())),
                _ => None,
            })
            .collect()
    }

    #[tokio::test(start_paused = true)]
    async fn keeps_the_last_dmp_and_says_so_once_for_each_reason_until_it_works_again() {
        let why = |reason: &str| Err(anyhow!("{reason}"));
        let source = ScriptedDmp {
            answers: Mutex::new(VecDeque::from([
                why("DAMAP is down"),
                why("DAMAP is down"),
                why("the login expired"),
                Ok(plan("one")),
                Ok(plan("two")),
            ])),
        };

        let (given, records) = review_with(plan("one"), Arc::new(source), 5).await;

        let warning = |reason: &str| {
            Some(format!(
                "Warning: could not download the DMP, so changes are checked against the last \
                 version downloaded: {reason}"
            ))
        };
        assert_eq!(
            given,
            [
                plan("one").text,
                plan("one").text,
                plan("one").text,
                plan("one").text,
                plan("two").text,
            ]
        );
        assert_eq!(
            statuses(&records),
            [
                (plan("one").status, warning("DAMAP is down")),
                (plan("one").status, warning("the login expired")),
                (plan("one").status, None),
                (plan("two").status, None),
            ]
        );
    }

    /// A source that never answers, as a server that keeps taking requests without answering.
    struct NeverAnswers;

    impl DmpSource for NeverAnswers {
        fn fetch(&self) -> DmpFuture<'_> {
            Box::pin(std::future::pending())
        }
    }

    #[tokio::test(start_paused = true)]
    async fn gives_up_on_the_dmp_after_twenty_seconds_and_tries_again_at_the_next_review() {
        let started = Instant::now();

        let (given, records) = review_with(plan("one"), Arc::new(NeverAnswers), 2).await;

        assert_eq!(given, [plan("one").text, plan("one").text]);
        assert_eq!(started.elapsed(), DMP_WITHIN * 2);
        assert_eq!(
            statuses(&records),
            [(
                plan("one").status,
                Some(
                    "Warning: could not download the DMP, so changes are checked against the \
                     last version downloaded: no answer within 20 s"
                        .to_string()
                )
            )]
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
