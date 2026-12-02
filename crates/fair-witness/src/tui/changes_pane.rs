use std::time::Instant;

use fair_witness_core::session::Event;
use fair_witness_core::watcher::{self, Kind, Listed};
use ratatui::style::{Color, Modifier, Stylize};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

use super::app::{TICK, next_attempt};
use super::wrap::wrap;

const SPINNER: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
/// Leads a verdict, pointing from the changes above it to the result.
const RESULT_ARROW: &str = " ↳ ";
/// An explicit green: terminal themes often remap the ANSI one.
const IN_LINE_GREEN: Color = Color::Rgb(0x6c, 0xc6, 0x44);
/// Oldest lines go first once the pane holds this many, so a long session does not slow down
/// drawing.
const MAX_LINES: usize = 1_000;

/// A line in the changes pane.
enum ChangesLine {
    /// Something that belongs to no change set, such as a warning.
    Note(Line<'static>),
    /// A changed file, with the number of its change set at the right edge.
    Change { line: Line<'static>, set: usize },
    /// What the review of a set came to, which wraps under the text after its arrow.
    Verdict { line: Line<'static>, set: usize },
}

impl ChangesLine {
    fn verdict(set: usize, spans: Vec<Span<'static>>) -> Self {
        let mut line = vec![Span::raw(RESULT_ARROW)];
        line.extend(spans);
        Self::Verdict {
            line: Line::from(line),
            set,
        }
    }

    fn set(&self) -> Option<usize> {
        match self {
            Self::Note(_) => None,
            Self::Change { set, .. } | Self::Verdict { set, .. } => Some(*set),
        }
    }

    fn render(&self, width: usize) -> Vec<Line<'static>> {
        match self {
            Self::Note(line) => vec![line.clone()],
            Self::Change { line, set } => {
                let tag = format!("#{set}");
                let used = line.width() + tag.len();
                let gap = if used < width { width - used } else { 1 };
                let mut line = line.clone();
                line.push_span(Span::raw(" ".repeat(gap)));
                line.push_span(tag.add_modifier(Modifier::DIM));
                vec![line]
            }
            Self::Verdict { line, .. } => wrap(line, width, RESULT_ARROW.width()),
        }
    }
}

/// The change set under review, and since when.
struct Review {
    set: usize,
    since: Instant,
}

/// The rows of the pane at `width`, and the row each line starts at, kept until a line is added
/// or dropped.
struct Rendered {
    width: usize,
    rows: Vec<Line<'static>>,
    starts: Vec<usize>,
}

/// The pane that lists the changed files by change set, each set followed by what its review came
/// to.
pub struct ChangesPane {
    lines: Vec<ChangesLine>,
    /// Whether the oldest lines were dropped.
    dropped: bool,
    rendered: Option<Rendered>,
    reviewing: Option<Review>,
    /// Whether a set with no attempts left comes back at the next start.
    comes_back: bool,
}

impl ChangesPane {
    pub fn new(comes_back: bool) -> Self {
        Self {
            lines: Vec::new(),
            dropped: false,
            rendered: None,
            reviewing: None,
            comes_back,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.lines.is_empty()
    }

    /// Adds a line that belongs to no change set.
    pub fn note(&mut self, line: impl Into<Line<'static>>) {
        self.push(ChangesLine::Note(line.into()));
    }

    /// Ends the review in progress, since watching stopped, and says why.
    pub fn stop(&mut self, why: String) {
        self.reviewing = None;
        self.note(why.red());
    }

    /// Shows what `event` says about the changes and their reviews, and leaves the rest to the
    /// header and the debug pane.
    pub fn apply(&mut self, event: Event) {
        match event {
            Event::Changes {
                set,
                changes,
                since_last_run,
            } => {
                if since_last_run {
                    let line = Line::from("since the last run:".add_modifier(Modifier::DIM));
                    self.push(ChangesLine::Change { line, set });
                }
                for listed in watcher::summarize(&changes) {
                    let line = change_line(&listed);
                    self.push(ChangesLine::Change { line, set });
                }
            }
            Event::Reviewing { set } => {
                self.drop_verdict(set);
                self.reviewing = Some(Review {
                    set,
                    since: Instant::now(),
                });
            }
            Event::Verdict { set, verdict } if verdict.contradicts => {
                let field = verdict
                    .dmp_field
                    .map(|field| format!(" ({field})"))
                    .unwrap_or_default();
                self.add_verdict(
                    set,
                    vec![
                        format!("contradicts the DMP{field}:").red().bold(),
                        Span::raw(format!(" {}", verdict.explanation)),
                    ],
                );
            }
            Event::Verdict { set, verdict } => self.add_verdict(
                set,
                vec![
                    "in line with the DMP:".fg(IN_LINE_GREEN),
                    Span::raw(format!(" {}", verdict.explanation)),
                ],
            ),
            Event::ReviewFailed {
                set,
                error,
                retry_in_ms,
                ..
            } => {
                let next = next_attempt(retry_in_ms, self.comes_back);
                self.add_verdict(set, vec![format!("review failed, {next}: {error}").red()]);
            }
            Event::Settled { set, by } => self.add_verdict(
                set,
                vec![
                    format!("covered by the verdict on #{by}, so not checked on its own.")
                        .add_modifier(Modifier::DIM),
                ],
            ),
            Event::WatchErrors { errors, .. } => {
                for e in errors {
                    self.note(format!("watch error: {e}").red());
                }
            }
            Event::LogStopped { error } => {
                self.note(format!("stopped writing the log in .fair-witness/log/: {error}").red());
            }
            Event::StateProblem { error } => self.note(error.yellow()),
            Event::Trace { .. } | Event::DmpStatus { .. } | Event::WatchStopped { .. } => {}
        }
    }

    fn push(&mut self, line: ChangesLine) {
        self.make_room();
        self.lines.push(line);
    }

    /// Puts the verdict of `set` under the set's changes, above the sets that came while it
    /// was reviewed, in place of what an earlier attempt came to.
    fn add_verdict(&mut self, set: usize, spans: Vec<Span<'static>>) {
        self.reviewing = None;
        self.drop_verdict(set);
        self.make_room();
        let end = self.end_of(set);
        self.lines.insert(end, ChangesLine::verdict(set, spans));
    }

    fn drop_verdict(&mut self, set: usize) {
        self.lines
            .retain(|line| !matches!(line, ChangesLine::Verdict { set: of, .. } if *of == set));
        self.rendered = None;
    }

    /// Drops the oldest line when the pane is full, before a line is added, so that the new one
    /// stays even when it goes first, as the verdict of a set whose lines were dropped does.
    fn make_room(&mut self) {
        if self.lines.len() >= MAX_LINES {
            self.lines.drain(..=self.lines.len() - MAX_LINES);
            self.dropped = true;
        }
        self.rendered = None;
    }

    /// Where the lines of change set `set` end in the pane. A set without lines, such as one
    /// whose lines were dropped, ends where the next set starts, or at the end of the pane.
    fn end_of(&self, set: usize) -> usize {
        match self.lines.iter().rposition(|line| line.set() == Some(set)) {
            Some(last) => last + 1,
            None => self
                .lines
                .iter()
                .position(|line| line.set().is_some_and(|other| other > set))
                .unwrap_or(self.lines.len()),
        }
    }

    /// The rows of the pane at `width`, with a spinner under the set being reviewed.
    pub fn rows(&mut self, width: usize) -> Vec<Line<'static>> {
        if self.rendered.as_ref().is_none_or(|r| r.width != width) {
            let mut rows = Vec::new();
            if self.dropped {
                rows.push(Line::from(
                    "Older lines are no longer shown.".add_modifier(Modifier::DIM),
                ));
            }
            let mut starts = Vec::new();
            for line in &self.lines {
                starts.push(rows.len());
                rows.extend(line.render(width));
            }
            starts.push(rows.len());
            self.rendered = Some(Rendered {
                width,
                rows,
                starts,
            });
        }
        let rendered = self.rendered.as_ref().expect("rendered above");
        let mut rows = rendered.rows.clone();
        if let Some(Review { set, since }) = self.reviewing {
            let spinner_row = rendered.starts[self.end_of(set)];
            let elapsed = since.elapsed();
            let frame = SPINNER[(elapsed.as_millis() / TICK.as_millis()) as usize % SPINNER.len()];
            let spinner = Line::from(vec![
                format!("  {frame} ").cyan(),
                format!("checking against the DMP… {}s", elapsed.as_secs())
                    .add_modifier(Modifier::DIM),
            ]);
            rows.insert(spinner_row, spinner);
        }
        rows
    }
}

fn change_line(listed: &Listed) -> Line<'static> {
    let kind = listed.kind();
    let color = match kind {
        Kind::Created => Color::Green,
        Kind::Changed => Color::Blue,
        Kind::Renamed => Color::Yellow,
        Kind::Deleted => Color::Red,
    };
    Line::from(vec![
        format!("{}:", kind.verb()).fg(color),
        Span::raw(format!(" {}", listed.describe())),
    ])
}

#[cfg(test)]
mod tests {
    use fair_witness_core::review::Verdict;
    use fair_witness_core::watcher::Change;

