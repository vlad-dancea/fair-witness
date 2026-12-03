use std::sync::Arc;
use std::time::Duration;

use anyhow::{Result, anyhow};
use tokio::sync::mpsc::{self, UnboundedReceiver};
use tokio::task::JoinHandle;

use super::Record;
use super::event::{Event, Events};
use super::retry::Undecided;
use super::review_loop::ReviewLoop;
use super::reviews::Reviews;
use crate::dmp::{Dmp, DmpSource};
pub use crate::history::Range;
use crate::history::{History, Step};
use crate::review::{PreFilter, Reviewer};

/// Reviews a git history one commit at a time, as `fair-witness replay` does.
pub struct Replay {
    history: History,
    reviews: Reviews,
}

impl Replay {
    /// Blocks while git clones `source`, a path or URL that `git clone` takes, and lists the
    /// commits in `range`. The replay reports the change sets without reviewing them until
    /// `reviewing` says how.
    pub fn open(source: &str, range: &Range) -> Result<Self> {
        Ok(Self {
            history: History::open(source, range)?,
            reviews: Reviews::new(),
        })
    }

    /// The source as fair-witness shows it, which for a URL is without its user info, since that
    /// can hold a token.
    pub fn source(&self) -> &str {
        self.history.source()
    }

    /// How many commits the replay goes through, which is the number of its change sets or more.
    pub fn commit_count(&self) -> usize {
        self.history.commit_count()
    }

    /// Reviews each change set against `dmp` with `reviewer`.
    pub fn reviewing(self, dmp: Dmp, reviewer: Arc<dyn Reviewer>) -> Self {
        Self {
            reviews: self.reviews.reviewing(dmp, reviewer),
            ..self
        }
    }

    /// Runs `pre_filters` in turn before the model on each change set it reviews.
    pub fn pre_filters(self, pre_filters: Vec<PreFilter>) -> Self {
        Self {
            reviews: self.reviews.pre_filters(pre_filters),
            ..self
        }
    }

    /// Asks `source` for the DMP before each review, and goes on with the one it has when that
    /// fails.
    pub fn following(self, source: Arc<dyn DmpSource>) -> Self {
        Self {
            reviews: self.reviews.following(source),
            ..self
        }
    }

    /// Waits `waits` before the further attempts at a failed set instead of `RETRY_WAITS`.
    pub fn retry_waits(self, waits: Vec<Duration>) -> Self {
        Self {
            reviews: self.reviews.retry_waits(waits),
            ..self
        }
    }

    /// Starts replaying, one commit at a time and in the order of the history.
    pub fn start(self) -> Replaying {
        let Self { history, reviews } = self;
        let history = Arc::new(history);
        let (sender, received) = mpsc::unbounded_channel();
        let events = Arc::new(Events::new(sender, None));
        let review_loop = reviews.into_loop(
            history.root().to_path_buf(),
            history.filter().clone(),
            events.clone(),
        );
        let stopped = tokio::spawn(async move {
            replay(&history, &events, review_loop).await;
            // The events end only once the folder is gone, so that whoever sees them end may exit.
            drop(history);
            drop(events);
        });
        Replaying {
            records: received,
            stopped,
        }
    }
}

/// A replay under way.
pub struct Replaying {
    /// What the replay reports, which ends after the last commit's set is decided, or after a
    /// `WatchStopped` that says why the replay could not go on.
    pub records: UnboundedReceiver<Record>,
    /// Resolves once the replay has stopped and removed its temporary folder, which it does
    /// after the checkout in progress when `records` is dropped, so a caller that exits waits
    /// for it. It fails when the task panicked, which closes `records` without a `WatchStopped`.
    pub stopped: JoinHandle<()>,
}

/// Reports the change set of each commit of `history` in turn and, with a review loop, waits for
/// its verdict before the next commit is checked out, since a review reads the folder, until
/// the receiver of `events` is gone.
async fn replay(history: &Arc<History>, events: &Events, mut review_loop: Option<ReviewLoop>) {
    let mut set = 0;
    for at in 0..history.commit_count() {
        // Checked here and not while git runs, so that nothing still uses the folder once this
        // returns.
        if events.sender.is_closed() {
            return;
        }
        let Step { commit, changes } = match look_at(history.clone(), at).await {
            Ok(step) => step,
            Err(error) => {
                events.send(Event::WatchStopped {
                    error: format!("{error:#}"),
                });
                return;
            }
        };
        // The watcher ends no set when nothing it reports happened, and set numbers have no gaps.
        if changes.is_empty() {
            continue;
        }
        set += 1;
        events.send(Event::Changes {
            set,
            changes: changes.clone(),
            since_last_run: false,
            commit: Some(commit),
        });
        if let Some(review_loop) = &mut review_loop {
            tokio::select! {
                () = review_loop.decide(set, Undecided::new(changes, false)) => {}
                () = events.sender.closed() => return,
            }
        }
    }
}

/// Checks commit number `at` out and lists its changes, on a thread of its own since git takes a
/// while.
async fn look_at(history: Arc<History>, at: usize) -> Result<Step> {
    tokio::task::spawn_blocking(move || history.step(at))
        .await
        .map_err(|e| anyhow!("reading the history failed: {e}"))?
}

#[cfg(test)]
mod tests;
