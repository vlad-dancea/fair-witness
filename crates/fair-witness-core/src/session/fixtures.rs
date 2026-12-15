use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::Result;
use tokio::time::Instant;

use super::{Event, Record};
use crate::review::{
    Input, MODEL_STEP, Refused, ReviewFuture, Reviewer, Step, StepFuture, StepOutcome, StepResult,
    StepRun, Trace, Verdict,
};
use crate::watcher::Change;

pub(super) fn describe(event: &Event) -> String {
    match event {
        Event::Changes {
            set,
            changes,
            since_last_run: false,
            ..
        } => format!("#{set} changes {changes:?}"),
        Event::Changes { set, changes, .. } => {
            format!("#{set} changes since the last run {changes:?}")
        }
        Event::Reviewing { set } => format!("#{set} reviewing"),
        Event::Trace { set, trace } => match trace {
            Trace::DmpVersion(version) => {
                format!("#{set} DMP {:?} {}", version.origin, version.hash)
            }
            Trace::Setup { dmp, .. } => format!("#{set} setup with DMP {dmp}"),
            Trace::Model(choice) => format!("#{set} model {}", choice.model),
            Trace::Prompt(text) => {
                format!("#{set} prompt {}", text.lines().nth(1).unwrap_or(""))
            }
            Trace::Sent(text) => format!("#{set} sent {text}"),
            Trace::Request { turn } => format!("#{set} request {turn}"),
            Trace::RateLimited { turn, wait_ms, .. } => {
                format!("#{set} request {turn} waits {wait_ms} ms")
            }
            Trace::Retrying {
                turn, wait_ms, why, ..
            } => format!("#{set} request {turn} waits {wait_ms} ms: {why}"),
            Trace::EffortNotAllowed { turn, .. } => {
                format!("#{set} request {turn} goes again with allowed_openai_params")
            }
            Trace::Reply { turn, calls, .. } => format!("#{set} reply {turn}: {}", calls[0].0),
            Trace::ToolResult { name, output, .. } => format!("#{set} {name}: {output}"),
            Trace::Failed(e) => format!("#{set} failed: {e}"),
        },
        Event::Step {
            set,
            step,
            shadow,
            outcome,
            ..
        } => {
            let shadow = if *shadow { " in shadow" } else { "" };
            let outcome = match outcome {
                StepResult::Decided(verdict) => {
                    format!("decided: contradicts {}", verdict.contradicts)
                }
                StepResult::Undecided { finding } => format!("undecided: {finding:?}"),
                StepResult::Failed(e) => format!("failed: {e}"),
            };
            format!("#{set} {step}{shadow} {outcome}")
        }
        Event::Verdict { set, step, verdict } => {
            let by = if step == MODEL_STEP {
                String::new()
            } else {
                format!(" by {step}")
            };
            let updates: Vec<String> = verdict
                .updates
                .iter()
                .map(|update| format!("{} = {}", update.field, update.value))
                .collect();
            format!(
                "#{set} verdict{by}: contradicts {} [{}]: {}",
                verdict.contradicts,
                updates.join(", "),
                verdict.explanation
            )
        }
        Event::ReviewFailed {
            set,
            error,
            attempt,
            retry_in_ms,
        } => match retry_in_ms {
            Some(wait) => {
                format!("#{set} attempt {attempt} failed, again in {wait} ms: {error}")
            }
            None => format!("#{set} attempt {attempt} failed, no more by itself: {error}"),
        },
        Event::Settled { set, by } => format!("#{set} settled by #{by}"),
        Event::WatchErrors { set, errors } => format!("#{set} watch errors: {errors:?}"),
        Event::WatchStopped { error } => format!("watching stopped: {error}"),
        Event::Hidden { commit, paths } => format!("{commit} hidden: {paths:?}"),
        Event::LogStopped { error } => format!("log stopped: {error}"),
        Event::StateProblem { error } => format!("state problem: {error}"),
        Event::DmpStatus {
            status,
            version,
            warning,
        } => format!(
            "DMP {:?} {}: {status} {warning:?}",
            version.origin, version.hash
        ),
    }
}

pub(super) fn descriptions(records: &[Record]) -> Vec<String> {
    records
        .iter()
        .map(|record| describe(&record.event))
        .collect()
}

/// What `DmpStatus` events said, as `(status, warning)`.
pub(super) fn statuses(records: &[Record]) -> Vec<(String, Option<String>)> {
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

/// A reviewer that gives `answers` in turn and then fails, and notes when it was asked about what.
pub(super) struct Scripted {
    answers: Mutex<VecDeque<Result<Verdict>>>,
    pub(super) asked: Mutex<Vec<(Instant, Vec<Change>)>>,
}

impl Scripted {
    pub(super) fn new(answers: impl IntoIterator<Item = Result<Verdict>>) -> Arc<Self> {
        Arc::new(Self {
            answers: Mutex::new(answers.into_iter().collect()),
            asked: Mutex::default(),
        })
    }

    pub(super) fn paths(&self) -> Vec<String> {
        let asked = self.asked.lock().unwrap();
        asked
            .iter()
            .map(|(_, changes)| changes[0].path().display().to_string())
            .collect()
    }

    /// How long after the first time it was asked each later time was.
    pub(super) fn since_first(&self) -> Vec<Duration> {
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

pub(super) fn fine() -> Result<Verdict> {
    Ok(Verdict {
        contradicts: false,
        updates: Vec::new(),
        explanation: "Fine.".to_string(),
    })
}

pub(super) fn down() -> Result<Verdict> {
    Err(anyhow::anyhow!("the API is down"))
}

pub(super) fn refused() -> Result<Verdict> {
    Err(anyhow::Error::new(Refused("the key expired".to_string())).context("the model failed"))
}

/// A pre-filter named `.0` that gives what `.1` makes.
pub(super) struct Gives(
    pub(super) &'static str,
    pub(super) fn() -> Result<StepOutcome>,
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
