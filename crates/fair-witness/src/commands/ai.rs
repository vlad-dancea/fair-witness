//! The model that `run` and `replay` check changes with: its flags, the API and key they name and
//! the check that the API takes the model.

use std::fmt;
use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Result, anyhow, bail};
use fair_witness_core::model::{Effort, ModelChoice};
use fair_witness_core::net::{InTheClear, WebUrl, api_key_unencrypted};
use fair_witness_core::project::{AiConfig, ApiKey};
use fair_witness_core::review::{
    Api, ChoiceCheck, FileTypes, Jev, JevFiles, JevSet, ModelReviewer, PreFilter, Step,
};
use fair_witness_core::session::RETRY_WAITS;

/// What `--effort` takes besides a name, which `run` and `replay` word the same.
pub(super) const EFFORT_VALUES: &str = "`default` sends no effort, so the model uses its own, and \
    `none` asks for no reasoning, which some models ignore";

/// The flags that choose the model and how its reviews go, which `run` and `replay` share.
#[derive(clap::Args)]
pub(super) struct AiArgs {
    #[arg(
        long,
        env = "FAIR_WITNESS_AI_URL",
        help = "Base URL of an OpenAI-compatible API, instead of the one chosen in `setup`"
    )]
    pub(super) ai_url: Option<String>,
    // So that a key exported for one API never goes to the API a folder was set up with.
    #[arg(
        long,
        env = "FAIR_WITNESS_API_KEY",
        hide_env_values = true,
        requires = "ai_url",
        help = "API key for the API at --ai-url, if it needs one"
    )]
    pub(super) api_key: Option<String>,
    #[arg(
        long,
        env = "FAIR_WITNESS_MODEL",
        help = "The model to use, instead of the one chosen in `setup`"
    )]
    pub(super) model: Option<String>,
    #[arg(
        long,
        env = "FAIR_WITNESS_EFFORT",
        help = format!(
            "How much the model reasons, by a name it takes such as low or xhigh, instead of the \
             saved effort. {EFFORT_VALUES}"
        )
    )]
    pub(super) effort: Option<Effort>,
    #[arg(
        long,
        hide = true,
        help = "Do not check the model and effort before starting, for a caller that checked them \
                already, such as the scenario runner"
    )]
    pub(super) skip_model_check: bool,
    #[arg(
        long,
        hide = true,
        value_name = "MS",
        help = "Wait this long before each further attempt at a failed change set, instead of 1, 2, \
                5, 15 and 15 minutes, for a caller that cannot wait, such as the scenario runner"
    )]
    pub(super) retry_wait_ms: Option<u64>,
    #[arg(
        long,
        env = "FAIR_WITNESS_PRE_FILTERS",
        value_name = "STEPS",
        default_value = "jev-files",
        help = "The pre-filters that may clear a change set before the model sees it, separated by \
                commas in the order they run: file-types, jev-set or jev-files. A set they leave \
                undecided, or that a pre-filter fails on, goes to the model. `none` sends every \
                change set to the model"
    )]
    pub(super) pre_filters: DecidingSteps,
    #[arg(
        long,
        hide = true,
        value_enum,
        value_name = "STEP",
        help = "Run this pre-filter in shadow mode, which logs what it would \
                decide and changes no review, for a study; repeat for more"
    )]
    pub(super) shadow: Vec<StepName>,
    #[arg(
        long,
        env = "FAIR_WITNESS_JEV_URL",
        value_name = "URL",
        default_value = "https://openrouter.ai/api/v1",
        value_parser = WebUrl::parse,
        help = "Base URL of OpenRouter's System One API, which answers for Jev in jev-set and \
                jev-files, or of a proxy in front of it"
    )]
    pub(super) jev_url: WebUrl,
    #[arg(
        long,
        env = "FAIR_WITNESS_JEV_API_KEY",
        hide_env_values = true,
        value_name = "KEY",
        help = "OpenRouter API key for Jev at --jev-url, which fair-witness never saves. Jev on \
                this machine, such as a proxy that adds the key, needs none"
    )]
    pub(super) jev_api_key: Option<String>,
}

/// A pre-filter, by the name its `Step` gives the log.
#[derive(Clone, Copy, PartialEq, Eq, Debug, clap::ValueEnum)]
pub(super) enum StepName {
    FileTypes,
    JevSet,
    JevFiles,
}

