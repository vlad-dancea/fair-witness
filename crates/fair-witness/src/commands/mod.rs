mod ai;
mod logout;
mod record;
mod replay;
mod run;
mod setup;

use std::env;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use fair_witness_core::project::Project;

use crate::setup::model;

pub(crate) use run::{Reviewing, Start};

#[derive(Parser)]
#[command(
    version,
    about = "Keeps a research folder in line with its DAMAP data management plan",
    arg_required_else_help = true
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    #[command(about = "Set up this folder, or change its settings: DAMAP login, DMP and AI model")]
    Setup {
        #[arg(
            long,
            help = "DAMAP's URL, as opened in the browser; asked for if not given"
        )]
        url: Option<String>,
        #[command(flatten)]
        model: model::ModelArgs,
    },
    #[command(
        about = "Watch this folder for changes, on screen or, with --headless, as JSON lines",
        after_help = "\
With --headless, each event is printed as one line of JSON on stdout, and messages for people \
go to stderr. It never asks for a DAMAP login, and stops when stdin closes, on Ctrl+C or on \
SIGTERM.

Exit codes: 0 when stopped, 1 when it fails while watching, 2 when it cannot start."
    )]
    Run(run::Args),
    #[command(
        about = "Replay a git repository's history, one commit per change set, as JSON lines",
        after_help = "\
Each commit on the first-parent line becomes one change set, measured against its first parent \
and numbered in order, and each event is printed as one line of JSON on stdout like `run \
--headless` does. The repository is cloned into a temporary folder and never written to. With \
--dmp-file and a model, each set also gets a verdict before the next commit is checked out. \
Only Ctrl+C or SIGTERM stops it early, not a closed stdin.

Exit codes: 0 when every commit was replayed or it was stopped, 1 when it fails while replaying, \
2 when it cannot start."
    )]
    Replay(replay::Args),
    #[command(
        about = "Record every file event in this folder as JSON lines, for a study of how \
                 researchers work",
        after_help = "\
Each event goes into .fair-witness/recording/events.jsonl as one line of JSON, with nothing \
skipped but reads and fair-witness's own files, and with no DMP, login or model. It runs until \
Ctrl+C, SIGTERM or `fair-witness record stop`.

Exit codes: 0 when stopped, 1 when it fails or reaches --max-size, 2 when it cannot start."
    )]
    Record(record::Args),
    #[command(about = "End the DAMAP session and forget the saved login for this folder")]
    Logout,
}

/// Why fair-witness stopped with an error, which decides its exit code.
pub(crate) enum Failure {
    /// `run`, `replay` or `record` could not start, such as when `run` is in a folder that is not
    /// set up, `replay` cannot clone the repository or another `record` runs in the folder.
    NotStarted(anyhow::Error),
    /// Any other error, such as one while `run` watches or from `setup`.
    Failed(anyhow::Error),
}

impl Failure {
    /// 2 for a command that never started, as clap exits on bad arguments, so scripts can tell it
    /// from one that failed while watching.
    pub(crate) fn exit_code(&self) -> i32 {
        match self {
            Failure::NotStarted(_) => 2,
            Failure::Failed(_) => 1,
        }
    }

    pub(crate) fn error(&self) -> &anyhow::Error {
        match self {
            Failure::NotStarted(e) | Failure::Failed(e) => e,
        }
    }
}

impl From<anyhow::Error> for Failure {
    fn from(e: anyhow::Error) -> Self {
        Failure::Failed(e)
    }
}

pub(crate) async fn run() -> Result<(), Failure> {
    let command = Cli::parse().command;
    #[expect(
        clippy::disallowed_methods,
        reason = "the one place the working directory is read, once at startup"
    )]
    let here = env::current_dir()
        .context("could not determine the current directory")
        .map_err(Failure::NotStarted)?;
    match command {
        Command::Setup { url, model } => {
            let project = Project::find(&here);
            Ok(setup::run(project.as_ref(), Project::new(here), url, model).await?)
        }
        Command::Run(args) => run::run(&here, args).await,
        Command::Replay(args) => replay::run(&here, args).await,
        Command::Record(args) => record::run(&here, args).await,
        Command::Logout => Ok(logout::run(Project::find(&here).as_ref()).await?),
    }
}
