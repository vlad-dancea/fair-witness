//! The folder a runner run writes to: `results.json` with the runs that have ended, and their
//! events.

use std::fs;
use std::io;
use std::mem;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use fair_witness_core::session::Record;
use jiff::Timestamp;
use serde::Serialize;

use crate::report::{self, Accuracy, Refused, RunOutcome};

/// What a run of all the scenarios writes to `results.json`.
#[derive(Serialize)]
pub(crate) struct Results {
    pub started: Timestamp,
    pub status: Status,
    /// The API of the real models.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ai_url: Option<String>,
    pub repeats: usize,
    pub debounce_ms: Debounces,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub accuracy: Vec<Accuracy>,
    /// The models and efforts the API refused, which did not run.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub refused: Vec<Refused>,
    /// The runs that have ended.
    pub runs: Vec<RunOutcome>,
}

/// How far the runner got. A runner that crashed or was killed leaves `running` behind.
#[derive(Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Status {
    Running,
    /// A signal stopped the runner, so the runs that had not ended are missing.
    #[cfg_attr(
        not(unix),
        expect(dead_code, reason = "only a signal on Unix stops the runner")
    )]
    Interrupted,
    Finished,
}

/// How long fair-witness waited for the folder to be quiet in each kind of scenario.
#[derive(Serialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) struct Debounces {
    pub edge_cases: u64,
    pub realistic: u64,
}

/// What the runner prints once every run has ended.
pub(crate) struct Finished {
    pub folder: PathBuf,
    pub outcomes: Vec<RunOutcome>,
    pub accuracy: Vec<Accuracy>,
    pub refused: Vec<Refused>,
}

/// The folder of a run of the runner, whose `results.json` holds the runs that have ended at
/// any time, so that an interrupted or crashed runner keeps them.
pub(crate) struct Output {
    pub folder: PathBuf,
    pub results: Results,
    /// The place of each run in `results.runs`, which keeps them in the order of their places.
    places: Vec<usize>,
}

impl Output {
    /// Creates a new folder in `output`, named after when the runner started, with
    /// `results.json` in it.
    pub(crate) fn create(output: &Path, results: Results) -> Result<Self> {
        let name = results.started.strftime("%Y%m%dT%H%M%SZ").to_string();
        let output = Self {
            folder: new_folder(output, &name)?,
            results,
            places: Vec::new(),
        };
        output.write()?;
        Ok(output)
    }

    /// Writes the events of the run at `place`, one per line as fair-witness printed them, to
    /// the file its outcome names, and adds the outcome to `results.json`.
    pub(crate) fn save(
        &mut self,
        place: usize,
        outcome: RunOutcome,
        records: &[Record],
    ) -> Result<()> {
        let mut lines = String::new();
        for record in records {
            lines.push_str(&serde_json::to_string(record)?);
            lines.push('\n');
        }
        let path = self.folder.join(&outcome.events);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("could not create {}", parent.display()))?;
        }
        fs::write(&path, lines).with_context(|| format!("could not write {}", path.display()))?;
        let index = self.places.partition_point(|before| *before < place);
        self.places.insert(index, place);
        self.results.runs.insert(index, outcome);
        // Only real models have an API, and only they are measured.
        if self.results.ai_url.is_some() {
            self.results.accuracy = report::accuracy(&self.results.runs);
        }
        self.write()
    }

    /// Marks the results finished and hands over what the runner reports, so that nothing holds
    /// the output while the report prints and a signal does not wait for stdout. Nothing writes
    /// finished results again.
    pub(crate) fn finish(&mut self) -> Result<Finished> {
        self.end(Status::Finished)?;
        Ok(Finished {
            folder: self.folder.clone(),
            outcomes: mem::take(&mut self.results.runs),
            accuracy: mem::take(&mut self.results.accuracy),
            refused: mem::take(&mut self.results.refused),
        })
    }

    pub(crate) fn end(&mut self, status: Status) -> Result<()> {
        self.results.status = status;
        self.write()
    }

    /// Replaces `results.json` in one step, so that a runner stopped while writing it leaves the
    /// one before.
    fn write(&self) -> Result<()> {
        let path = self.folder.join("results.json");
        let part = self.folder.join("results.json.part");
        fs::write(&part, serde_json::to_string_pretty(&self.results)? + "\n")
            .with_context(|| format!("could not write {}", part.display()))?;
        fs::rename(&part, &path).with_context(|| format!("could not write {}", path.display()))
    }
}

/// Creates the folder `name` in `output`, or `name-2` and so on when another run that started
/// in the same second has it.
fn new_folder(output: &Path, name: &str) -> Result<PathBuf> {
    fs::create_dir_all(output).with_context(|| format!("could not create {}", output.display()))?;
    for number in 1.. {
        let folder = match number {
            1 => output.join(name),
            _ => output.join(format!("{name}-{number}")),
        };
        match fs::create_dir(&folder) {
            Ok(()) => return Ok(folder),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => {
                return Err(e).with_context(|| format!("could not create {}", folder.display()));
            }
        }
    }
    unreachable!("there is always a number left")
}
