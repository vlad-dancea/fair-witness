use std::sync::mpsc;
use std::time::Duration;

use super::*;
use crate::net::WebUrl;
use crate::review::pre_filters::jev::fixtures::{decided, pilot_readme, project};
use crate::testing::{Reply, fake_model, fake_model_by, held};

const DMP: &str = r#"{"dmp": {
    "title": "Soil moisture at two sites",
    "description": "Hourly soil moisture from two field sites, and interviews with their farmers.",
    "contact": { "mbox": "pi@example.org", "name": "Pat Investigator" },
    "dataset": [
        {
            "title": "Sensor readings",
            "type": "Tabular data",
            "description": "Hourly readings of the soil moisture sensors.",
            "personal_data": "no",
            "sensitive_data": "no",
            "distribution": [{
                "format": ["text/csv", "image/tiff"],
                "byte_size": 5000000,
                "data_access": "open"
            }]
        },
        {
            "title": "Interview transcripts",
            "description": "What the farmers said about irrigation.",
            "personal_data": "yes",
            "sensitive_data": "no",
            "distribution": [{
                "format": ["application/vnd.oasis.opendocument.text"],
                "data_access": "closed"
            }]
        }
    ]
}}"#;

const SENSORS: &str = "dataset 1: Sensor readings";
const INTERVIEWS: &str = "dataset 2: Interview transcripts";

type Ran = (Result<StepOutcome, String>, Measures, JevFilesDetails);

fn jev_files(url: &str) -> JevFiles {
    JevFiles::new(Jev::new(WebUrl::parse(url).unwrap(), None).unwrap())
}

async fn run(step: &JevFiles, root: &Path, dmp: &str, changes: &[Change]) -> Ran {
    let filter = Filter::new(root).unwrap();
    let input = Input {
        root,
        filter: &filter,
        dmp,
        changes,
        since_last_run: false,
    };
    let run = step.run(&input).await;
    let Some(StepDetails::JevFiles(details)) = run.details else {
        panic!("jev-files gave no details of its own");
    };
    (
        run.outcome.map_err(|e| format!("{e:#}")),
        run.measures,
        *details,
    )
}

fn noul(noul: f64) -> Value {
    json!({ "type": "noul", "noul": noul })
}

fn choice(name: &str, probability: f64) -> Value {
    json!({
        "type": "choice",
        "choice": name,
        "confidence": 0.5,
        "probabilities": { name: probability }
    })
}

/// Answers about a data file of the sensor readings that clear it, with `changed` in place of
/// some of them.
fn sensor_readings(changed: Value) -> Value {
    let mut answers = json!({
        "kind": choice("data", 0.95),
        "belongs": noul(0.99),
        "dataset": choice(SENSORS, 0.96),
        "identifies": noul(0.01)
    });
    for (id, answer) in changed.as_object().unwrap() {
        answers[id] = answer.clone();
    }
    answers
}

fn path_in(body: &Value) -> String {
    body["state"]["file"]["path"].as_str().unwrap().to_string()
}

fn fired(rule: Rule, dmp_field: Option<&str>) -> Fired {
    Fired::new(rule, dmp_field.map(str::to_string))
}

fn undecided(finding: &str) -> Result<StepOutcome, String> {
    Ok(StepOutcome::Undecided {
        finding: Some(finding.to_string()),
    })
}