    use super::*;

    fn text(line: &Line) -> String {
        line.spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect()
    }

    /// The rows of `pane` at `width`, with the spinner's frame and seconds left out.
    fn rows(pane: &mut ChangesPane, width: usize) -> Vec<String> {
        pane.rows(width)
            .iter()
            .map(text)
            .map(|row| match row.contains("checking against the DMP") {
                true => "spinner".to_string(),
                false => row,
            })
            .collect()
    }

    fn created(set: usize, file: &str) -> Event {
        Event::Changes {
            set,
            changes: vec![Change::Created(file.into())],
            since_last_run: false,
        }
    }

    fn in_line(set: usize, explanation: &str) -> Event {
        Event::Verdict {
            set,
            verdict: Verdict {
                contradicts: false,
                dmp_field: None,
                explanation: explanation.to_string(),
            },
        }
    }

    #[test]
    fn puts_the_change_set_at_the_right_edge() {
        let line = ChangesLine::Change {
            line: Line::from("created: a.csv"),
            set: 3,
        };
        assert_eq!(text(&line.render(20)[0]), "created: a.csv    #3");
    }

    #[test]
    fn puts_the_change_set_after_text_too_long_for_the_row() {
        let line = ChangesLine::Change {
            line: Line::from("created: data/raw/a.csv"),
            set: 12,
        };
        assert_eq!(text(&line.render(20)[0]), "created: data/raw/a.csv #12");
    }

