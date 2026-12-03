use super::*;
use crate::model::Effort;
use crate::testing::rda_dmp;

#[test]
fn creates_the_ignore_template_without_overwriting_an_existing_file() {
    let root = tempfile::tempdir().unwrap();
    let project = Project::new(root.path().to_path_buf());
    let path = root.path().join(DIR_NAME).join(IGNORE_FILE);

    project.create().unwrap();

    assert_eq!(fs::read_to_string(&path).unwrap(), IGNORE_TEMPLATE);
    for contents in [b"scratch/\n!scratch/keep.csv\n\xff".as_slice(), b""] {
        fs::write(&path, contents).unwrap();

        project.create().unwrap();

        assert_eq!(fs::read(&path).unwrap(), contents);
    }
}

#[test]
fn uses_the_saved_dmp_only_for_the_dmp_and_damap_it_came_from() {
    let root = tempfile::tempdir().unwrap();
    let project = Project::new(root.path().to_path_buf());
    project.create().unwrap();
    let path = root.path().join(DIR_NAME).join(MADMP_FILE);
    // A copy saved before copies said where they came from, one of the old maDMP export, and
    // one edited by hand to hold no `dmp`.
    for old in [
        r#"{"title": "old"}"#,
        r#"{"damap_url": "https://a.example.org", "dmp_id": 3, "madmp": {"title": "old"}}"#,
        r#"{"damap_url": "https://a.example.org", "dmp_id": 3, "rda": {"title": "old"}}"#,
    ] {
        fs::write(&path, old).unwrap();
        assert_eq!(project.saved_dmp("https://a.example.org", 3).unwrap(), None);
    }

    let document = rda_dmp(serde_json::json!({ "dmp": { "title": "three" }, "id": "3" }));
    project
        .save_dmp("https://a.example.org", 3, &document)
        .unwrap();

    assert_eq!(
        project.saved_dmp("https://a.example.org", 3).unwrap(),
        Some(document)
    );
    assert_eq!(project.saved_dmp("https://a.example.org", 4).unwrap(), None);
    assert_eq!(project.saved_dmp("https://b.example.org", 3).unwrap(), None);
}

#[test]
fn gives_runs_that_start_together_their_own_log() {
    let root = tempfile::tempdir().unwrap();
    let project = Project::new(root.path().to_path_buf());
    let started: Timestamp = "2026-10-23T13:48:15.816Z".parse().unwrap();

    let logs: Vec<RunLog> = (0..2)
        .map(|_| project.run_log_at(started).unwrap())
        .collect();

    let log = root.path().join(".fair-witness/log");
    assert_eq!(
        logs.iter()
            .flat_map(|run| [run.events.clone(), run.diagnostics.clone()])
            .collect::<Vec<_>>(),
        [
            log.join("2026-10-23T13-48-15.816Z-events.jsonl"),
            log.join("2026-10-23T13-48-15.816Z-diagnostics.log"),
            log.join("2026-10-23T13-48-15.816Z-2-events.jsonl"),
            log.join("2026-10-23T13-48-15.816Z-2-diagnostics.log"),
        ]
    );
    #[cfg(unix)]
    for run in &logs {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&run.events).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
}

#[test]
fn adds_to_the_end_of_a_log_and_can_cut_it_back() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("events.jsonl");
    fs::write(&path, "{\"set\":1}\n").unwrap();

    let mut file = append_private(&path).unwrap();
    file.write_all(b"{\"set\":2}\n{\"se").unwrap();
    file.set_len(20).unwrap();

    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        "{\"set\":1}\n{\"set\":2}\n"
    );
}

#[test]
fn finds_the_project_from_a_subfolder() {
    let root = tempfile::tempdir().unwrap();
    let project = Project::new(root.path().to_path_buf());
    let subfolder = root.path().join("data/raw");
    fs::create_dir_all(&subfolder).unwrap();
    assert!(Project::find(&subfolder).is_none());

    project.create().unwrap();

    assert_eq!(Project::find(&subfolder).unwrap().root(), root.path());
}

