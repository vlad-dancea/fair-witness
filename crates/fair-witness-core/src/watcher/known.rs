use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::ops::Bound;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use notify_debouncer_full::DebouncedEvent;
use notify_debouncer_full::notify::EventKind;
use notify_debouncer_full::notify::event::{ModifyKind, RenameMode};

use super::filter::CACHE_TAG;
use super::set::{Held, LOOKS, extend_set, take_under, written_at};
use super::{Change, Filter, missing, walk};
use crate::state::FolderState;

/// Something about a known path that one batch cannot tell, because the event that tells it can
/// come in a later one. The debouncer hands on each event once it is a debounce old, a tick at a
/// time, so it can split one sequence of changes over batches anywhere.
struct Doubt {
    /// Whether a rename landed on the file, as `Doubt::replaced` says, rather than the path
    /// missing from its folder, as `Doubt::missing` says.
    replaced: bool,
    /// When the events that raised it happened, which puts what it finds in their set.
    at: Instant,
    /// A debounce and a half after the batch that raised it was handled, as for a set's end, by
    /// when the debouncer has handed on every event from before then.
    due: Instant,
}

impl Doubt {
    /// A rename landed on the file at the path, which it replaced unless the file there was
    /// renamed away within the debounce. The debouncer joins the steps of a swap through a
    /// temporary name into renames that seem to land on known files, each in its own batch or
    /// both in one.
    fn replaced(at: Instant, debounce: Duration) -> Self {
        Self {
            replaced: true,
            at,
            due: Instant::now() + debounce * 3 / 2,
        }
    }

    /// The path was missing from its folder after a batch, which deleted it unless its remove or
    /// rename is still to come. The debouncer drops the remove of a file that a rename lands on
    /// and that moves on within the debounce, unless it had events of its own, so no event may
    /// ever say.
    fn missing(at: Instant, debounce: Duration) -> Self {
        Self {
            replaced: false,
            ..Self::replaced(at, debounce)
        }
    }
}

/// The paths of the project folder that the watcher reports on, which it keeps up to date from
/// the debouncer's events and by looking through the folder, and what a batch left open about
/// them.
pub(super) struct Known {
    root: PathBuf,
    filter: Filter,
    debounce: Duration,
    paths: BTreeSet<PathBuf>,
    /// What a batch left open about `paths`, until a later event or the time settles it.
    doubts: BTreeMap<PathBuf, Doubt>,
}

impl Known {
    /// Walks `root` for the paths to know, and also gives how each looked, which the walk gets
    /// without another look at each path, which can take a while on a network drive.
    pub(super) fn scan(root: &Path, filter: Filter, debounce: Duration) -> (Self, FolderState) {
        let mut paths = BTreeSet::new();
        let mut first_look = FolderState::default();
        walk(root, &filter, &mut |path, metadata| {
            if let Ok(relative) = path.strip_prefix(root)
                && !relative.as_os_str().is_empty()
            {
                first_look.add(relative.to_path_buf(), metadata);
            }
            paths.insert(path);
        });
        let known = Self {
            root: root.to_path_buf(),
            filter,
            debounce,
            paths,
            doubts: BTreeMap::new(),
        };
        (known, first_look)
    }

    /// What the watcher leaves out as not research data.
    pub(super) fn filter(&self) -> &Filter {
        &self.filter
    }

    pub(super) fn paths(&self) -> &BTreeSet<PathBuf> {
        &self.paths
    }

    /// When the earliest doubt is due.
    pub(super) fn next_doubt(&self) -> Option<Instant> {
        self.doubts.values().map(|doubt| doubt.due).min()
    }

    /// When the held set is complete: when `Held::complete` says, and not before every doubt is
    /// settled, since what a doubt finds goes with the batch that raised it.
    pub(super) fn complete(&self, held: &Held) -> Instant {
        self.doubts
            .values()
            .map(|doubt| doubt.due)
            .fold(held.complete(self.debounce), Instant::max)
    }