#[tokio::test]
async fn asks_about_each_file_with_the_questions_its_extension_needs() {
    let root = project(&[
        ("analysis/clean.py", "import pandas\n"),
        ("notes/README.md", "Run clean.py first.\n"),
        ("raw/a.csv", "time,moisture\n1,0.31\n"),
        ("raw/scan.tif", "II*\0\x08\0\0\0"),
    ]);
    let changes = [
        Change::Created("analysis/clean.py".into()),
        Change::Changed("notes/README.md".into()),
        Change::Renamed {
            from: "raw/old.csv".into(),
            to: "raw/a.csv".into(),
        },
        Change::Created("raw/scan.tif".into()),
    ];
    let (url, server) = fake_model_by(4, |body| {
        decided(match path_in(body).as_str() {
            "analysis/clean.py" => json!({ "kind": choice("code", 0.97) }),
            "notes/README.md" => json!({ "kind": choice("notes", 0.96), "terms": noul(0.02) }),
            "raw/a.csv" => sensor_readings(json!({})),
            _ => json!({
                "kind": choice("data", 0.94),
                "belongs": noul(0.98),
                "dataset": choice(SENSORS, 0.92)
            }),
        })
    });

    let (outcome, measures, details) = run(&jev_files(&url), root.path(), DMP, &changes).await;

    let mut requests = server.join().unwrap();
    requests.sort_by_key(|(_, body)| path_in(body));
    let bodies: Vec<&Value> = requests.iter().map(|(_, body)| body).collect();
    let kinds = |lead: String| {
        let options: Map<String, Value> = KINDS
            .iter()
            .map(|(_, name, criterion)| (name.to_string(), json!(criterion)))
            .collect();
        json!({ "type": "choice", "instructions": format!("{lead} {KIND}"), "criteria": options })
    };
    let noul_question = |lead: &str, question: &str, criteria: Criteria| {
        json!({
            "type": "noul",
            "instructions": format!("{lead} {question}"),
            "criteria": { "true": criteria.yes, "false": criteria.no }
        })
    };
    let about_plan = format!("{PLAN} {FILE}");
    let dataset = |name: &str| {
        format!("The file holds data of the dataset named \"{name}\" in state.plan.datasets.")
    };
    assert_eq!(
        *bodies[0],
        json!({
            "model": "typesafe/jev-1.14",
            "state": {
                "file": {
                    "path": "analysis/clean.py",
                    "change": "created",
                    "content": "import pandas\n"
                }
            },
            "questions": { "kind": kinds(FILE.to_string()) },
            "provider": { "only": ["typesafe/zdr"], "zdr": true }
        })
    );
    assert_eq!(
        bodies[1]["questions"]["terms"],
        noul_question(FILE, TERMS, TERMS_CRITERIA)
    );
    // The plan without the contact, and without what code checks itself.
    assert_eq!(
        *bodies[2],
        json!({
            "model": "typesafe/jev-1.14",
            "state": {
                "plan": {
                    "title": "Soil moisture at two sites",
                    "description": "Hourly soil moisture from two field sites, and interviews \
                                    with their farmers.",
                    "datasets": [
                        {
                            "name": SENSORS,
                            "type": "Tabular data",
                            "description": "Hourly readings of the soil moisture sensors."
                        },
                        {
                            "name": INTERVIEWS,
                            "description": "What the farmers said about irrigation."
                        }
                    ]
                },
                "file": {
                    "path": "raw/a.csv",
                    "change": "renamed",
                    "renamed_from": "raw/old.csv",
                    "content": "time,moisture\n1,0.31\n"
                }
            },
            "questions": {
                "kind": kinds(about_plan.clone()),
                "belongs": noul_question(&about_plan, BELONGS, BELONGS_CRITERIA),
                "dataset": {
                    "type": "choice",
                    "instructions": format!("{about_plan} {DATASET}"),
                    "criteria": { SENSORS: dataset(SENSORS), INTERVIEWS: dataset(INTERVIEWS) }
                },
                "identifies": noul_question(&about_plan, IDENTIFIES, IDENTIFIES_CRITERIA)
            },
            "provider": { "only": ["typesafe/zdr"], "zdr": true }
        })
    );
    // Binary content gets no question about who it names.
    let asked: Vec<&String> = bodies[3]["questions"].as_object().unwrap().keys().collect();
    assert_eq!(asked, ["belongs", "dataset", "kind"]);
    assert_eq!(
        bodies[3]["state"]["file"]["content"],
        "binary file, 8 bytes; starts with: 49 49 2a 00 08 00 00 00"
    );

    assert_eq!(
        outcome,
        Ok(StepOutcome::Decided(Verdict {
            contradicts: false,
            updates: Vec::new(),
            explanation: "No rule fires, and Jev gives each of its answers about the files a \
                          probability of at least 0.920, at least 0.9."
                .to_string(),
        }))
    );
    assert_eq!(details.clears_up_to, Some(Probability(0.92)));
    assert_eq!(details.datasets, [SENSORS, INTERVIEWS]);
    let files: Vec<_> = details
        .files
        .iter()
        .map(|file| {
            (
                file.ext_kind,
                file.read.clone(),
                file.formats.clone(),
                file.dataset,
                file.request_bytes.is_some(),
            )
        })
        .collect();
    let types = |types: &[&str]| types.iter().map(|t| t.to_string()).collect::<Vec<_>>();
    assert_eq!(
        files,
        [
            (
                Some(ClearedKind::Code),
                Read::Text,
                types(&["text/plain"]),
                None,
                true
            ),
            (
                Some(ClearedKind::Notes),
                Read::Text,
                types(&["text/plain"]),
                None,
                true
            ),
            (None, Read::Text, types(&["text/csv"]), Some(0), true),
            (None, Read::Binary, types(&["image/tiff"]), Some(0), true),
        ]
    );
    assert_eq!(
        serde_json::to_value(&measures).unwrap(),
        json!({ "requests": 4, "tokens_in": 3600, "tokens_out": 16, "cost_usd": 0.00016 })
    );
}

