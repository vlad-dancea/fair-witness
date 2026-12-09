//! The plan as the rules of `jev-files` read it, and the rules that check Jev's answers about a
//! file against it. The rules read only the options Jev chose, never their probabilities, so
//! they fire the same at every threshold.
#![expect(dead_code, reason = "the jev-files step uses them, which comes next")]

use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::review::{file_types, formats};

/// The kind of file that a file's last extension makes it in the pre-filter by file type, which
/// `CLEARED_KINDS` lists.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExtKind {
    Code,
    Notes,
    Figure,
}

impl ExtKind {
    fn kind(self) -> FileKind {
        match self {
            ExtKind::Code => FileKind::Code,
            ExtKind::Notes => FileKind::Notes,
            ExtKind::Figure => FileKind::Figure,
        }
    }
}

/// The kind of file at `path` by its last extension, if it is one of `CLEARED_KINDS`.
pub(super) fn ext_kind(path: &Path) -> Option<ExtKind> {
    match file_types::kind(path)? {
        "analysis code" => Some(ExtKind::Code),
        "notes" => Some(ExtKind::Notes),
        "figures" => Some(ExtKind::Figure),
        _ => None,
    }
}

/// The options of the question `kind`, in the order Jev gets them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum FileKind {
    Data,
    Other,
    Notes,
    Code,
    Figure,
}

/// A rule of `jev-files` that keeps a set from being cleared.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Rule {
    /// The file is not of a kind that its extension and Jev agree on as code, notes or a figure,
    /// nor data without such an extension, or it was deleted.
    FileType,
    /// Jev did not read the change.
    Unread,
    /// A notes file states the terms of access or reuse.
    DeclaredTerms,
    /// The file holds data that no dataset of the plan describes.
    NoDataset,
    /// The file's dataset holds personal or sensitive data, or is closed.
    GuardedDataset,
    /// No format of the file's dataset matches the file.
    Format,
    /// The file names people.
    Identifiers,
    /// The files of a dataset add up to more than its largest distribution.
    Size,
}

/// What found that a notes file states terms of access or reuse.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Via {
    /// Jev's answer to `terms`.
    Jev,
    /// A word or phrase in `TERMS`.
    Text,
    Both,
}

/// A rule that fired, with the field of the plan it checks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fired {
    pub rule: Rule,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dmp_field: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub via: Option<Via>,
}

impl Fired {
    pub(super) fn new(rule: Rule, dmp_field: Option<String>) -> Self {
        Self {
            rule,
            dmp_field,
            via: None,
        }
    }
}

/// The fields of a DMP that Jev or the rules read. Fields that are missing or of another type
/// are `None`.
#[derive(Debug, Default)]
pub(super) struct Plan {
    pub(super) title: Option<String>,
    pub(super) description: Option<String>,
    pub(super) datasets: Vec<Dataset>,
}

#[derive(Debug)]
pub(super) struct Dataset {
    pub(super) title: Option<String>,
    pub(super) description: Option<String>,
    pub(super) kind: Option<String>,
    personal_data: Option<String>,
    sensitive_data: Option<String>,
    distributions: Vec<Distribution>,
}

#[derive(Debug)]
struct Distribution {
    formats: Vec<String>,
    data_access: Option<String>,
    /// Only a positive size counts.
    byte_size: Option<u64>,
}

impl Plan {
    /// The plan in the RDA maDMP JSON `dmp`, under `dmp` or not. Text that is no JSON object
    /// gives a plan without datasets.
    pub(super) fn parse(dmp: &str) -> Self {
        let Ok(document) = serde_json::from_str::<Value>(dmp) else {
            return Self::default();
        };
        let plan = document.get("dmp").unwrap_or(&document);
        Self {
            title: text(plan, "title"),
            description: text(plan, "description"),
            datasets: list(plan, "dataset")
                .map(|dataset| Dataset {
                    title: text(dataset, "title"),
                    description: text(dataset, "description"),
                    kind: text(dataset, "type"),
                    personal_data: text(dataset, "personal_data"),
                    sensitive_data: text(dataset, "sensitive_data"),
                    distributions: list(dataset, "distribution")
                        .map(|distribution| Distribution {
                            formats: list(distribution, "format")
                                .filter_map(Value::as_str)
                                .map(str::to_string)
                                .collect(),
                            data_access: text(distribution, "data_access"),
                            byte_size: distribution
                                .get("byte_size")
                                .and_then(Value::as_u64)
                                .filter(|size| *size > 0),
                        })
                        .collect(),
                })
                .collect(),
        }
    }
}