    fn apply(&mut self, event: &DebouncedEvent, changes: &mut Vec<Change>) {
        let paths = &event.paths;
        match event.kind {
            EventKind::Create(_) => paths.iter().for_each(|path| self.arrive(path, changes)),
            EventKind::Remove(_) => paths.iter().for_each(|path| self.forget(path, changes)),
            EventKind::Modify(ModifyKind::Name(RenameMode::Both)) if paths.len() == 2 => {
                self.rename(&paths[0], &paths[1], event.time, changes)
            }
            EventKind::Modify(ModifyKind::Name(_)) => {
                for path in paths {
                    if fs::symlink_metadata(path).is_ok() {
                        self.arrive(path, changes);
                    } else {
                        self.forget(path, changes);
                    }
                }
            }
            EventKind::Modify(ModifyKind::Metadata(_)) => {}
            EventKind::Modify(_) => {
                for path in paths {
                    if !self.paths.contains(path) {
                        self.discover(path, changes);
                    } else if self.filter.skips(path, false) {
                        // Its folder was tagged as a cache since, as in
                        // `forget`.
                        self.paths.remove(path);
                    } else if path.is_file() {
                        changes.push(Change::Changed(path.clone()));
                    }
                }
            }
            _ => {}
        }
    }

    /// A path that was created or moved in from outside. A file already there was replaced, as
    /// a program that saves by renaming a new file over the old one does, which the debouncer
    /// hands on as a create of the old name, so it changed.
    fn arrive(&mut self, path: &Path, changes: &mut Vec<Change>) {
        // Without following a link, which can replace a file as well and point nowhere.
        let folder = fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_dir());
        if !self.paths.contains(path) || folder {
            self.discover(path, changes);
        } else if !self.filter.skips(path, false) {
            changes.push(Change::Changed(path.to_path_buf()));
        }
    }

    fn discover(&mut self, path: &Path, changes: &mut Vec<Change>) {
        walk(path, &self.filter, &mut |found, _| {
            if self.paths.insert(found.clone()) {
                changes.push(Change::Created(found));
            }
        });
    }

    fn forget(&mut self, path: &Path, changes: &mut Vec<Change>) {
        // A folder can be tagged as a cache after the event, too late for the
        // tag's own event to be in this batch.
        if !self.take_subtree(path).is_empty() && !self.filter.skips(path, false) {
            changes.push(Change::Deleted(path.to_path_buf()));
        }
    }

    /// Applies a rename whose event happened `at`.
    fn rename(&mut self, from: &Path, to: &Path, at: Instant, changes: &mut Vec<Change>) {
        let to_dir = fs::symlink_metadata(to).is_ok_and(|metadata| metadata.is_dir());
        // A move out of the project is a deletion, as when only its source is
        // reported.
        if !to.starts_with(&self.root) || self.filter.skips(to, to_dir) {
            self.forget(from, changes);
            return;
        }
        let moved = self.take_subtree(from);
        if moved.is_empty() {
            self.arrive(to, changes);
            return;
        }
        // A file renamed over another replaces it, which the rename alone does not say, and
        // whether it did can wait for a later batch.
        if self.paths.contains(to) && !to_dir {
            let doubt = Doubt::replaced(at, self.debounce);
            self.doubts.insert(to.to_path_buf(), doubt);
        }
        let moved_to = |old: &Path| {
            let rest = old
                .strip_prefix(from)
                .expect("subtree paths start with its root");
            if rest.as_os_str().is_empty() {
                to.to_path_buf()
            } else {
                to.join(rest)
            }
        };
        for old in moved {
            let new = moved_to(&old);
            let is_dir = fs::symlink_metadata(&new).is_ok_and(|metadata| metadata.is_dir());
            if !self.filter.skips(&new, is_dir) {
                self.paths.insert(new);
            }
        }
        // The doubts about what is in a renamed folder go with it. One about the folder itself
        // was settled by this event.
        let doubted: Vec<PathBuf> = self
            .doubts
            .range::<Path, _>((Bound::Excluded(from), Bound::Unbounded))
            .take_while(|(path, _)| path.starts_with(from))
            .map(|(path, _)| path.clone())
            .collect();
        for old in doubted {
            if let Some(doubt) = self.doubts.remove(&old) {
                self.doubts.insert(moved_to(&old), doubt);
            }
        }
        changes.push(Change::Renamed {
            from: from.to_path_buf(),
            to: to.to_path_buf(),
        });
        self.discover(to, changes);
    }

    /// Settles the doubts about the paths `event` names, before it is applied. A replaced file
    /// that the event renames away within the debounce of the rename that landed on it was in a
    /// swap, and any other event comes after the file was replaced, so it changed, also when the
    /// event itself reports nothing, as a write to a path that is gone by now. A missing path is
    /// settled by an event that creates, removes or renames it.
    fn settle_by(&mut self, event: &DebouncedEvent, changes: &mut Vec<Change>) {
        let renames = matches!(event.kind, EventKind::Modify(ModifyKind::Name(_)));
        let moves = renames || event.kind.is_create() || event.kind.is_remove();
        for (index, path) in event.paths.iter().enumerate() {
            let Some(doubt) = self.doubts.get(path) else {
                continue;
            };
            if doubt.replaced {
                let swapped = renames && index == 0 && event.time <= doubt.at + self.debounce;
                if !swapped {
                    changes.push(Change::Changed(path.clone()));
                }
            } else if !moves {
                continue;
            }
            self.doubts.remove(path);
        }
    }

    /// Doubts each path the watcher knows right inside `folder` that is not there, as
    /// `Doubt::missing` says, with when the events that touched the folder happened.
    fn doubt_missing(&mut self, folder: &Path, at: Instant) {
        let Ok(entries) = fs::read_dir(folder) else {
            return;
        };
        let names: HashSet<OsString> = entries.flatten().map(|entry| entry.file_name()).collect();
        for path in children(&self.paths, folder) {
            if !path.file_name().is_some_and(|name| names.contains(name)) {
                let doubt = Doubt::missing(at, self.debounce);
                self.doubts.entry(path).or_insert(doubt);
            }
        }
    }

    /// Settles the doubts that are due by `now`, which no event settled: a path still known and
    /// gone is deleted, and a replaced file still there changed. Gives back what they found as a
    /// batch, with when the events that raised them happened.
    pub(super) fn settle(&mut self, now: Instant) -> Option<Held> {
        let due: Vec<(PathBuf, Doubt)> = self
            .doubts
            .extract_if(.., |_, doubt| doubt.due <= now)
            .collect();
        let mut changes = Vec::new();
        let mut times = Vec::new();
        for (path, doubt) in due {
            if !self.paths.contains(&path) {
                continue;
            }
            // Nothing is reported for a path in a folder tagged as a cache since, as in `forget`.
            let before = changes.len();
            if fs::symlink_metadata(&path).is_err_and(|e| missing(&e)) {
                self.forget(&path, &mut changes);
            } else if doubt.replaced && !self.filter.skips(&path, false) {
                changes.push(Change::Changed(path));
            }
            if changes.len() > before {
                times.push(doubt.at);
            }
        }
        let (first, last) = (*times.iter().min()?, *times.iter().max()?);
        let changes = changes
            .into_iter()
            .map(|change| change.relative_to(&self.root))
            .collect();
        Some(Held::new(changes, first, last, now + self.debounce / LOOKS))
    }

    pub(super) fn handle(&mut self, events: Vec<DebouncedEvent>) -> Vec<Change> {
        // Opening a tag to read it is an event too, so only writes count, or
        // every read would cause another.
        let tagged: Vec<&Path> = events
            .iter()
            .filter(|event| {
                matches!(
                    event.kind,
                    EventKind::Create(_)
                        | EventKind::Remove(_)
                        | EventKind::Modify(
                            ModifyKind::Any | ModifyKind::Data(_) | ModifyKind::Name(_)
                        )
                )
            })
            .flat_map(|event| &event.paths)
            .filter(|path| path.file_name() == Some(OsStr::new(CACHE_TAG)))
            .filter_map(|path| path.parent())
            .collect();
        // Cargo creates `target/` before it tags it, so files in a folder can
        // be known before the folder counts as a cache. Forgetting them before
        // the events are applied sends every later event there through the
        // filter. Nothing is reported, because nothing was deleted.
        for folder in &tagged {
            if self.filter.skips(folder, true) {
                self.take_subtree(folder);
            }
        }
        // The debouncer puts a remove marked "override" before the create of a path or a rename
        // onto it when the path has events of its own, as `sed -i`'s has after it reads the file,
        // and keeps both in one batch. The create or rename says on its own that the file was
        // replaced, as it does without such events, so the remove counts only when nothing came
        // to the path after it, as when the new file moved on within the debounce.
        let arrivals: HashMap<PathBuf, usize> = events
            .iter()
            .enumerate()
            .filter_map(|(index, event)| Some((arrived_at(event)?, index)))
            .collect();
        let mut changes = Vec::new();
        for (index, event) in events.iter().enumerate() {
            let replaced = event.kind.is_remove()
                && event.info() == Some("override")
                && event.paths.first().and_then(|path| arrivals.get(path)) > Some(&index);
            if replaced {
                continue;
            }
            if can_change(&event.kind) {
                self.settle_by(event, &mut changes);
            }
            self.apply(event, &mut changes);
        }
        // A folder whose tag is gone or lost its signature holds files that
        // were never reported, so they count as created, like the files of a
        // folder that appears.
        for folder in &tagged {
            if !self.filter.skips(folder, true) {
                self.discover(folder, &mut changes);
            }
        }
        // A file can go without an event of its own, so the folders whose entries the events
        // changed are looked into. Only the folders, since a walk of the whole project after each
        // batch would take long in a large one.
        let touched: BTreeSet<&Path> = events
            .iter()
            .filter(|event| {
                event.kind.is_create()
                    || event.kind.is_remove()
                    || matches!(event.kind, EventKind::Modify(ModifyKind::Name(_)))
            })
            .flat_map(|event| &event.paths)
            .filter_map(|path| path.parent())
            .filter(|folder| *folder == self.root || self.paths.contains(*folder))
            .collect();
        if let Some(at) = events.iter().map(|event| event.time).max() {
            for folder in touched {
                self.doubt_missing(folder, at);
            }
        }
        // inotify watches a new folder only once the watcher has added it, so a file written
        // into it right away can come with its write but without its create. Walking the folder
        // reports the file as created, and its write then finds it known.
        let mut set = Vec::new();
        extend_set(
            &mut set,
            changes
                .into_iter()
                .map(|change| change.relative_to(&self.root)),
        );
        set
    }

    /// When the file that a create or a rename put at `path`, or a file the watcher knows in
    /// the folder it put there, was last written while the debouncer still held that event,
    /// which it handed on at `sent`. The debouncer drops the writes to a new file until it hands
    /// the create on, and holds a rename back for a debounce, so without this a file still being
    /// copied would seem quiet for that long and the rest of the copy would start a set of its
    /// own. Only files the watcher reports count, so an ignored file being written keeps no set
    /// open.
    pub(super) fn written_while_held(&self, path: &Path, sent: Instant) -> Option<Instant> {
        let prompt = Instant::now().saturating_duration_since(sent) <= self.debounce / LOOKS;
        self.paths
            .range::<Path, _>((Bound::Included(path), Bound::Unbounded))
            .take_while(|known| known.starts_with(path))
            .filter_map(|file| written_at(file))
            .filter_map(|written| {
                if written <= sent {
                    Some(written)
                } else {
                    // A write after `sent` came as an event of its own and hides when the file
                    // was written before. Right after `sent`, it shows that the copy was still
                    // running when the event was handed on. Later, it could also follow a
                    // pause, which its own event shows.
                    prompt.then_some(sent)
                }
            })
            .max()
    }

    fn take_subtree(&mut self, path: &Path) -> Vec<PathBuf> {
        take_under(&mut self.paths, path)
    }

    /// Walks the folder and gives back what differs from the paths the watcher knows: what was
    /// created or deleted, and the files it knows that were written since `since`. It knows the
    /// paths it found from then on.
    pub(super) fn look_again(&mut self, since: Instant) -> Vec<Change> {
        let mut found = BTreeSet::new();
        walk(&self.root, &self.filter, &mut |path, _| {
            found.insert(path);
        });
        let mut changes = Vec::new();
        let mut kept = Vec::new();
        // Paths come in order, each folder right before what is in it, so a deleted folder is
        // reported once, as `forget` does.
        let mut deleted: Option<&PathBuf> = None;
        for path in self.paths.difference(&found) {
            if deleted.is_some_and(|folder| path.starts_with(folder)) {
                continue;
            }
            match fs::symlink_metadata(path) {
                Err(e) if missing(&e) => {
                    if !self.filter.skips(path, false) {
                        changes.push(Change::Deleted(path.clone()));
                    }
                    deleted = Some(path);
                }
                // In a folder tagged as a cache since, which `handle` forgets without a word.
                Ok(metadata) if self.filter.skips(path, metadata.is_dir()) => {}
                // The walk could not look into a folder above it, which does not make it gone.
                _ => kept.push(path.clone()),
            }
        }
        changes.extend(found.difference(&self.paths).cloned().map(Change::Created));
        changes.extend(
            self.paths
                .intersection(&found)
                .filter(|path| written_at(path).is_some_and(|written| written >= since))
                .cloned()
                .map(Change::Changed),
        );
        found.extend(kept);
        self.paths = found;
        changes
            .into_iter()
            .map(|change| change.relative_to(&self.root))
            .collect()
    }
}