#[tokio::test]
async fn passes_a_set_on_when_a_rule_fires_or_an_answer_is_unsure() {
    let readme = pilot_readme();
    let root = project(&[
        ("raw/a.csv", "time,moisture\n1,0.31\n"),
        ("release/README.md", readme),
    ]);
    let csv = [Change::Created("raw/a.csv".into())];
    let notes = [Change::Created("release/README.md".into())];
    let cases: [(&[Change], Value); 5] = [
        (&csv, sensor_readings(json!({ "belongs": noul(0.85) }))),
        (&csv, sensor_readings(json!({ "identifies": noul(0.8) }))),
        (
            &csv,
            sensor_readings(json!({ "kind": { "type": "refusal" } })),
        ),
        (
            &csv,
            sensor_readings(json!({ "dataset": choice(INTERVIEWS, 0.97) })),
        ),
        // Jev said that this README states no terms in the pilot.
        (
            &notes,
            json!({ "kind": choice("notes", 0.99), "terms": noul(0.03) }),
        ),
    ];
    let mut ran = Vec::new();
    for (changes, answers) in cases {
        let (url, server) = fake_model(vec![decided(answers)]);
        let (outcome, _, details) = run(&jev_files(&url), root.path(), DMP, changes).await;
        server.join().unwrap();
        ran.push((
            outcome,
            details.clears_up_to.map(f64::from),
            details.files[0].fired.clone(),
        ));
    }

    assert_eq!(
        ran,
        [
            (
                undecided(
                    "Jev answers `belongs` about raw/a.csv with a probability of 0.850, below 0.9"
                ),
                Some(0.85),
                vec![],
            ),
            (
                undecided("the rule identifiers fires on raw/a.csv"),
                None,
                vec![fired(Rule::Identifiers, Some("dataset[0].personal_data"))],
            ),
            (
                undecided("Jev refused to answer `kind` about raw/a.csv"),
                None,
                vec![],
            ),
            (
                undecided("the rule guarded-dataset fires on raw/a.csv"),
                None,
                vec![
                    fired(Rule::GuardedDataset, Some("dataset[1].personal_data")),
                    fired(Rule::Format, Some("dataset[1].distribution[0].format")),
                ],
            ),
            (
                undecided("the rule declared-terms fires on release/README.md"),
                None,
                vec![Fired {
                    via: Some(Via::Text),
                    ..fired(Rule::DeclaredTerms, None)
                }],
            ),
        ]
    );
}

#[tokio::test]
async fn clears_no_change_it_did_not_read() {
    let root = project(&[
        ("results/.keep", ""),
        ("release/a.csv", "id\n"),
        (".fair-witness/credentials.toml", "secret"),
    ]);
    let unread = [
        Change::Deleted("old.csv".into()),
        Change::Created("results".into()),
        Change::Renamed {
            from: "raw".into(),
            to: "release".into(),
        },
        Change::Changed("tmp.csv".into()),
        Change::Created(".fair-witness/credentials.toml".into()),
    ];
    let folder = [Change::Created("results".into())];
    let (url, server) = fake_model(Vec::<Reply>::new());
    let step = jev_files(&url);

    let (outcome, _, details) = run(&step, root.path(), DMP, &unread).await;
    let (folder_outcome, _, folder_details) = run(&step, root.path(), DMP, &folder).await;

    assert!(server.join().unwrap().is_empty());
    let files: Vec<(Read, Vec<Fired>)> = details
        .files
        .into_iter()
        .map(|file| (file.read, file.fired))
        .collect();
    assert_eq!(
        files,
        [
            (Read::Deleted, vec![fired(Rule::FileType, None)]),
            (Read::Folder, vec![]),
            (Read::Folder, vec![fired(Rule::Unread, None)]),
            (Read::Gone, vec![fired(Rule::Unread, None)]),
            (
                Read::Failed(
                    ".fair-witness/credentials.toml is not part of the research data".into()
                ),
                vec![fired(Rule::Unread, None)]
            ),
        ]
    );
    assert_eq!(outcome, undecided("the rule file-type fires on old.csv"));
    assert_eq!(details.clears_up_to, None);
    assert_eq!(
        folder_outcome,
        Ok(StepOutcome::Decided(Verdict {
            contradicts: false,
            updates: Vec::new(),
            explanation: "No rule fires, and Jev gives each of its answers about the files a \
                          probability of at least 1.000, at least 0.9."
                .to_string(),
        }))
    );
    assert_eq!(folder_details.clears_up_to, Some(Probability(1.0)));
}

