use std::sync::Arc;

use anyhow::{Result, anyhow};
use tokio::sync::mpsc::{self, UnboundedReceiver};
use tokio::task::JoinHandle;

use super::Record;
use super::event::{Event, Events};
use super::failed_sets::PendingSet;
use super::review_loop::{ReviewLoop, ReviewOptions};
pub use crate::history::Range;
use crate::history::{CommitChanges, History};
use crate::watcher::HiddenPaths;

/// Reviews a git history one commit at a time, as `fair-witness replay` does.
pub struct Replay {
    history: History,
    reviews: Option<ReviewOptions>,
}

impl Replay {
    /// Blocks while git clones `source`, a path or URL that `git clone` takes, and lists the
    /// commits in `range`. The replay reports the change sets without reviewing them until
    /// `reviewing` says how, and leaves out the paths in `hidden` everywhere.
    pub fn open(source: &str, range: &Range, hidden: HiddenPaths) -> Result<Self> {
        Ok(Self {
            history: History::open(source, range, hidden)?,
            reviews: None,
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

    /// Reviews each change set as `options` says.
    pub fn reviewing(self, options: ReviewOptions) -> Self {
        Self {
            reviews: Some(options),
            ..self
        }
    }

    /// Starts replaying, one commit at a time and in the order of the history.
    pub fn start(self) -> Replaying {
        let Self { history, reviews } = self;
        let history = Arc::new(history);
        let (sender, received) = mpsc::unbounded_channel();
        let events = Arc::new(Events::new(sender, None));
        let review_loop = reviews.map(|options| {
            options.into_loop(
                history.root().to_path_buf(),
                history.filter().clone(),
                events.clone(),
                None,
                Arc::default(),
            )
        });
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
        let CommitChanges {
            commit,
            changes,
            hidden,
        } = match look_at(history.clone(), at).await {
            Ok(commit_changes) => commit_changes,
            Err(error) => {
                events.send(Event::WatchStopped {
                    error: format!("{error:#}"),
                });
                return;
            }
        };
        // The watcher ends no set when nothing it reports happened, and set numbers have no gaps.
        if changes.is_empty() {
            if !hidden.is_empty() {
                events.send(Event::Hidden {
                    commit,
                    paths: hidden,
                });
            }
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
                () = review_loop.review_until_decided(set, PendingSet::new(changes, false)) => {}
                () = events.sender.closed() => return,
            }
        }
    }
}

/// Checks commit number `at` out and lists its changes, on a thread of its own since git takes a
/// while.
async fn look_at(history: Arc<History>, at: usize) -> Result<CommitChanges> {
    tokio::task::spawn_blocking(move || history.check_out(at))
        .await
        .map_err(|e| anyhow!("reading the history failed: {e}"))?
}

#[cfg(test)]
mod tests;
