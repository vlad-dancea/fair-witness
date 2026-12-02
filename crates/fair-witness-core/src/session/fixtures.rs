use super::{Event, Record};
use crate::review::Trace;

pub(super) fn describe(event: &Event) -> String {
    match event {
        Event::Changes {
            set,
            changes,
            since_last_run: false,
        } => format!("#{set} changes {changes:?}"),
        Event::Changes { set, changes, .. } => {
            format!("#{set} changes since the last run {changes:?}")
        }
        Event::Reviewing { set } => format!("#{set} reviewing"),
        Event::Trace { set, trace } => match trace {
            Trace::DmpVersion(version) => {
                format!("#{set} DMP {:?} {}", version.origin, version.hash)
            }
            Trace::Setup { dmp, .. } => format!("#{set} setup with DMP {dmp}"),
            Trace::Model(choice) => format!("#{set} model {}", choice.model),
            Trace::Prompt(text) => {
                format!("#{set} prompt {}", text.lines().nth(1).unwrap_or(""))
            }
            Trace::Sent(text) => format!("#{set} sent {text}"),
            Trace::Request { turn } => format!("#{set} request {turn}"),
            Trace::RateLimited { turn, wait_ms, .. } => {
                format!("#{set} request {turn} waits {wait_ms} ms")
            }
            Trace::Retrying {
                turn, wait_ms, why, ..
            } => format!("#{set} request {turn} waits {wait_ms} ms: {why}"),
            Trace::EffortNotAllowed { turn, .. } => {
                format!("#{set} request {turn} goes again with allowed_openai_params")
            }
            Trace::Reply { turn, calls, .. } => format!("#{set} reply {turn}: {}", calls[0].0),
            Trace::ToolResult { name, output, .. } => format!("#{set} {name}: {output}"),
            Trace::Failed(e) => format!("#{set} failed: {e}"),
        },
        Event::Verdict { set, verdict } => format!(
            "#{set} verdict: contradicts {} ({:?}): {}",
            verdict.contradicts, verdict.dmp_field, verdict.explanation
        ),
        Event::ReviewFailed {
            set,
            error,
            attempt,
            retry_in_ms,
        } => match retry_in_ms {
            Some(wait) => {
                format!("#{set} attempt {attempt} failed, again in {wait} ms: {error}")
            }
            None => format!("#{set} attempt {attempt} failed, no more by itself: {error}"),
        },
        Event::Settled { set, by } => format!("#{set} settled by #{by}"),
        Event::WatchErrors { set, errors } => format!("#{set} watch errors: {errors:?}"),
        Event::WatchStopped { error } => format!("watching stopped: {error}"),
        Event::LogStopped { error } => format!("log stopped: {error}"),
        Event::StateProblem { error } => format!("state problem: {error}"),
        Event::DmpStatus {
            status,
            version,
            warning,
        } => format!(
            "DMP {:?} {}: {status} {warning:?}",
            version.origin, version.hash
        ),
    }
}

pub(super) fn descriptions(records: &[Record]) -> Vec<String> {
    records
        .iter()
        .map(|record| describe(&record.event))
        .collect()
}
