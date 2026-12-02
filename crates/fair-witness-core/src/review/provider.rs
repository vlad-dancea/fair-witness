use std::time::Duration;

use anyhow::{Context, Result, bail};
use genai::adapter::AdapterKind;
use genai::resolver::{AuthData, Endpoint};
use genai::{Client, Headers, ModelIden, ServiceTarget, WebConfig, webc};
use reqwest::Client as HttpClient;
use reqwest::StatusCode;
use reqwest::header::RETRY_AFTER;
use serde::Deserialize;
use serde_json::Value;

use crate::net::{self, SecretUrl, WebUrl, may_go_away, retry_after};

/// How long listing the models may take.
const LIST_TIMEOUT: Duration = Duration::from_secs(15);
/// How long connecting to the API for a chat request may take.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);

/// An OpenAI-compatible API, with the key each request to it carries if it needs one.
#[derive(Clone)]
pub struct Api {
    url: WebUrl,
    key: Option<String>,
}

impl Api {
    pub fn without_key(url: WebUrl) -> Self {
        Self { url, key: None }
    }

    pub fn with_key(url: SecretUrl, key: String) -> Self {
        Self {
            url: url.into_web_url(),
            key: Some(key),
        }
    }

    pub fn url(&self) -> &WebUrl {
        &self.url
    }

    pub fn key(&self) -> Option<&str> {
        self.key.as_deref()
    }
}

pub async fn list_models(api: &Api) -> Result<Vec<String>> {
    #[derive(Deserialize)]
    struct Models {
        data: Vec<Model>,
    }
    #[derive(Deserialize)]
    struct Model {
        id: String,
    }

    let url = api.url.as_str();
    // Unlike DAMAP's client, it follows any redirect: an API that takes no key may be on another
    // machine over plain HTTP, and reqwest drops the key on a redirect to another host or scheme.
    let http = net::for_server(
        HttpClient::builder()
            .user_agent(concat!("fair-witness/", env!("CARGO_PKG_VERSION")))
            .timeout(LIST_TIMEOUT),
        url,
    )
    .build()?;
    let url = net::under(url, "models")?;
    let mut request = http.get(&url);
    if let Some(key) = api.key() {
        request = request.bearer_auth(key);
    }
    let response = request
        .send()
        .await
        .with_context(|| format!("could not reach {url}"))?;
    let status = response.status();
    if !status.is_success() {
        bail!("{url} answered {status}; is the URL right, and the API key?");
    }
    let models: Models = response
        .json()
        .await
        .with_context(|| format!("{url} does not look like an OpenAI-compatible API"))?;
    let mut ids: Vec<String> = models.data.into_iter().map(|model| model.id).collect();
    ids.sort();
    Ok(ids)
}

pub fn openai_compatible(api: &Api, timeout: Duration) -> Result<Client> {
    let url = api.url.as_str();
    // The client genai builds by default, but for this API and with timeouts, of which genai sets
    // none.
    let web = WebConfig::default()
        .with_connect_timeout(CONNECT_TIMEOUT)
        .with_timeout(timeout);
    let http = net::for_server(web.apply_to_builder(HttpClient::builder()), url)
        .build()
        .with_context(|| format!("could not set up a client for the AI API at {url}"))?;
    // genai joins its paths to the endpoint and keeps its query.
    let endpoint = Endpoint::from_owned(net::under(url, "")?);
    let auth = match api.key.clone() {
        Some(key) => AuthData::from_single(key),
        // genai's OpenAI adapter sends `Authorization: Bearer ` even without a key, which an API
        // that takes none can refuse. The override sends the chat request to the URL genai would
        // use, without that header, the only one the adapter sets.
        None => AuthData::RequestOverride {
            url: net::under(url, "chat/completions")?,
            headers: Headers::default(),
        },
    };
    Client::builder()
        .with_reqwest(http)
        .with_service_target_resolver_fn(move |target: ServiceTarget| {
            Ok(ServiceTarget {
                endpoint: endpoint.clone(),
                auth: auth.clone(),
                model: ModelIden::new(AdapterKind::OpenAI, target.model.model_name),
            })
        })
        .build()
        .with_context(|| format!("could not set up a client for the AI API at {url}"))
}

