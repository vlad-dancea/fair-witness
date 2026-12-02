use std::sync::PoisonError;
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use genai::chat::{ChatOptions, ChatRequest, ChatResponse};
use reqwest::StatusCode;
use serde_json::json;

use super::{ModelReviewer, millis, spoken};
use crate::review::provider::{Failure, classify, timed_out, why_failed};
use crate::review::{Refused, Trace};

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
mod tests {
    use std::fs;

    use serde_json::{Value, json};

    use super::*;
    use crate::model::{Effort, ModelChoice};
    use crate::review::agent::fixtures::{reviewer, traced, verdict};
    use crate::review::agent::{MAX_ANSWER, REQUEST_TIMEOUT, REVIEW_TIMEOUT};
    use crate::testing::{
        EFFORT_NOT_ALLOWED, Reply, api, asking_to_wait, bad_request, cut_off, failure, fake_model,
        hang_up, no_answer, page, redirect, too_many_requests, tool_call,
    };
    use crate::watcher::Change;

    #[test]
    fn decides_what_to_do_about_each_failure() {
        let transient = |status: Option<u16>, retry_after: Option<u64>| Failure::Transient {
            status: status.map(|code| StatusCode::from_u16(code).unwrap()),
            retry_after: retry_after.map(Duration::from_secs),
            body: String::new(),
        };
        let wait = |seconds| Next::Wait(Duration::from_secs(seconds));
        let give_up = |message: &str| Next::GiveUp {
            message: message.to_string(),
        };
        let refused = || Failure::Refused {
            body: String::new(),
            asks_to_allow_effort: false,
        };
        let cases = [
            (transient(Some(503), None), 0, 0, wait(2)),
            (transient(Some(503), None), 1, 0, wait(4)),
            (transient(None, None), 2, 0, wait(8)),
            (transient(Some(503), None), 3, 0, wait(16)),
            (transient(Some(503), None), 4, 0, wait(32)),
            (transient(Some(503), None), 5, 0, wait(60)),
            (transient(Some(503), None), 9, 0, wait(60)),
            (transient(Some(429), Some(0)), 0, 0, wait(0)),
            (transient(Some(429), Some(1)), 7, 0, wait(1)),
            (transient(Some(503), Some(60)), 0, 0, wait(60)),
            (
                transient(Some(503), Some(61)),
                0,
                0,
                give_up(
                    "the model test answered 503 Service Unavailable and asks to wait 61 s, \
                     longer than fair-witness waits (60 s)",
                ),
            ),
            (
                transient(None, Some(86_400)),
                0,
                0,
                give_up(
                    "the model test failed and asks to wait 86400 s, longer than fair-witness \
                     waits (60 s)",
                ),
            ),
            (
                transient(Some(429), Some(0)),
                MAX_RETRIES,
                0,
                give_up("the model test still answered 429 Too Many Requests after 10 retries"),
            ),
            (
                transient(None, None),
                MAX_RETRIES,
                0,
                give_up("the model test still failed after 10 retries"),
            ),
            (
                transient(Some(503), Some(86_400)),
                MAX_RETRIES,
                0,
                give_up("the model test still answered 503 Service Unavailable after 10 retries"),
            ),
            (Failure::Unreadable, 0, 0, Next::Again),
            (
                Failure::Unreadable,
                MAX_RETRIES,
                MAX_REASKS - 1,
                Next::Again,
            ),
            (
                Failure::Unreadable,
                0,
                MAX_REASKS,
                give_up("the model test failed"),
            ),
            (refused(), 0, 0, give_up("the model test failed")),
            (Failure::Other, 0, 0, give_up("the model test failed")),
        ];

        for (failure, retries, reasks, expected) in cases {
            let case = format!("{failure:?} after {retries} retries and {reasks} reasks");
            assert_eq!(next("test", &failure, retries, reasks), expected, "{case}");
        }
    }

    fn timed_reviewer(
        url: String,
        request_timeout: Duration,
        review_timeout: Duration,
    ) -> ModelReviewer {
        ModelReviewer::with_timeouts(
            &api(&url, None),
            ModelChoice {
                model: "test".to_string(),
                effort: Effort::default(),
            },
            request_timeout,
            review_timeout,
        )
        .unwrap()
    }

