mod change;
mod effect;
mod filter;
#[cfg(test)]
mod fixtures;
mod hidden;
mod known;
mod noise;
mod os;
mod set;
mod summary;

use std::fs;
use std::io;
use std::mem;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use notify_debouncer_full::file_id::{self, FileId};
use notify_debouncer_full::notify::{self, RecommendedWatcher, Watcher as _, WatcherKind};
use notify_debouncer_full::{DebouncedEvent, Debouncer, RecommendedCache};
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};

pub use change::{Change, Kind};
use effect::{Effect, arrived_at};
pub(crate) use filter::Filter;
pub use hidden::HiddenPaths;
use known::Known;
pub use noise::NoiseRules;
pub(crate) use noise::counts_as_marker;
use os::{Delivery, RESTART, start, unwatched};
pub(crate) use os::{explain, not_started, stops_watching};
use set::{Batch, Held, POLLS_PER_DEBOUNCE, extend_set};
pub use summary::{Listed, summarize};

use crate::state::FolderState;

/// How long the folder stays quiet before its changes count as one change set, unless a
/// caller asks for another time.
pub const DEBOUNCE: Duration = Duration::from_secs(2);
/// The debouncer checks for quiet every quarter of the wait, so a wait of zero would have it
/// spin.
const SHORTEST_DEBOUNCE: Duration = Duration::from_millis(10);
/// What the watcher reports when the system dropped events, before the change set that holds
/// what it found by walking the folder again.
const MISSED: &str = "too many changes came at once and the system dropped some of their \
                      events, so the folder was looked through again, and the next change set \
                      lists what was created, deleted or written meanwhile; a change undone in \
                      between is not seen";

/// What the watcher reports instead of a change set.
#[derive(Debug)]
pub(crate) enum WatchError {
    /// Watching failed for some folders, or the system dropped events, and goes on. Each
    /// message says what goes unseen.
    Failed(Vec<String>),
    /// The project folder was moved or deleted, so nothing is watched any more.
    Gone,
    /// Nothing is watched any more, for the reason given. The changes found before come first.
    Stopped(String),
}

type Report = Result<Vec<Change>, WatchError>;

enum Wake {
    Delivery(Instant, Vec<DebouncedEvent>),
    Failed(Vec<notify::Error>),
    /// A poll of the held set's files, a doubt or the end of the set came due, or, with no set
    /// held, the folder was quiet for a debounce.
    Due,
}

/// Whether the folder is watched.
enum Watching {
    /// Only tests read the debouncer, which is held so that dropping it stops the watches.
    #[allow(dead_code, reason = "held to keep the watches, read only by tests")]
    On(Debouncer<RecommendedWatcher, RecommendedCache>),
    /// The system stopped watching the project folder, but the debouncer still holds the events
    /// from before. It hands them on by `at`, two debounces after the error came, unless its
    /// thread stalls. Watching stops for the reason given once `at` has passed, the channel is
    /// empty and no doubt is pending. Files on a share that went away cannot be read, so their
    /// changes may still go unseen.
    Stopping {
        #[allow(dead_code, reason = "held to hand on the events it holds")]
        debouncer: Debouncer<RecommendedWatcher, RecommendedCache>,
        at: Instant,
        reason: String,
    },
    /// Why watching stopped, which `next` reports once it has handed on the set it holds.
    Stopped(String),
}

pub struct FolderWatcher {
    watching: Watching,
    /// Which of notify's watchers watches the folder, which sets what an error means.
    backend: WatcherKind,
    /// When `watching` had watched every folder.
    watched: Instant,
    last_handed_on: Instant,
    events: UnboundedReceiver<Delivery>,
    sender: UnboundedSender<Delivery>,
    debounce: Duration,
    held: Option<Held>,
    root: PathBuf,
    /// The project folder's id when watching started, which tells it from a folder that took its
    /// place since.
    root_id: FileId,
    known: Known,
    /// How the paths in `known` looked when watching started, until `take_first_look`.
    first_look: FolderState,
    /// Whether the system dropped events, which `next` reports before anything else.
    missed: bool,
}

