mod retry;

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use anyhow::{Result, anyhow, bail};
use genai::Client;
use genai::chat::{
    CacheControl, ChatMessage, ChatOptions, ChatRequest, ChatResponse, ReasoningEffort, Tool,
    ToolChoice, ToolResponse,
};
use serde_json::json;
use tokio::sync::Notify;

use super::prompt::{self, SYSTEM_PROMPT};
use super::provider::{Api, Failure, classify, message, openai_compatible, why_failed};
use super::reviewer::{Input, ReviewFuture, Reviewer, TooSlow};
use super::secret;
use super::tools::Tools;
use super::{Trace, Verdict};
use crate::model::{Effort, ModelChoice};
use crate::{millis, spoken};

/// The name the log gives the model's review, which is the last step of every review.
pub const MODEL_STEP: &str = "model";

const MAX_TURNS: usize = 12;
/// How long a review may take, with the waits before a request goes again. Reviews run one after
/// another, so a review that never ended would leave every later change set unreviewed. A request
/// gets all of the time left, since without streaming a model that still reasons looks the same
/// as an API that hangs, and one reply at a high effort can take more than 5 minutes.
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
        Self::with_review_timeout(api, choice, REVIEW_TIMEOUT)
    }

    pub(crate) fn with_review_timeout(
        api: &Api,
        choice: ModelChoice,
        review: Duration,
    ) -> Result<Self> {
        Ok(Self {
            client: openai_compatible(api)?,
            choice: Mutex::new(choice),
            choice_changed: Arc::default(),
            allowing_effort: Mutex::default(),
            api_key: api.key().map(str::to_string),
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
                    match serde_json::from_value::<Verdict>(call.fn_arguments.clone()) {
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
}

impl Reviewer for ModelReviewer {
    fn review<'a>(
        &'a self,
        input: &'a Input<'a>,
        trace: &'a (dyn Fn(Trace) + Sync),
    ) -> ReviewFuture<'a> {
        Box::pin(async move {
            let choice = self.choice();
            // Whether the last thing the review did was to send a request, which the model was
            // then still answering, rather than to wait before one goes again.
            let asking = AtomicBool::new(false);
            let noting = |event: Trace| {
                asking.store(matches!(event, Trace::Request { .. }), Ordering::Relaxed);
                trace(event);
            };
            let reviewed = self.converse(input, &choice, &noting);
            match tokio::time::timeout(self.review_timeout, reviewed).await {
                Ok(reviewed) => reviewed,
                Err(_) => {
                    let why = format!(
                        "the model {} gave no verdict within {}",
                        choice.model,
                        spoken(self.review_timeout)
                    );
                    trace(Trace::Failed(why.clone()));
                    if asking.load(Ordering::Relaxed) {
                        Err(anyhow::Error::new(TooSlow(why)))
                    } else {
                        Err(anyhow!(why))
                    }
                }
            }
        })
    }
}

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

fn definitions() -> Vec<Tool> {
    let mut definitions = Tools::definitions();
    definitions.push(verdict_tool());
    definitions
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
                "updates": {
                    "type": "array",
                    "description": "If they do: one update for each DMP statement they contradict.",
                    "items": {
                        "type": "object",
                        "properties": {
                            "field": {
                                "type": "string",
                                "description": "The DMP field, e.g. `dataset[0].personal_data`."
                            },
                            "value": {
                                "description": "The JSON value the field should hold so that the DMP describes the folder again, e.g. `\"yes\"`."
                            }
                        },
                        "required": ["field", "value"]
                    }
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
mod fixtures {
    use std::path::Path;
    use std::sync::Mutex;

    use anyhow::Result;
    use serde_json::{Value, json};

    use super::ModelReviewer;
    use crate::model::ModelChoice;
    use crate::review::{Input, Reviewer, Trace, Verdict};
    use crate::testing::{api, tool_call};
    use crate::watcher::{Change, Filter};

    pub(super) fn reviewer(url: String) -> ModelReviewer {
        ModelReviewer::new(
            &api(&url, Some("sk-test")),
            ModelChoice {
                model: "test".to_string(),
                effort: "low".parse().unwrap(),
            },
        )
        .unwrap()
    }

    pub(super) async fn traced(
        reviewer: &ModelReviewer,
        root: &Path,
        dmp: &str,
        changes: &[Change],
    ) -> (Result<Verdict>, Vec<Trace>) {
        let filter = Filter::new(root).unwrap();
        let input = Input {
            root,
            filter: &filter,
            dmp,
            changes,
            since_last_run: false,
        };
        let traces = Mutex::new(Vec::new());
        let reviewed = reviewer
            .review(&input, &|trace| traces.lock().unwrap().push(trace))
            .await;
        (reviewed, traces.into_inner().unwrap())
    }

    pub(super) fn verdict() -> Value {
        tool_call(
            "report_verdict",
            json!({ "contradicts": false, "explanation": "A log file." }),
        )
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use serde_json::Value;

    use super::fixtures::{reviewer, traced, verdict};
    use super::*;
    use crate::review::Update;
    use crate::testing::{
        EFFORT_NOT_ALLOWED, EFFORT_REFUSED, api, bad_request, failure, fake_model, one_token,
        too_many_requests, tool_call,
    };
    use crate::watcher::Change;

    #[tokio::test]
    async fn drops_the_updates_of_a_verdict_without_a_contradiction() {
        let root = tempfile::tempdir().unwrap();
        let (endpoint, server) = fake_model(vec![tool_call(
            "report_verdict",
            json!({
                "contradicts": false,
                "updates": [{ "field": "dataset[0].personal_data", "value": "no" }],
                "explanation": "A log file."
            }),
        )]);

        let changes = [Change::Created("log.txt".into())];
        let (verdict, _) = traced(&reviewer(endpoint), root.path(), "{}", &changes).await;

        server.join().unwrap();
        assert_eq!(
            verdict.unwrap(),
            Verdict {
                contradicts: false,
                updates: Vec::new(),
                explanation: "A log file.".to_string(),
            }
        );
    }

    #[tokio::test]
    async fn reads_null_updates_as_none() {
        let root = tempfile::tempdir().unwrap();
        let (endpoint, server) = fake_model(vec![tool_call(
            "report_verdict",
            json!({ "contradicts": true, "updates": null, "explanation": "Patient names." }),
        )]);

        let changes = [Change::Created("patients.csv".into())];
        let (verdict, _) = traced(&reviewer(endpoint), root.path(), "{}", &changes).await;

        server.join().unwrap();
        assert_eq!(
            verdict.unwrap(),
            Verdict {
                contradicts: true,
                updates: Vec::new(),
                explanation: "Patient names.".to_string(),
            }
        );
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
                    "updates": [
                        { "field": "dataset[0].personal_data", "value": "yes" },
                        { "field": "dataset[1]", "value": { "title": "Patients" } }
                    ],
                    "explanation": "Patient names, but the DMP says no personal data."
                }),
            ),
        ]);
        let reviewer = reviewer(endpoint);

        let (verdict, traces) = traced(
            &reviewer,
            root.path(),
            r#"{"dmp": {"dataset": [{"personal_data": "no"}]}}"#,
            &[Change::Created("data/patients.csv".into())],
        )
        .await;
        let verdict = verdict.unwrap();

        assert!(verdict.contradicts);
        assert_eq!(
            verdict.updates,
            [
                Update {
                    field: "dataset[0].personal_data".to_string(),
                    value: json!("yes"),
                },
                Update {
                    field: "dataset[1]".to_string(),
                    value: json!({ "title": "Patients" }),
                },
            ]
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
            traced(&reviewer, root.path(), "{}", &[]).await.0.unwrap();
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

        traced(&reviewer, root.path(), "{}", &[]).await.0.unwrap();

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

        let changes = [Change::Created("log.txt".into())];
        let (reviewed, traces) = traced(&reviewer(endpoint), root.path(), "{}", &changes).await;

        reviewed.unwrap();
        server.join().unwrap();
        let results: Vec<(String, String, bool)> = traces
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

        traced(&reviewer(endpoint), root.path(), "{}", &changes)
            .await
            .0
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

        let (reviewed, traces) = traced(&reviewer(endpoint), root.path(), "{}", &changes).await;

        reviewed.unwrap();
        server.join().unwrap();
        let outputs: Vec<String> = traces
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
