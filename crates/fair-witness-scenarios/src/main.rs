//! Runs the researcher scenarios in `scenarios/` against headless fair-witness, with the fake
//! model or real ones, prints how each went and writes the results and events as JSON as each
//! run ends.

#[cfg(test)]
mod fixtures;
mod interrupt;
mod output;
mod report;
mod run;
mod scenario;
mod schedule;
mod tables;

use std::collections::HashSet;
use std::env;
use std::num::NonZeroUsize;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use clap::Parser;
use fair_witness_core::model::{Effort, ModelChoice};
use fair_witness_core::net::{InTheClear, WebUrl};
use fair_witness_core::project::AiConfig;
use fair_witness_core::review::Api;
use fair_witness_core::review::secret::can_hide;
use jiff::Timestamp;

use output::{Debounces, Finished, Output, Results, Status};
use run::{API_KEY, Mode, Model, Settings};

/// Each run holds an inotify instance, and Linux allows a user 128 by default, which editors and
/// other tools use too. Fake-model runs spend nearly all their time sleeping, so 12 run at once
/// without saturating CPUs or the inotify limit.
const FAKE_JOBS: usize = 12;
const MOST_REAL_JOBS: usize = 8;
/// A real model's verdicts vary, so each scenario runs this often with each by default.
const REPEATS: usize = 5;
/// TU Wien's AI gateway, which `fair-witness setup` offers first too.
const AQUEDUCT: &str = "https://aqueduct.ai.datalab.tuwien.ac.at/v1";

#[derive(Parser)]
#[command(
    about = "Run the researcher scenarios against headless fair-witness, with a fake model or \
             real ones",
    after_help = "The scenarios are in two folders: edge-cases/, which run only with the fake \
                  model, and realistic/. With --model, the realistic scenarios run against real \
                  models, each at every --effort, and the runner reports how often each gave the \
                  expected verdict. It first asks the API once about each model and effort, and \
                  one the API refuses does not run. The API key comes from \
                  FAIR_WITNESS_API_KEY, which only these checks and fair-witness get."
)]
struct Args {
    #[arg(help = "Run only the scenarios whose names contain one of these")]
    names: Vec<String>,
    #[arg(
        long,
        value_name = "DIR",
        default_value = "scenarios",
        help = "The folder that holds the scenarios"
    )]
    scenarios: PathBuf,
    #[arg(
        long,
        value_name = "PATH",
        help = "The fair-witness binary to run, instead of the one built next to this one"
    )]
    binary: Option<PathBuf>,
    #[arg(
        long,
        value_name = "N",
        help = "How many scenarios run at once [default: 12 with the fake model, or the number of \
                CPUs at most 8 with --model]"
    )]
    jobs: Option<NonZeroUsize>,
    #[arg(
        long,
        value_name = "MS",
        default_value_t = 500,
        help = "How long the folder must be quiet before its changes count as one set in the \
                edge cases, as FAIR_WITNESS_DEBOUNCE_MS. Realistic scenarios run at \
                fair-witness's own"
    )]
    debounce_ms: u64,
    #[arg(
        long,
        value_name = "DIR",
        default_value = "target/scenarios",
        help = "Where to write the results, in a new folder for each run"
    )]
    output: PathBuf,
    #[arg(
        long = "model",
        value_name = "ID",
        help = "Review the realistic scenarios with this model of the API instead of the fake one; \
                repeat for more"
    )]
    models: Vec<String>,
    #[arg(
        long = "effort",
        value_name = "EFFORT",
        requires = "models",
        help = "Run each model at this reasoning effort, by a name it takes such as low or \
                xhigh; repeat for more. `default` sends no effort, so the model uses its own, \
                and `none` asks for no reasoning, which some models ignore [default: default]"
    )]
    efforts: Vec<Effort>,
    #[arg(
        long,
        value_name = "URL",
        default_value = AQUEDUCT,
        value_parser = WebUrl::parse,
        requires = "models",
        help = "The OpenAI-compatible API of the models"
    )]
    ai_url: WebUrl,
    #[arg(
        long,
        value_name = "N",
        help = "How often each scenario runs with each model and effort [default: 5 with \
                --model, 1 with the fake model]"
    )]
    repeats: Option<NonZeroUsize>,
    #[arg(
        long,
        value_name = "URL",
        value_parser = WebUrl::parse,
        help = "Also ask Jev in shadow mode at this base URL of OpenRouter's System One API, or \
                of a proxy in front of it, as fair-witness's --shadow jev-set does"
    )]
    jev_url: Option<WebUrl>,
}