#[test]
fn loads_the_config_it_saved() {
    let root = tempfile::tempdir().unwrap();
    let project = Project::new(root.path().to_path_buf());
    assert!(project.config().unwrap().is_none());

    project
        .save_config(&Config {
            damap: DamapConfig {
                frontend_url: "http://localhost:8085".to_string(),
                dmp_id: Some(7),
            },
            ai: Some(AiConfig {
                url: "https://api.example.org/v1".to_string(),
                choice: ModelChoice {
                    model: "small".to_string(),
                    effort: "low".parse().unwrap(),
                },
            }),
        })
        .unwrap();

    assert_eq!(
        fs::read_to_string(root.path().join(".fair-witness/config.toml")).unwrap(),
        "[damap]\nfrontend_url = \"http://localhost:8085\"\ndmp_id = 7\n\n\
         [ai]\nurl = \"https://api.example.org/v1\"\nmodel = \"small\"\neffort = \"low\"\n"
    );
    let config = project.config().unwrap().unwrap();
    assert_eq!(config.damap.dmp_id, Some(7));
    assert_eq!(config.ai.unwrap().choice.effort.sent(), Some("low"));
}

#[test]
fn loads_the_model_settings_that_earlier_versions_saved() {
    let root = tempfile::tempdir().unwrap();
    let project = Project::new(root.path().to_path_buf());
    project.create().unwrap();
    let loaded = |ai: &str| {
        fs::write(
            root.path().join(".fair-witness/config.toml"),
            format!("[damap]\nfrontend_url = \"https://damap.example.org\"\n\n[ai]\n{ai}"),
        )
        .unwrap();
        project.config().unwrap().unwrap().ai.unwrap()
    };
    let small = |effort: &str| AiConfig {
        url: "https://api.example.org/v1".to_string(),
        choice: ModelChoice {
            model: "small".to_string(),
            effort: effort.parse().unwrap(),
        },
    };

    assert_eq!(
        [
            // From before there were efforts.
            loaded("url = \"https://api.example.org/v1\"\nmodel = \"small\"\n"),
            loaded("url = \"https://api.example.org/v1\"\nmodel = \"small\"\neffort = \"high\"\n"),
            // As edited by hand.
            loaded("effort = \"high\"\nmodel = \"small\"\nurl = \"https://api.example.org/v1\"\n"),
        ],
        [small("default"), small("high"), small("high")]
    );
}

#[test]
fn saves_a_model_only_for_the_api_chosen_in_setup() {
    let root = tempfile::tempdir().unwrap();
    let project = Project::new(root.path().to_path_buf());
    let large = ModelChoice {
        model: "large".to_string(),
        effort: "high".parse().unwrap(),
    };
    let save = |url: &str| {
        project
            .save_model_choice(url, &large)
            .map_err(|e| e.to_string())
    };
    let mut config = Config {
        damap: DamapConfig {
            frontend_url: "https://damap.example.org".to_string(),
            dmp_id: Some(7),
        },
        ai: None,
    };
    let not_set_up = save("https://api.example.org/v1");
    project.save_config(&config).unwrap();
    let no_model = save("https://api.example.org/v1");
    // As an earlier `setup` saved it when typed with a trailing `/`.
    config.ai = Some(AiConfig {
        url: "https://api.example.org/v1/".to_string(),
        choice: ModelChoice {
            model: "small".to_string(),
            effort: Effort::default(),
        },
    });
    project.save_config(&config).unwrap();

    assert_eq!(
        [
            not_set_up,
            no_model,
            save("https://other.example.org/v1"),
            save("API.example.org/v1"),
        ],
        [
            Err("this folder is not set up any more".to_string()),
            Err("no AI model is set up any more".to_string()),
            Err(
                "https://other.example.org/v1 is not the API chosen in `fair-witness setup`"
                    .to_string()
            ),
            Ok(()),
        ]
    );
    config.ai.as_mut().unwrap().choice = large.clone();
    assert_eq!(project.config().unwrap().unwrap(), config);
}

#[test]
fn reads_any_effort_name_but_an_empty_one() {
    let root = tempfile::tempdir().unwrap();
    let project = Project::new(root.path().to_path_buf());
    project.create().unwrap();
    let effort = |line: &str| {
        fs::write(
            root.path().join(".fair-witness/config.toml"),
            format!(
                "[damap]\nfrontend_url = \"http://localhost:8085\"\n\n\
                 [ai]\nurl = \"https://api.example.org/v1\"\nmodel = \"small\"\n{line}"
            ),
        )
        .unwrap();
        match project.config() {
            Ok(config) => Ok(config
                .unwrap()
                .ai
                .unwrap()
                .choice
                .effort
                .sent()
                .map(str::to_string)),
            Err(e) => Err(format!("{:#}", e.root_cause())),
        }
    };

    assert_eq!(
        effort("effort = \"ultra\"\n"),
        Ok(Some("ultra".to_string()))
    );
    assert_eq!(effort("effort = \"default\"\n"), Ok(None));
    assert_eq!(effort(""), Ok(None));
    let refused = effort("effort = \" low\"\n").unwrap_err();
    assert!(
        refused.contains(
            "\" low\" is not a reasoning effort; name one such as `low` or `high`, or \
             `default` to send none"
        ),
        "{refused}"
    );
}

