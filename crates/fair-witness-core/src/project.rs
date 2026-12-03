use std::fs::{self, File};
use std::io::{self, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use jiff::Timestamp;
use serde::{Deserialize, Serialize, de::DeserializeOwned};

use crate::model::ModelChoice;
use crate::net::{WebUrl, same_url};
use crate::state::FolderState;

pub const DIR_NAME: &str = ".fair-witness";
pub const NOT_SET_UP: &str = "this folder is not set up yet; run `fair-witness setup` first";
pub const IGNORE_FILE: &str = "ignore";
const CONFIG_FILE: &str = "config.toml";
const CREDENTIALS_FILE: &str = "credentials.toml";
const MADMP_FILE: &str = "madmp.json";
const STATE_FILE: &str = "state.json";
/// Ends the name of a file being written, which is renamed over the file it replaces. The
/// ownCloud and Nextcloud clients skip these by default, so a client told to skip
/// `credentials.toml` never uploads half of it either.
const PARTIAL_SUFFIX: &str = ".part";
/// Where earlier versions wrote `madmp.json` first. A crash could leave it behind, with the
/// contributors' e-mail addresses, so it stays out of git.
const OLD_MADMP_PARTIAL_FILE: &str = "madmp.json.partial";
const LOG_DIR: &str = "log";
/// Where `fair-witness record` writes, which holds file names, so it stays out of git.
pub(crate) const RECORDING_DIR: &str = "recording";
const IGNORE_TEMPLATE: &str = "\
# Ignore paths with .gitignore syntax, relative to the project folder.
# Use ! to check a path again, including paths fair-witness skips on its own.
# .fair-witness/ and .git are always skipped, and no ! line changes that.
# `fair-witness run` reads this file at startup. Restart it after edits.
# See \"What is ignored\" for what is skipped already:
# https://github.com/vlad-dancea/fair-witness/blob/main/docs/configuration.md#what-is-ignored
#
# Examples (remove the leading \"# \" to use):
# build/
# scratch/
# *.log
";

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Config {
    pub damap: DamapConfig,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ai: Option<AiConfig>,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DamapConfig {
    pub frontend_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dmp_id: Option<i64>,
}

/// The model `setup` chose, with the API it is for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiConfig {
    pub url: String,
    #[serde(flatten)]
    pub choice: ModelChoice,
}

impl AiConfig {
    /// The model chosen for the API at `url`, if these settings are for that API. The same name
    /// on another API can be another model, or one that refuses the effort.
    pub fn for_api(&self, url: &str) -> Option<&ModelChoice> {
        same_url(&self.url, url).then_some(&self.choice)
    }
}

/// Where a run of `fair-witness run` writes its log, in `.fair-witness/log/`.
#[derive(Debug)]
pub struct RunLog {
    /// Every event of the run, as a line of JSON.
    pub events: PathBuf,
    /// What went wrong or happened outside the reviews, such as requests to DAMAP.
    pub diagnostics: PathBuf,
}

/// The secrets in `credentials.toml`, each with the server it was saved for, so that an edit to
/// `config.toml` cannot send one to another server.
#[derive(Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Credentials {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub damap: Option<DamapLogin>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ai: Option<ApiKey>,
}

/// A DAMAP session, with the DAMAP and the login server it was issued by.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DamapLogin {
    pub url: String,
    /// The issuer DAMAP named, or `None` for a login saved before it was recorded, which goes to
    /// the issuer DAMAP names then.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub login_server: Option<String>,
    pub refresh_token: String,
}

impl DamapLogin {
    /// The refresh token, unless the DAMAP at `url` or its login server `login_server` is
    /// another one than it was issued by.
    pub(crate) fn refresh_token_for(&self, url: &str, login_server: &str) -> Result<&str> {
        if !same_url(&self.url, url) {
            bail!("the saved DAMAP login is for {}, not {url}", self.url);
        }
        if let Some(saved) = &self.login_server
            && !same_url(saved, login_server)
        {
            bail!(
                "the saved DAMAP login is from the login server at {saved}, but {url} now logs \
                 in at {login_server}"
            );
        }
        Ok(&self.refresh_token)
    }
}

