//! Follows a path inside the project folder for the tools, one name at a time, so that the
//! checks hold for what the walk opens.

use std::collections::VecDeque;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};

use crate::escape;

/// As many links as Linux follows in one path, so that a loop of links ends.
const MAX_LINKS: usize = 40;

/// Follows `path` from the project folder one name at a time, without letting the system
/// follow a link: each folder is opened before the next name is looked up in it, and each
/// link is followed here. What is judged is then what was opened, whatever another process
/// renames meanwhile.
pub(super) fn walk(root: &Path, project: &Folder, path: &str) -> Result<Found, String> {
    let failed = |e: io::Error| format!("{path}: {e}");
    let outside = || format!("{path} is outside the project folder");
    let unescaped = escape::unescape(path).map_err(|e| format!("{path}: {e}"))?;
    let written = if unescaped.is_absolute() {
        unescaped.strip_prefix(root).map_err(|_| outside())?
    } else {
        &unescaped
    };
    // Each hop with whether it was written, so that its name counts, or comes from a link.
    let mut pending: VecDeque<(Hop, bool)> = hops(written)
        .ok_or_else(outside)?
        .into_iter()
        .map(|hop| (hop, true))
        .collect();
    // The filter looks for noise markers by path, so it judges what the walk opens only while
    // the project folder is still at its path.
    if !project.is_at(root) {
        return Err(format!(
            "{path}: the project folder was moved or replaced since the review started"
        ));
    }
    let mut folders = vec![project.try_clone().map_err(failed)?];
    let mut name = PathBuf::new();
    let mut name_is_link = false;
    let mut real = PathBuf::new();
    let mut end = None;
    let mut links = 0;
    while let Some((hop, written)) = pending.pop_front() {
        if end.is_some() {
            return Err(format!("{path}: not a folder"));
        }
        match hop {
            Hop::Parent => {
                if !real.pop() {
                    return Err(outside());
                }
                folders.pop();
                // From the folder a link led to, `..` leads to that folder's parent, not
                // to the link's, so the name continues from there.
                if written {
                    name.clone_from(&real);
                    name_is_link = false;
                }
            }
            Hop::Name(part) => {
                let folder = folders.last().expect("the project folder stays open");
                let entry = folder.entry(&part).map_err(failed)?;
                // A file system that ignores case or Unicode normalization, as macOS and
                // Windows do by default, also finds `.fair-witness` as `.FAIR-WITNESS`,
                // which the filter would not recognize.
                if !folder.names().map_err(failed)?.contains(&part) {
                    return Err(format!(
                        "{path}: nothing in its folder is named exactly {}, write names as \
                         list_dir shows them",
                        escape::path(Path::new(&part))
                    ));
                }
                if written {
                    name.push(&part);
                    name_is_link = matches!(entry, Entry::Link(_));
                }
                match entry {
                    Entry::Link(target) => {
                        links += 1;
                        if links > MAX_LINKS {
                            return Err(format!("{path}: too many links"));
                        }
                        let target = if target.is_absolute() {
                            // Canonical like the project folder, so that a link through
                            // another name for it, such as /var for /private/var on
                            // macOS, still leads inside.
                            let target = crate::canonicalize(&target).map_err(failed)?;
                            folders.truncate(1);
                            real.clear();
                            target
                                .strip_prefix(root)
                                .map_err(|_| outside())?
                                .to_path_buf()
                        } else {
                            target
                        };
                        for hop in hops(&target).ok_or_else(outside)?.into_iter().rev() {
                            pending.push_front((hop, false));
                        }
                    }
                    Entry::Folder(folder) => {
                        folders.push(folder);
                        real.push(&part);
                    }
                    entry => {
                        real.push(&part);
                        end = Some(entry);
                    }
                }
            }
        }
    }
    let entry = match end {
        Some(entry) => entry,
        None => Entry::Folder(folders.pop().expect("the project folder stays open")),
    };
    Ok(Found {
        name,
        name_is_link,
        real,
        entry,
    })
}

/// A path the tools walked.
pub(super) struct Found {
    /// The path as written, relative to the project folder, which is how the watcher and
    /// `list_dir` name it.
    pub(super) name: PathBuf,
    /// Whether `name` ends in a link, which the watcher does not judge as a folder.
    pub(super) name_is_link: bool,
    /// Where the path leads, relative to the project folder.
    pub(super) real: PathBuf,
    /// What it leads to, which is never a link.
    pub(super) entry: Entry,
}

enum Hop {
    Parent,
    Name(OsString),
}

/// The hops of a relative path, or nothing when it is not relative.
fn hops(path: &Path) -> Option<Vec<Hop>> {
    let mut hops = Vec::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => hops.push(Hop::Name(part.to_os_string())),
            Component::ParentDir => hops.push(Hop::Parent),
            Component::CurDir => {}
            Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    Some(hops)
}

/// What a name in a folder is, seen without following a link.
pub(super) enum Entry {
    Folder(Folder),
    File(fs::File),
    Link(PathBuf),
    /// A pipe, socket or device, which is never opened: a pipe would wait for a writer or take
    /// the data meant for the researcher's own reader.
    Other,
}

/// What `list_dir` shows of an entry.
pub(super) enum Listing {
    Folder,
    /// A regular file, or a link with its own size.
    File(u64),
    Other,
}

/// A folder opened on the way along a path.
#[cfg(unix)]
pub(super) struct Folder(std::os::fd::OwnedFd);

