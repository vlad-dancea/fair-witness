use std::sync::PoisonError;
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use genai::chat::{ChatOptions, ChatRequest, ChatResponse};
use reqwest::StatusCode;
use serde_json::json;

use super::ModelReviewer;
use crate::review::provider::{Failure, classify, timed_out, why_failed};
use crate::review::{Refused, Trace};
use crate::{millis, spoken};

/// How often a request goes again after a failure that may go away, such as 429 Too Many
/// Requests. Reviews that share a model race for each request its limit frees, so one can lose
/// several times.
const MAX_RETRIES: usize = 10;
/// The longest wait before a retry. A limit per minute never asks for more, and a review is not
/// worth holding for a longer one, such as a daily quota.
const MAX_WAIT: Duration = Duration::from_secs(60);
/// How often a request goes again after a reply that could not be read. A small model now and
/// then writes a tool call that is not JSON, and asked again, it usually writes it right.
const MAX_REASKS: usize = 2;

impl ModelReviewer {
    /// Sends `request` and gives back the reply with how long it took. After a failure that may
    /// go away, waits as long as the API asks and sends it again, and when the reply cannot be
    /// read, sends it again at once.
    pub(super) async fn ask(
        &self,
        model: &str,
        request: &ChatRequest,
        options: &ChatOptions,
        turn: usize,
        trace: &(dyn Fn(Trace) + Sync),
    ) -> Result<(ChatResponse, Duration)> {
        let mut retries = 0;
        let mut reasks = 0;
        loop {
            let e = match self.send(model, request, options, turn, trace).await {
                Ok(replied) => return Ok(replied),
                Err(e) => e,
            };
            let failure = classify(&e);
            let why = self.reportable(if timed_out(&e) {
                format!(
                    "the API did not answer within {}",
                    spoken(self.request_timeout)
                )
            } else {
                why_failed(&e)
            });
            match next(model, &failure, retries, reasks) {
                Next::Wait(wait) => {
                    retries += 1;
                    let (retry, wait_ms) = (retries, millis(wait));
                    trace(match failure {
                        Failure::Transient {
                            status: Some(StatusCode::TOO_MANY_REQUESTS),
                            body,
                            ..
                        } => Trace::RateLimited {
                            turn,
                            retry,
                            wait_ms,
                            body: self.reportable(body),
                        },
                        _ => Trace::Retrying {
                            turn,
                            retry,
                            wait_ms,
                            why,
                        },
                    });
                    tokio::time::sleep(wait).await;
                }
                Next::Again => {
                    reasks += 1;
                    trace(Trace::Failed(why));
                }
                Next::GiveUp { message } => {
                    trace(Trace::Failed(why.clone()));
                    let cause = match failure {
                        Failure::Refused { .. } => anyhow::Error::new(Refused(why)),
                        _ => anyhow!(why),
                    };
                    return Err(cause.context(message));
                }
            }
        }
    }

    /// Sends `request` and gives back the reply with how long it took. When the API asks for
    /// `allowed_openai_params`, sends it again with the field.
    pub(super) async fn send(
        &self,
        model: &str,
        request: &ChatRequest,
        options: &ChatOptions,
        turn: usize,
        trace: &(dyn Fn(Trace) + Sync),
    ) -> genai::Result<(ChatResponse, Duration)> {
        // The options always carry a budget, so whether the request names an effort shows only
        // in the extra body.
        let effort = options
            .extra_body
            .as_ref()
            .is_some_and(|body| body.get("reasoning_effort").is_some());
        loop {
            let allowing = effort
                && self
                    .allowing_effort
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .contains(model);
            let options = if allowing {
                with_effort_allowed(options)
            } else {
                options.clone()
            };
            trace(Trace::Request { turn });
            let asked = Instant::now();
            let e = match self
                .client
                .exec_chat(model, request.clone(), Some(&options))
                .await
            {
                Ok(response) => return Ok((response, asked.elapsed())),
                Err(e) => e,
            };
            if effort
                && !allowing
                && let Failure::Refused {
                    body,
                    asks_to_allow_effort: true,
                } = classify(&e)
            {
                self.allowing_effort
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .insert(model.to_string());
                trace(Trace::EffortNotAllowed {
                    turn,
                    body: self.reportable(body),
                });
                continue;
            }
            return Err(e);
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Next {
    Wait(Duration),
    Again,
    GiveUp { message: String },
}

fn next(model: &str, failure: &Failure, retries: usize, reasks: usize) -> Next {
    match failure {
        Failure::Transient {
            status,
            retry_after,
            ..
        } => {
            let answered =
                status.map_or("failed".to_string(), |status| format!("answered {status}"));
            // Without a hint, the waits grow from 2 seconds.
            let wait = retry_after
                .unwrap_or_else(|| Duration::from_secs(2 << retries.min(5)).min(MAX_WAIT));
            if retries == MAX_RETRIES {
                Next::GiveUp {
                    message: format!(
                        "the model {model} still {answered} after {MAX_RETRIES} retries"
                    ),
                }
            } else if wait > MAX_WAIT {
                Next::GiveUp {
                    message: format!(
                        "the model {model} {answered} and asks to wait {} s, longer than \
                         fair-witness waits ({} s)",
                        wait.as_secs(),
                        MAX_WAIT.as_secs()
                    ),
                }
            } else {
                Next::Wait(wait)
            }
        }
        Failure::Unreadable if reasks < MAX_REASKS => Next::Again,
        _ => Next::GiveUp {
            message: format!("the model {model} failed"),
        },
    }
}

/// `options` with the field that lets LiteLLM pass the effort on to a model it does not know to
/// take one.
fn with_effort_allowed(options: &ChatOptions) -> ChatOptions {
    let mut body = options.extra_body.clone().unwrap_or_else(|| json!({}));
    body["allowed_openai_params"] = json!(["reasoning_effort"]);
    options.clone().with_extra_body(body)
}

#[cfg(test)]
mod tests;