#[tokio::test]
async fn clears_blank_files_and_git_ignores_without_asking_jev() {
    let root = project(&[
        ("data/.gitkeep", ""),
        ("models/.gitkeep", "\n"),
        ("temp", " \r\n\t"),
        (".gitignore", "# Large inputs\ndata/raw/\n*.parquet\n"),
    ]);
    let changes = [
        Change::Created("data/.gitkeep".into()),
        Change::Created("models/.gitkeep".into()),
        Change::Changed("temp".into()),
        Change::Created(".gitignore".into()),
    ];
    let (url, server) = fake_model(Vec::<Reply>::new());

    let (outcome, measures, details) = run(&jev_files(&url), root.path(), DMP, &changes).await;

    assert!(server.join().unwrap().is_empty());
    assert!(measures.is_empty());
    let unasked: Vec<Option<Unasked>> = details.files.into_iter().map(|f| f.unasked).collect();
    assert_eq!(
        unasked,
        [
            Some(Unasked::Blank),
            Some(Unasked::Blank),
            Some(Unasked::Blank),
            Some(Unasked::GitIgnore),
        ]
    );
    assert_eq!(details.clears_up_to, Some(Probability(1.0)));
    assert!(matches!(outcome, Ok(StepOutcome::Decided(_))));
}

#[tokio::test]
async fn asks_about_a_placeholder_with_content_and_a_git_ignore_renamed_from_data() {
    // A student project kept a table schema in a `.gitkeep`.
    let root = project(&[
        (
            "sql/.gitkeep",
            "CREATE TABLE farmers (name VARCHAR(100));\n",
        ),
        (".gitignore", "name,email\nPat,pat@example.org\n"),
        ("data/.gitkeep", ""),
        ("LICENSE", "MIT License\n"),
    ]);
    let schema = [Change::Created("sql/.gitkeep".into())];
    let renamed = [Change::Renamed {
        from: "farmers.csv".into(),
        to: ".gitignore".into(),
    }];
    let with_licence = [
        Change::Created("data/.gitkeep".into()),
        Change::Created("LICENSE".into()),
    ];
    let other = || {
        json!({
            "kind": choice("other", 0.98),
            "belongs": noul(0.1),
            "dataset": choice(SENSORS, 0.6),
            "identifies": noul(0.02)
        })
    };
    let mut ran = Vec::new();
    for changes in [&schema[..], &renamed, &with_licence] {
        let (url, server) = fake_model(vec![decided(other())]);
        let (outcome, _, _) = run(&jev_files(&url), root.path(), DMP, changes).await;
        let asked: Vec<String> = server
            .join()
            .unwrap()
            .iter()
            .map(|(_, body)| path_in(body))
            .collect();
        ran.push((outcome, asked));
    }

    assert_eq!(
        ran,
        [
            (
                undecided("the rule file-type fires on sql/.gitkeep"),
                vec!["sql/.gitkeep".to_string()],
            ),
            (
                undecided("the rule file-type fires on .gitignore"),
                vec![".gitignore".to_string()],
            ),
            (
                undecided("the rule file-type fires on LICENSE"),
                vec!["LICENSE".to_string()],
            ),
        ]
    );
}