/// The paths in `paths` right inside `folder`, found without going through what is in them, so
/// that a folder with a large tree under it stays quick to look into.
fn children(paths: &BTreeSet<PathBuf>, folder: &Path) -> Vec<PathBuf> {
    let mut children = Vec::new();
    let mut from = Bound::Excluded(folder.to_path_buf());
    while let Some(path) = paths.range((from, Bound::Unbounded)).next() {
        let Some(name) = path
            .strip_prefix(folder)
            .ok()
            .and_then(|rest| rest.iter().next())
        else {
            break;
        };
        let child = folder.join(name);
        // Paths sort by their names one at a time, so the child's name with a NUL byte added, which
        // no name holds, sorts after everything in the child and before the name after it.
        let mut past = child.clone().into_os_string();
        past.push("\0");
        from = Bound::Included(PathBuf::from(past));
        if *path == child {
            children.push(child);
        }
    }
    children
}

/// Where a create or a rename put a file or a folder.
pub(super) fn arrived_at(event: &DebouncedEvent) -> Option<PathBuf> {
    match event.kind {
        EventKind::Create(_) | EventKind::Modify(ModifyKind::Name(RenameMode::To)) => {
            event.paths.first().cloned()
        }
        EventKind::Modify(ModifyKind::Name(RenameMode::Both)) => event.paths.get(1).cloned(),
        _ => None,
    }
}

