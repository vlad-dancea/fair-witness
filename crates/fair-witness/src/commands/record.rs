use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow};
use fair_witness_core::project::Project;
use fair_witness_core::recorder::{
    DEFAULT_MAX_SIZE_MB, Recorder, Recording, Running, Status, StopReason,
};

use super::Failure;
use super::run::find_project;
use crate::headless;

const MB: u64 = 1024 * 1024;
/// How long `record stop` waits for the recorder to exit. Watching a large new folder holds the
/// recorder up until every folder in it is watched.
const STOP_PATIENCE: Duration = Duration::from_secs(30);

#[derive(clap::Args)]
pub(super) struct Args {
    #[command(subcommand)]
    action: Option<Action>,
    #[arg(
        long,
        value_name = "DIR",
        global = true,
        help = "Record the project in this folder instead of the current one"
    )]
    project: Option<PathBuf>,
    #[arg(
        long,
        value_name = "MB",
        default_value_t = DEFAULT_MAX_SIZE_MB,
        value_parser = clap::value_parser!(u64).range(1..),
        help = "Stop once the recording holds this many megabytes"
    )]
    max_size: u64,
}

#[derive(clap::Subcommand)]
enum Action {
    #[command(about = "Say whether a recording runs, how large it is and what it wrote last")]
    Status,
    #[command(about = "Stop the recording of this folder, from another terminal")]
    Stop,
}

pub(super) async fn run(here: &Path, args: Args) -> Result<(), Failure> {
    let project = find_project(here, args.project.as_deref()).map_err(Failure::NotStarted)?;
    let recording = Recording::of(&project);
    match args.action {
        Some(Action::Status) => {
            print_status(&project, &recording, &recording.status()?);
            Ok(())
        }
        Some(Action::Stop) => {
            if !recording.request_stop()? {
                println!("No recording of {} is running.", project.root().display());
                return Ok(());
            }
            // The recorder looks for the request once a second and then writes its last line.
            let deadline = Instant::now() + STOP_PATIENCE;
            while recording.status()?.running {
                if Instant::now() >= deadline {
                    return Err(anyhow!(
                        "the recording of {} was asked to stop but still runs after {} seconds",
                        project.root().display(),
                        STOP_PATIENCE.as_secs()
                    )
                    .into());
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            println!("Stopped the recording of {}.", project.root().display());
            Ok(())
        }
        None => record(&project, recording, args.max_size).await,
    }
}

async fn record(project: &Project, recording: Recording, max_size: u64) -> Result<(), Failure> {
    let signalled = headless::signalled().map_err(Failure::NotStarted)?;
    tokio::pin!(signalled);
    let events = recording.events();
    let Running { stopper, ended } = Recorder::new(
        project.root().to_path_buf(),
        recording,
        env!("CARGO_PKG_VERSION"),
    )
    .max_size(max_size.saturating_mul(MB))
    .start()
    .map_err(Failure::NotStarted)?;
    eprintln!(
        "Recording every file event in {} to {}. Stop with Ctrl+C or `fair-witness record stop`.",
        project.root().display(),
        events.display()
    );
    let mut ended = tokio::task::spawn_blocking(move || ended.join());
    let joined = tokio::select! {
        joined = &mut ended => joined,
        () = &mut signalled => {
            stopper.stop();
            ended.await
        }
    };
    let reason = joined
        .context("the recorder stopped")?
        .map_err(|_| anyhow!("the recorder crashed"))??;
    match reason {
        StopReason::Stopped => Ok(()),
        StopReason::SizeLimit => Err(anyhow!(
            "the recording reached its limit of {max_size} MB and stopped; move {} away, or \
             start again with a larger --max-size",
            events.display()
        )
        .into()),
        StopReason::FolderGone => Err(anyhow!(
            "{} was moved or deleted, so the recording stopped",
            project.root().display()
        )
        .into()),
        StopReason::Failed => Err(anyhow!(
            "the system stopped reporting file events, so the recording stopped; start it again \
             with `fair-witness record`"
        )
        .into()),
    }
}

fn print_status(project: &Project, recording: &Recording, status: &Status) {
    let root = project.root().display();
    if status.running {
        println!("A recording of {root} is running.");
    } else {
        println!("No recording of {root} is running.");
    }
    let events = recording.events();
    let Some(size) = status.size else {
        println!("Nothing is recorded in {} yet.", events.display());
        return;
    };
    let megabytes = size as f64 / MB as f64;
    println!(
        "{} holds {size} bytes, {megabytes:.1} MB.",
        events.display()
    );
    if let Some(last) = &status.last {
        let record = serde_json::to_value(&last.record)
            .ok()
            .and_then(|value| value["record"].as_str().map(str::to_string))
            .unwrap_or_default();
        println!(
            "The last line was written at {} with the record `{record}`.",
            last.time
        );
    }
}
