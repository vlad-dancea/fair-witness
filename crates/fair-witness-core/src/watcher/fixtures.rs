use std::fs;
use std::path::Path;
use std::time::Duration;

/// The debounce that the watcher's tests run with, short so that they stay quick.
pub(super) const DEBOUNCE: Duration = Duration::from_millis(50);

pub(super) const CARGO_TAG: &str = "Signature: 8a477f597d28d172789f06886806bc55\n\
    # This file is a cache directory tag created by cargo.\n";

pub(super) fn write(root: &Path, path: &str, contents: &str) {
    let path = root.join(path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, contents).unwrap();
}
