use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Result, anyhow};
use tokio::sync::Notify;
use tokio::sync::mpsc::UnboundedReceiver;
use tokio::time::Instant;

use super::event::{Event, Events};
use super::retry::{FailedSets, Undecided};
use crate::dmp::{Dmp, DmpSource, kept_warning};
use crate::review::{Input, Reviewer, Trace, Verdict, spoken};
use crate::state::StateKeeper;
use crate::watcher::Filter;

/// How long asking for the DMP may hold up a review, for all its requests together, since each has
/// a limit of 15 s of its own.
const DMP_WITHIN: Duration = Duration::from_secs(20);

/// Reviews the change sets that the watcher queues, and keeps the ones that fail for another
/// attempt.
pub(super) struct ReviewLoop {
    pub(super) reviewer: Arc<dyn Reviewer>,
    pub(super) dmp: Dmp,
    pub(super) dmp_source: Option<Arc<dyn DmpSource>>,
    pub(super) root: PathBuf,
    pub(super) filter: Filter,
    pub(super) events: Arc<Events>,
    pub(super) state: Option<Arc<StateKeeper>>,
    pub(super) failed: FailedSets,
    pub(super) another_model: Arc<Notify>,
}

impl ReviewLoop {
    // Reviews run one after another, so a review that newer changes make moot still finishes, and
    // the sets that came meanwhile wait in `queued`. A failed set that is due goes first, the
    // oldest of them, and until then it holds up nothing. A review stays limited by its timeout,
    // so the sets in `queued` always get their turn.
    pub(super) async fn run(&mut self, mut queued: UnboundedReceiver<(usize, Undecided)>) {
        let mut more_to_come = true;
        loop {
            // A model chosen during the last review counts before the next one starts, or a set
            // that the new model refuses would go again for a choice it was already refused under.
            tokio::select! {
                biased;
                () = self.another_model.notified() => self.failed.start_over(),
                () = std::future::ready(()) => {}
            }
            let (set, undecided) = match self.failed.take_due(Instant::now()) {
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
            match self.review_set(set, &undecided).await {
                Ok(verdict) => {
                    if let Some(state) = &self.state {
                        state.decided(set);
                    }
                    self.events.send(Event::Verdict { set, verdict });
                    self.failed.settle(set, &undecided.changes, &self.events);
                }
                Err(e) => self.events.send(self.failed.add(set, undecided, &e)),
            }
        }
    }

    async fn review_set(&mut self, set: usize, undecided: &Undecided) -> Result<Verdict> {
        if let Some(state) = &self.state {
            state
                .before_review(set, &undecided.changes, &self.filter)
                .await;
        }
        self.events.send(Event::Reviewing { set });
        if let Some(source) = &self.dmp_source {
            bring_up_to_date(&mut self.dmp, source.as_ref(), &self.events).await;
        }
        let events = &self.events;
        let trace = |trace| events.send(Event::Trace { set, trace });
        trace(Trace::DmpVersion(self.dmp.version.clone()));
        let input = Input {
            root: &self.root,
            filter: &self.filter,
            dmp: &self.dmp.text,
            changes: &undecided.changes,
            since_last_run: undecided.since_last_run,
        };
        self.reviewer.review(&input, &trace).await
    }
}

/// Moves the state past each set as soon as it is reported, for a session with no review.
pub(super) async fn move_past_unreviewed(
    mut queued: UnboundedReceiver<(usize, Undecided)>,
    state: Option<&StateKeeper>,
    filter: &Filter,
) {
    while let Some((set, undecided)) = queued.recv().await {
        if let Some(state) = state {
            state.before_review(set, &undecided.changes, filter).await;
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
    use crate::review::ReviewFuture;
    use crate::session::fixtures::{Scripted, down, fine, refused, statuses};
    use crate::session::{Event, RETRY_WAITS, Record};
    use crate::testing::empty_dmp;
    use crate::watcher::Change;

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
        review_loop: ReviewLoop,
        reported: UnboundedReceiver<Record>,
        _root: tempfile::TempDir,
    }

    /// A review that failed, as the event reports it.
    #[derive(Debug, PartialEq)]
    struct Failure {
        set: usize,
        attempt: usize,
        retry_in_ms: Option<u64>,
    }

    impl Reviews {
        fn new(reviewer: Arc<dyn Reviewer>) -> Self {
            let root = tempfile::tempdir().unwrap();
            let (sender, reported) = mpsc::unbounded_channel();
            Self {
                review_loop: ReviewLoop {
                    reviewer,
                    dmp: empty_dmp(),
                    dmp_source: None,
                    root: root.path().to_path_buf(),
                    filter: Filter::new(root.path()).unwrap(),
                    events: Arc::new(Events::new(sender, None)),
                    state: None,
                    failed: FailedSets::new(RETRY_WAITS.to_vec()),
                    another_model: Arc::default(),
                },
                reported,
                _root: root,
            }
        }

        /// Reviews what `queued` holds, with the channel still open while `meanwhile` runs, so that
        /// only the waits can decide what goes next.
        async fn run(
            &mut self,
            queued: UnboundedReceiver<(usize, Undecided)>,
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

        fn failures(&mut self) -> Vec<Failure> {
            let failed = |record: Record| match record.event {
                Event::ReviewFailed {
                    set,
                    attempt,
                    retry_in_ms,
                    ..
                } => Some(Failure {
                    set,
                    attempt,
                    retry_in_ms,
                }),
                _ => None,
            };
            self.records().into_iter().filter_map(failed).collect()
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
                Failure {
                    set: 1,
                    attempt: 1,
                    retry_in_ms: Some(60_000)
                },
                Failure {
                    set: 1,
                    attempt: 2,
                    retry_in_ms: Some(120_000)
                },
                Failure {
                    set: 1,
                    attempt: 3,
                    retry_in_ms: Some(300_000)
                },
                Failure {
                    set: 1,
                    attempt: 4,
                    retry_in_ms: Some(900_000)
                },
                Failure {
                    set: 1,
                    attempt: 5,
                    retry_in_ms: Some(900_000)
                },
                Failure {
                    set: 1,
                    attempt: 6,
                    retry_in_ms: None
                },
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
                Failure {
                    set: 1,
                    attempt: 1,
                    retry_in_ms: Some(60_000)
                },
                Failure {
                    set: 2,
                    attempt: 1,
                    retry_in_ms: Some(60_000)
                }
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
        reviews.review_loop.another_model = another_model.clone();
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
        assert_eq!(
            reviews.failures(),
            [Failure {
                set: 1,
                attempt: 1,
                retry_in_ms: None
            }]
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
                Failure {
                    set: 1,
                    attempt: 1,
                    retry_in_ms: Some(60_000)
                },
                Failure {
                    set: 2,
                    attempt: 1,
                    retry_in_ms: Some(60_000)
                },
                Failure {
                    set: 1,
                    attempt: 2,
                    retry_in_ms: Some(120_000)
                },
                Failure {
                    set: 1,
                    attempt: 3,
                    retry_in_ms: None
                },
                Failure {
                    set: 2,
                    attempt: 2,
                    retry_in_ms: None
                },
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
            [Failure {
                set: 1,
                attempt: 7,
                retry_in_ms: Some(60_000)
            }]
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
}
