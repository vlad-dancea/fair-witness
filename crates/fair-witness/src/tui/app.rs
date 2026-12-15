use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::Result;
use crossterm::event::{self as terminal, EventStream, KeyCode, KeyEvent, KeyModifiers};
use fair_witness_core::model::ModelChoice;
use fair_witness_core::session::{Event, Record};
use fair_witness_core::shown;
use fair_witness_core::spoken;
use futures::StreamExt;
use jiff::tz::TimeZone;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style, Stylize};
use ratatui::text::Line;
use ratatui::widgets::{Block, BorderType, Paragraph, Wrap};
use ratatui::{DefaultTerminal, Frame};
use tokio::sync::mpsc::UnboundedReceiver;

use super::changes_pane::ChangesPane;
use super::debug_pane::DebugPane;
use super::model_panel::{ModelPanel, PanelOutcome};
use crate::commands::Reviewing;
use crate::tui::model_settings::ModelSettings;

/// How often the screen redraws when nothing happens, so that the spinner turns and the model
/// list shows once it loads.
pub(super) const TICK: Duration = Duration::from_millis(100);
/// From this width on, the debug pane sits beside the changes, not below.
const SIDE_BY_SIDE_WIDTH: u16 = 140;

pub(crate) enum Update {
    Session(Record),
    NotifyFailed(String),
}

/// What comes after a review that failed, to follow a comma, given the event's `retry_in_ms` and
/// whether the set comes back at the next start, which it does in a folder that is set up.
pub(crate) fn next_attempt(retry_in_ms: Option<u64>, comes_back: bool) -> String {
    match (retry_in_ms, comes_back) {
        (Some(wait), _) => format!("trying again in {}", spoken(Duration::from_millis(wait))),
        (None, true) => {
            "no more attempts until you pick another model (m) or start run again".to_string()
        }
        (None, false) => {
            "no more attempts in this run unless you pick another model (m)".to_string()
        }
    }
}

/// What the header says about the DMP.
struct DmpHeader {
    status: String,
    hash: String,
    /// Says when the DMP changed during this run, once it did.
    changed: Option<String>,
    warning: Option<String>,
}

pub(crate) struct Screen {
    root: PathBuf,
    dmp: Option<DmpHeader>,
    status: Vec<String>,
    changes: ChangesPane,
    lines_from_bottom: usize,
    debug: DebugPane,
    debug_lines_from_bottom: usize,
    debug_shown: bool,
    debug_focused: bool,
    settings: Option<ModelSettings>,
    panel: Option<ModelPanel>,
    /// Whether the session ended, which the header says, since the line in the changes pane that
    /// says why can be scrolled away.
    stopped: bool,
    quit: bool,
}

impl Screen {
    pub(crate) fn new(
        root: &Path,
        reviewing: Option<Reviewing>,
        status: Vec<String>,
        comes_back: bool,
    ) -> Self {
        let (dmp, settings) = match reviewing {
            Some(Reviewing { dmp, settings }) => {
                let header = DmpHeader {
                    status: dmp.status,
                    hash: dmp.version.hash,
                    changed: None,
                    warning: dmp.warning,
                };
                (Some(header), Some(settings))
            }
            None => (None, None),
        };
        Self {
            root: root.to_path_buf(),
            dmp,
            status,
            changes: ChangesPane::new(comes_back),
            lines_from_bottom: 0,
            debug: DebugPane::default(),
            debug_lines_from_bottom: 0,
            debug_shown: false,
            debug_focused: false,
            settings,
            panel: None,
            stopped: false,
            quit: false,
        }
    }

    pub(crate) async fn run(mut self, updates: UnboundedReceiver<Update>) -> Result<()> {
        let mut terminal = ratatui::init();
        let result = self.event_loop(&mut terminal, updates).await;
        ratatui::restore();
        result
    }

