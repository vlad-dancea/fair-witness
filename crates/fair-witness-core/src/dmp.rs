//! The DMP a session reviews against, and the places it comes from.

use std::fs;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::damap::Notices;
use crate::damap::{self, Login};
use crate::net::same_url;
use crate::project::Project;

/// Where the text of a DMP came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DmpOrigin {
    Downloaded,
    SavedCopy,
    File,
}

/// Which version of a DMP a review used.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DmpVersion {
    pub origin: DmpOrigin,
    /// When the plan last changed, as `dmp.modified` says. A file may leave it out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modified: Option<String>,
    /// The start of the SHA-256 of the text.
    pub hash: String,
}

/// The text of a DMP, with what a person and the log are told about it.
#[derive(Debug, Clone, PartialEq)]
pub struct Dmp {
    pub(crate) text: String,
    pub version: DmpVersion,
    /// The header line that names it.
    pub status: String,
    /// What went wrong without keeping it from being used.
    pub warning: Option<String>,
}

impl Dmp {
    pub fn from_rda(document: &RdaDmp, origin: DmpOrigin, status: String) -> Self {
        let text = format!("{:#}", document.0);
        let modified = document.plan("modified").map(str::to_string);
        let hash = short_hash(&text);
        Self {
            text,
            version: DmpVersion {
                origin,
                modified,
                hash,
            },
            status,
            warning: None,
        }
    }
}

/// A DMP as JSON of the RDA DMP Common Standard, with the plan under `dmp`, as DAMAP's RDA export
/// gives it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "Value", into = "Value")]
pub struct RdaDmp(Value);

impl TryFrom<Value> for RdaDmp {
    type Error = anyhow::Error;

    fn try_from(document: Value) -> Result<Self> {
        if !document.get("dmp").is_some_and(Value::is_object) {
            bail!("the JSON has no `dmp` object, where the RDA DMP Common Standard puts the plan");
        }
        Ok(Self(document))
    }
}

impl From<RdaDmp> for Value {
    fn from(document: RdaDmp) -> Self {
        document.0
    }
}

impl RdaDmp {
    /// The text of the plan's field `name`, if it has one.
    fn plan(&self, name: &str) -> Option<&str> {
        self.0["dmp"].get(name).and_then(Value::as_str)
    }

    /// The project's title, the same one DAMAP's list of DMPs shows, or else the DMP's.
    fn title(&self) -> Option<&str> {
        let project = self
            .0
            .pointer("/dmp/project/0/title")
            .and_then(Value::as_str);
        damap::first_title([project, self.plan("title")])
    }
}

fn short_hash(text: &str) -> String {
    Sha256::digest(text)
        .iter()
        .take(6)
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// The warning that a DMP could not be fetched because of `why`, so that reviews go on with the
/// text they have, from `origin`.
pub(crate) fn kept_warning(origin: DmpOrigin, why: &anyhow::Error) -> String {
    let kept = match origin {
        DmpOrigin::Downloaded => {
            "could not download the DMP, so changes are checked against the \
                                  last version downloaded"
        }
        DmpOrigin::SavedCopy => {
            "could not download the DMP, so changes are checked against the \
                                 copy saved before"
        }
        DmpOrigin::File => {
            "could not read the DMP, so changes are checked against the last \
                            version read"
        }
    };
    format!("Warning: {kept}: {why:#}")
}

pub(crate) type DmpFuture<'a> = Pin<Box<dyn Future<Output = Result<Dmp>> + Send + 'a>>;

/// Where a session gets the DMP before each review.
pub trait DmpSource: Send + Sync {
    /// The DMP as it is now. Nobody can answer a prompt or read a line by the time a session asks,
    /// so it says what went wrong only through its error.
    fn fetch(&self) -> DmpFuture<'_>;
}

/// The DMP in a file, as `--dmp-file` names it.
#[derive(Clone)]
pub struct FileDmp {
    path: PathBuf,
    shown: PathBuf,
}

impl FileDmp {
    /// The file `path` as seen from the folder `here` that a run started in.
    pub fn new(here: &Path, path: &Path) -> Self {
        Self {
            path: here.join(path),
            shown: path.to_path_buf(),
        }
    }

    pub fn read(&self) -> Result<Dmp> {
        let shown = self.shown.display();
        let text =
            fs::read_to_string(&self.path).with_context(|| format!("could not read {shown}"))?;
        let document = serde_json::from_str::<Value>(&text)
            .map_err(anyhow::Error::from)
            .and_then(RdaDmp::try_from)
            .with_context(|| format!("{shown} is not an RDA DMP JSON file"))?;
        let status = format!("Comparing changes with the DMP in {shown}.");
        Ok(Dmp::from_rda(&document, DmpOrigin::File, status))
    }
}

impl DmpSource for FileDmp {
    fn fetch(&self) -> DmpFuture<'_> {
        let file = self.clone();
        // On a thread of its own, so that a file on a network drive that hangs can only use up
        // the time a session gives it.
        Box::pin(async move { tokio::task::spawn_blocking(move || file.read()).await? })
    }
}

