pub(crate) mod app;
mod changes_pane;
pub(crate) mod debug_pane;
pub(crate) mod model_panel;
pub(crate) mod model_settings;
mod notifications;
mod wrap;

use anyhow::Result;
use tokio::sync::mpsc;

use self::app::{Screen, Update};
use crate::commands::Start;

/// Draws the screen for `start` until the person quits or watching stops.
pub(crate) async fn show(start: Start) -> Result<()> {
    let comes_back = start.state.is_some();
    let Start {
        project,
        mut records,
        reviewing,
        status,
        ..
    } = start;
    let (updates, received) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        while let Some(record) = records.recv().await {
            notifications::show(&record.event, comes_back, &updates);
            if updates.send(Update::Session(record)).is_err() {
                return;
            }
        }
    });
    Screen::new(project.root(), reviewing, status, comes_back)
        .run(received)
        .await
}
