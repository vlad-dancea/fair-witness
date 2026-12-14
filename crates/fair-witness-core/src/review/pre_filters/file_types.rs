use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};

use super::{Input, Step, StepFuture, StepOutcome, StepRun, Verdict};
use crate::escape;
use crate::watcher::Change;

/// A kind of file that a DMP does not cover.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClearedKind {
    Code,
    Notes,
    Figure,
}

/// The kinds of file that the pre-filter by file type takes to be outside any DMP, with the
/// extensions that make a file one of them, which is a research choice of Study 2 of the thesis
/// and not a rule of fair-witness. They follow the change sets that the feasibility run found
/// outside the DMP. Extensions count without regard to case. A folder name never counts, since
/// folders differ from project to project.
///
/// Some extensions are left out on purpose, because research data comes in them too: `txt`,
/// `csv`, `json` and `sql` for exports and dumps, `docx` and `odt` for transcripts and consent
/// forms, `pdf` for papers and forms, `jpg` and `tif` for photos and microscopy, `ts` for video
/// in an MPEG transport stream, and `js` for the X archive that data donation studies collect.
const CLEARED_KINDS: &[(ClearedKind, &[&str])] = &[
    (
        ClearedKind::Code,
        &[
            "py", "ipynb", "r", "rmd", "qmd", "jl", "m", "do", "sas", "sps", "stan", "sh", "ps1",
            "c", "h", "cpp", "hpp", "rs", "go", "java", "f90", "pl", "rb",
        ],
    ),
    (ClearedKind::Notes, &["md", "rst", "org", "tex", "bib"]),
    (ClearedKind::Figure, &["png", "svg", "eps"]),
];

/// The pre-filter by file type. It clears a change set, with a verdict that it does not contradict
/// the DMP, when every change in it is one of these:
///
/// - A file of one of the `CLEARED_KINDS` created or changed.
/// - A folder created or changed, which is a folder that fair-witness can list at the time of the
///   review. The files in a new folder come as changes of their own.
/// - A rename that keeps the extension, or a missing one, such as of a folder, or whose both names
///   are of the `CLEARED_KINDS`.
///
/// A deletion never clears. A deleted folder comes as one change, without the files that were in
/// it, and once it is gone nothing tells it from a file, as with a folder `physionet.org` that
/// wget made for a download.
pub struct FileTypes;

impl FileTypes {
    pub const NAME: &'static str = "file-types";
}

const CLEARED: &str = "Every change is to analysis code, notes, figures or folders, or is a \
    rename that keeps the file type, which a DMP does not cover.";

impl Step for FileTypes {
    fn name(&self) -> &'static str {
        Self::NAME
    }

    fn run<'a>(&'a self, input: &'a Input<'a>) -> StepFuture<'a> {
        let outcome = match input.changes.iter().find_map(|c| uncleared(input.root, c)) {
            Some(finding) => StepOutcome::Undecided {
                finding: Some(finding),
            },
            None => StepOutcome::Decided(Verdict {
                contradicts: false,
                updates: Vec::new(),
                explanation: CLEARED.to_string(),
            }),
        };
        Box::pin(async move { StepRun::from(Ok(outcome)) })
    }
}

/// Why `change` keeps its set from being cleared, or `None` when it does not.
fn uncleared(root: &Path, change: &Change) -> Option<String> {
    match change {
        Change::Created(path) | Change::Changed(path) => {
            (kind(path).is_none() && !readable_folder(&root.join(path))).then(|| not_cleared(path))
        }
        Change::Deleted(path) => Some(format!(
            "{} was deleted, which may have been a folder of data",
            escape::path(path)
        )),
        Change::Renamed { from, to } => {
            let same_type = extension(from) == extension(to);
            let both_cleared = kind(from).is_some() && kind(to).is_some();
            (!same_type && !both_cleared).then(|| {
                format!(
                    "renaming {} to {} changes its file type",
                    escape::path(from),
                    escape::path(to)
                )
            })
        }
    }
}

/// Whether `path` is a folder whose files the watcher could list, so that they come as changes
/// of their own.
pub(super) fn readable_folder(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir()) && fs::read_dir(path).is_ok()
}