    fn requests_and_waits(mut traces: Vec<Trace>) -> Vec<Trace> {
        traces.retain(|trace| {
            matches!(
                trace,
                Trace::Request { .. } | Trace::RateLimited { .. } | Trace::Retrying { .. }
            )
        });
        traces
    }

    #[tokio::test]
    async fn sends_the_request_again_after_a_failure_that_goes_away() {
        let root = tempfile::tempdir().unwrap();
        let retrying = |why: &str, wait_ms| Trace::Retrying {
            turn: 1,
            retry: 1,
            wait_ms,
            why: why.to_string(),
        };
        let limited = "Rate limit exceeded. Request limit (25/min) (Retry after 1s).";
        let cases = vec![
            (
                failure("408 Request Timeout", "The gateway timed out."),
                retrying(
                    "the API answered 408 Request Timeout: The gateway timed out.",
                    2000,
                ),
            ),
            (
                failure("409 Conflict", "No replica is free."),
                retrying("the API answered 409 Conflict: No replica is free.", 2000),
            ),
            (
                failure("500 Internal Server Error", "The model failed."),
                retrying(
                    "the API answered 500 Internal Server Error: The model failed.",
                    2000,
                ),
            ),
            (
                page("502 Bad Gateway", "<h1>Bad Gateway</h1>"),
                retrying(
                    "the API answered 502 Bad Gateway: <h1>Bad Gateway</h1>",
                    2000,
                ),
            ),
            (
                failure("503 Service Unavailable", "The model is loading."),
                retrying(
                    "the API answered 503 Service Unavailable: The model is loading.",
                    2000,
                ),
            ),
            (
                failure("504 Gateway Timeout", "The model took too long."),
                retrying(
                    "the API answered 504 Gateway Timeout: The model took too long.",
                    2000,
                ),
            ),
            (
                page("200 OK", "<h1>Log in</h1>"),
                retrying("the API answered with text/html instead of JSON", 2000),
            ),
            (
                cut_off(),
                retrying(
                    "the API answered with invalid JSON: EOF while parsing a string at line 1 \
                     column 26",
                    2000,
                ),
            ),
            (
                hang_up(),
                retrying(
                    "could not reach the API: error sending request for url",
                    2000,
                ),
            ),
            (
                no_answer(),
                retrying("the API did not answer within 1 s", 2000),
            ),
            (
                too_many_requests(None, limited),
                Trace::RateLimited {
                    turn: 1,
                    retry: 1,
                    wait_ms: 1000,
                    body: json!({ "error": { "message": limited, "type": "rate_limit_error" } })
                        .to_string(),
                },
            ),
            (
                asking_to_wait(
                    "1",
                    failure("503 Service Unavailable", "The model is loading."),
                ),
                retrying(
                    "the API answered 503 Service Unavailable: The model is loading.",
                    1000,
                ),
            ),
        ];

        // All at once, since each waits.
        let reviews: Vec<_> = cases
            .into_iter()
            .map(|(reply, expected)| {
                let root = root.path().to_path_buf();
                tokio::spawn(async move {
                    let (url, server) = fake_model(vec![reply, verdict().into()]);
                    let reviewer = timed_reviewer(url, Duration::from_secs(1), REVIEW_TIMEOUT);
                    let asked = Instant::now();
                    let (verdict, traces) = traced(&reviewer, &root, "{}", &[]).await;

                    assert_eq!(verdict.unwrap().explanation, "A log file.", "{expected:?}");
                    let requests = server.join().unwrap();
                    assert_eq!(requests[1].1, requests[0].1, "{expected:?}");
                    let mut traces = requests_and_waits(traces);
                    let (Trace::Retrying { wait_ms, .. } | Trace::RateLimited { wait_ms, .. }) =
                        &traces[1]
                    else {
                        panic!("no wait traced: {traces:?}");
                    };
                    assert!(
                        asked.elapsed() >= Duration::from_millis(*wait_ms),
                        "{:?}",
                        asked.elapsed()
                    );
                    // The cause of a dropped connection differs between systems.
                    if let Trace::Retrying { why, .. } = &mut traces[1] {
                        *why = why.split(" (http").next().unwrap().to_string();
                    }
                    assert_eq!(
                        traces,
                        [
                            Trace::Request { turn: 1 },
                            expected,
                            Trace::Request { turn: 1 }
                        ]
                    );
                })
            })
            .collect();
        for review in reviews {
            review.await.unwrap();
        }
    }

