//! TypeSafe's Jev, a decision model that gives the probability of an answer instead of text,
//! reached through OpenRouter's System One API.

use std::collections::BTreeMap;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use reqwest::header::RETRY_AFTER;
use reqwest::{Client, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::{Number, Value};
use tokio::time::Instant;

use super::Measures;
use crate::net::{self, InTheClear, SecretUrl, WebUrl, retry_after};

mod set;

pub use set::{JevSet, JevSetDetails};

const MODEL: &str = "typesafe/jev-1.14";
/// OpenRouter runs a request with more text in long-context mode, which is slower and less
/// accurate.
const MAX_REQUEST_BYTES: usize = 32_000;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
/// Jev's own deadline for a decision, after which no retry starts.
const DEADLINE: Duration = Duration::from_secs(20);
/// The waits before each retry when the answer names none.
const WAITS: [Duration; 2] = [Duration::from_secs(1), Duration::from_secs(2)];
/// The codes after which the same request may get an answer: 429 Too Many Requests, 502 Bad
/// Gateway when the provider is down, and 529 when it is overloaded.
const BUSY: [u16; 3] = [429, 502, 529];

/// The System One API of OpenRouter, or a proxy in front of it, with the key each request carries
/// if it needs one.
pub struct Jev {
    url: SecretUrl,
    key: Option<String>,
    http: Client,
}

/// A question to Jev, by the kind of answer it takes.
#[derive(Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Question {
    /// A yes or no, which Jev answers with the probability of yes.
    Noul { instructions: &'static str },
}

type Questions = BTreeMap<&'static str, Question>;

#[derive(Serialize)]
struct Request<'a> {
    model: &'static str,
    state: &'a Value,
    questions: &'a Questions,
}

/// Jev's answer to a request, as the log keeps it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Decision {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// The version of Jev that answered, such as `typesafe/jev-1.14-20261014`.
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    /// The answer to each question, by the question's name.
    pub answers: BTreeMap<String, Answer>,
}

/// Jev's answer to one question.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Answer {
    /// The probability that the answer to a yes or no question is yes.
    Noul {
        noul: Probability,
    },
    Refusal,
}

/// A number from 0 to 1.
#[derive(Debug, Clone, Copy, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(try_from = "f64", into = "f64")]
pub struct Probability(f64);

impl TryFrom<f64> for Probability {
    type Error = String;

    fn try_from(value: f64) -> Result<Self, String> {
        if (0.0..=1.0).contains(&value) {
            Ok(Self(value))
        } else {
            Err(format!("{value} is not a probability"))
        }
    }
}

impl From<Probability> for f64 {
    fn from(probability: Probability) -> Self {
        probability.0
    }
}

/// A decision with what it cost, as one response holds it.
#[derive(Deserialize)]
struct Answered {
    #[serde(flatten)]
    decision: Decision,
    #[serde(default)]
    usage: Option<Usage>,
}

#[derive(Deserialize)]
struct Usage {
    input_tokens: u64,
    output_tokens: u64,
    #[serde(default)]
    cost: Option<f64>,
}

impl Answered {
    /// What the decision cost, by the names the model step gives its tokens.
    fn measures(&self) -> Measures {
        let Some(usage) = &self.usage else {
            return Measures::new();
        };
        let mut measures = Measures::from([
            ("tokens_in".to_string(), usage.input_tokens.into()),
            ("tokens_out".to_string(), usage.output_tokens.into()),
        ]);
        if let Some(cost) = usage.cost.and_then(Number::from_f64) {
            measures.insert("cost_usd".to_string(), cost);
        }
        measures
    }
}

/// An error that OpenRouter or Jev answered with, by its HTTP status or the code in its body.
#[derive(Deserialize)]
struct ErrorBody {
    error: ErrorAnswer,
}

#[derive(Deserialize)]
struct ErrorAnswer {
    #[serde(default)]
    code: Option<u16>,
    #[serde(default)]
    message: String,
}

/// A request that Jev answered with an error code.
struct Failed {
    code: u16,
    message: String,
    wait: Option<Duration>,
}

impl Failed {
    fn explain(&self) -> String {
        let reason = StatusCode::from_u16(self.code)
            .ok()
            .and_then(|status| status.canonical_reason());
        match reason {
            Some(reason) => format!("Jev answered {} {reason}: {}", self.code, self.message),
            None => format!("Jev answered {}: {}", self.code, self.message),
        }
    }
}

impl Jev {
    /// Jev at the System One API under `url`, such as `https://openrouter.ai/api/v1`. Every
    /// request carries the project's files, so plain HTTP to another machine is refused also
    /// without a key.
    pub fn new(url: WebUrl, key: Option<String>) -> Result<Self> {
        let url = url.for_secrets().map_err(|InTheClear| {
            anyhow::anyhow!(
                "{url} uses plain HTTP to another machine, which would send the project's files \
                 unencrypted\nUse https://, or reach Jev through this machine"
            )
        })?;
        let http = net::client(&url, REQUEST_TIMEOUT)?;
        Ok(Self { url, key, http })
    }

    /// Sends `body`, a serialized request, again after an answer that Jev is busy, up to
    /// `WAITS.len()` times and within `DEADLINE`. `retries`, from 0, counts the retries, also
    /// when the request fails in the end.
    async fn decide(&self, body: Vec<u8>, retries: &mut u32) -> Result<Answered> {
        let deadline = Instant::now() + DEADLINE;
        loop {
            let failed = match self.ask(body.clone()).await? {
                Ok(answered) => return Ok(answered),
                Err(failed) => failed,
            };
            let wait = WAITS
                .get(*retries as usize)
                .filter(|_| BUSY.contains(&failed.code))
                .map(|default| failed.wait.unwrap_or(*default));
            match wait {
                Some(wait) if Instant::now() + wait <= deadline => {
                    tokio::time::sleep(wait).await;
                    *retries += 1;
                }
                _ => bail!(failed.explain()),
            }
        }
    }

    /// Sends `body` once and reads the answer, or the error code Jev answered with.
    async fn ask(&self, body: Vec<u8>) -> Result<Result<Answered, Failed>> {
        let response = self
            .url
            .post_json(&self.http, "systemone", body, self.key.as_deref())?
            .send()
            .await
            .with_context(|| format!("could not reach Jev at {}", self.url))?;
        let status = response.status();
        let header = response
            .headers()
            .get(RETRY_AFTER)
            .and_then(|value| value.to_str().ok())
            .map(str::to_string);
        let text = response
            .text()
            .await
            .with_context(|| format!("could not read Jev's answer from {}", self.url))?;
        let failed = |code, message| Failed {
            code,
            message,
            wait: retry_after(header.as_deref(), &text),
        };
        // OpenRouter can send an error with 200 OK, once the response has started.
        if let Ok(ErrorBody { error }) = serde_json::from_str(&text) {
            let code = error.code.unwrap_or(status.as_u16());
            return Ok(Err(failed(code, error.message)));
        }
        if !status.is_success() {
            let line = text.lines().next().unwrap_or_default().to_string();
            return Ok(Err(failed(status.as_u16(), line)));
        }
        let answered = serde_json::from_str(&text).context("Jev's answer could not be read")?;
        Ok(Ok(answered))
    }
}

/// The body of a request that asks Jev `questions` about `state`, as it is sent.
fn body(state: &Value, questions: &Questions) -> Result<Vec<u8>> {
    let request = Request {
        model: MODEL,
        state,
        questions,
    };
    Ok(serde_json::to_vec(&request)?)
}
