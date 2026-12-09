//! A fake model that answers like an OpenAI-compatible API, a fake DAMAP and `GitRepo`, which builds
//! a git repository with the git binary, for tests here and in the crates that enable the `testing`
//! feature.

use std::ffi::OsStr;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::sync::mpsc::Receiver;
use std::thread;

use serde_json::{Value, json};

use crate::dmp::{Dmp, DmpOrigin, RdaDmp};
use crate::history;
use crate::net::WebUrl;
use crate::review::Api;

/// The head and the body of a request the fake model received, as JSON or else as a string,
/// such as for a form.
pub type Request = (String, Value);

pub fn api(url: &str, key: Option<&str>) -> Api {
    let url = WebUrl::parse(url).unwrap();
    match key {
        Some(key) => Api::with_key(url.for_secrets().unwrap(), key.to_string()),
        None => Api::without_key(url),
    }
}

/// A reply in which the model calls the tool `name` with `arguments`.
pub fn tool_call(name: &str, arguments: Value) -> Value {
    json!({
        "id": "chatcmpl-1",
        "object": "chat.completion",
        "model": "test",
        "choices": [{
            "index": 0,
            "finish_reason": "tool_calls",
            "message": {
                "role": "assistant",
                "content": null,
                "tool_calls": [{
                    "id": format!("call_{name}"),
                    "type": "function",
                    "function": { "name": name, "arguments": arguments.to_string() }
                }]
            }
        }],
        "usage": { "prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2 }
    })
}

/// A reply cut off at the token limit after one token, as the check of a model gets it.
pub fn one_token() -> Value {
    json!({
        "id": "chatcmpl-1",
        "object": "chat.completion",
        "model": "test",
        "choices": [{
            "index": 0,
            "finish_reason": "length",
            "message": { "role": "assistant", "content": "Nothing" }
        }],
        "usage": { "prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2 }
    })
}

/// What the fake model answers to one request.
pub struct Reply {
    /// `None` to hang up without answering.
    status: Option<&'static str>,
    headers: String,
    content_type: &'static str,
    body: String,
    /// Whether it keeps the connection open without answering.
    silent: bool,
    /// Holds the reply back until it gets a message or its sender is dropped.
    held: Option<Receiver<()>>,
}

impl Reply {
    /// What it answers with, as the API would send it.
    pub fn body(&self) -> &str {
        &self.body
    }
}

impl From<Value> for Reply {
    fn from(body: Value) -> Self {
        answer("200 OK", body)
    }
}

/// An answer with `status`, such as `400 Bad Request`, and the JSON `body`.
pub fn answer(status: &'static str, body: Value) -> Reply {
    Reply {
        status: Some(status),
        headers: String::new(),
        content_type: "application/json",
        body: body.to_string(),
        silent: false,
        held: None,
    }
}

/// A web page with `status`, as a proxy in front of a server answers when it cannot reach it.
pub fn page(status: &'static str, html: &str) -> Reply {
    Reply {
        content_type: "text/html",
        body: html.to_string(),
        ..answer(status, Value::Null)
    }
}

/// JSON cut off in the middle, with a success status.
pub fn cut_off() -> Reply {
    Reply {
        body: r#"{"id": "chatcmpl-1", "choi"#.to_string(),
        ..answer("200 OK", Value::Null)
    }
}

/// Closes the connection after reading the request, without answering.
pub(crate) fn hang_up() -> Reply {
    Reply {
        status: None,
        ..answer("200 OK", Value::Null)
    }
}

/// No answer, as from a stuck API that takes the request and keeps the connection open.
pub fn no_answer() -> Reply {
    Reply {
        silent: true,
        ..answer("200 OK", Value::Null)
    }
}

/// `reply`, sent only once `release` gets a message or its sender is dropped, as a model
/// that takes its time answers.
pub fn held(reply: impl Into<Reply>, release: Receiver<()>) -> Reply {
    Reply {
        held: Some(release),
        ..reply.into()
    }
}

/// `reply` with a `Retry-After` header that asks to wait `wait`.
pub fn asking_to_wait(wait: &str, reply: Reply) -> Reply {
    Reply {
        headers: format!("Retry-After: {wait}\r\n"),
        ..reply
    }
}

/// A refusal with 429 Too Many Requests and `message` in the body, as Aqueduct sends it, with a
/// `Retry-After` header if given.
pub fn too_many_requests(retry_after: Option<&str>, message: &str) -> Reply {
    Reply {
        headers: retry_after.map_or(String::new(), |wait| format!("Retry-After: {wait}\r\n")),
        ..answer(
            "429 Too Many Requests",
            json!({ "error": { "message": message, "type": "rate_limit_error" } }),
        )
    }
}

/// What Aqueduct answered on 2026-10-25, with 400 Bad Request, to a request with an effort but
/// without `allowed_openai_params`.
pub const EFFORT_NOT_ALLOWED: &str = "aqueduct.UnsupportedParamsError: openai does not support \
    parameters: ['reasoning_effort'], for model=llm-d-qwen38/Qwen/Qwen3.8-27B-FP8. To drop these, \
    set `aqueduct.drop_params=True` or for proxy:\n\n`aqueduct_settings:\n drop_params: true`\n. \n \
    If you want to use these params dynamically send allowed_openai_params=['reasoning_effort'] in \
    your request.. Received Model Group=qwen-3.8-27b\nAvailable Model Group Fallbacks=None";

/// What Aqueduct answered on 2026-10-25, with 400 Bad Request, to `qwen-3.8-27b` at the effort
/// `high`, which Qwen 3.8's chat template refuses.
pub const EFFORT_REFUSED: &str = "aqueduct.BadRequestError: OpenAIException - Error code: 400 - \
    {'error': {'message': 'Unexpected reasoning effort high. Supported types are xhigh (default), \
    medium, and low.', 'type': 'BadRequestError', 'param': None, 'code': 400}}. Received Model \
    Group=qwen-3.8-27b\nAvailable Model Group Fallbacks=None";

/// A 307 Temporary Redirect to `location`, which asks for the same request there, body and all.
pub fn redirect(location: &str) -> Reply {
    Reply {
        headers: format!("Location: {location}\r\n"),
        ..answer("307 Temporary Redirect", Value::Null)
    }
}

/// A refusal with 400 Bad Request and `message` in the body, as Aqueduct sends it.
pub fn bad_request(message: &str) -> Reply {
    failure("400 Bad Request", message)
}

/// An answer with `status`, such as `503 Service Unavailable`, and `message` in the body.
pub fn failure(status: &'static str, message: &str) -> Reply {
    answer(
        status,
        json!({ "error": { "message": message, "type": "invalid_request_error" } }),
    )
}

/// Answers like an OpenAI-compatible API with `replies`, one per request, and hands back the
/// requests it got once all replies are sent. The connections it gave no answer stay open until
/// then.
pub fn fake_model(replies: Vec<impl Into<Reply>>) -> (String, thread::JoinHandle<Vec<Request>>) {
    let replies: Vec<Reply> = replies.into_iter().map(Into::into).collect();
    let count = replies.len();
    let mut replies = replies.into_iter();
    fake_model_by(count, move |_| replies.next().unwrap())
}

/// Answers like `fake_model`, to `count` requests, each with the reply that `reply` gives for its
/// body, for requests that arrive in no fixed order.
pub fn fake_model_by(
    count: usize,
    mut reply: impl FnMut(&Value) -> Reply + Send + 'static,
) -> (String, thread::JoinHandle<Vec<Request>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let server = thread::spawn(move || {
        let mut requests = Vec::new();
        let mut unanswered = Vec::new();
        for _ in 0..count {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream);
            let mut head = String::new();
            let mut length = 0;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if line == "\r\n" {
                    break;
                }
                head.push_str(&line);
                if let Some((name, value)) = line.split_once(':')
                    && name.eq_ignore_ascii_case("content-length")
                {
                    length = value.trim().parse().unwrap();
                }
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            let body = if body.is_empty() {
                Value::Null
            } else {
                serde_json::from_slice(&body)
                    .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&body).into_owned()))
            };
            let reply = reply(&body);
            requests.push((head, body));

            if reply.silent {
                unanswered.push(reader);
                continue;
            }
            if let Some(release) = &reply.held {
                let _ = release.recv();
            }
            let Some(status) = reply.status else {
                continue;
            };
            write!(
                reader.get_mut(),
                "HTTP/1.1 {status}\r\nContent-Type: {}\r\n{}\
                 Content-Length: {}\r\nConnection: close\r\n\r\n{}",
                reply.content_type,
                reply.headers,
                reply.body.len(),
                reply.body
            )
            .unwrap();
        }
        requests
    });
    (url, server)
}

