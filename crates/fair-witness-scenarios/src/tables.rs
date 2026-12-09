//! What the runner prints about the runs once they are done.

use std::collections::BTreeMap;
use std::fmt::Write;

use fair_witness_core::review::StepResult;

use crate::report::{Accuracy, Refused, RunOutcome, SetOutcome};
use crate::run::Mode;

/// Names the run of a scenario. `one_each` says that each scenario ran once.
pub(crate) fn label(outcome: &RunOutcome, mode: Mode, one_each: bool) -> String {
    match mode {
        Mode::Fake if one_each => outcome.name.clone(),
        Mode::Fake => format!("{}, run {}", outcome.name, outcome.repeat),
        Mode::Real => format!(
            "{}, {} {}, run {}",
            outcome.name,
            outcome.model,
            outcome.effort.name(),
            outcome.repeat
        ),
    }
}

/// Which runs of the fake model passed. `one_each` says that each scenario ran once.
pub(crate) fn passed(outcomes: &[RunOutcome], one_each: bool) -> String {
    let labels: Vec<String> = outcomes
        .iter()
        .map(|outcome| label(outcome, Mode::Fake, one_each))
        .collect();
    let width = labels
        .iter()
        .map(String::len)
        .chain(["scenario".len()])
        .max()
        .unwrap_or_default();
    let mut text = format!("{:<6}{:<width$}  sets passed\n", "", "scenario");
    for (outcome, label) in outcomes.iter().zip(&labels) {
        let result = if outcome.passed { "pass" } else { "FAIL" };
        let _ = writeln!(
            text,
            "{result:<6}{label:<width$}  {} of {}",
            outcome.sets_passed(),
            outcome.sets.len()
        );
    }
    text
}

/// How often each real model and effort gave the expected verdict, overall and for each change
/// set, and why reviews failed.
pub(crate) fn accuracy(outcomes: &[RunOutcome], accuracy: &[Accuracy]) -> String {
    let mut rows = vec![
        [
            "model",
            "effort",
            "sets",
            "right",
            "wrong",
            "wrong field",
            "failed",
            "settled",
            "accuracy",
            "attempts",
            "tokens in",
            "tokens out",
            "seconds",
        ]
        .map(str::to_string)
        .to_vec(),
    ];
    for row in accuracy {
        rows.push(vec![
            row.model.clone(),
            row.effort.name().to_string(),
            row.sets.to_string(),
            row.correct.to_string(),
            row.wrong.to_string(),
            row.wrong_field.to_string(),
            row.failed.to_string(),
            row.settled.to_string(),
            format!("{:.0}%", row.accuracy * 100.0),
            row.attempts.to_string(),
            row.tokens_in.to_string(),
            row.tokens_out.to_string(),
            format!("{:.1}", row.review_ms as f64 / 1000.0),
        ]);
    }
    let mut text = columns(&rows, 2);
    text.push_str(
        "Attempts are reviews that ended, more than the sets when some went again. A set's last \
         attempt counts, and tokens and seconds are its means per set.\n\n",
    );
    text.push_str(&sets(outcomes, accuracy));
    text.push_str(&failed_reviews(outcomes, "Failed reviews", |set| {
        set.review_failed.iter().map(String::as_str).collect()
    }));
    text.push_str(&failed_reviews(
        outcomes,
        "Attempts that failed before a later outcome",
        |set| {
            set.earlier_attempts
                .iter()
                .map(|attempt| attempt.error.as_str())
                .collect()
        },
    ));
    text
}

/// A change set of a scenario, with how its runs went with each model and effort.
struct SetRow<'a> {
    scenario: &'a str,
    number: usize,
    cells: Vec<SetCell>,
}

/// The runs of a change set with one model and effort.
#[derive(Clone, Default)]
struct SetCell {
    runs: usize,
    right: usize,
    /// The reviews that ended, with a verdict or a failure, and their tokens.
    reviewed: u64,
    tokens_in: u64,
    tokens_out: u64,
    /// The reviews whose length is known, and their milliseconds.
    timed: u64,
    review_ms: u64,
}

