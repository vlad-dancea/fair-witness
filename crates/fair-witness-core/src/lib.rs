//! Watching a research project folder and reviewing its changes against the project's DMP,
//! without a terminal interface.

#![deny(clippy::print_stdout, clippy::print_stderr)]

mod boundary;
pub mod damap;
pub mod dmp;
pub mod escape;
mod history;
pub mod model;
pub mod net;
pub mod project;
pub mod recorder;
pub mod review;
pub mod session;
pub mod state;
#[cfg(any(test, feature = "testing"))]
pub mod testing;
pub mod watcher;

use std::borrow::Cow;
use std::ffi::OsString;
use std::io;
use std::path::{Component, MAIN_SEPARATOR_STR, Path, PathBuf, Prefix};
use std::time::Duration;

use jiff::{Timestamp, Unit};

/// The canonical form of `path`, as `std::fs::canonicalize` gives it, with a separator at the
/// end when it names a Windows share root, such as `\\?\UNC\host\share`. Without the separator
/// the root has no root directory component while each path in it has one, so that a path
/// relative to it would start with a separator.
#[expect(
    clippy::disallowed_methods,
    reason = "the one place that calls std::fs::canonicalize"
)]
pub fn canonicalize(path: impl AsRef<Path>) -> io::Result<PathBuf> {
    std::fs::canonicalize(path).map(with_root_dir)
}

pub(crate) fn with_root_dir(mut path: PathBuf) -> PathBuf {
    if !path.components().any(|c| c == Component::RootDir) {
        path.as_mut_os_string().push(MAIN_SEPARATOR_STR);
    }
    path
}

/// `path` as a message shows it. Windows gives a canonical path in the verbatim form, such as
/// `\\?\C:\x` or `\\?\UNC\host\share\x`, and a message shows `C:\x` or `\\host\share\x` instead.
/// A path on a drive keeps the verbatim form when its plain form could name another file, as for
/// a name that ends in a dot or a device name such as `aux`. Code that opens a file uses `path`,
/// never this form.
pub fn shown(path: &Path) -> Cow<'_, Path> {
    let mut components = path.components();
    let Some(Component::Prefix(prefix)) = components.next() else {
        return Cow::Borrowed(path);
    };
    match prefix.kind() {
        Prefix::VerbatimDisk(_) => Cow::Borrowed(dunce::simplified(path)),
        Prefix::VerbatimUNC(host, share) => {
            let mut plain = OsString::from(r"\\");
            plain.push(host);
            plain.push(r"\");
            plain.push(share);
            let mut plain = PathBuf::from(plain);
            plain.extend(components);
            Cow::Owned(plain)
        }
        _ => Cow::Borrowed(path),
    }
}

/// The time to the millisecond, which is as fine as the logs and the recording need.
pub(crate) fn now() -> Timestamp {
    let now = Timestamp::now();
    now.round(Unit::Millisecond).unwrap_or(now)
}

/// `duration` in whole milliseconds, as the logs give a duration.
pub(crate) fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

/// `duration` as a message says it, in minutes when it is a whole number of them.
pub fn spoken(duration: Duration) -> String {
    match duration.as_secs() {
        seconds if seconds >= 120 && seconds % 60 == 0 => format!("{} minutes", seconds / 60),
        seconds => format!("{seconds} s"),
    }
}

#[cfg(all(test, windows))]
mod tests {
    use std::path::Path;

    use super::shown;

    fn shows(path: &str) -> String {
        shown(Path::new(path)).display().to_string()
    }

    #[test]
    fn shows_a_path_on_a_drive_in_the_plain_form() {
        assert_eq!(shows(r"\\?\C:\Users\ada\phd"), r"C:\Users\ada\phd");
        assert_eq!(shows(r"\\?\C:\"), r"C:\");
    }

    #[test]
    fn keeps_the_verbatim_form_of_a_path_whose_plain_form_names_another_file() {
        for path in [
            r"\\?\C:\Users\ada\phd\aux",
            r"\\?\C:\Users\ada\phd\data.",
            r"\\?\C:\Users\ada\phd\data ",
        ] {
            assert_eq!(shows(path), path);
        }
        let long = format!(r"\\?\C:\Users\ada\phd\{}", ["data"; 60].join(r"\"));
        assert_eq!(shows(&long), long);
    }

    #[test]
    fn shows_a_share_root_and_a_path_in_a_share_in_the_plain_form() {
        assert_eq!(shows(r"\\?\UNC\host.lan\Proj206\"), r"\\host.lan\Proj206\");
        assert_eq!(
            shows(r"\\?\UNC\host.lan\Proj206\phd\data"),
            r"\\host.lan\Proj206\phd\data"
        );
    }

    #[test]
    fn shows_a_path_in_the_plain_form_as_it_is() {
        assert_eq!(shows(r"C:\Users\ada\phd"), r"C:\Users\ada\phd");
        assert_eq!(shows(r"\\host.lan\Proj206\phd"), r"\\host.lan\Proj206\phd");
    }
}
