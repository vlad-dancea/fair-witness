//! Runs the binary headless, as a script or an agent would.

use std::io::{BufRead, BufReader, Read};
use std::net::{SocketAddr, TcpListener};
use std::path::Path;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::Duration;

use fair_witness_core::model::{Effort, ModelChoice};
use fair_witness_core::net::WebUrl;
use fair_witness_core::project::{
    AiConfig, ApiKey, Config, Credentials, DamapConfig, DamapLogin, Project,
};
use fair_witness_core::testing::{
    Download, EFFORT_REFUSED, Reply, answer, asking_to_wait, bad_request, failure, fake_damap,
    fake_model, one_token, too_many_requests, tool_call,
};
use serde_json::{Value, json};

/// Long enough for the watcher to wait out its debounce and the review to finish.
const PATIENCE: Duration = Duration::from_secs(10);

const DMP: &str = r#"{"dmp": {"title": "Soil samples", "dataset": [{"personal_data": "no"}]}}"#;

struct Run {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: Receiver<String>,
    /// stdout when nothing reads it, kept so the pipe stays open.
    unread: Option<ChildStdout>,
    stderr: Receiver<String>,
}

impl Run {
    /// Starts `fair-witness run --headless` in the folder `here`.
    fn start(here: &Path, arguments: &[&str]) -> Self {
        Self::start_with(here, arguments, &[])
    }

    /// Like `start`, with the environment variables `env` set as well.
    fn start_with(here: &Path, arguments: &[&str], env: &[(&str, &str)]) -> Self {
        let mut run = Self::start_unread(here, arguments, env);
        run.stdout = lines(run.unread.take().unwrap());
        run
    }

    /// Like `start_with`, but nothing reads stdout, as with a reader that stopped reading.
    fn start_unread(here: &Path, arguments: &[&str], env: &[(&str, &str)]) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_fair-witness"))
            .current_dir(here)
            .arg("run")
            .arg("--headless")
            .args(arguments)
            .env("FAIR_WITNESS_DEBOUNCE_MS", "50")
            .env_remove("FAIR_WITNESS_AI_URL")
            .env_remove("FAIR_WITNESS_API_KEY")
            .env_remove("FAIR_WITNESS_MODEL")
            .env_remove("FAIR_WITNESS_EFFORT")
            .envs(env.iter().copied())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        Self {
            stdin: child.stdin.take(),
            stdout: mpsc::channel().1,
            unread: child.stdout.take(),
            stderr: lines(child.stderr.take().unwrap()),
            child,
        }
    }

    /// The lines on stderr until the one that starts with `prefix`.
    fn stderr_until(&self, prefix: &str) -> Vec<String> {
        let mut seen = Vec::new();
        loop {
            let line = self
                .stderr
                .recv_timeout(PATIENCE)
                .unwrap_or_else(|_| panic!("no {prefix:?} on stderr in time, only {seen:?}"));
            let done = line.starts_with(prefix);
            seen.push(line);
            if done {
                return seen;
            }
        }
    }

    /// The events on stdout up to the verdict, without the time each line has.
    fn events_until_verdict(&self) -> Vec<Value> {
        let mut events = Vec::new();
        loop {
            let line = self
                .stdout
                .recv_timeout(PATIENCE)
                .expect("no verdict in time");
            let mut event: Value = serde_json::from_str(&line).unwrap();
            let time = event.as_object_mut().unwrap().remove("time");
            assert!(time.is_some_and(|time| time.is_string()), "{line}");
            let done = event["event"] == "verdict";
            events.push(event);
            if done {
                return events;
            }
        }
    }

    /// Closes stdin and returns the exit code.
    fn stop(mut self) -> Option<i32> {
        drop(self.stdin.take());
        self.exit_code()
    }

    /// Closes stdin and returns the exit code and the lines on stderr that nothing has read yet.
    fn stop_with_stderr(mut self) -> (Option<i32>, Vec<String>) {
        drop(self.stdin.take());
        let code = self.exit_code();
        (code, self.stderr.iter().collect())
    }

    fn exit_code(&mut self) -> Option<i32> {
        self.exit_code_within(PATIENCE)
    }

    fn exit_code_within(&mut self, patience: Duration) -> Option<i32> {
        for _ in 0..patience.as_millis() / 20 {
            if let Some(status) = self.child.try_wait().unwrap() {
                return status.code();
            }
            thread::sleep(Duration::from_millis(20));
        }
        self.child.kill().unwrap();
        panic!("fair-witness did not stop in time");
    }
}

fn lines(output: impl Read + Send + 'static) -> Receiver<String> {
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        for line in BufReader::new(output).lines() {
            if sender.send(line.unwrap()).is_err() {
                return;
            }
        }
    });
    receiver
}

fn path(path: &Path) -> &str {
    path.to_str().unwrap()
}

/// An address that closes every connection unanswered, as a server that cannot be reached
/// would. It keeps listening until the tests end, because a port that was only freed can be
/// handed to another test's fake server.
fn hangs_up() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    thread::spawn(move || {
        for connection in listener.incoming() {
            drop(connection);
        }
    });
    address
}