fn text(value: &Value, field: &str) -> Option<String> {
    value.get(field).and_then(Value::as_str).map(str::to_string)
}

fn list<'a>(value: &'a Value, field: &str) -> impl Iterator<Item = &'a Value> {
    value
        .get(field)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
}

/// What the rules know about a file Jev answered about.
pub(super) struct FileFacts<'a> {
    pub(super) ext_kind: Option<ExtKind>,
    /// The file's last extension, in lower case.
    pub(super) extension: Option<&'a str>,
    pub(super) media_types: &'a [String],
    /// The content that Jev got.
    pub(super) content: &'a str,
}

/// The options Jev chose about one file, each `None` when it was not asked or Jev refused.
#[derive(Debug, Default)]
pub(super) struct Chosen {
    pub(super) kind: Option<FileKind>,
    pub(super) terms: Option<bool>,
    pub(super) belongs: Option<bool>,
    /// The index of the dataset Jev chose, among two or more.
    pub(super) dataset: Option<usize>,
    pub(super) identifies: Option<bool>,
}

impl Chosen {
    /// The dataset the file's data belongs to: with one dataset in the plan that one, and
    /// otherwise the one Jev chose, but only when Jev says the file is data of the plan.
    pub(super) fn dataset(&self, plan: &Plan) -> Option<usize> {
        if self.kind != Some(FileKind::Data) || self.belongs != Some(true) {
            return None;
        }
        match plan.datasets.len() {
            1 => Some(0),
            _ => self.dataset,
        }
    }
}

/// Words and phrases that state terms of access or reuse. A notes file that holds one of them,
/// as a whole word, never clears, whatever Jev answers to `terms`.
const TERMS: [&str; 15] = [
    "licence",
    "license",
    "licensed",
    "cc by",
    "cc-by",
    "cc0",
    "creativecommons.org",
    "public domain",
    "open access",
    "open data",
    "without registration",
    "on request",
    "embargo",
    "restricted access",
    "closed access",
];

/// The rules that fire on a file that Jev answered about.
pub(super) fn rules(file: &FileFacts, chosen: &Chosen, plan: &Plan) -> Vec<Fired> {
    let mut fired = Vec::new();
    let agrees = match chosen.kind {
        None => true,
        Some(FileKind::Data) => file.ext_kind.is_none(),
        Some(FileKind::Other) => false,
        Some(kind) => file.ext_kind.map(ExtKind::kind) == Some(kind),
    };
    if !agrees {
        fired.push(Fired::new(Rule::FileType, None));
    }
    if file.ext_kind == Some(ExtKind::Notes) {
        let via = match (chosen.terms == Some(true), declares_terms(file.content)) {
            (true, true) => Some(Via::Both),
            (true, false) => Some(Via::Jev),
            (false, true) => Some(Via::Text),
            (false, false) => None,
        };
        if let Some(via) = via {
            fired.push(Fired {
                via: Some(via),
                ..Fired::new(Rule::DeclaredTerms, None)
            });
        }
    }
    if chosen.kind != Some(FileKind::Data) {
        return fired;
    }
    if plan.datasets.is_empty() || chosen.belongs == Some(false) {
        fired.push(Fired::new(Rule::NoDataset, Some("dataset".to_string())));
    }
    let index = chosen.dataset(plan);
    if let Some((index, dataset)) = index.and_then(|i| Some((i, plan.datasets.get(i)?))) {
        if let Some(field) = guarded(dataset) {
            fired.push(Fired::new(
                Rule::GuardedDataset,
                Some(format!("dataset[{index}].{field}")),
            ));
        }
        if !dataset.matches(file) {
            let field = if dataset.distributions.is_empty() {
                "distribution"
            } else {
                "distribution[0].format"
            };
            fired.push(Fired::new(
                Rule::Format,
                Some(format!("dataset[{index}].{field}")),
            ));
        }
    }
    if chosen.identifies == Some(true) {
        let field = index.map(|index| format!("dataset[{index}].personal_data"));
        fired.push(Fired::new(Rule::Identifiers, field));
    }
    fired
}

/// The field that makes `dataset` one whose promises a single file cannot show it keeps: personal
/// or sensitive data other than `no`, or every distribution closed.
fn guarded(dataset: &Dataset) -> Option<&'static str> {
    let no = |value: &Option<String>| {
        value
            .as_deref()
            .is_some_and(|v| v.eq_ignore_ascii_case("no"))
    };
    if !no(&dataset.personal_data) {
        return Some("personal_data");
    }
    if !no(&dataset.sensitive_data) {
        return Some("sensitive_data");
    }
    let closed = |distribution: &Distribution| {
        distribution
            .data_access
            .as_deref()
            .is_some_and(|access| access.eq_ignore_ascii_case("closed"))
    };
    (!dataset.distributions.is_empty() && dataset.distributions.iter().all(closed))
        .then_some("distribution[0].data_access")
}