/// Whether `Known::apply` can make a change of an event of this kind, which it cannot
/// of a read or of a change to a file's metadata.
pub(super) fn can_change(kind: &EventKind) -> bool {
    !matches!(kind, EventKind::Modify(ModifyKind::Metadata(_)))
        && (kind.is_create() || kind.is_remove() || kind.is_modify())
}

#[cfg(test)]
mod tests {
    use super::super::fixtures::{CARGO_TAG, DEBOUNCE, write};
    use super::*;

    fn known_in(root: &Path) -> Known {
        Known::scan(root, Filter::new(root).unwrap(), DEBOUNCE).0
    }

    #[test]
    fn skips_changes_to_known_files_in_a_folder_tagged_since() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        write(root, "target/app", "x");
        write(root, "target/build.log", "x");
        let mut known = known_in(root);

        // The debouncer hands events on a debounce after they happen, so the
        // tag can be written before the batch with earlier events is read.
        fs::remove_file(root.join("target/build.log")).unwrap();
        write(root, "target/CACHEDIR.TAG", CARGO_TAG);
        let edit = notify::Event::new(EventKind::Modify(ModifyKind::Any))
            .add_path(root.join("target/app"));
        let removal = notify::Event::new(EventKind::Remove(notify::event::RemoveKind::File))
            .add_path(root.join("target/build.log"));
        let changes = known.handle(vec![
            DebouncedEvent::new(edit, Instant::now()),
            DebouncedEvent::new(removal, Instant::now()),
        ]);