#[test]
fn prints_the_events_of_a_folder_that_was_never_set_up() {
    let parent = tempfile::tempdir().unwrap();
    let parent = parent.path().canonicalize().unwrap();
    // The current folder is set up, and `..` must not lead back to it.
    let current = parent.join("current");
    Project::new(current.clone()).create().unwrap();
    let project = parent.join("sibling");
    std::fs::create_dir(&project).unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    let dmp_file = elsewhere.path().join("dmp.json");
    std::fs::write(&dmp_file, DMP).unwrap();
    let (endpoint, server) = fake_model(vec![
        one_token(),
        tool_call(
            "report_verdict",
            json!({
                "contradicts": true,
                "dmp_field": "dataset[0].personal_data",
                "explanation": "Patient names, but the DMP says no personal data."
            }),
        ),
    ]);

    let run = Run::start(
        &current,
        &[
            "--project",
            "../sibling",
            "--dmp-file",
            path(&dmp_file),
            "--ai-url",
            &endpoint,
            "--model",
            "test",
            "--effort",
            "ultra",
        ],
    );
    assert_eq!(
        run.stderr_until("Comparing"),
        [
            format!("Watching {}", project.display()),
            format!("Comparing changes with the DMP in {}.", dmp_file.display()),
        ]
    );
    std::fs::write(project.join("patients.csv"), "name\nAnna Muster\n").unwrap();
    let events = run.events_until_verdict();

    let kinds: Vec<&str> = events
        .iter()
        .map(|e| e["event"].as_str().unwrap())
        .collect();
    assert_eq!(
        kinds,
        [
            "changes",
            "reviewing",
            "trace",
            "trace",
            "trace",
            "trace",
            "trace",
            "trace",
            "verdict"
        ]
    );
    assert_eq!(
        events[0],
        json!({ "event": "changes", "set": 1, "changes": [{ "created": "patients.csv" }] })
    );
    assert_eq!(events[2]["trace"]["dmp_version"]["origin"], "file");
    assert_eq!(
        events[8],
        json!({
            "event": "verdict",
            "set": 1,
            "verdict": {
                "contradicts": true,
                "dmp_field": "dataset[0].personal_data",
                "explanation": "Patient names, but the DMP says no personal data."
            }
        })
    );
    assert!(!project.join(".fair-witness").exists());
    let requests = server.join().unwrap();
    // The first request checks the model and effort.
    assert_eq!(requests[0].1["max_tokens"], 1);
    assert!(requests[1].1.to_string().contains("Soil samples"));
    assert_eq!(requests[1].1["reasoning_effort"], "ultra");
    assert_eq!(run.stop(), Some(0));
    assert!(!project.join(".fair-witness").exists());
}

/// A verdict that the changes are fine, from the fake model.
fn fine() -> Value {
    tool_call(
        "report_verdict",
        json!({ "contradicts": false, "explanation": "As planned." }),
    )
}

/// The `dmp_status` events among `events`, without their versions.
fn dmp_statuses(events: &[Value]) -> Vec<Value> {
    events
        .iter()
        .filter(|event| event["event"] == "dmp_status")
        .map(|event| {
            let mut event = event.clone();
            event.as_object_mut().unwrap().remove("version");
            event
        })
        .collect()
}

/// What the model was told in the first message of each review, after the check of the model.
fn prompts(requests: &[(String, Value)]) -> Vec<String> {
    requests[1..]
        .iter()
        .map(|(_, body)| body["messages"][1]["content"].as_str().unwrap().to_string())
        .collect()
}

