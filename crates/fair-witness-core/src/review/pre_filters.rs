mod file_types;
mod jev;

use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::Number;

pub use file_types::{ClearedKind, FileTypes};
pub use jev::{
    Answer, Cut, Decision, FileReview, Fired, Jev, JevFiles, JevFilesDetails, JevSet,
    JevSetDetails, Probability, Read, Rule, Unasked, Via,
};

use super::{Input, Verdict};

/// What a step made of a change set.
#[derive(Debug, Clone, PartialEq)]
pub enum StepOutcome {
    Decided(Verdict),
    /// The step leaves the set to the steps after it. A finding says what it saw, for the log
    /// alone, since no later step gets it.
    Undecided {
        finding: Option<String>,
    },
}

/// Numbers a step measured about its run, by name, such as the tokens it used or the probability
/// it gave.
pub type Measures = BTreeMap<String, Number>;

/// What a step gives back: its outcome, what it measured and its details, also when it failed.
pub struct StepRun {
    pub outcome: Result<StepOutcome>,
    pub measures: Measures,
    pub details: Option<StepDetails>,
}

/// What a step logs about its run beyond its outcome and measures, by the step.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepDetails {
    JevSet(Box<JevSetDetails>),
    JevFiles(Box<JevFilesDetails>),
}

impl StepDetails {
    /// Whether the step passed the set on, or would have, because a request to Jev did not fit.
    pub fn too_large(&self) -> bool {
        match self {
            StepDetails::JevSet(details) => details.too_large(),
            StepDetails::JevFiles(details) => details.too_large(),
        }
    }
}

impl From<Result<StepOutcome>> for StepRun {
    fn from(outcome: Result<StepOutcome>) -> Self {
        Self {
            outcome,
            measures: Measures::new(),
            details: None,
        }
    }
}

pub type StepFuture<'a> = Pin<Box<dyn Future<Output = StepRun> + Send + 'a>>;

/// Something that looks at a change set besides the model, such as a pre-filter.
pub trait Step: Send + Sync {
    /// The name the log gives the step. It stays the same across versions, since analyses of
    /// old logs look for it.
    fn name(&self) -> &'static str;

    fn run<'a>(&'a self, input: &'a Input<'a>) -> StepFuture<'a>;
}

/// A step other than the model, and whether its outcome counts.
#[derive(Clone)]
pub enum PreFilter {
    /// A verdict of the step ends the review, so the model never sees the set. When the step
    /// leaves the set undecided or fails, the set goes on to the next deciding step and then the
    /// model, and the log records the failure.
    Deciding(Arc<dyn Step>),
    /// The log records what the step made of the set, and the review goes on as if it did not
    /// run. The step runs at the same time as the rest of the review, so the model starts when
    /// it would without it, and a failure of the step fails nothing. The verdict waits for it.
    Shadow(Arc<dyn Step>),
}

impl PreFilter {
    pub fn step(&self) -> &dyn Step {
        match self {
            PreFilter::Deciding(step) | PreFilter::Shadow(step) => step.as_ref(),
        }
    }

    pub fn is_shadow(&self) -> bool {
        matches!(self, PreFilter::Shadow(_))
    }
}

/// How a step's run ended, as the log holds it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepResult {
    Decided(Verdict),
    Undecided {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        finding: Option<String>,
    },
    /// Why the step failed, in one line.
    Failed(String),
}

impl From<&Result<StepOutcome>> for StepResult {
    fn from(outcome: &Result<StepOutcome>) -> Self {
        match outcome {
            Ok(StepOutcome::Decided(verdict)) => StepResult::Decided(verdict.clone()),
            Ok(StepOutcome::Undecided { finding }) => StepResult::Undecided {
                finding: finding.clone(),
            },
            Err(e) => StepResult::Failed(format!("{e:#}")),
        }
    }
}