/// What a failed request says about sending it again, read once from genai's error.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Failure {
    /// A failure that may go through when the request is sent again.
    Transient {
        /// The failure status the API answered with, if it did.
        status: Option<StatusCode>,
        /// How long the API asks to wait, if it says.
        retry_after: Option<Duration>,
        /// What the API answered with that status.
        body: String,
    },
    /// A reply with a success status that genai could not read. What the model itself writes
    /// wrong comes this way, and asked again, it usually writes it right.
    Unreadable,
    /// A 4xx status that sending the request again would not change.
    Refused {
        /// What the API answered.
        body: String,
        /// Whether it asks to name `reasoning_effort` in `allowed_openai_params`, as LiteLLM,
        /// which Aqueduct is built on, does for a model it does not know to take an effort.
        asks_to_allow_effort: bool,
    },
    Other,
}

pub(super) fn classify(error: &genai::Error) -> Failure {
    let unanswered = || Failure::Transient {
        status: None,
        retry_after: None,
        body: String::new(),
    };
    let genai::Error::WebModelCall { webc_error, .. } = error else {
        return match error {
            genai::Error::ChatResponseGeneration { .. } => Failure::Unreadable,
            _ => Failure::Other,
        };
    };
    match webc_error {
        webc::Error::ResponseFailedStatus {
            status,
            body,
            headers,
        } if may_go_away(*status) => {
            let header = headers
                .get(RETRY_AFTER)
                .and_then(|value| value.to_str().ok());
            Failure::Transient {
                status: Some(*status),
                retry_after: retry_after(header, body),
                body: body.clone(),
            }
        }
        webc::Error::ResponseFailedStatus { status, body, .. } if status.is_client_error() => {
            Failure::Refused {
                body: body.clone(),
                asks_to_allow_effort: *status == StatusCode::BAD_REQUEST && asks_for_effort(body),
            }
        }
        // Usually a proxy's error page or a reply cut off.
        webc::Error::ResponseFailedNotJson { .. }
        | webc::Error::ResponseFailedInvalidJson { .. } => unanswered(),
        // A connection that could not be made or broke off, or a request that timed out. A
        // request that cannot be built, such as with a key that cannot go in a header, or that
        // redirects in a loop, goes the same way every time.
        webc::Error::Reqwest(e) if !e.is_builder() && !e.is_redirect() => unanswered(),
        _ => Failure::Other,
    }
}

/// Whether the API took a request but did not answer it before the client's timeout.
pub fn timed_out(error: &genai::Error) -> bool {
    matches!(
        error,
        genai::Error::WebModelCall { webc_error: webc::Error::Reqwest(e), .. }
            if e.is_timeout() && !e.is_connect()
    )
}

