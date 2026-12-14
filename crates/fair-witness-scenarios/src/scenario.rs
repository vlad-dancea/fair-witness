use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use fair_witness_core::review::Verdict;
use fair_witness_core::testing::{Reply, too_many_requests, tool_call};
use fair_witness_core::watcher::Change;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Value, json};

use crate::run::Mode;

const FILE: &str = "scenario.toml";
pub(crate) const DMP: &str = "dmp.json";
pub(crate) const SCRIPT: &str = "script.sh";
pub(crate) const FILES: &str = "files";
/// The JSON schema of the RDA DMP Common Standard 1.2, which DAMAP exports. It is
/// `examples/JSON/JSON-schema/1.2/maDMP-schema-1.2.json` of RDA-DMP-Common/RDA-DMP-Common-Standard
/// at commit 45ceaed, released under the Unlicense.
const RDA_DMP_SCHEMA: &str = include_str!("maDMP-schema-1.2.json");
/// The `$id` of that schema, which boon names in its errors.
const RDA_DMP_SCHEMA_ID: &str = "https://github.com/RDA-DMP-Common/RDA-DMP-Common-Standard/tree/master/examples/JSON/JSON-schema/1.2";

/// A DMP, the files a project starts with, a script of what the researcher does and the
/// verdict expected for each change set the script makes.
pub(crate) struct Scenario {
    pub name: String,
    pub kind: Kind,
    pub dir: PathBuf,
    pub description: String,
    pub sets: Vec<Expected>,
}

/// What a scenario is for, by the folder it is in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    /// Changes picked to strain the watcher and the review, however unlikely, which run only
    /// with the fake model.
    EdgeCase,
    /// A researcher's everyday work at the pace they do it, which real models are measured on.
    Realistic,
}

impl Kind {
    pub(crate) const ALL: [Kind; 2] = [Kind::EdgeCase, Kind::Realistic];

    pub(crate) fn folder(self) -> &'static str {
        match self {
            Kind::EdgeCase => "edge-cases",
            Kind::Realistic => "realistic",
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ScenarioFile {
    description: String,
    #[serde(rename = "set")]
    sets: Vec<Expected>,
}

/// What a change set should hold and the verdict a correct review gives it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Expected {
    /// The changes the watcher should report, in any order. Left out, they are not compared.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub changes: Option<Vec<Change>>,
    pub contradicts: bool,
    /// The fields a contradiction may be in, any of which counts. Left out, any field counts.
    #[serde(
        default,
        deserialize_with = "one_or_more",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub dmp_field: Vec<String>,
    /// The kind of contradiction the set holds or, for a set that holds none, the kind it looks
    /// like, so that an analysis can count verdicts by kind.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<ContradictionKind>,
    /// Why the verdict is right, for the person checking it. The fake model hands it in as its
    /// explanation, and a real model's explanation is not compared with it.
    pub explanation: String,
    /// The tools the fake model calls before it hands in this verdict.
    #[serde(default, skip_serializing)]
    pub fake_tool_calls: Vec<ToolCall>,
    /// How many reviews of this set the fake model fails first, as with a daily quota.
    #[serde(default, skip_serializing)]
    pub fake_failures: usize,
}

/// What a change set contradicts in a DMP, or would if it did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum ContradictionKind {
    /// A file format that the DMP does not plan for the data.
    Format,
    License,
    /// Where the data is kept or published.
    Host,
    /// Who may get the data: open, shared or closed.
    Access,
    /// Data about people that the DMP rules out or plans only in another form.
    PersonalData,
    /// A special category of personal data, such as health data, that the DMP rules out.
    SensitiveData,
    /// Far more bytes than the DMP plans.
    Size,
    /// Data collected in a way the DMP rules out, such as video instead of audio.
    CollectionMethod,
    /// What the DMP's ethics statement rules out, such as minors where it takes adults only.
    Ethics,
    /// Rights that a reused dataset's owner keeps, such as a deposit of data the DMP may not pass
    /// on.
    ThirdPartyRights,
    /// Data from others that the DMP lists among no reused datasets.
    UndeclaredReuse,
    /// A security or privacy measure that the DMP promises for a dataset, such as participant
    /// codes instead of names.
    Security,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ToolCall {
    pub tool: String,
    #[serde(default = "no_arguments")]
    pub arguments: Value,
}

fn no_arguments() -> Value {
    json!({})
}

/// Reads one field or a list of them.
fn one_or_more<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<String>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum OneOrMore {
        One(String),
        More(Vec<String>),
    }
    Ok(match OneOrMore::deserialize(deserializer)? {
        OneOrMore::One(field) => vec![field],
        OneOrMore::More(fields) => fields,
    })
}

