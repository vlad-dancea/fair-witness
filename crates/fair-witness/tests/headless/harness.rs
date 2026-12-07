//! Starting the binary and building the folders and fake servers the tests run it against.

use std::io::{BufRead, BufReader, Read};
use std::net::{SocketAddr, TcpListener};
use std::path::Path;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::Duration;

use fair_witness_core::project::{Config, DamapConfig, Project};
use fair_witness_core::testing::tool_call;
use serde_json::{Value, json};

/// Long enough for the watcher to wait out its debounce and the review to finish.
pub(crate) const PATIENCE: Duration = Duration::from_secs(10);

pub(crate) const DMP: &str =
    r#"{"dmp": {"title": "Soil samples", "dataset": [{"personal_data": "no"}]}}"#;

pub(crate) struct Run {
    pub child: Child,
    pub stdin: Option<ChildStdin>,
    pub stdout: Receiver<String>,
    /// stdout when nothing reads it, kept so the pipe stays open.
    pub unread: Option<ChildStdout>,
    stderr: Receiver<String>,
}

impl Run {
    /// Starts `fair-witness run --headless` in the folder `here`.
    pub(crate) fn start(here: &Path, arguments: &[&str]) -> Self {
        Self::start_with(here, arguments, &[])
    }

    pub(crate) fn start_with(here: &Path, arguments: &[&str], env: &[(&str, &str)]) -> Self {
        let mut run = Self::start_unread(here, arguments, env);
        run.stdout = lines(run.unread.take().unwrap());
        run
    }

    /// Like `start_with`, but nothing reads stdout, as with a reader that stopped reading.
    pub(crate) fn start_unread(here: &Path, arguments: &[&str], env: &[(&str, &str)]) -> Self {
        Self::spawn(here, &["run", "--headless"], arguments, env, Stdio::piped())
    }

    /// Starts `fair-witness replay` in the folder `here` with stdin closed, as a script that
    /// runs it from a job or with `</dev/null` does.
    pub(crate) fn replay(here: &Path, arguments: &[&str], env: &[(&str, &str)]) -> Self {
        let mut run = Self::spawn(here, &["replay"], arguments, env, Stdio::null());
        run.stdout = lines(run.unread.take().unwrap());
        run
    }

    /// Starts `fair-witness record` in the folder `here` with stdin closed.
    pub(crate) fn record(here: &Path) -> Self {
        let mut run = Self::spawn(here, &["record"], &[], &[], Stdio::null());
        run.stdout = lines(run.unread.take().unwrap());
        run
    }

    fn spawn(
        here: &Path,
        command: &[&str],
        arguments: &[&str],
        env: &[(&str, &str)],
        stdin: Stdio,
    ) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_fair-witness"))
            .current_dir(here)
            .args(command)
            .args(arguments)
            .env("FAIR_WITNESS_DEBOUNCE_MS", "50")
            .env_remove("FAIR_WITNESS_AI_URL")
            .env_remove("FAIR_WITNESS_API_KEY")
            .env_remove("FAIR_WITNESS_MODEL")
            .env_remove("FAIR_WITNESS_EFFORT")
            .envs(env.iter().copied())
            .stdin(stdin)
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

    /// Takes over `child`, started some other way, whose stderr `stderr` reads.
    #[cfg(windows)]
    pub(crate) fn adopt(child: Child, stderr: Receiver<String>) -> Self {
        Self {
            child,
            stdin: None,
            stdout: mpsc::channel().1,
            unread: None,
            stderr,
        }
    }

    /// The lines on stderr until the one that starts with `prefix`.
    pub(crate) fn stderr_until(&self, prefix: &str) -> Vec<String> {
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
    pub(crate) fn events_until_verdict(&self) -> Vec<Value> {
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
    pub(crate) fn stop(mut self) -> Option<i32> {
        drop(self.stdin.take());
        self.exit_code()
    }

    /// Closes stdin and returns the exit code and the lines on stderr that nothing has read yet.
    pub(crate) fn stop_with_stderr(mut self) -> (Option<i32>, Vec<String>) {
        drop(self.stdin.take());
        let code = self.exit_code();
        (code, self.stderr.iter().collect())
    }

    pub(crate) fn exit_code(&mut self) -> Option<i32> {
        self.exit_code_within(PATIENCE)
    }

    pub(crate) fn exit_code_within(&mut self, patience: Duration) -> Option<i32> {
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

pub(crate) fn lines(output: impl Read + Send + 'static) -> Receiver<String> {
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

pub(crate) fn path(path: &Path) -> &str {
    path.to_str().unwrap()
}

/// An address that closes every connection unanswered, as a server that cannot be reached
/// would. It keeps listening until the tests end, because a port that was only freed can be
/// handed to another test's fake server.
pub(crate) fn hangs_up() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    thread::spawn(move || {
        for connection in listener.incoming() {
            drop(connection);
        }
    });
    address
}

/// A verdict that the changes do not contradict the DMP, from the fake model.
pub(crate) fn no_contradiction(explanation: &str) -> Value {
    tool_call(
        "report_verdict",
        json!({ "contradicts": false, "explanation": explanation }),
    )
}

/// A folder that was never set up, with a DMP file to check its changes against.
pub(crate) fn unset_folder_with_a_dmp() -> (tempfile::TempDir, String) {
    let root = tempfile::tempdir().unwrap();
    let dmp_file = root.path().join("dmp.json");
    std::fs::write(&dmp_file, DMP).unwrap();
    let dmp_file = path(&dmp_file).to_string();
    (root, dmp_file)
}

/// A folder that is set up, with a DMP file to check its changes against.
pub(crate) fn set_up_folder_with_a_dmp() -> (tempfile::TempDir, String) {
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
pub(crate) fn until_state_is_saved(root: &Path) -> std::path::PathBuf {
    let state = root.join(".fair-witness/state.json");
    for _ in 0..PATIENCE.as_millis() / 20 {
        if state.exists() {
            return state;
        }
        thread::sleep(Duration::from_millis(20));
    }
    panic!("no saved state in time");
}
