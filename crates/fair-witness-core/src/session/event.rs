use std::fs::File;
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Mutex, PoisonError};

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc::UnboundedSender;

use crate::dmp::DmpVersion;
use crate::now;
use crate::review::{self, MODEL_STEP, Measures, StepDetails, StepResult, Trace, Verdict};
use crate::watcher::Change;

/// Something that happened while watching, with the number of the change set it belongs to.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum Event {
    /// A change set, numbered from 1 in the order seen. It comes as soon as the set ends, also
    /// while an earlier set is reviewed, and its review waits for those before it.
    Changes {
        set: usize,
        changes: Vec<Change>,
        /// Whether these changes were made since the last run, while nothing watched the folder,
        /// and found by comparing it with the saved state when this run started.
        #[serde(default, skip_serializing_if = "review::is_false")]
        since_last_run: bool,
        /// The git commit whose changes the set holds, in a replay.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        commit: Option<String>,
    },
    /// A replayed commit that changed only `paths` that the replay hides, besides any that are
    /// not research data, so it gets no change set and no review.
    Hidden {
        commit: String,
        paths: Vec<PathBuf>,
    },
    Reviewing {
        set: usize,
    },
    Trace {
        set: usize,
        trace: Trace,
    },
    /// A step of the review ran on the set: a pre-filter, or the model, which comes last.
    Step {
        set: usize,
        /// The step's name, which `Step::name` gives and `MODEL_STEP` is for the model.
        step: String,
        /// Whether the step ran in shadow mode, so that its outcome changed nothing.
        #[serde(default, skip_serializing_if = "review::is_false")]
        shadow: bool,
        outcome: StepResult,
        elapsed_ms: u64,
        #[serde(default, skip_serializing_if = "Measures::is_empty")]
        measures: Measures,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        details: Option<StepDetails>,
    },
    Verdict {
        set: usize,
        /// The step that decided. A log from before there were others has none, since the model
        /// decided every set then.
        #[serde(default = "model_step")]
        step: String,
        verdict: Verdict,
    },
    /// A review of the set failed, and the set stays undecided. With `retry_in_ms` it goes again
    /// after that long, or sooner once any set gets a verdict. Without it, it goes again only when
    /// another model is chosen, or as part of the next run's first set where the state is kept.
    ReviewFailed {
        set: usize,
        error: String,
        /// Which attempt at the set failed, from 1. A log from before there were more has none.
        #[serde(default = "first_attempt")]
        attempt: usize,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        retry_in_ms: Option<u64>,
    },
    /// The verdict on the newer set `by` covers all that was left of this failed set, so it goes
    /// to no further review.
    Settled {
        set: usize,
        by: usize,
    },
    /// Watching failed for some folders, or the system dropped events and the changes found by
    /// looking through the folder again come in the next set, after change set `set`, or
    /// before the first one when it is 0.
    WatchErrors {
        set: usize,
        errors: Vec<String>,
    },
    /// Watching ended for good, such as when the project folder was moved or deleted, or when a
    /// replay could not read a commit, and the session ends with it, dropping the reviews still to
    /// come. Only a `LogStopped` can follow, when this event could not be logged.
    WatchStopped {
        error: String,
    },
    /// The log could not be written, so it holds no events from here on, not even this one.
    LogStopped {
        error: String,
    },
    /// The saved state of the folder could not be read or written, and watching goes on. The error
    /// says what that costs.
    StateProblem {
        error: String,
    },
    /// Which DMP the reviews use from here on, when that or what is wrong with it changed. A
    /// `warning` says what went wrong, such as that the DMP could not be fetched and the last one
    /// stands, and comes again only when it changes. Without one, all is well again.
    DmpStatus {
        status: String,
        version: DmpVersion,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        warning: Option<String>,
    },
}

fn first_attempt() -> usize {
    1
}

fn model_step() -> String {
    MODEL_STEP.to_string()
}

impl Event {
    /// The change set that nothing more can happen to after this event. A failed set is not
    /// decided, not even one that goes to no further attempt in this run.
    pub fn decided_set(&self) -> Option<usize> {
        match self {
            Event::Verdict { set, .. } | Event::Settled { set, .. } => Some(*set),
            _ => None,
        }
    }
}

/// An event with the time it happened, as the log holds it, one per line.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Record {
    pub time: Timestamp,
    #[serde(flatten)]
    pub event: Event,
}

/// Stamps each event with the time, logs it and passes it on, leaving out what a review
/// repeats from the one before.
pub(super) struct Events {
    pub(super) sender: UnboundedSender<Record>,
    log: Mutex<Option<File>>,
    last_setup: Mutex<Option<Trace>>,
    last_model: Mutex<Option<Trace>>,
}

