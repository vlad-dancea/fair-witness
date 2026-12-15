use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use anyhow::{Result, anyhow};
use tokio::sync::Notify;
use tokio::sync::mpsc::UnboundedReceiver;
use tokio::time::Instant;

use super::event::{Event, Events};
use super::failed_sets::{FailedSets, PendingSet, RETRY_WAITS, Retries};
use crate::dmp::{Dmp, DmpSource, kept_warning};
use crate::review::{
    Input, MODEL_STEP, Measures, PreFilter, Reviewer, StepOutcome, StepResult, StepRun, Trace,
    Verdict,
};
use crate::state::StateKeeper;
use crate::watcher::Filter;
use crate::{millis, spoken};

/// How long asking for the DMP may hold up a review, for all its requests together, since each has
/// a limit of 15 s of its own.
const DMP_WITHIN: Duration = Duration::from_secs(20);
/// How long a pre-filter may take, after which it counts as failed.
const STEP_WITHIN: Duration = Duration::from_secs(60);

/// How a session or a replay reviews each change set: against which DMP, with which reviewer and
/// pre-filters, and with which waits before a failed set goes again.
pub struct ReviewOptions {
    dmp: Dmp,
    reviewer: Arc<dyn Reviewer>,
    pre_filters: Vec<PreFilter>,
    dmp_source: Option<Arc<dyn DmpSource>>,
    retry_waits: Vec<Duration>,
}

impl ReviewOptions {
    /// Reviews each change set against `dmp` with `reviewer`.
    pub fn new(dmp: Dmp, reviewer: Arc<dyn Reviewer>) -> Self {
        Self {
            dmp,
            reviewer,
            pre_filters: Vec::new(),
            dmp_source: None,
            retry_waits: RETRY_WAITS.to_vec(),
        }
    }

    /// Runs `pre_filters` on each change set, as `PreFilter` says.
    pub fn pre_filters(self, pre_filters: Vec<PreFilter>) -> Self {
        Self {
            pre_filters,
            ..self
        }
    }