/// An API key, with the API it is for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApiKey {
    pub url: WebUrl,
    #[serde(rename = "api_key")]
    pub key: String,
}

impl ApiKey {
    /// The key, if it is for the API at `url`.
    pub fn for_api(&self, url: &WebUrl) -> Option<&str> {
        (self.url == *url).then_some(&self.key)
    }
}

/// `credentials.toml` as it is read, also as earlier versions wrote it.
#[derive(Deserialize)]
struct SavedCredentials {
    #[serde(default)]
    damap: Option<DamapLogin>,
    #[serde(default)]
    ai: Option<ApiKey>,
    #[serde(default, rename = "refresh_token")]
    legacy_refresh_token: Option<String>,
    #[serde(default, rename = "api_key")]
    legacy_api_key: Option<String>,
}

fn migrate_legacy_secrets(saved: SavedCredentials, config: Option<Config>) -> Credentials {
    let mut credentials = Credentials {
        damap: saved.damap,
        ai: saved.ai,
    };
    if let (None, Some(refresh_token), Some(config)) =
        (&credentials.damap, saved.legacy_refresh_token, &config)
    {
        credentials.damap = Some(DamapLogin {
            url: config.damap.frontend_url.clone(),
            login_server: None,
            refresh_token,
        });
    }
    let api = config
        .and_then(|config| config.ai)
        .and_then(|ai| WebUrl::parse(&ai.url).ok());
    if let (None, Some(key), Some(url)) = (&credentials.ai, saved.legacy_api_key, api) {
        credentials.ai = Some(ApiKey { url, key });
    }
    credentials
}

/// A copy of a DMP with the DAMAP it came from.
#[derive(Serialize, Deserialize)]
struct SavedDmp {
    damap_url: String,
    dmp_id: i64,
    /// DAMAP's RDA export of the DMP. Older copies hold `madmp`, the plan without the `dmp`
    /// around it, in its place.
    rda: serde_json::Value,
}

/// A project folder: the one that holds `.fair-witness/`.
#[derive(Debug, Clone)]
pub struct Project {
    root: PathBuf,
}