impl SetCell {
    /// The means of its tokens in and out and of its seconds, as the accuracy table rounds them.
    fn costs(&self) -> String {
        if self.reviewed == 0 {
            return "-".to_string();
        }
        let mean = |sum: u64, count: u64| (sum + count / 2) / count;
        let seconds = match self.timed {
            0 => "-".to_string(),
            timed => format!("{:.1}", mean(self.review_ms, timed) as f64 / 1000.0),
        };
        format!(
            "{} / {} / {seconds}",
            mean(self.tokens_in, self.reviewed),
            mean(self.tokens_out, self.reviewed)
        )
    }
}

/// How often each change set got the expected verdict from each model and effort, in the order
/// of `accuracy`, and the tokens and seconds a review of it took.
fn sets(outcomes: &[RunOutcome], accuracy: &[Accuracy]) -> String {
    let mut sets: Vec<SetRow> = Vec::new();
    for outcome in outcomes {
        let Some(column) = accuracy
            .iter()
            .position(|row| row.model == outcome.model && row.effort == outcome.effort)
        else {
            continue;
        };
        for (number, set) in (1..).zip(&outcome.sets) {
            let row = sets
                .iter()
                .position(|row| row.scenario == outcome.name && row.number == number);
            let row = row.unwrap_or_else(|| {
                sets.push(SetRow {
                    scenario: &outcome.name,
                    number,
                    cells: vec![SetCell::default(); accuracy.len()],
                });
                sets.len() - 1
            });
            let cell = &mut sets[row].cells[column];
            // As in the accuracy, a settled set was not judged.
            cell.runs += usize::from(set.settled_by.is_none());
            cell.right += usize::from(set.correct == Some(true));
            if set.verdict.is_some() || set.review_failed.is_some() {
                cell.reviewed += 1;
                cell.tokens_in += set.tokens_in;
                cell.tokens_out += set.tokens_out;
            }
            if let Some(ms) = set.review_ms {
                cell.timed += 1;
                cell.review_ms += u64::try_from(ms).unwrap_or(0);
            }
        }
    }
    let mut header = vec!["scenario".to_string(), "set".to_string()];
    header.extend(
        accuracy
            .iter()
            .map(|row| format!("{} {}", row.model, row.effort.name())),
    );
    let table = |cell: fn(&SetCell) -> String| {
        let mut rows = vec![header.clone()];
        for set in &sets {
            let mut row = vec![set.scenario.to_string(), set.number.to_string()];
            row.extend(set.cells.iter().map(cell));
            rows.push(row);
        }
        columns(&rows, 1)
    };
    let mut text = table(|cell| match cell.runs {
        0 => "-".to_string(),
        runs => format!("{} of {runs}", cell.right),
    });
    text.push_str(
        "\nTokens in, tokens out and seconds of the last attempt at each change set, as means per \
         run:\n\n",
    );
    text.push_str(&table(SetCell::costs));
    text
}

/// Reviews of one model and effort that failed with errors alike but for their numbers.
struct Failed<'a> {
    model: String,
    shape: String,
    first: &'a str,
    times: usize,
    alike: bool,
}

/// Why reviews failed, as `errors` gives it for each set under `title`, once for each model, effort
/// and kind of error, such as a wrong API key.
fn failed_reviews<'a>(
    outcomes: &'a [RunOutcome],
    title: &str,
    errors: fn(&'a SetOutcome) -> Vec<&'a str>,
) -> String {
    let mut failed: Vec<Failed> = Vec::new();
    for outcome in outcomes {
        let model = format!("{} {}", outcome.model, outcome.effort.name());
        for error in outcome.sets.iter().flat_map(errors) {
            let shape = without_numbers(error);
            match failed
                .iter_mut()
                .find(|kind| kind.model == model && kind.shape == shape)
            {
                Some(kind) => {
                    kind.times += 1;
                    kind.alike &= kind.first == error;
                }
                None => failed.push(Failed {
                    model: model.clone(),
                    shape,
                    first: error,
                    times: 1,
                    alike: true,
                }),
            }
        }
    }
    let mut text = String::new();
    if !failed.is_empty() {
        let _ = writeln!(text, "\n{title}:");
    }
    for kind in failed {
        let times = match (kind.times, kind.alike) {
            (1, _) => "once".to_string(),
            (times, true) => format!("{times} times"),
            (times, false) => format!("{times} times, such as"),
        };
        let _ = writeln!(text, "  {}, {times}: {}", kind.model, indent(kind.first));
    }
    text
}

