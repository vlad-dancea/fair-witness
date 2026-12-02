use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use fair_witness_core::damap::Login;
use fair_witness_core::dmp::{DamapDmp, Dmp, DmpSource, FileDmp};
use fair_witness_core::model::{Effort, ModelChoice};
use fair_witness_core::net::{InTheClear, WebUrl, api_key_unencrypted};
use fair_witness_core::project::{AiConfig, Config, NOT_SET_UP, Project};
use fair_witness_core::review::{Api, ChoiceCheck, ModelReviewer};
use fair_witness_core::session::{RETRY_WAITS, Record, Session};
use fair_witness_core::state::StateKeeper;
use fair_witness_core::watcher::DEBOUNCE;
use tokio::sync::mpsc::UnboundedReceiver;

use super::Failure;
use crate::headless::{self, ErrorOutput};
use crate::model_settings::ModelSettings;
use crate::prompts::TerminalPrompts;
use crate::{diagnostics, tui};

#[derive(clap::Args)]
pub(super) struct Args {
    #[arg(
        long,
        conflicts_with = "dmp_file",
        help = "Check changes against the DMP with this id instead of the one chosen in `setup`"
    )]
    dmp: Option<i64>,
    #[arg(
        long,
        value_name = "PATH",
        help = "Check changes against the maDMP JSON in this file, without DAMAP"
    )]
    dmp_file: Option<PathBuf>,
    #[arg(
        long,
        value_name = "DIR",
        help = "Run as if started in this folder instead of the current one"
    )]
    project: Option<PathBuf>,
    #[arg(
        long,
        help = "Print each event as a line of JSON instead of drawing the screen, until stdin closes"
    )]
    headless: bool,
    #[arg(
        long,
        env = "FAIR_WITNESS_AI_URL",
        help = "Base URL of an OpenAI-compatible API, instead of the one chosen in `setup`"
    )]
    ai_url: Option<String>,
    // So that a key exported for one API never goes to the API a folder was set up with.
    #[arg(
        long,
        env = "FAIR_WITNESS_API_KEY",
        hide_env_values = true,
        requires = "ai_url",
        help = "API key for the API at --ai-url, if it needs one"
    )]
    api_key: Option<String>,
    #[arg(
        long,
        env = "FAIR_WITNESS_MODEL",
        help = "The model to use, instead of the one chosen in `setup`"
    )]
    model: Option<String>,
    #[arg(
        long,
        env = "FAIR_WITNESS_EFFORT",
        help = "How much the model reasons, by a name it takes such as low or xhigh, instead of \
                the saved effort. `default` sends no effort, so the model uses its own, and \
                `none` asks for no reasoning, which some models ignore"
    )]
    effort: Option<Effort>,
    #[arg(
        long,
        env = "FAIR_WITNESS_DEBOUNCE_MS",
        value_name = "MS",
        default_value_t = DEBOUNCE.as_millis() as u64,
        help = "How long the folder has to be quiet before its changes count as one set, in \
                milliseconds"
    )]
    debounce_ms: u64,
    #[arg(
        long,
        hide = true,
        help = "Do not check the model and effort before watching, for a caller that checked them \
                already, such as the scenario runner"
    )]
    skip_model_check: bool,
    #[arg(
        long,
        hide = true,
        value_name = "MS",
        help = "Wait this long before each further attempt at a failed change set, instead of 1, 2, \
                5, 15 and 15 minutes, for a caller that cannot wait, such as the scenario runner"
    )]
    retry_wait_ms: Option<u64>,
}

/// What `run` watches with, once it has everything it needs.
pub(crate) struct Start {
    pub project: Project,
    pub records: UnboundedReceiver<Record>,
    pub reviewing: Option<Reviewing>,
    pub status: Vec<String>,
    /// What the folder looked like, in a folder that is set up.
    pub state: Option<Arc<StateKeeper>>,
}

/// The DMP and the model of a run that checks changes, which a run has both of or neither.
pub(crate) struct Reviewing {
    /// The DMP as the session started with it, which the session's events then take over from.
    pub dmp: Dmp,
    pub settings: ModelSettings,
}

enum Source {
    File(PathBuf),
    Damap { id: i64, frontend_url: String },
}

struct Ai {
    config: AiConfig,
    api: Api,
    /// Why the saved API key is not sent, when it is for another API than the saved one.
    key_not_sent: Option<String>,
}

/// What a run that checks changes has once the API takes the model and the DMP is in hand.
struct Checking {
    reviewing: Reviewing,
    dmp_source: Arc<dyn DmpSource>,
    /// Why the API could not say whether it takes the model, if it could not.
    unchecked: Option<String>,
}

