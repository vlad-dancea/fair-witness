//! The folders the model may never read, whatever the noise rules say.

use std::path::Path;

use crate::project::DIR_NAME;

/// Folders that hold credentials: `.fair-witness/` keeps the DAMAP login and the API key, and
/// a `.git` folder's `config` can hold a token in a remote's URL. Both are skipped by their exact
/// name at any depth, since a subfolder gets its own when someone runs `setup` or `git init` in
/// it. The watcher never reports them either. No rule and no ignore file can change this.
pub(crate) struct ReadBoundary;

impl ReadBoundary {
    const FOLDERS: [&str; 2] = [DIR_NAME, ".git"];

    /// Whether `relative`, a path relative to the project folder, is or lies inside one of the
    /// folders.
    pub(crate) fn contains(relative: &Path) -> bool {
        relative.components().any(|component| {
            Self::FOLDERS
                .iter()
                .any(|name| component.as_os_str() == *name)
        })
    }
}
