mod model_reviewer;
mod pre_filters;
mod prompt;
mod provider;
mod reviewer;
pub mod secret;
mod tools;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::dmp::DmpVersion;
use crate::model::ModelChoice;

pub use model_reviewer::{ChoiceCheck, MODEL_STEP, ModelReviewer};
pub use pre_filters::{
    Answer, ClearedKind, Cut, Decision, FileReview, FileTypes, Fired, Jev, JevFiles,
    JevFilesDetails, JevSet, JevSetDetails, Measures, PreFilter, Probability, Read, Rule, Step,
    StepDetails, StepFuture, StepOutcome, StepResult, StepRun, Unasked, Via,
};
pub use prompt::first_message;
pub use provider::{Api, list_models};
pub use reviewer::{Input, Refused, ReviewFuture, Reviewer, TooSlow};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "VerdictFields")]
pub struct Verdict {
    pub contradicts: bool,
    /// One for each DMP statement the changes contradict. Empty when `contradicts` is false.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub updates: Vec<Update>,
    pub explanation: String,
}

/// A verdict as a model or a log writes it, which may list updates without a contradiction or
/// send `null` for none.
#[derive(Deserialize)]
struct VerdictFields {
    contradicts: bool,
    #[serde(default)]
    updates: Option<Vec<Update>>,
    explanation: String,
}

impl From<VerdictFields> for Verdict {
    fn from(fields: VerdictFields) -> Self {
        Self {
            updates: if fields.contradicts {
                fields.updates.unwrap_or_default()
            } else {
                Vec::new()
            },
            contradicts: fields.contradicts,
            explanation: fields.explanation,
        }
    }
}

/// A change to the maDMP that makes it describe the folder again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Update {
    /// A path into the maDMP, such as `dataset[0].personal_data`, with or without a leading
    /// `dmp.`.
    pub field: String,
    /// The value the field should hold: a string such as `"yes"`, a whole dataset object at
    /// `dataset[n]` for a dataset the DMP does not list.
    pub value: Value,
}

impl std::fmt::Display for Update {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} → {}", self.field, self.value)
    }
}

/// What happened in a review, for the log and the debug pane. Fields without a value are left
/// out of the log.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Trace {
    /// Which version of the DMP the review uses, for each review, also when it is the same as the
    /// last one, so that any verdict can be tied to the plan it was given against.
    DmpVersion(DmpVersion),
    /// What the model is told before any change: the system prompt, the DMP and the tools it
    /// may call. A session passes it on only when it differs from the last one.
    Setup {
        system: String,
        dmp: String,
        tools: Vec<String>,
    },
    /// The model the review asks. A session passes it on only when it differs from the last one.
    Model(ModelChoice),
    /// The first message of a review without the DMP, which `first_message` puts before it.
    Prompt(String),
    /// A later message from us, such as a reminder to hand in the verdict.
    Sent(String),
    /// The conversation so far goes to the model.
    Request { turn: usize },
    /// The API refused request `turn` with 429 Too Many Requests, so it goes again after
    /// `wait_ms`, as retry number `retry`.
    RateLimited {
        turn: usize,
        retry: usize,
        wait_ms: u64,
        /// What the API answered, as `ModelReviewer::reportable` leaves it.
        body: String,
    },
    /// Request `turn` failed in another way that may go away, so it goes again after `wait_ms`,
    /// as retry number `retry`, which counts on from those of `RateLimited`.
    Retrying {
        turn: usize,
        retry: usize,
        wait_ms: u64,
        /// What the API answered or why it did not, in one line as `ModelReviewer::reportable`
        /// leaves it.
        why: String,
    },
    /// The API refused request `turn` and asked to name its effort in `allowed_openai_params`,
    /// as LiteLLM does, so it goes again with the field, which later requests to the model
    /// carry from the start.
    EffortNotAllowed {
        turn: usize,
        /// What the API answered, as `ModelReviewer::reportable` leaves it.
        body: String,
    },
    Reply {
        turn: usize,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reasoning: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        texts: Vec<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        calls: Vec<(String, Value)>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stop_reason: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tokens_in: Option<i32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tokens_out: Option<i32>,
        /// How long the model took to reply.
        elapsed_ms: u64,
    },
    ToolResult {
        name: String,
        output: String,
        /// Whether the call failed, so that `output` is the error the model is told, which a
        /// file can look like.
        #[serde(default, skip_serializing_if = "is_false")]
        failed: bool,
    },
    /// Why a request or the whole review failed, in one line as `ModelReviewer::reportable` leaves
    /// it. A request whose reply could not be read goes again after it.
    Failed(String),
}

pub(crate) fn is_false(value: &bool) -> bool {
    !value
}