#[cfg(unix)]
impl Folder {
    pub(super) fn open(path: &Path) -> io::Result<Self> {
        use rustix::fs::{Mode, OFlags};

        // Should a pipe or a link have taken the folder's place, neither wait for a writer
        // nor follow the link.
        let flags = OFlags::RDONLY
            | OFlags::DIRECTORY
            | OFlags::NOFOLLOW
            | OFlags::NONBLOCK
            | OFlags::CLOEXEC;
        Ok(Self(rustix::fs::open(path, flags, Mode::empty())?))
    }

    fn try_clone(&self) -> io::Result<Self> {
        Ok(Self(self.0.try_clone()?))
    }

    /// Whether `path`, without following a link at its end, is this folder.
    pub(super) fn is_at(&self, path: &Path) -> bool {
        let (Ok(opened), Ok(named)) = (rustix::fs::fstat(&self.0), rustix::fs::lstat(path)) else {
            return false;
        };
        (opened.st_dev, opened.st_ino) == (named.st_dev, named.st_ino)
    }

    fn entry(&self, name: &OsStr) -> io::Result<Entry> {
        use rustix::fs::{AtFlags, FileType, Mode, OFlags};
        use std::os::unix::ffi::OsStringExt;

        let stat = rustix::fs::statat(&self.0, name, AtFlags::SYMLINK_NOFOLLOW)?;
        match FileType::from_raw_mode(stat.st_mode) {
            FileType::Symlink => {
                let target = rustix::fs::readlinkat(&self.0, name, Vec::new())?;
                Ok(Entry::Link(OsString::from_vec(target.into_bytes()).into()))
            }
            FileType::Directory | FileType::RegularFile => {
                // Should a link or a pipe have taken its place since, neither follow the link
                // nor wait for a writer.
                let opened = rustix::fs::openat(
                    &self.0,
                    name,
                    OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
                    Mode::empty(),
                )?;
                Ok(
                    match FileType::from_raw_mode(rustix::fs::fstat(&opened)?.st_mode) {
                        FileType::Directory => Entry::Folder(Self(opened)),
                        FileType::RegularFile => Entry::File(opened.into()),
                        _ => Entry::Other,
                    },
                )
            }
            _ => Ok(Entry::Other),
        }
    }

    fn names(&self) -> io::Result<Vec<OsString>> {
        use std::os::unix::ffi::OsStrExt;

        let mut names = Vec::new();
        for entry in rustix::fs::Dir::read_from(&self.0)?.flatten() {
            let name = entry.file_name();
            if name != c"." && name != c".." {
                names.push(OsStr::from_bytes(name.to_bytes()).to_os_string());
            }
        }
        Ok(names)
    }

    pub(super) fn list(&self) -> io::Result<Vec<(OsString, Option<Listing>)>> {
        use rustix::fs::{AtFlags, FileType};

        Ok(self
            .names()?
            .into_iter()
            .map(|name| {
                let kind = rustix::fs::statat(&self.0, &name, AtFlags::SYMLINK_NOFOLLOW)
                    .ok()
                    .map(|stat| match FileType::from_raw_mode(stat.st_mode) {
                        FileType::Directory => Listing::Folder,
                        FileType::RegularFile | FileType::Symlink => {
                            Listing::File(stat.st_size.try_into().unwrap_or_default())
                        }
                        _ => Listing::Other,
                    });
                (name, kind)
            })
            .collect())
    }
}

/// A folder on the way along a path. The standard library cannot open a name inside an opened
/// folder here, so a link that takes a folder's place after it was looked at is followed.
#[cfg(not(unix))]
pub(super) struct Folder(PathBuf);

#[cfg(not(unix))]
impl Folder {
    pub(super) fn open(path: &Path) -> io::Result<Self> {
        Ok(Self(path.to_path_buf()))
    }

    fn try_clone(&self) -> io::Result<Self> {
        Ok(Self(self.0.clone()))
    }

    /// Whether `path` leads to this folder without a link.
    pub(super) fn is_at(&self, path: &Path) -> bool {
        crate::canonicalize(path).is_ok_and(|canonical| canonical == self.0)
    }

    fn names(&self) -> io::Result<Vec<OsString>> {
        Ok(fs::read_dir(&self.0)?
            .flatten()
            .map(|entry| entry.file_name())
            .collect())
    }

    fn entry(&self, name: &OsStr) -> io::Result<Entry> {
        let path = self.0.join(name);
        let metadata = fs::symlink_metadata(&path)?;
        Ok(if metadata.is_symlink() {
            Entry::Link(fs::read_link(&path)?)
        } else if metadata.is_dir() {
            Entry::Folder(Self(path))
        } else if metadata.is_file() {
            Entry::File(fs::File::open(&path)?)
        } else {
            Entry::Other
        })
    }

    pub(super) fn list(&self) -> io::Result<Vec<(OsString, Option<Listing>)>> {
        Ok(fs::read_dir(&self.0)?
            .flatten()
            .map(|entry| {
                let kind = entry.metadata().ok().map(|metadata| {
                    if metadata.is_dir() {
                        Listing::Folder
                    } else if metadata.is_file() || metadata.is_symlink() {
                        Listing::File(metadata.len())
                    } else {
                        Listing::Other
                    }
                });
                (entry.file_name(), kind)
            })
            .collect())
    }
}