    #[test]
    fn indents_the_rest_of_a_verdict_under_its_text() {
        let line = ChangesLine::verdict(
            1,
            vec![
                "in line:".green(),
                Span::raw(" the file is fine and verylongwordhere"),
            ],
        );
        let rows: Vec<String> = line.render(16).iter().map(text).collect();
        assert_eq!(
            rows,
            [
                " ↳ in line: the",
                "   file is fine",
                "   and",
                "   verylongwordh",
                "   ere"
            ]
        );
    }

    #[test]
    fn puts_each_verdict_under_its_set_when_later_sets_came_during_the_review() {
        let mut pane = ChangesPane::new(true);
        let mut apply = |event| {
            pane.apply(event);
            rows(&mut pane, 40)
        };
        apply(created(1, "results.csv"));
        apply(Event::Reviewing { set: 1 });
        apply(Event::Changes {
            set: 2,
            changes: vec![Change::Changed("results.csv".into())],
            since_last_run: false,
        });
        let reviewing_the_first = apply(Event::Changes {
            set: 3,
            changes: vec![Change::Deleted("results.csv".into())],
            since_last_run: false,
        });
        apply(in_line(1, "Results."));
        let reviewing_the_second = apply(Event::Reviewing { set: 2 });

        assert_eq!(
            reviewing_the_first,
            [
                "created: results.csv                  #1",
                "spinner",
                "changed: results.csv                  #2",
                "deleted: results.csv                  #3",
            ]
        );
        assert_eq!(
            reviewing_the_second,
            [
                "created: results.csv                  #1",
                " ↳ in line with the DMP: Results.",
                "changed: results.csv                  #2",
                "spinner",
                "deleted: results.csv                  #3",
            ]
        );
    }