/// DMP `id` on the DAMAP at `url`, for the folder `project`.
pub struct DamapDmp {
    project: Project,
    url: String,
    id: i64,
}

impl DamapDmp {
    pub fn new(project: Project, url: String, id: i64) -> Self {
        Self { project, url, id }
    }

    /// Downloads the DMP, logging in as `login` allows, and keeps a copy of it when it is the one
    /// chosen in `setup`, which can differ from the one this run started with by now.
    pub async fn download(&self, login: Login<'_>) -> Result<Dmp> {
        let (damap, instance) = damap::reach(&self.url).await?;
        // Read each time, since the last refresh or a `setup` or `logout` meanwhile changed it.
        let saved = self.project.credentials()?.damap;
        let damap = damap::log_in(&self.project, damap, &instance, saved.as_ref(), login).await?;
        let document = damap.rda_dmp(self.id).await?;
        let status = format!(
            "Comparing changes with project #{} - {}.",
            self.id,
            document.title().unwrap_or("(untitled)")
        );
        let mut dmp = Dmp::from_rda(&document, DmpOrigin::Downloaded, status);
        // The DMP is downloaded, so a copy that cannot be saved only costs the fallback.
        if self.is_chosen()
            && let Err(e) = self.project.save_dmp(&self.url, self.id, &document)
        {
            dmp.warning = Some(format!("Warning: could not save a copy of the DMP: {e:#}"));
        }
        Ok(dmp)
    }

    /// The copy of the DMP an earlier run saved, if there is one, in place of the one that could
    /// not be downloaded because of `why`.
    pub fn saved_copy(&self, why: &anyhow::Error) -> Result<Option<Dmp>> {
        let Some(document) = self.project.saved_dmp(&self.url, self.id)? else {
            return Ok(None);
        };
        let status = format!(
            "Comparing changes with the saved copy of project #{}.",
            self.id
        );
        let mut dmp = Dmp::from_rda(&document, DmpOrigin::SavedCopy, status);
        dmp.warning = Some(kept_warning(DmpOrigin::SavedCopy, why));
        Ok(Some(dmp))
    }

    fn is_chosen(&self) -> bool {
        matches!(
            self.project.config(),
            Ok(Some(config)) if config.damap.dmp_id == Some(self.id)
                && same_url(&config.damap.frontend_url, &self.url)
        )
    }
}

impl DmpSource for DamapDmp {
    fn fetch(&self) -> DmpFuture<'_> {
        Box::pin(self.download(Login::SavedOnly(&Quiet)))
    }
}

/// Tells nobody how a login goes, since a session's reviews run under the screen.
struct Quiet;

impl Notices for Quiet {
    fn notice(&self, _: &str) {}
}

#[cfg(test)]
mod tests {
    use std::thread::JoinHandle;

    use serde_json::json;
    use tempfile::TempDir;

    use super::*;
    use crate::project::{Config, Credentials, DamapConfig, DamapLogin};
    use crate::testing::{Download, FakeDamap, Request, answer, fake_damap, rda_dmp};

    const ID: i64 = 3;

    /// A folder set up for DMP `chosen` on `damap`, and logged in there.
    fn folder(damap: &FakeDamap, chosen: i64) -> (TempDir, Project) {
        let root = tempfile::tempdir().unwrap();
        let project = Project::new(root.path().to_path_buf());
        project
            .save_config(&Config {
                damap: DamapConfig {
                    frontend_url: damap.url.clone(),
                    dmp_id: Some(chosen),
                },
                ai: None,
            })
            .unwrap();
        project
            .save_credentials(&Credentials {
                damap: Some(DamapLogin {
                    url: damap.url.clone(),
                    login_server: Some(damap.login_server.clone()),
                    refresh_token: "saved".to_string(),
                }),
                ai: None,
            })
            .unwrap();
        (root, project)
    }

