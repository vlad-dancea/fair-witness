use std::collections::HashSet;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow, bail};
use genai::Client;
use genai::chat::{
    CacheControl, ChatMessage, ChatOptions, ChatRequest, ChatResponse, ReasoningEffort, Tool,
    ToolChoice, ToolResponse,
};
use reqwest::StatusCode;
use serde_json::json;
use tokio::sync::Notify;

use super::prompt::{self, SYSTEM_PROMPT};
use super::provider::{Api, Failure, classify, message, openai_compatible, timed_out, why_failed};
use super::reviewer::{Input, Refused, ReviewFuture, Reviewer};
use super::tools::Tools;
use super::{Trace, Verdict};
use crate::model::{Effort, ModelChoice};
use crate::secret;

const MAX_TURNS: usize = 12;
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
/// How long the API may take to answer one request. A reply at a high effort from a busy API
/// can take minutes.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5 * 60);
/// How long a review may take, with the waits before a request goes again, so that a request
/// that hangs gets one more try at most. Reviews run one after another, so a review that never
/// ended would leave every later change set unreviewed.
const REVIEW_TIMEOUT: Duration = Duration::from_secs(10 * 60);
/// How long a check waits for the API: long enough for a busy one to answer with one token, and
/// short enough that `run` does not seem to hang when it starts.
const CHECK_WAIT: Duration = Duration::from_secs(30);
/// What a check sends in place of the DMP and the changes.
const CHECK_MESSAGE: &str = "Nothing changed. This request only checks that the API takes the \
                             model, its effort and the tools.";
/// The most characters of what an API answered that a trace, an error or a check keeps. A
/// gateway may answer with a whole web page.
const MAX_ANSWER: usize = 1_000;

pub struct ModelReviewer {
    client: Client,
    choice: Mutex<ModelChoice>,
    choice_changed: Arc<Notify>,
    /// The models the API asked to send `allowed_openai_params` with an effort for. LiteLLM
    /// asks for each model it does not know to take an effort, and the field would make it
    /// pass an effort on raw to one it does know, such as Anthropic's, which refuses it.
    allowing_effort: Mutex<HashSet<String>>,
    /// Kept to hide it in what a check or a review reports, since an API may repeat a key it
    /// refuses.
    api_key: Option<String>,
    /// Kept to say how long the API had when the client gives up on a request.
    request_timeout: Duration,
    review_timeout: Duration,
}

/// What the API made of a model and effort when a check asked it once, as a review would.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChoiceCheck {
    Accepted,
    /// The API refused the request with a 4xx status other than 408 Request Timeout, 409
    /// Conflict and 429 Too Many Requests, and said this.
    Refused(String),
    /// The check could not tell, for this reason, such as an API that could not be reached,
    /// answered that it is busy with 408, 409 or 429, or failed on its side.
    Unknown(String),
}

impl ModelReviewer {
    pub fn new(api: &Api, choice: ModelChoice) -> Result<Self> {
        Self::with_timeouts(api, choice, REQUEST_TIMEOUT, REVIEW_TIMEOUT)
    }

    /// A model reviewer that gives up on a request after `request` and on a review after `review`.
    pub(crate) fn with_timeouts(
        api: &Api,
        choice: ModelChoice,
        request: Duration,
        review: Duration,
    ) -> Result<Self> {
        Ok(Self {
            client: openai_compatible(api, request)?,
            choice: Mutex::new(choice),
            choice_changed: Arc::default(),
            allowing_effort: Mutex::default(),
            api_key: api.key().map(str::to_string),
            request_timeout: request,
            review_timeout: review,
        })
    }