impl Events {
    pub(super) fn new(sender: UnboundedSender<Record>, log: Option<File>) -> Self {
        Self {
            sender,
            log: Mutex::new(log),
            last_setup: Mutex::new(None),
            last_model: Mutex::new(None),
        }
    }

    pub(super) fn send(&self, event: Event) {
        if self.repeats(&event) {
            return;
        }
        let mut log = self.log.lock().unwrap_or_else(PoisonError::into_inner);
        // Taken under the lock, so that the events of the watcher and of a review, which send
        // from tasks of their own, are logged and passed on in the order of their times.
        let record = Record { time: now(), event };
        if let Some(file) = log.as_mut() {
            let end = file.metadata().map(|metadata| metadata.len());
            let written = serde_json::to_vec(&record)
                .map_err(std::io::Error::from)
                .and_then(|mut line| {
                    line.push(b'\n');
                    file.write_all(&line)
                });
            // A gap in the middle of the log would read as events that never happened.
            if let Err(e) = written {
                // Part of the line may be written, and a log ending in half a line of JSON
                // could not be read back.
                if let Ok(end) = end {
                    let _ = file.set_len(end);
                }
                tracing::error!("stopped writing the event log: {e}");
                *log = None;
                let _ = self.sender.send(record);
                let stopped = Event::LogStopped {
                    error: e.to_string(),
                };
                let _ = self.sender.send(Record {
                    time: now(),
                    event: stopped,
                });
                return;
            }
        }
        let _ = self.sender.send(record);
    }

    /// Whether `event` is the setup or model of a review that the last one already reported.
    fn repeats(&self, event: &Event) -> bool {
        let (last, trace) = match event {
            Event::Trace {
                trace: trace @ Trace::Setup { .. },
                ..
            } => (&self.last_setup, trace),
            Event::Trace {
                trace: trace @ Trace::Model(_),
                ..
            } => (&self.last_model, trace),
            _ => return false,
        };
        let mut last = last.lock().unwrap_or_else(PoisonError::into_inner);
        if last.as_ref() == Some(trace) {
            return true;
        }
        *last = Some(trace.clone());
        false
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Number, json};

    use super::*;
    use crate::review::{Decision, JevSetDetails};

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn says_once_when_the_log_cannot_be_written() {
        use tokio::sync::mpsc;

        use crate::session::fixtures::describe;

        // Every write to /dev/full fails as if the disk were full.
        let full = File::options().write(true).open("/dev/full").unwrap();
        let (sender, mut received) = mpsc::unbounded_channel();
        let events = Events::new(sender, Some(full));

        events.send(Event::Reviewing { set: 1 });
        events.send(Event::Reviewing { set: 2 });
        drop(events);

        let mut seen = Vec::new();
        while let Some(record) = received.recv().await {
            seen.push(describe(&record.event));
        }
        assert_eq!(
            seen,
            [
                "#1 reviewing",
                "log stopped: No space left on device (os error 28)",
                "#2 reviewing",
            ]
        );
    }

    #[test]
    fn reads_changes_from_a_log_of_before_any_were_since_the_last_run() {
        let line = r#"{"time":"2026-11-07T10:00:00Z","event":"changes","set":1,"changes":[]}"#;

        let record: Record = serde_json::from_str(line).unwrap();

        let earlier = Event::Changes {
            set: 1,
            changes: Vec::new(),
            since_last_run: false,
            commit: None,
        };
        assert_eq!(record.event, earlier);
        assert_eq!(
            serde_json::to_value(&earlier).unwrap(),
            json!({ "event": "changes", "set": 1, "changes": [] })
        );
        assert_eq!(
            serde_json::to_value(Event::Changes {
                set: 1,
                changes: Vec::new(),
                since_last_run: true,
                commit: None,
            })
            .unwrap(),
            json!({ "event": "changes", "set": 1, "changes": [], "since_last_run": true })
        );
    }

    #[test]
    fn names_the_commit_of_a_replayed_set() {
        let replayed = Event::Changes {
            set: 1,
            changes: Vec::new(),
            since_last_run: false,
            commit: Some("4730b84".to_string()),
        };

        let json = serde_json::to_value(&replayed).unwrap();

        assert_eq!(
            json,
            json!({ "event": "changes", "set": 1, "changes": [], "commit": "4730b84" })
        );
        assert_eq!(serde_json::from_value::<Event>(json).unwrap(), replayed);
    }