#[tokio::test]
async fn cuts_a_file_to_fit_the_request() {
    // Each `"` takes two bytes in the request, so these 16 KiB do not fit whole.
    let quotes = "\"".repeat(16 * 1024);
    let root = project(&[("raw/a.csv", &quotes)]);
    let changes = [Change::Created("raw/a.csv".into())];
    let (url, server) = fake_model(vec![decided(sensor_readings(json!({})))]);

    let (outcome, _, details) = run(&jev_files(&url), root.path(), DMP, &changes).await;

    let requests = server.join().unwrap();
    let file = &details.files[0];
    let cut = file.cut.clone().unwrap();
    assert_eq!((cut.path.as_str(), cut.read), ("raw/a.csv", 16 * 1024));
    assert_eq!(
        requests[0].1["state"]["file"]["content"],
        format!(
            "{}\n[cut to fit Jev's request: showing {} of 16384 bytes]",
            &quotes[..cut.sent],
            cut.sent
        )
    );
    // What is left of 32,000 bytes after the plan and the questions, in two bytes per `"`.
    assert!(file.request_bytes.unwrap() <= 32_000);
    assert!(file.request_bytes.unwrap() >= 31_998);
    assert!(matches!(outcome, Ok(StepOutcome::Decided(_))));
}

#[tokio::test]
async fn asks_nothing_about_a_file_whose_request_cannot_fit() {
    let root = project(&[
        ("raw/a.csv", "time,moisture\n1,0.31\n"),
        ("analysis/clean.py", "import pandas\n"),
    ]);
    let long = json!({ "dmp": { "description": "x".repeat(40_000), "dataset": [{}] } });
    let many: Vec<Value> = (0..256)
        .map(|i| json!({ "title": format!("Site {i}") }))
        .collect();
    let many = json!({ "dmp": { "dataset": many } });
    let data = [Change::Created("raw/a.csv".into())];
    let both = [
        Change::Created("raw/a.csv".into()),
        Change::Created("analysis/clean.py".into()),
    ];
    // Code goes to Jev without the plan.
    let (url, server) = fake_model(vec![decided(json!({ "kind": choice("code", 0.97) }))]);
    let (long_outcome, _, long_details) =
        run(&jev_files(&url), root.path(), &long.to_string(), &both).await;
    let asked = server.join().unwrap();
    let (url, server) = fake_model(Vec::<Reply>::new());
    let (_, _, many_details) = run(&jev_files(&url), root.path(), &many.to_string(), &data).await;

    assert!(server.join().unwrap().is_empty());
    assert_eq!(asked.len(), 1);
    assert_eq!(path_in(&asked[0].1), "analysis/clean.py");
    let Some(Unasked::TooLarge { bytes }) = long_details.files[0].unasked else {
        panic!("{:?}", long_details.files[0]);
    };
    assert!(bytes > 40_000);
    assert_eq!(
        long_outcome,
        undecided(&format!(
            "Jev was not asked about raw/a.csv: its request would hold at least {bytes} bytes \
             with only the start of each file, more than the 32000 that Jev reads in its default \
             mode"
        ))
    );
    assert_eq!(long_details.clears_up_to, None);
    assert_eq!(
        many_details.files[0].unasked,
        Some(Unasked::TooManyDatasets)
    );
}

#[tokio::test]
async fn asks_nothing_about_a_file_whose_request_would_not_hold_its_start() {
    let content = "time,moisture,1,0.31";
    let root = project(&[("raw/a.csv", content)]);
    let changes = [Change::Created("raw/a.csv".into())];
    let (url, server) = fake_model(vec![decided(sensor_readings(json!({})))]);
    let (_, _, sent_whole) = run(&jev_files(&url), root.path(), DMP, &changes).await;
    server.join().unwrap();
    let without_content = sent_whole.files[0].request_bytes.unwrap() - content.len();
    // A description that leaves 10 bytes, too few for the file whole or cut with its line.
    let mut dmp: Value = serde_json::from_str(DMP).unwrap();
    let padding = "x".repeat(32_000 - 10 - without_content);
    let description = format!("{}{padding}", dmp["dmp"]["description"].as_str().unwrap());
    dmp["dmp"]["description"] = description.into();
    let (url, server) = fake_model(Vec::<Reply>::new());

    let (outcome, _, details) =
        run(&jev_files(&url), root.path(), &dmp.to_string(), &changes).await;

    assert!(server.join().unwrap().is_empty());
    let file = &details.files[0];
    assert_eq!(
        (&file.unasked, &file.cut, file.request_bytes, &outcome),
        (
            &Some(Unasked::TooLarge {
                bytes: 32_000 - 10 + content.len()
            }),
            &None,
            None,
            &undecided(&format!(
                "Jev was not asked about raw/a.csv: its request would hold at least {} bytes \
                 with only the start of each file, more than the 32000 that Jev reads in its \
                 default mode",
                32_000 - 10 + content.len()
            )),
        )
    );
}

