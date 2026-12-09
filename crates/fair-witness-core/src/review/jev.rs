use std::collections::BTreeMap;
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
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
/// A request with more text runs in TypeSafe's long-context mode, which is slower and less
/// accurate.
const MAX_REQUEST_BYTES: usize = 32_000;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
/// How long `decide` keeps asking, well within the 60 s that a step may take, after which no
/// retry starts.
const DEADLINE: Duration = Duration::from_secs(20);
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

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Question {
    Noul {
        instructions: &'static str,
        criteria: Criteria,
    },
}

/// When the answer to a yes or no question is yes, and when it is no.
#[derive(Serialize)]
struct Criteria {
    #[serde(rename = "true")]
    yes: &'static str,
    #[serde(rename = "false")]
    no: &'static str,
}

type Questions = BTreeMap<&'static str, Question>;

#[derive(Serialize)]
struct Request<'a> {
    model: &'static str,
    state: &'a Value,
    questions: &'a Questions,
    provider: Routing,
}

/// Which endpoint of OpenRouter may answer. Each request holds the project's files, so only
/// TypeSafe's endpoint with zero data retention may, whatever the account's settings allow.
/// OpenRouter's other endpoint for Jev may keep requests.
#[derive(Serialize)]
struct Routing {
    only: [&'static str; 1],
    /// Makes OpenRouter refuse the request should the endpoint in `only` start keeping data.
    zdr: bool,
}

const ROUTING: Routing = Routing {
    only: ["typesafe/zdr"],
    zdr: true,
};

/// Jev's answer to a request, as the log keeps it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Decision {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// The version of Jev that answered, such as `typesafe/jev-1.14-20261014`.
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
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

    /// The answer to `body`, and how many times it was sent again, also when it failed.
    async fn decide(&self, body: Vec<u8>) -> (Result<Answered>, u32) {
        let deadline = Instant::now() + DEADLINE;
        let mut retries = 0;
        loop {
            let failed = match self.ask(body.clone()).await {
                Ok(Ok(answered)) => return (Ok(answered), retries),
                Ok(Err(failed)) => failed,
                Err(e) => return (Err(e), retries),
            };
            let wait = WAITS
                .get(retries as usize)
                .filter(|_| BUSY.contains(&failed.code))
                .map(|default| failed.wait.unwrap_or(*default));
            match wait {
                Some(wait)
                    if Instant::now()
                        .checked_add(wait)
                        .is_some_and(|at| at <= deadline) =>
                {
                    tokio::time::sleep(wait).await;
                    retries += 1;
                }
                _ => return (Err(anyhow!(failed.explain())), retries),
            }
        }
    }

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

fn body(state: &Value, questions: &Questions) -> Result<Vec<u8>> {
    let request = Request {
        model: MODEL,
        state,
        questions,
        provider: ROUTING,
    };
    Ok(serde_json::to_vec(&request)?)
}