    async fn event_loop(
        &mut self,
        terminal: &mut DefaultTerminal,
        mut updates: UnboundedReceiver<Update>,
    ) -> Result<()> {
        let mut terminal_events = EventStream::new();
        let mut tick = tokio::time::interval(TICK);
        let mut watching = true;
        while !self.quit {
            if let Some(panel) = &mut self.panel {
                let outcome = panel.checked();
                self.handle_outcome(outcome);
            }
            terminal.draw(|frame| self.draw(frame))?;
            tokio::select! {
                event = terminal_events.next() => match event {
                    Some(Ok(terminal::Event::Key(key))) if key.is_press() => self.handle_key(key),
                    Some(Ok(_)) => {}
                    Some(Err(e)) => return Err(e.into()),
                    None => return Ok(()),
                },
                update = updates.recv(), if watching => match update {
                    Some(update) => {
                        self.apply(update);
                        while let Ok(update) = updates.try_recv() {
                            self.apply(update);
                        }
                    }
                    None => {
                        watching = false;
                        self.stop("Stopped watching.".to_string());
                    }
                },
                _ = tick.tick() => {}
            }
        }
        Ok(())
    }

    fn handle_key(&mut self, key: KeyEvent) {
        if let Some(panel) = &mut self.panel {
            if key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
                self.quit = true;
                return;
            }
            let outcome = panel.handle_key(key);
            self.handle_outcome(outcome);
            return;
        }
        match key.code {
            KeyCode::Char('m') => {
                self.panel = self.settings.as_ref().map(ModelPanel::open);
            }
            KeyCode::Char('d') => {
                self.debug_shown = !self.debug_shown;
                self.debug_focused = self.debug_shown;
            }
            KeyCode::Tab | KeyCode::BackTab if self.debug_shown => {
                self.debug_focused = !self.debug_focused;
            }
            KeyCode::Char('q') | KeyCode::Esc => self.quit = true,
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => self.quit = true,
            KeyCode::Char('c') if self.debug_shown => self.debug.toggle_collapsed(),
            KeyCode::Up | KeyCode::Char('k') => self.scroll_up(1),
            KeyCode::Down | KeyCode::Char('j') => self.scroll_down(1),
            KeyCode::PageUp => self.scroll_up(10),
            KeyCode::PageDown => self.scroll_down(10),
            KeyCode::End | KeyCode::Char('G') => *self.focused_scroll() = 0,
            _ => {}
        }
    }

    fn handle_outcome(&mut self, outcome: PanelOutcome) {
        match outcome {
            PanelOutcome::Open => {}
            PanelOutcome::Closed => self.panel = None,
            PanelOutcome::Chosen(choice, unchecked) => {
                self.panel = None;
                self.use_model(choice, unchecked);
            }
        }
    }

    /// Uses `choice` from the next review on, saying why it could not be checked, if it could
    /// not.
    fn use_model(&mut self, choice: ModelChoice, unchecked: Option<String>) {
        let Some(settings) = &self.settings else {
            return;
        };
        let described = choice.to_string();
        let saved = settings.apply(choice);
        if let Some(why) = unchecked {
            let warning = format!(
                "Could not check {described}, so the reviews will show whether the API takes it: \
                 {why}"
            );
            self.changes.note(warning.yellow());
        }
        if let Err(e) = saved {
            self.changes.note(
                format!("Checking with {described} until you quit; could not save it: {e:#}")
                    .yellow(),
            );
        }
    }

    fn focused_scroll(&mut self) -> &mut usize {
        if self.debug_focused {
            &mut self.debug_lines_from_bottom
        } else {
            &mut self.lines_from_bottom
        }
    }

    fn scroll_up(&mut self, lines: usize) {
        let scroll = self.focused_scroll();
        *scroll = scroll.saturating_add(lines);
    }

    fn scroll_down(&mut self, lines: usize) {
        let scroll = self.focused_scroll();
        *scroll = scroll.saturating_sub(lines);
    }

    fn apply(&mut self, update: Update) {
        let record = match update {
            Update::Session(record) => record,
            Update::NotifyFailed(e) => {
                self.changes
                    .note(format!("  could not show a notification: {e}").yellow());
                return;
            }
        };
        self.debug.add(&record);
        match record.event {
            Event::DmpStatus {
                status,
                version,
                warning,
            } => {
                let Some(dmp) = &mut self.dmp else {
                    return;
                };
                if dmp.hash != version.hash {
                    let since = record.time.to_zoned(TimeZone::system());
                    let since = since.strftime("%H:%M:%S");
                    dmp.changed = Some(format!(
                        "The DMP changed: checks since {since} use version {}.",
                        version.hash
                    ));
                }
                dmp.status = status;
                dmp.hash = version.hash;
                dmp.warning = warning;
            }
            Event::WatchStopped { error } => self.stop(error),
            event => self.changes.apply(event),
        }
    }

    fn stop(&mut self, why: String) {
        self.stopped = true;
        self.changes.stop(why);
    }

    fn draw(&mut self, frame: &mut Frame) {
        let watching = match self.stopped {
            true => "Stopped watching ".red(),
            false => "Watching ".into(),
        };
        let mut header_lines = vec![Line::from(vec![
            watching,
            shown(&self.root).display().to_string().bold(),
        ])];
        if let Some(dmp) = &self.dmp {
            header_lines.push(Line::from(dmp.status.clone()));
            header_lines.extend(dmp.changed.iter().cloned().map(Line::from));
            // Each line of it on its own, since DAMAP's errors can span several.
            let warning = dmp.warning.iter().flat_map(|warning| warning.lines());
            header_lines.extend(warning.map(|line| Line::from(line.to_string().yellow())));
        }
        header_lines.extend(self.status.iter().cloned().map(Line::from));
        if let Some(settings) = &self.settings {
            let choice = settings.reviewer.choice();
            header_lines.push(Line::from(vec![
                "Using ".into(),
                choice.to_string().bold(),
                format!(" from {}.", settings.api.url()).into(),
            ]));
        }
        let header_text = Paragraph::new(header_lines).wrap(Wrap { trim: false });
        // By the rows it wraps to, since a warning is often wider than the screen, and the end of
        // it says what to do.
        let header_rows = header_text.line_count(frame.area().width.saturating_sub(2));
        let [header, body, footer] = Layout::vertical([
            Constraint::Length(
                u16::try_from(header_rows)
                    .unwrap_or(u16::MAX)
                    .saturating_add(2),
            ),
            Constraint::Fill(1),
            Constraint::Length(1),
        ])
        .areas(frame.area());

        frame.render_widget(
            header_text.block(
                Block::bordered()
                    .border_type(BorderType::Rounded)
                    .title(" fair-witness ".bold()),
            ),
            header,
        );

        if self.debug_shown {
            let direction = if body.width >= SIDE_BY_SIDE_WIDTH {
                Direction::Horizontal
            } else {
                Direction::Vertical
            };
            let [changes, debug] = Layout::new(
                direction,
                [Constraint::Percentage(40), Constraint::Percentage(60)],
            )
            .areas(body);
            self.draw_changes(frame, changes);
            self.draw_debug(frame, debug);
        } else {
            self.draw_changes(frame, body);
        }

        let mut keys = vec![
            " q".bold(),
            " quit  ".into(),
            "↑↓ PgUp PgDn".bold(),
            " scroll  ".into(),
            "End".bold(),
            " latest  ".into(),
            "d".bold(),
            if self.debug_shown {
                " hide debug".into()
            } else {
                " debug".into()
            },
        ];
        if self.debug_shown {
            keys.extend(["  Tab".bold(), " switch pane".into(), "  c".bold()]);
            keys.push(if self.debug.collapsed() {
                " expand".into()
            } else {
                " collapse".into()
            });
        }
        if self.settings.is_some() {
            keys.extend(["  m".bold(), " model".into()]);
        }
        frame.render_widget(
            Line::from(keys).style(Style::new().fg(Color::DarkGray)),
            footer,
        );

        if let Some(panel) = &mut self.panel {
            panel.draw(frame, frame.area());
        }
    }

    fn draw_changes(&mut self, frame: &mut Frame, area: Rect) {
        let block = pane(" Changes ", self.debug_shown, !self.debug_focused);
        if self.changes.is_empty() {
            let waiting =
                Paragraph::new("No changes yet.".add_modifier(Modifier::DIM)).block(block);
            frame.render_widget(waiting, area);
            return;
        }
        let lines = self.changes.rows(block.inner(area).width as usize);
        draw_scrolled(frame, area, block, lines, &mut self.lines_from_bottom);
    }

    fn draw_debug(&mut self, frame: &mut Frame, area: Rect) {
        let block = pane(
            " Debug: what the AI sees and does ",
            true,
            self.debug_focused,
        );
        if self.debug.is_empty() {
            let waiting = Paragraph::new(
                "Nothing sent to the AI yet; it starts with the next change."
                    .add_modifier(Modifier::DIM),
            )
            .wrap(Wrap { trim: false })
            .block(block);
            frame.render_widget(waiting, area);
            return;
        }
        let lines = self.debug.lines(block.inner(area).width).to_vec();
        draw_scrolled(frame, area, block, lines, &mut self.debug_lines_from_bottom);
    }
}

