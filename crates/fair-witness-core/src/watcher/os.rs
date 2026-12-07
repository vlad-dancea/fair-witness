use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::anyhow;
use notify_debouncer_full::notify::{self, RecommendedWatcher, RecursiveMode, WatcherKind};
use notify_debouncer_full::{
    Config, DebounceEventResult, Debouncer, RecommendedCache, new_debouncer_opt,
};
use tokio::sync::mpsc::UnboundedSender;

/// The command that starts the live watcher again.
pub(super) const RESTART: &str = "fair-witness run";

/// What the debouncer hands on: the events of a batch, with when it handed them on.
pub(super) type Delivery = (Instant, DebounceEventResult);

pub(super) fn start(
    root: &Path,
    debounce: Duration,
    sender: UnboundedSender<Delivery>,
) -> notify::Result<Debouncer<RecommendedWatcher, RecommendedCache>> {
    // A link can lead to a share with more folders than the system lets a user watch, and what
    // changes there is not the project's, which `walk` and the model's tools also stay out of.
    let config = Config::default()
        .with_timeout(debounce)
        .with_notify_config(notify::Config::default().with_follow_symlinks(false));
    let mut debouncer = new_debouncer_opt::<_, RecommendedWatcher, _>(
        config,
        move |result| {
            let _ = sender.send((Instant::now(), result));
        },
        RecommendedCache::new(),
    )?;
    debouncer.watch(root, RecursiveMode::Recursive)?;
    Ok(debouncer)
}

/// The folder `error` is about, if it names one, and what went wrong, with the setting and the
/// command that raise the limit when the system's limit on inotify was reached, and then
/// `restart`, the command to start again.
pub(crate) fn explain(mut error: notify::Error, restart: &str) -> (Option<PathBuf>, String) {
    let folder = error.paths.first().cloned();
    // notify's message would name the paths again.
    error.paths.clear();
    let limit = match &error.kind {
        notify::ErrorKind::MaxFilesWatch => Some(("max_user_watches", "watched folders", 524_288)),
        // Each program that watches folders opens at least one inotify instance, which also
        // counts as an open file, and fair-witness opens few others.
        #[cfg(target_os = "linux")]
        notify::ErrorKind::Io(e)
            if rustix::io::Errno::from_io_error(e) == Some(rustix::io::Errno::MFILE) =>
        {
            Some(("max_user_instances", "inotify instances", 1024))
        }
        _ => None,
    };
    let Some((setting, what, fallback)) = limit else {
        return (folder, error.to_string());
    };
    // Linux 5.11 and later size the limit on watches by the memory, so a fixed number could
    // lower it.
    let current = fs::read_to_string(format!("/proc/sys/fs/inotify/{setting}"))
        .ok()
        .and_then(|value| value.trim().parse::<u64>().ok());
    let (limit, raised) = match current {
        Some(current) => (format!("{current} {what}"), current.saturating_mul(2)),
        None => (what.to_string(), fallback),
    };
    let cause = format!(
        "the limit of {limit} per user (fs.inotify.{setting}) is reached. Raise it with \
         `sudo sysctl fs.inotify.{setting}={raised}` and start `{restart}` again"
    );
    (folder, cause)
}

/// What a watch error says when it keeps watching from starting, with `restart`, the command to
/// start again.
pub(crate) fn not_started(error: notify::Error, root: &Path, restart: &str) -> anyhow::Error {
    let (folder, cause) = explain(error, restart);
    anyhow!(
        "could not watch {}: {cause}",
        folder.as_deref().unwrap_or(root).display()
    )
}

/// What a watch error says while watching goes on, which leaves the folder it names unwatched.
pub(super) fn unwatched(error: notify::Error) -> String {
    match explain(error, RESTART) {
        (Some(folder), cause) => format!(
            "could not watch {}, so changes in it go unseen: {cause}",
            folder.display()
        ),
        (None, cause) => cause,
    }
}

/// Whether `error`, from a watcher of the `backend` kind, means that notify stopped watching the
/// project folder at `root`, so that no event comes any more. notify on Windows names the folder
/// of its one watch in each error from reading it and then drops the watch, except after a
/// notification it could not read, which it follows with a rescan. The other backends go on
/// watching after an error that names the project folder, such as inotify's when it cannot list
/// the folder to watch the folders in it.
pub(crate) fn stops_watching(backend: WatcherKind, root: &Path, error: &notify::Error) -> bool {
    let unreadable = matches!(
        &error.kind,
        notify::ErrorKind::Io(e) if e.kind() == io::ErrorKind::InvalidData
    );
    backend == WatcherKind::ReadDirectoryChangesWatcher
        && !unreadable
        && error.paths.first().is_some_and(|folder| folder == root)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stops_only_on_windows_for_an_error_that_names_the_project_folder() {
        let windows = WatcherKind::ReadDirectoryChangesWatcher;
        let root = Path::new("/project");
        let failed = |kind| notify::Error::io(io::Error::from(kind));
        let denied = || failed(io::ErrorKind::PermissionDenied).add_path(root.to_path_buf());

        assert!(stops_watching(windows, root, &denied()));
        let in_folder = failed(io::ErrorKind::PermissionDenied).add_path(root.join("private"));
        assert!(!stops_watching(windows, root, &in_folder));
        assert!(!stops_watching(
            windows,
            root,
            &notify::Error::generic("the event queue broke")
        ));
        let unreadable = failed(io::ErrorKind::InvalidData).add_path(root.to_path_buf());
        assert!(!stops_watching(windows, root, &unreadable));
        // inotify keeps the watch on the project folder when it cannot list the folders in it.
        assert!(!stops_watching(WatcherKind::Inotify, root, &denied()));
        assert!(!stops_watching(WatcherKind::Fsevent, root, &denied()));
    }
}