    #[tokio::test]
    async fn fails_once_the_retries_run_out() {
        let root = tempfile::tempdir().unwrap();
        let limited = || too_many_requests(Some("0"), "Rate limit exceeded.");
        let unavailable = || {
            asking_to_wait(
                "0",
                failure("503 Service Unavailable", "The model is loading."),
            )
        };
        struct Case {
            replies: Vec<Reply>,
            error: &'static str,
            last: &'static str,
            /// Whether retry `n` follows a 429, which traces it as `RateLimited`.
            rate_limited: fn(usize) -> bool,
        }
        let cases = vec![
            Case {
                replies: (0..=MAX_RETRIES).map(|_| limited()).collect(),
                error: "the model test still answered 429 Too Many Requests after 10 retries",
                last: "429 Too Many Requests",
                rate_limited: |_| true,
            },
            Case {
                replies: (0..=MAX_RETRIES).map(|_| unavailable()).collect(),
                error: "the model test still answered 503 Service Unavailable after 10 retries",
                last: "503 Service Unavailable",
                rate_limited: |_| false,
            },
            Case {
                replies: (0..MAX_RETRIES)
                    .map(|_| unavailable())
                    .chain([hang_up()])
                    .collect(),
                error: "the model test still failed after 10 retries",
                last: "could not reach the API",
                rate_limited: |_| false,
            },
            Case {
                replies: (0..=MAX_RETRIES)
                    .map(|i| if i % 2 == 0 { limited() } else { unavailable() })
                    .collect(),
                error: "the model test still answered 429 Too Many Requests after 10 retries",
                last: "429 Too Many Requests",
                rate_limited: |retry| retry % 2 == 1,
            },
        ];

        for Case {
            replies,
            error,
            last,
            rate_limited,
        } in cases
        {
            let (endpoint, server) = fake_model(replies);
            let (reviewed, traces) = traced(&reviewer(endpoint), root.path(), "{}", &[]).await;

            assert_eq!(reviewed.unwrap_err().to_string(), error);
            assert_eq!(server.join().unwrap().len(), MAX_RETRIES + 1);
            let retries: Vec<(usize, u64, bool)> = traces
                .iter()
                .filter_map(|trace| match trace {
                    Trace::RateLimited { retry, wait_ms, .. } => Some((*retry, *wait_ms, true)),
                    Trace::Retrying { retry, wait_ms, .. } => Some((*retry, *wait_ms, false)),
                    _ => None,
                })
                .collect();
            let expected_retries: Vec<(usize, u64, bool)> = (1..=MAX_RETRIES)
                .map(|retry| (retry, 0, rate_limited(retry)))
                .collect();
            assert_eq!(retries, expected_retries, "{error}");
            assert!(
                matches!(traces.last(), Some(Trace::Failed(why)) if why.contains(last)),
                "{traces:?}"
            );
        }
    }