fn main() -> ExitCode {
    match run() {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::from(1),
        Err(e) => {
            eprintln!("error: {e:#}");
            ExitCode::from(2)
        }
    }
}

/// Runs the chosen scenarios and says whether all of them went as expected.
fn run() -> Result<bool> {
    let args = Args::parse();
    let binary = match &args.binary {
        Some(binary) => binary.clone(),
        None => built_binary()?,
    };
    let mut models = models(&args)?;
    let mode = models.first().map_or(Mode::Fake, Model::mode);
    let scenarios = scenario::select(&args.scenarios, &args.names, mode)?;
    let repeats = args.repeats.map_or(
        match mode {
            Mode::Fake => 1,
            Mode::Real => REPEATS,
        },
        usize::from,
    );
    let api_key = match mode {
        Mode::Fake => None,
        Mode::Real => env::var(API_KEY).ok().filter(|key| !key.is_empty()),
    };
    if mode == Mode::Real && api_key.is_none() {
        eprintln!("{API_KEY} is not set, so the models are asked without an API key.");
    }
    let api = match (api_key, args.ai_url.for_secrets()) {
        (None, _) => Api::without_key(args.ai_url.clone()),
        (Some(key), Ok(url)) => Api::with_key(url, key),
        (Some(_), Err(InTheClear)) => bail!(
            "--ai-url uses plain HTTP to another machine, which would send {API_KEY} \
             unencrypted. Use https://, or http:// only for this machine, such as for a stub API"
        ),
    };
    if api.key().is_some_and(|key| !can_hide(key)) {
        bail!(
            "{API_KEY} may hold only printable ASCII characters other than a backslash, or the \
             runner could not hide it in its results"
        );
    }
    let settings = Settings {
        binary,
        debounce: Duration::from_millis(args.debounce_ms),
        api,
        jev_url: args.jev_url.clone(),
    };
    let refused = run::check(&models, &settings)?;
    let tried = models.len();
    models.retain(|model| {
        !refused
            .iter()
            .any(|refused| refused.model == model.name() && refused.effort == model.effort())
    });
    let mut jobs = schedule::plan(&scenarios, &models, repeats);
    if mode == Mode::Fake {
        schedule::realistic_first(&mut jobs);
    }
    let at_once = args.jobs.map_or_else(
        || match mode {
            Mode::Fake => FAKE_JOBS,
            Mode::Real => thread::available_parallelism()
                .map_or(1, usize::from)
                .min(MOST_REAL_JOBS),
        },
        usize::from,
    );

    let results = Results {
        started: Timestamp::now(),
        status: Status::Running,
        ai_url: (mode == Mode::Real).then(|| args.ai_url.to_string()),
        repeats,
        debounce_ms: Debounces {
            edge_cases: args.debounce_ms,
            realistic: u64::try_from(fair_witness_core::watcher::DEBOUNCE.as_millis())
                .unwrap_or(u64::MAX),
        },
        accuracy: Vec::new(),
        refused,
        runs: Vec::new(),
    };
    let output = Output::create(&args.output, results)?;
    if mode == Mode::Real {
        eprintln!(
            "The results go to {} as the runs end.",
            output.folder.display()
        );
    }
    let output = Arc::new(Mutex::new(output));
    #[cfg(unix)]
    interrupt::save_on_signal(Arc::clone(&output))?;
    let ran = schedule::run_all(&jobs, &settings, at_once, mode, &output);
    if interrupt::stopping() {
        // The signal ends the runner, with its exit code, once the runs that ended are saved.
        loop {
            thread::park();
        }
    }
    ran?;
    let finished = output
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .finish()?;
    let one_each = jobs.len() == scenarios.len();
    Ok(print_report(mode, &finished, tried, one_each))
}