impl FolderWatcher {
    /// Watches `root`, grouping changes until the folder has been quiet for `debounce`, or
    /// for 10 milliseconds when that is shorter.
    pub(crate) fn new(root: &Path, debounce: Duration) -> Result<Self> {
        let filter = Filter::new(root)?;
        let (sender, events) = mpsc::unbounded_channel();
        let debounce = debounce.max(SHORTEST_DEBOUNCE);
        let root_id = file_id::get_file_id(root)
            .with_context(|| format!("could not read {}", crate::shown(root).display()))?;
        let debouncer =
            start(root, debounce, sender.clone()).map_err(|e| not_started(e, root, RESTART))?;
        let watched = Instant::now();
        let (known, first_look) = Known::scan(root, filter, debounce);
        Ok(Self {
            watching: Watching::On(debouncer),
            backend: RecommendedWatcher::kind(),
            watched,
            last_handed_on: watched,
            events,
            sender,
            debounce,
            held: None,
            root: root.to_path_buf(),
            root_id,
            known,
            first_look,
            missed: false,
        })
    }

    /// What the watcher leaves out as not research data.
    pub fn filter(&self) -> &Filter {
        self.known.filter()
    }

    /// The id of the project folder when watching started, from before its first look.
    pub(crate) fn root_id(&self) -> FileId {
        self.root_id
    }

    /// How the folder looked when watching started, once the watches were up, so that any later
    /// change comes as an event. The walk that finds the known paths gives this without another
    /// look at each path, which can take a while on a network drive.
    pub(crate) fn take_first_look(&mut self) -> FolderState {
        mem::take(&mut self.first_look)
    }

    fn poll_writes_if_due(&mut self) {
        let Some(held) = &mut self.held else {
            return;
        };
        if Instant::now() < held.next_poll {
            return;
        }
        held.note_writes(&self.root, self.known.paths(), self.debounce);
        held.next_poll = Instant::now() + self.debounce / POLLS_PER_DEBOUNCE;
    }

    /// Walks the folder again after the system dropped events, and gives back what
    /// differs from the paths the watcher knows: what was created or deleted, and the files it
    /// knows that were written since `since`, which the dropped events may have been about.
    /// The system said so at `noticed`. When the folder cannot be watched again, watching stops.
    fn rescan(&mut self, since: Instant, noticed: Instant) -> Vec<Change> {
        let mut changes = self.known.rescan_walk(since);
        // notify opens every folder on the thread that reads the events when it starts watching,
        // which can overflow the queue by itself in a large project. Another watcher would do
        // the same, also while a file that is still written makes every walk find a change.
        let own = noticed <= self.watched + self.debounce;
        if own || self.backend != WatcherKind::Inotify {
            return changes;
        }
        // inotify watches a folder only once its create comes, so a folder made while events
        // were dropped is not watched, also one made again where the watcher knows one, and a
        // dropped rename leaves notify's list of watches wrong, so that a later event can remove
        // a watch still in use. A new watcher, with an inotify instance of its own, puts that
        // right. The old one goes first, since both count against the same limits, and what it
        // still holds happened before the walk above. Walking once more finds what was made in
        // a folder before its new watch.
        // The placeholder drops the old debouncer before the new one starts. Both arms of the
        // match below replace it, so `next` never sees it.
        self.watching = Watching::Stopped(String::new());
        // Watching stops then, as it does when it cannot start, and is not tried again, since
        // notify leaves a thread running when it cannot make the watcher.
        match start(&self.root, self.debounce, self.sender.clone()) {
            Ok(fresh) => {
                self.watching = Watching::On(fresh);
                self.watched = Instant::now();
                let found = self.known.rescan_walk(since);
                extend_set(&mut changes, found);
            }
            Err(e) => {
                let (folder, cause) = explain(e, RESTART);
                self.watching = Watching::Stopped(format!(
                    "could not watch {} again after the system dropped events, so the project \
                     folder is no longer watched: {cause}",
                    folder.as_deref().unwrap_or(&self.root).display()
                ));
            }
        }
        changes
    }

    /// Whether `events` say that the project folder itself was moved or deleted.
    fn events_move_root(&self, events: &[DebouncedEvent]) -> bool {
        events.iter().any(|event| {
            matches!(Effect::of(&event.kind), Effect::Remove | Effect::Rename(_))
                && event.paths.contains(&self.root)
        })
    }

    /// Whether the project folder was moved or deleted without an event saying so, as when a
    /// folder above it moved. It is no longer where the later events name it, or another one is.
    /// A folder that cannot be looked at, as when a folder above it is closed to the user for a
    /// while, is still there. Once the system stopped watching it, the reason is known, and a
    /// share that went away is not taken for a deleted folder.
    fn root_replaced(&self) -> bool {
        if matches!(self.watching, Watching::Stopping { .. }) {
            return false;
        }
        match file_id::get_file_id(&self.root) {
            Ok(id) => id != self.root_id,
            Err(e) => missing(&e),
        }
    }