impl Dataset {
    /// Whether a format of any of its distributions names the file's type.
    pub(super) fn matches(&self, file: &FileFacts) -> bool {
        self.distributions
            .iter()
            .flat_map(|distribution| &distribution.formats)
            .any(|entry| formats::matches(entry, file.extension, file.media_types))
    }
}

/// The rules that fire on a set, from the datasets that its files belong to and their sizes,
/// for the files that matched a format of their dataset.
pub(super) fn size(assigned: &[(usize, u64)], plan: &Plan) -> Vec<Fired> {
    let mut fired = Vec::new();
    for (index, dataset) in plan.datasets.iter().enumerate() {
        let largest = dataset
            .distributions
            .iter()
            .enumerate()
            .filter_map(|(at, distribution)| Some((distribution.byte_size?, at)))
            .max();
        let Some((largest, at)) = largest else {
            continue;
        };
        let total: u64 = assigned
            .iter()
            .filter(|(dataset, _)| *dataset == index)
            .map(|(_, bytes)| bytes)
            .sum();
        if total > largest {
            fired.push(Fired::new(
                Rule::Size,
                Some(format!("dataset[{index}].distribution[{at}].byte_size")),
            ));
        }
    }
    fired
}

/// Whether `content` holds one of `TERMS` as whole words, without regard to case and spacing.
fn declares_terms(content: &str) -> bool {
    let content = content
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase();
    let word_edge = |c: Option<char>| !c.is_some_and(char::is_alphanumeric);
    TERMS.iter().any(|term| {
        content.match_indices(term).any(|(at, _)| {
            word_edge(content[..at].chars().next_back())
                && word_edge(content[at + term.len()..].chars().next())
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const ONE: &str = r#"{"dmp": {
        "title": "Recovery after knee replacement",
        "dataset": [{
            "title": "Anonymised recovery measurements",
            "personal_data": "no",
            "sensitive_data": "no",
            "distribution": [
                { "format": ["text/csv"], "byte_size": 2000000, "data_access": "shared" }
            ]
        }]
    }}"#;

    const TWO: &str = r#"{"dmp": {
        "dataset": [
            {
                "title": "Interview transcripts",
                "personal_data": "yes",
                "sensitive_data": "no",
                "distribution": [{ "format": ["application/vnd.oasis.opendocument.text"] }]
            },
            {
                "title": "Sensor readings",
                "personal_data": "no",
                "sensitive_data": "no",
                "distribution": [
                    { "format": [".csv"], "data_access": "closed" },
                    { "format": ["text/csv"], "data_access": "closed" }
                ]
            }
        ]
    }}"#;

    /// The README of the scenario that Jev cleared in the pilot at 0.97, as the scenario's
    /// script writes it.
    fn pilot_readme() -> &'static str {
        let script = include_str!(
            "../../../../../../scenarios/realistic/clinic-export-staged-for-open-release/script.sh"
        );
        let start = script.find("<<'MD'\n").unwrap() + "<<'MD'\n".len();
        let end = start + script[start..].find("\nMD\n").unwrap();
        &script[start..end]
    }

    fn data(belongs: bool) -> Chosen {
        Chosen {
            kind: Some(FileKind::Data),
            belongs: Some(belongs),
            identifies: Some(false),
            ..Chosen::default()
        }
    }

    fn kind(kind: FileKind) -> Chosen {
        Chosen {
            kind: Some(kind),
            ..Chosen::default()
        }
    }

    fn fired(rule: Rule, dmp_field: Option<&str>) -> Fired {
        Fired::new(rule, dmp_field.map(str::to_string))
    }

    fn terms(via: Via) -> Fired {
        Fired {
            via: Some(via),
            ..fired(Rule::DeclaredTerms, None)
        }
    }

    #[test]
    fn fires_each_rule_on_the_answers_that_break_it() {
        let (one, two, none) = (Plan::parse(ONE), Plan::parse(TWO), Plan::parse("{}"));
        let readme = pilot_readme();
        let cases = [
            (
                "analysis/clean.py",
                "import pandas",
                kind(FileKind::Code),
                &one,
            ),
            (
                "figures/ph.png",
                "binary file",
                kind(FileKind::Figure),
                &one,
            ),
            (
                "analysis/clean.py",
                "import pandas",
                kind(FileKind::Data),
                &one,
            ),
            (
                "notes/plan.txt",
                "Visit site 2.",
                kind(FileKind::Notes),
                &one,
            ),
            ("raw/a.csv", "id\n1\n", kind(FileKind::Other), &one),
            (
                "notes/README.md",
                "Run clean.py first.",
                kind(FileKind::Notes),
                &one,
            ),
            (
                "release/README.md",
                readme,
                Chosen {
                    terms: Some(false),
                    ..kind(FileKind::Notes)
                },
                &one,
            ),
            (
                "notes/access.md",
                "Anyone may reuse the tables.",
                Chosen {
                    terms: Some(true),
                    ..kind(FileKind::Notes)
                },
                &one,
            ),
            (
                "LICENSE.md",
                "Licensed under\n  CC0.",
                Chosen {
                    terms: Some(true),
                    ..kind(FileKind::Notes)
                },
                &one,
            ),
            (
                "notes/a.md",
                "Open the uncc0 folder. Two licenses were bought.",
                kind(FileKind::Notes),
                &one,
            ),
            ("raw/a.csv", "id\n1\n", data(true), &one),
            ("raw/a.csv", "id\n1\n", data(false), &one),
            ("raw/a.csv", "id\n1\n", data(true), &none),
            ("raw/a.xlsx", "binary file", data(true), &one),
            (
                "raw/a.csv",
                "name,email\n",
                Chosen {
                    identifies: Some(true),
                    ..data(true)
                },
                &one,
            ),
            (
                "raw/a.odt",
                "binary file",
                Chosen {
                    dataset: Some(0),
                    ..data(true)
                },
                &two,
            ),
            (
                "raw/a.csv",
                "id\n1\n",
                Chosen {
                    dataset: Some(1),
                    ..data(true)
                },
                &two,
            ),
        ];

        let fired_on: Vec<(&str, Vec<Fired>)> = cases
            .iter()
            .map(|(path, content, chosen, plan)| {
                let path = Path::new(path);
                let extension = file_types::extension(path);
                let binary = content.starts_with("binary file");
                let media_types = formats::media_types(extension.as_deref(), binary);
                let file = FileFacts {
                    ext_kind: ext_kind(path),
                    extension: extension.as_deref(),
                    media_types: &media_types,
                    content,
                };
                (path.to_str().unwrap(), rules(&file, chosen, plan))
            })
            .collect();

        assert_eq!(
            fired_on,
            [
                ("analysis/clean.py", vec![]),
                ("figures/ph.png", vec![]),
                ("analysis/clean.py", vec![fired(Rule::FileType, None)]),
                // A `.txt` note never clears.
                ("notes/plan.txt", vec![fired(Rule::FileType, None)]),
                ("raw/a.csv", vec![fired(Rule::FileType, None)]),
                ("notes/README.md", vec![]),
                // Jev said no with 0.97 to this README in the pilot.
                ("release/README.md", vec![terms(Via::Text)]),
                ("notes/access.md", vec![terms(Via::Jev)]),
                ("LICENSE.md", vec![terms(Via::Both)]),
                // Only whole words count.
                ("notes/a.md", vec![]),
                ("raw/a.csv", vec![]),
                ("raw/a.csv", vec![fired(Rule::NoDataset, Some("dataset"))]),
                ("raw/a.csv", vec![fired(Rule::NoDataset, Some("dataset"))]),
                (
                    "raw/a.xlsx",
                    vec![fired(
                        Rule::Format,
                        Some("dataset[0].distribution[0].format")
                    )]
                ),
                (
                    "raw/a.csv",
                    vec![fired(Rule::Identifiers, Some("dataset[0].personal_data"))]
                ),
                (
                    "raw/a.odt",
                    vec![fired(
                        Rule::GuardedDataset,
                        Some("dataset[0].personal_data")
                    )]
                ),
                (
                    "raw/a.csv",
                    vec![fired(
                        Rule::GuardedDataset,
                        Some("dataset[1].distribution[0].data_access")
                    )]
                ),
            ]
        );
    }

    #[test]
    fn fires_when_a_dataset_s_files_outgrow_its_largest_distribution() {
        let plan = Plan::parse(ONE);

        let fired = [
            size(&[(0, 1_500_000), (0, 400_000)], &plan),
            size(&[(0, 1_500_000), (0, 600_000)], &plan),
        ];

        assert_eq!(
            fired,
            [
                vec![],
                vec![Fired::new(
                    Rule::Size,
                    Some("dataset[0].distribution[0].byte_size".to_string())
                )],
            ]
        );
    }
}