/// `error` with each run of digits replaced, so that errors that differ only in a number, such as
/// how long to wait before the next request, count as one.
fn without_numbers(error: &str) -> String {
    let mut shape = String::new();
    for c in error.chars() {
        if !c.is_ascii_digit() {
            shape.push(c);
        } else if !shape.ends_with('#') {
            shape.push('#');
        }
    }
    shape
}

/// How many change sets each pre-filter in shadow mode would clear with each model and effort,
/// and how many of those the scenario expects to contradict the DMP, which the pre-filter would
/// miss.
pub(crate) fn shadow(outcomes: &[RunOutcome]) -> String {
    #[derive(Default)]
    struct Counts {
        sets: usize,
        cleared: usize,
        missed: usize,
        too_large: usize,
    }
    let mut counts: BTreeMap<(&str, &str, &str), Counts> = BTreeMap::new();
    for outcome in outcomes {
        for set in &outcome.sets {
            for (step, result) in &set.shadow {
                let key = (outcome.model.as_str(), outcome.effort.name(), step.as_str());
                let counts = counts.entry(key).or_default();
                counts.sets += 1;
                counts.too_large += usize::from(result.too_large);
                if let StepResult::Decided(verdict) = &result.outcome
                    && !verdict.contradicts
                {
                    counts.cleared += 1;
                    counts.missed += usize::from(set.expected.contradicts);
                }
            }
        }
    }
    if counts.is_empty() {
        return String::new();
    }
    let mut rows = vec![
        [
            "model",
            "effort",
            "pre-filter",
            "sets",
            "cleared",
            "misses",
            "too large",
        ]
        .map(str::to_string)
        .to_vec(),
    ];
    for ((model, effort, step), counts) in counts {
        rows.push(vec![
            model.to_string(),
            effort.to_string(),
            step.to_string(),
            counts.sets.to_string(),
            counts.cleared.to_string(),
            counts.missed.to_string(),
            counts.too_large.to_string(),
        ]);
    }
    let mut text = "\nPre-filters in shadow mode, which changed no review:\n".to_string();
    text.push_str(&columns(&rows, 3));
    text.push_str(
        "A pre-filter clears a set when it would decide that the set does not contradict the \
         DMP. A miss is a cleared set that the scenario expects to contradict the DMP. Too large \
         counts the sets that a pre-filter passed on because a request to Jev would not fit.\n",
    );
    text
}

/// The models and efforts the API refused, with what it said, which did not run.
pub(crate) fn refused(refused: &[Refused]) -> String {
    let mut text = String::new();
    if !refused.is_empty() {
        text.push_str("\nRefused by the API, so not run:\n");
    }
    for refused in refused {
        let _ = writeln!(
            text,
            "  {} {}: {}",
            refused.model,
            refused.effort.name(),
            indent(&refused.error)
        );
    }
    text
}

/// What went wrong in each run that did not go as expected.
pub(crate) fn problems(outcomes: &[RunOutcome], mode: Mode, one_each: bool) -> String {
    let mut text = String::new();
    for outcome in outcomes.iter().filter(|outcome| !outcome.passed) {
        let _ = writeln!(text, "\n{}:", label(outcome, mode, one_each));
        for problem in &outcome.problems {
            let _ = writeln!(text, "  {}", indent(problem));
        }
        for (number, set) in (1..).zip(&outcome.sets) {
            for problem in &set.problems {
                let _ = writeln!(text, "  set {number}: {}", indent(problem));
            }
        }
    }
    text
}