impl StepName {
    fn asks_jev(self) -> bool {
        match self {
            StepName::FileTypes => false,
            StepName::JevSet | StepName::JevFiles => true,
        }
    }
}

impl fmt::Display for StepName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        use clap::ValueEnum;

        let value = self.to_possible_value().expect("no step name is skipped");
        f.write_str(value.get_name())
    }
}

/// The deciding pre-filters that `--pre-filters` names, in the order they run, each once.
#[derive(Clone, PartialEq, Debug)]
pub(super) struct DecidingSteps(Vec<StepName>);

impl FromStr for DecidingSteps {
    type Err = String;

    fn from_str(input: &str) -> Result<Self, String> {
        use clap::ValueEnum;

        if input.trim() == "none" {
            return Ok(Self(Vec::new()));
        }
        let mut steps = Vec::new();
        for name in input.split(',').map(str::trim) {
            if name == "none" {
                return Err("`none` turns every pre-filter off, so it goes alone".to_string());
            }
            let step = StepName::from_str(name, false).map_err(|_| {
                let names: Vec<String> = StepName::value_variants()
                    .iter()
                    .map(ToString::to_string)
                    .collect();
                format!(
                    "{name:?} is no pre-filter; name {}, or `none`",
                    names.join(", ")
                )
            })?;
            if steps.contains(&step) {
                return Err(format!("{step} is named twice"));
            }
            steps.push(step);
        }
        Ok(Self(steps))
    }
}

impl AiArgs {
    /// The pre-filters to review with: the deciding ones in the order `--pre-filters` names
    /// them, then the ones `--shadow` asks for. Jev on another machine needs an API key.
    pub(super) fn review_steps(&self) -> Result<Vec<PreFilter>> {
        let deciding = &self.pre_filters.0;
        if let Some(both) = self.shadow.iter().find(|step| deciding.contains(step)) {
            bail!(
                "{both} decides already, so it cannot run in shadow mode too; leave out \
                 --shadow {both} or take {both} out of --pre-filters"
            );
        }
        let mut steps = Vec::new();
        for (name, deciding) in deciding
            .iter()
            .map(|name| (name, true))
            .chain(self.shadow.iter().map(|name| (name, false)))
        {
            let step: Arc<dyn Step> = match name {
                StepName::FileTypes => Arc::new(FileTypes),
                StepName::JevSet => Arc::new(JevSet::new(self.jev()?)),
                StepName::JevFiles => Arc::new(JevFiles::new(self.jev()?)),
            };
            steps.push(match deciding {
                true => PreFilter::Deciding(step),
                false => PreFilter::Shadow(step),
            });
        }
        Ok(steps)
    }

    /// The header line that says which pre-filters may clear a change set before the model, if
    /// any may.
    pub(super) fn pre_filters_line(&self) -> Option<String> {
        let deciding = &self.pre_filters.0;
        if deciding.is_empty() {
            return None;
        }
        let names: Vec<String> = deciding.iter().map(ToString::to_string).collect();
        let names = names.join(", ");
        Some(match deciding.iter().any(|step| step.asks_jev()) {
            true => format!("Jev clears harmless change sets first ({names})."),
            false => format!("Pre-filters clear harmless change sets first ({names})."),
        })
    }

    fn jev(&self) -> Result<Jev> {
        let url = &self.jev_url;
        if self.jev_api_key.is_none() && !url.on_this_machine() {
            let instead = match self.pre_filters.0.iter().any(|step| step.asks_jev()) {
                true => "or pass --pre-filters=none to send every change set to the model",
                false => "or leave out --shadow jev-set and --shadow jev-files",
            };
            bail!(
                "Jev at {url} needs an API key. Set FAIR_WITNESS_JEV_API_KEY or pass \
                 --jev-api-key, {instead}"
            );
        }
        Jev::new(url.clone(), self.jev_api_key.clone())
    }

    /// The waits between attempts at a failed set that `--retry-wait-ms` asks for, if it does.
    pub(super) fn retry_waits(&self) -> Option<Vec<Duration>> {
        let wait = Duration::from_millis(self.retry_wait_ms?);
        Some(vec![wait; RETRY_WAITS.len()])
    }
}

pub(super) struct Ai {
    pub(super) config: AiConfig,
    pub(super) api: Api,
    /// Why the saved API key is not sent, when it is for another API than the saved one.
    pub(super) key_not_sent: Option<String>,
}