impl Project {
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    /// The nearest folder from `dir` upwards that holds `.fair-witness/`.
    pub fn find(dir: &Path) -> Option<Self> {
        dir.ancestors()
            .find(|candidate| candidate.join(DIR_NAME).is_dir())
            .map(|root| Self::new(root.to_path_buf()))
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn create(&self) -> Result<()> {
        let dir = self.dir();
        fs::create_dir_all(&dir).with_context(|| format!("could not create {}", dir.display()))?;
        write_gitignore(&dir)?;
        write_ignore(&dir)
    }

    pub fn config(&self) -> Result<Option<Config>> {
        read_toml(&self.dir().join(CONFIG_FILE))
    }

    pub fn save_config(&self, config: &Config) -> Result<()> {
        write_toml(&self.ensure_dir()?, CONFIG_FILE, config, false)
    }

    /// Saves `choice` as the model for the API at `url`, which has to be the API `setup` chose.
    pub fn save_model_choice(&self, url: &str, choice: &ModelChoice) -> Result<()> {
        let mut config = self
            .config()?
            .context("this folder is not set up any more")?;
        let ai = config
            .ai
            .as_mut()
            .context("no AI model is set up any more")?;
        // A model of another API, such as one given with --ai-url, would be saved under the API
        // from `setup`.
        if ai.for_api(url).is_none() {
            bail!("{url} is not the API chosen in `fair-witness setup`");
        }
        ai.choice = choice.clone();
        self.save_config(&config)
    }

    pub fn credentials(&self) -> Result<Credentials> {
        let Some(saved) = read_toml::<SavedCredentials>(&self.dir().join(CREDENTIALS_FILE))? else {
            return Ok(Credentials::default());
        };
        if saved.legacy_refresh_token.is_none() && saved.legacy_api_key.is_none() {
            return Ok(Credentials {
                damap: saved.damap,
                ai: saved.ai,
            });
        }
        let credentials = migrate_legacy_secrets(saved, self.config()?);
        self.save_credentials(&credentials)?;
        Ok(credentials)
    }

    pub fn save_credentials(&self, credentials: &Credentials) -> Result<()> {
        let dir = self.ensure_dir()?;
        // Folders set up by earlier versions have a .gitignore that misses the file the
        // credentials are written to first.
        write_gitignore(&dir)?;
        write_toml(&dir, CREDENTIALS_FILE, credentials, true)
    }

    /// The copy of DMP `dmp_id` from the DAMAP at `damap_url` that an earlier `run` saved, if
    /// the copy there is of that DMP.
    pub fn saved_dmp(&self, damap_url: &str, dmp_id: i64) -> Result<Option<serde_json::Value>> {
        let path = self.dir().join(MADMP_FILE);
        let text = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e).with_context(|| format!("could not read {}", path.display())),
        };
        // Copies saved before they said where they came from, or before the RDA export, do not
        // parse, and are not used. The next download writes over them.
        match serde_json::from_str::<SavedDmp>(&text) {
            Ok(saved) if saved.damap_url == damap_url && saved.dmp_id == dmp_id => {
                Ok(Some(saved.rda))
            }
            _ => Ok(None),
        }
    }

    pub fn save_dmp(&self, damap_url: &str, dmp_id: i64, rda: &serde_json::Value) -> Result<()> {
        let dir = self.ensure_dir()?;
        write_gitignore(&dir)?;
        let saved = SavedDmp {
            damap_url: damap_url.to_string(),
            dmp_id,
            rda: rda.clone(),
        };
        let text = serde_json::to_string_pretty(&saved)
            .with_context(|| format!("could not write {}", dir.join(MADMP_FILE).display()))?;
        // The DMP names its contributors with their e-mail addresses.
        write_file(&dir, MADMP_FILE, text.as_bytes(), true)
    }

    /// What the folder looked like when its changes were last decided, as an earlier `run` saved
    /// it, if one did.
    pub(crate) fn folder_state(&self) -> Result<Option<FolderState>> {
        let path = self.dir().join(STATE_FILE);
        let text = match fs::read(&path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e).with_context(|| format!("could not read {}", path.display())),
        };
        FolderState::from_json(&text)
            .map(Some)
            .with_context(|| format!("{} is not valid", path.display()))
    }

    /// Replaces the saved state of the folder with `contents`. A `.fair-witness/` that is gone stays
    /// gone, since the project folder may have moved during the run, and creating it would bring
    /// back a folder at the old place.
    pub(crate) fn save_folder_state(&self, contents: &[u8]) -> Result<()> {
        let dir = self.dir();
        write_gitignore(&dir)?;
        // File names can be personal data.
        write_file(&dir, STATE_FILE, contents, true)
    }

    /// Names the log of a run that starts now, creating its folder and its empty events file.
    pub fn run_log(&self) -> Result<RunLog> {
        self.run_log_at(Timestamp::now())
    }

    fn run_log_at(&self, started: Timestamp) -> Result<RunLog> {
        let dir = self.ensure_dir()?;
        // Folders set up before there was a log have a .gitignore that does not list it.
        write_gitignore(&dir)?;
        let dir = dir.join(LOG_DIR);
        fs::create_dir_all(&dir).with_context(|| format!("could not create {}", dir.display()))?;
        let started = started.strftime("%Y-%m-%dT%H-%M-%S%.3fZ").to_string();
        // Runs that start in the same millisecond share the time, so creating the events file
        // claims the name, and a later run counts on.
        let mut stem = started.clone();
        for count in 2.. {
            let events = dir.join(format!("{stem}-events.jsonl"));
            match private_options().create_new(true).open(&events) {
                Ok(_) => {
                    return Ok(RunLog {
                        events,
                        diagnostics: dir.join(format!("{stem}-diagnostics.log")),
                    });
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    stem = format!("{started}-{count}");
                }
                Err(e) => {
                    return Err(e)
                        .with_context(|| format!("could not create {}", events.display()));
                }
            }
        }
        unreachable!("the counter runs out only after every name is taken")
    }

    fn dir(&self) -> PathBuf {
        self.root.join(DIR_NAME)
    }

    fn ensure_dir(&self) -> Result<PathBuf> {
        if !self.dir().is_dir() {
            self.create()?;
        }
        Ok(self.dir())
    }
}