pub(super) async fn run(here: &Path, args: Args) -> Result<(), Failure> {
    if !args.headless {
        let start = start(here, args).await.map_err(Failure::NotStarted)?;
        let state = start.state.clone();
        let shown = tui::show(start).await;
        save_state(state.as_deref());
        return shown.map_err(Failure::Failed);
    }
    // Listening before startup, which can wait on DAMAP for a while, lets a script stop it then.
    let stopped = headless::stop_requested().map_err(Failure::NotStarted)?;
    tokio::pin!(stopped);
    let start = tokio::select! {
        start = start(here, args) => start.map_err(Failure::NotStarted)?,
        () = &mut stopped => return Ok(()),
    };
    let state = start.state.clone();
    let printed = headless::print(start, stopped).await;
    save_state(state.as_deref());
    printed.map_err(Failure::Failed)
}

async fn start(here: &Path, args: Args) -> Result<Start> {
    let project = find_project(here, args.project.as_deref())?;
    let config = project.config()?;
    if config.is_none() && args.dmp_file.is_none() {
        bail!(NOT_SET_UP);
    }
    let ai = ai(&project, config.as_ref(), &args)?;

    // A folder that never ran `setup` gets neither a log nor a saved state, since `run` writes
    // nothing into it.
    let kept = config.is_some().then(|| keep(&project)).transpose()?;
    tracing::info!("watching {}", project.root().display());

    let dmp_given = args.dmp_file.is_some() || args.dmp.is_some();
    let checking = match (dmp_source(&args, config.as_ref()), &ai) {
        (Some(source), Some(ai)) => Some(checking(here, &project, source, ai, &args).await?),
        (Some(_), None) if dmp_given => bail!(
            "no AI model to check with; choose one with `fair-witness setup`, \
             or pass --ai-url and --model"
        ),
        _ => None,
    };
    let status = status(ai.as_ref(), checking.as_ref());

    let mut session =
        Session::new(project.clone()).debounce(Duration::from_millis(args.debounce_ms));
    if let Some(wait) = args.retry_wait_ms {
        session = session.retry_waits(vec![Duration::from_millis(wait); RETRY_WAITS.len()]);
    }
    if let Some((events, state)) = &kept {
        session = session
            .logging_to(events.clone())
            .keeping_state(state.clone());
    }
    if let Some(checking) = &checking {
        let reviewer = &checking.reviewing.settings.reviewer;
        session = session
            .reviewing(checking.reviewing.dmp.clone(), reviewer.clone())
            .following(checking.dmp_source.clone())
            .trying_again_on(reviewer.choice_changed());
    }
    let records = session.start()?;
    Ok(Start {
        project,
        records,
        reviewing: checking.map(|checking| checking.reviewing),
        status,
        state: kept.map(|(_, state)| state),
    })
}

fn find_project(here: &Path, dir: Option<&Path>) -> Result<Project> {
    let dir = match dir {
        // Resolved, so that `..` leads where the shell would and not to the current project.
        Some(dir) => here
            .join(dir)
            .canonicalize()
            .with_context(|| format!("could not find {}", dir.display()))?,
        None => here.to_path_buf(),
    };
    if !dir.is_dir() {
        bail!("{} is not a folder", dir.display());
    }
    Ok(Project::find(&dir).unwrap_or_else(|| Project::new(dir)))
}

/// Opens the log of events and the saved state of a folder that is set up.
fn keep(project: &Project) -> Result<(PathBuf, Arc<StateKeeper>)> {
    let log = project.run_log()?;
    diagnostics::write_to(&log.diagnostics)?;
    Ok((log.events, Arc::new(StateKeeper::new(project.clone()))))
}

/// Where the DMP comes from, or `None` when none is chosen.
fn dmp_source(args: &Args, config: Option<&Config>) -> Option<Source> {
    if let Some(file) = &args.dmp_file {
        return Some(Source::File(file.clone()));
    }
    let damap = &config?.damap;
    Some(Source::Damap {
        id: args.dmp.or(damap.dmp_id)?,
        frontend_url: damap.frontend_url.clone(),
    })
}

/// Checks that the API takes the model and gets the DMP, which a run that checks changes needs.
async fn checking(
    here: &Path,
    project: &Project,
    source: Source,
    ai: &Ai,
    args: &Args,
) -> Result<Checking> {
    let reviewer = Arc::new(ModelReviewer::new(&ai.api, ai.config.choice.clone())?);
    // Before the DMP, so that a refusal comes before any DAMAP login.
    let unchecked = if args.skip_model_check {
        None
    } else {
        check_model(&reviewer, &ai.config.url).await.map_err(|e| {
            // Why the saved API key is not sent, if it is not, is why an API that needs one
            // refuses.
            let why = ai.key_not_sent.as_ref().map(|line| format!("\n{line}"));
            anyhow!("{e:#}{}", why.unwrap_or_default())
        })?
    };
    let (dmp, dmp_source): (Dmp, Arc<dyn DmpSource>) = match source {
        Source::File(file) => {
            let file = FileDmp::new(here, &file);
            (file.read()?, Arc::new(file))
        }
        Source::Damap { id, frontend_url } => {
            let damap = DamapDmp::new(project.clone(), frontend_url, id);
            (
                first_download(&damap, args.headless).await?,
                Arc::new(damap),
            )
        }
    };
    tracing::info!("{}", dmp.status);
    let settings = ModelSettings {
        project: project.clone(),
        reviewer,
        api: ai.api.clone(),
    };
    Ok(Checking {
        reviewing: Reviewing { dmp, settings },
        dmp_source,
        unchecked,
    })
}