    fn sent_tokens(requests: JoinHandle<Vec<Request>>) -> Vec<String> {
        requests
            .join()
            .unwrap()
            .iter()
            .map(|(_, body)| {
                let form = body.as_str().unwrap();
                let token = form
                    .split('&')
                    .find_map(|field| field.strip_prefix("refresh_token="));
                token.unwrap().to_string()
            })
            .collect()
    }

    #[tokio::test]
    async fn keeps_the_refreshed_session_for_the_next_start_and_the_copy_current() {
        let document = json!({
            "dmp": {
                "project": [{ "title": "Soil samples" }],
                "modified": "2026-11-07T10:00:00.4Z",
            },
            "id": "3",
        });
        let damap = fake_damap(vec![
            Download::Gives("first", document.clone()),
            Download::Gives("second", document.clone()),
        ]);
        let (_root, project) = folder(&damap, ID);

        // Each its own value, as a run that started again has.
        let during_a_run = DamapDmp::new(project.clone(), damap.url.clone(), ID);
        let dmp = during_a_run.fetch().await.unwrap();
        let next_start = DamapDmp::new(project.clone(), damap.url.clone(), ID);
        next_start.download(Login::SavedOnly(&Quiet)).await.unwrap();

        let text = serde_json::to_string_pretty(&document).unwrap();
        assert_eq!(
            dmp,
            Dmp {
                version: DmpVersion {
                    origin: DmpOrigin::Downloaded,
                    modified: Some("2026-11-07T10:00:00.4Z".to_string()),
                    hash: short_hash(&text),
                },
                text: text.clone(),
                status: "Comparing changes with project #3 - Soil samples.".to_string(),
                warning: None,
            }
        );
        assert_eq!(sent_tokens(damap.token_requests), ["saved", "first"]);
        assert_eq!(
            project.credentials().unwrap().damap.unwrap().refresh_token,
            "second"
        );
        assert_eq!(
            project.saved_dmp(&damap.url, ID).unwrap(),
            Some(rda_dmp(document))
        );
    }

    #[tokio::test]
    async fn saves_no_copy_of_a_dmp_that_is_no_longer_the_chosen_one() {
        let damap = fake_damap(vec![Download::Gives(
            "first",
            json!({ "dmp": { "project": [], "title": "Another plan" }, "id": "3" }),
        )]);
        let (_root, project) = folder(&damap, ID + 1);

        let dmp = DamapDmp::new(project.clone(), damap.url.clone(), ID)
            .fetch()
            .await
            .unwrap();

        assert_eq!(
            (dmp.status.as_str(), dmp.warning),
            ("Comparing changes with project #3 - Another plan.", None)
        );
        assert_eq!(project.saved_dmp(&damap.url, ID).unwrap(), None);
    }

    #[tokio::test]
    async fn warns_when_it_downloaded_a_dmp_but_cannot_save_its_copy() {
        // How DAMAP exports a DMP that has neither a title nor a project.
        let damap = fake_damap(vec![Download::Gives(
            "first",
            json!({ "dmp": { "title": "Untitled DMP" }, "id": "3" }),
        )]);
        let (root, project) = folder(&damap, ID);
        // A folder under the name of the copy, which no rename can replace.
        fs::create_dir(root.path().join(".fair-witness/madmp.json")).unwrap();

        let dmp = DamapDmp::new(project, damap.url.clone(), ID)
            .fetch()
            .await
            .unwrap();

        let warning = dmp.warning.unwrap();
        assert!(
            warning.starts_with("Warning: could not save a copy of the DMP: could not write"),
            "{warning}"
        );
        assert_eq!(
            dmp.status,
            "Comparing changes with project #3 - (untitled)."
        );
    }

