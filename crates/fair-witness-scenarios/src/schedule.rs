//! The order the runs go in and how many go at once.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, PoisonError};
use std::thread;

use anyhow::Result;

use crate::interrupt;
use crate::output::Output;
use crate::report;
use crate::run::{self, Mode, Model, Settings};
use crate::scenario::{Kind, Scenario};
use crate::tables;

/// A run of a scenario with a model, the how-manyth with it.
pub(crate) struct Job<'a> {
    scenario: &'a Scenario,
    model: &'a Model,
    repeat: usize,
    /// Where its outcome goes among the others, which are by model, then scenario, then repeat.
    place: usize,
}

/// The runs of every scenario with every model `repeats` times, in the order they start.
pub(crate) fn plan<'a>(
    scenarios: &'a [Scenario],
    models: &'a [Model],
    repeats: usize,
) -> Vec<Job<'a>> {
    let mut jobs = Vec::new();
    for repeat in 1..=repeats {
        for (scenario_index, scenario) in scenarios.iter().enumerate() {
            for (model_index, model) in taking_turns(models) {
                jobs.push(Job {
                    scenario,
                    model,
                    repeat,
                    place: (model_index * scenarios.len() + scenario_index) * repeats + repeat - 1,
                });
            }
        }
    }
    jobs
}

/// Orders fake-model jobs so the longer realistic scenarios start first, without changing where
/// each outcome appears in the report (`place`).
pub(crate) fn realistic_first(jobs: &mut [Job<'_>]) {
    jobs.sort_by_key(|job| job.scenario.kind != Kind::Realistic);
}

/// The models with their places in `models`, in the order their runs take turns: each model at
/// its first effort, then each at its second and so on, since an API limits how often each model
/// may be asked.
fn taking_turns(models: &[Model]) -> Vec<(usize, &Model)> {
    let mut order: Vec<(usize, usize, &Model)> = models
        .iter()
        .enumerate()
        .map(|(index, model)| {
            let before = models[..index]
                .iter()
                .filter(|other| other.name() == model.name())
                .count();
            (before, index, model)
        })
        .collect();
    order.sort_by_key(|(before, index, _)| (*before, *index));
    order
        .into_iter()
        .map(|(_, index, model)| (index, model))
        .collect()
}

/// Runs `jobs` in their order, `at_once` at a time, and saves how each went with its events in
/// `output` as it ends. In real mode, says on stderr when each one ends, since a real model takes
/// a while. Once a run cannot be saved, no other starts.
pub(crate) fn run_all(
    jobs: &[Job],
    settings: &Settings,
    at_once: usize,
    mode: Mode,
    output: &Mutex<Output>,
) -> Result<()> {
    let next = AtomicUsize::new(0);
    let ended = AtomicUsize::new(0);
    let failed = Mutex::new(None);
    thread::scope(|scope| {
        for _ in 0..at_once.min(jobs.len()) {
            scope.spawn(|| {
                loop {
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    let Some(job) = jobs.get(index) else {
                        return;
                    };
                    let ran = run::run(job.scenario, job.model, settings);
                    if !interrupt::run_ended() {
                        return;
                    }
                    let outcome = report::judge(job.scenario, job.model, job.repeat, &ran);
                    let how = (mode == Mode::Real).then(|| {
                        format!(
                            "{}: {} of {} right{}",
                            tables::label(&outcome, Mode::Real, false),
                            outcome.sets_correct(),
                            outcome.sets.len(),
                            if outcome.passed {
                                ""
                            } else {
                                ", with problems"
                            }
                        )
                    });
                    let saved = output.lock().unwrap_or_else(PoisonError::into_inner).save(
                        job.place,
                        outcome,
                        &ran.records,
                    );
                    interrupt::run_saved();
                    if let Err(e) = saved {
                        next.store(jobs.len(), Ordering::Relaxed);
                        failed.lock().unwrap().get_or_insert(e);
                    }
                    // Said once the run is saved and the output unlocked, so that a stderr that
                    // blocks neither keeps the run from being saved nor holds up a signal.
                    if let Some(how) = how {
                        let ended = ended.fetch_add(1, Ordering::Relaxed) + 1;
                        eprintln!("{ended}/{} {how}", jobs.len());
                    }
                }
            });
        }
    });
    match failed.into_inner().unwrap() {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use fair_witness_core::model::ModelChoice;
    use fair_witness_core::project::AiConfig;

    use super::*;

    #[test]
    fn takes_turns_between_the_models_before_the_efforts() {
        let model = |name: &str, effort: &str| {
            Model::Real(AiConfig {
                url: "https://models.example.org/v1".to_string(),
                choice: ModelChoice {
                    model: name.to_string(),
                    effort: effort.parse().unwrap(),
                },
            })
        };
        let models = [
            model("large", "default"),
            model("large", "low"),
            model("small", "default"),
            model("small", "low"),
        ];

        let order: Vec<usize> = taking_turns(&models)
            .into_iter()
            .map(|(index, _)| index)
            .collect();

        assert_eq!(order, [0, 2, 1, 3]);
    }

    #[test]
    fn starts_realistic_scenarios_first_while_keeping_report_order() {
        let scenario = |name: &str, kind: Kind| Scenario {
            name: name.to_string(),
            kind,
            dir: std::path::PathBuf::from(name),
            description: String::new(),
            sets: Vec::new(),
        };
        let scenarios = [
            scenario("edge-a", Kind::EdgeCase),
            scenario("edge-b", Kind::EdgeCase),
            scenario("real-a", Kind::Realistic),
            scenario("real-b", Kind::Realistic),
        ];
        let models = [Model::Fake];

        let mut jobs = plan(&scenarios, &models, 1);
        realistic_first(&mut jobs);

        let names: Vec<&str> = jobs.iter().map(|job| job.scenario.name.as_str()).collect();
        let places: Vec<usize> = jobs.iter().map(|job| job.place).collect();
        assert_eq!(names, ["real-a", "real-b", "edge-a", "edge-b"]);
        assert_eq!(places, [2, 3, 0, 1]);
    }
}
