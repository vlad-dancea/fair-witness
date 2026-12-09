//! The model that `run` and `replay` check changes with: its flags, the API and key they name and
//! the check that the API takes the model.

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
        hide = true,
        value_enum,
        value_name = "STEP",
        help = "Run this pre-filter in shadow mode, which logs what it would \
                decide and changes no review, for a study; repeat for more"
    )]
    pub(super) shadow: Vec<Shadowed>,
    #[arg(
        long,
        hide = true,
        env = "FAIR_WITNESS_JEV_URL",
        value_name = "URL",
        help = "Base URL of OpenRouter's System One API, or of a proxy in front of it, for \
                --shadow jev-set and --shadow jev-files"
    )]
    pub(super) jev_url: Option<String>,
    #[arg(
        long,
        hide = true,
        env = "FAIR_WITNESS_JEV_API_KEY",
        hide_env_values = true,
        help = "API key for the API at --jev-url, if it needs one"
    )]
    pub(super) jev_api_key: Option<String>,
}

/// A pre-filter that `--shadow` runs, by the name its `Step` gives the log.
#[derive(Clone, Copy, PartialEq, Debug, clap::ValueEnum)]
pub(super) enum Shadowed {
    FileTypes,
    JevSet,
    JevFiles,
}

impl AiArgs {
    /// The pre-filters that `--shadow` asks for, each in shadow mode.
    pub(super) fn pre_filters(&self) -> Result<Vec<PreFilter>> {
        self.shadow
            .iter()
            .map(|shadowed| {
                let step: Arc<dyn Step> = match shadowed {
                    Shadowed::FileTypes => Arc::new(FileTypes),
                    Shadowed::JevSet => Arc::new(JevSet::new(self.jev()?)),
                    Shadowed::JevFiles => Arc::new(JevFiles::new(self.jev()?)),
                };
                Ok(PreFilter::Shadow(step))
            })
            .collect()
    }

    fn jev(&self) -> Result<Jev> {
        let Some(url) = &self.jev_url else {
            bail!(
                "--shadow jev-set and --shadow jev-files need --jev-url, the base URL of \
                 OpenRouter's System One API, such as https://openrouter.ai/api/v1"
            );
        };
        Jev::new(WebUrl::parse(url)?, self.jev_api_key.clone())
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

    fn args(model: Option<&str>, effort: Option<&str>) -> AiArgs {
        AiArgs {
            ai_url: None,
            api_key: None,
            model: model.map(str::to_string),
            effort: effort.map(|name| name.parse().unwrap()),
            skip_model_check: false,
            retry_wait_ms: None,
            shadow: Vec::new(),
            jev_url: None,
            jev_api_key: None,
        }
    }

    #[test]
    fn names_each_shadowed_pre_filter_as_its_step_does() {
        use clap::ValueEnum;

        for shadowed in Shadowed::value_variants() {
            let name = shadowed.to_possible_value().unwrap().get_name().to_string();
            let args = AiArgs {
                shadow: vec![*shadowed],
                jev_url: Some("http://127.0.0.1:8412/api/v1".to_string()),
                ..args(None, None)
            };
            let pre_filters = args.pre_filters().unwrap();
            assert_eq!(pre_filters[0].step().name(), name);
            assert!(pre_filters[0].is_shadow());
        }
    }

    #[test]
    fn asks_for_jev_s_address_with_the_jev_step() {
        let args = AiArgs {
            shadow: vec![Shadowed::FileTypes, Shadowed::JevFiles],
            ..args(None, None)
        };

        assert_eq!(
            args.pre_filters().err().unwrap().to_string(),
            "--shadow jev-set and --shadow jev-files need --jev-url, the base URL of \
             OpenRouter's System One API, such as https://openrouter.ai/api/v1"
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
