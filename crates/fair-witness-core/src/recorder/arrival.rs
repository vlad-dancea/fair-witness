use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};

use jiff::Timestamp;
use notify::event::{AccessKind, AccessMode, CreateKind, ModifyKind, RemoveKind, RenameMode};
use notify::{ErrorKind, Event, EventKind};

use super::RESTART;
use super::line::{Entry, EventName, GapReason, Record};
use super::storage::{Volumes, device};
use crate::escape;
use crate::project::DIR_NAME;
use crate::watcher::{explain, missing};

/// What notify reported, with what the callback saw when it arrived.
pub(super) struct Arrival {
    pub(super) time: Timestamp,
    pub(super) result: notify::Result<Event>,
    /// One for each of the event's paths, or none for an event that is not recorded.
    pub(super) stats: Vec<Stat>,
}

/// A path as it was when its event arrived.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Stat {
    pub(super) entry: Entry,
    pub(super) size: Option<u64>,
    /// The path's st_dev, or its parent's when the path is gone.
    pub(super) device: Option<u64>,
}

/// A folder to watch after an event, and whether to record what is already in it.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Walk {
    pub(super) folder: PathBuf,
    pub(super) found: bool,
}

impl Arrival {
    /// Stamps the time and looks at each path at once, so that the size is the one at arrival.
    pub(super) fn now(result: notify::Result<Event>) -> Self {
        let time = Timestamp::now();
        let stats = match &result {
            Ok(event) if name(&event.kind).is_some() => {
                event.paths.iter().map(|path| stat(path)).collect()
            }
            _ => Vec::new(),
        };
        Self {
            time,
            result,
            stats,
        }
    }
}

pub(super) fn stat(path: &Path) -> Stat {
    let error = match fs::symlink_metadata(path) {
        Ok(metadata) => {
            let kind = metadata.file_type();
            let entry = if kind.is_file() {
                Entry::File
            } else if kind.is_dir() {
                Entry::Folder
            } else if kind.is_symlink() {
                Entry::Link
            } else {
                Entry::Other
            };
            return Stat {
                entry,
                size: kind.is_file().then_some(metadata.len()),
                device: device(&metadata),
            };
        }
        Err(e) => e,
    };
    let gone = missing(&error);
    let device = path
        .parent()
        .and_then(|parent| fs::symlink_metadata(parent).ok())
        .and_then(|metadata| device(&metadata));
    Stat {
        entry: if gone { Entry::Gone } else { Entry::Unreadable },
        size: None,
        device,
    }
}

/// The name an event of `kind` is recorded under, or `None` for one that is not recorded.
pub(super) fn name(kind: &EventKind) -> Option<EventName> {
    Some(match kind {
        EventKind::Create(CreateKind::File) => EventName::CreateFile,
        EventKind::Create(CreateKind::Folder) => EventName::CreateFolder,
        EventKind::Create(_) => EventName::Create,
        EventKind::Remove(RemoveKind::File) => EventName::RemoveFile,
        EventKind::Remove(RemoveKind::Folder) => EventName::RemoveFolder,
        EventKind::Remove(_) => EventName::Remove,
        EventKind::Modify(ModifyKind::Data(_)) => EventName::Write,
        EventKind::Modify(ModifyKind::Metadata(_)) => EventName::Metadata,
        EventKind::Modify(ModifyKind::Name(RenameMode::From)) => EventName::RenameFrom,
        EventKind::Modify(ModifyKind::Name(RenameMode::To)) => EventName::RenameTo,
        // inotify makes this one from the `From` and `To` it has already sent.
        EventKind::Modify(ModifyKind::Name(RenameMode::Both)) => return None,
        EventKind::Modify(ModifyKind::Name(_)) => EventName::Rename,
        EventKind::Modify(_) => EventName::Modify,
        EventKind::Access(AccessKind::Close(AccessMode::Write)) => EventName::CloseWrite,
        // Only inotify reports opens and reads, and a shell prompt that runs `git status`
        // opens every folder.
        EventKind::Access(_) => return None,
        EventKind::Other | EventKind::Any => EventName::Other,
    })
}