/// `rows` in columns, the first `left` of them aligned left and the others right.
fn columns(rows: &[Vec<String>], left: usize) -> String {
    let count = rows.iter().map(Vec::len).max().unwrap_or_default();
    let widths: Vec<usize> = (0..count)
        .map(|column| {
            rows.iter()
                .filter_map(|row| row.get(column))
                .map(String::len)
                .max()
                .unwrap_or_default()
        })
        .collect();
    let mut text = String::new();
    for row in rows {
        let cells: Vec<String> = row
            .iter()
            .zip(&widths)
            .enumerate()
            .map(|(column, (cell, &width))| {
                if column < left {
                    format!("{cell:<width$}")
                } else {
                    format!("{cell:>width$}")
                }
            })
            .collect();
        let _ = writeln!(text, "{}", cells.join("  ").trim_end());
    }
    text
}

/// Indents the lines after the first of a problem, such as the output of a failed script, under
/// it.
fn indent(problem: &str) -> String {
    let lines: Vec<&str> = problem.trim_end().lines().map(str::trim_end).collect();
    lines.join("\n    ")
}

#[cfg(test)]
mod tests {
    use fair_witness_core::model::ModelChoice;
    use fair_witness_core::project::AiConfig;
    use serde_json::json;

    use super::*;
    use crate::fixtures::{expected, record, review, review_failed, scenario, verdict};
    use crate::report::{self, Refused, judge};
    use crate::run::{Model, Ran};

    #[test]
    fn counts_the_sets_each_shadow_pre_filter_would_clear_and_the_contradictions_it_would_miss() {
        let notes = scenario(
            "notes-and-names",
            vec![
                expected(None, false, None),
                expected(None, true, Some("dataset[0].personal_data")),
                expected(None, false, None),
                expected(None, false, None),
            ],
        );
        let shadowed_by = |step: &str, set: usize, outcome: serde_json::Value, details| {
            let mut event = json!({
                "event": "step", "set": set, "step": step, "shadow": true,
                "outcome": outcome, "elapsed_ms": 0
            });
            if let Some(details) = details {
                event["details"] = details;
            }
            record(event)
        };
        let shadowed = |set, outcome| shadowed_by("file-types", set, outcome, None);
        let jev_set = |set, outcome, request_bytes| {
            let details = json!({ "jev_set": {
                "threshold": 0.9, "request_bytes": request_bytes, "retries": 0
            } });
            shadowed_by("jev-set", set, outcome, Some(details))
        };
        let passed_on = json!({ "undecided": { "finding": "Too large." } });
        let cleared = json!({ "decided": { "contradicts": false, "explanation": "Notes." } });
        let mut records = Vec::new();
        for set in 1..=4 {
            let mut review = review(set, 0, 1, (1, 1), verdict(set == 2, None));
            let outcome = match set {
                1 | 2 => cleared.clone(),
                3 => json!({ "undecided": { "finding": "a.csv is not a note" } }),
                _ => json!({ "failed": "down" }),
            };
            review.insert(2, shadowed(set, outcome));
            records.extend(review);
        }
        // Passed on as too large, and cleared.
        records.push(jev_set(1, passed_on.clone(), 40_000));
        records.push(jev_set(2, cleared.clone(), 2_000));
        let unasked = json!({ "jev_files": { "threshold": 0.9, "files": [
            { "change": { "created": "a.csv" }, "read": "text" },
            {
                "change": { "created": "b.csv" },
                "read": "text",
                "unasked": { "too_large": { "bytes": 40000 } }
            }
        ] } });
        records.push(shadowed_by("jev-files", 3, passed_on, Some(unasked)));
        // A later attempt at set 2 counts for nothing, since a deciding pre-filter would have
        // ended the review at the first.
        records.push(shadowed(2, json!({ "failed": "down" })));
        // The model's own step is no shadow step.
        records.push(record(json!({
            "event": "step", "set": 1, "step": "model", "outcome": cleared, "elapsed_ms": 1
        })));
        let ran = Ran {
            records,
            error: None,
        };

        let outcome = judge(&notes, &Model::Fake, 1, &ran);

        assert_eq!(
            serde_json::to_value(&outcome.sets[2].shadow).unwrap(),
            json!({
                "file-types": { "undecided": { "finding": "a.csv is not a note" } },
                "jev-files": { "undecided": { "finding": "Too large." }, "too_large": true }
            })
        );
        assert_eq!(
            shadow(&[outcome]),
            "
Pre-filters in shadow mode, which changed no review:
model  effort   pre-filter  sets  cleared  misses  too large
fake   default  file-types     4        2       1          0
fake   default  jev-files      1        0       0          1
fake   default  jev-set        2        1       1          1
A pre-filter clears a set when it would decide that the set does not contradict the DMP. A miss is a cleared set that the scenario expects to contradict the DMP. Too large counts the sets that a pre-filter passed on because a request to Jev would not fit.
"
        );
    }