/// The lines the header says besides the DMP's status: why the saved API key is not sent, why the
/// model could not be checked, or why changes are not checked.
fn status(ai: Option<&Ai>, checking: Option<&Checking>) -> Vec<String> {
    let key_not_sent = ai.into_iter().filter_map(|ai| ai.key_not_sent.clone());
    match (ai, checking) {
        // The screen draws each header line as one, and these errors can span several.
        (_, Some(checking)) => key_not_sent
            .chain(
                checking
                    .unchecked
                    .iter()
                    .flat_map(|warning| warning.lines())
                    .map(str::to_string),
            )
            .collect(),
        (Some(_), None) => key_not_sent
            .chain([
                "No DMP chosen, so changes are not checked; choose one with `fair-witness setup`."
                    .to_string(),
            ])
            .collect(),
        (None, None) => vec!["Changes are not checked.".to_string()],
    }
}

/// Asks the API once whether it takes the model and effort, so that a choice it refuses stops
/// `run` at once instead of failing every review. When the check cannot tell, `run` still starts,
/// with the warning it gives back.
async fn check_model(reviewer: &ModelReviewer, url: &str) -> Result<Option<String>> {
    let choice = reviewer.choice();
    let described = choice.to_string();
    match reviewer.try_choice(&choice).await {
        ChoiceCheck::Accepted => Ok(None),
        ChoiceCheck::Refused(message) => bail!(
            "{url} refuses {described}: {message}\nPass another model with --model or another \
             effort with --effort, or choose a model with `fair-witness setup`"
        ),
        ChoiceCheck::Unknown(why) => {
            let warning = format!(
                "Warning: could not check {described}, so the reviews will show whether the API \
                 takes it: {why}"
            );
            tracing::warn!("{warning}");
            Ok(Some(warning))
        }
    }
}

/// The model to check with and its API key, from the flags and what `setup` saved.
fn ai(project: &Project, config: Option<&Config>, args: &Args) -> Result<Option<Ai>> {
    let saved = config.and_then(|config| config.ai.as_ref());
    let url = match &args.ai_url {
        Some(url) => WebUrl::parse(url)?,
        None => match saved {
            Some(ai) => WebUrl::parse(&ai.url)?,
            None if args.model.is_some() => bail!("--model needs --ai-url too"),
            None => return Ok(None),
        },
    };
    // Only the API from `setup` gets its saved model and effort.
    let saved_choice = saved.and_then(|ai| ai.for_api(url.as_str()));
    let model = match (&args.model, saved_choice) {
        (Some(model), _) => model.clone(),
        (None, Some(saved)) => saved.model.clone(),
        (None, None) => bail!("no model chosen for {url}; pass --model"),
    };
    let effort = match &args.effort {
        Some(effort) => effort.clone(),
        None => saved_choice
            .filter(|saved| saved.model == model)
            .map(|saved| saved.effort.clone())
            .unwrap_or_default(),
    };
    let mut key_not_sent = None;
    let api_key = match (&args.api_key, project.credentials()?.ai) {
        (Some(key), _) => Some(key.clone()),
        (None, Some(saved)) => match saved.for_api(&url) {
            Some(key) => Some(key.to_string()),
            // As after an edit of config.toml, or a `setup` that saved the key but not the API
            // it is for.
            None if saved_choice.is_some() => {
                key_not_sent = Some(format!(
                    "The saved API key is for {}, so none is sent to {url}. To save one for \
                     {url}, run `fair-witness setup`.",
                    saved.url
                ));
                None
            }
            None => None,
        },
        (None, None) => None,
    };
    let api = match (api_key, url.for_secrets()) {
        (None, _) => Api::without_key(url.clone()),
        (Some(key), Ok(secret_url)) => Api::with_key(secret_url, key),
        (Some(_), Err(InTheClear)) => {
            let without_key = match args.api_key {
                Some(_) => "or leave out --api-key if it needs none",
                None => "or run `fair-witness setup` again to use it without the saved key",
            };
            bail!("{}, {without_key}", api_key_unencrypted(url.as_str()));
        }
    };
    let choice = ModelChoice { model, effort };
    Ok(Some(Ai {
        config: AiConfig {
            url: url.to_string(),
            choice,
        },
        api,
        key_not_sent,
    }))
}

