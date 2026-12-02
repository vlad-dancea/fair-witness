use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use fair_witness_core::dmp::{Dmp, FileDmp};
use fair_witness_core::history::{History, Range};
use fair_witness_core::review::ModelReviewer;
use fair_witness_core::session::{Replay, Replaying};

use super::Failure;
use super::ai::{Ai, AiArgs, ai, check_model};
use crate::headless;

#[derive(clap::Args)]
pub(super) struct Args {
    #[arg(
        value_name = "REPO",
        help = "The git repository to replay, as a path or a URL that `git clone` takes"
    )]
    repo: String,
    #[arg(
        long,
        value_name = "REV",
        help = "Replay the commits after this one, instead of from the first commit"
    )]
    from: Option<String>,
    #[arg(
        long,
        value_name = "REV",
        help = "Replay up to and including this commit, instead of up to HEAD"
    )]
    to: Option<String>,
    #[arg(
        long,
        value_name = "PATH",
        help = "Check changes against the maDMP JSON in this file, which needs a model too"
    )]
    dmp_file: Option<PathBuf>,
    #[command(flatten)]
    ai: AiArgs,
}

/// What `replay` prints, once the history is cloned and the model and the DMP are in hand.
struct Start {
    heading: String,
    replaying: Replaying,
    dmp: Option<Dmp>,
    status: Vec<String>,
}

pub(super) async fn run(here: &Path, args: Args) -> Result<(), Failure> {
    // Listening before startup, which can wait on a large clone, lets a script stop it then. Only
    // signals stop a replay, since a script may run it with stdin closed.
    let stopped = headless::signalled().map_err(Failure::NotStarted)?;
    tokio::pin!(stopped);
    let checking = tokio::select! {
        checking = checking(here, &args) => checking.map_err(Failure::NotStarted)?,
        () = &mut stopped => return Ok(()),
    };
    let range = Range {
        from: args.from,
        to: args.to,
    };
    let mut opening = tokio::task::spawn_blocking({
        let source = args.repo.clone();
        move || History::open(&source, &range)
    });
    let history = tokio::select! {
        history = &mut opening => history,
        () = &mut stopped => {
            // Git goes on cloning on its thread, and only once it is done is its folder removed.
            let _ = opening.await;
            return Ok(());
        }
    };
    let history = history
        .context("cloning the repository failed")
        .and_then(|history| history)
        .map_err(Failure::NotStarted)?;
    let start = start(history, &args.repo, checking, &args.ai).map_err(Failure::NotStarted)?;
    let Start {
        heading,
        replaying,
        dmp,
        status,
    } = start;
    let Replaying {
        records,
        stopped: ended,
    } = replaying;
    let printed = headless::print_replay(&heading, dmp.as_ref(), &status, records, stopped).await;
    // A checkout that is running ends first, and then the folder is removed. Exiting before would
    // leave it behind.
    let _ = ended.await;
    printed.map_err(Failure::Failed)
}

fn start(history: History, source: &str, checking: Option<Checking>, ai: &AiArgs) -> Result<Start> {
    let commits = history.commit_count();
    let mut replay = Replay::new(history);
    let (dmp, status) = match checking {
        Some(Checking {
            dmp,
            file,
            reviewer,
            unchecked,
        }) => {
            replay = replay
                .reviewing(dmp.clone(), reviewer)
                .following(Arc::new(file));
            (Some(dmp), unchecked)
        }
        None => (None, vec!["Changes are not checked.".to_string()]),
    };
    if let Some(waits) = ai.retry_waits() {
        replay = replay.retry_waits(waits);
    }
    let noun = if commits == 1 { "commit" } else { "commits" };
    Ok(Start {
        heading: format!("Replaying {commits} {noun} of {source}"),
        replaying: replay.start()?,
        dmp,
        status,
    })
}

/// What a replay that checks changes has once the API takes the model and the DMP is read.
struct Checking {
    dmp: Dmp,
    file: FileDmp,
    reviewer: Arc<ModelReviewer>,
    /// Why the API could not say whether it takes the model, if it could not.
    unchecked: Vec<String>,
}

/// Checks that the API takes the model and reads the DMP, which a replay that checks changes
/// needs, or gives `None` for a replay that lists the change sets only.
async fn checking(here: &Path, args: &Args) -> Result<Option<Checking>> {
    let Some(Ai { config, api, .. }) = ai(None, None, &args.ai)? else {
        if args.dmp_file.is_some() {
            bail!(
                "--dmp-file needs a model to check with; pass --ai-url and --model, or leave out \
                 --dmp-file to list the change sets only"
            );
        }
        return Ok(None);
    };
    let Some(dmp_file) = &args.dmp_file else {
        bail!(
            "a model needs a DMP to check against; pass --dmp-file, or leave out --ai-url and \
             --model to list the change sets only"
        );
    };
    let file = FileDmp::new(here, dmp_file);
    let dmp = file.read()?;
    let reviewer = Arc::new(ModelReviewer::new(&api, config.choice)?);
    let unchecked = if args.ai.skip_model_check {
        None
    } else {
        check_model(&reviewer, &config.url).await?
    };
    Ok(Some(Checking {
        dmp,
        file,
        reviewer,
        unchecked: unchecked
            .iter()
            .flat_map(|warning| warning.lines())
            .map(str::to_string)
            .collect(),
    }))
}