/// The records `arrival` makes, each with the folder to walk after it, if any.
pub(super) fn map(
    root: &Path,
    arrival: Arrival,
    volumes: &mut Volumes,
) -> Vec<(Record, Option<Walk>)> {
    let event = match arrival.result {
        Ok(event) => event,
        Err(error) => return vec![(gap(root, error), None)],
    };
    if event.need_rescan() {
        let message = event.info().map_or_else(
            || "the system dropped events because too many came at once".to_string(),
            str::to_string,
        );
        // FSEvents names the folder to look through again. inotify names none.
        let path = event
            .paths
            .first()
            .and_then(|folder| relative(root, folder));
        let gap = Record::Gap {
            reason: GapReason::Overflow,
            path,
            message,
        };
        let walk = Walk {
            folder: root.to_path_buf(),
            found: false,
        };
        return vec![(gap, Some(walk))];
    }
    let Some(name) = name(&event.kind) else {
        return Vec::new();
    };
    let tracker = event.tracker();
    event
        .paths
        .into_iter()
        .zip(arrival.stats)
        .filter_map(|(path, stat)| {
            let record = event_record(root, name, &path, stat, volumes, tracker)?;
            // A folder that arrives by a rename can be filled as it moves in, like a new one.
            let arrived = matches!(
                name,
                EventName::CreateFolder | EventName::Create | EventName::RenameTo
            );
            let walk = (arrived && stat.entry == Entry::Folder).then_some(Walk {
                folder: path,
                found: true,
            });
            Some((record, walk))
        })
        .collect()
}

/// The line for an event at `path`, or `None` for a path that `relative` leaves out.
pub(super) fn event_record(
    root: &Path,
    name: EventName,
    path: &Path,
    stat: Stat,
    volumes: &mut Volumes,
    tracker: Option<usize>,
) -> Option<Record> {
    Some(Record::Event {
        event: name,
        path: relative(root, path)?,
        entry: stat.entry,
        size: stat.size,
        storage: volumes.kind(path, stat.device),
        tracker,
    })
}

/// A watch that failed, for the folder it names, if any.
pub(super) fn gap(root: &Path, error: notify::Error) -> Record {
    let limit = matches!(error.kind, ErrorKind::MaxFilesWatch);
    let (folder, message) = explain(error, RESTART);
    let path = folder.as_deref().and_then(|folder| relative(root, folder));
    let reason = if path.is_some() || limit {
        GapReason::Unwatched
    } else {
        GapReason::Error
    };
    Record::Gap {
        reason,
        path,
        message,
    }
}

/// Whether `error` means that notify stopped watching the project folder at `root`, so that no
/// event comes any more. notify on Windows names the folder of its one watch in each error from
/// reading it and then drops the watch, except after a notification it could not read, which it
/// follows with a rescan. inotify, with a watch on each folder, and FSEvents send no error that
/// names the project folder.
pub(super) fn stops_watching(root: &Path, error: &notify::Error) -> bool {
    let unreadable =
        matches!(&error.kind, ErrorKind::Io(e) if e.kind() == io::ErrorKind::InvalidData);
    !unreadable && error.paths.first().is_some_and(|folder| folder == root)
}

/// `path` relative to `root` as the recording writes it, or `None` for a path outside `root`
/// or in a `.fair-witness/` folder, which the recorder writes to itself.
pub(super) fn relative(root: &Path, path: &Path) -> Option<String> {
    let relative = path.strip_prefix(root).ok()?;
    if relative
        .components()
        .any(|component| component == Component::Normal(DIR_NAME.as_ref()))
    {
        return None;
    }
    if relative.as_os_str().is_empty() {
        return Some(".".to_string());
    }
    Some(escape::path(relative))
}

#[cfg(test)]
mod tests {
    use std::io;

    use notify::event::Flag;

    use super::*;

    fn arrival(result: notify::Result<Event>) -> Arrival {
        Arrival::now(result)
    }

