use std::path::Path;

use serde::{Deserialize, Serialize};

/// The storage a recorded folder or path is on.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Storage {
    pub kind: StorageKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filesystem: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sync: Option<String>,
}

/// What kind of storage a path is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StorageKind {
    Local,
    Network,
    Removable,
    Sync,
    Unknown,
}

pub(crate) struct Volumes {
    root: Storage,
}

impl Volumes {
    pub(crate) fn new(_root: &Path) -> Self {
        Self {
            root: Storage {
                kind: StorageKind::Unknown,
                filesystem: None,
                sync: None,
            },
        }
    }

    pub(crate) fn root(&self) -> &Storage {
        &self.root
    }

    /// `device` is the st_dev of the path, or of its parent when the path is gone, None on Windows.
    pub(crate) fn kind(&mut self, _path: &Path, _device: Option<u64>) -> StorageKind {
        self.root.kind
    }
}

/// st_dev on Unix, None elsewhere.
pub(crate) fn device(metadata: &std::fs::Metadata) -> Option<u64> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Some(metadata.dev())
    }
    #[cfg(not(unix))]
    {
        let _ = metadata;
        None
    }
}