    #[tokio::test]
    async fn fails_at_once_on_a_failure_that_would_not_go_away() {
        let root = tempfile::tempdir().unwrap();
        let unavailable = || failure("503 Service Unavailable", "Back tomorrow.");
        let cases = vec![
            (
                failure("400 Bad Request", "The request is malformed."),
                "the model test failed",
                "the API answered 400 Bad Request: The request is malformed.",
                true,
            ),
            (
                failure("401 Unauthorized", "Incorrect API key provided."),
                "the model test failed",
                "the API answered 401 Unauthorized: Incorrect API key provided.",
                true,
            ),
            (
                failure("403 Forbidden", "This key may not use the model."),
                "the model test failed",
                "the API answered 403 Forbidden: This key may not use the model.",
                true,
            ),
            (
                failure("404 Not Found", "The model test does not exist."),
                "the model test failed",
                "the API answered 404 Not Found: The model test does not exist.",
                true,
            ),
            (
                too_many_requests(Some("86400"), "Daily quota exceeded."),
                "the model test answered 429 Too Many Requests and asks to wait 86400 s, longer \
                 than fair-witness waits (60 s)",
                "the API answered 429 Too Many Requests: Daily quota exceeded.",
                false,
            ),
            (
                asking_to_wait("86400", unavailable()),
                "the model test answered 503 Service Unavailable and asks to wait 86400 s, \
                 longer than fair-witness waits (60 s)",
                "the API answered 503 Service Unavailable: Back tomorrow.",
                false,
            ),
        ];

        for (reply, failed, why, refused) in cases {
            let (endpoint, server) = fake_model(vec![reply]);
            let (reviewed, traces) = traced(&reviewer(endpoint), root.path(), "{}", &[]).await;

            let e = reviewed.unwrap_err();
            assert_eq!(e.to_string(), failed);
            assert_eq!(format!("{e:#}"), format!("{failed}: {why}"));
            assert_eq!(e.downcast_ref::<Refused>().is_some(), refused, "{e:#}");
            assert_eq!(server.join().unwrap().len(), 1);
            assert_eq!(
                traces[traces.len() - 2..],
                [Trace::Request { turn: 1 }, Trace::Failed(why.to_string())]
            );
        }
    }

    #[tokio::test]
    async fn fails_at_once_on_a_request_that_would_only_go_the_same_way_again() {
        let root = tempfile::tempdir().unwrap();
        // Over the 10 redirects the client follows.
        let redirects: Vec<Reply> = (0..11).map(|_| redirect("/v1/chat/completions")).collect();
        let (endpoint, server) = fake_model(redirects);
        let endless = reviewer(endpoint);
        // No key can go in a header with a line break, so the request is never sent.
        let unsendable = ModelReviewer::new(
            &api("http://127.0.0.1:9/v1", Some("sk-test\n")),
            ModelChoice {
                model: "test".to_string(),
                effort: Effort::default(),
            },
        )
        .unwrap();

        for reviewer in [endless, unsendable] {
            let (reviewed, traces) = traced(&reviewer, root.path(), "{}", &[]).await;

            assert_eq!(reviewed.unwrap_err().to_string(), "the model test failed");
            assert_eq!(requests_and_waits(traces), [Trace::Request { turn: 1 }]);
        }
        assert_eq!(server.join().unwrap().len(), 11);
    }

    #[tokio::test]
    async fn gives_up_on_a_review_that_runs_out_of_time_while_waiting() {
        let root = tempfile::tempdir().unwrap();
        let waiting = |reply, retried: fn(&Trace) -> bool| {
            let (url, server) = fake_model(vec![reply]);
            (url, Some(server), retried)
        };
        let cases = [
            waiting(
                too_many_requests(Some("2"), "Rate limit exceeded."),
                |trace| {
                    matches!(
                        trace,
                        Trace::RateLimited {
                            retry: 1,
                            wait_ms: 2000,
                            ..
                        }
                    )
                },
            ),
            waiting(
                asking_to_wait(
                    "2",
                    failure("503 Service Unavailable", "The model is loading."),
                ),
                |trace| {
                    matches!(
                        trace,
                        Trace::Retrying {
                            retry: 1,
                            wait_ms: 2000,
                            ..
                        }
                    )
                },
            ),
            // No fake server gets a port this low, as one could get a port that was just free.
            ("http://127.0.0.1:1/v1".to_string(), None, |trace| {
                matches!(trace, Trace::Retrying { retry: 1, wait_ms: 2000, why, .. }
                    if why.starts_with("could not reach the API: "))
            }),
        ];

        for (url, server, retried) in cases {
            let reviewer = timed_reviewer(url, REQUEST_TIMEOUT, Duration::from_secs(1));
            let asked = Instant::now();
            let (reviewed, traces) = traced(&reviewer, root.path(), "{}", &[]).await;

            let e = reviewed.unwrap_err();
            assert_eq!(e.to_string(), "the model test gave no verdict within 1 s");
            assert!(
                asked.elapsed() < Duration::from_secs(2),
                "{:?}",
                asked.elapsed()
            );
            assert!(
                matches!(traces.as_slice(), [.., last_retry, Trace::Failed(_)] if retried(last_retry)),
                "{traces:?}"
            );
            assert_eq!(traces.last(), Some(&Trace::Failed(e.to_string())));
            if let Some(server) = server {
                assert_eq!(server.join().unwrap().len(), 1);
            }
        }
    }