    #[tokio::test]
    async fn says_why_it_cannot_download_without_asking_anyone() {
        let expired = answer(
            "400 Bad Request",
            json!({ "error": "invalid_grant", "error_description": "Token is not active" }),
        );
        let damap = fake_damap(vec![Download::Refused(expired), Download::Down]);
        let (_root, project) = folder(&damap, ID);
        let source = DamapDmp::new(project.clone(), damap.url.clone(), ID);

        let expired = source.fetch().await.unwrap_err();
        let down = source.fetch().await.unwrap_err();

        assert_eq!(
            format!("{expired:#}"),
            format!(
                "the DAMAP login has expired; log in again with `fair-witness setup`: session \
                 could not be refreshed: {} answered 400 Bad Request: Token is not active \
                 (invalid_grant)",
                damap.token_endpoint
            )
        );
        assert_eq!(sent_tokens(damap.token_requests), ["saved"]);
        assert_eq!(
            project.credentials().unwrap().damap.unwrap().refresh_token,
            "saved"
        );
        assert!(
            format!("{down:#}").starts_with(&format!("could not reach {}", damap.url)),
            "{down:#}"
        );
    }

    #[tokio::test]
    async fn says_when_damap_answers_with_something_other_than_an_rda_dmp() {
        // The plan as DAMAP's old maDMP export gave it, without the `dmp` around it.
        let damap = fake_damap(vec![Download::Gives(
            "first",
            json!({ "project": [{ "title": "Soil samples" }] }),
        )]);
        let (_root, project) = folder(&damap, ID);

        let error = DamapDmp::new(project.clone(), damap.url.clone(), ID)
            .fetch()
            .await
            .unwrap_err();

        assert_eq!(
            format!("{error:#}"),
            "DAMAP did not answer with DMP #3 as RDA JSON: the JSON has no `dmp` object, where the \
             RDA DMP Common Standard puts the plan"
        );
        assert_eq!(project.saved_dmp(&damap.url, ID).unwrap(), None);
    }

    #[test]
    fn reads_the_time_a_plan_changed_from_inside_dmp() {
        let modified = |document: Value| {
            Dmp::from_rda(&rda_dmp(document), DmpOrigin::File, String::new())
                .version
                .modified
        };
        let time = "2026-11-07T10:00:00Z";

        assert_eq!(
            [
                modified(json!({ "dmp": { "modified": time }, "id": "3" })),
                modified(json!({ "dmp": { "created": time } })),
                modified(json!({ "dmp": {}, "modified": time })),
            ],
            [Some(time.to_string()), None, None]
        );
    }

    #[test]
    fn gives_the_hash_of_the_text_as_sha256sum_does() {
        let dmp = Dmp::from_rda(
            &rda_dmp(json!({ "dmp": {} })),
            DmpOrigin::File,
            String::new(),
        );

        // `printf '{\n  "dmp": {}\n}' | sha256sum`
        assert_eq!(
            (dmp.text.as_str(), dmp.version.hash.as_str()),
            ("{\n  \"dmp\": {}\n}", "ec89159f21fc")
        );
    }

    #[tokio::test]
    async fn reads_its_file_again_each_time_and_says_what_is_wrong_with_it() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("dmp.json");
        let source = FileDmp::new(root.path(), Path::new("dmp.json"));

        fs::write(&file, r#"{"dmp": {"title": "one"}}"#).unwrap();
        let first = source.fetch().await.unwrap();
        fs::write(&file, r#"{"dmp": {"title": "two"}}"#).unwrap();
        let second = source.fetch().await.unwrap();
        fs::write(&file, r#"{"dmp": {"tit"#).unwrap();
        let half_saved = source.fetch().await.unwrap_err();
        fs::write(&file, r#"{"title": "unwrapped"}"#).unwrap();
        let unwrapped = source.fetch().await.unwrap_err();
        fs::remove_file(&file).unwrap();
        let gone = source.fetch().await.unwrap_err();

        assert!(first.text.contains("one") && second.text.contains("two"));
        assert_ne!(first.version.hash, second.version.hash);
        assert_eq!(first.status, "Comparing changes with the DMP in dmp.json.");
        assert!(
            format!("{half_saved:#}").starts_with("dmp.json is not an RDA DMP JSON file: "),
            "{half_saved:#}"
        );
        assert_eq!(
            format!("{unwrapped:#}"),
            "dmp.json is not an RDA DMP JSON file: the JSON has no `dmp` object, where the RDA \
             DMP Common Standard puts the plan"
        );
        assert!(
            format!("{gone:#}").starts_with("could not read dmp.json: "),
            "{gone:#}"
        );
    }
}