    pub fn choice(&self) -> ModelChoice {
        self.choice
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub fn set_choice(&self, choice: ModelChoice) {
        *self.choice.lock().unwrap_or_else(PoisonError::into_inner) = choice;
        self.choice_changed.notify_one();
    }

    /// Notified each time a model and effort are chosen, also the same ones again, which is the
    /// one way to say that a refusal may be over.
    pub fn choice_changed(&self) -> Arc<Notify> {
        self.choice_changed.clone()
    }

    /// Talks with the model about the changes until it hands in a verdict.
    async fn converse(
        &self,
        input: &Input<'_>,
        choice: &ModelChoice,
        trace: &(dyn Fn(Trace) + Sync),
    ) -> Result<Verdict> {
        // Once, so that the first message and `list_changes` agree on what is gone. Looking at
        // every path of a large set can block, such as on a network drive, and on the runtime
        // it would keep the review's timeout from firing.
        let (root, changes) = (input.root.to_path_buf(), input.changes.to_vec());
        let gone = tokio::task::spawn_blocking(move || prompt::gone(&root, &changes)).await?;
        let about_changes = prompt::about_changes(input.changes, input.since_last_run, &gone);
        let lines = input
            .changes
            .iter()
            .map(|change| prompt::line(change, &gone))
            .collect();
        let tools = Arc::new(Tools::new(input.root, input.filter.clone(), lines)?);
        let definitions = definitions();
        trace(Trace::Setup {
            system: SYSTEM_PROMPT.to_string(),
            dmp: input.dmp.to_string(),
            tools: definitions
                .iter()
                .map(|tool| tool.name.to_string())
                .collect(),
        });
        trace(Trace::Model(choice.clone()));
        trace(Trace::Prompt(about_changes.clone()));
        let first = prompt::first_message(input.dmp, &about_changes);
        let mut request = ChatRequest::new(vec![ChatMessage::user(first)])
            .with_system(SYSTEM_PROMPT)
            .with_tools(definitions);
        let options = options(&choice.effort);

        for turn in 1..=MAX_TURNS {
            let (response, elapsed) = self
                .ask(&choice.model, &request, &options, turn, trace)
                .await?;
            let calls: Vec<_> = response.tool_calls().into_iter().cloned().collect();
            trace(Trace::Reply {
                turn,
                reasoning: response.reasoning_content.clone(),
                texts: response.texts().into_iter().map(str::to_string).collect(),
                calls: calls
                    .iter()
                    .map(|call| (call.fn_name.clone(), call.fn_arguments.clone()))
                    .collect(),
                stop_reason: response.stop_reason.as_ref().map(|r| r.raw().to_string()),
                tokens_in: response.usage.prompt_tokens,
                tokens_out: response.usage.completion_tokens,
                elapsed_ms: millis(elapsed),
            });
            request = request.append_message(ChatMessage::assistant(response.content));
            if calls.is_empty() {
                let nudge = "Please finish by calling report_verdict.";
                trace(Trace::Sent(nudge.to_string()));
                request = request.append_message(ChatMessage::user(nudge));
                continue;
            }
            for call in calls {
                let result = if call.fn_name == "report_verdict" {
                    match serde_json::from_value(call.fn_arguments.clone()) {
                        Ok(verdict) => return Ok(verdict),
                        Err(e) => Err(format!("invalid verdict: {e}")),
                    }
                } else {
                    // The tools read the disk, which can block, such as on a network drive.
                    let tools = tools.clone();
                    let (name, arguments) = (call.fn_name.clone(), call.fn_arguments.clone());
                    tokio::task::spawn_blocking(move || tools.call(&name, &arguments))
                        .await
                        .unwrap_or_else(|e| Err(e.to_string()))
                };
                let failed = result.is_err();
                let output = result.unwrap_or_else(|e| format!("error: {e}"));
                trace(Trace::ToolResult {
                    name: call.fn_name.clone(),
                    output: output.clone(),
                    failed,
                });
                request = request.append_message(ToolResponse::new(call.call_id, output));
            }
        }
        bail!("the model gave no verdict after {MAX_TURNS} replies")
    }

    /// Asks the API once as a review would, with the system prompt, the tools and the effort of
    /// `choice` but at most one token of output, so that a model or effort it refuses shows when
    /// it is chosen instead of failing every review.
    pub async fn try_choice(&self, choice: &ModelChoice) -> ChoiceCheck {
        let request = ChatRequest::new(vec![ChatMessage::user(CHECK_MESSAGE)])
            .with_system(SYSTEM_PROMPT)
            .with_tools(definitions());
        let options = options(&choice.effort);
        let asked = async {
            let limited = options.clone().with_max_tokens(1);
            match checked(
                self.send(&choice.model, &request, &limited, 1, &|_| {})
                    .await,
            ) {
                // The API may refuse the limit itself, such as OpenAI's newer reasoning models the
                // `max_tokens` that genai sends for model names it does not know, so only a request
                // without it can show a refusal of the model or effort. An API refuses before the
                // model writes anything, so the second request costs tokens only when the limit
                // was what it refused.
                ChoiceCheck::Refused(_) => checked(
                    self.send(&choice.model, &request, &options, 1, &|_| {})
                        .await,
                ),
                answered => answered,
            }
        };
        let check = tokio::time::timeout(CHECK_WAIT, asked)
            .await
            .unwrap_or_else(|_| {
                ChoiceCheck::Unknown(format!(
                    "the API did not answer within {} s",
                    CHECK_WAIT.as_secs()
                ))
            });
        match check {
            ChoiceCheck::Accepted => ChoiceCheck::Accepted,
            ChoiceCheck::Refused(message) => ChoiceCheck::Refused(self.reportable(message)),
            ChoiceCheck::Unknown(why) => ChoiceCheck::Unknown(self.reportable(why)),
        }
    }

    /// `text`, from the API or about it, without the API key and cut to `MAX_ANSWER`
    /// characters. The key goes first, so that the cut cannot leave part of it.
    fn reportable(&self, text: String) -> String {
        let text = secret::hide(text, self.api_key.as_deref());
        match text.char_indices().nth(MAX_ANSWER) {
            Some((end, _)) => format!("{}…", &text[..end]),
            None => text,
        }
    }

    /// Sends `request` and gives back the reply with how long it took. After a failure that may
    /// go away, waits as long as the API asks and sends it again, and when the reply cannot be
    /// read, sends it again at once.
    async fn ask(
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
    async fn send(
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

impl Reviewer for ModelReviewer {
    fn review<'a>(
        &'a self,
        input: &'a Input<'a>,
        trace: &'a (dyn Fn(Trace) + Sync),
    ) -> ReviewFuture<'a> {
        Box::pin(async move {
            let choice = self.choice();
            let reviewed = self.converse(input, &choice, trace);
            match tokio::time::timeout(self.review_timeout, reviewed).await {
                Ok(reviewed) => reviewed,
                Err(_) => {
                    let why = format!(
                        "the model {} gave no verdict within {}",
                        choice.model,
                        spoken(self.review_timeout)
                    );
                    trace(Trace::Failed(why.clone()));
                    Err(anyhow!(why))
                }
            }
        })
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

/// What the answer to a check says of the model and effort.
fn checked(answer: genai::Result<(ChatResponse, Duration)>) -> ChoiceCheck {
    match answer {
        Ok(_) => ChoiceCheck::Accepted,
        Err(e) => match classify(&e) {
            // genai could not read a reply that came with a success status, which a reply cut off
            // after one token, such as in the middle of a tool call, need not be.
            Failure::Unreadable => ChoiceCheck::Accepted,
            Failure::Refused { body, .. } => ChoiceCheck::Refused(message(&body)),
            _ => ChoiceCheck::Unknown(why_failed(&e)),
        },
    }
}

/// The options of every request: the tools at the model's choice and the effort.
fn options(effort: &Effort) -> ChatOptions {
    // genai knows only a fixed list of efforts, and without one in the options it reads one from
    // the end of the model name, so that `qwen3-max` would go out as `qwen3` at effort `max`. A
    // budget stops that and adds nothing to an OpenAI request, so the effort goes in as given
    // through the extra body. For a model name it reads as GPT-5.6 or later, genai also adds
    // `prompt_cache_options`, which only OpenAI's own API knows, unless the options ask for a
    // cache. A five-minute one stops that and adds nothing to an OpenAI request either.
    let options = ChatOptions::default()
        .with_tool_choice(ToolChoice::Auto)
        .with_reasoning_effort(ReasoningEffort::Budget(0))
        .with_cache_control(CacheControl::Ephemeral5m);
    match effort.sent() {
        Some(effort) => options.with_extra_body(json!({ "reasoning_effort": effort })),
        None => options,
    }
}

/// The tools the model may call, the verdict last.
fn definitions() -> Vec<Tool> {
    let mut definitions = Tools::definitions();
    definitions.push(verdict_tool());
    definitions
}

/// `duration` as a message says it, in minutes when it is a whole number of them.
pub fn spoken(duration: Duration) -> String {
    match duration.as_secs() {
        seconds if seconds >= 120 && seconds % 60 == 0 => format!("{} minutes", seconds / 60),
        seconds => format!("{seconds} s"),
    }
}

fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

/// `options` with the field that lets LiteLLM pass the effort on to a model it does not know to
/// take one.
fn with_effort_allowed(options: &ChatOptions) -> ChatOptions {
    let mut body = options.extra_body.clone().unwrap_or_else(|| json!({}));
    body["allowed_openai_params"] = json!(["reasoning_effort"]);
    options.clone().with_extra_body(body)
}

fn verdict_tool() -> Tool {
    Tool::new("report_verdict")
        .with_description("Hand in the verdict. Ends the review.")
        .with_schema(json!({
            "type": "object",
            "properties": {
                "contradicts": {
                    "type": "boolean",
                    "description": "Whether the changes contradict the DMP."
                },
                "dmp_field": {
                    "type": "string",
                    "description": "If they do: the DMP field they contradict, e.g. `dataset[0].personal_data`."
                },
                "explanation": {
                    "type": "string",
                    "description": "One or two sentences for the researcher."
                }
            },
            "required": ["contradicts", "explanation"]
        }))
}

#[cfg(test)]
mod tests {
    use std::fs;

    use serde_json::Value;

    use super::*;
    use crate::testing::{
        EFFORT_NOT_ALLOWED, EFFORT_REFUSED, Reply, api, asking_to_wait, bad_request, cut_off,
        failure, fake_model, hang_up, no_answer, one_token, page, redirect, too_many_requests,
        tool_call,
    };
    use crate::watcher::{Change, Filter};

    fn input<'a>(root: &'a std::path::Path, dmp: &'a str, changes: &'a [Change]) -> Input<'a> {
        Input {
            root,
            // Leaked, so that a test can build its input in the call that takes it.
            filter: Box::leak(Box::new(Filter::new(root).unwrap())),
            dmp,
            changes,
            since_last_run: false,
        }
    }

    fn reviewer(url: String) -> ModelReviewer {
        ModelReviewer::new(
            &api(&url, Some("sk-test")),
            ModelChoice {
                model: "test".to_string(),
                effort: "low".parse().unwrap(),
            },
        )
        .unwrap()
    }

    #[tokio::test]
    async fn runs_tools_until_the_model_reports_a_verdict() {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir(root.path().join("data")).unwrap();
        fs::write(root.path().join("data/patients.csv"), "name,diagnosis\n").unwrap();
        let (endpoint, server) = fake_model(vec![
            tool_call("read_file", json!({ "path": "data/patients.csv" })),
            tool_call(
                "report_verdict",
                json!({
                    "contradicts": true,
                    "dmp_field": "dataset[0].personal_data",
                    "explanation": "Patient names, but the DMP says no personal data."
                }),
            ),
        ]);
        let reviewer = reviewer(endpoint);

        let traces = Mutex::new(Vec::new());
        let verdict = reviewer
            .review(
                &input(
                    root.path(),
                    r#"{"dmp": {"dataset": [{"personal_data": "no"}]}}"#,
                    &[Change::Created("data/patients.csv".into())],
                ),
                &|trace| traces.lock().unwrap().push(trace),
            )
            .await
            .unwrap();

        assert!(verdict.contradicts);
        assert_eq!(
            verdict.dmp_field.as_deref(),
            Some("dataset[0].personal_data")
        );
        let requests = server.join().unwrap();
        let (head, body) = &requests[0];
        assert!(head.starts_with("POST /v1/chat/completions "), "{head}");
        assert!(head.contains("authorization: Bearer sk-test"), "{head}");
        assert_eq!(body["reasoning_effort"], "low");
        assert_eq!(body["allowed_openai_params"], Value::Null);
        let first = body.to_string();
        assert!(first.contains("created: data/patients.csv"), "{first}");
        let messages = requests[1].1["messages"].as_array().unwrap();
        let tool_message = messages.iter().find(|m| m["role"] == "tool").unwrap();
        assert_eq!(tool_message["content"], "name,diagnosis\n");

        let traces = traces.into_inner().unwrap();
        let (Trace::Setup { system, dmp, .. }, Trace::Prompt(about_changes)) =
            (&traces[0], &traces[2])
        else {
            panic!("no setup and prompt first: {traces:?}");
        };
        assert_eq!(body["messages"][0]["content"], json!(system));
        assert_eq!(
            body["messages"][1]["content"],
            json!(prompt::first_message(dmp, about_changes))
        );
        let kinds: Vec<String> = traces
            .iter()
            .map(|trace| match trace {
                Trace::DmpVersion(version) => format!("DMP {}", version.hash),
                Trace::Setup { tools, .. } => format!("setup with {}", tools.join(", ")),
                Trace::Model(choice) => format!("model {}", choice.model),
                Trace::Prompt(text) => format!("prompt {}", text.lines().nth(1).unwrap_or("")),
                Trace::Sent(text) => format!("sent {text}"),
                Trace::Request { turn } => format!("request {turn}"),
                Trace::RateLimited { turn, .. } => format!("request {turn} rate limited"),
                Trace::Retrying { turn, .. } => format!("request {turn} goes again"),
                Trace::EffortNotAllowed { turn, .. } => format!("request {turn} effort refused"),
                Trace::Reply { turn, calls, .. } => format!("reply {turn}: {}", calls[0].0),
                Trace::ToolResult { name, output, .. } => format!("{name}: {output}"),
                Trace::Failed(e) => format!("failed: {e}"),
            })
            .collect();
        assert_eq!(
            kinds,
            [
                "setup with list_changes, list_dir, read_file, report_verdict",
                "model test",
                "prompt created: data/patients.csv",
                "request 1",
                "reply 1: read_file",
                "read_file: name,diagnosis\n",
                "request 2",
                "reply 2: report_verdict",
            ]
        );
    }

    #[tokio::test]
    async fn sends_the_model_and_the_effort_by_the_names_given() {
        let root = tempfile::tempdir().unwrap();
        let mut bodies = Vec::new();
        for effort in ["default", "ultra"] {
            let (url, server) = fake_model(vec![verdict()]);
            let reviewer = ModelReviewer::new(
                &api(&url, None),
                ModelChoice {
                    model: "qwen3-max".to_string(),
                    effort: effort.parse().unwrap(),
                },
            )
            .unwrap();
            reviewer
                .review(&input(root.path(), "{}", &[]), &|_| {})
                .await
                .unwrap();
            let mut body = server.join().unwrap().remove(0).1;
            body.as_object_mut().unwrap().retain(|key, _| {
                ["model", "reasoning_effort", "allowed_openai_params"].contains(&key.as_str())
            });
            bodies.push(body);
        }

        assert_eq!(
            bodies,
            [
                json!({ "model": "qwen3-max" }),
                json!({ "model": "qwen3-max", "reasoning_effort": "ultra" }),
            ]
        );
    }

    #[tokio::test]
    async fn sends_newer_gpt_models_only_the_fields_any_compatible_api_takes() {
        let root = tempfile::tempdir().unwrap();
        let (url, server) = fake_model(vec![verdict()]);
        let reviewer = ModelReviewer::new(
            &api(&url, None),
            ModelChoice {
                model: "gpt-5.6".to_string(),
                effort: Effort::default(),
            },
        )
        .unwrap();

        reviewer
            .review(&input(root.path(), "{}", &[]), &|_| {})
            .await
            .unwrap();

        let body = server.join().unwrap().remove(0).1;
        let mut fields: Vec<&str> = body
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        fields.sort_unstable();
        assert_eq!(
            fields,
            ["messages", "model", "stream", "tool_choice", "tools"]
        );
    }

    #[tokio::test]
    async fn marks_the_tool_calls_that_fail() {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("log.txt"), "error: disk full\n").unwrap();
        let (endpoint, server) = fake_model(vec![
            tool_call("read_file", json!({ "path": "log.txt" })),
            tool_call("read_flie", json!({ "path": "log.txt" })),
            tool_call("report_verdict", json!({ "contradicts": "no" })),
            tool_call(
                "report_verdict",
                json!({ "contradicts": false, "explanation": "A log file." }),
            ),
        ]);

        let traces = Mutex::new(Vec::new());
        reviewer(endpoint)
            .review(
                &input(root.path(), "{}", &[Change::Created("log.txt".into())]),
                &|trace| traces.lock().unwrap().push(trace),
            )
            .await
            .unwrap();

        server.join().unwrap();
        let results: Vec<(String, String, bool)> = traces
            .into_inner()
            .unwrap()
            .into_iter()
            .filter_map(|trace| match trace {
                Trace::ToolResult {
                    name,
                    output,
                    failed,
                } => Some((name, output, failed)),
                _ => None,
            })
            .collect();
        assert_eq!(
            results,
            [
                ("read_file".into(), "error: disk full\n".into(), false),
                (
                    "read_flie".into(),
                    "error: unknown tool `read_flie`".into(),
                    true
                ),
                (
                    "report_verdict".into(),
                    "error: invalid verdict: invalid type: string \"no\", expected a boolean"
                        .into(),
                    true
                ),
            ]
        );
    }

    #[tokio::test]
    async fn sends_a_long_change_set_per_folder() {
        let root = tempfile::tempdir().unwrap();
        let (endpoint, server) = fake_model(vec![tool_call(
            "report_verdict",
            json!({ "contradicts": false, "explanation": "Survey answers, as planned." }),
        )]);
        let changes: Vec<Change> = (0..60)
            .map(|i| Change::Created(format!("data/raw/{i}.csv").into()))
            .collect();

        reviewer(endpoint)
            .review(&input(root.path(), "{}", &changes), &|_| {})
            .await
            .unwrap();

        let body = &server.join().unwrap()[0].1;
        let prompt = body["messages"][1]["content"].as_str().unwrap();
        assert!(
            prompt.ends_with(
                "What changed in the project folder:\n\
                 created: 60 paths under data/raw/\n\n\
                 There were too many changes to name each path here. list_changes names \
                 each of them, a page at a time."
            ),
            "{prompt}"
        );
    }

    #[tokio::test]
    async fn lists_every_change_of_a_long_set_page_by_page() {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir_all(root.path().join("data/raw")).unwrap();
        let changes: Vec<Change> = (0..300)
            .map(|i| Change::Created(format!("data/raw/{i:03}.csv").into()))
            .collect();
        // All but the last, which is gone by the time of the review.
        for change in &changes[..299] {
            fs::write(root.path().join(change.path()), "id\n").unwrap();
        }
        let (endpoint, server) = fake_model(vec![
            tool_call("list_changes", json!({})),
            tool_call("list_changes", json!({ "offset": 200 })),
            verdict(),
        ]);

        let traces = Mutex::new(Vec::new());
        reviewer(endpoint)
            .review(&input(root.path(), "{}", &changes), &|trace| {
                traces.lock().unwrap().push(trace);
            })
            .await
            .unwrap();

        server.join().unwrap();
        let outputs: Vec<String> = traces
            .into_inner()
            .unwrap()
            .into_iter()
            .filter_map(|trace| match trace {
                Trace::ToolResult { output, .. } => Some(output),
                _ => None,
            })
            .collect();
        let mut lines: Vec<String> = (0..299)
            .map(|i| format!("created: data/raw/{i:03}.csv"))
            .collect();
        lines.push("created: data/raw/299.csv (gone since, so it can no longer be read)".into());
        assert_eq!(
            outputs,
            [
                format!(
                    "{}\n… and 100 more: call list_changes again with offset 200 for the next page",
                    lines[..200].join("\n")
                ),
                lines[200..].join("\n"),
            ]
        );
    }

    fn verdict() -> Value {
        tool_call(
            "report_verdict",
            json!({ "contradicts": false, "explanation": "A log file." }),
        )
    }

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

    #[tokio::test]
    async fn checks_a_model_with_one_request_shaped_like_a_review() {
        let (url, server) = fake_model(vec![one_token()]);
        let reviewer = reviewer(url);

        let checked = reviewer.try_choice(&reviewer.choice()).await;

        assert_eq!(checked, ChoiceCheck::Accepted);
        let requests = server.join().unwrap();
        let body = &requests[0].1;
        assert_eq!(body["messages"][0]["content"], SYSTEM_PROMPT);
        let tools: Vec<&Value> = body["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|tool| &tool["function"]["name"])
            .collect();
        assert_eq!(
            tools,
            ["list_changes", "list_dir", "read_file", "report_verdict"]
        );
        assert_eq!(
            (
                &body["tool_choice"],
                &body["reasoning_effort"],
                &body["max_tokens"]
            ),
            (&json!("auto"), &json!("low"), &json!(1))
        );
    }

    #[tokio::test]
    async fn turns_down_an_effort_the_api_refuses_with_its_message() {
        let (url, server) = fake_model(vec![
            bad_request(EFFORT_NOT_ALLOWED),
            bad_request(EFFORT_REFUSED),
            bad_request(EFFORT_REFUSED),
        ]);
        let reviewer = reviewer(url);

        let checked = reviewer
            .try_choice(&ModelChoice {
                model: "test".to_string(),
                effort: "high".parse().unwrap(),
            })
            .await;

        assert_eq!(checked, ChoiceCheck::Refused(EFFORT_REFUSED.to_string()));
        let requests = server.join().unwrap();
        let sent: Vec<(&Value, &Value, &Value)> = requests
            .iter()
            .map(|(_, body)| {
                (
                    &body["reasoning_effort"],
                    &body["allowed_openai_params"],
                    &body["max_tokens"],
                )
            })
            .collect();
        let (high, allowed, one) = (json!("high"), json!(["reasoning_effort"]), json!(1));
        assert_eq!(
            sent,
            [
                (&high, &Value::Null, &one),
                (&high, &allowed, &one),
                (&high, &allowed, &Value::Null),
            ]
        );
    }

    #[tokio::test]
    async fn hides_the_api_key_in_what_a_check_reports() {
        // A message that quotes a body escaped as JSON, which may escape any character.
        let refused =
            r"Incorrect API key provided: sk-test, or {\u0022key\u0022: \u0022\u0073k-test\u0022}.";
        let (url, _server) = fake_model(vec![bad_request(refused), bad_request(refused)]);
        let reviewer = reviewer(url);

        let checked = reviewer.try_choice(&reviewer.choice()).await;

        assert_eq!(
            checked,
            ChoiceCheck::Refused(
                r"Incorrect API key provided: [API key], or {\u0022key\u0022: \u0022[API key]\u0022}."
                    .to_string()
            )
        );
    }

    #[tokio::test]
    async fn checks_again_without_the_token_limit_when_the_api_refuses_it() {
        let (url, server) = fake_model(vec![
            bad_request(
                "Unsupported parameter: 'max_tokens' is not supported with this model. Use \
                 'max_completion_tokens' instead.",
            ),
            one_token().into(),
        ]);
        let reviewer = reviewer(url);

        let checked = reviewer.try_choice(&reviewer.choice()).await;

        assert_eq!(checked, ChoiceCheck::Accepted);
        let requests = server.join().unwrap();
        let limits: Vec<&Value> = requests
            .iter()
            .map(|(_, body)| &body["max_tokens"])
            .collect();
        assert_eq!(limits, [&json!(1), &Value::Null]);
    }

    #[tokio::test]
    async fn cannot_tell_when_the_api_cannot_be_reached_is_busy_or_fails() {
        // A port that was just free, so the API cannot be reached.
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let unreachable = reviewer(format!("http://127.0.0.1:{port}/v1"));
        let mut answers = vec![unreachable.try_choice(&unreachable.choice()).await];
        for reply in [
            failure("408 Request Timeout", "The gateway timed out."),
            failure("409 Conflict", "No replica is free."),
            too_many_requests(None, "Rate limit exceeded."),
            failure("503 Service Unavailable", "The model is loading."),
        ] {
            let (url, _server) = fake_model(vec![reply]);
            let reviewer = reviewer(url);
            answers.push(reviewer.try_choice(&reviewer.choice()).await);
        }

        assert!(
            matches!(&answers[0], ChoiceCheck::Unknown(why) if why.starts_with(&format!(
                "could not reach the API: error sending request for url \
                 (http://127.0.0.1:{port}/v1/chat/completions)"
            ))),
            "{answers:?}"
        );
        // Another request would find no API, so these are the answers to the first.
        assert_eq!(
            answers[1..],
            [
                ChoiceCheck::Unknown(
                    "the API answered 408 Request Timeout: The gateway timed out.".to_string()
                ),
                ChoiceCheck::Unknown(
                    "the API answered 409 Conflict: No replica is free.".to_string()
                ),
                ChoiceCheck::Unknown(
                    "the API answered 429 Too Many Requests: Rate limit exceeded.".to_string()
                ),
                ChoiceCheck::Unknown(
                    "the API answered 503 Service Unavailable: The model is loading.".to_string()
                ),
            ]
        );
    }
}