/// While both panes show, the focused one has a bold title and the other is
/// dimmed; a colour would not do, as terminal themes remap the ANSI ones.
fn pane(title: &str, split: bool, focused: bool) -> Block<'_> {
    let block = Block::bordered().border_type(BorderType::Rounded);
    match (split, focused) {
        (false, _) => block.title(title),
        (true, true) => block.title(title.bold()),
        (true, false) => block
            .title(title)
            .border_style(Style::new().add_modifier(Modifier::DIM)),
    }
}

/// Shows the end of `lines`, or further up by `lines_from_bottom`, which is
/// clamped to what there is to scroll.
fn draw_scrolled(
    frame: &mut Frame,
    area: Rect,
    block: Block,
    lines: Vec<Line<'static>>,
    lines_from_bottom: &mut usize,
) {
    let inner = block.inner(area);
    let paragraph = Paragraph::new(lines).wrap(Wrap { trim: false });
    let total = paragraph.line_count(inner.width);
    let max_scroll = total.saturating_sub(inner.height as usize);
    *lines_from_bottom = (*lines_from_bottom).min(max_scroll);
    let top = u16::try_from(max_scroll - *lines_from_bottom).unwrap_or(u16::MAX);
    frame.render_widget(paragraph.scroll((top, 0)).block(block), area);
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use fair_witness_core::dmp::{Dmp, DmpOrigin, DmpVersion};
    use fair_witness_core::project::Project;
    use fair_witness_core::review::{
        MODEL_STEP, ModelReviewer, Trace, Update as ReviewUpdate, Verdict,
    };
    use fair_witness_core::testing::{api, rda_dmp};
    use fair_witness_core::watcher::Change;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use serde_json::json;

    use super::*;

    fn screen() -> Screen {
        let root = Path::new("/home/researcher/sleep-study");
        let api = api("http://localhost:11434/v1", None);
        let choice = ModelChoice {
            model: "qwen3:8b".to_string(),
            effort: "medium".parse().unwrap(),
        };
        let settings = ModelSettings {
            project: Project::new(root.to_path_buf()),
            reviewer: Arc::new(ModelReviewer::new(&api, choice).unwrap()),
            api,
        };
        let status = "Comparing changes with project #7 - Sleep and screen time.".to_string();
        let dmp = Dmp::from_rda(
            &rda_dmp(json!({ "dmp": {} })),
            DmpOrigin::Downloaded,
            status,
        );
        let reviewing = Reviewing { dmp, settings };
        // As `run` says it with the default pre-filters.
        let status = vec!["Jev clears harmless change sets first (jev-files).".to_string()];
        Screen::new(root, Some(reviewing), status, true)
    }

    /// Three change sets: one in line with the DMP, one that contradicts it after the model
    /// read a file, and one whose review failed.
    fn reviewed() -> Screen {
        let mut screen = screen();
        let choice = ModelChoice {
            model: "qwen3:8b".to_string(),
            effort: "medium".parse().unwrap(),
        };
        let reply = |turn, text: &str, name: &str, arguments| Trace::Reply {
            turn,
            reasoning: None,
            texts: vec![text.to_string()],
            calls: vec![(name.to_string(), arguments)],
            stop_reason: Some("tool_calls".to_string()),
            tokens_in: Some(1200),
            tokens_out: Some(80),
            elapsed_ms: 3400,
        };
        let events = [
            Event::Changes {
                set: 1,
                changes: vec![Change::Created("notes.md".into())],
                since_last_run: false,
                commit: None,
            },
            Event::Reviewing { set: 1 },
            Event::Trace {
                set: 1,
                trace: Trace::DmpVersion(DmpVersion {
                    origin: DmpOrigin::Downloaded,
                    modified: Some("2026-10-20T08:15:00.000+00:00".to_string()),
                    hash: "ec89159f21fc".to_string(),
                }),
            },
            Event::Trace {
                set: 1,
                trace: Trace::Setup {
                    system: "Judge each change against the DMP.\nAnswer with report_verdict."
                        .to_string(),
                    dmp: "{}".to_string(),
                    tools: vec!["read_file".to_string(), "report_verdict".to_string()],
                },
            },
            Event::Trace {
                set: 1,
                trace: Trace::Model(choice),
            },
            Event::Trace {
                set: 1,
                trace: Trace::Prompt("Created: notes.md".to_string()),
            },
            Event::Verdict {
                set: 1,
                step: MODEL_STEP.to_string(),
                verdict: Verdict {
                    contradicts: false,
                    updates: Vec::new(),
                    explanation: "Meeting notes are not research data.".to_string(),
                },
            },
            Event::Changes {
                set: 2,
                changes: vec![
                    Change::Created("data".into()),
                    Change::Created("data/participants.csv".into()),
                ],
                since_last_run: false,
                commit: None,
            },
            Event::Reviewing { set: 2 },
            Event::Trace {
                set: 2,
                trace: Trace::Prompt("Created: data/participants.csv".to_string()),
            },
            Event::Trace {
                set: 2,
                trace: Trace::Request { turn: 1 },
            },
            Event::Trace {
                set: 2,
                trace: reply(
                    1,
                    "A new table; let me see what it holds.",
                    "read_file",
                    json!({ "path": "data/participants.csv" }),
                ),
            },
            Event::Trace {
                set: 2,
                trace: Trace::ToolResult {
                    name: "read_file".to_string(),
                    output: "name,born,sleep_hours\nAnna Muster,1990-04-02,6.5".to_string(),
                    failed: false,
                },
            },
            Event::Trace {
                set: 2,
                trace: Trace::Request { turn: 2 },
            },
            Event::Trace {
                set: 2,
                trace: reply(
                    2,
                    "Names and birth dates are personal data.",
                    "report_verdict",
                    json!({
                        "contradicts": true,
                        "updates": [{ "field": "dataset[0].personal_data", "value": "yes" }],
                        "explanation": "The table names participants with their birth dates, \
                                        but the DMP says the project keeps no personal data."
                    }),
                ),
            },
            Event::Verdict {
                set: 2,
                step: MODEL_STEP.to_string(),
                verdict: Verdict {
                    contradicts: true,
                    updates: vec![ReviewUpdate {
                        field: "dataset[0].personal_data".to_string(),
                        value: json!("yes"),
                    }],
                    explanation: "The table names participants with their birth dates, but \
                                  the DMP says the project keeps no personal data."
                        .to_string(),
                },
            },
            Event::Changes {
                set: 3,
                changes: vec![
                    Change::Renamed {
                        from: "draft.md".into(),
                        to: "notes/draft.md".into(),
                    },
                    Change::Deleted("old.csv".into()),
                ],
                since_last_run: false,
                commit: None,
            },
            Event::Reviewing { set: 3 },
            Event::Trace {
                set: 3,
                trace: Trace::Failed("could not reach http://localhost:11434/v1/".to_string()),
            },
            Event::ReviewFailed {
                set: 3,
                error: "could not reach http://localhost:11434/v1/".to_string(),
                attempt: 1,
                retry_in_ms: Some(120_000),
            },
        ];
        let time = "2026-10-23T09:41:00Z".parse().unwrap();
        for event in events {
            screen.apply(Update::Session(Record { time, event }));
        }
        screen
    }

    fn drawn(screen: &mut Screen, width: u16, height: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| screen.draw(frame)).unwrap();
        format!("{:#?}", terminal.backend().buffer())
    }

    /// Snapshots `drawn` with the clock time a review started masked.
    macro_rules! assert_screen {
        ($name:literal, $drawn:expr) => {
            insta::with_settings!({ filters => vec![(r"\d\d:\d\d:\d\d", "hh:mm:ss")] }, {
                insta::assert_snapshot!($name, $drawn);
            });
        };
    }

    #[test]
    fn draws_the_screen_before_any_change() {
        assert_screen!("waiting", drawn(&mut screen(), 80, 12));
    }

    #[test]
    fn draws_the_changes_and_their_verdicts() {
        assert_screen!("changes", drawn(&mut reviewed(), 80, 24));
    }

    /// The screen after `Event::DmpStatus` with `warning`, for a DMP of version `hash`.
    fn dmp_status(screen: &mut Screen, hash: &str, warning: Option<&str>) {
        let event = Event::DmpStatus {
            status: "Comparing changes with project #7 - Sleep and screen time.".to_string(),
            version: DmpVersion {
                origin: DmpOrigin::Downloaded,
                modified: None,
                hash: hash.to_string(),
            },
            warning: warning.map(str::to_string),
        };
        let time = "2026-10-23T09:41:00Z".parse().unwrap();
        screen.apply(Update::Session(Record { time, event }));
    }

    #[test]
    fn says_in_the_header_that_the_dmp_changed_and_then_that_it_cannot_be_downloaded() {
        let mut screen = screen();

        // Only the text decides whether it changed, not a warning that comes and goes.
        dmp_status(&mut screen, "ec89159f21fc", Some("Warning: one"));
        assert_eq!(screen.dmp.as_ref().unwrap().changed, None);
        dmp_status(&mut screen, "ec89159f21fc", None);
        assert_eq!(screen.dmp.as_ref().unwrap().warning, None);

        dmp_status(&mut screen, "9f86d081884c", None);
        dmp_status(
            &mut screen,
            "9f86d081884c",
            Some(
                "Warning: could not download the DMP, so changes are checked against the last \
                 version downloaded: could not reach https://damap.example.org: request to \
                 /api/config failed\nIs DAMAP running? To use a different URL, run \
                 `fair-witness setup`.",
            ),
        );

        assert_screen!("dmp_changed_and_out_of_date", drawn(&mut screen, 80, 16));
    }

    #[test]
    fn draws_the_debug_pane_beside_the_changes_on_a_wide_terminal() {
        let mut screen = reviewed();
        screen.handle_key(KeyCode::Char('d').into());
        assert_screen!("debug_beside", drawn(&mut screen, 150, 40));
    }

    #[test]
    fn draws_the_debug_pane_below_the_changes_on_a_narrow_terminal() {
        let mut screen = reviewed();
        screen.handle_key(KeyCode::Char('d').into());
        assert_screen!("debug_below", drawn(&mut screen, 80, 50));
    }

    #[test]
    fn sends_the_arrows_to_the_focused_pane_and_dims_the_other() {
        let mut screen = reviewed();
        let dimmed = |screen: &mut Screen, x, y| {
            let mut terminal = Terminal::new(TestBackend::new(150, 40)).unwrap();
            terminal.draw(|frame| screen.draw(frame)).unwrap();
            let cell = &terminal.backend().buffer()[(x, y)];
            cell.modifier.contains(Modifier::DIM)
        };
        // The top left corners of the changes pane and the debug pane.
        let (changes, debug) = ((0, 6), (60, 6));

        screen.handle_key(KeyCode::Char('d').into());
        screen.handle_key(KeyCode::Up.into());
        assert_eq!(
            (screen.lines_from_bottom, screen.debug_lines_from_bottom),
            (0, 1)
        );
        assert!(dimmed(&mut screen, changes.0, changes.1));
        assert!(!dimmed(&mut screen, debug.0, debug.1));

        screen.handle_key(KeyCode::Tab.into());
        screen.handle_key(KeyCode::Up.into());
        assert_eq!(screen.lines_from_bottom, 1);
        assert!(!dimmed(&mut screen, changes.0, changes.1));
        assert!(dimmed(&mut screen, debug.0, debug.1));
    }

    fn text(line: &Line) -> String {
        line.spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect()
    }

    #[test]
    fn says_that_a_set_stays_away_where_nothing_brings_it_back() {
        assert_eq!(
            next_attempt(None, false),
            "no more attempts in this run unless you pick another model (m)"
        );
        assert_eq!(next_attempt(Some(60_000), false), "trying again in 60 s");
    }

    #[test]
    fn says_why_watching_stopped_instead_of_the_review_it_dropped() {
        let mut screen = screen();
        let time = "2026-10-23T09:41:00Z".parse().unwrap();
        let apply = |screen: &mut Screen, event| {
            screen.apply(Update::Session(Record { time, event }));
        };
        apply(
            &mut screen,
            Event::Changes {
                set: 1,
                changes: vec![Change::Created("results.csv".into())],
                since_last_run: false,
                commit: None,
            },
        );
        apply(&mut screen, Event::Reviewing { set: 1 });
        // Drawn once before the event, so that the rows it shows are rendered already.
        screen.changes.rows(40);

        let error = "the project folder was moved or deleted".to_string();
        apply(&mut screen, Event::WatchStopped { error });

        assert_eq!(
            screen.changes.rows(40).iter().map(text).collect::<Vec<_>>(),
            [
                "created: results.csv                  #1",
                "the project folder was moved or deleted",
            ]
        );
        // Also when the line is scrolled away.
        let drawn = drawn(&mut screen, 80, 12);
        assert!(
            drawn.contains("│Stopped watching /home/researcher/sleep-study"),
            "{drawn}"
        );
    }
}
