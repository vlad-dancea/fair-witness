//! `replay --hide`: no hidden path reaches the model or Jev, by name or by content.

use std::sync::mpsc::RecvTimeoutError;

use fair_witness_core::testing::{GitRepo, fake_model, fake_model_by, tool_call};
use serde_json::{Value, json};

use super::harness::*;

/// Text that only the hidden files hold.
const SECRET: &str = "SECRET-final-moisture-0.47";
/// The names of the hidden files, which no request may hold unless the model wrote them.
const HIDDEN_NAMES: [&str; 2] = ["final-madmp", "DMP_comparison"];

/// A repository whose second commit changes only a hidden file and whose third changes a hidden
/// file and the data, with the ids of its commits.
fn with_a_plan() -> (GitRepo, [String; 3]) {
    let repo = GitRepo::new();
    repo.write("data/soil.csv", "id,moisture\n1,0.31\n");
    repo.write(
        "plan/final-madmp.json",
        format!("{{\"note\":\"{SECRET}\"}}\n"),
    );
    repo.write("DMP_comparison.md", format!("Initial vs final: {SECRET}\n"));
    let first = repo.commit("Add the data and the plan");
    repo.write(
        "plan/final-madmp.json",
        format!("{{\"note\":\"{SECRET}!\"}}\n"),
    );
    let second = repo.commit("Update the plan");
    repo.write("data/soil.csv", "id,moisture\n1,0.31\n2,0.29\n");
    repo.write(
        "DMP_comparison.md",
        format!("Initial vs final, again: {SECRET}\n"),
    );
    let third = repo.commit("Add a sample and compare the plans");
    (repo, [first, second, third])
}

/// The events on stdout until the replay ends, without their times. A replay that sends the
/// fake servers more requests than they answer would wait on them, so it fails in time instead.
fn events(run: &Run) -> Vec<Value> {
    let mut events = Vec::new();
    loop {
        match run.stdout.recv_timeout(PATIENCE) {
            Ok(line) => {
                let mut event: Value = serde_json::from_str(&line).unwrap();
                event.as_object_mut().unwrap().remove("time");
                events.push(event);
            }
            Err(RecvTimeoutError::Disconnected) => return events,
            Err(RecvTimeoutError::Timeout) => panic!("the replay did not end in time: {events:?}"),
        }
    }
}

