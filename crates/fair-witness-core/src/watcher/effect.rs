use std::path::PathBuf;

use notify_debouncer_full::DebouncedEvent;
use notify_debouncer_full::notify::EventKind;
use notify_debouncer_full::notify::event::{ModifyKind, RenameMode};

/// What an event does to the folder, which is all the watcher asks of `notify::EventKind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Effect {
    Create,
    Remove,
    Rename(RenameMode),
    /// A write to a file, or to something notify does not say more about.
    Write,
    /// A modify that notify could not classify.
    Unclassified,
    /// A change to a file's metadata, such as its permissions or times.
    Metadata,
    /// A read, or an event that carries no change.
    Other,
}

impl Effect {
    pub(super) fn of(kind: &EventKind) -> Self {
        match kind {
            EventKind::Create(_) => Self::Create,
            EventKind::Remove(_) => Self::Remove,
            EventKind::Modify(ModifyKind::Name(mode)) => Self::Rename(*mode),
            EventKind::Modify(ModifyKind::Any | ModifyKind::Data(_)) => Self::Write,
            EventKind::Modify(ModifyKind::Other) => Self::Unclassified,
            EventKind::Modify(ModifyKind::Metadata(_)) => Self::Metadata,
            EventKind::Access(_) | EventKind::Any | EventKind::Other => Self::Other,
        }
    }

    /// Whether the event moves a path: it makes it appear, goes, or lands it under another name.
    pub(super) fn moves(self) -> bool {
        matches!(self, Self::Create | Self::Remove | Self::Rename(_))
    }

    /// Whether the event can make a change, which a read or a change to a file's metadata cannot.
    pub(super) fn can_change(self) -> bool {
        self.moves() || matches!(self, Self::Write | Self::Unclassified)
    }

    /// Whether the event counts as writing a noise marker, such as a cache tag. Opening a marker
    /// to read it is an event too, so reads do not count, and neither does a modify that notify
    /// could not classify.
    pub(super) fn writes_marker(self) -> bool {
        self.moves() || self == Self::Write
    }
}

/// Where a create or a rename put a file or a folder.
pub(super) fn arrived_at(event: &DebouncedEvent) -> Option<PathBuf> {
    match Effect::of(&event.kind) {
        Effect::Create | Effect::Rename(RenameMode::To) => event.paths.first().cloned(),
        Effect::Rename(RenameMode::Both) => event.paths.get(1).cloned(),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use notify_debouncer_full::notify::event::{
        AccessKind, CreateKind, DataChange, MetadataKind, RemoveKind,
    };

    use super::*;

    #[test]
    fn says_which_events_move_a_path_make_a_change_or_write_a_marker() {
        // (kind, moves, can change, writes a marker)
        let table = [
            (EventKind::Create(CreateKind::File), true, true, true),
            (EventKind::Remove(RemoveKind::File), true, true, true),
            (
                EventKind::Modify(ModifyKind::Name(RenameMode::Both)),
                true,
                true,
                true,
            ),
            (
                EventKind::Modify(ModifyKind::Data(DataChange::Any)),
                false,
                true,
                true,
            ),
            (EventKind::Modify(ModifyKind::Any), false, true, true),
            (EventKind::Modify(ModifyKind::Other), false, true, false),
            (
                EventKind::Modify(ModifyKind::Metadata(MetadataKind::Any)),
                false,
                false,
                false,
            ),
            (EventKind::Access(AccessKind::Read), false, false, false),
            (EventKind::Any, false, false, false),
        ];
        for (kind, moves, can_change, writes_marker) in table {
            let effect = Effect::of(&kind);
            assert_eq!(
                (effect.moves(), effect.can_change(), effect.writes_marker()),
                (moves, can_change, writes_marker),
                "{kind:?}"
            );
        }
    }
}
