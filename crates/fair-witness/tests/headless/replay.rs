//! `fair-witness replay`: the same sets and verdicts on every run, and what stops it from starting.

use fair_witness_core::testing::{GitRepo, fake_model, tool_call};
use serde_json::{Value, json};

use super::harness::*;

/// The events on stdout, without the time each has and without the steps of the reviews, which
/// hold the model's timings.
fn sets_and_verdicts(run: &Run) -> Vec<Value> {
    run.stdout
        .iter()
        .map(|line| {
            let mut event: Value = serde_json::from_str(&line).unwrap();
            let time = event.as_object_mut().unwrap().remove("time");
            assert!(time.is_some_and(|time| time.is_string()), "{line}");
            event
        })
        .filter(|event| matches!(event["event"].as_str(), Some("changes" | "verdict")))
        .collect()
}

/// A repository of three commits, which changed one file, added another and moved the first.
fn three_commits() -> (GitRepo, [String; 3]) {
    let repo = GitRepo::new();
    repo.write("data/a.csv", "id\n1\n");
    let first = repo.commit("Add data");
    repo.write("data/a.csv", "id\n1\n2\n");
    repo.write("notes.txt", "Sampled in May.\n");
    let second = repo.commit("Add more");
    repo.git(["mv", "data/a.csv", "data/b.csv"]);
    let third = repo.commit("Rename the data");
    (repo, [first, second, third])
}

#[test]
fn prints_the_same_sets_and_verdicts_on_every_run_with_stdin_closed() {
    let (repo, [first, second, third]) = three_commits();
    let (root, dmp_file) = unset_folder_with_a_dmp();
    let contradiction = tool_call(
        "report_verdict",
        json!({
            "contradicts": true,
            "updates": [{ "field": "dataset[0].personal_data", "value": "yes" }],
            "explanation": "Notes about people."
        }),
    );
    // One verdict for each of the three sets, in each of the two runs, since the model is not
    // asked whether it takes the model.
    let verdicts = vec![
        no_contradiction("Soil samples, as planned."),
        contradiction,
        no_contradiction("Only a new name."),
    ];
    let (endpoint, server) = fake_model([verdicts.clone(), verdicts].concat());
    let repo_path = path(repo.path());
    let arguments = [
        repo_path,
        "--dmp-file",
        &dmp_file,
        "--ai-url",
        &endpoint,
        "--model",
        "test",
        "--skip-model-check",
    ];

    let mut runs = Vec::new();
    for _ in 0..2 {
        let mut run = Run::replay(root.path(), &arguments, &[]);
        let events = sets_and_verdicts(&run);
        assert_eq!(run.exit_code(), Some(0));
        runs.push((events, run.stop_with_stderr().1));
    }

    let verdict = |set: usize, contradicts: bool, explanation: &str| {
        let mut verdict = json!({ "contradicts": contradicts, "explanation": explanation });
        if contradicts {
            verdict["updates"] = json!([{ "field": "dataset[0].personal_data", "value": "yes" }]);
        }
        json!({ "event": "verdict", "set": set, "step": "model", "verdict": verdict })
    };
    let expected = vec![
        json!({ "event": "changes", "set": 1, "changes": [{ "created": "data/a.csv" }],
                "commit": first }),
        verdict(1, false, "Soil samples, as planned."),
        json!({ "event": "changes", "set": 2,
                "changes": [{ "changed": "data/a.csv" }, { "created": "notes.txt" }],
                "commit": second }),
        verdict(2, true, "Notes about people."),
        json!({ "event": "changes", "set": 3,
                "changes": [{ "renamed": { "from": "data/a.csv", "to": "data/b.csv" } }],
                "commit": third }),
        verdict(3, false, "Only a new name."),
    ];
    assert_eq!(runs[0].0, expected);
    assert_eq!(runs[1].0, expected);
    let stderr = [
        format!("Replaying 3 commits of {repo_path}"),
        format!("Comparing changes with the DMP in {dmp_file}."),
    ];
    assert_eq!([&runs[0].1[..], &runs[1].1[..]], [&stderr[..], &stderr[..]]);
    // Each review's request told the model which files the set changed, and they were read
    // from the folder of the commit, so the requests of both runs are the same too.
    let requests = server.join().unwrap();
    assert_eq!(requests.len(), 6);
    for (first_run, second_run) in requests[..3].iter().zip(&requests[3..]) {
        assert_eq!(first_run.1["messages"], second_run.1["messages"]);
    }
}

