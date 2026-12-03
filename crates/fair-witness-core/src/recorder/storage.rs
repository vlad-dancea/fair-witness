//! What kind of storage holds the recorded folder: a local disk, a network share, a removable disk
//! or a folder that a sync client manages.

use std::collections::HashMap;
use std::fs::{self, Metadata};
use std::path::Path;

use serde::{Deserialize, Serialize};

/// The storage of a folder, with what the system said about it, so a study can sort it again.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Storage {
    pub kind: StorageKind,
    /// The file system's name as the system gives it, such as `ext4`, `apfs`, `NTFS` or
    /// `fuse.sshfs`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filesystem: Option<String>,
    /// The sync client that manages the folder, such as `dropbox` or `nextcloud`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sync: Option<String>,
}

/// The kind of storage, with a sync client ahead of the disk it syncs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StorageKind {
    Local,
    Network,
    Removable,
    Sync,
    Unknown,
}

/// The storage of the project folder and of what is mounted inside it, looked up once per device.
pub(crate) struct Volumes {
    root_device: Option<u64>,
    root: Storage,
    others: HashMap<u64, StorageKind>,
}

impl Volumes {
    pub(crate) fn new(root: &Path) -> Self {
        Self {
            root_device: fs::metadata(root).ok().as_ref().and_then(device),
            root: detect(root),
            others: HashMap::new(),
        }
    }

    pub(crate) fn root(&self) -> &Storage {
        &self.root
    }

    /// `device` is the device of `path`, or of its parent when `path` is gone. Without one, as on
    /// Windows, the path counts as on the project folder's storage.
    pub(crate) fn kind(&mut self, path: &Path, device: Option<u64>) -> StorageKind {
        match device {
            Some(device) if Some(device) != self.root_device => *self
                .others
                .entry(device)
                .or_insert_with(|| detect(path).kind),
            _ => self.root.kind,
        }
    }
}

/// The device that holds a file, on Unix. Windows gives none, since the standard library does not
/// read its volume serial number.
pub(crate) fn device(metadata: &Metadata) -> Option<u64> {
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

/// Where a volume is, as the system tells it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Place {
    Local,
    Network,
    Removable,
}

fn detect(path: &Path) -> Storage {
    let Some(path) = path.ancestors().find(|ancestor| ancestor.exists()) else {
        return Storage {
            kind: StorageKind::Unknown,
            filesystem: None,
            sync: None,
        };
    };
    let (filesystem, place) = volume(path);
    let sync = sync_client(path);
    let kind = match (&sync, place) {
        (Some(_), _) => StorageKind::Sync,
        (None, Some(Place::Local)) => StorageKind::Local,
        (None, Some(Place::Network)) => StorageKind::Network,
        (None, Some(Place::Removable)) => StorageKind::Removable,
        (None, None) => StorageKind::Unknown,
    };
    Storage {
        kind,
        filesystem,
        sync,
    }
}

/// The sync client whose root is `path` or one of its folders above, by what the client keeps in
/// its root or by where the system puts the folders it syncs.
fn sync_client(path: &Path) -> Option<String> {
    #[cfg(windows)]
    if let Some(provider) = windows::sync_provider(path) {
        return Some(provider);
    }
    #[cfg(target_os = "macos")]
    if let Some(client) = macos::sync_folder(path) {
        return Some(client);
    }
    path.ancestors().find_map(sync_marker)
}

/// The client that left its marker in `folder`. Each marker is one the client's documentation or
/// source names: Dropbox's cache folder, the journal of the Nextcloud and ownCloud clients,
/// Syncthing's folder marker and MEGA's ignore file.
fn sync_marker(folder: &Path) -> Option<String> {
    const MARKERS: [(&str, &str); 3] = [
        (".dropbox.cache", "dropbox"),
        (".stfolder", "syncthing"),
        (".megaignore", "mega"),
    ];
    if let Some((_, client)) = MARKERS
        .iter()
        .find(|(marker, _)| folder.join(marker).exists())
    {
        return Some((*client).to_string());
    }
    let journal = fs::read_dir(folder).ok()?.flatten().any(|entry| {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        (name.starts_with(".sync_") || name.starts_with("._sync_")) && name.ends_with(".db")
    });
    journal.then(|| "nextcloud".to_string())
}