/// `document` as an RDA DMP, which has to hold the plan under `dmp`.
pub fn rda_dmp(document: Value) -> RdaDmp {
    RdaDmp::try_from(document).unwrap()
}

/// An empty DMP that nothing keeps up to date, for a session under test.
pub fn empty_dmp() -> Dmp {
    let status = "Comparing changes with the DMP in the test.".to_string();
    Dmp::from_rda(&rda_dmp(json!({ "dmp": {} })), DmpOrigin::File, status)
}

/// What happens to one download from a fake DAMAP.
pub enum Download {
    /// The session refreshes to the given token and the download gets the given RDA export.
    Gives(&'static str, Value),
    /// The login server answers the refresh with the given reply, so the download ends there.
    Refused(Reply),
    /// DAMAP hangs up at the first request.
    Down,
}

/// A DAMAP with its login server, each answering in the order of its `Download`s.
pub struct FakeDamap {
    pub url: String,
    pub login_server: String,
    pub token_endpoint: String,
    /// What its token endpoint was asked, once it has answered every request it has a reply for.
    pub token_requests: thread::JoinHandle<Vec<Request>>,
}

/// A fake DAMAP for `downloads`, one after another.
pub fn fake_damap(downloads: Vec<Download>) -> FakeDamap {
    let mut tokens = Vec::new();
    let mut discoveries = 0;
    // With `None` for the instance config, which names the login server that does not run yet.
    let mut damap = Vec::new();
    for download in downloads {
        match download {
            Download::Gives(refresh_token, document) => {
                let reply = json!({ "access_token": "access", "refresh_token": refresh_token });
                tokens.push(reply.into());
                discoveries += 1;
                damap.extend([None, Some(document.into())]);
            }
            Download::Refused(reply) => {
                tokens.push(reply);
                discoveries += 1;
                damap.push(None);
            }
            Download::Down => damap.push(Some(hang_up())),
        }
    }
    let (token_server, token_requests) = fake_model(tokens);
    let token_endpoint = format!("{token_server}/token");
    let discovery = json!({ "token_endpoint": token_endpoint });
    let (login_server, _) = fake_model(vec![discovery; discoveries]);
    let instance = json!({ "issuer": login_server, "clientID": "damap", "scope": "openid" });
    let replies: Vec<Reply> = damap
        .into_iter()
        .map(|reply| reply.unwrap_or_else(|| instance.clone().into()))
        .collect();
    let (url, _) = fake_model(replies);
    FakeDamap {
        url,
        login_server,
        token_endpoint,
        token_requests,
    }
}

/// A git repository in a temporary folder, built with the git binary as `replay` runs it, and with
/// the same author, committer and dates on every machine, so that the same steps give the same
/// commits. It drops the variables that a git hook or `git rebase --exec` sets, such as `GIT_DIR`,
/// so that tests which one of them runs never commit into its repository.
pub struct GitRepo {
    dir: tempfile::TempDir,
}

impl Default for GitRepo {
    fn default() -> Self {
        Self::new()
    }
}

impl GitRepo {
    /// An empty repository whose branch is `main`.
    pub fn new() -> Self {
        let repo = Self {
            dir: tempfile::tempdir().unwrap(),
        };
        repo.git(["init", "--quiet", "--initial-branch=main"]);
        repo
    }