/// A login to the DAMAP at damap.example.org and a key for the API at api.example.org.
fn secrets() -> Credentials {
    Credentials {
        damap: Some(DamapLogin {
            url: "https://damap.example.org".to_string(),
            login_server: Some("https://login.example.org/realms/damap".to_string()),
            refresh_token: "refresh".to_string(),
        }),
        ai: Some(ApiKey {
            url: WebUrl::parse("https://api.example.org/v1").unwrap(),
            key: "sk-test".to_string(),
        }),
    }
}

#[test]
fn gives_each_secret_only_to_the_servers_it_was_saved_for() {
    let Credentials {
        damap: Some(login),
        ai: Some(key),
    } = secrets()
    else {
        unreachable!()
    };
    let from_before = DamapLogin {
        login_server: None,
        ..login.clone()
    };
    let login_server = "https://login.example.org/realms/damap";

    assert_eq!(
        [
            login.refresh_token_for("damap.example.org/", &format!("{login_server}/")),
            login.refresh_token_for("https://other.example.org", login_server),
            login.refresh_token_for(
                "https://damap.example.org",
                "https://login.other.org/realms/damap"
            ),
            from_before.refresh_token_for(
                "https://damap.example.org",
                "https://login.other.org/realms/damap"
            ),
        ]
        .map(|token| token.map_err(|e| e.to_string())),
        [
            Ok("refresh"),
            Err(
                "the saved DAMAP login is for https://damap.example.org, not \
                 https://other.example.org"
                    .to_string()
            ),
            Err("the saved DAMAP login is from the login server at \
                 https://login.example.org/realms/damap, but https://damap.example.org now \
                 logs in at https://login.other.org/realms/damap"
                .to_string()),
            Ok("refresh"),
        ]
    );
    assert_eq!(
        ["API.example.org/v1/", "https://api.example.org/v2"]
            .map(|url| key.for_api(&WebUrl::parse(url).unwrap())),
        [Some("sk-test"), None]
    );
}

#[test]
fn refuses_an_api_key_saved_for_what_is_not_a_web_address() {
    let root = tempfile::tempdir().unwrap();
    let project = Project::new(root.path().to_path_buf());
    project.create().unwrap();
    let path = root.path().join(DIR_NAME).join(CREDENTIALS_FILE);
    fs::write(
        &path,
        "[ai]\nurl = \"ftp://api.example.org\"\napi_key = \"sk-test\"\n",
    )
    .unwrap();

    assert_eq!(
        format!("{:#}", project.credentials().unwrap_err()),
        format!(
            "{} is not valid: TOML parse error at line 2, column 7\n  |\n2 | url = \
             \"ftp://api.example.org\"\n  |       ^^^^^^^^^^^^^^^^^^^^^^^\nftp://api.example.org \
             is not a web address like https://example.org\n",
            path.display()
        )
    );
}