    #[tokio::test]
    async fn sends_allowed_openai_params_to_a_model_once_the_api_asks_for_them() {
        let root = tempfile::tempdir().unwrap();
        let (endpoint, server) = fake_model(vec![
            bad_request(EFFORT_NOT_ALLOWED),
            verdict().into(),
            verdict().into(),
            verdict().into(),
            verdict().into(),
        ]);
        let reviewer = reviewer(endpoint);
        let changes = [Change::Created("log.txt".into())];

        let (verdict, traces) = traced(&reviewer, root.path(), "{}", &changes).await;
        traced(&reviewer, root.path(), "{}", &changes)
            .await
            .0
            .unwrap();
        reviewer.set_choice(ModelChoice {
            model: "other".to_string(),
            effort: "low".parse().unwrap(),
        });
        traced(&reviewer, root.path(), "{}", &changes)
            .await
            .0
            .unwrap();
        reviewer.set_choice(ModelChoice {
            model: "test".to_string(),
            effort: Effort::default(),
        });
        traced(&reviewer, root.path(), "{}", &changes)
            .await
            .0
            .unwrap();

        assert_eq!(verdict.unwrap().explanation, "A log file.");
        let requests = server.join().unwrap();
        let sent: Vec<(&Value, &Value, &Value)> = requests
            .iter()
            .map(|(_, body)| {
                (
                    &body["model"],
                    &body["reasoning_effort"],
                    &body["allowed_openai_params"],
                )
            })
            .collect();
        let (test, other, low) = (json!("test"), json!("other"), json!("low"));
        let allowed = json!(["reasoning_effort"]);
        assert_eq!(
            sent,
            [
                (&test, &low, &Value::Null),
                (&test, &low, &allowed),
                (&test, &low, &allowed),
                (&other, &low, &Value::Null),
                (&test, &Value::Null, &Value::Null),
            ]
        );
        let traces: Vec<Trace> = traces
            .into_iter()
            .filter(|trace| {
                matches!(
                    trace,
                    Trace::Request { .. } | Trace::EffortNotAllowed { .. }
                )
            })
            .collect();
        assert_eq!(
            traces,
            [
                Trace::Request { turn: 1 },
                Trace::EffortNotAllowed {
                    turn: 1,
                    body: json!({
                        "error": {
                            "message": EFFORT_NOT_ALLOWED,
                            "type": "invalid_request_error"
                        }
                    })
                    .to_string(),
                },
                Trace::Request { turn: 1 },
            ]
        );
    }

    #[tokio::test]
    async fn fails_when_the_api_asks_again_for_allowed_openai_params() {
        let root = tempfile::tempdir().unwrap();
        let (endpoint, _server) = fake_model(vec![
            bad_request(EFFORT_NOT_ALLOWED),
            bad_request(EFFORT_NOT_ALLOWED),
            verdict().into(),
        ]);

        let (reviewed, traces) = traced(&reviewer(endpoint), root.path(), "{}", &[]).await;

        assert_eq!(reviewed.unwrap_err().to_string(), "the model test failed");
        let refused = traces
            .iter()
            .filter(|trace| matches!(trace, Trace::EffortNotAllowed { .. }))
            .count();
        assert_eq!(refused, 1);
        assert!(
            matches!(traces.last(), Some(Trace::Failed(e)) if e.contains("allowed_openai_params")),
            "{traces:?}"
        );
    }