/// Why a request failed, in one line and without the request and the full answer that genai's
/// errors hold.
pub fn why_failed(error: &genai::Error) -> String {
    let why = match error {
        genai::Error::WebModelCall { webc_error, .. } => match webc_error {
            webc::Error::ResponseFailedStatus { status, body, .. } => match message(body) {
                message if message.is_empty() => format!("the API answered {status}"),
                message => format!("the API answered {status}: {message}"),
            },
            webc::Error::ResponseFailedNotJson { content_type, .. } => {
                format!("the API answered with {content_type} instead of JSON")
            }
            webc::Error::ResponseFailedInvalidJson { cause, .. } => {
                format!("the API answered with invalid JSON: {cause}")
            }
            webc::Error::Reqwest(e) => {
                let mut why = format!("could not reach the API: {e}");
                let mut source = std::error::Error::source(e);
                while let Some(cause) = source {
                    why.push_str(&format!(": {cause}"));
                    source = cause.source();
                }
                why
            }
            e => e.to_string(),
        },
        // genai's own text quotes the whole request, with the DMP and every tool result.
        genai::Error::ChatResponseGeneration { cause, .. } => {
            format!(
                "the model's reply could not be read: {}",
                without_values(cause)
            )
        }
        e => e.to_string(),
    };
    why.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// `cause` with the values it quotes left out, since the reply that serde could not read may
/// repeat what the model read in files. serde quotes a string in double quotes, escaped as Rust
/// does, and a number, a character or a field name in backticks.
fn without_values(cause: &str) -> String {
    let mut kept = String::with_capacity(cause.len());
    let mut rest = cause;
    while let Some(at) = rest.find(['"', '`']) {
        let (before, quoted) = rest.split_at(at);
        kept.push_str(before);
        let quote = &quoted[..1];
        let Some(len) = quoted_len(quoted) else {
            // Without its end, the rest may all be the value.
            kept.push_str(&format!("{quote}…"));
            return kept;
        };
        kept.push_str(&format!("{quote}…{quote}"));
        rest = &quoted[len..];
    }
    kept.push_str(rest);
    kept
}

/// How long the quoted value at the start of `text` is, with its quotes.
fn quoted_len(text: &str) -> Option<usize> {
    let mut chars = text.char_indices();
    let (_, quote) = chars.next()?;
    while let Some((at, c)) = chars.next() {
        if c == quote {
            return Some(at + c.len_utf8());
        }
        if c == '\\' && quote == '"' {
            chars.next();
        }
    }
    None
}

/// The message in an error body, which OpenAI and the APIs like it give as
/// `{"error": {"message": "..."}}` and others in a field of its own, or else the whole body.
pub(super) fn message(body: &str) -> String {
    let parsed: Option<Value> = serde_json::from_str(body).ok();
    let message = parsed.as_ref().and_then(|body| {
        let error = body.get("error");
        [
            error.and_then(|error| error.get("message")),
            error,
            body.get("message"),
            body.get("detail"),
        ]
        .into_iter()
        .flatten()
        .find_map(Value::as_str)
    });
    message.unwrap_or(body).trim().to_string()
}

/// Whether `body` asks to send `allowed_openai_params` with `reasoning_effort` alone, the one
/// parameter the request goes again with. A request refused for others too, such as
/// `tool_choice`, would only be refused again. Gateways rename LiteLLM in their messages, as
/// Aqueduct's `aqueduct.UnsupportedParamsError` does, so only what the message asks for counts.
fn asks_for_effort(body: &str) -> bool {
    body.split_once("allowed_openai_params=[")
        .and_then(|(_, asked)| asked.split_once(']'))
        .is_some_and(|(asked, _)| {
            asked
                .split(',')
                .map(|name| name.trim().trim_matches('\''))
                .eq(["reasoning_effort"])
        })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use genai::chat::{ChatMessage, ChatRequest};

    use super::*;
    use crate::testing::{EFFORT_NOT_ALLOWED, api, fake_model, one_token};

    #[tokio::test]
    async fn lists_the_models_a_server_offers() {
        let (url, server) = fake_model(vec![json!({
            "object": "list",
            "data": [
                { "id": "qwen3:8b", "object": "model" },
                { "id": "llama3.2", "object": "model" }
            ]
        })]);

        let models = list_models(&api(&format!("{url}/"), Some("sk-test")))
            .await
            .unwrap();

        assert_eq!(models, ["llama3.2", "qwen3:8b"]);
        let (head, _) = &server.join().unwrap()[0];
        assert!(head.starts_with("GET /v1/models "), "{head}");
        assert!(head.contains("authorization: Bearer sk-test"), "{head}");
    }

    // Windows refuses to connect to 0.0.0.0.
    #[cfg(not(windows))]
    #[tokio::test]
    async fn follows_a_redirect_from_an_api_on_another_machine() {
        use crate::testing::{Reply, redirect};

        // A proxy from the environment would get the requests to 0.0.0.0 instead of the fake API,
        // and a test cannot unset it while other tests run.
        let proxies = ["HTTP_PROXY", "http_proxy", "ALL_PROXY", "all_proxy"];
        if let Some(name) = proxies
            .into_iter()
            .find(|name| std::env::var_os(name).is_some())
        {
            eprintln!("skipped, since {name} is set");
            return;
        }
        let (url, server) = fake_model(vec![
            redirect("/v1/models/"),
            Reply::from(json!({ "object": "list", "data": [{ "id": "qwen3:8b" }] })),
        ]);
        // 0.0.0.0 reaches this machine on Linux and macOS, but fair-witness cannot tell that it
        // is not another one.
        let url = url.replace("127.0.0.1", "0.0.0.0");

        assert_eq!(list_models(&api(&url, None)).await.unwrap(), ["qwen3:8b"]);
        assert_eq!(server.join().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn sends_an_authorization_header_only_with_a_key() {
        let (url, server) = fake_model(vec![one_token(), one_token()]);
        for api_key in [Some("sk-test"), None] {
            openai_compatible(&api(&url, api_key), Duration::from_secs(10))
                .unwrap()
                .exec_chat(
                    "small",
                    ChatRequest::new(vec![ChatMessage::user("Hi")]),
                    None,
                )
                .await
                .unwrap();
        }

        let requests = server.join().unwrap();
        let heads: Vec<(&str, bool)> = requests
            .iter()
            .map(|(head, _)| {
                let line = head.lines().next().unwrap_or_default();
                (line, head.to_lowercase().contains("authorization:"))
            })
            .collect();
        assert_eq!(
            heads,
            [
                ("POST /v1/chat/completions HTTP/1.1", true),
                ("POST /v1/chat/completions HTTP/1.1", false)
            ]
        );
    }

    #[tokio::test]
    async fn sends_the_same_requests_to_addresses_read_alike() {
        let models = || json!({ "object": "list", "data": [] });
        let (url, server) = fake_model(vec![
            models(),
            one_token(),
            one_token(),
            models(),
            one_token(),
            one_token(),
        ]);
        let alike = [
            [
                format!("{url}//."),
                format!("{}/", url.replace("http", "HTTP")),
            ],
            [format!("{url}?tenant=team"), format!("{url}/?tenant=team")],
        ];

        for [one, other] in &alike {
            assert!(net::same_url(one, other), "{one} and {other}");
            list_models(&api(one, None)).await.unwrap();
            for (url, api_key) in [(one, Some("sk-test")), (other, None)] {
                openai_compatible(&api(url, api_key), Duration::from_secs(10))
                    .unwrap()
                    .exec_chat(
                        "small",
                        ChatRequest::new(vec![ChatMessage::user("Hi")]),
                        None,
                    )
                    .await
                    .unwrap();
            }
        }

        let requests = server.join().unwrap();
        let lines: Vec<&str> = requests
            .iter()
            .map(|(head, _)| head.lines().next().unwrap_or_default())
            .collect();
        assert_eq!(
            lines,
            [
                "GET /v1/models HTTP/1.1",
                "POST /v1/chat/completions HTTP/1.1",
                "POST /v1/chat/completions HTTP/1.1",
                "GET /v1/models?tenant=team HTTP/1.1",
                "POST /v1/chat/completions?tenant=team HTTP/1.1",
                "POST /v1/chat/completions?tenant=team HTTP/1.1"
            ]
        );
    }

    #[test]
    fn draws_one_line_between_failures_that_go_away_and_refusals() {
        let answered = |code, body: &str| {
            classify(&genai::Error::WebModelCall {
                model_iden: ModelIden::new(AdapterKind::OpenAI, "test"),
                webc_error: webc::Error::ResponseFailedStatus {
                    status: StatusCode::from_u16(code).unwrap(),
                    body: body.to_string(),
                    headers: Box::default(),
                },
            })
        };
        let transient = |code| Failure::Transient {
            status: Some(StatusCode::from_u16(code).unwrap()),
            retry_after: None,
            body: "No.".to_string(),
        };
        let refused = |asks_to_allow_effort| Failure::Refused {
            body: "No.".to_string(),
            asks_to_allow_effort,
        };

        for code in [408, 409, 429, 500, 501, 502, 503, 504, 599] {
            assert_eq!(answered(code, "No."), transient(code), "{code}");
        }
        for code in [400, 401, 402, 403, 404, 422] {
            assert_eq!(answered(code, "No."), refused(false), "{code}");
        }
        assert_eq!(answered(304, "No."), Failure::Other);
    }

    #[test]
    fn classifies_what_is_not_a_failure_status() {
        let web = |webc_error| genai::Error::WebModelCall {
            model_iden: ModelIden::new(AdapterKind::OpenAI, "test"),
            webc_error,
        };
        let unanswered = Failure::Transient {
            status: None,
            retry_after: None,
            body: String::new(),
        };

        let page = webc::Error::ResponseFailedNotJson {
            content_type: "text/html".to_string(),
            body: "<h1>Log in</h1>".to_string(),
        };
        let cut_off = webc::Error::ResponseFailedInvalidJson {
            body: "{".to_string(),
            cause: "EOF".to_string(),
        };
        assert_eq!(classify(&web(page)), unanswered);
        assert_eq!(classify(&web(cut_off)), unanswered);
        let unreadable = genai::Error::ChatResponseGeneration {
            model_iden: ModelIden::new(AdapterKind::OpenAI, "test"),
            request_payload: Box::default(),
            response_body: Box::default(),
            cause: "EOF".to_string(),
        };
        assert_eq!(classify(&unreadable), Failure::Unreadable);
        assert_eq!(
            classify(&genai::Error::NoChatResponse {
                model_iden: ModelIden::new(AdapterKind::OpenAI, "test"),
            }),
            Failure::Other
        );
    }

    #[test]
    fn reads_what_a_failure_asks_for_from_its_status_and_headers() {
        let status = |code, retry_after: Option<&str>, body: &str| {
            let mut headers = reqwest::header::HeaderMap::new();
            if let Some(wait) = retry_after {
                headers.insert(RETRY_AFTER, wait.parse().unwrap());
            }
            classify(&genai::Error::WebModelCall {
                model_iden: ModelIden::new(AdapterKind::OpenAI, "test"),
                webc_error: webc::Error::ResponseFailedStatus {
                    status: StatusCode::from_u16(code).unwrap(),
                    body: body.to_string(),
                    headers: Box::new(headers),
                },
            })
        };
        let effort = json!({ "error": { "message": EFFORT_NOT_ALLOWED } }).to_string();

        assert_eq!(
            status(503, Some("7"), "Back soon."),
            Failure::Transient {
                status: Some(StatusCode::SERVICE_UNAVAILABLE),
                retry_after: Some(Duration::from_secs(7)),
                body: "Back soon.".to_string(),
            }
        );
        assert_eq!(
            status(400, None, &effort),
            Failure::Refused {
                body: effort.clone(),
                asks_to_allow_effort: true,
            }
        );
        // Only a 400 asks for the effort to be allowed.
        assert_eq!(
            status(422, None, &effort),
            Failure::Refused {
                body: effort,
                asks_to_allow_effort: false,
            }
        );
    }

    #[test]
    fn sees_when_the_api_asks_to_allow_the_effort() {
        let body = |message: &str| {
            json!({ "error": { "message": message, "type": "invalid_request_error" } }).to_string()
        };
        let litellm = "litellm.UnsupportedParamsError: openai does not support parameters: \
                       ['tool_choice', 'reasoning_effort'], for model=qwen3. To drop these, set \
                       `litellm.drop_params=True` or for proxy:\n\n`litellm_settings:\n \
                       drop_params: true`\n. \n If you want to use these params dynamically \
                       send allowed_openai_params=['tool_choice', 'reasoning_effort'] in your \
                       request.";
        assert!(asks_for_effort(&body(EFFORT_NOT_ALLOWED)));
        assert!(asks_for_effort(&body(&litellm.replace(
            "'tool_choice', 'reasoning_effort'",
            "'reasoning_effort'"
        ))));
        assert!(!asks_for_effort(&body(litellm)));
        assert!(!asks_for_effort(&body(
            &litellm.replace("'tool_choice', 'reasoning_effort'", "'tool_choice'")
        )));
        assert!(!asks_for_effort(&body(
            "Unrecognized request argument supplied: allowed_openai_params"
        )));
        assert!(!asks_for_effort(&body(
            "openai does not support parameters: ['reasoning_effort']"
        )));
    }
}