/// The text of each message of `request` that the model did not write: the prompt, the DMP, the
/// changes and the tools' answers.
fn not_from_the_model(request: &Value) -> Vec<String> {
    request["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|message| message["role"] != "assistant")
        .map(|message| message["content"].to_string())
        .collect()
}

#[test]
fn keeps_hidden_paths_from_the_sets_the_model_and_jev() {
    let (repo, [first, second, third]) = with_a_plan();
    let (root, dmp_file) = unset_folder_with_a_dmp();
    let hide_file = root.path().join("hide");
    std::fs::write(
        &hide_file,
        "# The comparison of the plans\nDMP_comparison.md\n",
    )
    .unwrap();
    // Jev asks once about each set and once about each changed file it may see, which is
    // `data/soil.csv` alone in both sets. An answer without the asked question decides nothing.
    let (jev, jev_server) = fake_model_by(4, |_| {
        json!({ "model": "typesafe/jev-1.14-20261014", "answers": {} }).into()
    });
    // In the first review the model tries every tool on the hidden paths and on a path that is
    // not there, which it answers the same way.
    let read = |path: &str| tool_call("read_file", json!({ "path": path }));
    let list = |path: &str| tool_call("list_dir", json!({ "path": path }));
    let (model, model_server) = fake_model(vec![
        tool_call("list_changes", json!({})),
        list("."),
        list("plan"),
        read("plan/final-madmp.json"),
        read("DMP_comparison.md"),
        read("data/missing.csv"),
        no_contradiction("Soil samples, as planned."),
        no_contradiction("One more sample."),
    ]);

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
            "--skip-model-check",
            "--pre-filters=jev-set,jev-files",
            &format!("--jev-url={jev}"),
            "--hide",
            "plan/",
            "--hide-file",
            path(&hide_file),
        ],
        &[],
    );
    let events: Vec<Value> = events(&run)
        .into_iter()
        .filter(|event| {
            matches!(
                event["event"].as_str(),
                Some("changes" | "hidden" | "verdict")
            )
        })
        .collect();
    assert_eq!(run.exit_code(), Some(0));
    let (_, stderr) = run.stop_with_stderr();

    let verdict = |set: usize, explanation: &str| {
        json!({ "event": "verdict", "set": set, "step": "model",
                "verdict": { "contradicts": false, "explanation": explanation } })
    };
    assert_eq!(
        events,
        [
            json!({ "event": "changes", "set": 1, "changes": [{ "created": "data/soil.csv" }],
                    "commit": first }),
            verdict(1, "Soil samples, as planned."),
            json!({ "event": "hidden", "commit": second, "paths": ["plan/final-madmp.json"] }),
            json!({ "event": "changes", "set": 2, "changes": [{ "changed": "data/soil.csv" }],
                    "commit": third }),
            verdict(2, "One more sample."),
        ]
    );
    assert!(
        stderr.contains(
            &r#"Hides the paths that these patterns match: ["plan/","DMP_comparison.md"]"#
                .to_string()
        ),
        "{stderr:?}"
    );

    let asked_jev = jev_server.join().unwrap();
    assert_eq!(asked_jev.len(), 4);
    for (_, body) in &asked_jev {
        let body = body.to_string();
        assert!(body.contains("0.29") || body.contains("0.31"), "{body}");
        for hidden in [SECRET].iter().chain(&HIDDEN_NAMES) {
            assert!(!body.contains(hidden), "Jev was sent {hidden}: {body}");
        }
    }

    let asked_model = model_server.join().unwrap();
    assert_eq!(asked_model.len(), 8);
    for (_, body) in &asked_model {
        assert!(!body.to_string().contains(SECRET), "{body}");
    }
    // The last request of the first review holds every answer of the tools, in order.
    let answers = not_from_the_model(&asked_model[6].1);
    let tools = &answers[answers.len() - 6..];
    let missing = |answer: &str, path: &str| answer.replace(path, "<path>");
    let not_there = missing(&tools[5], "data/missing.csv");
    assert!(not_there.contains("<path>"), "{not_there}");
    assert_eq!(
        tools[1],
        json!("data/").to_string(),
        "list_dir . shows no hidden path"
    );
    for (answer, path) in
        tools[2..5]
            .iter()
            .zip(["plan", "plan/final-madmp.json", "DMP_comparison.md"])
    {
        assert_eq!(missing(answer, path), not_there, "{path}");
    }
    // Besides the answers to the model's own guesses, no request names a hidden path.
    for (index, (_, body)) in asked_model.iter().enumerate() {
        let mut texts = not_from_the_model(body);
        if index >= 3 {
            texts.retain(|text| !tools[2..5].contains(text));
        }
        for text in texts {
            for hidden in HIDDEN_NAMES {
                assert!(
                    !text.contains(hidden),
                    "request {index} names {hidden}: {text}"
                );
            }
        }
    }
}

#[test]
fn reports_a_hidden_commit_without_a_model_and_refuses_a_bad_pattern() {
    let (repo, [_, second, _]) = with_a_plan();
    let nowhere = tempfile::tempdir().unwrap();

    let run = Run::replay(
        nowhere.path(),
        &[path(repo.path()), "--hide", "/plan/", "--hide", "DMP_*"],
        &[],
    );
    let events = events(&run);
    let (code, stderr) = run.stop_with_stderr();

    assert_eq!(code, Some(0));
    let kinds: Vec<&str> = events
        .iter()
        .map(|e| e["event"].as_str().unwrap())
        .collect();
    assert_eq!(kinds, ["changes", "hidden", "changes"]);
    assert_eq!(events[1]["commit"], json!(second));
    assert_eq!(
        stderr[1..],
        [
            "Changes are not checked.".to_string(),
            r#"Hides the paths that these patterns match: ["/plan/","DMP_*"]"#.to_string(),
        ]
    );

    for (arguments, error) in [
        (
            ["--hide", "plan/[z-a]"],
            "error: a pattern to hide is invalid: error parsing glob 'plan/[z-a]': invalid \
             range; 'z' > 'a'",
        ),
        (["--hide-file", "nowhere.txt"], "error: could not read "),
    ] {
        let mut all = vec![path(repo.path())];
        all.extend(arguments);
        let mut run = Run::replay(nowhere.path(), &all, &[]);
        assert_eq!(run.exit_code(), Some(2), "{arguments:?}");
        let line = run.stderr_until("error:").pop().unwrap();
        assert!(line.starts_with(error), "{line}");
    }
}