    #[test]
    fn keeps_the_latest_lines_and_the_verdicts_of_sets_it_dropped() {
        let mut pane = ChangesPane::new(true);
        let top = |pane: &mut ChangesPane| rows(pane, 40)[..3].to_vec();
        pane.apply(created(1, "1.csv"));
        pane.apply(Event::Reviewing { set: 1 });
        for set in 2..=MAX_LINES + 1 {
            pane.apply(created(set, &format!("{set}.csv")));
        }
        let reviewing = top(&mut pane);
        pane.apply(in_line(1, "Results."));

        assert_eq!(pane.lines.len(), MAX_LINES);
        assert_eq!(
            reviewing,
            [
                "Older lines are no longer shown.",
                "spinner",
                "created: 2.csv                        #2",
            ]
        );
        assert_eq!(
            top(&mut pane),
            [
                "Older lines are no longer shown.",
                " ↳ in line with the DMP: Results.",
                "created: 3.csv                        #3",
            ]
        );
    }

    #[test]
    fn shows_only_what_the_last_attempt_at_a_set_came_to() {
        let mut pane = ChangesPane::new(true);
        let mut apply = |event| {
            pane.apply(event);
            rows(&mut pane, 80)
        };
        let failed = |attempt, retry_in_ms| Event::ReviewFailed {
            set: 1,
            error: "the API is down".to_string(),
            attempt,
            retry_in_ms,
        };
        let created_first = format!("{:<78}#1", "created: results.csv");
        let later = format!("{:<78}#2", "created: notes.txt");

        apply(created(1, "results.csv"));
        apply(Event::Reviewing { set: 1 });
        let waiting = apply(failed(1, Some(60_000)));
        apply(created(2, "notes.txt"));
        apply(Event::Reviewing { set: 2 });
        apply(in_line(2, "Notes."));
        let again = apply(Event::Reviewing { set: 1 });
        let given_up = apply(failed(6, None));
        let settled = apply(Event::Settled { set: 1, by: 2 });

        assert_eq!(
            waiting,
            [
                created_first.clone(),
                " ↳ review failed, trying again in 60 s: the API is down".to_string(),
            ]
        );
        assert_eq!(
            again,
            [
                created_first.clone(),
                "spinner".to_string(),
                later.clone(),
                " ↳ in line with the DMP: Notes.".to_string(),
            ]
        );
        assert_eq!(
            given_up,
            [
                created_first.clone(),
                " ↳ review failed, no more attempts until you pick another model (m) or start run"
                    .to_string(),
                "   again: the API is down".to_string(),
                later.clone(),
                " ↳ in line with the DMP: Notes.".to_string(),
            ]
        );
        assert_eq!(
            settled,
            [
                created_first,
                " ↳ covered by the verdict on #2, so not checked on its own.".to_string(),
                later,
                " ↳ in line with the DMP: Notes.".to_string(),
            ]
        );
    }

    #[test]
    fn says_which_set_holds_what_changed_since_the_last_run() {
        let mut pane = ChangesPane::new(true);

        pane.apply(Event::Changes {
            set: 1,
            changes: vec![
                Change::Deleted("old.csv".into()),
                Change::Created("new.csv".into()),
            ],
            since_last_run: true,
        });

        assert_eq!(
            rows(&mut pane, 80),
            [
                format!("{:<78}#1", "since the last run:"),
                format!("{:<78}#1", "deleted: old.csv"),
                format!("{:<78}#1", "created: new.csv"),
            ]
        );
    }
}