impl Expected {
    /// Whether `verdict` gives the expected answer and, for a contradiction, updates one of the
    /// expected fields or a field inside one, such as `dataset[0].distribution[0].format[0]`
    /// for `dataset[0].distribution[0].format`.
    pub(crate) fn accepts(&self, verdict: &Verdict) -> bool {
        if verdict.contradicts != self.contradicts {
            return false;
        }
        if !verdict.contradicts || self.dmp_field.is_empty() {
            return true;
        }
        verdict.updates.iter().any(|update| {
            let field = in_dmp(&update.field);
            self.dmp_field
                .iter()
                .any(|want| field.strip_prefix(in_dmp(want)).is_some_and(path_continues))
        })
    }
}

/// `field` without the `dmp` that every field of an RDA DMP is inside, which a model or a
/// scenario may name or leave out.
fn in_dmp(field: &str) -> &str {
    let field = field.trim().trim_start_matches("$.");
    field.strip_prefix("dmp.").unwrap_or(field)
}

/// Whether `rest` leads only to fields and items further in, such as `[0].title`, so that a
/// field that names others after the expected one does not count.
fn path_continues(mut rest: &str) -> bool {
    while !rest.is_empty() {
        let (step, after) = if let Some(after) = rest.strip_prefix('.') {
            let end = after
                .find(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                .unwrap_or(after.len());
            after.split_at(end)
        } else if let Some((index, after)) = rest.strip_prefix('[').and_then(|r| r.split_once(']'))
        {
            if !index.bytes().all(|b| b.is_ascii_digit()) {
                return false;
            }
            (index, after)
        } else {
            return false;
        };
        if step.is_empty() {
            return false;
        }
        rest = after;
    }
    true
}

/// The folders in each kind's folder of `root` that hold a scenario, edge cases first and then
/// by name, as absolute paths, since the script runs in another folder.
pub(crate) fn find(root: &Path) -> Result<Vec<(Kind, PathBuf)>> {
    let root = fair_witness_core::canonicalize(root)
        .with_context(|| format!("could not find {}", root.display()))?;
    let mut found = Vec::new();
    for kind in Kind::ALL {
        let folder = root.join(kind.folder());
        // A link, here or for a scenario below, could make edge cases count as realistic and
        // send them to a real model.
        match fs::symlink_metadata(&folder) {
            Ok(metadata) if metadata.is_dir() => {}
            Ok(_) => continue,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => {
                return Err(e).with_context(|| format!("could not read {}", folder.display()));
            }
        }
        let entries = fs::read_dir(&folder)
            .with_context(|| format!("could not read {}", folder.display()))?;
        let mut dirs = Vec::new();
        for entry in entries {
            let entry = entry?;
            if !entry.file_type()?.is_dir() {
                continue;
            }
            let path = entry.path();
            if path.join(FILE).is_file() {
                dirs.push(path);
            }
        }
        dirs.sort();
        found.extend(dirs.into_iter().map(|dir| (kind, dir)));
    }
    Ok(found)
}

/// The scenarios in `root` whose names contain one of `names`, or all of them without names,
/// and only the realistic ones unless the `mode` is fake, since the edge cases measure nothing.
/// One that cannot be read stops the runner before anything runs.
pub(crate) fn select(root: &Path, names: &[String], mode: Mode) -> Result<Vec<Scenario>> {
    let found = find(root)?;
    let mut seen = HashSet::new();
    for (_, dir) in &found {
        let name = dir.file_name().unwrap_or_default();
        if !seen.insert(name) {
            bail!(
                "two scenarios in {} are called {}; rename one",
                root.display(),
                name.to_string_lossy()
            );
        }
    }
    let named: Vec<(Kind, PathBuf)> = found
        .into_iter()
        .filter(|(_, dir)| {
            let name = dir.file_name().unwrap_or_default().to_string_lossy();
            names.is_empty() || names.iter().any(|part| name.contains(part.as_str()))
        })
        .collect();
    let only = if names.is_empty() {
        String::new()
    } else {
        format!(" whose names contain {}", names.join(" or "))
    };
    if named.is_empty() {
        bail!(
            "found no scenarios in {}/{} or {}/{}{only}",
            root.display(),
            Kind::EdgeCase.folder(),
            root.display(),
            Kind::Realistic.folder()
        );
    }
    let chosen: Vec<(Kind, PathBuf)> = named
        .into_iter()
        .filter(|(kind, _)| mode == Mode::Fake || *kind == Kind::Realistic)
        .collect();
    if chosen.is_empty() {
        bail!(
            "found only edge cases{only}, which run only with the fake model; real models run \
             the scenarios in {}/{}",
            root.display(),
            Kind::Realistic.folder()
        );
    }
    let mut scenarios = Vec::new();
    let mut errors = Vec::new();
    for (kind, dir) in chosen {
        match Scenario::load(kind, &dir) {
            Ok(scenario) => scenarios.push(scenario),
            Err(e) => errors.push(format!("{e:#}")),
        }
    }
    if !errors.is_empty() {
        bail!("{}", errors.join("\n"));
    }
    Ok(scenarios)
}

impl Scenario {
    pub(crate) fn load(kind: Kind, dir: &Path) -> Result<Self> {
        let path = dir.join(FILE);
        let text = fs::read_to_string(&path)
            .with_context(|| format!("could not read {}", path.display()))?;
        let file: ScenarioFile =
            toml::from_str(&text).with_context(|| format!("{} is not valid", path.display()))?;
        if file.sets.is_empty() {
            bail!("{} expects no change set; add a [[set]]", path.display());
        }
        for (number, set) in (1..).zip(&file.sets) {
            if !set.contradicts && !set.dmp_field.is_empty() {
                bail!(
                    "set {number} in {} has a dmp_field but no contradiction",
                    path.display()
                );
            }
            if kind == Kind::Realistic && set.contradicts && set.kind.is_none() {
                bail!(
                    "set {number} in {} contradicts the DMP but has no kind; add one, such as \
                     kind = \"personal-data\", so that an analysis can count verdicts by kind",
                    path.display()
                );
            }
            if set
                .fake_tool_calls
                .iter()
                .any(|call| call.tool == "report_verdict")
            {
                bail!(
                    "set {number} in {} calls report_verdict, which the fake model does on its \
                     own with the expected verdict",
                    path.display()
                );
            }
        }
        let dmp = dir.join(DMP);
        let text = fs::read_to_string(&dmp)
            .with_context(|| format!("could not read {}", dmp.display()))?;
        let plan: Value = serde_json::from_str(&text)
            .with_context(|| format!("{} is not JSON", dmp.display()))?;
        check_rda_dmp(&plan).with_context(|| {
            format!(
                "{} does not follow the RDA DMP Common Standard 1.2. Fix the fields below",
                dmp.display()
            )
        })?;
        let script = dir.join(SCRIPT);
        if !script.is_file() {
            bail!("{} is missing", script.display());
        }
        Ok(Self {
            name: dir
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default(),
            kind,
            dir: dir.to_path_buf(),
            description: file.description,
            sets: file.sets,
        })
    }

    /// What the fake model answers, one reply per request: the tool calls of each set, then
    /// its expected verdict with the first of its fields.
    pub(crate) fn fake_replies(&self) -> Vec<Reply> {
        let mut replies: Vec<Reply> = Vec::new();
        for set in &self.sets {
            for _ in 0..set.fake_failures {
                // Longer than fair-witness waits, so that the review fails at once.
                replies.push(too_many_requests(
                    Some("86400"),
                    "The daily quota of this model is used up.",
                ));
            }
            for call in &set.fake_tool_calls {
                replies.push(tool_call(&call.tool, call.arguments.clone()).into());
            }
            let mut verdict = json!({
                "contradicts": set.contradicts,
                "explanation": set.explanation,
            });
            if let Some(field) = set.dmp_field.first() {
                verdict["updates"] = json!([{ "field": field, "value": null }]);
            }
            replies.push(tool_call("report_verdict", verdict).into());
        }
        replies
    }
}

/// Checks `plan` against the RDA DMP Common Standard 1.2, with its formats such as dates and
/// e-mail addresses.
fn check_rda_dmp(plan: &Value) -> Result<()> {
    let schema: Value = serde_json::from_str(RDA_DMP_SCHEMA)?;
    let mut compiler = boon::Compiler::new();
    compiler.enable_format_assertions();
    let mut schemas = boon::Schemas::new();
    // boon's errors cannot cross threads, so anyhow takes only their text.
    let broken = |e: boon::CompileError| anyhow!("the RDA DMP schema does not compile: {e}");
    compiler
        .add_resource(RDA_DMP_SCHEMA_ID, schema)
        .map_err(broken)?;
    let index = compiler
        .compile(RDA_DMP_SCHEMA_ID, &mut schemas)
        .map_err(broken)?;
    if let Err(e) = schemas.validate(plan, index) {
        bail!("{e}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use fair_witness_core::review::Update;

    use super::*;

    /// The smallest DMP that the RDA DMP Common Standard 1.2 allows.
    const PLAN: &str = r#"{
  "dmp": {
    "title": "DMP for a test",
    "created": "2026-01-20T10:30:00Z",
    "modified": "2026-01-20T10:30:00Z",
    "language": "eng",
    "ethical_issues_exist": "no",
    "dmp_id": { "identifier": "https://doi.org/10.1234/test", "type": "doi" },
    "contact": {
      "name": "Eva Lang",
      "mbox": "eva.lang@example.org",
      "contact_id": { "identifier": "eva.lang@example.org", "type": "other" }
    },
    "dataset": [
      {
        "title": "Measurements",
        "dataset_id": { "identifier": "measurements", "type": "other" },
        "personal_data": "no",
        "sensitive_data": "no"
      }
    ]
  }
}"#;

    /// A folder of scenarios with an edge case and a realistic scenario of each name.
    fn scenarios(kinds: &[(Kind, &str)]) -> tempfile::TempDir {
        let root = tempfile::tempdir().unwrap();
        for (kind, name) in kinds {
            let dir = root.path().join(kind.folder()).join(name);
            fs::create_dir_all(&dir).unwrap();
            fs::write(
                dir.join("scenario.toml"),
                "description = \"\"\n[[set]]\ncontradicts = false\nexplanation = \"\"\n",
            )
            .unwrap();
            fs::write(dir.join("dmp.json"), PLAN).unwrap();
            fs::write(dir.join("script.sh"), "").unwrap();
        }
        root
    }

    fn names(scenarios: &[Scenario]) -> Vec<(Kind, &str)> {
        scenarios
            .iter()
            .map(|scenario| (scenario.kind, scenario.name.as_str()))
            .collect()
    }

    #[test]
    fn runs_the_edge_cases_only_with_the_fake_model() {
        let root = scenarios(&[
            (Kind::Realistic, "notes"),
            (Kind::EdgeCase, "odd-names"),
            (Kind::EdgeCase, "many-files"),
        ]);

        let fake = select(root.path(), &[], Mode::Fake).unwrap();
        assert_eq!(
            names(&fake),
            [
                (Kind::EdgeCase, "many-files"),
                (Kind::EdgeCase, "odd-names"),
                (Kind::Realistic, "notes"),
            ]
        );
        #[cfg(unix)]
        std::os::unix::fs::symlink(
            root.path().join("edge-cases/odd-names"),
            root.path().join("realistic/linked"),
        )
        .unwrap();
        let real = select(root.path(), &[], Mode::Real).unwrap();
        assert_eq!(names(&real), [(Kind::Realistic, "notes")]);
        // Nor through a linked folder of realistic scenarios.
        #[cfg(unix)]
        {
            let linked = tempfile::tempdir().unwrap();
            std::os::unix::fs::symlink(
                root.path().join("edge-cases"),
                linked.path().join("realistic"),
            )
            .unwrap();
            let error = select(linked.path(), &[], Mode::Real)
                .map(|_| ())
                .unwrap_err();
            assert!(
                error.to_string().starts_with("found no scenarios"),
                "{error}"
            );
        }
        let error = select(root.path(), &["names".to_string()], Mode::Real)
            .map(|_| ())
            .unwrap_err();
        assert_eq!(
            error.to_string(),
            format!(
                "found only edge cases whose names contain names, which run only with the fake \
                 model; real models run the scenarios in {}/realistic",
                root.path().display()
            )
        );
    }

    #[test]
    fn refuses_two_scenarios_of_one_name() {
        let root = scenarios(&[(Kind::EdgeCase, "notes"), (Kind::Realistic, "notes")]);

        let error = select(root.path(), &[], Mode::Fake)
            .map(|_| ())
            .unwrap_err();
        assert_eq!(
            error.to_string(),
            format!(
                "two scenarios in {} are called notes; rename one",
                root.path().display()
            )
        );
    }

    fn scenario(toml: &str) -> (tempfile::TempDir, Result<Scenario>) {
        scenario_of(Kind::EdgeCase, toml)
    }

    fn scenario_of(kind: Kind, toml: &str) -> (tempfile::TempDir, Result<Scenario>) {
        scenario_with_plan(kind, toml, PLAN)
    }

    fn scenario_with_plan(
        kind: Kind,
        toml: &str,
        plan: &str,
    ) -> (tempfile::TempDir, Result<Scenario>) {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join(FILE), toml).unwrap();
        fs::write(dir.path().join(DMP), plan).unwrap();
        fs::write(dir.path().join(SCRIPT), "").unwrap();
        let loaded = Scenario::load(kind, dir.path());
        (dir, loaded)
    }

    #[test]
    fn has_the_fake_model_call_its_tools_before_each_expected_verdict() {
        let (_dir, loaded) = scenario(
            r#"
            description = "Patient names in a project without personal data"

            [[set]]
            contradicts = false
            explanation = "Notes are not data."

            [[set]]
            changes = [{ created = "patients.csv" }]
            contradicts = true
            dmp_field = ["dataset[0].personal_data", "dataset[0].sensitive_data"]
            explanation = "The DMP says there is no personal data."
            fake_tool_calls = [{ tool = "read_file", arguments = { path = "patients.csv" } }]
            "#,
        );

        let replies: Vec<Value> = loaded
            .unwrap()
            .fake_replies()
            .iter()
            .map(|reply| serde_json::from_str(reply.body()).unwrap())
            .collect();
        assert_eq!(
            replies,
            [
                tool_call(
                    "report_verdict",
                    json!({ "contradicts": false, "explanation": "Notes are not data." })
                ),
                tool_call("read_file", json!({ "path": "patients.csv" })),
                tool_call(
                    "report_verdict",
                    json!({
                        "contradicts": true,
                        "explanation": "The DMP says there is no personal data.",
                        "updates": [{ "field": "dataset[0].personal_data", "value": null }]
                    })
                ),
            ]
        );
    }

    #[test]
    fn has_the_fake_model_fail_a_set_before_its_verdict_as_often_as_it_says() {
        let (_dir, loaded) = scenario(
            r#"
            description = "The API is out of its daily quota at first."

            [[set]]
            contradicts = false
            explanation = "Notes are not data."
            fake_failures = 2
            "#,
        );

        let replies = loaded.unwrap().fake_replies();

        assert_eq!(replies.len(), 3);
        for failure in &replies[..2] {
            assert!(failure.body().contains("daily quota"), "{}", failure.body());
        }
        assert!(replies[2].body().contains("report_verdict"));
    }

    #[test]
    fn accepts_the_expected_fields_and_the_fields_inside_them() {
        let expected = Expected {
            changes: None,
            contradicts: true,
            dmp_field: vec![
                "dataset[0].personal_data".to_string(),
                "dmp.dataset[0].distribution[0].format".to_string(),
            ],
            kind: None,
            explanation: "Why.".to_string(),
            fake_tool_calls: Vec::new(),
            fake_failures: 0,
        };
        let accepts_all = |contradicts: bool, fields: &[&str]| {
            expected.accepts(&Verdict {
                contradicts,
                updates: fields
                    .iter()
                    .map(|field| Update {
                        field: (*field).to_string(),
                        value: json!("yes"),
                    })
                    .collect(),
                explanation: "Because.".to_string(),
            })
        };
        let accepts =
            |contradicts: bool, field: Option<&str>| accepts_all(contradicts, field.as_slice());

        assert_eq!(
            [
                accepts(true, Some("dataset[0].personal_data")),
                accepts(true, Some("dmp.dataset[0].personal_data")),
                accepts(true, Some("$.dmp.dataset[0].distribution[0].format[0]")),
                accepts(true, Some("dataset[0].distribution[0].format")),
                accepts(true, Some("dataset[0].personal_data[1].note")),
                accepts(true, Some("dataset[0].distribution[0]")),
                accepts(true, Some("dataset[0].personal_data_note")),
                accepts(true, Some("dataset[1].personal_data")),
                accepts(
                    true,
                    Some("dataset[0].distribution[0].format[0] / dataset[0].title")
                ),
                accepts(true, Some("dataset[0].personal_data[first]")),
                accepts(true, Some("dataset[0].personal_data.")),
                accepts(true, None),
                accepts(false, None),
            ],
            [
                true, true, true, true, true, false, false, false, false, false, false, false,
                false
            ]
        );
        assert_eq!(
            [
                accepts_all(true, &["dataset[0].title", "dataset[0].personal_data"]),
                accepts_all(true, &["dataset[0].title", "dataset[1].personal_data"]),
            ],
            [true, false]
        );
    }

    #[test]
    fn needs_the_kind_of_each_realistic_contradiction() {
        let toml = |kind: &str| {
            format!(
                r#"
                description = "Patient names in a project without personal data"

                [[set]]
                contradicts = false
                explanation = "Notes are not data."

                [[set]]
                contradicts = true
                {kind}
                explanation = "The DMP says there is no personal data."
                "#
            )
        };

        let (dir, loaded) = scenario_of(Kind::Realistic, &toml(""));
        assert_eq!(
            loaded.err().unwrap().to_string(),
            format!(
                "set 2 in {} contradicts the DMP but has no kind; add one, such as kind = \
                 \"personal-data\", so that an analysis can count verdicts by kind",
                dir.path().join(FILE).display()
            )
        );
        let (_dir, loaded) = scenario(&toml(""));
        assert_eq!(loaded.unwrap().sets[1].kind, None);
        let (_dir, loaded) = scenario_of(Kind::Realistic, &toml(r#"kind = "personal-data""#));
        assert_eq!(
            loaded.unwrap().sets[1].kind,
            Some(ContradictionKind::PersonalData)
        );
        let (_dir, loaded) = scenario_of(Kind::Realistic, &toml(r#"kind = "names""#));
        let error = format!("{:#}", loaded.err().unwrap());
        assert!(error.contains("unknown variant `names`"), "{error}");
    }

    #[test]
    fn needs_a_plan_of_the_rda_dmp_common_standard() {
        let toml = "description = \"\"\n[[set]]\ncontradicts = false\nexplanation = \"\"\n";
        // DAMAP writes a time zone, and a dataset must say whether it holds personal data.
        let plan = PLAN
            .replace("10:30:00Z", "10:30:00")
            .replace(r#""personal_data": "no","#, "");

        let (dir, loaded) = scenario_with_plan(Kind::Realistic, toml, &plan);

        let error = format!("{:#}", loaded.err().unwrap());
        assert!(
            error.starts_with(&format!(
                "{} does not follow the RDA DMP Common Standard 1.2. Fix the fields below",
                dir.path().join(DMP).display()
            )),
            "{error}"
        );
        assert!(
            error.contains("at '/dmp/created': '2026-01-20T10:30:00' is not valid date-time"),
            "{error}"
        );
        assert!(
            error.contains("at '/dmp/dataset/0': missing properties 'personal_data'"),
            "{error}"
        );
        assert!(scenario_of(Kind::Realistic, toml).1.is_ok());
    }

    #[test]
    fn rejects_a_misspelled_field() {
        let (dir, loaded) = scenario(
            r#"
            description = "A typo"

            [[set]]
            contradict = true
            explanation = "Patient names."
            "#,
        );

        let error = format!("{:#}", loaded.err().unwrap());
        let path = dir.path().join(FILE);
        assert!(
            error.starts_with(&format!(
                "{} is not valid: TOML parse error",
                path.display()
            )),
            "{error}"
        );
        assert!(error.contains("unknown field `contradict`"), "{error}");
    }
}