    #[test]
    fn records_dropped_events_as_an_overflow_gap_and_walks_the_folder_again() {
        let root = Path::new("/project");
        let mut volumes = Volumes::new(root);
        let rescan = Event::new(EventKind::Other).set_flag(Flag::Rescan);

        let records = map(root, arrival(Ok(rescan)), &mut volumes);

        assert_eq!(
            records,
            [(
                Record::Gap {
                    reason: GapReason::Overflow,
                    path: None,
                    message: "the system dropped events because too many came at once".to_string(),
                },
                Some(Walk {
                    folder: root.to_path_buf(),
                    found: false,
                }),
            )]
        );
    }

    #[test]
    fn records_a_watch_error_as_a_gap_for_its_folder() {
        let root = Path::new("/project");
        let mut volumes = Volumes::new(root);
        let denied = notify::Error::io(io::Error::from(io::ErrorKind::PermissionDenied))
            .add_path(root.join("private"));
        let lost = notify::Error::generic("the event queue broke");

        let records = map(root, arrival(Err(denied)), &mut volumes)
            .into_iter()
            .chain(map(root, arrival(Err(lost)), &mut volumes))
            .collect::<Vec<_>>();

        assert_eq!(
            records,
            [
                (
                    Record::Gap {
                        reason: GapReason::Unwatched,
                        path: Some("private".to_string()),
                        message: "permission denied".to_string(),
                    },
                    None,
                ),
                (
                    Record::Gap {
                        reason: GapReason::Error,
                        path: None,
                        message: "the event queue broke".to_string(),
                    },
                    None,
                ),
            ]
        );
    }

    #[test]
    fn stops_only_for_an_error_that_names_the_project_folder() {
        let root = Path::new("/project");
        let failed = |kind| notify::Error::io(io::Error::from(kind));
        let denied = failed(io::ErrorKind::PermissionDenied);

        assert!(stops_watching(root, &denied.add_path(root.to_path_buf())));
        let in_folder = failed(io::ErrorKind::PermissionDenied).add_path(root.join("private"));
        assert!(!stops_watching(root, &in_folder));
        assert!(!stops_watching(
            root,
            &notify::Error::generic("the event queue broke")
        ));
        // notify on Windows goes on watching after a notification it could not read.
        let unreadable = failed(io::ErrorKind::InvalidData).add_path(root.to_path_buf());
        assert!(!stops_watching(root, &unreadable));
    }

    #[test]
    fn leaves_out_reads_the_second_rename_and_its_own_files() {
        let root = Path::new("/project");
        let mut volumes = Volumes::new(root);
        let events = [
            Event::new(EventKind::Access(AccessKind::Open(AccessMode::Any)))
                .add_path(root.join("a")),
            Event::new(EventKind::Access(AccessKind::Close(AccessMode::Read)))
                .add_path(root.join("a")),
            Event::new(EventKind::Modify(ModifyKind::Name(RenameMode::Both)))
                .add_path(root.join("a"))
                .add_path(root.join("b")),
            Event::new(EventKind::Create(CreateKind::File))
                .add_path(root.join("data/.fair-witness/recording/events.jsonl")),
        ];

        for event in events {
            assert_eq!(
                map(root, arrival(Ok(event.clone())), &mut volumes),
                [],
                "{event:?}"
            );
        }
    }

    #[test]
    fn records_a_path_that_is_gone_as_gone() {
        let root = tempfile::tempdir().unwrap();
        let gone = root.path().join("gone.csv");
        let mut volumes = Volumes::new(root.path());
        let storage = volumes.root().kind;
        let close = Event::new(EventKind::Access(AccessKind::Close(AccessMode::Write)))
            .add_path(gone.clone())
            .add_path(root.path().to_path_buf());

        let records = map(root.path(), arrival(Ok(close)), &mut volumes);

        assert_eq!(stat(&gone).entry, Entry::Gone);
        assert_eq!(
            records,
            [
                (
                    Record::Event {
                        event: EventName::CloseWrite,
                        path: "gone.csv".to_string(),
                        entry: Entry::Gone,
                        size: None,
                        storage,
                        tracker: None,
                    },
                    None,
                ),
                (
                    Record::Event {
                        event: EventName::CloseWrite,
                        path: ".".to_string(),
                        entry: Entry::Folder,
                        size: None,
                        storage,
                        tracker: None,
                    },
                    None,
                ),
            ]
        );
    }
}