    /// Asks `source` for the DMP before each review, and goes on with the one it has when that
    /// fails.
    pub fn dmp_source(self, source: Arc<dyn DmpSource>) -> Self {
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

    pub(super) fn into_loop(
        self,
        root: PathBuf,
        filter: Filter,
        events: Arc<Events>,
        state: Option<Arc<StateKeeper>>,
        another_model: Arc<Notify>,
    ) -> ReviewLoop {
        let retries = Retries::new(self.retry_waits);
        ReviewLoop {
            pre_filters: self.pre_filters,
            reviewer: self.reviewer,
            dmp: self.dmp,
            dmp_source: self.dmp_source,
            root,
            filter,
            events,
            state,
            failed: FailedSets::new(retries.clone()),
            retries,
            another_model,
        }
    }
}

/// Reviews the change sets that the watcher queues, and keeps the ones that fail for another
/// attempt.
pub(super) struct ReviewLoop {
    pub(super) pre_filters: Vec<PreFilter>,
    pub(super) reviewer: Arc<dyn Reviewer>,
    pub(super) dmp: Dmp,
    pub(super) dmp_source: Option<Arc<dyn DmpSource>>,
    pub(super) root: PathBuf,
    pub(super) filter: Filter,
    pub(super) events: Arc<Events>,
    pub(super) state: Option<Arc<StateKeeper>>,
    pub(super) retries: Retries,
    pub(super) failed: FailedSets,
    pub(super) another_model: Arc<Notify>,
}

impl ReviewLoop {
    // Reviews run one after another, so a review that newer changes make moot still finishes, and
    // the sets that came meanwhile wait in `queued`. A failed set that is due goes first, the
    // oldest of them, and until then it holds up nothing. A review stays limited by its timeout,
    // so the sets in `queued` always get their turn.
    pub(super) async fn run(&mut self, mut queued: UnboundedReceiver<(usize, PendingSet)>) {
        let mut more_to_come = true;
        loop {
            // A model chosen during the last review counts before the next one starts, or a set
            // that the new model refuses would go again for a choice it was already refused under.
            tokio::select! {
                biased;
                () = self.another_model.notified() => self.failed.start_over(),
                () = std::future::ready(()) => {}
            }
            let (set, pending) = match self.failed.take_due(Instant::now()) {
                Some(due) => due,
                None => {
                    let next_due = self.failed.next_due();
                    if !more_to_come && next_due.is_none() {
                        return;
                    }
                    tokio::select! {
                        biased;
                        () = self.another_model.notified() => {
                            self.failed.start_over();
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
            match self.review_set(set, &pending).await {
                Ok((step, verdict)) => {
                    if let Some(state) = &self.state {
                        state.decided(set);
                    }
                    let step = step.to_string();
                    self.events.send(Event::Verdict { set, step, verdict });
                    self.failed.settle(set, &pending.changes, &self.events);
                }
                Err(e) => self.events.send(self.failed.add(set, pending, &e)),
            }
        }
    }

    /// Reviews `set` until it has a verdict or a failure leaves no further attempt, so that no
    /// failed set is left to be reviewed again once it returns.
    pub(super) async fn review_until_decided(&mut self, set: usize, mut pending: PendingSet) {
        loop {
            let error = match self.review_set(set, &pending).await {
                Ok((step, verdict)) => {
                    let step = step.to_string();
                    self.events.send(Event::Verdict { set, step, verdict });
                    return;
                }
                Err(error) => error,
            };
            let (failed, wait) = self.retries.after_failure(set, &mut pending, &error);
            self.events.send(failed);
            match wait {
                Some(wait) => tokio::time::sleep(wait).await,
                None => return,
            }
        }
    }

    /// Reviews `set` and gives the verdict with the name of the step that gave it.
    async fn review_set(
        &mut self,
        set: usize,
        pending: &PendingSet,
    ) -> Result<(&'static str, Verdict)> {
        if let Some(state) = &self.state {
            state
                .before_review(set, &pending.changes, &self.filter)
                .await;
        }
        self.events.send(Event::Reviewing { set });
        if let Some(source) = &self.dmp_source {
            bring_up_to_date(&mut self.dmp, source.as_ref(), &self.events).await;
        }
        self.events.send(Event::Trace {
            set,
            trace: Trace::DmpVersion(self.dmp.version.clone()),
        });
        let input = Input {
            root: &self.root,
            filter: &self.filter,
            dmp: &self.dmp.text,
            changes: &pending.changes,
            since_last_run: pending.since_last_run,
        };
        // Side by side, so that the model looks at the folder when it would without the shadow
        // steps, and the verdict comes after what they made of the set.
        let ((), decided) = tokio::join!(self.shadow(set, &input), self.judge(set, &input));
        decided
    }

    /// Runs the pre-filters in shadow mode one after another.
    async fn shadow(&self, set: usize, input: &Input<'_>) {
        for pre_filter in self.pre_filters.iter().filter(|p| p.is_shadow()) {
            // What it made of the set is logged and changes nothing.
            let _ = self.run_step(set, pre_filter, input).await;
        }
    }

    /// Runs the deciding pre-filters until one decides, and otherwise the model. A pre-filter
    /// that fails passes the set on like one that leaves it undecided, since the model checks
    /// everything a pre-filter could.
    async fn judge(&self, set: usize, input: &Input<'_>) -> Result<(&'static str, Verdict)> {
        for pre_filter in self.pre_filters.iter().filter(|p| !p.is_shadow()) {
            if let Ok(StepOutcome::Decided(verdict)) = self.run_step(set, pre_filter, input).await {
                return Ok((pre_filter.step().name(), verdict));
            }
        }
        let events = &self.events;
        let tokens = Mutex::new(Measures::new());
        let trace = |trace: Trace| {
            add_tokens(&tokens, &trace);
            events.send(Event::Trace { set, trace });
        };
        let started = Instant::now();
        let reviewed = self.reviewer.review(input, &trace).await;
        events.send(Event::Step {
            set,
            step: MODEL_STEP.to_string(),
            shadow: false,
            outcome: match &reviewed {
                Ok(verdict) => StepResult::Decided(verdict.clone()),
                Err(e) => StepResult::Failed(format!("{e:#}")),
            },
            elapsed_ms: millis(started.elapsed()),
            measures: tokens.into_inner().unwrap_or_else(PoisonError::into_inner),
            details: None,
        });
        reviewed.map(|verdict| (MODEL_STEP, verdict))
    }

    /// Runs `pre_filter` on `set`, as failed after `STEP_WITHIN`, and logs how it ended.
    async fn run_step(
        &self,
        set: usize,
        pre_filter: &PreFilter,
        input: &Input<'_>,
    ) -> Result<StepOutcome> {
        let step = pre_filter.step();
        let started = Instant::now();
        let run = tokio::time::timeout(STEP_WITHIN, step.run(input))
            .await
            .unwrap_or_else(|_| {
                StepRun::from(Err(anyhow!("no answer within {}", spoken(STEP_WITHIN))))
            });
        self.events.send(Event::Step {
            set,
            step: step.name().to_string(),
            shadow: pre_filter.is_shadow(),
            outcome: StepResult::from(&run.outcome),
            elapsed_ms: millis(started.elapsed()),
            measures: run.measures,
            details: run.details,
        });
        run.outcome
    }
}

pub(super) async fn move_past_unreviewed(
    mut queued: UnboundedReceiver<(usize, PendingSet)>,
    state: Option<&StateKeeper>,
    filter: &Filter,
) {
    while let Some((set, pending)) = queued.recv().await {
        if let Some(state) = state {
            state.before_review(set, &pending.changes, filter).await;
            state.decided(set);
        }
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

/// Adds the tokens of a reply of the model to `measures`, as `tokens_in` and `tokens_out`.
fn add_tokens(measures: &Mutex<Measures>, trace: &Trace) {
    let Trace::Reply {
        tokens_in,
        tokens_out,
        ..
    } = trace
    else {
        return;
    };
    let mut measures = measures.lock().unwrap_or_else(PoisonError::into_inner);
    for (name, tokens) in [("tokens_in", tokens_in), ("tokens_out", tokens_out)] {
        if let Some(tokens) = tokens {
            let before = measures.get(name).and_then(|n| n.as_i64()).unwrap_or(0);
            measures.insert(name.to_string(), (before + i64::from(*tokens)).into());
        }
    }
}

/// Resolves at `due`, and without one never.
async fn sleep_until(due: Option<Instant>) {
    match due {
        Some(due) => tokio::time::sleep_until(due).await,
        None => std::future::pending().await,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::Mutex;

    use serde_json::json;
    use tokio::sync::mpsc;

    use super::*;
    use crate::dmp::{DmpFuture, DmpOrigin};
    use crate::review::{ReviewFuture, Step, StepFuture};
    use crate::session::fixtures::{Gives, Scripted, describe, down, fine, refused, statuses};
    use crate::session::{Event, Record};
    use crate::testing::{empty_dmp, rda_dmp};
    use crate::watcher::Change;

    fn created(set: usize, path: &str) -> (usize, PendingSet) {
        (
            set,
            PendingSet::new(vec![Change::Created(path.into())], false),
        )
    }

    /// What the reviews of a session report and what feeds them, without a watcher, so that a test
    /// can run in paused time, where the waits take no time.
    struct Reviews {
        review_loop: ReviewLoop,
        reported: UnboundedReceiver<Record>,
        _root: tempfile::TempDir,
    }

    impl Reviews {
        fn new(reviewer: Arc<dyn Reviewer>) -> Self {
            let root = tempfile::tempdir().unwrap();
            let (sender, reported) = mpsc::unbounded_channel();
            Self {
                review_loop: ReviewOptions::new(empty_dmp(), reviewer).into_loop(
                    root.path().to_path_buf(),
                    Filter::new(root.path()).unwrap(),
                    Arc::new(Events::new(sender, None)),
                    None,
                    Arc::default(),
                ),
                reported,
                _root: root,
            }
        }

        /// Reviews what `queued` holds, with the channel still open while `meanwhile` runs, so that
        /// only the waits can decide what goes next.
        async fn run(
            &mut self,
            queued: UnboundedReceiver<(usize, PendingSet)>,
            meanwhile: impl Future<Output = ()>,
        ) {
            tokio::select! {
                () = self.review_loop.run(queued) => {
                    panic!("the reviews ended while more could come");
                }
                () = meanwhile => {}
            }
        }

        fn records(&mut self) -> Vec<Record> {
            let mut records = Vec::new();
            while let Ok(record) = self.reported.try_recv() {
                records.push(record);
            }
            records
        }

        /// What the log says of the steps, the verdicts and the failures.
        fn steps(&mut self) -> Vec<String> {
            self.records()
                .iter()
                .filter(|record| {
                    matches!(
                        record.event,
                        Event::Step { .. } | Event::Verdict { .. } | Event::ReviewFailed { .. }
                    )
                })
                .map(|record| describe(&record.event))
                .collect()
        }

        fn failures(&mut self) -> Vec<String> {
            self.records()
                .iter()
                .filter(|record| matches!(record.event, Event::ReviewFailed { .. }))
                .map(|record| describe(&record.event))
                .collect()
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

        reviews.review_loop.run(queued).await;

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
                "#1 attempt 1 failed, again in 60000 ms: the API is down",
                "#1 attempt 2 failed, again in 120000 ms: the API is down",
                "#1 attempt 3 failed, again in 300000 ms: the API is down",
                "#1 attempt 4 failed, again in 900000 ms: the API is down",
                "#1 attempt 5 failed, again in 900000 ms: the API is down",
                "#1 attempt 6 failed, no more by itself: the API is down",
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
            [
                "#1 attempt 1 failed, again in 60000 ms: the API is down",
                "#2 attempt 1 failed, again in 60000 ms: the API is down"
            ]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn holds_up_no_newer_set_while_a_failed_one_waits() {
        let scripted = Scripted::new([down(), fine(), fine()]);
        let mut reviews = Reviews::new(scripted.clone());
        let (queue, queued) = mpsc::unbounded_channel();
        queue.send(created(1, "a.csv")).unwrap();

        reviews
            .run(queued, async {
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
        reviews.review_loop.another_model = another_model.clone();
        let (queue, queued) = mpsc::unbounded_channel();
        queue.send(created(1, "a.csv")).unwrap();

        let paths = Mutex::new(Vec::new());
        reviews
            .run(queued, async {
                tokio::time::sleep(DAY).await;
                paths.lock().unwrap().push(scripted.paths());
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
        assert_eq!(
            reviews.failures(),
            ["#1 attempt 1 failed, no more by itself: the model failed: the key expired"]
        );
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
        let mut reviews = Reviews::new(Arc::new(chooses));
        reviews.review_loop.another_model = another_model;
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
                "#1 attempt 1 failed, again in 60000 ms: the API is down",
                "#2 attempt 1 failed, again in 60000 ms: the API is down",
                "#1 attempt 2 failed, again in 120000 ms: the API is down",
                "#1 attempt 3 failed, no more by itself: the model failed: the key expired",
                "#2 attempt 2 failed, no more by itself: the model failed: the key expired",
            ]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn gives_a_set_that_ran_out_of_attempts_its_waits_again_with_another_model() {
        let scripted = Scripted::new([]);
        let another_model = Arc::new(Notify::new());
        let mut reviews = Reviews::new(scripted.clone());
        reviews.review_loop.another_model = another_model.clone();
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
        assert_eq!(
            reviews.failures()[6..],
            ["#1 attempt 7 failed, again in 60000 ms: the API is down"]
        );
        assert_eq!(
            scripted.since_first()[6],
            DAY,
            "goes again as soon as the model is chosen"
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

    fn plan(text: &str) -> Dmp {
        let status = format!("Comparing changes with {text}.");
        let document = rda_dmp(json!({ "dmp": { "title": text } }));
        Dmp::from_rda(&document, DmpOrigin::Downloaded, status)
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
        let notes = Arc::new(NotesDmp::default());
        let mut reviews = Reviews::new(notes.clone());
        reviews.review_loop.dmp = first;
        reviews.review_loop.dmp_source = Some(source);
        let (queue, queued) = mpsc::unbounded_channel();
        for set in 1..=sets {
            queue.send(created(set, "a.csv")).unwrap();
        }
        drop(queue);

        reviews.review_loop.run(queued).await;

        let given = notes.given.lock().unwrap().clone();
        (given, reviews.records())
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

    /// A pre-filter that never answers, as a service that takes requests without answering.
    struct Hangs;

    impl Step for Hangs {
        fn name(&self) -> &'static str {
            "hangs"
        }

        fn run<'a>(&'a self, _: &'a Input<'a>) -> StepFuture<'a> {
            Box::pin(std::future::pending())
        }
    }

    #[tokio::test(start_paused = true)]
    async fn asks_the_model_at_once_and_gives_up_on_a_shadow_step_after_a_minute() {
        let scripted = Scripted::new([fine()]);
        let mut reviews = Reviews::new(scripted.clone());
        reviews.review_loop.pre_filters = vec![PreFilter::Shadow(Arc::new(Hangs))];
        let (queue, queued) = mpsc::unbounded_channel();
        queue.send(created(1, "a.csv")).unwrap();
        drop(queue);
        let started = Instant::now();

        reviews.review_loop.run(queued).await;

        assert_eq!(
            started.elapsed(),
            STEP_WITHIN,
            "the verdict waits for the shadow step"
        );
        assert_eq!(scripted.paths(), ["a.csv"]);
        assert_eq!(
            scripted.asked.lock().unwrap()[0].0,
            started,
            "the model does not wait for the shadow step"
        );
        assert_eq!(
            reviews.steps(),
            [
                "#1 model decided: contradicts false",
                "#1 hangs in shadow failed: no answer within 60 s",
                "#1 verdict: contradicts false []: Fine.",
            ]
        );
    }

    fn clears() -> anyhow::Result<StepOutcome> {
        fine().map(StepOutcome::Decided)
    }

    fn objects() -> anyhow::Result<StepOutcome> {
        Ok(StepOutcome::Decided(Verdict {
            contradicts: true,
            updates: Vec::new(),
            explanation: "Objects.".to_string(),
        }))
    }

    fn passes() -> anyhow::Result<StepOutcome> {
        Ok(StepOutcome::Undecided { finding: None })
    }

    /// Reviews a new `a.csv` with `pre_filters` and a model that finds it fine, and gives back
    /// what the log says of the steps and the verdict, the paths the model was asked about and
    /// how long the model waited before it was asked.
    async fn judged(pre_filters: Vec<PreFilter>) -> (Vec<String>, Vec<String>, Option<Duration>) {
        let scripted = Scripted::new([fine()]);
        let mut reviews = Reviews::new(scripted.clone());
        reviews.review_loop.pre_filters = pre_filters;
        let (queue, queued) = mpsc::unbounded_channel();
        queue.send(created(1, "a.csv")).unwrap();
        drop(queue);
        let started = Instant::now();

        reviews.review_loop.run(queued).await;

        let asked_after = scripted
            .asked
            .lock()
            .unwrap()
            .first()
            .map(|(at, _)| at.duration_since(started));
        (reviews.steps(), scripted.paths(), asked_after)
    }

    #[tokio::test(start_paused = true)]
    async fn takes_the_verdict_of_a_deciding_step_and_never_asks_the_model() {
        let (steps, asked, _) = judged(vec![PreFilter::Deciding(Arc::new(Gives(
            "jev-files",
            clears,
        )))])
        .await;

        assert_eq!(
            steps,
            [
                "#1 jev-files decided: contradicts false",
                "#1 verdict by jev-files: contradicts false []: Fine.",
            ]
        );
        assert!(asked.is_empty(), "{asked:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn asks_the_model_about_a_set_the_deciding_step_passes_on() {
        let (steps, asked, _) = judged(vec![PreFilter::Deciding(Arc::new(Gives(
            "jev-files",
            passes,
        )))])
        .await;

        assert_eq!(
            steps,
            [
                "#1 jev-files undecided: None",
                "#1 model decided: contradicts false",
                "#1 verdict: contradicts false []: Fine.",
            ]
        );
        assert_eq!(asked, ["a.csv"]);
    }

    #[tokio::test(start_paused = true)]
    async fn asks_the_model_about_a_set_whose_deciding_step_failed_and_logs_the_failure() {
        let (steps, asked, _) = judged(vec![PreFilter::Deciding(Arc::new(Gives(
            "jev-files",
            || Err(anyhow!("Jev answered 500 Internal Server Error: down")),
        )))])
        .await;

        assert_eq!(
            steps,
            [
                "#1 jev-files failed: Jev answered 500 Internal Server Error: down",
                "#1 model decided: contradicts false",
                "#1 verdict: contradicts false []: Fine.",
            ]
        );
        assert_eq!(asked, ["a.csv"]);
    }

    #[tokio::test(start_paused = true)]
    async fn asks_the_model_a_minute_after_a_deciding_step_that_never_answers() {
        let (steps, asked, asked_after) = judged(vec![PreFilter::Deciding(Arc::new(Hangs))]).await;

        assert_eq!(
            steps,
            [
                "#1 hangs failed: no answer within 60 s",
                "#1 model decided: contradicts false",
                "#1 verdict: contradicts false []: Fine.",
            ]
        );
        assert_eq!(asked, ["a.csv"]);
        assert_eq!(asked_after, Some(STEP_WITHIN));
    }

    #[tokio::test(start_paused = true)]
    async fn runs_the_deciding_steps_in_order_until_the_first_verdict() {
        let (steps, asked, _) = judged(vec![
            PreFilter::Deciding(Arc::new(Gives("fails", || Err(anyhow!("down"))))),
            PreFilter::Deciding(Arc::new(Gives("passes", passes))),
            PreFilter::Deciding(Arc::new(Gives("clears", clears))),
            PreFilter::Deciding(Arc::new(Gives("objects", objects))),
        ])
        .await;

        assert_eq!(
            steps,
            [
                "#1 fails failed: down",
                "#1 passes undecided: None",
                "#1 clears decided: contradicts false",
                "#1 verdict by clears: contradicts false []: Fine.",
            ]
        );
        assert!(asked.is_empty(), "{asked:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn logs_the_shadow_steps_beside_the_deciding_ones_and_lets_them_change_nothing() {
        let (steps, asked, _) = judged(vec![
            PreFilter::Shadow(Arc::new(Gives("objects", objects))),
            PreFilter::Deciding(Arc::new(Gives("passes", passes))),
            PreFilter::Shadow(Arc::new(Gives("clears", clears))),
        ])
        .await;

        let (verdict, logged) = steps.split_last().unwrap();
        let mut logged = logged.to_vec();
        // The shadow steps run beside the deciding ones, in no fixed order.
        logged.sort();
        assert_eq!(
            logged,
            [
                "#1 clears in shadow decided: contradicts false",
                "#1 model decided: contradicts false",
                "#1 objects in shadow decided: contradicts true",
                "#1 passes undecided: None",
            ]
        );
        assert_eq!(verdict, "#1 verdict: contradicts false []: Fine.");
        assert_eq!(asked, ["a.csv"]);
    }

    /// A reviewer that replies twice, with tokens, and then decides the set is fine.
    struct TwoReplies;

    impl Reviewer for TwoReplies {
        fn review<'a>(
            &'a self,
            _: &'a Input<'a>,
            trace: &'a (dyn Fn(Trace) + Sync),
        ) -> ReviewFuture<'a> {
            for (turn, tokens_in, tokens_out) in [(1, 1200, 80), (2, 1500, 20)] {
                trace(Trace::Reply {
                    turn,
                    reasoning: None,
                    texts: Vec::new(),
                    calls: Vec::new(),
                    stop_reason: None,
                    tokens_in: Some(tokens_in),
                    tokens_out: Some(tokens_out),
                    elapsed_ms: 0,
                });
            }
            Box::pin(async { fine() })
        }
    }

    #[tokio::test(start_paused = true)]
    async fn measures_the_tokens_of_all_the_model_s_replies_to_a_set() {
        let mut reviews = Reviews::new(Arc::new(TwoReplies));
        let (queue, queued) = mpsc::unbounded_channel();
        queue.send(created(1, "a.csv")).unwrap();
        drop(queue);

        reviews.review_loop.run(queued).await;

        let measures: Vec<Measures> = reviews
            .records()
            .into_iter()
            .filter_map(|record| match record.event {
                Event::Step { measures, .. } => Some(measures),
                _ => None,
            })
            .collect();
        let expected = Measures::from([
            ("tokens_in".to_string(), 2700.into()),
            ("tokens_out".to_string(), 100.into()),
        ]);
        assert_eq!(measures, [expected]);
    }
}