    #[tokio::test]
    async fn fails_without_the_request_or_the_reply_when_the_reply_cannot_be_read() {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("patients.csv"), "name\nAnna Muster\n").unwrap();
        let mut cut_off = tool_call("read_file", json!({}));
        cut_off["choices"][0]["message"]["tool_calls"][0]["function"]["arguments"] =
            json!(r#"{"path": "notes"#);
        let mut misplaced = tool_call("read_file", json!({}));
        misplaced["choices"][0]["message"]["tool_calls"][0]["function"] = json!("Anna Muster");

        let mut failures = Vec::new();
        for unreadable in [cut_off, misplaced] {
            let mut replies = vec![tool_call("read_file", json!({ "path": "patients.csv" }))];
            replies.extend(vec![unreadable; MAX_REASKS + 1]);
            let (endpoint, server) = fake_model(replies);
            let (reviewed, mut traces) = traced(
                &reviewer(endpoint),
                root.path(),
                r#"{"dmp": {"title": "Consent study"}}"#,
                &[Change::Created("patients.csv".into())],
            )
            .await;
            let Some(Trace::Failed(why)) = traces.pop() else {
                panic!("no failure traced last");
            };
            assert_eq!(server.join().unwrap().len(), MAX_REASKS + 2);
            failures.push((format!("{:#}", reviewed.unwrap_err()), why));
        }

        let why = [
            "the model's reply could not be read: Serde JSON error: EOF while parsing a string at \
             line 1 column 15",
            "the model's reply could not be read: Serde JSON error: invalid type: string \"…\", \
             expected struct IterimFunction",
        ];
        assert_eq!(
            failures,
            why.map(|why| (format!("the model test failed: {why}"), why.to_string()))
        );
    }

    #[tokio::test]
    async fn asks_again_after_a_reply_that_cannot_be_read() {
        let root = tempfile::tempdir().unwrap();
        let mut cut_off = tool_call("read_file", json!({}));
        cut_off["choices"][0]["message"]["tool_calls"][0]["function"]["arguments"] =
            json!(r#"{"path": "data/a.csv""#);
        let (endpoint, server) = fake_model(vec![cut_off, verdict()]);

        let changes = [Change::Created("data/a.csv".into())];
        let (verdict, traces) = traced(&reviewer(endpoint), root.path(), "{}", &changes).await;

        assert_eq!(verdict.unwrap().explanation, "A log file.");
        let requests = server.join().unwrap();
        assert_eq!(requests[1].1, requests[0].1);
        let traces: Vec<Trace> = traces
            .into_iter()
            .filter(|trace| matches!(trace, Trace::Request { .. } | Trace::Failed(_)))
            .collect();
        assert_eq!(
            traces,
            [
                Trace::Request { turn: 1 },
                Trace::Failed(
                    "the model's reply could not be read: Serde JSON error: EOF while parsing an \
                     object at line 1 column 21"
                        .to_string()
                ),
                Trace::Request { turn: 1 },
            ]
        );
    }

    #[tokio::test]
    async fn hides_the_api_key_and_cuts_what_the_api_answered_in_traces() {
        let root = tempfile::tempdir().unwrap();
        let limited = format!("Rate limit exceeded for sk-test. {}", "Wait. ".repeat(200));
        let not_allowed = format!("{EFFORT_NOT_ALLOWED} Key: sk-test");
        let unavailable = format!("No replica for sk-test. {}", "Wait. ".repeat(200));
        let (endpoint, _server) = fake_model(vec![
            too_many_requests(Some("0"), &limited),
            bad_request(&not_allowed),
            asking_to_wait("0", failure("503 Service Unavailable", &unavailable)),
            verdict().into(),
        ]);

        let (reviewed, traces) = traced(&reviewer(endpoint), root.path(), "{}", &[]).await;

        reviewed.unwrap();
        let bodies: Vec<String> = traces
            .into_iter()
            .filter_map(|trace| match trace {
                Trace::RateLimited { body, .. }
                | Trace::EffortNotAllowed { body, .. }
                | Trace::Retrying { why: body, .. } => Some(body),
                _ => None,
            })
            .collect();
        let hidden = |message: &str, kind| {
            json!({ "error": { "message": message.replace("sk-test", "[API key]"), "type": kind } })
                .to_string()
        };
        let limited = hidden(&limited, "rate_limit_error");
        let unavailable = format!(
            "the API answered 503 Service Unavailable: {}",
            unavailable.replace("sk-test", "[API key]").trim()
        );
        assert_eq!(
            bodies,
            [
                format!("{}…", &limited[..MAX_ANSWER]),
                hidden(&not_allowed, "invalid_request_error"),
                format!("{}…", &unavailable[..MAX_ANSWER]),
            ]
        );
    }
}
