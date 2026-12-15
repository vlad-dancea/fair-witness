use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, anyhow, bail};
use fair_witness_core::dmp::{Dmp, FileDmp};
use fair_witness_core::review::{ModelReviewer, PreFilter};
use fair_witness_core::session::{Range, Replay, Replaying, ReviewOptions};
use fair_witness_core::watcher::HiddenPaths;
use tokio::task::JoinError;

use super::Failure;
use super::ai::{AiArgs, EFFORT_VALUES, ai, model_reviewer};
use crate::headless::{self, Closing};
use crate::signals;

#[derive(clap::Args)]
#[command(
    // Without `setup`, since a replay has no folder that was set up.
    mut_arg("ai_url", |arg| {
        arg.help("Base URL of an OpenAI-compatible API to check changes with")
    }),
    mut_arg("model", |arg| arg.help("The model to check changes with")),
    mut_arg("effort", |arg| {
        arg.help(format!(
            "How much the model reasons, by a name it takes such as low or xhigh. {EFFORT_VALUES}"
        ))
    })
)]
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
        help = "Check changes against the RDA DMP JSON in this file, which needs a model too"
    )]
    dmp_file: Option<PathBuf>,
    #[arg(
        long,
        value_name = "PATTERN",
        help = "Leave the paths that this pattern matches, in the syntax of a .gitignore line, out \
                of the change sets, the reviews and Jev's requests. Repeat it for more patterns"
    )]
    hide: Vec<String>,
    #[arg(
        long,
        value_name = "PATH",
        help = "Hide the paths that the patterns in this file match, one pattern per line as in a \
                .gitignore, besides those of --hide"
    )]
    hide_file: Option<PathBuf>,
    #[command(flatten)]
    ai: AiArgs,
}

pub(super) async fn run(here: &Path, args: Args) -> Result<(), Failure> {
    // Listening before startup, which can wait on a large clone, lets a script stop it then. Only
    // signals stop a replay, since a script may run it with stdin closed.
    let stopped = signals::signalled().map_err(Failure::NotStarted)?;
    tokio::pin!(stopped);
    let hidden = hidden(here, &args).map_err(Failure::NotStarted)?;
    let hidden_line = hidden_line(&hidden);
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
        move || Replay::open(&source, &range, hidden)
    });
    let replay = tokio::select! {
        replay = &mut opening => replay,
        () = &mut stopped => {
            // Git goes on cloning on its thread, and only once it is done is its folder removed.
            let _ = opening.await;
            return Ok(());
        }
    };
    let replay = replay
        .context("cloning the repository failed")
        .and_then(|replay| replay)
        .map_err(Failure::NotStarted)?;
    let commits = replay.commit_count();
    let noun = if commits == 1 { "commit" } else { "commits" };
    let heading = format!("Replaying {commits} {noun} of {}", replay.source());
    let (replay, dmp, status) = match checking {
        Some(Checking {
            dmp,
            file,
            reviewer,
            pre_filters,
            unchecked,
        }) => {
            let mut options = ReviewOptions::new(dmp.clone(), reviewer)
                .pre_filters(pre_filters)
                .dmp_source(Arc::new(file));
            if let Some(waits) = args.ai.retry_waits() {
                options = options.retry_waits(waits);
            }
            let status = unchecked.into_iter().chain(args.ai.pre_filters_line());
            (replay.reviewing(options), Some(dmp), status.collect())
        }
        None => (replay, None, vec!["Changes are not checked.".to_string()]),
    };
    let status: Vec<String> = status.into_iter().chain(hidden_line).collect();
    let Replaying {
        records,
        stopped: ended,
    } = replay.start();
    let printed = headless::print(
        &heading,
        dmp.as_ref(),
        &status,
        records,
        stopped,
        Closing::Complete,
    )
    .await;
    // A checkout that is running ends first, and then the folder is removed. Exiting before would
    // leave it behind.
    finished(printed, ended.await)
}

/// The patterns of `--hide`, then those of `--hide-file`.
fn hidden(here: &Path, args: &Args) -> Result<HiddenPaths> {
    let mut patterns = args.hide.clone();
    if let Some(file) = &args.hide_file {
        let file = here.join(file);
        let text = std::fs::read_to_string(&file)
            .with_context(|| format!("could not read {}", file.display()))?;
        // As git reads a `.gitignore`, where a line that starts with `#` is a comment.
        patterns.extend(
            text.lines()
                .filter(|line| !line.trim().is_empty() && !line.starts_with('#'))
                .map(str::to_string),
        );
    }
    HiddenPaths::new(patterns)
}

/// Names each pattern as given, in JSON, so that the line can be read back to run the replay
/// again.
fn hidden_line(hidden: &HiddenPaths) -> Option<String> {
    let patterns = hidden.patterns();
    (!patterns.is_empty()).then(|| {
        let listed = serde_json::to_string(patterns).expect("strings serialize");
        format!("Hides the paths that these patterns match: {listed}")
    })
}

/// Fails when printing failed or the replay task did. A panic in the task closes the events
/// without a `WatchStopped`, which prints as the end of a replay that went through every commit.
fn finished(printed: Result<()>, ended: Result<(), JoinError>) -> Result<(), Failure> {
    printed.map_err(Failure::Failed)?;
    ended.map_err(|e| {
        Failure::Failed(anyhow!(
            "the replay stopped early, so commits are missing: {e}"
        ))
    })
}

/// What a replay that checks changes has once the API takes the model and the DMP is read.
struct Checking {
    dmp: Dmp,
    file: FileDmp,
    reviewer: Arc<ModelReviewer>,
    pre_filters: Vec<PreFilter>,
    /// Why the API could not say whether it takes the model, if it could not.
    unchecked: Vec<String>,
}

/// Checks that the API takes the model and reads the DMP, which a replay that checks changes
/// needs, or gives `None` for a replay that lists the change sets only.
async fn checking(here: &Path, args: &Args) -> Result<Option<Checking>> {
    let Some(ai) = ai(None, || Ok(None), &args.ai)? else {
        if args.dmp_file.is_some() {
            bail!(
                "--dmp-file needs a model to check with. Pass --ai-url and --model, or set \
                 FAIR_WITNESS_AI_URL and FAIR_WITNESS_MODEL. To list the change sets only, leave \
                 out --dmp-file"
            );
        }
        return Ok(None);
    };
    let Some(dmp_file) = &args.dmp_file else {
        bail!(
            "a model needs a DMP to check against. Pass --dmp-file. To list the change sets only, \
             leave out --ai-url and --model and unset FAIR_WITNESS_AI_URL and FAIR_WITNESS_MODEL"
        );
    };
    let file = FileDmp::new(here, dmp_file);
    let dmp = file.read()?;
    let pre_filters = args.ai.review_steps()?;
    let (reviewer, unchecked) = model_reviewer(&ai, args.ai.skip_model_check).await?;
    Ok(Some(Checking {
        dmp,
        file,
        reviewer,
        pre_filters,
        unchecked,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn fails_with_exit_code_1_when_the_replay_task_panics() {
        let panicked = tokio::spawn(async { panic!("the history changed") }).await;

        let failure = finished(Ok(()), panicked).unwrap_err();

        assert_eq!(failure.exit_code(), 1);
        let error = failure.error().to_string();
        assert!(
            error.starts_with("the replay stopped early, so commits are missing: "),
            "{error}"
        );
        assert!(error.contains("the history changed"), "{error}");
    }
}
