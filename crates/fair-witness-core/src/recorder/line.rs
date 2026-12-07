use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use super::storage::{Storage, StorageKind};

/// The version of the line format, which the start line of each session names.
pub const FORMAT: u32 = 2;

/// One line of a recording, with when it happened and the session it belongs to.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Line {
    pub time: Timestamp,
    /// The time of the session's start line, which names the session.
    pub session: Timestamp,
    #[serde(flatten)]
    pub record: Record,
}

/// What a line of a recording says.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "record", rename_all = "snake_case")]
pub enum Record {
    /// A session starts: what records, and on which storage the project folder is.
    Start {
        format: u32,
        version: String,
        os: String,
        backend: String,
        storage: Storage,
    },
    /// The system reported an event for a path.
    Event {
        event: EventName,
        /// Relative to the project folder, `.` for the folder itself, written as
        /// `escape::path` writes it.
        path: String,
        /// What the path was when the event arrived.
        entry: Entry,
        /// The size when the event arrived, for a file.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        size: Option<u64>,
        storage: StorageKind,
        /// The number the system gave both halves of a rename.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tracker: Option<usize>,
    },
    /// A file that makes `run` skip its folder was there when the session started.
    Marker {
        /// Relative to the project folder, written as `escape::path` writes it.
        path: String,
    },
    /// Events may be missing from here on, for the folder named or for any.
    Gap {
        reason: GapReason,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        path: Option<String>,
        message: String,
    },
    /// The recorder was running at this time.
    Alive,
    /// The session ends.
    Stop { reason: StopReason },
}

impl Record {
    /// The value of the line's `record` field.
    pub fn name(&self) -> &'static str {
        match self {
            Self::Start { .. } => "start",
            Self::Event { .. } => "event",
            Self::Marker { .. } => "marker",
            Self::Gap { .. } => "gap",
            Self::Alive => "alive",
            Self::Stop { .. } => "stop",
        }
    }
}

/// The kind of an event, as notify names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventName {
    Create,
    CreateFile,
    CreateFolder,
    Remove,
    RemoveFile,
    RemoveFolder,
    Write,
    Metadata,
    Modify,
    RenameFrom,
    RenameTo,
    Rename,
    CloseWrite,
    /// Already in a new folder when the recorder started watching it.
    Found,
    Other,
}

/// What a path was when its event arrived.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Entry {
    File,
    Folder,
    Link,
    Other,
    Gone,
    Unreadable,
}

/// Why events may be missing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GapReason {
    /// The system dropped events because too many came at once.
    Overflow,
    /// A folder could not be watched, so its events go unseen.
    Unwatched,
    /// The system reported an error that names no folder.
    Error,
}

/// Why a session ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StopReason {
    /// Ctrl+C, SIGTERM, `fair-witness record stop`, or on Windows a closed console window, a
    /// sign-out or a shutdown.
    Stopped,
    /// The recording reached its size limit.
    SizeLimit,
    /// The project folder was moved or deleted.
    FolderGone,
    /// The system stopped delivering events, or the recorder failed with an error.
    Failed,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_each_record_as_one_flat_object() {
        let session: Timestamp = "2026-12-03T10:00:00.123Z".parse().unwrap();
        let time: Timestamp = "2026-12-03T10:00:01.5Z".parse().unwrap();
        let lines = [
            (
                Record::Event {
                    event: EventName::RenameFrom,
                    path: "data/a.csv".to_string(),
                    entry: Entry::Gone,
                    size: None,
                    storage: StorageKind::Local,
                    tracker: Some(7),
                },
                r#"{"time":"2026-12-03T10:00:01.5Z","session":"2026-12-03T10:00:00.123Z","record":"event","event":"rename_from","path":"data/a.csv","entry":"gone","storage":"local","tracker":7}"#,
            ),
            (
                Record::Marker {
                    path: "env/pyvenv.cfg".to_string(),
                },
                r#"{"time":"2026-12-03T10:00:01.5Z","session":"2026-12-03T10:00:00.123Z","record":"marker","path":"env/pyvenv.cfg"}"#,
            ),
        ];

        for (record, expected) in lines {
            let line = Line {
                time,
                session,
                record,
            };

            let text = serde_json::to_string(&line).unwrap();

            assert_eq!(text, expected);
            assert_eq!(serde_json::from_str::<Line>(&text).unwrap(), line);
        }
    }

    #[test]
    fn names_each_record_as_its_line_does() {
        let records = [
            Record::Start {
                format: FORMAT,
                version: "1.2.3".to_string(),
                os: "linux".to_string(),
                backend: "inotify".to_string(),
                storage: Storage {
                    kind: StorageKind::Local,
                    filesystem: None,
                    sync: None,
                },
            },
            Record::Event {
                event: EventName::Found,
                path: "a".to_string(),
                entry: Entry::File,
                size: None,
                storage: StorageKind::Local,
                tracker: None,
            },
            Record::Marker {
                path: "env/pyvenv.cfg".to_string(),
            },
            Record::Gap {
                reason: GapReason::Error,
                path: None,
                message: "lost".to_string(),
            },
            Record::Alive,
            Record::Stop {
                reason: StopReason::Failed,
            },
        ];

        for record in records {
            let value = serde_json::to_value(&record).unwrap();
            assert_eq!(value["record"], record.name());
        }
    }
}