    /// The next change set, once the folder has been quiet for the debounce or the set's first
    /// change is 30 debounces old.
    pub(crate) async fn next(&mut self) -> Report {
        loop {
            if mem::take(&mut self.missed) {
                return Err(WatchError::Failed(vec![MISSED.to_string()]));
            }
            if let Watching::Stopping { at, reason, .. } = &mut self.watching
                && Instant::now() >= *at
                && self.events.is_empty()
                && self.known.next_doubt().is_none()
            {
                self.watching = Watching::Stopped(mem::take(reason));
            }
            if let Watching::Stopped(reason) = &self.watching {
                return match self.held.take() {
                    Some(held) => Ok(held.changes),
                    None => Err(WatchError::Stopped(reason.clone())),
                };
            }
            // By the clock, since batches of other files can keep coming while a file is copied.
            self.poll_writes_if_due();
            // Each handler gives back what to report, or none to go on waiting.
            let report = match self.wake().await {
                Wake::Delivery(sent, events) => self.on_delivery(sent, events),
                Wake::Failed(errors) => self.on_failed(errors),
                Wake::Due => self.on_due(),
            };
            if let Some(report) = report {
                if report.is_ok() {
                    self.last_handed_on = Instant::now();
                }
                return report;
            }
        }
    }

    async fn wake(&mut self) -> Wake {
        let until = match &self.held {
            Some(held) => self.known.completes_at(held).min(held.next_poll),
            None => Instant::now() + self.debounce,
        };
        let until = self.known.next_doubt().map_or(until, |due| due.min(until));
        let until = match &self.watching {
            // Past `at`, only the channel and the doubts hold the stop back.
            Watching::Stopping { at, .. } if *at > Instant::now() => until.min(*at),
            _ => until,
        };
        // `timeout_at` polls the channel first, so batches that waited there while the watcher
        // handled others still go into sets by when their events happened.
        match tokio::time::timeout_at(until.into(), self.events.recv()).await {
            Ok(Some((sent, Ok(events)))) => Wake::Delivery(sent, events),
            Ok(Some((_, Err(errors)))) => Wake::Failed(errors),
            Ok(None) => unreachable!("the watcher keeps a sender of its own"),
            Err(_) => Wake::Due,
        }
    }

    fn on_failed(&mut self, mut errors: Vec<notify::Error>) -> Option<Report> {
        let Some(at) = errors
            .iter()
            .position(|error| stops_watching(self.backend, &self.root, error))
        else {
            let errors = errors.into_iter().map(unwatched).collect();
            return Some(Err(WatchError::Failed(errors)));
        };
        let (_, cause) = explain(errors.swap_remove(at), RESTART);
        let reason = format!(
            "the system stopped reporting file events in {}: {cause}; start `{RESTART}` again",
            crate::shown(&self.root).display()
        );
        // The debouncer hands an error on at its next tick, but an event only once it is a
        // debounce old, and dropping the debouncer drops the events it holds. Watching stops
        // later still if batches wait in the channel or a doubt they raised is pending. A second
        // error keeps the first one's time.
        let placeholder = Watching::Stopped(String::new());
        self.watching = match mem::replace(&mut self.watching, placeholder) {
            Watching::On(debouncer) => Watching::Stopping {
                debouncer,
                at: Instant::now() + self.debounce * 2,
                reason,
            },
            watching => watching,
        };
        None
    }

    fn on_due(&mut self) -> Option<Report> {
        self.poll_writes_if_due();
        // Windows sends no event when the project folder itself is deleted, and no system sends
        // one when a folder above it moves, so a quiet folder is checked once a debounce.
        if self.held.is_none() && self.root_replaced() {
            return Some(Err(WatchError::Gone));
        }
        if let Some(found) = self.known.settle_due(Instant::now())
            && let Some(done) = self.hold(found)
        {
            return Some(Ok(done));
        }
        let held = self.held.as_ref()?;
        if Instant::now() < self.known.completes_at(held) {
            return None;
        }
        if self.root_replaced() {
            self.held = None;
            return Some(Err(WatchError::Gone));
        }
        self.held.take().map(|held| Ok(held.changes))
    }