fn write_ignore(dir: &Path) -> Result<()> {
    let path = dir.join(IGNORE_FILE);
    let mut file = match fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
    {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => return Ok(()),
        Err(e) => return Err(e).with_context(|| format!("could not create {}", path.display())),
    };
    file.write_all(IGNORE_TEMPLATE.as_bytes())
        .with_context(|| format!("could not write {}", path.display()))
}

pub(crate) fn write_gitignore(dir: &Path) -> Result<()> {
    write_file(
        dir,
        ".gitignore",
        format!(
            "{CREDENTIALS_FILE}\n{MADMP_FILE}\n{STATE_FILE}\n*{PARTIAL_SUFFIX}\n\
             {OLD_MADMP_PARTIAL_FILE}\n{LOG_DIR}/\n{RECORDING_DIR}/\n"
        )
        .as_bytes(),
        false,
    )
}

fn read_toml<T: DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).with_context(|| format!("could not read {}", path.display())),
    };
    let value =
        toml::from_str(&text).with_context(|| format!("{} is not valid", path.display()))?;
    Ok(Some(value))
}

/// Creates a file at `path` that only the user can read, failing if one is there.
pub fn create_private(path: &Path) -> Result<File> {
    private_options()
        .create_new(true)
        .open(path)
        .with_context(|| format!("could not create {}", path.display()))
}

/// Opens the file at `path` to add to its end, creating it for the user alone if it is missing.
pub(crate) fn append_private(path: &Path) -> Result<File> {
    // Not in append mode, which on Windows takes away the right to cut the file shorter.
    let mut file = private_options()
        .create(true)
        .open(path)
        .with_context(|| format!("could not open {}", path.display()))?;
    file.seek(SeekFrom::End(0))
        .with_context(|| format!("could not open {}", path.display()))?;
    Ok(file)
}

/// Options to write a file that, when they create it, only the user can read.
fn private_options() -> fs::OpenOptions {
    let mut options = fs::OpenOptions::new();
    options.write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options
}

fn write_toml<T: Serialize>(dir: &Path, name: &str, value: &T, private: bool) -> Result<()> {
    let text = toml::to_string(value)
        .with_context(|| format!("could not write {}", dir.join(name).display()))?;
    write_file(dir, name, text.as_bytes(), private)
}

/// Replaces the file `name` in `dir` with `contents`, so that it holds the old contents or the
/// new ones even when writing fails or the computer stops. Afterwards a private file is readable
/// only by the user, whoever could read the one it replaced.
fn write_file(dir: &Path, name: &str, contents: &[u8], private: bool) -> Result<()> {
    replace_file(dir, name, private, |file| file.write_all(contents))
}

fn replace_file(
    dir: &Path,
    name: &str,
    private: bool,
    write: impl FnOnce(&mut File) -> io::Result<()>,
) -> Result<()> {
    let path = dir.join(name);
    let context = || format!("could not write {}", path.display());
    // The contents go to a new file that is renamed over the old one. The rename also replaces a
    // symlink instead of writing through it, and leaves the mode the new file was created with.
    let prefix = format!("{name}.");
    let mut builder = tempfile::Builder::new();
    builder.prefix(&prefix).suffix(PARTIAL_SUFFIX);
    if !private {
        // tempfile creates files for the user alone, so the umask has to decide again.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(fs::Permissions::from_mode(0o666));
        }
    }
    // Dropped before the rename, the new file is deleted.
    let mut partial = builder.tempfile_in(dir).with_context(context)?;
    write(partial.as_file_mut()).with_context(context)?;
    // Without the sync, the rename can reach the disk before the contents, and a crash leaves the
    // file empty.
    partial.as_file().sync_all().with_context(context)?;
    partial
        .persist(&path)
        .map_err(|e| e.error)
        .with_context(context)?;
    // Until the folder is synced too, a power cut can undo the rename and bring back a refresh
    // token that the login server has already replaced. The new file is in place by now, so a
    // folder that cannot be synced, as on some network drives, is not worth failing the save for.
    #[cfg(unix)]
    let _ = File::open(dir).and_then(|dir| dir.sync_all());
    Ok(())
}

#[cfg(test)]
mod tests;