#[cfg(target_os = "linux")]
fn volume(path: &Path) -> (Option<String>, Option<Place>) {
    match linux::mount(path) {
        Some(mount) => {
            let place = linux::place(&mount);
            (Some(mount.filesystem), Some(place))
        }
        None => (None, None),
    }
}

#[cfg(target_os = "macos")]
fn volume(path: &Path) -> (Option<String>, Option<Place>) {
    macos::volume(path)
}

#[cfg(windows)]
fn volume(path: &Path) -> (Option<String>, Option<Place>) {
    windows::volume(path)
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn volume(_path: &Path) -> (Option<String>, Option<Place>) {
    (None, None)
}

/// Whether a Linux file system type is reached over the network: systemd's list of network file
/// systems, the FUSE ones that reach a server, and the shares of a virtual machine's host, where
/// inotify sees only what this machine changes.
#[cfg(any(target_os = "linux", test))]
fn is_network(filesystem: &str) -> bool {
    const NETWORK: [&str; 23] = [
        "afs",
        "ceph",
        "cifs",
        "smb3",
        "smbfs",
        "sshfs",
        "ncp",
        "ncpfs",
        "nfs",
        "nfs4",
        "gfs",
        "gfs2",
        "glusterfs",
        "lustre",
        "ocfs2",
        "orangefs",
        "pvfs2",
        "davfs",
        "davfs2",
        "gvfsd-fuse",
        "rclone",
        "9p",
        "virtiofs",
    ];
    let name = filesystem.strip_prefix("fuse.").unwrap_or(filesystem);
    NETWORK.contains(&name)
}

#[cfg(any(target_os = "linux", test))]
mod linux {
    #[cfg(target_os = "linux")]
    use std::path::Path;

    #[cfg(target_os = "linux")]
    use super::{Place, is_network};

    /// A line of `/proc/self/mountinfo`, as proc_pid_mountinfo(5) describes it.
    #[derive(Debug, PartialEq)]
    pub(super) struct Mount {
        pub(super) id: u64,
        pub(super) filesystem: String,
        pub(super) source: String,
    }

    impl Mount {
        pub(super) fn parse(line: &str) -> Option<Self> {
            let (fields, rest) = line.split_once(" - ")?;
            let id = fields.split(' ').next()?.parse().ok()?;
            let mut rest = rest.split(' ');
            let filesystem = rest.next()?.to_string();
            let source = rest.next()?.to_string();
            Some(Self {
                id,
                filesystem,
                source,
            })
        }
    }

    /// The mount that holds `path`, found by its mount id. The device number would not do: on
    /// btrfs, `stat` gives each subvolume a device number that mountinfo does not list.
    #[cfg(target_os = "linux")]
    pub(super) fn mount(path: &Path) -> Option<Mount> {
        use rustix::fs::{AtFlags, CWD, StatxFlags, statx};

        let statx = statx(CWD, path, AtFlags::empty(), StatxFlags::MNT_ID).ok()?;
        if !StatxFlags::from_bits_retain(statx.stx_mask).contains(StatxFlags::MNT_ID) {
            return None;
        }
        std::fs::read_to_string("/proc/self/mountinfo")
            .ok()?
            .lines()
            .filter_map(Mount::parse)
            .find(|mount| mount.id == statx.stx_mnt_id)
    }

    #[cfg(target_os = "linux")]
    pub(super) fn place(mount: &Mount) -> Place {
        if is_network(&mount.filesystem) {
            Place::Network
        } else if removable(&mount.source) {
            Place::Removable
        } else {
            Place::Local
        }
    }

    /// Whether the block device `source` sits on USB, an SD card or FireWire, or says it is
    /// removable. A partition has no `removable` of its own, so its disk's counts, and a USB disk
    /// often reads 0 there, which is why the bus counts first.
    #[cfg(target_os = "linux")]
    fn removable(source: &str) -> bool {
        use std::os::unix::fs::MetadataExt;

        if !source.starts_with("/dev/") {
            return false;
        }
        let Ok(device) = std::fs::metadata(source) else {
            return false;
        };
        let rdev = device.rdev();
        let block = format!(
            "/sys/dev/block/{}:{}",
            rustix::fs::major(rdev),
            rustix::fs::minor(rdev)
        );
        let Ok(sysfs) = std::fs::canonicalize(block) else {
            return false;
        };
        let on_bus = sysfs.components().any(|component| {
            let name = component.as_os_str().to_string_lossy();
            name.starts_with("usb") || name.starts_with("mmc") || name.starts_with("fw")
        });
        on_bus
            || [sysfs.as_path(), sysfs.parent().unwrap_or(&sysfs)]
                .iter()
                .any(|dir| {
                    std::fs::read_to_string(dir.join("removable"))
                        .is_ok_and(|value| value.trim() == "1")
                })
    }
}

#[cfg(target_os = "macos")]
mod macos {
    use std::ffi::CStr;
    use std::path::{Component, Path};

    use super::Place;

    /// From `sys/mount.h`: the volume is on this machine, and the disk says it is external or is a
    /// disk image.
    const MNT_LOCAL: u32 = 0x0000_1000;
    const MNT_REMOVABLE: u32 = 0x0000_0200;

    pub(super) fn volume(path: &Path) -> (Option<String>, Option<Place>) {
        let Ok(statfs) = rustix::fs::statfs(path) else {
            return (None, None);
        };
        // SAFETY: the kernel ends `f_fstypename` with a NUL inside the array.
        let name = unsafe { CStr::from_ptr(statfs.f_fstypename.as_ptr()) }
            .to_string_lossy()
            .into_owned();
        let place = if statfs.f_flags & MNT_LOCAL == 0 {
            Place::Network
        } else if statfs.f_flags & MNT_REMOVABLE != 0 {
            Place::Removable
        } else {
            Place::Local
        };
        (Some(name), Some(place))
    }

    /// The client behind a File Provider folder in `~/Library/CloudStorage/`, named like
    /// `GoogleDrive-ada@example.org` or `OneDrive-Personal`, or iCloud Drive.
    pub(super) fn sync_folder(path: &Path) -> Option<String> {
        let parts: Vec<_> = path
            .components()
            .filter_map(|component| match component {
                Component::Normal(name) => Some(name.to_string_lossy()),
                _ => None,
            })
            .collect();
        parts.windows(3).find_map(|window| match window {
            [library, cloud, folder] if library == "Library" && cloud == "CloudStorage" => {
                let client = folder.split('-').next().unwrap_or(folder);
                Some(client.to_lowercase())
            }
            [library, mobile, _] if library == "Library" && mobile == "Mobile Documents" => {
                Some("icloud".to_string())
            }
            _ => None,
        })
    }
}

#[cfg(windows)]
mod windows {
    use std::ffi::OsString;
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use std::path::Path;

    use windows_sys::Win32::Storage::CloudFilters::{
        CF_SYNC_ROOT_INFO_PROVIDER, CF_SYNC_ROOT_PROVIDER_INFO, CfGetSyncRootInfoByPath,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        GetDriveTypeW, GetVolumeInformationW, GetVolumePathNameW,
    };
    use windows_sys::Win32::System::WindowsProgramming::{
        DRIVE_CDROM, DRIVE_FIXED, DRIVE_RAMDISK, DRIVE_REMOTE, DRIVE_REMOVABLE,
    };

    use super::Place;

    fn wide(path: &Path) -> Vec<u16> {
        path.as_os_str().encode_wide().chain([0]).collect()
    }

    fn text(wide: &[u16]) -> String {
        let end = wide.iter().position(|&c| c == 0).unwrap_or(wide.len());
        OsString::from_wide(&wide[..end])
            .to_string_lossy()
            .into_owned()
    }

    pub(super) fn volume(path: &Path) -> (Option<String>, Option<Place>) {
        let path = wide(path);
        let mut root = vec![0u16; 1024];
        // SAFETY: both buffers are NUL-terminated or as long as the length passed.
        let found =
            unsafe { GetVolumePathNameW(path.as_ptr(), root.as_mut_ptr(), root.len() as u32) };
        if found == 0 {
            return (None, None);
        }
        // SAFETY: `root` holds the NUL-terminated volume path that the call above wrote.
        let place = match unsafe { GetDriveTypeW(root.as_ptr()) } {
            DRIVE_REMOTE => Some(Place::Network),
            DRIVE_REMOVABLE | DRIVE_CDROM => Some(Place::Removable),
            DRIVE_FIXED | DRIVE_RAMDISK => Some(Place::Local),
            _ => None,
        };
        let mut name = [0u16; 64];
        // SAFETY: the null pointers are for values the call may leave out, and `name` is as long
        // as the length passed.
        let named = unsafe {
            GetVolumeInformationW(
                root.as_ptr(),
                std::ptr::null_mut(),
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                name.as_mut_ptr(),
                name.len() as u32,
            )
        };
        let filesystem = (named != 0).then(|| text(&name));
        (filesystem, place)
    }

    /// The name of the sync client whose Cloud Files sync root holds `path`, such as OneDrive or
    /// Dropbox. The call fails outside a sync root, with an error Microsoft does not document.
    pub(super) fn sync_provider(path: &Path) -> Option<String> {
        let path = wide(path);
        // SAFETY: an all-zero value is valid for this struct of numbers and arrays.
        let mut info: CF_SYNC_ROOT_PROVIDER_INFO = unsafe { std::mem::zeroed() };
        let mut returned = 0u32;
        // SAFETY: `info` is as long as the length passed, and `path` is NUL-terminated.
        let result = unsafe {
            CfGetSyncRootInfoByPath(
                path.as_ptr(),
                CF_SYNC_ROOT_INFO_PROVIDER,
                (&raw mut info).cast(),
                size_of::<CF_SYNC_ROOT_PROVIDER_INFO>() as u32,
                &mut returned,
            )
        };
        if result < 0 {
            return None;
        }
        let name = text(&info.ProviderName);
        (!name.is_empty()).then(|| name.to_lowercase())
    }
}

#[cfg(test)]
mod tests {
    use super::linux::Mount;
    use super::*;

    #[test]
    fn reads_the_mount_id_type_and_source_of_a_mountinfo_line() {
        let line = "36 35 98:0 /mnt1 /mnt2 rw,noatime master:1 shared:7 - fuse.sshfs \
                    ada@lab:/data rw,user_id=1000";

        assert_eq!(
            Mount::parse(line),
            Some(Mount {
                id: 36,
                filesystem: "fuse.sshfs".to_string(),
                source: "ada@lab:/data".to_string(),
            })
        );
    }

    #[test]
    fn counts_shares_and_fuse_clients_of_servers_as_network() {
        for name in [
            "nfs4",
            "cifs",
            "fuse.sshfs",
            "fuse.rclone",
            "fuse.gvfsd-fuse",
            "9p",
        ] {
            assert!(is_network(name), "{name}");
        }
        for name in ["ext4", "btrfs", "tmpfs", "fuse.portal", "overlay", "vfat"] {
            assert!(!is_network(name), "{name}");
        }
    }

    #[test]
    fn finds_the_sync_client_by_its_marker_in_a_folder_above() {
        for (marker, client) in [
            (".stfolder", "syncthing"),
            (".dropbox.cache", "dropbox"),
            (".sync_4f2a9c01b7de.db", "nextcloud"),
        ] {
            let root = tempfile::tempdir().unwrap();
            fs::create_dir_all(root.path().join(marker)).unwrap();
            let project = root.path().join("phd/data");
            fs::create_dir_all(&project).unwrap();

            let storage = detect(&project);

            assert_eq!(storage.kind, StorageKind::Sync, "{marker}");
            assert_eq!(storage.sync.as_deref(), Some(client), "{marker}");
        }
    }

    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    #[test]
    fn names_the_file_system_of_a_local_folder() {
        let folder = tempfile::tempdir().unwrap();

        let storage = detect(folder.path());

        assert_eq!(storage.kind, StorageKind::Local, "{storage:?}");
        assert!(storage.filesystem.is_some(), "{storage:?}");
    }
}
