//! Starts the system's folder watch and says why one failed.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::anyhow;
use notify_debouncer_full::notify::{self, RecommendedWatcher, RecursiveMode};
use notify_debouncer_full::{DebounceEventResult, Debouncer, RecommendedCache, new_debouncer_opt};
use tokio::sync::mpsc::UnboundedSender;

/// What the debouncer sends: each batch of events, with when it handed the batch on.
pub(super) type Batch = (Instant, DebounceEventResult);

/// A debouncer that watches `root` and sends each batch to `sender` with when it handed it on.
pub(super) fn start(
    root: &Path,
    debounce: Duration,
    sender: UnboundedSender<Batch>,
) -> notify::Result<Debouncer<RecommendedWatcher, RecommendedCache>> {
    // A link can lead to a share with more folders than the system lets a user watch, and what
    // changes there is not the project's, which `walk` and the model's tools also stay out of.
    let config = notify::Config::default().with_follow_symlinks(false);
    let mut debouncer = new_debouncer_opt::<_, RecommendedWatcher, _>(
        debounce,
        None,
        move |result| {
            let _ = sender.send((Instant::now(), result));
        },
        RecommendedCache::new(),
        config,
    )?;
    debouncer.watch(root, RecursiveMode::Recursive)?;
    Ok(debouncer)
}

/// The folder `error` is about, if it names one, and what went wrong, with the setting and the
/// command that raise the limit when the system's limit on inotify was reached.
pub(super) fn explain(mut error: notify::Error) -> (Option<PathBuf>, String) {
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
         `sudo sysctl fs.inotify.{setting}={raised}` and start `fair-witness run` again"
    );
    (folder, cause)
}

/// Why watching `root` could not start.
pub(super) fn not_started(error: notify::Error, root: &Path) -> anyhow::Error {
    let (folder, cause) = explain(error);
    anyhow!(
        "could not watch {}: {cause}",
        folder.as_deref().unwrap_or(root).display()
    )
}

/// What a watch error says while watching goes on, which leaves the folder it names unwatched.
pub(super) fn unwatched(error: notify::Error) -> String {
    match explain(error) {
        (Some(folder), cause) => format!(
            "could not watch {}, so changes in it go unseen: {cause}",
            folder.display()
        ),
        (None, cause) => cause,
    }
}
