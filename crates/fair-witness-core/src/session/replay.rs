use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Result, anyhow};
use tokio::sync::mpsc::{self, UnboundedReceiver};
use tokio::task::JoinHandle;

use super::event::{Event, Events};
use super::retry::{RETRY_WAITS, Undecided};
use super::review_loop::ReviewLoop;
use super::{Record, ReviewSettings};
use crate::dmp::{Dmp, DmpSource};
use crate::history::{Commit, History};
use crate::review::Reviewer;
use crate::watcher::{Change, Filter};

/// Reviews a git history one commit at a time, as `fair-witness replay` does.
pub struct Replay {
    history: History,
    review: Option<ReviewSettings>,
    dmp_source: Option<Arc<dyn DmpSource>>,
    retry_waits: Vec<Duration>,
}

impl Replay {
    /// A replay that reports the change sets of `history` without reviewing them.
    pub fn new(history: History) -> Self {
        Self {
            history,
            review: None,
            dmp_source: None,
            retry_waits: RETRY_WAITS.to_vec(),
        }
    }

    /// Reviews each change set against `dmp` with `reviewer`.
    pub fn reviewing(self, dmp: Dmp, reviewer: Arc<dyn Reviewer>) -> Self {
        Self {
            review: Some(ReviewSettings { dmp, reviewer }),
            ..self
        }
    }

    /// Asks `source` for the DMP before each review, and goes on with the one it has when that
    /// fails.
    pub fn following(self, source: Arc<dyn DmpSource>) -> Self {
        Self {
            dmp_source: Some(source),
            ..self
        }
    }

    /// Waits `waits` before the further attempts at a failed set instead of `RETRY_WAITS`.
    pub fn retry_waits(self, waits: Vec<Duration>) -> Self {
        Self {
            retry_waits: waits,
            ..self
        }
    }

    /// Starts replaying, one commit at a time and in the order of the history.
    pub fn start(self) -> Result<Replaying> {
        let Self {
            history,
            review,
            dmp_source,
            retry_waits,
        } = self;
        let history = Arc::new(history);
        // Read before the first commit is checked out, so that no commit can change which of its
        // own paths a review may read.
        let filter = Filter::new(&history.root())?;
        let (sender, received) = mpsc::unbounded_channel();
        let events = Arc::new(Events::new(sender, None));
        let review_loop = review.map(|ReviewSettings { dmp, reviewer }| ReviewLoop {
            dmp_source,
            ..ReviewLoop::new(
                reviewer,
                dmp,
                history.root(),
                filter.clone(),
                events.clone(),
                retry_waits,
            )
        });
        let stopped = tokio::spawn(async move {
            replay(&history, &filter, &events, review_loop).await;
            // The events end only once the folder is gone, so that whoever sees them end may exit.
            drop(history);
            drop(events);
        });
        Ok(Replaying {
            records: received,
            stopped,
        })
    }
}

/// A replay under way.
pub struct Replaying {
    /// What the replay reports, which ends after the last commit's set is decided, or after a
    /// `WatchStopped` that says why the replay could not go on.
    pub records: UnboundedReceiver<Record>,
    /// Resolves once the replay has stopped and removed its temporary folder, which it does
    /// after the checkout in progress when `records` is dropped, so a caller that exits waits
    /// for it.
    pub stopped: JoinHandle<()>,
}

/// Reports the change set of each commit of `history` in turn and, with a review loop, waits for
/// its verdict before the next commit is checked out, since a review reads the folder, until
/// the receiver of `events` is gone.
async fn replay(
    history: &Arc<History>,
    filter: &Filter,
    events: &Events,
    mut review_loop: Option<ReviewLoop>,
) {
    let mut set = 0;
    for commit in history.commits() {
        // Checked here and not while git runs, so that nothing still uses the folder once this
        // returns.
        if events.sender.is_closed() {
            return;
        }
        let changes = match look_at(history.clone(), commit.clone()).await {
            Ok(changes) => changes,
            Err(error) => {
                events.send(Event::WatchStopped {
                    error: format!("{error:#}"),
                });
                return;
            }
        };
        let changes: Vec<Change> = changes
            .into_iter()
            .filter_map(|change| visible(change, filter))
            .collect();
        // The watcher ends no set when nothing it reports happened, and set numbers have no gaps.
        if changes.is_empty() {
            continue;
        }
        set += 1;
        events.send(Event::Changes {
            set,
            changes: changes.clone(),
            since_last_run: false,
            commit: Some(commit.id.clone()),
        });
        if let Some(review_loop) = &mut review_loop {
            tokio::select! {
                () = review_loop.decide(set, Undecided::new(changes, false)) => {}
                () = events.sender.closed() => return,
            }
        }
    }
}

/// Checks `commit` out and lists its changes, on a thread of its own since git takes a while.
async fn look_at(history: Arc<History>, commit: Commit) -> Result<Vec<Change>> {
    tokio::task::spawn_blocking(move || {
        history.check_out(&commit)?;
        history.changes(&commit)
    })
    .await
    .map_err(|e| anyhow!("reading the history failed: {e}"))?
}

/// The change as the watcher would report it, which is nothing for a path the filter skips and a
/// creation or a deletion for a rename into or out of one.
fn visible(change: Change, filter: &Filter) -> Option<Change> {
    let skipped = |path: &Path| filter.skips_relative(path, false);
    match change {
        Change::Renamed { from, to } => match (skipped(&from), skipped(&to)) {
            (false, false) => Some(Change::Renamed { from, to }),
            (true, false) => Some(Change::Created(to)),
            (false, true) => Some(Change::Deleted(from)),
            (true, true) => None,
        },
        other => (!skipped(other.path())).then_some(other),
    }
}

#[cfg(test)]
mod tests;