#[test]
fn follows_the_dmp_file_and_keeps_the_last_text_while_it_is_half_saved() {
    let root = tempfile::tempdir().unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    let dmp_file = elsewhere.path().join("dmp.json");
    std::fs::write(&dmp_file, r#"{"dmp": {"title": "Soil samples"}}"#).unwrap();
    let (endpoint, server) = fake_model(vec![one_token(), fine(), fine(), fine(), fine()]);

    let run = Run::start(
        root.path(),
        &[
            "--dmp-file",
            path(&dmp_file),
            "--ai-url",
            &endpoint,
            "--model",
            "test",
        ],
    );
    run.stderr_until("Comparing");
    let status = format!("Comparing changes with the DMP in {}.", dmp_file.display());
    let change = |name: &str| {
        std::fs::write(root.path().join(name), "a").unwrap();
        run.events_until_verdict()
    };

    let unchanged = change("one.csv");
    std::fs::write(&dmp_file, r#"{"dmp": {"title": "Water samples"}}"#).unwrap();
    let edited = change("two.csv");
    std::fs::write(&dmp_file, r#"{"dmp": {"tit"#).unwrap();
    let half_saved = change("three.csv");
    std::fs::write(&dmp_file, r#"{"dmp": {"title": "Water samples"}}"#).unwrap();
    let saved = change("four.csv");

    assert_eq!(dmp_statuses(&unchanged), Vec::<Value>::new());
    assert_eq!(
        dmp_statuses(&edited),
        [json!({ "event": "dmp_status", "status": status })]
    );
    let warned = dmp_statuses(&half_saved);
    assert_eq!(warned.len(), 1);
    let warning = warned[0]["warning"].as_str().unwrap();
    assert!(
        warning.starts_with(&format!(
            "Warning: could not read the DMP, so changes are checked against the last version \
             read: {} is not a maDMP JSON file: ",
            dmp_file.display()
        )),
        "{warning}"
    );
    assert_eq!(
        dmp_statuses(&saved),
        [json!({ "event": "dmp_status", "status": status })]
    );
    let told = prompts(&server.join().unwrap());
    let plans: Vec<bool> = told.iter().map(|prompt| prompt.contains("Soil")).collect();
    assert_eq!(plans, [true, false, false, false]);
    let hash = |events: &[Value]| {
        events
            .iter()
            .find_map(|event| event["trace"]["dmp_version"]["hash"].as_str())
            .unwrap()
            .to_string()
    };
    assert_ne!(hash(&unchanged), hash(&edited));
    assert_eq!(
        [hash(&half_saved), hash(&saved)],
        [hash(&edited), hash(&edited)]
    );
    assert_eq!(run.stop_with_stderr(), (Some(0), Vec::new()));
    assert!(!root.path().join(".fair-witness").exists());
}

#[test]
fn checks_against_the_last_plan_when_damap_fails_during_a_run_and_writes_nothing_on_stderr() {
    let root = tempfile::tempdir().unwrap();
    let project = Project::new(root.path().to_path_buf());
    let plan = |title: &str| json!({ "project": [{ "title": title }] });
    let expired = |_| {
        answer(
            "400 Bad Request",
            json!({ "error": "invalid_grant", "error_description": "Token is not active" }),
        )
    };
    let damap = fake_damap(vec![
        Download::Gives("at the start", plan("Soil samples")),
        Download::Refused(expired(())),
        Download::Refused(expired(())),
        Download::Down,
        Download::Gives("refreshed during the run", plan("Water samples")),
    ]);
    let (endpoint, server) = fake_model(vec![one_token(), fine(), fine(), fine(), fine()]);
    project
        .save_config(&Config {
            damap: DamapConfig {
                frontend_url: damap.url.clone(),
                dmp_id: Some(3),
            },
            ai: None,
        })
        .unwrap();
    let saved_login = |refresh_token: &str| DamapLogin {
        url: damap.url.clone(),
        login_server: Some(damap.login_server.clone()),
        refresh_token: refresh_token.to_string(),
    };
    project
        .save_credentials(&Credentials {
            damap: Some(saved_login("saved")),
            ai: None,
        })
        .unwrap();

    let run = Run::start(root.path(), &["--ai-url", &endpoint, "--model", "test"]);
    assert_eq!(
        run.stderr_until("Comparing"),
        [
            format!("Connected to DAMAP at {}", damap.url),
            format!("Watching {}", root.path().display()),
            "Comparing changes with project #3 - Soil samples.".to_string(),
        ]
    );
    let change = |name: &str| {
        std::fs::write(root.path().join(name), "a").unwrap();
        run.events_until_verdict()
    };
    let first_expired = change("one.csv");
    let still_expired = change("two.csv");
    let down = change("three.csv");
    let back = change("four.csv");

    let status = "Comparing changes with project #3 - Soil samples.";
    let warned = dmp_statuses(&first_expired);
    assert_eq!(warned.len(), 1, "{first_expired:?}");
    assert_eq!(warned[0]["status"], status);
    let warning = warned[0]["warning"].as_str().unwrap();
    assert!(
        warning.starts_with(
            "Warning: could not download the DMP, so changes are checked against the last \
             version downloaded: the DAMAP login has expired; log in again with `fair-witness \
             setup`: "
        ),
        "{warning}"
    );
    assert_eq!(dmp_statuses(&still_expired), Vec::<Value>::new());
    let warned = dmp_statuses(&down);
    assert_eq!(warned.len(), 1, "{down:?}");
    assert!(
        warned[0]["warning"].as_str().unwrap().contains(&format!(
            "last version downloaded: could not reach {}",
            damap.url
        )),
        "{down:?}"
    );
    assert_eq!(
        dmp_statuses(&back),
        [json!({
            "event": "dmp_status",
            "status": "Comparing changes with project #3 - Water samples.",
        })]
    );
    let told = prompts(&server.join().unwrap());
    let plans: Vec<bool> = told.iter().map(|prompt| prompt.contains("Soil")).collect();
    assert_eq!(plans, [true, true, true, false]);
    assert!(told[3].contains("Water samples"), "{}", told[3]);
    assert_eq!(run.stop_with_stderr(), (Some(0), Vec::new()));
    assert_eq!(
        project.credentials().unwrap().damap,
        Some(saved_login("refreshed during the run"))
    );
    assert!(
        project
            .madmp(&damap.url, 3)
            .unwrap()
            .unwrap()
            .contains("Water samples")
    );
}

#[test]
fn reaches_a_verdict_after_a_failure_that_goes_away() {
    let (root, dmp_file) = unset_folder_with_a_dmp();
    let replies: Vec<Reply> = vec![
        one_token().into(),
        asking_to_wait(
            "0",
            failure("503 Service Unavailable", "The model is loading."),
        ),
        tool_call(
            "report_verdict",
            json!({ "contradicts": false, "explanation": "Soil samples, as planned." }),
        )
        .into(),
    ];
    let (endpoint, server) = fake_model(replies);

    let run = Run::start(
        root.path(),
        &[
            "--dmp-file",
            &dmp_file,
            "--ai-url",
            &endpoint,
            "--model",
            "test",
        ],
    );
    run.stderr_until("Comparing");
    std::fs::write(root.path().join("samples.csv"), "ph\n6.5\n").unwrap();
    let events = run.events_until_verdict();

    assert!(
        events.contains(&json!({
            "event": "trace",
            "set": 1,
            "trace": { "retrying": {
                "turn": 1,
                "retry": 1,
                "wait_ms": 0,
                "why": "the API answered 503 Service Unavailable: The model is loading."
            } }
        })),
        "{events:?}"
    );
    assert_eq!(
        events.last().unwrap(),
        &json!({
            "event": "verdict",
            "set": 1,
            "verdict": { "contradicts": false, "explanation": "Soil samples, as planned." }
        })
    );
    assert_eq!(server.join().unwrap().len(), 3);
    assert_eq!(run.stop(), Some(0));
}

#[test]
fn checks_against_the_saved_copy_when_damap_cannot_be_reached() {
    let root = tempfile::tempdir().unwrap();
    let project = Project::new(root.path().to_path_buf());
    let config = Config {
        damap: DamapConfig {
            frontend_url: format!("http://{}", hangs_up()),
            dmp_id: Some(3),
        },
        ai: None,
    };
    project.save_config(&config).unwrap();
    project
        .save_madmp(
            &config.damap.frontend_url,
            3,
            &serde_json::from_str(DMP).unwrap(),
        )
        .unwrap();
    // Each run checks the model first.
    let (endpoint, server) = fake_model(vec![
        one_token(),
        one_token(),
        tool_call(
            "report_verdict",
            json!({ "contradicts": false, "explanation": "Notes are not data." }),
        ),
    ]);
    let ai = ["--ai-url", &endpoint, "--model", "test"];

    let mut other_dmp = Run::start(root.path(), &[&["--dmp", "4"], &ai[..]].concat());
    assert_eq!(other_dmp.exit_code(), Some(2));
    let error = other_dmp.stderr_until("error:").pop().unwrap();
    assert!(error.starts_with("error: could not reach"), "{error}");

    let run = Run::start(root.path(), &ai);
    let status = run.stderr_until("Warning:");
    assert_eq!(
        status[..2],
        [
            format!("Watching {}", root.path().display()),
            "Comparing changes with the saved copy of project #3.".to_string(),
        ]
    );
    assert!(
        status[2].starts_with(
            "Warning: could not download the DMP, so changes are checked against the copy \
             saved before: could not reach"
        ),
        "{}",
        status[2]
    );
    std::fs::write(root.path().join("notes.txt"), "Ask about consent").unwrap();
    let events = run.events_until_verdict();
    assert_eq!(events.last().unwrap()["verdict"]["contradicts"], false);
    assert!(
        server.join().unwrap()[2]
            .1
            .to_string()
            .contains("Soil samples")
    );
    assert_eq!(run.stop(), Some(0));
    // A folder that is set up keeps a log, with the same lines that went to stdout. The run
    // that could not start left one too, which is older.
    let mut logs: Vec<_> = std::fs::read_dir(root.path().join(".fair-witness/log"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.to_string_lossy().ends_with("-events.jsonl"))
        .collect();
    logs.sort();
    let logged: Vec<Value> = std::fs::read_to_string(logs.last().unwrap())
        .unwrap()
        .lines()
        .map(|line| {
            let mut event: Value = serde_json::from_str(line).unwrap();
            event.as_object_mut().unwrap().remove("time");
            event
        })
        .collect();
    assert_eq!(logged, events);
}

/// A folder that was never set up, with a DMP file to check its changes against.
fn unset_folder_with_a_dmp() -> (tempfile::TempDir, String) {
    let root = tempfile::tempdir().unwrap();
    let dmp_file = root.path().join("dmp.json");
    std::fs::write(&dmp_file, DMP).unwrap();
    let dmp_file = path(&dmp_file).to_string();
    (root, dmp_file)
}

#[test]
fn stops_when_the_api_refuses_the_model_and_effort() {
    let (root, dmp_file) = unset_folder_with_a_dmp();
    let (endpoint, server) = fake_model(vec![
        bad_request(EFFORT_REFUSED),
        bad_request(EFFORT_REFUSED),
    ]);

    let mut run = Run::start(
        root.path(),
        &[
            "--dmp-file",
            &dmp_file,
            "--ai-url",
            &endpoint,
            "--model",
            "test",
            "--effort",
            "high",
        ],
    );

    assert_eq!(run.exit_code(), Some(2));
    assert_eq!(
        run.stderr_until("Pass another").join("\n"),
        format!(
            "error: {endpoint} refuses test (high effort): {EFFORT_REFUSED}\nPass another model \
             with --model or another effort with --effort, or choose a model with \
             `fair-witness setup`"
        )
    );
    assert_eq!(server.join().unwrap().len(), 2);
}

#[test]
fn refuses_to_send_the_api_key_over_plain_http_to_another_machine() {
    let (root, dmp_file) = unset_folder_with_a_dmp();

    let mut run = Run::start(
        root.path(),
        &[
            "--dmp-file",
            &dmp_file,
            "--ai-url",
            "http://models.example.org/v1",
            "--api-key",
            "sk-test",
            "--model",
            "test",
        ],
    );

    assert_eq!(run.exit_code(), Some(2));
    assert_eq!(
        run.stderr_until("Use https://").join("\n"),
        "error: http://models.example.org/v1 uses plain HTTP to another machine, which would \
         send the API key unencrypted\nUse https://, or reach the API through this machine, \
         such as at http://localhost through an SSH tunnel, or leave out --api-key if it needs \
         none"
    );
}

#[test]
fn sends_the_api_key_to_this_machine_without_a_proxy() {
    let (root, dmp_file) = unset_folder_with_a_dmp();
    // A proxy would get the key unencrypted over plain HTTP, so it must not be asked. If it
    // were, the check would wait for its answer and `run` would not get to the DMP.
    let proxy = TcpListener::bind("127.0.0.1:0").unwrap();
    proxy.set_nonblocking(true).unwrap();
    let proxy_url = format!("http://{}", proxy.local_addr().unwrap());
    let (endpoint, server) = fake_model(vec![one_token()]);

    let run = Run::start_with(
        root.path(),
        &[
            "--dmp-file",
            &dmp_file,
            "--ai-url",
            &endpoint,
            "--api-key",
            "sk-test",
            "--model",
            "test",
        ],
        &[("HTTP_PROXY", &proxy_url), ("NO_PROXY", "")],
    );

    run.stderr_until("Comparing");
    assert!(proxy.accept().is_err());
    let (head, _) = &server.join().unwrap()[0];
    assert!(
        head.to_lowercase()
            .contains("authorization: bearer sk-test"),
        "{head}"
    );
    assert_eq!(run.stop(), Some(0));
}

#[test]
fn starts_when_the_model_cannot_be_checked() {
    let (root, dmp_file) = unset_folder_with_a_dmp();
    let endpoint = format!("http://{}/v1", hangs_up());

    let run = Run::start(
        root.path(),
        &[
            "--dmp-file",
            &dmp_file,
            "--ai-url",
            &endpoint,
            "--model",
            "test",
        ],
    );

    let status = run.stderr_until("Warning:");
    assert_eq!(
        status[..2],
        [
            format!("Watching {}", root.path().display()),
            format!("Comparing changes with the DMP in {dmp_file}."),
        ]
    );
    assert!(
        status[2].starts_with(
            "Warning: could not check test, so the reviews will show whether the API takes it: \
             could not reach the API: "
        ),
        "{}",
        status[2]
    );
    assert_eq!(run.stop(), Some(0));
}

#[test]
fn exits_with_2_when_it_cannot_start() {
    let root = tempfile::tempdir().unwrap();
    let mut run = Run::start(root.path(), &[]);
    assert_eq!(run.exit_code(), Some(2));
    assert_eq!(
        run.stderr_until("error:"),
        ["error: this folder is not set up yet; run `fair-witness setup` first"]
    );
}

#[test]
fn exits_with_1_when_the_project_folder_is_deleted() {
    let parent = tempfile::tempdir().unwrap();
    let root = parent.path().join("project");
    std::fs::create_dir(&root).unwrap();
    let config = Config {
        damap: DamapConfig {
            frontend_url: "https://damap.example.org".to_string(),
            dmp_id: None,
        },
        ai: None,
    };
    Project::new(root.clone()).save_config(&config).unwrap();
    // Started outside the project folder, since Windows deletes no folder a process is in.
    let mut run = Run::start(parent.path(), &["--project", "project"]);
    run.stderr_until("Changes are not checked.");
    // Saved in the background, and a folder that is being written to may not delete in one go.
    until_state_is_saved(&root);

    std::fs::remove_dir_all(&root).unwrap();

    assert_eq!(run.exit_code(), Some(1));
    let error = "the project folder was moved or deleted, so it is no longer watched; start \
                 `fair-witness run` again in its new place";
    assert_eq!(run.stderr_until("error:"), [format!("error: {error}")]);
    // The reason is also the last event, so a script reading only stdout learns it.
    let last: Value = serde_json::from_str(&run.stdout.iter().last().unwrap()).unwrap();
    assert_eq!(last["event"], "watch_stopped");
    assert_eq!(last["error"], error);
}

#[test]
fn stops_while_it_waits_for_damap() {
    let root = tempfile::tempdir().unwrap();
    // Takes the connection but never answers, as a DAMAP that hangs would.
    let damap = TcpListener::bind("127.0.0.1:0").unwrap();
    let config = Config {
        damap: DamapConfig {
            frontend_url: format!("http://{}", damap.local_addr().unwrap()),
            dmp_id: Some(3),
        },
        ai: None,
    };
    Project::new(root.path().to_path_buf())
        .save_config(&config)
        .unwrap();

    let run = Run::start(
        root.path(),
        &["--ai-url", "http://127.0.0.1:9/v1", "--model", "test"],
    );

    assert_eq!(run.stop(), Some(0));
}

#[test]
fn refuses_a_saved_damap_on_another_machine_over_plain_http() {
    let root = tempfile::tempdir().unwrap();
    // As saved before `setup` refused such a URL.
    let config = Config {
        damap: DamapConfig {
            frontend_url: "http://damap.example.org".to_string(),
            dmp_id: Some(3),
        },
        ai: None,
    };
    Project::new(root.path().to_path_buf())
        .save_config(&config)
        .unwrap();

    let mut run = Run::start(
        root.path(),
        &["--ai-url", "http://127.0.0.1:9/v1", "--model", "test"],
    );

    assert_eq!(run.exit_code(), Some(2));
    assert_eq!(
        run.stderr_until("To use").join("\n"),
        "error: http://damap.example.org uses plain HTTP to another machine, which would send \
         the DAMAP login unencrypted\nUse DAMAP's https:// address, or a DAMAP on this machine, \
         such as http://localhost:8085\nTo use a different URL, run `fair-witness setup`."
    );
}

#[test]
fn sends_the_saved_login_to_no_other_damap_or_login_server() {
    let saved_login_server = "https://login.example.org/realms/damap";
    for saved_for_this_damap in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let project = Project::new(root.path().to_path_buf());
        // Accepts no connection, so that one waits for `accept` if the token was sent.
        let token_endpoint = TcpListener::bind("127.0.0.1:0").unwrap();
        token_endpoint.set_nonblocking(true).unwrap();
        let (login_server, _) = fake_model(vec![json!({
            "token_endpoint": format!("http://{}/token", token_endpoint.local_addr().unwrap()),
        })]);
        let (damap, _) = fake_model(vec![json!({
            "issuer": login_server,
            "clientID": "damap",
            "scope": "openid",
        })]);
        // config.toml names another DAMAP than the login is for, as after an edit, or the same
        // DAMAP, which now names another login server.
        let saved_url = if saved_for_this_damap {
            damap.clone()
        } else {
            "https://damap.example.org".to_string()
        };
        project
            .save_config(&Config {
                damap: DamapConfig {
                    frontend_url: damap.clone(),
                    dmp_id: Some(3),
                },
                ai: None,
            })
            .unwrap();
        project
            .save_credentials(&Credentials {
                damap: Some(DamapLogin {
                    url: saved_url.clone(),
                    login_server: Some(saved_login_server.to_string()),
                    refresh_token: "refresh".to_string(),
                }),
                ai: None,
            })
            .unwrap();

        let mut run = Run::start(
            root.path(),
            &["--ai-url", "http://127.0.0.1:9/v1", "--model", "test"],
        );

        assert_eq!(run.exit_code(), Some(2));
        let why = if saved_for_this_damap {
            format!(
                "is from the login server at {saved_login_server}, but {damap} now logs in at \
                 {login_server}"
            )
        } else {
            format!("is for {saved_url}, not {damap}")
        };
        assert_eq!(
            run.stderr_until("error:").pop().unwrap(),
            format!("error: the saved DAMAP login {why}; log in with `fair-witness setup`")
        );
        assert!(token_endpoint.accept().is_err());
    }
}

#[test]
fn logs_in_with_the_saved_session_and_leaves_config_toml_as_it_was() {
    let root = tempfile::tempdir().unwrap();
    let project = Project::new(root.path().to_path_buf());
    let (token_server, _) = fake_model(vec![json!({
        "access_token": "access",
        "refresh_token": "refreshed",
    })]);
    let (login_server, _) = fake_model(vec![json!({
        "token_endpoint": format!("{token_server}/token"),
    })]);
    let (damap, damap_requests) = fake_model(vec![
        json!({ "issuer": login_server, "clientID": "damap", "scope": "openid" }),
        serde_json::from_str::<Value>(DMP).unwrap(),
    ]);
    let (endpoint, _) = fake_model(vec![one_token()]);
    project
        .save_config(&Config {
            damap: DamapConfig {
                frontend_url: damap.clone(),
                dmp_id: Some(3),
            },
            ai: None,
        })
        .unwrap();
    project
        .save_credentials(&Credentials {
            damap: Some(DamapLogin {
                url: damap.clone(),
                login_server: Some(login_server.clone()),
                refresh_token: "saved".to_string(),
            }),
            ai: None,
        })
        .unwrap();
    let path = root.path().join(".fair-witness/config.toml");
    let config = format!(
        "# Shared with the lab\n{}",
        std::fs::read_to_string(&path).unwrap()
    );
    std::fs::write(&path, &config).unwrap();

    let run = Run::start(root.path(), &["--ai-url", &endpoint, "--model", "test"]);

    assert_eq!(
        run.stderr_until("Comparing"),
        [
            format!("Connected to DAMAP at {damap}"),
            format!("Watching {}", root.path().display()),
            "Comparing changes with project #3 - Soil samples.".to_string(),
        ]
    );
    assert_eq!(run.stop(), Some(0));
    let authorization: Vec<Option<String>> = damap_requests
        .join()
        .unwrap()
        .iter()
        .map(|(head, _)| {
            head.lines()
                .find_map(|line| line.strip_prefix("authorization: "))
                .map(str::to_string)
        })
        .collect();
    let bearer = Some("Bearer access".to_string());
    assert_eq!(authorization, [None, bearer]);
    assert_eq!(
        project.credentials().unwrap().damap,
        Some(DamapLogin {
            url: damap,
            login_server: Some(login_server),
            refresh_token: "refreshed".to_string(),
        })
    );
    assert_eq!(std::fs::read_to_string(&path).unwrap(), config);
}

#[test]
fn sends_the_saved_api_key_to_no_other_api() {
    let (root, dmp_file) = unset_folder_with_a_dmp();
    let project = Project::new(root.path().to_path_buf());
    let (endpoint, server) = fake_model(vec![one_token()]);
    // config.toml names another API than the key is for, as after an edit.
    project
        .save_config(&Config {
            damap: DamapConfig {
                frontend_url: "https://damap.example.org".to_string(),
                dmp_id: None,
            },
            ai: Some(AiConfig {
                url: endpoint.clone(),
                choice: ModelChoice {
                    model: "test".to_string(),
                    effort: Effort::default(),
                },
            }),
        })
        .unwrap();
    project
        .save_credentials(&Credentials {
            damap: None,
            ai: Some(ApiKey {
                url: WebUrl::parse("https://api.example.org/v1").unwrap(),
                key: "sk-saved".to_string(),
            }),
        })
        .unwrap();

    let run = Run::start(root.path(), &["--dmp-file", &dmp_file]);

    assert_eq!(
        run.stderr_until("The saved API key")[1..],
        [
            format!("Comparing changes with the DMP in {dmp_file}."),
            format!(
                "The saved API key is for https://api.example.org/v1, so none is sent to \
                 {endpoint}. To save one for {endpoint}, run `fair-witness setup`."
            ),
        ]
    );
    let (head, _) = &server.join().unwrap()[0];
    assert!(!head.to_lowercase().contains("authorization"), "{head}");
    assert_eq!(run.stop(), Some(0));

    // An API that needs a key refuses, and the error says why none was sent.
    let refusal = || failure("401 Unauthorized", "No API key given.");
    let (endpoint, _) = fake_model(vec![refusal(), refusal()]);
    project
        .save_config(&Config {
            damap: DamapConfig {
                frontend_url: "https://damap.example.org".to_string(),
                dmp_id: None,
            },
            ai: Some(AiConfig {
                url: endpoint.clone(),
                choice: ModelChoice {
                    model: "test".to_string(),
                    effort: Effort::default(),
                },
            }),
        })
        .unwrap();
    let mut refused = Run::start(root.path(), &["--dmp-file", &dmp_file]);
    assert_eq!(refused.exit_code(), Some(2));
    assert_eq!(
        refused.stderr_until("The saved API key").join("\n"),
        format!(
            "error: {endpoint} refuses test: No API key given.\nPass another model with \
             --model or another effort with --effort, or choose a model with `fair-witness \
             setup`\nThe saved API key is for https://api.example.org/v1, so none is sent to \
             {endpoint}. To save one for {endpoint}, run `fair-witness setup`."
        )
    );
}

#[test]
fn takes_an_api_key_only_with_the_url_of_its_api() {
    let (root, dmp_file) = unset_folder_with_a_dmp();
    let (endpoint, server) = fake_model(vec![one_token()]);
    let key = [("FAIR_WITNESS_API_KEY", "sk-test")];
    let model = ["--dmp-file", &dmp_file, "--model", "test"];

    let mut alone = Run::start_with(root.path(), &model, &key);
    let setup = Command::new(env!("CARGO_BIN_EXE_fair-witness"))
        .current_dir(root.path())
        .args(["setup", "--api-key", "sk-test"])
        .env_remove("FAIR_WITNESS_AI_URL")
        .env_remove("FAIR_WITNESS_API_KEY")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let with_url = Run::start_with(
        root.path(),
        &model,
        &[key[0], ("FAIR_WITNESS_AI_URL", &endpoint)],
    );

    assert_eq!(alone.exit_code(), Some(2));
    assert_eq!(
        alone.stderr_until("  --ai-url"),
        [
            "error: the following required arguments were not provided:",
            "  --ai-url <AI_URL>"
        ]
    );
    assert_eq!(setup.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&setup.stderr).starts_with(
            "error: the following required arguments were not provided:\n  --ai-url <AI_URL>\n"
        ),
        "{}",
        String::from_utf8_lossy(&setup.stderr)
    );
    with_url.stderr_until("Comparing");
    let (head, _) = &server.join().unwrap()[0];
    assert!(
        head.to_lowercase()
            .contains("authorization: bearer sk-test"),
        "{head}"
    );
    assert_eq!(with_url.stop(), Some(0));
}

/// Starts watching `project` against a DMP larger than a pipe holds, which the first trace
/// event of a review carries. Nothing reads stdout.
fn start_with_a_large_dmp(project: &Path) -> Run {
    let elsewhere = tempfile::tempdir().unwrap();
    let dmp_file = elsewhere.path().join("dmp.json");
    let title = "x".repeat(1 << 20);
    std::fs::write(&dmp_file, json!({ "dmp": { "title": title } }).to_string()).unwrap();
    let (endpoint, _server) = fake_model(vec![
        one_token(),
        tool_call(
            "report_verdict",
            json!({ "contradicts": false, "explanation": "Notes are not data." }),
        ),
    ]);
    let run = Run::start_unread(
        project,
        &[
            "--dmp-file",
            path(&dmp_file),
            "--ai-url",
            &endpoint,
            "--model",
            "test",
        ],
        &[],
    );
    run.stderr_until("Comparing");
    run
}

/// Starts reviewing a change and reads the first part of the event that carries the large DMP,
/// so that the writer is stuck in the middle of it once nothing reads any more.
fn stuck_writing(project: &Path, run: &mut Run) -> Vec<u8> {
    std::fs::write(project.join("notes.txt"), "Ask about consent").unwrap();
    let mut read = vec![0; 128 << 10];
    run.unread.as_mut().unwrap().read_exact(&mut read).unwrap();
    read
}

#[test]
fn stops_with_whole_lines_when_its_events_are_read_late() {
    let project = tempfile::tempdir().unwrap();
    let mut run = start_with_a_large_dmp(project.path());
    let mut stdout = stuck_writing(project.path(), &mut run);

    drop(run.stdin.take());
    // Time to see that stdin closed while still in the middle of a line.
    thread::sleep(Duration::from_millis(300));
    run.unread.take().unwrap().read_to_end(&mut stdout).unwrap();

    assert_eq!(run.exit_code(), Some(0));
    let events: Vec<Value> = String::from_utf8(stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let large = events
        .iter()
        .filter(|event| event.to_string().len() > 1 << 20);
    assert_eq!(large.count(), 1);
}

#[test]
fn stops_when_nobody_reads_its_events() {
    let project = tempfile::tempdir().unwrap();
    let mut run = start_with_a_large_dmp(project.path());
    stuck_writing(project.path(), &mut run);
    drop(run.stdin.take());

    assert_eq!(run.exit_code(), Some(1));
    assert_eq!(
        run.stderr_until("error:").pop().unwrap(),
        "error: stopped before writing every event, since stdout was not read"
    );
}

#[test]
fn stops_when_its_events_are_not_read_while_it_runs() {
    let project = tempfile::tempdir().unwrap();
    let mut run = start_with_a_large_dmp(project.path());
    stuck_writing(project.path(), &mut run);

    // Stdin stays open, so only the 30 seconds that the writer stays behind stop it.
    assert_eq!(
        run.exit_code_within(Duration::from_secs(30) + PATIENCE),
        Some(1)
    );
    assert_eq!(
        run.stderr_until("error:").pop().unwrap(),
        "error: stopped, since stdout was not read fast enough for 30s"
    );
}

/// A folder that is set up, with a DMP file to check its changes against, and the arguments of a
/// run in it that asks the model at `endpoint`.
fn set_up_folder_with_a_dmp() -> (tempfile::TempDir, String) {
    let (root, dmp_file) = unset_folder_with_a_dmp();
    Project::new(root.path().to_path_buf())
        .save_config(&Config {
            damap: DamapConfig {
                frontend_url: "https://damap.example.org".to_string(),
                dmp_id: None,
            },
            ai: None,
        })
        .unwrap();
    (root, dmp_file)
}

/// Waits for the first run in `root` to save the folder's state.
fn until_state_is_saved(root: &Path) -> std::path::PathBuf {
    let state = root.join(".fair-witness/state.json");
    for _ in 0..PATIENCE.as_millis() / 20 {
        if state.exists() {
            return state;
        }
        thread::sleep(Duration::from_millis(20));
    }
    panic!("no saved state in time");
}

fn in_line(explanation: &str) -> Reply {
    tool_call(
        "report_verdict",
        json!({ "contradicts": false, "explanation": explanation }),
    )
    .into()
}

#[test]
fn reports_what_changed_while_it_was_stopped_once_and_tells_the_model() {
    let (root, dmp_file) = set_up_folder_with_a_dmp();
    let root = root.path();
    std::fs::write(root.join("edited.csv"), "old").unwrap();
    std::fs::write(root.join("deleted.csv"), "old").unwrap();
    let (endpoint, server) = fake_model(vec![in_line("All as planned."), in_line("Later too.")]);
    let arguments = [
        "--dmp-file",
        &dmp_file,
        "--ai-url",
        &endpoint,
        "--model",
        "test",
        "--skip-model-check",
    ];

    // The first run has nothing to compare with, and reports nothing.
    let run = Run::start(root, &arguments);
    let state = until_state_is_saved(root);
    assert_eq!(run.stop(), Some(0));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&state).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    assert!(
        std::fs::read_to_string(root.join(".fair-witness/.gitignore"))
            .unwrap()
            .lines()
            .any(|line| line == "state.json")
    );

    std::fs::write(root.join("created.csv"), "new").unwrap();
    std::fs::write(root.join("edited.csv"), "edited").unwrap();
    std::fs::remove_file(root.join("deleted.csv")).unwrap();
    let run = Run::start(root, &arguments);
    let events = run.events_until_verdict();
    assert_eq!(run.stop(), Some(0));
    assert_eq!(
        events[0],
        json!({
            "event": "changes",
            "set": 1,
            "changes": [
                { "deleted": "deleted.csv" },
                { "created": "created.csv" },
                { "changed": "edited.csv" }
            ],
            "since_last_run": true
        })
    );

    // Its verdict moved the state, so the next start has nothing to report.
    let run = Run::start(root, &arguments);
    run.stderr_until("Comparing");
    std::fs::write(root.join("later.csv"), "new").unwrap();
    let events = run.events_until_verdict();
    assert_eq!(run.stop(), Some(0));
    assert_eq!(
        events[0],
        json!({ "event": "changes", "set": 1, "changes": [{ "created": "later.csv" }] })
    );
    let requests = server.join().unwrap();
    let prompt = requests[0].1["messages"][1]["content"].as_str().unwrap();
    assert!(
        prompt.contains("since fair-witness last ran, while it was not watching:"),
        "{prompt}"
    );
    let prompt = requests[1].1["messages"][1]["content"].as_str().unwrap();
    assert!(
        prompt.ends_with("in the project folder:\ncreated: later.csv"),
        "{prompt}"
    );
}

#[test]
fn loses_nothing_when_it_is_killed() {
    let (root, dmp_file) = set_up_folder_with_a_dmp();
    let root = root.path();
    let (endpoint, _server) = fake_model(vec![
        in_line("Decided, but not saved yet."),
        in_line("Decided again."),
    ]);
    let arguments = [
        "--dmp-file",
        &dmp_file,
        "--ai-url",
        &endpoint,
        "--model",
        "test",
        "--skip-model-check",
    ];
    let mut run = Run::start(root, &arguments);
    until_state_is_saved(root);
    std::fs::write(root.join("reviewed.csv"), "a").unwrap();
    run.events_until_verdict();
    std::fs::write(root.join("not-reviewed.csv"), "b").unwrap();

    // SIGKILL, where `run` can save nothing.
    run.child.kill().unwrap();
    run.child.wait().unwrap();

    // The verdict came within the minute the state is not saved for, so it is reported again.
    let run = Run::start(root, &arguments);
    let events = run.events_until_verdict();
    assert_eq!(run.stop(), Some(0));
    assert_eq!(
        events[0],
        json!({
            "event": "changes",
            "set": 1,
            "changes": [{ "created": "not-reviewed.csv" }, { "created": "reviewed.csv" }],
            "since_last_run": true
        })
    );
}

#[test]
fn says_in_the_failed_event_when_a_set_goes_again_and_ends_with_its_verdict() {
    let (root, dmp_file) = unset_folder_with_a_dmp();
    let replies: Vec<Reply> = vec![
        one_token().into(),
        too_many_requests(Some("86400"), "Daily quota exceeded."),
        tool_call(
            "report_verdict",
            json!({ "contradicts": false, "explanation": "Soil samples, as planned." }),
        )
        .into(),
    ];
    let (endpoint, server) = fake_model(replies);

    let run = Run::start(
        root.path(),
        &[
            "--dmp-file",
            &dmp_file,
            "--ai-url",
            &endpoint,
            "--model",
            "test",
            "--retry-wait-ms=20",
        ],
    );
    run.stderr_until("Comparing");
    std::fs::write(root.path().join("samples.csv"), "ph\n6.5\n").unwrap();
    let events = run.events_until_verdict();

    let of_the_set: Vec<&Value> = events
        .iter()
        .filter(|event| event["event"] != "trace")
        .collect();
    assert_eq!(
        of_the_set,
        [
            &json!({ "event": "changes", "set": 1, "changes": [{ "created": "samples.csv" }] }),
            &json!({ "event": "reviewing", "set": 1 }),
            &json!({
                "event": "review_failed",
                "set": 1,
                "error": "the model test answered 429 Too Many Requests and asks to wait 86400 s, \
                          longer than fair-witness waits (60 s): the API answered 429 Too Many \
                          Requests: Daily quota exceeded.",
                "attempt": 1,
                "retry_in_ms": 20
            }),
            &json!({ "event": "reviewing", "set": 1 }),
            &json!({
                "event": "verdict",
                "set": 1,
                "verdict": { "contradicts": false, "explanation": "Soil samples, as planned." }
            }),
        ]
    );
    assert_eq!(server.join().unwrap().len(), 3);
    assert_eq!(run.stop(), Some(0));
}
