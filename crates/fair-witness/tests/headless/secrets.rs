//! Where the API key and the DAMAP login may be sent.

use std::net::TcpListener;
use std::process::{Command, Stdio};

use fair_witness_core::model::{Effort, ModelChoice};
use fair_witness_core::net::WebUrl;
use fair_witness_core::project::{
    AiConfig, ApiKey, Config, Credentials, DamapConfig, DamapLogin, Project,
};
use fair_witness_core::testing::{failure, fake_model, one_token};
use serde_json::{Value, json};

use super::harness::*;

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