        assert_eq!(changes, []);
    }

    #[test]
    fn reports_nothing_for_a_file_gone_from_a_folder_tagged_since() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        write(root, "target/app", "x");
        write(root, "target/build.log", "x");
        let mut known = known_in(root);

        // A file goes without an event of its own, and the folder is tagged before the tag's
        // event is handed on, so a create beside them is all the watcher gets.
        fs::remove_file(root.join("target/build.log")).unwrap();
        write(root, "target/CACHEDIR.TAG", CARGO_TAG);
        write(root, "target/app.d", "x");
        let create = notify::Event::new(EventKind::Create(notify::event::CreateKind::File))
            .add_path(root.join("target/app.d"));
        let changes = known.handle(vec![DebouncedEvent::new(create, Instant::now())]);
        let later = known.settle(Instant::now() + DEBOUNCE * 2);

        assert_eq!(changes, []);
        assert_eq!(later.map(|found| found.changes), None);
    }

    #[test]
    fn reports_a_download_only_once_it_is_renamed_into_place() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        fs::create_dir(root.join("downloads")).unwrap();
        let mut known = known_in(root);
        let part = root.join("downloads/era5-2026-10.nc.part");
        let done = root.join("downloads/era5-2026-10.nc");

        fs::write(&part, "x").unwrap();
        let started = known.handle(vec![DebouncedEvent::new(
            notify::Event::new(EventKind::Create(notify::event::CreateKind::File))
                .add_path(part.clone()),
            Instant::now(),
        )]);
        fs::rename(&part, &done).unwrap();
        let finished = known.handle(vec![DebouncedEvent::new(
            notify::Event::new(EventKind::Modify(ModifyKind::Name(RenameMode::Both)))
                .add_path(part)
                .add_path(done),
            Instant::now(),
        )]);

        assert_eq!(
            (started, finished),
            (
                vec![],
                vec![Change::Created(PathBuf::from("downloads/era5-2026-10.nc"))]
            )
        );
    }

    #[test]
    fn reports_a_file_moved_out_of_the_project_as_deleted() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        let outside = tempfile::tempdir().unwrap();
        fs::write(root.join("a.csv"), "a").unwrap();
        let mut known = known_in(root);

        // Some platforms report both ends of a move out of the watched folder.
        let event = notify::Event::new(EventKind::Modify(ModifyKind::Name(RenameMode::Both)))
            .add_path(root.join("a.csv"))
            .add_path(outside.path().join("a.csv"));
        let changes = known.handle(vec![DebouncedEvent::new(event, Instant::now())]);

        assert_eq!(changes, [Change::Deleted(PathBuf::from("a.csv"))]);
    }

    #[cfg(unix)]
    #[test]
    fn keeps_the_files_of_a_folder_it_cannot_look_into_when_it_looks_again() {
        use std::os::unix::fs::PermissionsExt;

        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        write(root, "raw/a.csv", "a");
        let mut known = known_in(root);
        let raw = root.join("raw");

        fs::set_permissions(&raw, fs::Permissions::from_mode(0o000)).unwrap();
        let found = known.look_again(Instant::now());
        fs::set_permissions(&raw, fs::Permissions::from_mode(0o755)).unwrap();

        assert_eq!(found, []);
        assert!(known.paths.contains(&raw.join("a.csv")));
    }

    #[test]
    fn reports_a_replaced_file_as_changed_before_a_later_rename_moves_it() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        for name in ["notes.csv", "notes-new.csv"] {
            fs::write(root.join(name), name).unwrap();
        }
        let mut known = known_in(root);
        fs::rename(root.join("notes-new.csv"), root.join("notes.csv")).unwrap();
        fs::rename(root.join("notes.csv"), root.join("archive.csv")).unwrap();

        // More than a debounce apart, so the second rename is no step of a swap.
        let start = Instant::now() - DEBOUNCE * 10;
        let rename = |from: &str, to: &str, after: Duration| {
            let event = notify::Event::new(EventKind::Modify(ModifyKind::Name(RenameMode::Both)))
                .add_path(root.join(from))
                .add_path(root.join(to));
            DebouncedEvent::new(event, start + after)
        };
        let changes = [
            known.handle(vec![rename("notes-new.csv", "notes.csv", Duration::ZERO)]),
            known.handle(vec![rename("notes.csv", "archive.csv", DEBOUNCE * 3 / 2)]),
        ]
        .concat();

        let path = PathBuf::from;
        assert_eq!(
            changes,
            [
                Change::Renamed {
                    from: path("notes-new.csv"),
                    to: path("notes.csv"),
                },
                Change::Changed(path("notes.csv")),
                Change::Renamed {
                    from: path("notes.csv"),
                    to: path("archive.csv"),
                },
            ]
        );
    }

    #[test]
    fn reports_a_replaced_file_as_changed_where_a_renamed_folder_took_it() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        write(root, "draft.csv", "draft");
        write(root, "data/final.csv", "final");
        let mut indexes = [(); 4].map(|_| known_in(root)).into_iter();
        fs::rename(root.join("draft.csv"), root.join("data/final.csv")).unwrap();
        write(root, "data/final.csv", "edited");
        fs::rename(root.join("data"), root.join("archive")).unwrap();

        // Once without the write in between and once with it, which names the file where it no
        // longer is. Each is handed on together or an event at a time, with nothing renamed away
        // from data/final.csv.
        let event = |kind, names: &[&str]| {
            let event = names.iter().fold(notify::Event::new(kind), |event, name| {
                event.add_path(root.join(name))
            });
            DebouncedEvent::new(event, Instant::now())
        };
        let rename = EventKind::Modify(ModifyKind::Name(RenameMode::Both));
        let (first, write, second) = (
            event(rename, &["draft.csv", "data/final.csv"]),
            event(EventKind::Modify(ModifyKind::Any), &["data/final.csv"]),
            event(rename, &["data", "archive"]),
        );
        let later = Instant::now() + DEBOUNCE * 2;
        let mut sets = Vec::new();
        for events in [
            vec![first.clone(), second.clone()],
            vec![first, write, second],
        ] {
            let one_at_a_time = events.iter().map(|event| vec![event.clone()]).collect();
            for batches in [vec![events], one_at_a_time] {
                let mut known = indexes.next().unwrap();
                let mut changes = Vec::new();
                for batch in batches {
                    changes.extend(known.handle(batch));
                }
                changes.extend(
                    known
                        .settle(later)
                        .into_iter()
                        .flat_map(|found| found.changes),
                );
                sets.push(changes);
            }
        }

        let path = PathBuf::from;
        let renamed = |from: &str, to: &str| Change::Renamed {
            from: PathBuf::from(from),
            to: PathBuf::from(to),
        };
        let plain = [
            renamed("draft.csv", "data/final.csv"),
            renamed("data", "archive"),
            Change::Changed(path("archive/final.csv")),
        ];
        let written = [
            renamed("draft.csv", "data/final.csv"),
            Change::Changed(path("data/final.csv")),
            renamed("data", "archive"),
        ];
        assert_eq!(
            sets,
            [&plain, &plain, &written, &written].map(|set| set.to_vec())
        );
    }

    #[test]
    fn keeps_a_rename_of_a_file_found_before_its_create_came() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        let mut known = known_in(root);
        let event = |kind, names: &[&str]| {
            let event = names.iter().fold(notify::Event::new(kind), |event, name| {
                event.add_path(root.join(name))
            });
            DebouncedEvent::new(event, Instant::now())
        };
        let create = EventKind::Create(notify::event::CreateKind::Any);

        // Walking the new folder finds the file. It is renamed after its create was handed on
        // and before the watcher handles it, so the create names a path that is gone, and the
        // rename's event comes later.
        write(root, "data/a.csv", "a");
        let mut changes = known.handle(vec![event(create, &["data"])]);
        fs::rename(root.join("data/a.csv"), root.join("data/b.csv")).unwrap();
        changes.extend(known.handle(vec![event(create, &["data/a.csv"])]));
        let rename = EventKind::Modify(ModifyKind::Name(RenameMode::Both));
        changes.extend(known.handle(vec![event(rename, &["data/a.csv", "data/b.csv"])]));

        let path = PathBuf::from;
        assert_eq!(
            changes,
            [
                Change::Created(path("data")),
                Change::Created(path("data/a.csv")),
                Change::Changed(path("data/a.csv")),
                Change::Renamed {
                    from: path("data/a.csv"),
                    to: path("data/b.csv"),
                },
            ]
        );
    }

    #[test]
    fn reports_a_file_written_into_a_new_folder_only_as_created() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        let mut known = known_in(root);

        write(root, "analysis/plot_ph.py", "x");
        // As inotify can report `mkdir -p analysis` and a file written into it right after,
        // without the file's create.
        let folder = notify::Event::new(EventKind::Create(notify::event::CreateKind::Folder))
            .add_path(root.join("analysis"));
        let edit = notify::Event::new(EventKind::Modify(ModifyKind::Any))
            .add_path(root.join("analysis/plot_ph.py"));
        let changes = known.handle(vec![
            DebouncedEvent::new(folder, Instant::now()),
            DebouncedEvent::new(edit, Instant::now()),
        ]);

        assert_eq!(
            changes,
            ["analysis", "analysis/plot_ph.py"].map(|path| Change::Created(PathBuf::from(path)))
        );
    }

    #[test]
    fn finds_the_paths_right_inside_a_folder_whatever_their_names() {
        let paths: BTreeSet<PathBuf> = [
            "data",
            "data/x",
            "data/x/deep/a.csv",
            "data/x-y.csv",
            "data/x.csv",
            "data/x0/b.csv",
            "data/y",
            "data2/c.csv",
        ]
        .map(PathBuf::from)
        .into();

        // A name that starts with another sorts after what is in the other, and a folder only
        // known by what is in it is no path of its own.
        assert_eq!(
            children(&paths, Path::new("data")),
            ["data/x", "data/x-y.csv", "data/x.csv", "data/y"].map(PathBuf::from)
        );
    }

    #[test]
    fn reports_a_swap_and_a_rename_after_it_as_renames() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        for name in ["site-a.csv", "site-b.csv"] {
            fs::write(root.join(name), name).unwrap();
        }
        let [mut together, mut apart] = [known_in(root), known_in(root)];
        fs::rename(root.join("site-a.csv"), root.join("swap.tmp")).unwrap();
        fs::rename(root.join("site-b.csv"), root.join("site-a.csv")).unwrap();
        fs::rename(root.join("swap.tmp"), root.join("site-b.csv")).unwrap();
        fs::rename(root.join("site-a.csv"), root.join("site-c.csv")).unwrap();

        // The debouncer joins those steps into a rename from site-a.csv to site-b.csv and one
        // from site-b.csv to site-c.csv, and its tick can hand them on together or one at a time.
        // Either way nothing was written over site-b.csv, though site-a.csv, the first rename's
        // source, is gone.
        let rename = |from: &str, to: &str| {
            let event = notify::Event::new(EventKind::Modify(ModifyKind::Name(RenameMode::Both)))
                .add_path(root.join(from))
                .add_path(root.join(to));
            DebouncedEvent::new(event, Instant::now())
        };
        let (first, second) = (
            rename("site-a.csv", "site-b.csv"),
            rename("site-b.csv", "site-c.csv"),
        );
        let mut sets = [
            together.handle(vec![first.clone(), second.clone()]),
            [apart.handle(vec![first]), apart.handle(vec![second])].concat(),
        ];
        // Once every event that could settle them has come.
        let later = Instant::now() + DEBOUNCE * 2;
        for (known, changes) in [&mut together, &mut apart].into_iter().zip(&mut sets) {
            changes.extend(
                known
                    .settle(later)
                    .into_iter()
                    .flat_map(|found| found.changes),
            );
        }

        let path = PathBuf::from;
        let renames = [
            Change::Renamed {
                from: path("site-a.csv"),
                to: path("site-b.csv"),
            },
            Change::Renamed {
                from: path("site-b.csv"),
                to: path("site-c.csv"),
            },
        ];
        assert_eq!(sets, [renames.clone(), renames]);
    }
}