    #[test]
    fn reads_a_failed_review_from_a_log_of_before_it_could_go_again() {
        let line =
            r#"{"time":"2026-11-07T10:00:00Z","event":"review_failed","set":3,"error":"down"}"#;

        let record: Record = serde_json::from_str(line).unwrap();

        let last = Event::ReviewFailed {
            set: 3,
            error: "down".to_string(),
            attempt: 1,
            retry_in_ms: None,
        };
        assert_eq!(record.event, last);
        assert_eq!(last.decided_set(), None);
        assert_eq!(
            serde_json::to_value(&last).unwrap(),
            json!({ "event": "review_failed", "set": 3, "error": "down", "attempt": 1 })
        );
        assert_eq!(
            serde_json::to_value(Event::ReviewFailed {
                set: 3,
                error: "down".to_string(),
                attempt: 2,
                retry_in_ms: Some(120_000),
            })
            .unwrap(),
            json!({
                "event": "review_failed",
                "set": 3,
                "error": "down",
                "attempt": 2,
                "retry_in_ms": 120_000
            })
        );
    }

    #[test]
    fn reads_a_verdict_from_a_log_of_before_steps_as_the_model_s() {
        let line = r#"{"time":"2026-11-07T10:00:00Z","event":"verdict","set":2,"verdict":{"contradicts":false,"explanation":"Fine."}}"#;

        let record: Record = serde_json::from_str(line).unwrap();

        let verdict = Verdict {
            contradicts: false,
            updates: Vec::new(),
            explanation: "Fine.".to_string(),
        };
        let event = Event::Verdict {
            set: 2,
            step: MODEL_STEP.to_string(),
            verdict,
        };
        assert_eq!(record.event, event);
        assert_eq!(
            serde_json::to_value(&event).unwrap(),
            json!({
                "event": "verdict",
                "set": 2,
                "step": "model",
                "verdict": { "contradicts": false, "explanation": "Fine." }
            })
        );
    }

    #[test]
    fn writes_a_step_with_what_it_measured_its_details_and_whether_it_ran_in_shadow() {
        let decision: Decision = serde_json::from_value(json!({
            "id": "gen-dec-1",
            "model": "typesafe/jev-1.14-20261014",
            "provider": "TypeSafe",
            "answers": { "contradicts": { "type": "noul", "noul": 0.4 } }
        }))
        .unwrap();
        let shadow = Event::Step {
            set: 4,
            step: "jev-set".to_string(),
            shadow: true,
            outcome: StepResult::Undecided {
                finding: Some("Jev gives no contradiction a probability of 0.60".to_string()),
            },
            elapsed_ms: 410,
            measures: Measures::from([
                ("tokens_in".to_string(), 288.into()),
                ("cost_usd".to_string(), Number::from_f64(0.000012).unwrap()),
            ]),
            details: Some(StepDetails::JevSet(Box::new(JevSetDetails {
                threshold: 0.9,
                request_bytes: 2154,
                cut: Vec::new(),
                retries: 1,
                decision: Some(decision),
            }))),
        };
        let model = Event::Step {
            set: 4,
            step: MODEL_STEP.to_string(),
            shadow: false,
            outcome: StepResult::Failed("the API is down".to_string()),
            elapsed_ms: 2100,
            measures: Measures::from([("tokens_in".to_string(), 9787.into())]),
            details: None,
        };

        let json = [&shadow, &model].map(|event| serde_json::to_value(event).unwrap());

        assert_eq!(
            json,
            [
                json!({
                    "event": "step",
                    "set": 4,
                    "step": "jev-set",
                    "shadow": true,
                    "outcome": {
                        "undecided": {
                            "finding": "Jev gives no contradiction a probability of 0.60"
                        }
                    },
                    "elapsed_ms": 410,
                    "measures": { "tokens_in": 288, "cost_usd": 0.000012 },
                    "details": {
                        "jev_set": {
                            "threshold": 0.9,
                            "request_bytes": 2154,
                            "retries": 1,
                            "decision": {
                                "id": "gen-dec-1",
                                "model": "typesafe/jev-1.14-20261014",
                                "provider": "TypeSafe",
                                "answers": { "contradicts": { "type": "noul", "noul": 0.4 } }
                            }
                        }
                    }
                }),
                json!({
                    "event": "step",
                    "set": 4,
                    "step": "model",
                    "outcome": { "failed": "the API is down" },
                    "elapsed_ms": 2100,
                    "measures": { "tokens_in": 9787 }
                }),
            ]
        );
        let [shadow_json, model_json] = json;
        assert_eq!(
            serde_json::from_value::<Event>(shadow_json).unwrap(),
            shadow
        );
        assert_eq!(serde_json::from_value::<Event>(model_json).unwrap(), model);
    }
}
