//! Sending a request to the API, and what to do when it fails.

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
                Next::GiveUp(failed) => {
                    trace(Trace::Failed(why.clone()));
                    let cause = match failure {
                        Failure::Refused { .. } => anyhow::Error::new(Refused(why)),
                        _ => anyhow!(why),
                    };
                    return Err(cause.context(failed));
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

/// What `ask` does after a request failed.
#[derive(Debug, PartialEq, Eq)]
enum Next {
    /// Send the request again after this long.
    Wait(Duration),
    /// Send the request again at once.
    Again,
    /// Fail with this message, above the cause.
    GiveUp(String),
}

/// What to do after `failure` of a request to `model`, which went again `retries` times after a
/// failure that may go away and `reasks` times after a reply that could not be read.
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
                Next::GiveUp(format!(
                    "the model {model} still {answered} after {MAX_RETRIES} retries"
                ))
            } else if wait > MAX_WAIT {
                Next::GiveUp(format!(
                    "the model {model} {answered} and asks to wait {} s, longer than \
                     fair-witness waits ({} s)",
                    wait.as_secs(),
                    MAX_WAIT.as_secs()
                ))
            } else {
                Next::Wait(wait)
            }
        }
        Failure::Unreadable if reasks < MAX_REASKS => Next::Again,
        _ => Next::GiveUp(format!("the model {model} failed")),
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
    use std::sync::Mutex;

    use serde_json::{Value, json};

    use super::*;
    use crate::model::{Effort, ModelChoice};
    use crate::review::Reviewer;
    use crate::review::agent::fixtures::{input, reviewer, verdict};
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
        let give_up = |why: &str| Next::GiveUp(why.to_string());
        let refused = || Failure::Refused {
            body: String::new(),
            asks_to_allow_effort: false,
        };
        // Each: the failure, how often the request went again after one that may go away and
        // after an unreadable reply, and what happens next.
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
            // The limit on retries comes before the one on the wait.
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

    #[tokio::test]
    async fn waits_as_long_as_the_api_asks_and_sends_the_request_again() {
        let root = tempfile::tempdir().unwrap();
        let refused = "Rate limit exceeded. Request limit (25/min) (Retry after 1s).";
        let (endpoint, server) =
            fake_model(vec![too_many_requests(None, refused), verdict().into()]);

        let traces = Mutex::new(Vec::new());
        let asked = Instant::now();
        let verdict = reviewer(endpoint)
            .review(
                &input(root.path(), "{}", &[Change::Created("log.txt".into())]),
                &|trace| traces.lock().unwrap().push(trace),
            )
            .await
            .unwrap();

        assert!(
            asked.elapsed() >= Duration::from_secs(1),
            "{:?}",
            asked.elapsed()
        );
        assert_eq!(verdict.explanation, "A log file.");
        let requests = server.join().unwrap();
        assert_eq!(requests[1].1, requests[0].1);
        let traces: Vec<Trace> = traces
            .into_inner()
            .unwrap()
            .into_iter()
            .filter(|trace| matches!(trace, Trace::Request { .. } | Trace::RateLimited { .. }))
            .collect();
        assert_eq!(
            traces,
            [
                Trace::Request { turn: 1 },
                Trace::RateLimited {
                    turn: 1,
                    retry: 1,
                    wait_ms: 1000,
                    body: json!({ "error": { "message": refused, "type": "rate_limit_error" } })
                        .to_string(),
                },
                Trace::Request { turn: 1 },
            ]
        );
    }

    /// A reviewer that gives up on a request after `request` and on a review after `review`.
    fn timed_reviewer(url: String, request: Duration, review: Duration) -> ModelReviewer {
        ModelReviewer::with_timeouts(
            &api(&url, None),
            ModelChoice {
                model: "test".to_string(),
                effort: Effort::default(),
            },
            request,
            review,
        )
        .unwrap()
    }

    /// The traces of requests and of waits before they go again.
    fn requests_and_waits(traces: Mutex<Vec<Trace>>) -> Vec<Trace> {
        let mut traces = traces.into_inner().unwrap();
        traces.retain(|trace| {
            matches!(
                trace,
                Trace::Request { .. } | Trace::RateLimited { .. } | Trace::Retrying { .. }
            )
        });
        traces
    }

    #[tokio::test]
    async fn reaches_a_verdict_after_a_failure_that_goes_away() {
        let root = tempfile::tempdir().unwrap();
        let cases = vec![
            (
                failure("408 Request Timeout", "The gateway timed out."),
                "the API answered 408 Request Timeout: The gateway timed out.",
            ),
            (
                failure("409 Conflict", "No replica is free."),
                "the API answered 409 Conflict: No replica is free.",
            ),
            (
                failure("500 Internal Server Error", "The model failed."),
                "the API answered 500 Internal Server Error: The model failed.",
            ),
            (
                page("502 Bad Gateway", "<h1>Bad Gateway</h1>"),
                "the API answered 502 Bad Gateway: <h1>Bad Gateway</h1>",
            ),
            (
                failure("503 Service Unavailable", "The model is loading."),
                "the API answered 503 Service Unavailable: The model is loading.",
            ),
            (
                failure("504 Gateway Timeout", "The model took too long."),
                "the API answered 504 Gateway Timeout: The model took too long.",
            ),
            (
                page("200 OK", "<h1>Log in</h1>"),
                "the API answered with text/html instead of JSON",
            ),
            (
                cut_off(),
                "the API answered with invalid JSON: EOF while parsing a string at line 1 column 26",
            ),
            (
                hang_up(),
                "could not reach the API: error sending request for url",
            ),
            (no_answer(), "the API did not answer within 1 s"),
        ];

        // All at once, since each waits its 2 seconds.
        let reviews: Vec<_> = cases
            .into_iter()
            .map(|(reply, why)| {
                let root = root.path().to_path_buf();
                tokio::spawn(async move {
                    let (url, server) = fake_model(vec![reply, verdict().into()]);
                    let traces = Mutex::new(Vec::new());
                    let verdict = timed_reviewer(url, Duration::from_secs(1), REVIEW_TIMEOUT)
                        .review(&input(&root, "{}", &[]), &|trace| {
                            traces.lock().unwrap().push(trace);
                        })
                        .await
                        .unwrap();

                    assert_eq!(verdict.explanation, "A log file.", "{why}");
                    let requests = server.join().unwrap();
                    assert_eq!(requests[1].1, requests[0].1, "{why}");
                    let mut traces = requests_and_waits(traces);
                    // The cause of a dropped connection differs between systems.
                    if let Trace::Retrying { why, .. } = &mut traces[1] {
                        *why = why.split(" (http").next().unwrap().to_string();
                    }
                    assert_eq!(
                        traces,
                        [
                            Trace::Request { turn: 1 },
                            Trace::Retrying {
                                turn: 1,
                                retry: 1,
                                wait_ms: 2000,
                                why: why.to_string(),
                            },
                            Trace::Request { turn: 1 },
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
    async fn waits_as_long_as_retry_after_says_after_a_failure_that_goes_away() {
        let root = tempfile::tempdir().unwrap();
        let (endpoint, server) = fake_model(vec![
            asking_to_wait(
                "1",
                failure("503 Service Unavailable", "The model is loading."),
            ),
            verdict().into(),
        ]);

        let traces = Mutex::new(Vec::new());
        let asked = Instant::now();
        reviewer(endpoint)
            .review(&input(root.path(), "{}", &[]), &|trace| {
                traces.lock().unwrap().push(trace);
            })
            .await
            .unwrap();

        assert!(
            asked.elapsed() >= Duration::from_secs(1),
            "{:?}",
            asked.elapsed()
        );
        assert_eq!(server.join().unwrap().len(), 2);
        assert_eq!(
            requests_and_waits(traces),
            [
                Trace::Request { turn: 1 },
                Trace::Retrying {
                    turn: 1,
                    retry: 1,
                    wait_ms: 1000,
                    why: "the API answered 503 Service Unavailable: The model is loading."
                        .to_string(),
                },
                Trace::Request { turn: 1 },
            ]
        );
    }

    #[tokio::test]
    async fn shares_the_retries_and_waits_of_429_with_other_failures() {
        let root = tempfile::tempdir().unwrap();
        let (endpoint, server) = fake_model(vec![
            too_many_requests(Some("0"), "Rate limit exceeded."),
            failure("503 Service Unavailable", "The model is loading."),
            verdict().into(),
        ]);

        let traces = Mutex::new(Vec::new());
        reviewer(endpoint)
            .review(&input(root.path(), "{}", &[]), &|trace| {
                traces.lock().unwrap().push(trace);
            })
            .await
            .unwrap();

        assert_eq!(server.join().unwrap().len(), 3);
        assert_eq!(
            requests_and_waits(traces),
            [
                Trace::Request { turn: 1 },
                Trace::RateLimited {
                    turn: 1,
                    retry: 1,
                    wait_ms: 0,
                    body: json!({
                        "error": { "message": "Rate limit exceeded.", "type": "rate_limit_error" }
                    })
                    .to_string(),
                },
                Trace::Request { turn: 1 },
                Trace::Retrying {
                    turn: 1,
                    retry: 2,
                    wait_ms: 4000,
                    why: "the API answered 503 Service Unavailable: The model is loading."
                        .to_string(),
                },
                Trace::Request { turn: 1 },
            ]
        );
    }

    #[tokio::test]
    async fn fails_at_once_on_a_refusal_that_would_not_go_away() {
        let root = tempfile::tempdir().unwrap();
        for (status, message) in [
            ("400 Bad Request", "The request is malformed."),
            ("401 Unauthorized", "Incorrect API key provided."),
            ("403 Forbidden", "This key may not use the model."),
            ("404 Not Found", "The model test does not exist."),
        ] {
            let (endpoint, server) = fake_model(vec![failure(status, message)]);
            let traces = Mutex::new(Vec::new());
            let e = reviewer(endpoint)
                .review(&input(root.path(), "{}", &[]), &|trace| {
                    traces.lock().unwrap().push(trace);
                })
                .await
                .unwrap_err();

            let why = format!("the API answered {status}: {message}");
            assert_eq!(format!("{e:#}"), format!("the model test failed: {why}"));
            assert!(e.downcast_ref::<Refused>().is_some(), "{e:#}");
            assert_eq!(server.join().unwrap().len(), 1);
            let traces = traces.into_inner().unwrap();
            assert_eq!(
                traces[traces.len() - 2..],
                [Trace::Request { turn: 1 }, Trace::Failed(why)]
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
            let traces = Mutex::new(Vec::new());
            let e = reviewer
                .review(&input(root.path(), "{}", &[]), &|trace| {
                    traces.lock().unwrap().push(trace);
                })
                .await
                .unwrap_err();

            assert_eq!(e.to_string(), "the model test failed");
            assert_eq!(requests_and_waits(traces), [Trace::Request { turn: 1 }]);
        }
        assert_eq!(server.join().unwrap().len(), 11);
    }

    #[tokio::test]
    async fn fails_once_the_retries_run_out_after_other_failures_than_429() {
        let root = tempfile::tempdir().unwrap();
        let unavailable = || {
            asking_to_wait(
                "0",
                failure("503 Service Unavailable", "The model is loading."),
            )
        };

        for (last, expected) in [
            (
                unavailable(),
                "the model test still answered 503 Service Unavailable after 10 retries",
            ),
            (hang_up(), "the model test still failed after 10 retries"),
        ] {
            let mut replies: Vec<Reply> = (0..MAX_RETRIES).map(|_| unavailable()).collect();
            replies.push(last);
            let (endpoint, server) = fake_model(replies);
            let traces = Mutex::new(Vec::new());
            let e = reviewer(endpoint)
                .review(&input(root.path(), "{}", &[]), &|trace| {
                    traces.lock().unwrap().push(trace);
                })
                .await
                .unwrap_err();

            assert_eq!(e.to_string(), expected);
            assert_eq!(server.join().unwrap().len(), MAX_RETRIES + 1);
            let traces = traces.into_inner().unwrap();
            let retries: Vec<usize> = traces
                .iter()
                .filter_map(|trace| match trace {
                    Trace::Retrying { retry, .. } => Some(*retry),
                    _ => None,
                })
                .collect();
            assert_eq!(retries, (1..=MAX_RETRIES).collect::<Vec<_>>());
            assert!(
                matches!(traces.last(), Some(Trace::Failed(_))),
                "{traces:?}"
            );
        }
    }

    #[tokio::test]
    async fn tries_an_api_it_cannot_reach_until_the_review_runs_out_of_time() {
        let root = tempfile::tempdir().unwrap();
        // No fake server gets a port this low, as one could get a port that was just free.
        let reviewer = timed_reviewer(
            "http://127.0.0.1:1/v1".to_string(),
            REQUEST_TIMEOUT,
            Duration::from_secs(1),
        );

        let traces = Mutex::new(Vec::new());
        let asked = Instant::now();
        let e = reviewer
            .review(&input(root.path(), "{}", &[]), &|trace| {
                traces.lock().unwrap().push(trace);
            })
            .await
            .unwrap_err();

        assert_eq!(e.to_string(), "the model test gave no verdict within 1 s");
        assert!(
            asked.elapsed() < Duration::from_secs(2),
            "{:?}",
            asked.elapsed()
        );
        let traces = traces.into_inner().unwrap();
        assert!(
            matches!(
                traces.as_slice(),
                [.., Trace::Retrying { retry: 1, wait_ms: 2000, why, .. }, Trace::Failed(_)]
                    if why.starts_with("could not reach the API: ")
            ),
            "{traces:?}"
        );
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

        let traces = Mutex::new(Vec::new());
        let verdict = reviewer
            .review(&input(root.path(), "{}", &changes), &|trace| {
                traces.lock().unwrap().push(trace)
            })
            .await
            .unwrap();
        reviewer
            .review(&input(root.path(), "{}", &changes), &|_| {})
            .await
            .unwrap();
        reviewer.set_choice(ModelChoice {
            model: "other".to_string(),
            effort: "low".parse().unwrap(),
        });
        reviewer
            .review(&input(root.path(), "{}", &changes), &|_| {})
            .await
            .unwrap();
        reviewer.set_choice(ModelChoice {
            model: "test".to_string(),
            effort: Effort::default(),
        });
        reviewer
            .review(&input(root.path(), "{}", &changes), &|_| {})
            .await
            .unwrap();

        assert_eq!(verdict.explanation, "A log file.");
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
            .into_inner()
            .unwrap()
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

        let traces = Mutex::new(Vec::new());
        let e = reviewer(endpoint)
            .review(&input(root.path(), "{}", &[]), &|trace| {
                traces.lock().unwrap().push(trace)
            })
            .await
            .unwrap_err();

        assert_eq!(e.to_string(), "the model test failed");
        let traces = traces.into_inner().unwrap();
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
    async fn fails_once_the_retries_run_out() {
        let root = tempfile::tempdir().unwrap();
        let replies: Vec<Reply> = (0..=MAX_RETRIES)
            .map(|_| too_many_requests(Some("0"), "Rate limit exceeded."))
            .collect();
        let (endpoint, server) = fake_model(replies);

        let traces = Mutex::new(Vec::new());
        let e = reviewer(endpoint)
            .review(&input(root.path(), "{}", &[]), &|trace| {
                traces.lock().unwrap().push(trace)
            })
            .await
            .unwrap_err();

        assert_eq!(
            e.to_string(),
            "the model test still answered 429 Too Many Requests after 10 retries"
        );
        assert_eq!(server.join().unwrap().len(), MAX_RETRIES + 1);
        let traces = traces.into_inner().unwrap();
        let retries: Vec<(usize, u64)> = traces
            .iter()
            .filter_map(|trace| match trace {
                Trace::RateLimited { retry, wait_ms, .. } => Some((*retry, *wait_ms)),
                _ => None,
            })
            .collect();
        let expected: Vec<(usize, u64)> = (1..=MAX_RETRIES).map(|retry| (retry, 0)).collect();
        assert_eq!(retries, expected);
        assert!(
            matches!(traces.last(), Some(Trace::Failed(e)) if e.contains("429 Too Many Requests")),
            "{traces:?}"
        );
    }

    #[tokio::test]
    async fn fails_at_once_when_the_api_asks_to_wait_too_long() {
        let root = tempfile::tempdir().unwrap();
        for (reply, status) in [
            (
                too_many_requests(Some("86400"), "Daily quota exceeded."),
                "429 Too Many Requests",
            ),
            (
                asking_to_wait(
                    "86400",
                    failure("503 Service Unavailable", "Back tomorrow."),
                ),
                "503 Service Unavailable",
            ),
        ] {
            let (endpoint, server) = fake_model(vec![reply]);

            let e = reviewer(endpoint)
                .review(&input(root.path(), "{}", &[]), &|_| {})
                .await
                .unwrap_err();

            assert_eq!(
                e.to_string(),
                format!(
                    "the model test answered {status} and asks to wait 86400 s, longer than \
                     fair-witness waits (60 s)"
                )
            );
            assert!(e.downcast_ref::<Refused>().is_none(), "{e:#}");
            assert_eq!(server.join().unwrap().len(), 1);
        }
    }

    #[tokio::test]
    async fn fails_without_the_request_or_the_reply_when_the_reply_cannot_be_read() {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("patients.csv"), "name\nAnna Muster\n").unwrap();
        // Tool calls from a small model: one whose arguments are not JSON, and one that writes
        // what it read where the function belongs.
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
            let traces = Mutex::new(Vec::new());
            let e = reviewer(endpoint)
                .review(
                    &input(
                        root.path(),
                        r#"{"dmp": {"title": "Consent study"}}"#,
                        &[Change::Created("patients.csv".into())],
                    ),
                    &|trace| traces.lock().unwrap().push(trace),
                )
                .await
                .unwrap_err();
            let Some(Trace::Failed(why)) = traces.into_inner().unwrap().pop() else {
                panic!("no failure traced last");
            };
            assert_eq!(server.join().unwrap().len(), MAX_REASKS + 2);
            failures.push((format!("{e:#}"), why));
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

        let traces = Mutex::new(Vec::new());
        let verdict = reviewer(endpoint)
            .review(
                &input(root.path(), "{}", &[Change::Created("data/a.csv".into())]),
                &|trace| traces.lock().unwrap().push(trace),
            )
            .await
            .unwrap();

        assert_eq!(verdict.explanation, "A log file.");
        let requests = server.join().unwrap();
        assert_eq!(requests[1].1, requests[0].1);
        let traces: Vec<Trace> = traces
            .into_inner()
            .unwrap()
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
    async fn gives_up_on_a_review_that_runs_out_of_time_while_waiting() {
        let root = tempfile::tempdir().unwrap();
        for reply in [
            too_many_requests(Some("2"), "Rate limit exceeded."),
            asking_to_wait(
                "2",
                failure("503 Service Unavailable", "The model is loading."),
            ),
        ] {
            let (endpoint, server) = fake_model(vec![reply]);
            let reviewer = timed_reviewer(endpoint, REQUEST_TIMEOUT, Duration::from_secs(1));

            let traces = Mutex::new(Vec::new());
            let e = reviewer
                .review(&input(root.path(), "{}", &[]), &|trace| {
                    traces.lock().unwrap().push(trace);
                })
                .await
                .unwrap_err();

            assert_eq!(e.to_string(), "the model test gave no verdict within 1 s");
            assert_eq!(
                traces.into_inner().unwrap().last(),
                Some(&Trace::Failed(e.to_string()))
            );
            assert_eq!(server.join().unwrap().len(), 1);
        }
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

        let traces = Mutex::new(Vec::new());
        reviewer(endpoint)
            .review(&input(root.path(), "{}", &[]), &|trace| {
                traces.lock().unwrap().push(trace)
            })
            .await
            .unwrap();

        let bodies: Vec<String> = traces
            .into_inner()
            .unwrap()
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