    #[test]
    fn shows_the_accuracy_of_each_model_and_of_each_change_set() {
        let notes = scenario("notes", vec![expected(None, false, None)]);
        let patients = scenario(
            "clinic-export",
            vec![
                expected(None, false, None),
                expected(None, true, Some("dataset[0].personal_data")),
            ],
        );
        let model = |name: &str, effort: &str| {
            Model::Real(AiConfig {
                url: "https://api.example.org/v1".to_string(),
                choice: ModelChoice {
                    model: name.to_string(),
                    effort: effort.parse().unwrap(),
                },
            })
        };
        let (large, small) = (model("large", "high"), model("small", "default"));
        let ran = |reviews: Vec<Vec<_>>| Ran {
            records: reviews.concat(),
            error: None,
        };
        let right = verdict(true, Some("dataset[0].personal_data"));
        let outcomes = [
            judge(
                &notes,
                &large,
                1,
                &ran(vec![review(1, 0, 3, (900, 40), verdict(true, None))]),
            ),
            judge(
                &patients,
                &large,
                1,
                &ran(vec![
                    review(1, 0, 2, (1000, 50), verdict(false, None)),
                    review(2, 2, 6, (1400, 70), right),
                ]),
            ),
            judge(
                &notes,
                &small,
                1,
                &ran(vec![review(
                    1,
                    0,
                    1,
                    (800, 10),
                    review_failed("429, retry after 3s"),
                )]),
            ),
            judge(
                &patients,
                &small,
                1,
                &ran(vec![
                    review(1, 0, 1, (800, 10), review_failed("429, retry after 12s")),
                    review(2, 1, 2, (800, 10), verdict(true, Some("dataset[0].title"))),
                ]),
            ),
        ];

        assert_eq!(
            accuracy(&outcomes, &report::accuracy(&outcomes)),
            "\
model  effort   sets  right  wrong  wrong field  failed  settled  accuracy  attempts  tokens in  tokens out  seconds
large  high        3      2      1            0       0        0       67%         3       1100          53      3.0
small  default     3      0      0            1       2        0        0%         3        800          10      1.0
Attempts are reviews that ended, more than the sets when some went again. A set's last attempt counts, and tokens and seconds are its means per set.

scenario       set  large high  small default
notes            1      0 of 1         0 of 1
clinic-export    1      1 of 1         0 of 1
clinic-export    2      1 of 1         0 of 1

Tokens in, tokens out and seconds of the last attempt at each change set, as means per run:

scenario       set       large high   small default
notes            1   900 / 40 / 3.0  800 / 10 / 1.0
clinic-export    1  1000 / 50 / 2.0  800 / 10 / 1.0
clinic-export    2  1400 / 70 / 4.0  800 / 10 / 1.0

Failed reviews:
  small default, 2 times, such as: 429, retry after 3s
"
        );
    }

