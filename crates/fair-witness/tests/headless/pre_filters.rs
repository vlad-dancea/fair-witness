//! Jev deciding before the model: which sets reach the model, what happens when Jev fails, and
//! when Jev's key is needed.

use std::net::SocketAddr;

use fair_witness_core::testing::{GitRepo, Reply, failure, fake_model, fake_model_by};
use serde_json::{Value, json};

use super::harness::*;

/// A repository of two commits: one adds analysis code and one adds data.
fn code_then_data() -> GitRepo {
    let repo = GitRepo::new();
    repo.write("analysis.py", "print('fit')\n");
    repo.commit("Add the analysis");
    repo.write("data.csv", "id,moisture\n1,0.31\n");
    repo.commit("Add data");
    repo
}

fn decision(answers: Value) -> Reply {
    json!({ "model": "typesafe/jev-1.14-20261014", "answers": answers }).into()
}

fn choice(name: &str) -> Value {
    json!({ "type": "choice", "choice": name, "confidence": 0.97, "probabilities": { name: 0.97 } })
}

fn noul(noul: f64) -> Value {
    json!({ "type": "noul", "noul": noul })
}

/// Jev's answer about a file it takes for analysis code, which clears the file.
fn code() -> Reply {
    decision(json!({ "kind": choice("code") }))
}

/// Jev's answer about a data file that belongs to none of the DMP's datasets, which passes the
/// set on.
fn unplanned_data() -> Reply {
    decision(json!({ "kind": choice("data"), "belongs": noul(0.1), "identifies": noul(0.01) }))
}

/// The path of the file a request to Jev asks about.
fn file_in(request: &(String, Value)) -> &str {
    request.1["state"]["file"]["path"].as_str().unwrap()
}

/// Replays `repo` with a model at `model` and `arguments` after the others, and gives back each
/// `step` event as its set, step and outcome, each verdict as its set and the step that gave
/// it, and the lines on stderr.
fn replay(repo: &GitRepo, model: &str, arguments: &[&str]) -> (Vec<String>, Vec<String>) {
    let (root, dmp_file) = unset_folder_with_a_dmp();
    let mut all = vec![
        path(repo.path()),
        "--dmp-file",
        &dmp_file,
        "--ai-url",
        model,
        "--model",
        "test",
        "--skip-model-check",
    ];
    all.extend(arguments);
    let mut run = Run::replay(root.path(), &all, &[]);
    let events: Vec<String> = run
        .stdout
        .iter()
        .filter_map(|line| {
            let event: Value = serde_json::from_str(&line).unwrap();
            let set = &event["set"];
            let step = event["step"].as_str()?;
            match event["event"].as_str()? {
                "step" => {
                    let outcome = event["outcome"].as_object().unwrap();
                    let (outcome, _) = outcome.iter().next().unwrap();
                    Some(format!("#{set} {step} {outcome}"))
                }
                "verdict" => Some(format!("#{set} verdict by {step}")),
                _ => None,
            }
        })
        .collect();
    assert_eq!(run.exit_code(), Some(0));
    (events, run.stop_with_stderr().1)
}

#[test]
fn sends_the_model_only_the_sets_that_jev_does_not_clear() {
    let repo = code_then_data();
    let (jev, jev_server) = fake_model_by(2, |body| {
        match body["state"]["file"]["path"].as_str().unwrap() {
            "analysis.py" => code(),
            _ => unplanned_data(),
        }
    });
    let (model, model_server) = fake_model(vec![no_contradiction("Data as planned.")]);

    let (events, stderr) = replay(
        &repo,
        &model,
        &["--pre-filters=jev-files", &format!("--jev-url={jev}")],
    );

    assert_eq!(
        events,
        [
            "#1 jev-files decided",
            "#1 verdict by jev-files",
            "#2 jev-files undecided",
            "#2 model decided",
            "#2 verdict by model",
        ]
    );
    let asked_jev = jev_server.join().unwrap();
    assert_eq!(
        asked_jev.iter().map(file_in).collect::<Vec<_>>(),
        ["analysis.py", "data.csv"]
    );
    let asked_model = model_server.join().unwrap();
    assert_eq!(asked_model.len(), 1, "only the data reaches the model");
    let sent = asked_model[0].1["messages"].to_string();
    assert!(
        sent.contains("data.csv") && !sent.contains("analysis.py"),
        "{sent}"
    );
    assert_eq!(
        stderr.last().unwrap(),
        "Jev clears harmless change sets first (jev-files)."
    );
}

#[test]
fn sends_every_set_to_the_model_and_nothing_to_jev_with_pre_filters_none() {
    let repo = code_then_data();
    let (model, model_server) = fake_model(vec![
        no_contradiction("Code is not data."),
        no_contradiction("Data as planned."),
    ]);

    let (events, stderr) = replay(
        &repo,
        &model,
        &[
            "--pre-filters=none",
            &format!("--jev-url=http://{}", hangs_up()),
        ],
    );

    assert_eq!(
        events,
        [
            "#1 model decided",
            "#1 verdict by model",
            "#2 model decided",
            "#2 verdict by model",
        ]
    );
    assert_eq!(model_server.join().unwrap().len(), 2);
    assert!(
        !stderr.iter().any(|line| line.contains("Jev")),
        "{stderr:?}"
    );
}

#[test]
fn gives_each_set_the_model_s_verdict_when_jev_fails() {
    let (failing, _jev_server) = fake_model_by(2, |_| {
        failure("500 Internal Server Error", "The provider is down.")
    });
    let unreachable: SocketAddr = hangs_up();
    for jev in [failing, format!("http://{unreachable}/api/v1")] {
        let repo = code_then_data();
        let (model, model_server) = fake_model(vec![
            no_contradiction("Code is not data."),
            no_contradiction("Data as planned."),
        ]);

        let (events, _) = replay(
            &repo,
            &model,
            &["--pre-filters=jev-files", &format!("--jev-url={jev}")],
        );

        assert_eq!(
            events,
            [
                "#1 jev-files failed",
                "#1 model decided",
                "#1 verdict by model",
                "#2 jev-files failed",
                "#2 model decided",
                "#2 verdict by model",
            ],
            "with Jev at {jev}"
        );
        assert_eq!(model_server.join().unwrap().len(), 2, "with Jev at {jev}");
    }
}

#[test]
fn stops_before_reviewing_when_jev_on_another_machine_has_no_key() {
    let repo = code_then_data();
    let (root, dmp_file) = unset_folder_with_a_dmp();
    let model = format!("http://{}/v1", hangs_up());

    let mut run = Run::replay(
        root.path(),
        &[
            path(repo.path()),
            "--dmp-file",
            &dmp_file,
            "--ai-url",
            &model,
            "--model",
            "test",
        ],
        &[("FAIR_WITNESS_PRE_FILTERS", "jev-files")],
    );

    assert_eq!(run.exit_code(), Some(2));
    assert_eq!(
        run.stderr_until("error:").last().unwrap(),
        "error: Jev at https://openrouter.ai/api/v1 needs an API key. Set \
         FAIR_WITNESS_JEV_API_KEY or pass --jev-api-key, or pass --pre-filters=none to send \
         every change set to the model"
    );
}

#[test]
fn watches_without_a_jev_key_when_it_checks_nothing() {
    let (root, _) = set_up_folder_with_a_dmp();

    let run = Run::start_with(
        root.path(),
        &[],
        &[("FAIR_WITNESS_PRE_FILTERS", "jev-files")],
    );

    run.stderr_until("Changes are not checked.");
    assert_eq!(run.stop(), Some(0));
}
