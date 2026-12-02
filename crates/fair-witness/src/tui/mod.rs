pub mod app;
pub mod debug_pane;
pub mod model_panel;

use anyhow::Result;
use tokio::sync::mpsc;

use self::app::{Screen, Update};
use crate::commands::Start;
use crate::notifications;

/// Draws the screen for `start` until the person quits or watching stops.
pub async fn show(start: Start) -> Result<()> {
    let Start {
        project,
        mut records,
        dmp,
        status,
        settings,
        state,
    } = start;
    let comes_back = state.is_some();
    let (updates, received) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        while let Some(record) = records.recv().await {
            notifications::show(&record.event, comes_back, &updates);
            if updates.send(Update::Session(record)).is_err() {
                return;
            }
        }
    });
    Screen::new(project.root(), dmp.as_ref(), status, settings, comes_back)
        .run(received)
        .await
}