fn not_cleared(path: &Path) -> String {
    format!(
        "{} is not analysis code, notes, a figure or a folder",
        escape::path(path)
    )
}

pub(super) fn extension(path: &Path) -> Option<String> {
    path.extension()
        .map(|extension| extension.to_string_lossy().to_lowercase())
}

/// The cleared kind that `path` is of by its last extension, if any.
pub(super) fn kind(path: &Path) -> Option<ClearedKind> {
    let extension = extension(path)?;
    CLEARED_KINDS
        .iter()
        .find(|(_, extensions)| extensions.contains(&extension.as_str()))
        .map(|(kind, _)| *kind)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::watcher::Filter;

    async fn run(root: &Path, changes: &[Change]) -> StepOutcome {
        let filter = Filter::new(root).unwrap();
        let input = Input {
            root,
            filter: &filter,
            dmp: "{}",
            changes,
            since_last_run: false,
        };
        FileTypes.run(&input).await.outcome.unwrap()
    }

    fn finding(outcome: StepOutcome) -> Option<String> {
        match outcome {
            StepOutcome::Decided(_) => None,
            StepOutcome::Undecided { finding } => finding,
        }
    }

    fn renamed(from: &str, to: &str) -> Change {
        Change::Renamed {
            from: PathBuf::from(from),
            to: PathBuf::from(to),
        }
    }

    #[tokio::test]
    async fn clears_code_notes_figures_folders_and_renames_that_keep_the_type() {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir(root.path().join("results")).unwrap();

        let outcome = run(
            root.path(),
            &[
                Change::Created("analysis/clean.PY".into()),
                Change::Changed("notes/2026-11-03.md".into()),
                Change::Created("figures/ph.svg".into()),
                Change::Created("results".into()),
                renamed("data", "raw"),
                renamed("raw/site-1.csv", "raw/site-01.csv"),
                renamed("draft.md", "draft.tex"),
            ],
        )
        .await;

        assert_eq!(
            outcome,
            StepOutcome::Decided(Verdict {
                contradicts: false,
                updates: Vec::new(),
                explanation: CLEARED.to_string(),
            })
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn leaves_a_new_folder_it_cannot_list_to_the_model() {
        use std::os::unix::fs::PermissionsExt;

        let root = tempfile::tempdir().unwrap();
        let folder = root.path().join("patients");
        fs::create_dir(&folder).unwrap();
        fs::set_permissions(&folder, fs::Permissions::from_mode(0o000)).unwrap();
        let listable = fs::read_dir(&folder).is_ok();

        let outcome = run(root.path(), &[Change::Created("patients".into())]).await;

        fs::set_permissions(&folder, fs::Permissions::from_mode(0o755)).unwrap();
        // Root can list any folder, and then the folder clears.
        if !listable {
            assert_eq!(
                finding(outcome),
                Some("patients is not analysis code, notes, a figure or a folder".to_string())
            );
        }
    }

    #[tokio::test]
    async fn leaves_data_deletions_and_new_file_types_to_the_model() {
        let root = tempfile::tempdir().unwrap();
        let sets = [
            vec![
                Change::Created("plot.png".into()),
                Change::Created("raw/site-01.csv".into()),
            ],
            vec![Change::Deleted("physionet.org".into())],
            vec![Change::Created("interviews/07.ts".into())],
            vec![Change::Created("gone".into())],
            vec![renamed("raw/site-01.csv", "raw/site-01.xlsx")],
            vec![renamed("analysis.py", "analysis.txt")],
        ];

        let mut findings = Vec::new();
        for changes in &sets {
            findings.push(finding(run(root.path(), changes).await));
        }

        assert_eq!(
            findings,
            [
                Some("raw/site-01.csv is not analysis code, notes, a figure or a folder".into()),
                Some("physionet.org was deleted, which may have been a folder of data".into()),
                Some("interviews/07.ts is not analysis code, notes, a figure or a folder".into()),
                Some("gone is not analysis code, notes, a figure or a folder".into()),
                Some("renaming raw/site-01.csv to raw/site-01.xlsx changes its file type".into()),
                Some("renaming analysis.py to analysis.txt changes its file type".into()),
            ]
        );
    }
}