#[tokio::test]
async fn gives_up_on_answers_that_do_not_come_in_time() {
    let root = project(&[("raw/a.csv", "time,moisture\n1,0.31\n")]);
    let changes = [Change::Created("raw/a.csv".into())];
    let (release, held_back) = mpsc::channel();
    let (url, server) = fake_model(vec![held(decided(sensor_readings(json!({}))), held_back)]);
    let step = JevFiles {
        deadline: Duration::from_millis(300),
        ..jev_files(&url)
    };

    let (outcome, _, details) = run(&step, root.path(), DMP, &changes).await;

    drop(release);
    server.join().unwrap();
    assert_eq!(
        outcome,
        undecided("Jev was not asked about raw/a.csv: no answer came in time")
    );
    let file = &details.files[0];
    assert_eq!(
        (
            &file.read,
            &file.unasked,
            &file.decision,
            file.request_bytes.is_some()
        ),
        (&Read::Text, &Some(Unasked::Deadline), &None, true)
    );
}

#[tokio::test]
async fn fires_on_a_deletion_also_when_reading_runs_past_the_deadline() {
    let root = project(&[("raw/a.csv", "id\n")]);
    let changes = [
        Change::Deleted("old.csv".into()),
        Change::Created("raw/a.csv".into()),
    ];
    // A plan of 5 MB, which takes longer to read than a deadline of zero.
    let dmp = json!({ "dmp": { "description": "x".repeat(5_000_000) } });
    let (url, server) = fake_model(Vec::<Reply>::new());
    let step = JevFiles {
        deadline: Duration::ZERO,
        ..jev_files(&url)
    };

    let (outcome, _, details) = run(&step, root.path(), &dmp.to_string(), &changes).await;

    assert!(server.join().unwrap().is_empty());
    let files: Vec<(Read, Vec<Fired>, Option<Unasked>)> = details
        .files
        .into_iter()
        .map(|file| (file.read, file.fired, file.unasked))
        .collect();
    assert_eq!(
        files,
        [
            (Read::Deleted, vec![fired(Rule::FileType, None)], None),
            (Read::Late, vec![], Some(Unasked::Deadline)),
        ]
    );
    assert_eq!(outcome, undecided("the rule file-type fires on old.csv"));
}

#[tokio::test]
async fn fails_on_an_answer_it_cannot_use_and_keeps_what_came_before() {
    let root = project(&[
        ("raw/a.csv", "time,moisture\n1,0.31\n"),
        ("raw/b.csv", "time,moisture\n2,0.29\n"),
    ]);
    let changes = [
        Change::Created("raw/a.csv".into()),
        Change::Created("raw/b.csv".into()),
    ];
    let mut arrived = 0;
    // In the order the requests arrive, the second well after the first is answered.
    let (url, server) = fake_model_by(2, move |_| {
        arrived += 1;
        if arrived == 1 {
            return decided(sensor_readings(json!({})));
        }
        std::thread::sleep(Duration::from_millis(200));
        decided(sensor_readings(
            json!({ "kind": choice("spreadsheet", 0.9) }),
        ))
    });
    let mut missing = sensor_readings(json!({}));
    missing.as_object_mut().unwrap().remove("identifies");
    let (missing_url, missing_server) = fake_model(vec![decided(missing)]);

    let (outcome, measures, details) = run(&jev_files(&url), root.path(), DMP, &changes).await;
    let (missing_outcome, _, _) =
        run(&jev_files(&missing_url), root.path(), DMP, &changes[..1]).await;

    server.join().unwrap();
    missing_server.join().unwrap();
    assert_eq!(
        outcome,
        Err(
            "Jev chose `spreadsheet` for the question `kind`, which is not among its options"
                .into()
        )
    );
    assert_eq!(
        missing_outcome,
        Err("Jev's answer has no answer to the question `identifies`".into())
    );
    // Both answers are logged, and the rules ran on the first.
    let answered: Vec<(bool, Option<usize>)> = details
        .files
        .iter()
        .map(|file| (file.decision.is_some(), file.dataset))
        .collect();
    assert!(
        answered == [(true, Some(0)), (true, None)] || answered == [(true, None), (true, Some(0))],
        "{answered:?}"
    );
    assert_eq!(measures["requests"], 2.into());
}
