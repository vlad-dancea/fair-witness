//! Where the DMP comes from: a file, DAMAP, or the saved copy when DAMAP fails.

use fair_witness_core::project::{Config, Credentials, DamapConfig, DamapLogin, Project};
use fair_witness_core::testing::{Download, answer, fake_damap, fake_model, one_token};
use serde_json::{Value, json};

use super::harness::*;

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
    let (endpoint, server) = fake_model(vec![
        one_token(),
        no_contradiction("As planned."),
        no_contradiction("As planned."),
        no_contradiction("As planned."),
        no_contradiction("As planned."),
    ]);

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
    let (endpoint, server) = fake_model(vec![
        one_token(),
        no_contradiction("As planned."),
        no_contradiction("As planned."),
        no_contradiction("As planned."),
        no_contradiction("As planned."),
    ]);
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
        no_contradiction("Notes are not data."),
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