    pub fn path(&self) -> &Path {
        self.dir.path()
    }

    /// Runs git in the repository and gives what it wrote to stdout without the last line break.
    pub fn git<S: AsRef<OsStr>>(&self, args: impl IntoIterator<Item = S>) -> String {
        let output = history::git()
            .current_dir(self.path())
            .args(args)
            .env("GIT_AUTHOR_NAME", "Test Author")
            .env("GIT_AUTHOR_EMAIL", "author@example.org")
            .env("GIT_COMMITTER_NAME", "Test Committer")
            .env("GIT_COMMITTER_EMAIL", "committer@example.org")
            .env("GIT_AUTHOR_DATE", "2026-01-01T00:00:00Z")
            .env("GIT_COMMITTER_DATE", "2026-01-01T00:00:00Z")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout)
            .unwrap()
            .trim_end_matches('\n')
            .to_string()
    }

    /// Writes `contents` to `path` in the repository, with the folders it needs.
    pub fn write(&self, path: &str, contents: impl AsRef<[u8]>) {
        let file = self.path().join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, contents).unwrap();
    }

    /// Commits everything in the repository, also when nothing changed, and gives the commit's id.
    pub fn commit(&self, message: &str) -> String {
        self.git(["add", "--all"]);
        self.git(["commit", "--quiet", "--allow-empty", "--message", message]);
        self.git(["rev-parse", "HEAD"])
    }
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use super::*;

    const AS_A_HOOK: &str = "FAIR_WITNESS_TEST_AS_A_HOOK";

    /// Does its work only in the test binary that the next test starts, with the variables of a
    /// git hook set.
    #[test]
    fn builds_its_own_repository_whatever_git_variables_it_inherits() {
        if std::env::var_os(AS_A_HOOK).is_none() {
            return;
        }
        let repo = GitRepo::new();
        repo.write("a.txt", "a\n");
        repo.commit("Add a file");
        assert_eq!(repo.git(["log", "--format=%s"]), "Add a file");
    }

    #[test]
    fn leaves_the_repository_of_a_git_hook_that_runs_it_alone() {
        let caller = tempfile::tempdir().unwrap();
        // As a hook sets them for the commands it runs.
        let run = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "testing::tests::builds_its_own_repository_whatever_git_variables_it_inherits",
            ])
            .env(AS_A_HOOK, "1")
            .env("GIT_DIR", caller.path())
            .env("GIT_INDEX_FILE", caller.path().join("index"))
            .output()
            .unwrap();

        assert!(
            run.status.success(),
            "{}",
            String::from_utf8_lossy(&run.stdout)
        );
        assert_eq!(std::fs::read_dir(caller.path()).unwrap().count(), 0);
    }
}