/// The reviewer for the model that `ai` chose, once the API has said that it takes the model and
/// effort, unless `skip_check`, and the lines to tell the user when the check could not tell.
/// A choice that the API refuses stops `run` or `replay` at once instead of failing every review.
pub(super) async fn model_reviewer(
    ai: &Ai,
    skip_check: bool,
) -> Result<(Arc<ModelReviewer>, Vec<String>)> {
    let reviewer = Arc::new(ModelReviewer::new(&ai.api, ai.config.choice.clone())?);
    if skip_check {
        return Ok((reviewer, Vec::new()));
    }
    let warning = check_model(&reviewer, &ai.config.url).await.map_err(|e| {
        // Why the saved API key is not sent, if it is not, is why an API that needs one refuses.
        let why = ai.key_not_sent.as_ref().map(|line| format!("\n{line}"));
        anyhow!("{e:#}{}", why.unwrap_or_default())
    })?;
    // The screen draws each header line as one, and these errors can span several.
    let lines = warning
        .iter()
        .flat_map(|warning| warning.lines())
        .map(str::to_string)
        .collect();
    Ok((reviewer, lines))
}

/// Asks the API once whether it takes the model and effort. When the check cannot tell, the
/// command still starts, with the warning it gives back.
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

/// The model to check with and its API key, from the flags and, for a command with a project, what
/// `setup` saved. `saved_key` reads the saved key and is called only once an API is chosen, since
/// reading the credentials of an earlier version rewrites them.
pub(super) fn ai(
    saved: Option<&AiConfig>,
    saved_key: impl FnOnce() -> Result<Option<ApiKey>>,
    args: &AiArgs,
) -> Result<Option<Ai>> {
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
    let api_key = match (&args.api_key, saved_key()?) {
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

#[cfg(test)]
mod tests {
    use fair_witness_core::project::{Credentials, Project};

    use super::*;

    #[derive(clap::Parser)]
    struct Cli {
        #[command(flatten)]
        ai: AiArgs,
    }

    /// The flags as `run` and `replay` read them from `arguments`.
    fn parsed(arguments: &[&str]) -> Result<AiArgs, clap::Error> {
        use clap::Parser;

        Cli::try_parse_from(["fair-witness"].iter().chain(arguments)).map(|cli| cli.ai)
    }

    fn args(model: Option<&str>, effort: Option<&str>) -> AiArgs {
        AiArgs {
            model: model.map(str::to_string),
            effort: effort.map(|name| name.parse().unwrap()),
            ..parsed(&[]).unwrap()
        }
    }

    /// The pre-filters that `arguments` ask for, each by its name in the log, with `shadow` for
    /// the ones in shadow mode.
    fn steps(arguments: &[&str]) -> Result<Vec<String>, String> {
        let args = parsed(arguments).map_err(|e| e.kind().to_string())?;
        let steps = args.review_steps().map_err(|e| e.to_string())?;
        Ok(steps
            .iter()
            .map(|step| match step.is_shadow() {
                true => format!("{} shadow", step.step().name()),
                false => step.step().name().to_string(),
            })
            .collect())
    }

    const ON_THIS_MACHINE: &str = "--jev-url=http://127.0.0.1:8412/api/v1";

    #[test]
    fn decides_with_jev_files_unless_told_otherwise() {
        let args = parsed(&[]).unwrap();

        assert_eq!(args.pre_filters, DecidingSteps(vec![StepName::JevFiles]));
        assert_eq!(args.jev_url.as_str(), "https://openrouter.ai/api/v1");
    }

    #[test]
    fn runs_the_deciding_pre_filters_in_the_order_named_then_the_shadow_ones() {
        assert_eq!(
            [
                steps(&[ON_THIS_MACHINE]),
                steps(&["--pre-filters=none"]),
                steps(&[ON_THIS_MACHINE, "--pre-filters", "jev-files, file-types"]),
                steps(&[
                    ON_THIS_MACHINE,
                    "--pre-filters=file-types",
                    "--shadow=jev-files",
                    "--shadow=jev-set",
                ]),
            ],
            [
                Ok(vec!["jev-files".to_string()]),
                Ok(vec![]),
                Ok(vec!["jev-files".to_string(), "file-types".to_string()]),
                Ok(vec![
                    "file-types".to_string(),
                    "jev-files shadow".to_string(),
                    "jev-set shadow".to_string(),
                ]),
            ]
        );
    }

    #[test]
    fn names_each_pre_filter_as_its_step_does() {
        use clap::ValueEnum;

        for name in StepName::value_variants() {
            let pre_filters = format!("--pre-filters={name}");
            assert_eq!(
                steps(&[ON_THIS_MACHINE, &pre_filters]),
                Ok(vec![name.to_string()])
            );
        }
    }

    #[test]
    fn refuses_none_with_a_step_a_step_named_twice_and_a_name_it_does_not_know() {
        let refusal = |list: &str| {
            parsed(&["--pre-filters", list])
                .err()
                .unwrap()
                .to_string()
                .lines()
                .next()
                .unwrap()
                .to_string()
        };

        assert_eq!(
            [
                refusal("none,jev-set"),
                refusal("jev-files,jev-set,jev-files"),
                refusal("jev-file"),
            ],
            [
                "error: invalid value 'none,jev-set' for '--pre-filters <STEPS>': `none` turns \
                 every pre-filter off, so it goes alone",
                "error: invalid value 'jev-files,jev-set,jev-files' for '--pre-filters <STEPS>': \
                 jev-files is named twice",
                "error: invalid value 'jev-file' for '--pre-filters <STEPS>': \"jev-file\" is no \
                 pre-filter; name file-types, jev-set, jev-files, or `none`",
            ]
        );
    }

    #[test]
    fn refuses_a_pre_filter_that_decides_and_runs_in_shadow_mode() {
        assert_eq!(
            steps(&[ON_THIS_MACHINE, "--shadow=file-types", "--shadow=jev-files"]),
            Err(
                "jev-files decides already, so it cannot run in shadow mode too; leave out \
                 --shadow jev-files or take jev-files out of --pre-filters"
                    .to_string()
            )
        );
    }

    #[test]
    fn needs_a_key_only_for_jev_on_another_machine() {
        assert_eq!(
            [
                steps(&[]),
                steps(&["--pre-filters=none", "--shadow=jev-set"]),
                steps(&[ON_THIS_MACHINE]),
                steps(&["--jev-api-key=sk-or-test"]),
                steps(&["--pre-filters=file-types"]),
                steps(&["--pre-filters=none"]),
            ],
            [
                Err("Jev at https://openrouter.ai/api/v1 needs an API key. Set \
                     FAIR_WITNESS_JEV_API_KEY or pass --jev-api-key, or pass --pre-filters=none \
                     to send every change set to the model"
                    .to_string()),
                Err("Jev at https://openrouter.ai/api/v1 needs an API key. Set \
                     FAIR_WITNESS_JEV_API_KEY or pass --jev-api-key, or leave out --shadow \
                     jev-set and --shadow jev-files"
                    .to_string()),
                Ok(vec!["jev-files".to_string()]),
                Ok(vec!["jev-files".to_string()]),
                Ok(vec!["file-types".to_string()]),
                Ok(vec![]),
            ]
        );
    }

    #[test]
    fn tells_the_header_which_pre_filters_clear_sets_first() {
        let line = |arguments: &[&str]| parsed(arguments).unwrap().pre_filters_line();

        assert_eq!(
            [
                line(&[]),
                line(&["--pre-filters=file-types,jev-set"]),
                line(&["--pre-filters=file-types"]),
                line(&["--pre-filters=none", "--shadow=jev-files"]),
            ],
            [
                Some("Jev clears harmless change sets first (jev-files).".to_string()),
                Some("Jev clears harmless change sets first (file-types, jev-set).".to_string()),
                Some("Pre-filters clear harmless change sets first (file-types).".to_string()),
                None,
            ]
        );
    }

    #[test]
    fn takes_the_effort_from_the_flag_before_the_saved_one() {
        let saved = AiConfig {
            url: "https://api.example.org/v1".to_string(),
            choice: ModelChoice {
                model: "small".to_string(),
                effort: "low".parse().unwrap(),
            },
        };
        let effort = |args: AiArgs| {
            let ai = ai(Some(&saved), || Ok(None), &args).unwrap().unwrap();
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
            let config = AiConfig {
                url: saved.to_string(),
                choice: ModelChoice {
                    model: "small".to_string(),
                    effort: "low".parse().unwrap(),
                },
            };
            let args = AiArgs {
                ai_url: Some(given.to_string()),
                ..args(None, None)
            };
            let ai = ai(Some(&config), || Ok(project.credentials()?.ai), &args)
                .unwrap()
                .unwrap();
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