#[test]
fn lists_the_sets_of_a_range_without_a_model() {
    let (repo, [first, second, _]) = three_commits();
    let nowhere = tempfile::tempdir().unwrap();

    let run = Run::replay(
        nowhere.path(),
        &[path(repo.path()), "--from", &first, "--to", &second],
        &[],
    );
    let events = sets_and_verdicts(&run);
    let (code, stderr) = run.stop_with_stderr();

    assert_eq!(code, Some(0));
    assert_eq!(
        events,
        [json!({ "event": "changes", "set": 1,
                 "changes": [{ "changed": "data/a.csv" }, { "created": "notes.txt" }],
                 "commit": second })]
    );
    assert_eq!(
        stderr,
        [
            format!("Replaying 1 commit of {}", path(repo.path())),
            "Changes are not checked.".to_string()
        ]
    );
}

#[cfg(unix)]
#[test]
fn says_a_url_without_its_user_info_in_the_heading() {
    let (repo, _) = three_commits();
    let nowhere = tempfile::tempdir().unwrap();
    let url = format!("file://user:s3cr3t@localhost{}", path(repo.path()));

    let run = Run::replay(nowhere.path(), &[&url], &[]);
    let events = sets_and_verdicts(&run);
    let (code, stderr) = run.stop_with_stderr();

    assert_eq!(code, Some(0));
    assert_eq!(events.len(), 3);
    assert_eq!(
        stderr,
        [
            format!(
                "Replaying 3 commits of file://localhost{}",
                path(repo.path())
            ),
            "Changes are not checked.".to_string()
        ]
    );
}

#[test]
fn never_touches_the_git_files_of_the_caller() {
    let (repo, _) = three_commits();
    let elsewhere = tempfile::tempdir().unwrap();
    // As a hook or `git rebase --exec` sets them for the commands it runs.
    let index = elsewhere.path().join("index");
    let objects = elsewhere.path().join("objects");
    let git_dir = elsewhere.path().join("git");
    let env = [
        ("GIT_INDEX_FILE", path(&index)),
        ("GIT_OBJECT_DIRECTORY", path(&objects)),
        ("GIT_DIR", path(&git_dir)),
    ];

    let mut run = Run::replay(elsewhere.path(), &[path(repo.path())], &env);
    let events = sets_and_verdicts(&run);

    assert_eq!(run.exit_code(), Some(0));
    assert_eq!(events.len(), 3);
    assert_eq!(std::fs::read_dir(elsewhere.path()).unwrap().count(), 0);
}

#[test]
fn names_the_environment_variables_that_chose_a_model_when_no_dmp_file_goes_with_it() {
    let (repo, _) = three_commits();
    let nowhere = tempfile::tempdir().unwrap();
    let env = [
        ("FAIR_WITNESS_AI_URL", "http://127.0.0.1:9/v1"),
        ("FAIR_WITNESS_MODEL", "test"),
    ];

    let mut run = Run::replay(nowhere.path(), &[path(repo.path())], &env);

    assert_eq!(run.exit_code(), Some(2));
    assert_eq!(
        run.stderr_until("error:").pop().unwrap(),
        "error: a model needs a DMP to check against. Pass --dmp-file. To list the change sets \
         only, leave out --ai-url and --model and unset FAIR_WITNESS_AI_URL and FAIR_WITNESS_MODEL"
    );
}

#[test]
fn exits_with_2_when_it_cannot_start() {
    let (repo, _) = three_commits();
    let (root, dmp_file) = unset_folder_with_a_dmp();
    let repo_path = path(repo.path());
    let not_a_repository = path(root.path());
    let cases: [(&[&str], String); 5] = [
        (
            &[not_a_repository],
            format!("error: could not clone {not_a_repository}: "),
        ),
        (
            &["https://user:s3cr3t@127.0.0.1:9/x.git"],
            "error: could not clone https://127.0.0.1:9/x.git: ".to_string(),
        ),
        (
            &[repo_path, "--to", "nowhere"],
            format!("error: `nowhere` is not a commit in {repo_path}"),
        ),
        (
            &[repo_path, "--dmp-file", &dmp_file],
            "error: --dmp-file needs a model to check with. Pass --ai-url and --model, or set \
             FAIR_WITNESS_AI_URL and FAIR_WITNESS_MODEL. To list the change sets only, leave out \
             --dmp-file"
                .to_string(),
        ),
        (
            &[
                repo_path,
                "--ai-url",
                "http://127.0.0.1:9/v1",
                "--model",
                "test",
            ],
            "error: a model needs a DMP to check against. Pass --dmp-file. To list the change sets \
             only, leave out --ai-url and --model and unset FAIR_WITNESS_AI_URL and \
             FAIR_WITNESS_MODEL"
                .to_string(),
        ),
    ];

    for (arguments, error) in cases {
        let mut run = Run::replay(root.path(), arguments, &[]);
        assert_eq!(run.exit_code(), Some(2), "{arguments:?}");
        let line = run.stderr_until("error:").pop().unwrap();
        assert!(line.starts_with(&error), "{line}");
        assert!(!line.contains("s3cr3t"), "{line}");
        assert_eq!(run.stdout.iter().count(), 0);
    }
}