/// Prints how the runs went and says whether all of them went as expected. `tried` is how many
/// models and efforts the runner asked the API about.
fn print_report(mode: Mode, finished: &Finished, tried: usize, one_each: bool) -> bool {
    let Finished {
        folder,
        outcomes,
        accuracy,
        refused,
    } = finished;
    match mode {
        Mode::Fake => print!("{}", tables::passed(outcomes, one_each)),
        Mode::Real if !outcomes.is_empty() => {
            print!("{}", tables::accuracy(outcomes, accuracy));
        }
        Mode::Real => {}
    }
    print!("{}", tables::shadow(outcomes));
    print!("{}", tables::refused(refused));
    print!("{}", tables::problems(outcomes, mode, one_each));
    let passed = outcomes.iter().filter(|outcome| outcome.passed).count();
    let runs = if one_each { "scenarios" } else { "runs" };
    let went = match mode {
        Mode::Fake => "passed",
        Mode::Real => "ran without problems",
    };
    let refusals = match refused.len() {
        0 => String::new(),
        count => format!(", and the API refused {count} of {tried} models and efforts"),
    };
    println!(
        "\n{passed} of {} {runs} {went}{refusals}. Results and events are in {}",
        outcomes.len(),
        folder.display()
    );
    passed == outcomes.len() && refused.is_empty()
}

/// fair-witness as cargo builds it, next to this binary.
fn built_binary() -> Result<PathBuf> {
    let binary = env::current_exe()
        .context("could not find this binary")?
        .with_file_name(format!("fair-witness{}", env::consts::EXE_SUFFIX));
    if !binary.is_file() {
        bail!(
            "could not find {}; build it with `cargo build -p fair-witness` or pass --binary",
            binary.display()
        );
    }
    Ok(binary)
}

/// The models to review with: the fake one, or each `--model` at each `--effort`.
fn models(args: &Args) -> Result<Vec<Model>> {
    if args.models.is_empty() {
        return Ok(vec![Model::Fake]);
    }
    let efforts = if args.efforts.is_empty() {
        vec![Effort::default()]
    } else {
        args.efforts.clone()
    };
    let mut models = Vec::new();
    let mut folders = HashSet::new();
    for name in &args.models {
        for effort in &efforts {
            let model = Model::Real(AiConfig {
                url: args.ai_url.to_string(),
                choice: ModelChoice {
                    model: name.clone(),
                    effort: effort.clone(),
                },
            });
            if !folders.insert(model.folder()) {
                bail!(
                    "two of the models would write their events to {}; name each model and \
                     effort once",
                    model.folder()
                );
            }
            models.push(model);
        }
    }
    Ok(models)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_the_folders_after_any_model_and_effort() {
        let folders = |arguments: &[&str]| {
            let args = Args::try_parse_from(["fair-witness-scenarios"].iter().chain(arguments))
                .map_err(|e| e.kind())?;
            let models = models(&args).map_err(|e| e.to_string());
            Ok(models.map(|models| models.iter().map(Model::folder).collect::<Vec<_>>()))
        };

        assert_eq!(
            folders(&[
                "--model",
                "openai/gpt-5",
                "--effort",
                "default",
                "--effort",
                "ultra"
            ]),
            Ok(Ok(vec![
                "openai_gpt-5-default".to_string(),
                "openai_gpt-5-ultra".to_string()
            ]))
        );
        assert_eq!(
            folders(&[
                "--model", "large", "--effort", "../max", "--effort", ".._max"
            ]),
            Ok(Err(
                "two of the models would write their events to large-.._max; name each \
                    model and effort once"
                    .to_string()
            ))
        );
        assert_eq!(
            folders(&["--model", "large", "--effort", ""]),
            Err(clap::error::ErrorKind::ValueValidation)
        );
    }

    #[test]
    fn reads_the_api_url_as_fair_witness_does() {
        let url = |url: &str| {
            let args = Args::try_parse_from([
                "fair-witness-scenarios",
                "--model",
                "large",
                "--ai-url",
                url,
            ])
            .map_err(|e| e.kind())?;
            let Model::Real(ai) = models(&args).unwrap().remove(0) else {
                panic!("no real model");
            };
            Ok(ai.url)
        };

        assert_eq!(
            [
                "models.example.org/v1",
                " http://127.0.0.1:8080/v1/",
                "ftp://models.example.org"
            ]
            .map(url),
            [
                Ok("https://models.example.org/v1".to_string()),
                Ok("http://127.0.0.1:8080/v1".to_string()),
                Err(clap::error::ErrorKind::ValueValidation)
            ]
        );
    }
}
