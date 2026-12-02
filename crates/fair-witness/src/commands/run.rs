use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use fair_witness_core::damap::Login;
use fair_witness_core::dmp::{DamapDmp, Dmp, DmpSource, FileDmp};
use fair_witness_core::project::{Config, NOT_SET_UP, Project};
use fair_witness_core::review::ModelReviewer;
use fair_witness_core::session::{Record, Session};
use fair_witness_core::state::StateKeeper;
use fair_witness_core::watcher::DEBOUNCE;
use tokio::sync::mpsc::UnboundedReceiver;

use super::Failure;
use super::ai::{Ai, AiArgs, ai, check_model};
use crate::headless::{self, Closing, ErrorOutput};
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
    #[command(flatten)]
    ai: AiArgs,
    #[arg(
        long,
        env = "FAIR_WITNESS_DEBOUNCE_MS",
        value_name = "MS",
        default_value_t = DEBOUNCE.as_millis() as u64,
        help = "How long the folder has to be quiet before its changes count as one set, in \
                milliseconds"
    )]
    debounce_ms: u64,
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
    let Start {
        project,
        records,
        reviewing,
        status,
        ..
    } = start;
    let printed = headless::print(
        &format!("Watching {}", project.root().display()),
        reviewing.as_ref().map(|reviewing| &reviewing.dmp),
        &status,
        records,
        stopped,
        Closing::Unexpected,
    )
    .await;
    save_state(state.as_deref());
    printed.map_err(Failure::Failed)
}

async fn start(here: &Path, args: Args) -> Result<Start> {
    let project = find_project(here, args.project.as_deref())?;
    let config = project.config()?;
    if config.is_none() && args.dmp_file.is_none() {
        bail!(NOT_SET_UP);
    }
    let ai = ai(Some(&project), config.as_ref(), &args.ai)?;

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
    if let Some(waits) = args.ai.retry_waits() {
        session = session.retry_waits(waits);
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
    let unchecked = if args.ai.skip_model_check {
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