/// Downloads the DMP before anything else happens, the only time a person can log in, with the
/// copy saved before standing in for it, with a warning, when DAMAP cannot be reached.
async fn first_download(damap: &DamapDmp, headless: bool) -> Result<Dmp> {
    let login = if headless {
        Login::SavedOnly(&ErrorOutput)
    } else {
        Login::Ask(&TerminalPrompts)
    };
    let why = match damap.download(login).await {
        Ok(dmp) => return Ok(dmp),
        Err(why) => why,
    };
    let Some(dmp) = damap.saved_copy(&why)? else {
        return Err(why);
    };
    if let Some(warning) = &dmp.warning {
        tracing::warn!("{warning}");
    }
    Ok(dmp)
}

/// Saves what the folder looks like as `run` stops, here and not in a task of the session, since
/// nothing waits for those tasks then. A state that could not be saved only reports a change again.
fn save_state(state: Option<&StateKeeper>) {
    if let Some(Err(e)) = state.map(StateKeeper::save) {
        let warning = format!(
            "Warning: could not save what the folder looks like, so the next start may report \
             changes again: {e:#}"
        );
        tracing::warn!("{warning}");
        eprintln!("{warning}");
    }
}

#[cfg(test)]
mod tests {
    use fair_witness_core::project::{ApiKey, Credentials, DamapConfig};

    use super::*;

    fn args(model: Option<&str>, effort: Option<&str>) -> Args {
        Args {
            dmp: None,
            dmp_file: None,
            project: None,
            headless: true,
            ai_url: None,
            api_key: None,
            model: model.map(str::to_string),
            effort: effort.map(|name| name.parse().unwrap()),
            debounce_ms: DEBOUNCE.as_millis() as u64,
            skip_model_check: false,
            retry_wait_ms: None,
        }
    }

    #[test]
    fn takes_the_effort_from_the_flag_before_the_saved_one() {
        let dir = tempfile::tempdir().unwrap();
        let project = Project::new(dir.path().to_path_buf());
        let config = Config {
            damap: DamapConfig {
                frontend_url: "https://damap.example.org".to_string(),
                dmp_id: None,
            },
            ai: Some(AiConfig {
                url: "https://api.example.org/v1".to_string(),
                choice: ModelChoice {
                    model: "small".to_string(),
                    effort: "low".parse().unwrap(),
                },
            }),
        };
        let effort = |args: Args| {
            let ai = ai(&project, Some(&config), &args).unwrap().unwrap();
            ai.config.choice.effort.name().to_string()
        };

        assert_eq!(
            [
                effort(args(None, None)),
                // The saved effort belongs to the saved model.
                effort(args(Some("large"), None)),
                effort(args(None, Some("high"))),
                effort(args(None, Some("default"))),
                effort(args(Some("large"), Some("none"))),
            ],
            ["low", "default", "high", "default", "none"]
        );
    }

    #[test]
    fn finds_the_settings_saved_for_the_url_however_it_is_typed() {
        let dir = tempfile::tempdir().unwrap();
        let project = Project::new(dir.path().to_path_buf());
        project
            .save_credentials(&Credentials {
                damap: None,
                ai: Some(ApiKey {
                    url: WebUrl::parse("https://api.example.org/v1").unwrap(),
                    key: "sk-saved".to_string(),
                }),
            })
            .unwrap();
        let found = |saved: &str, given: &str| {
            let config = Config {
                damap: DamapConfig {
                    frontend_url: "https://damap.example.org".to_string(),
                    dmp_id: None,
                },
                ai: Some(AiConfig {
                    url: saved.to_string(),
                    choice: ModelChoice {
                        model: "small".to_string(),
                        effort: "low".parse().unwrap(),
                    },
                }),
            };
            let args = Args {
                ai_url: Some(given.to_string()),
                ..args(None, None)
            };
            let ai = ai(&project, Some(&config), &args).unwrap().unwrap();
            (
                ai.config.url,
                ai.config.choice.model,
                ai.config.choice.effort.name().to_string(),
                ai.api.key().map(str::to_string),
            )
        };
        let saved = (
            "https://api.example.org/v1".to_string(),
            "small".to_string(),
            "low".to_string(),
            Some("sk-saved".to_string()),
        );

        assert_eq!(
            [
                found("https://api.example.org/v1", "https://api.example.org/v1/"),
                // As an earlier `setup` saved it when typed with a trailing `/`.
                found("https://api.example.org/v1/", "API.example.org/v1"),
            ],
            [saved.clone(), saved]
        );
    }
}
