use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use tokio::sync::Notify;
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};

use crate::project::{self, Project};
use crate::state::{FolderState, StateKeeper};
use crate::watcher::{self, Change, FolderWatcher, WatchError};

mod event;
mod failed_sets;
#[cfg(test)]
mod fixtures;
mod replay;
mod review_loop;

use event::Events;
pub use event::{Event, Record};
use failed_sets::PendingSet;
pub use failed_sets::RETRY_WAITS;
pub use replay::{Range, Replay, Replaying};
pub use review_loop::ReviewOptions;
use review_loop::move_past_unreviewed;

/// Watches a project folder and, given a DMP, reviews each change set against it.
pub struct Session {
    project: Project,
    debounce: Duration,
    reviews: Option<ReviewOptions>,
    another_model: Arc<Notify>,
    log: Option<PathBuf>,
    state: Option<Arc<StateKeeper>>,
}

impl Session {
    /// A session that reports changes without reviewing them.
    pub fn new(project: Project) -> Self {
        Self {
            project,
            debounce: watcher::DEBOUNCE,
            reviews: None,
            another_model: Arc::default(),
            log: None,
            state: None,
        }
    }

    /// Takes changes as one change set once the folder has been quiet for `debounce`.
    pub fn debounce(self, debounce: Duration) -> Self {
        Self { debounce, ..self }
    }

    /// Reviews each change set as `options` says.
    pub fn reviewing(self, options: ReviewOptions) -> Self {
        Self {
            reviews: Some(options),
            ..self
        }
    }

    /// Sends every failed set again when `another_model` is notified, with its waits from the
    /// start, since what failed may have been the model.
    pub fn trying_again_on(self, another_model: Arc<Notify>) -> Self {
        Self {
            another_model,
            ..self
        }
    }

    /// Also adds every event to the file at `path`, as a line of JSON.
    pub fn logging_to(self, path: PathBuf) -> Self {
        Self {
            log: Some(path),
            ..self
        }
    }

    /// Reports what changed since the last run as a first set of its own, and has `state` move
    /// past each set once it is decided. The caller saves `state` when it stops, since the session
    /// only saves it now and then.
    pub fn keeping_state(self, state: Arc<StateKeeper>) -> Self {
        Self {
            state: Some(state),
            ..self
        }
    }

    /// Starts watching. The session runs until the receiver is dropped or watching stops, and
    /// drops the review in progress and the failed sets then. Where the state is kept, they come
    /// back at the next start, since it has not moved past them.
    pub fn start(self) -> Result<UnboundedReceiver<Record>> {
        let Self {
            project,
            debounce,
            reviews: options,
            another_model,
            log,
            state,
        } = self;
        let mut watcher = FolderWatcher::new(project.root(), debounce)?;
        // The rules the watcher read when it started, so that the model may read exactly what
        // the watcher reports.
        let filter = watcher.filter().clone();
        // Only a state has any use for it, and it can be large.
        let kept = state
            .clone()
            .map(|state| (state, watcher.take_first_look()));
        let log = log.as_deref().map(project::append_private).transpose()?;
        let (sender, received) = mpsc::unbounded_channel();
        let events = Arc::new(Events::new(sender, log));
        let (queue, queued) = mpsc::unbounded_channel();
        let review_loop = options.map(|options| {
            options.into_loop(
                project.root().to_path_buf(),
                filter.clone(),
                events.clone(),
                state.clone(),
                another_model,
            )
        });
        let reviews = tokio::spawn({
            let events = events.clone();
            let state = state.clone();
            async move {
                let reviewing = async {
                    match review_loop {
                        Some(mut review_loop) => review_loop.run(queued).await,
                        None => move_past_unreviewed(queued, state.as_deref(), &filter).await,
                    }
                };
                tokio::select! {
                    () = reviewing => {}
                    () = events.sender.closed() => {}
                    () = save_state_when_due(state.clone(), &events) => {}
                }
            }
        });
        // The watcher runs in a task of its own, so that a long review holds up neither the
        // watcher's timing of the next set nor its look at the files the next events name,
        // which may be gone by the time the review ends.
        tokio::spawn(async move {
            let stopped = tokio::select! {
                stopped = watch(watcher, kept, &events, &queue) => stopped,
                () = events.sender.closed() => None,
                // The reviews are gone only after a panic, and then the session ends at once
                // rather than look as if it still reviewed.
                () = queue.closed() => None,
            };
            if let Some(error) = stopped {
                if let Some(state) = &state {
                    state.stop_saving();
                }
                // No review can read the folder any more, and why watching stopped comes last.
                reviews.abort();
                let _ = reviews.await;
                events.send(Event::WatchStopped { error });
            }
        });
        Ok(received)
    }
}

/// Saves the state now and then, and says when that fails. It never ends.
async fn save_state_when_due(state: Option<Arc<StateKeeper>>, events: &Events) {
    match state {
        Some(state) => {
            let report = |error| events.send(Event::StateProblem { error });
            state.save_when_due(report).await;
        }
        None => std::future::pending().await,
    }
}

/// Numbers each change set the watcher ends, reports it and queues it for review, and gives
/// the error that stopped watching, if one did.
async fn watch(
    mut watcher: FolderWatcher,
    kept: Option<(Arc<StateKeeper>, FolderState)>,
    events: &Events,
    queue: &UnboundedSender<(usize, PendingSet)>,
) -> Option<String> {
    let mut set = 0;
    if let Some((state, first_look)) = kept {
        // In the background, since the session is up by now, and a large state on a slow drive
        // takes a while to read. Later changes wait as events, so that nothing falls in between.
        let (filter, root_id) = (watcher.filter().clone(), watcher.root_id());
        let started =
            tokio::task::spawn_blocking(move || state.start(first_look, &filter, root_id)).await;
        let started = started.unwrap_or_default();
        for error in started.problems {
            events.send(Event::StateProblem { error });
        }
        if !started.changes.is_empty() {
            set += 1;
            if !report_set(events, queue, set, started.changes, true) {
                return None;
            }
        }
    }
    loop {
        let changes = match watcher.next().await {
            Ok(changes) => changes,
            Err(WatchError::Failed(errors)) => {
                events.send(Event::WatchErrors { set, errors });
                continue;
            }
            Err(WatchError::Gone) => {
                return Some(
                    "the project folder was moved or deleted, so it is no longer watched; start \
                     `fair-witness run` again in its new place"
                        .to_string(),
                );
            }
            Err(WatchError::Stopped(error)) => return Some(error),
        };
        set += 1;
        if !report_set(events, queue, set, changes, false) {
            return None;
        }
    }
}

/// Reports change set `set` and queues it for review, and gives false when no review is left to
/// take it.
fn report_set(
    events: &Events,
    queue: &UnboundedSender<(usize, PendingSet)>,
    set: usize,
    changes: Vec<Change>,
    since_last_run: bool,
) -> bool {
    events.send(Event::Changes {
        set,
        changes: changes.clone(),
        since_last_run,
        commit: None,
    });
    queue
        .send((set, PendingSet::new(changes, since_last_run)))
        .is_ok()
}

#[cfg(test)]
mod tests;