    fn on_delivery(&mut self, sent: Instant, events: Vec<DebouncedEvent>) -> Option<Report> {
        // The watches stay on the folder wherever it went, or on nothing, and their events
        // name paths that are not the project's any more. The held set goes too, since
        // nothing in it can be read where it was.
        if self.events_move_root(&events) || self.root_replaced() {
            self.held = None;
            return Some(Err(WatchError::Gone));
        }
        // The system dropped events, which notify says with an event of its own that names
        // no path and makes no change, so the folder has to be walked again.
        let rescan = events
            .iter()
            .filter(|event| event.need_rescan())
            .map(|event| event.time)
            .max();
        // Only events that can make a change count, so that reading a file bridges no
        // pause, and a batch that made none, such as in a folder the filter leaves out, keeps
        // no set open. The events that were dropped made changes, though.
        let times = events
            .iter()
            .filter(|event| Effect::of(&event.kind).can_change() || event.need_rescan())
            .map(|event| event.time);
        let (Some(mut first), Some(last)) = (times.clone().min(), times.max()) else {
            return None;
        };
        let mut arrived: Vec<PathBuf> = events.iter().filter_map(arrived_at).collect();
        let mut changes = self.known.handle(events);
        if let Some(noticed) = rescan {
            // Events wait in the system's queue until notify reads them, longest when it
            // overflows or is busy, so a dropped write can be older than any event the watcher
            // has. The last set handed on holds every change before it unless notify was behind
            // then too, so the files written since then count as changed, and since a debounce
            // before the set held now or this batch, which can begin earlier. That can list a
            // file of the held set again in the next.
            let start = self
                .held
                .as_ref()
                .map_or(first, |held| held.first.min(first));
            let since = start
                .checked_sub(self.debounce)
                .unwrap_or(start)
                .min(self.last_handed_on);
            let found = self.rescan(since, noticed);
            if found.is_empty() {
                // Nothing the watcher reports changed, as when the dropped events were reads,
                // which notify's opening every folder to watch it at the start can be.
                tracing::info!("the system dropped events, and none of them made a change");
            } else {
                self.missed = true;
            }
            // What the dropped events wrote counts as written while they were held, as for
            // a create, so that a copy the walk found still running keeps its set open.
            arrived.extend(
                found
                    .iter()
                    .filter(|change| !matches!(change, Change::Deleted(_)))
                    .map(|change| self.root.join(change.path())),
            );
            extend_set(&mut changes, found);
        }
        // The debouncer handed this batch on after every event that could settle these
        // doubts, and they go with the batches that raised them.
        if let Some(found) = self.known.settle_due(sent) {
            extend_set(&mut changes, found.changes);
            first = first.min(found.first);
        }
        if changes.is_empty() {
            return None;
        }
        let last = arrived
            .iter()
            .filter_map(|path| self.known.written_while_held(path, sent))
            .fold(last, Instant::max);
        self.hold(Batch {
            changes,
            first,
            last,
        })
        .map(Ok)
    }

    /// Adds `batch` to the held set, or holds it instead and gives back the set it ends.
    fn hold(&mut self, batch: Batch) -> Option<Vec<Change>> {
        match &mut self.held {
            Some(held) if held.takes(batch.first, self.debounce) => {
                held.add(batch);
                None
            }
            held => {
                let next_poll = Instant::now() + self.debounce / POLLS_PER_DEBOUNCE;
                held.replace(Held::new(batch, next_poll))
                    .map(|done| done.changes)
            }
        }
    }
}

/// Whether `error`, from looking at a path, says that nothing is there.
pub(crate) fn missing(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
    )
}

pub(crate) fn walk(path: &Path, filter: &Filter, visit: &mut impl FnMut(PathBuf, &fs::Metadata)) {
    let Ok(metadata) = fs::symlink_metadata(path) else {
        return;
    };
    if filter.skips(path, metadata.is_dir()) {
        return;
    }
    visit(path.to_path_buf(), &metadata);
    if !metadata.is_dir() {
        return;
    }
    // Changes inside a folder that cannot be read go unnoticed, so the log says which.
    match fs::read_dir(path) {
        Ok(entries) => {
            for entry in entries.flatten() {
                walk(&entry.path(), filter, visit);
            }
        }
        Err(e) => tracing::warn!("could not look into {}: {e}", path.display()),
    }
}

#[cfg(test)]
mod tests;