    #[test]
    fn lists_the_attempts_that_failed_before_a_set_got_its_verdict_apart_from_failed_reviews() {
        let notes = scenario(
            "notes",
            vec![expected(None, false, None), expected(None, false, None)],
        );
        let large = Model::Real(AiConfig {
            url: "https://api.example.org/v1".to_string(),
            choice: ModelChoice {
                model: "large".to_string(),
                effort: "high".parse().unwrap(),
            },
        });
        let mut records = review(1, 0, 1, (0, 0), review_failed("429, retry after 3600s"));
        records.extend(review(1, 2, 3, (800, 10), verdict(false, None)).split_off(1));
        records.extend(review(2, 3, 4, (0, 0), review_failed("401, wrong key")));
        let ran = Ran {
            records,
            error: None,
        };
        let outcomes = [judge(&notes, &large, 1, &ran)];

        assert_eq!(
            accuracy(&outcomes, &report::accuracy(&outcomes)),
            "\
model  effort  sets  right  wrong  wrong field  failed  settled  accuracy  attempts  tokens in  tokens out  seconds
large  high       2      1      0            0       1        0       50%         3        400           5      1.0
Attempts are reviews that ended, more than the sets when some went again. A set's last attempt counts, and tokens and seconds are its means per set.

scenario  set  large high
notes       1      1 of 1
notes       2      0 of 1

Tokens in, tokens out and seconds of the last attempt at each change set, as means per run:

scenario  set      large high
notes       1  800 / 10 / 1.0
notes       2     0 / 0 / 1.0

Failed reviews:
  large high, once: 401, wrong key

Attempts that failed before a later outcome:
  large high, once: 429, retry after 3600s
"
        );
    }

    #[test]
    fn leaves_a_settled_set_out_of_how_often_a_set_got_it_right() {
        let notes = scenario(
            "notes",
            vec![expected(None, false, None), expected(None, false, None)],
        );
        let large = Model::Real(AiConfig {
            url: "https://api.example.org/v1".to_string(),
            choice: ModelChoice {
                model: "large".to_string(),
                effort: "high".parse().unwrap(),
            },
        });
        let settled = {
            let mut records = review(1, 0, 1, (0, 0), review_failed("down"));
            records.extend(review(2, 1, 2, (1, 1), verdict(false, None)));
            records.push(record(json!({ "event": "settled", "set": 1, "by": 2 })));
            Ran {
                records,
                error: None,
            }
        };
        let both = {
            let mut records = review(1, 0, 1, (1, 1), verdict(false, None));
            records.extend(review(2, 1, 2, (1, 1), verdict(false, None)));
            Ran {
                records,
                error: None,
            }
        };
        let once = [judge(&notes, &large, 1, &settled)];
        let twice = [
            judge(&notes, &large, 1, &settled),
            judge(&notes, &large, 2, &both),
        ];

        let rows = |outcomes: &[RunOutcome]| -> Vec<String> {
            sets(outcomes, &report::accuracy(outcomes))
                .lines()
                .skip(1)
                .take(2)
                .map(str::to_string)
                .collect()
        };

        assert_eq!(
            rows(&once),
            ["notes       1           -", "notes       2      1 of 1"]
        );
        assert_eq!(
            rows(&twice),
            ["notes       1      1 of 1", "notes       2      2 of 2"]
        );
    }

    #[test]
    fn lists_what_the_api_said_of_each_model_and_effort_it_refused() {
        let refused = [Refused {
            model: "qwen-3.8-27b".to_string(),
            effort: "high".parse().unwrap(),
            error: "Unexpected reasoning effort high.\nAvailable Model Group Fallbacks=None"
                .to_string(),
        }];

        assert_eq!(
            super::refused(&refused),
            "
Refused by the API, so not run:
  qwen-3.8-27b high: Unexpected reasoning effort high.
    Available Model Group Fallbacks=None
"
        );
    }
}