#[test]
fn saves_the_secrets_of_earlier_versions_with_the_servers_in_the_config_once() {
    let root = tempfile::tempdir().unwrap();
    let project = Project::new(root.path().to_path_buf());
    let path = root.path().join(DIR_NAME).join(CREDENTIALS_FILE);
    let config = |damap: &str, ai: Option<&str>| {
        project
            .save_config(&Config {
                damap: DamapConfig {
                    frontend_url: damap.to_string(),
                    dmp_id: None,
                },
                ai: ai.map(|url| AiConfig {
                    url: url.to_string(),
                    choice: ModelChoice {
                        model: "small".to_string(),
                        effort: Effort::default(),
                    },
                }),
            })
            .unwrap();
    };
    config(
        "https://damap.example.org",
        Some("https://api.example.org/v1"),
    );
    fs::write(
        &path,
        "refresh_token = \"refresh\"\napi_key = \"sk-test\"\n",
    )
    .unwrap();

    let read = project.credentials().unwrap();
    config(
        "https://other.example.org",
        Some("https://other.example.org/v1"),
    );

    let from_before = Credentials {
        damap: Some(DamapLogin {
            login_server: None,
            ..secrets().damap.unwrap()
        }),
        ..secrets()
    };
    assert_eq!(read, from_before);
    assert_eq!(project.credentials().unwrap(), from_before);
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        "[damap]\nurl = \"https://damap.example.org\"\nrefresh_token = \"refresh\"\n\n\
         [ai]\nurl = \"https://api.example.org/v1\"\napi_key = \"sk-test\"\n"
    );
    // As when `setup` stopped after it saved the key and before it saved the API.
    config("https://damap.example.org", None);
    fs::write(&path, "api_key = \"sk-test\"\n").unwrap();
    assert_eq!(project.credentials().unwrap(), Credentials::default());
    assert_eq!(fs::read_to_string(&path).unwrap(), "");
}

#[test]
fn keeps_the_credentials_and_the_dmp_private() {
    let root = tempfile::tempdir().unwrap();
    let project = Project::new(root.path().to_path_buf());
    project.create().unwrap();
    let dir = root.path().join(DIR_NAME);
    // As a sync client or `chmod -R g+rX` leaves them.
    for name in [CREDENTIALS_FILE, MADMP_FILE] {
        fs::write(dir.join(name), "").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(dir.join(name), fs::Permissions::from_mode(0o644)).unwrap();
        }
    }
    assert_eq!(project.credentials().unwrap(), Credentials::default());
    // As an earlier version wrote it.
    fs::write(
        dir.join(".gitignore"),
        "credentials.toml\nmadmp.json\nmadmp.json.partial\nlog/\n",
    )
    .unwrap();

    project.save_credentials(&secrets()).unwrap();

    assert_eq!(
        fs::read_to_string(dir.join(".gitignore")).unwrap(),
        "credentials.toml\nmadmp.json\nstate.json\n*.part\nmadmp.json.partial\nlog/\nrecording/\n"
    );
    project
        .save_dmp(
            "https://a.example.org",
            3,
            &rda_dmp(serde_json::json!({ "dmp": {} })),
        )
        .unwrap();
    assert_eq!(project.credentials().unwrap(), secrets());
    #[cfg(unix)]
    for name in [CREDENTIALS_FILE, MADMP_FILE] {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(dir.join(name)).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600, "{name}");
    }
}

#[cfg(unix)]
#[test]
fn replaces_a_symlink_instead_of_writing_through_it() {
    let root = tempfile::tempdir().unwrap();
    let project = Project::new(root.path().to_path_buf());
    project.create().unwrap();
    let data = root.path().join("data.csv");
    fs::write(&data, "").unwrap();
    let path = root.path().join(DIR_NAME).join(CREDENTIALS_FILE);
    std::os::unix::fs::symlink(&data, &path).unwrap();

    project
        .save_credentials(&Credentials {
            damap: None,
            ..secrets()
        })
        .unwrap();

    assert_eq!(fs::read_to_string(&data).unwrap(), "");
    assert!(fs::symlink_metadata(&path).unwrap().is_file());
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        "[ai]\nurl = \"https://api.example.org/v1\"\napi_key = \"sk-test\"\n"
    );
}

#[test]
fn keeps_the_old_file_when_writing_the_new_one_fails() {
    let root = tempfile::tempdir().unwrap();
    let project = Project::new(root.path().to_path_buf());
    project.save_credentials(&secrets()).unwrap();
    let dir = root.path().join(DIR_NAME);
    let path = dir.join(CREDENTIALS_FILE);
    let saved = fs::read_to_string(&path).unwrap();

    // As when the disk fills up halfway through.
    let error = replace_file(&dir, CREDENTIALS_FILE, true, |file| {
        file.write_all(b"refresh_tok")?;
        Err(io::Error::other("no space left on device"))
    })
    .unwrap_err();

    assert_eq!(
        format!("{error:#}"),
        format!(
            "could not write {}: no space left on device",
            path.display()
        )
    );
    assert_eq!(fs::read_to_string(&path).unwrap(), saved);
    let mut names: Vec<_> = fs::read_dir(&dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    names.sort();
    assert_eq!(names, [".gitignore", CREDENTIALS_FILE, IGNORE_FILE]);
}
