//! Linux shell, volume, recent-files, bookmark, process and locale support.

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::LazyLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use parking_lot::RwLock;

use crate::home::RecentFile;
use crate::platform::DriveEvent;
use crate::platform::error::EjectError;
use crate::shell::{FileDetails, KnownFolder, Place, PlaceKind, ShellError, VolumeInfo};

pub(super) mod clipboard;
pub(super) mod desktop;
pub(super) mod file_ops;
pub(super) mod ipc;
pub(crate) mod picker;
pub(crate) mod portal;
pub(crate) mod takeover;

pub(crate) fn home() -> PathBuf {
    std::env::var_os("HOME").map_or_else(|| PathBuf::from("/"), PathBuf::from)
}

pub(crate) fn config_home() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| home().join(".config"))
}

pub(crate) fn data_home() -> PathBuf {
    std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| home().join(".local/share"))
}

pub(crate) fn runtime_dir() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| {
            // SAFETY: `getuid()` takes no arguments and always succeeds.
            let uid = unsafe { libc::getuid() };
            let run_user = PathBuf::from(format!("/run/user/{uid}"));
            if run_user.is_dir() {
                run_user
            } else {
                std::env::temp_dir()
            }
        })
}

/// A folder from `~/.config/user-dirs.dirs` (`XDG_DOWNLOAD_DIR="$HOME/Downloads"`), else
/// `~/<fallback>`.
fn user_dir(key: &str, fallback: &str) -> PathBuf {
    let home = home();
    let file = super::super::paths::roaming_root().map(|c| c.join("user-dirs.dirs"));
    let found = file
        .and_then(|f| std::fs::read_to_string(f).ok())
        .and_then(|text| {
            text.lines().find_map(|line| {
                let value = line.trim().strip_prefix(key)?.strip_prefix('=')?;
                let value = value.trim().trim_matches('"');
                Some(match value.strip_prefix("$HOME") {
                    Some(rest) => home.join(rest.trim_start_matches('/')),
                    None => PathBuf::from(value),
                })
            })
        });
    found.unwrap_or_else(|| home.join(fallback))
}

/// Home, XDG user folders, the root filesystem, mounted disks and GVFS mounts (MTP/SMB/SFTP).
pub(crate) fn places() -> Vec<Place> {
    let mut out = vec![Place {
        label: "Home".into(),
        path: home(),
        kind: PlaceKind::Folder(KnownFolder::Profile),
    }];
    for (key, fallback, kind) in [
        ("XDG_DESKTOP_DIR", "Desktop", KnownFolder::Desktop),
        ("XDG_DOWNLOAD_DIR", "Downloads", KnownFolder::Downloads),
        ("XDG_DOCUMENTS_DIR", "Documents", KnownFolder::Documents),
        ("XDG_PICTURES_DIR", "Pictures", KnownFolder::Pictures),
        ("XDG_MUSIC_DIR", "Music", KnownFolder::Music),
        ("XDG_VIDEOS_DIR", "Videos", KnownFolder::Videos),
    ] {
        let path = user_dir(key, fallback);
        if path.is_dir() && path != home() {
            let label = path
                .file_name()
                .map_or_else(|| fallback.to_owned(), |n| n.to_string_lossy().into_owned());
            out.push(Place {
                label,
                path,
                kind: PlaceKind::Folder(kind),
            });
        }
    }
    for (mount, remote) in mounts() {
        let label = if mount == Path::new("/") {
            "File System".to_owned()
        } else {
            volume_label_for_mount(&mount).unwrap_or_else(|| {
                mount.file_name().map_or_else(
                    || mount.display().to_string(),
                    |n| n.to_string_lossy().into_owned(),
                )
            })
        };
        let space = (!remote).then(|| space(&mount)).flatten();
        out.push(Place {
            label,
            path: mount,
            kind: PlaceKind::Drive { remote, space },
        });
    }
    match removable_volumes() {
        Ok(volumes) => {
            for volume in volumes
                .into_iter()
                .filter(|volume| volume.mountpoint.is_none())
            {
                out.push(Place {
                    label: volume.label,
                    path: volume.device,
                    kind: PlaceKind::UnmountedDrive,
                });
            }
        }
        Err(error) => log::warn!("couldn't scan removable drives: {error}"),
    }
    for (gvfs_dir, label, remote) in gvfs_mounts() {
        if !out.iter().any(|p| p.path == gvfs_dir) {
            let space = (!remote).then(|| space(&gvfs_dir)).flatten();
            out.push(Place {
                label,
                path: gvfs_dir,
                kind: PlaceKind::Drive { remote, space },
            });
        }
    }
    out
}

#[derive(Debug, PartialEq, Eq)]
struct RemovableVolume {
    device: PathBuf,
    label: String,
    mountpoint: Option<PathBuf>,
}

/// Removable filesystems from util-linux, including partitions not mounted yet.
fn removable_volumes() -> Result<Vec<RemovableVolume>, ShellError> {
    let output = Command::new("lsblk")
        .args([
            "--json",
            "--paths",
            "--output",
            "NAME,TYPE,RM,TRAN,FSTYPE,LABEL,MOUNTPOINTS",
        ])
        .stdin(Stdio::null())
        .output()?;
    if !output.status.success() {
        let detail = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        return Err(ShellError::Host(if detail.is_empty() {
            format!("lsblk exited with {}", output.status)
        } else {
            detail
        }));
    }
    let json = String::from_utf8_lossy(&output.stdout);
    parse_removable_volumes(&json)
}

fn parse_removable_volumes(json: &str) -> Result<Vec<RemovableVolume>, ShellError> {
    let listing: serde_json::Value = serde_json::from_str(json)
        .map_err(|error| ShellError::Host(format!("lsblk returned invalid JSON: {error}")))?;
    let devices = listing
        .get("blockdevices")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| ShellError::Host("lsblk returned no block device list".into()))?;
    let mut volumes = Vec::new();
    fn visit(node: &serde_json::Value, parent_removable: bool, volumes: &mut Vec<RemovableVolume>) {
        let removable = parent_removable
            || node.get("rm").and_then(serde_json::Value::as_bool) == Some(true)
            || node
                .get("tran")
                .and_then(serde_json::Value::as_str)
                .is_some_and(|transport| matches!(transport, "usb" | "mmc"));
        let children = node.get("children").and_then(serde_json::Value::as_array);
        if removable
            && children.is_none_or(Vec::is_empty)
            && let Some(device) = node
                .get("name")
                .and_then(serde_json::Value::as_str)
                .map(PathBuf::from)
            && device.starts_with("/dev/")
            && let Some(filesystem) = node
                .get("fstype")
                .and_then(serde_json::Value::as_str)
                .filter(|fs| !fs.is_empty() && !matches!(*fs, "swap" | "crypto_LUKS"))
        {
            let mountpoint = node
                .get("mountpoints")
                .and_then(serde_json::Value::as_array)
                .and_then(|points| {
                    points
                        .iter()
                        .filter_map(serde_json::Value::as_str)
                        .find(|path| !path.is_empty() && !path.starts_with('['))
                })
                .or_else(|| {
                    node.get("mountpoints")
                        .and_then(serde_json::Value::as_str)
                        .filter(|path| !path.is_empty())
                })
                .map(PathBuf::from);
            let label = node
                .get("label")
                .and_then(serde_json::Value::as_str)
                .filter(|label| !label.is_empty())
                .map(str::to_owned)
                .or_else(|| {
                    device
                        .file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                })
                .unwrap_or_else(|| filesystem.to_owned());
            volumes.push(RemovableVolume {
                device,
                label,
                mountpoint,
            });
        }
        if let Some(children) = children {
            for child in children {
                visit(child, removable, volumes);
            }
        }
    }
    for device in devices {
        visit(device, false, &mut volumes);
    }
    Ok(volumes)
}

/// The names under `/sys/class/block` change when a block device or partition is added or removed.
fn block_device_nodes() -> BTreeSet<String> {
    std::fs::read_dir("/sys/class/block")
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect()
}

const NETWORK_FS: [&str; 9] = [
    "nfs",
    "nfs4",
    "cifs",
    "smb3",
    "sshfs",
    "fuse.sshfs",
    "davfs",
    "fuse.rclone",
    "9p",
];

fn unescape_mount_field(raw: &str) -> String {
    raw.replace("\\040", " ")
        .replace("\\011", "\t")
        .replace("\\012", "\n")
        .replace("\\134", "\\")
}

/// Parsed `(device, mount_point, fs_type)` rows from `/proc/self/mounts`.
fn proc_mounts() -> Vec<(String, PathBuf, String)> {
    let text = std::fs::read_to_string("/proc/self/mounts").unwrap_or_default();
    let mut out = Vec::new();
    for line in text.lines() {
        let mut fields = line.split_whitespace();
        let (Some(dev), Some(dir), Some(fs)) = (fields.next(), fields.next(), fields.next()) else {
            continue;
        };
        out.push((
            unescape_mount_field(dev),
            PathBuf::from(unescape_mount_field(dir)),
            fs.to_owned(),
        ));
    }
    out
}

/// The root, and what is mounted under `/media`, `/run/media`, `/mnt` or the home folder, as
/// `(mount point, is on the network)`.
fn mounts() -> Vec<(PathBuf, bool)> {
    let home = home();
    let mut out: Vec<(PathBuf, bool)> = Vec::new();
    for (_dev, dir, fs) in proc_mounts() {
        if fs == "fuse.gvfsd-fuse" || fs.starts_with("fuse.portal") {
            continue;
        }
        let shown = dir == Path::new("/")
            || ["/media", "/run/media", "/mnt"]
                .iter()
                .any(|p| dir.starts_with(p) && dir != Path::new(p))
            || (dir.starts_with(&home) && dir != home);
        if shown && !out.iter().any(|(d, _)| *d == dir) {
            out.push((dir, NETWORK_FS.contains(&fs.as_str())));
        }
    }
    out
}

/// Active GVFS mounts under `$XDG_RUNTIME_DIR/gvfs/*` (MTP phones, SMB shares, SFTP, ...).
fn gvfs_mounts() -> Vec<(PathBuf, String, bool)> {
    let gvfs_root = runtime_dir().join("gvfs");
    let Ok(entries) = std::fs::read_dir(&gvfs_root) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let raw_name = entry.file_name().to_string_lossy().into_owned();
        let local_device = raw_name.starts_with("mtp:")
            || raw_name.starts_with("gphoto2:")
            || raw_name.starts_with("afc:");
        let label = format_gvfs_label(&raw_name);
        out.push((path, label, !local_device));
    }
    out.sort_by(|a, b| a.1.cmp(&b.1));
    out
}

fn format_gvfs_label(raw: &str) -> String {
    let Some((scheme, rest)) = raw.split_once(':') else {
        return raw.to_owned();
    };
    let mut host = None;
    let mut share = None;
    for kv in rest.split(',') {
        if let Some((k, v)) = kv.split_once('=') {
            let decoded = percent_encoding::percent_decode_str(v).decode_utf8_lossy();
            match k {
                "host" | "server" => host = Some(decoded.into_owned()),
                "share" | "volume" => share = Some(decoded.into_owned()),
                _ => {}
            }
        }
    }
    match (scheme, host, share) {
        ("smb-share", Some(h), Some(s)) => format!("{s} on {h}"),
        ("mtp" | "gphoto2" | "afc", Some(h), _) => h.trim_matches(['[', ']']).to_owned(),
        (sc, Some(h), Some(s)) => format!("{sc}://{h}/{s}"),
        (sc, Some(h), None) => format!("{sc}://{h}"),
        _ => raw.to_owned(),
    }
}

/// Watches `/proc/self/mounts` (via `POLLPRI`) and `$XDG_RUNTIME_DIR/gvfs` for drives and devices
/// coming and going, notifying tabs before an unmounted path disappears.
pub(crate) fn watch_drives() -> flume::Receiver<DriveEvent> {
    let (tx, rx) = flume::unbounded();
    let _ = std::thread::Builder::new()
        .name("linux-drive-watch".into())
        .spawn(move || {
            use std::os::fd::AsRawFd;
            let Ok(mounts_file) = std::fs::File::open("/proc/self/mounts") else {
                return;
            };
            let mut known = current_watched_mounts();
            let mut known_devices = block_device_nodes();
            loop {
                let mut pfd = libc::pollfd {
                    fd: mounts_file.as_raw_fd(),
                    events: libc::POLLPRI | libc::POLLERR,
                    revents: 0,
                };
                // SAFETY: `pfd` points to one valid `pollfd`; timeout is 2000 ms so GVFS sub-mounts
                // under the single `gvfsd-fuse` mount are also noticed promptly.
                let rc = unsafe { libc::poll(&raw mut pfd, 1, 2_000) };
                if rc < 0 {
                    std::thread::sleep(Duration::from_secs(2));
                }
                let now = current_watched_mounts();
                let devices = block_device_nodes();
                if now != known || devices != known_devices {
                    for removed in known.difference(&now) {
                        if tx.send(DriveEvent::Leaving(removed.clone())).is_err() {
                            return;
                        }
                    }
                    known = now;
                    known_devices = devices;
                    if tx.send(DriveEvent::Changed).is_err() {
                        return;
                    }
                }
            }
        });
    rx
}

fn current_watched_mounts() -> BTreeSet<PathBuf> {
    let mut set: BTreeSet<PathBuf> = mounts().into_iter().map(|(p, _)| p).collect();
    for (p, _, _) in gvfs_mounts() {
        set.insert(p);
    }
    set
}

/// Local roots for whole-computer search: `$HOME` and local mounts under `/mnt`.
pub(crate) fn fixed_drive_roots() -> Vec<PathBuf> {
    let mut roots = vec![home()];
    for (mount, remote) in mounts() {
        if !remote && mount.starts_with("/mnt") && !roots.contains(&mount) {
            roots.push(mount);
        }
    }
    roots
}

/// Network mount points currently active.
pub(crate) fn network_drive_roots() -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = mounts()
        .into_iter()
        .filter_map(|(dir, remote)| remote.then_some(dir))
        .collect();
    for (dir, _, remote) in gvfs_mounts() {
        if remote && !roots.contains(&dir) {
            roots.push(dir);
        }
    }
    roots
}

/// Whether `path` is on a network mount.
pub(crate) fn is_network_path(path: &Path) -> bool {
    !is_local(path)
}

/// Whether `path` is on a local (not network) file system.
pub(crate) fn is_local(path: &Path) -> bool {
    let gvfs = runtime_dir().join("gvfs");
    if let Ok(rel) = path.strip_prefix(&gvfs)
        && let Some(first) = rel.components().next()
    {
        let name = first.as_os_str().to_string_lossy();
        return name.starts_with("mtp:")
            || name.starts_with("gphoto2:")
            || name.starts_with("afc:");
    }
    let mounts = proc_mounts();
    let best = mounts
        .iter()
        .filter(|(_, dir, _)| path.starts_with(dir))
        .max_by_key(|(_, dir, _)| dir.as_os_str().len());
    best.is_none_or(|(_, _, fs)| !NETWORK_FS.contains(&fs.as_str()))
}

/// Whether `path` is on an internal fixed disk (not removable `/media`, `/run/media` or GVFS).
pub(crate) fn is_fixed(path: &Path) -> bool {
    !is_ejectable_path(path) && is_local(path)
}

fn is_ejectable_path(path: &Path) -> bool {
    let gvfs = runtime_dir().join("gvfs");
    (path.starts_with(&gvfs) && path != gvfs)
        || ["/media", "/run/media"]
            .iter()
            .any(|p| path.starts_with(p) && path != Path::new(p))
}

/// Whether `root` is a removable or GVFS mount that can be unmounted from the sidebar/context menu.
pub(crate) fn is_ejectable(root: &Path) -> bool {
    is_ejectable_path(root)
}

/// Mounts a removable filesystem using UDisks, which invokes the desktop's PolicyKit prompt if
/// this user needs authorization.
pub(crate) fn mount_drive(device: &Path) -> Result<(), ShellError> {
    let available = removable_volumes()?
        .into_iter()
        .any(|volume| volume.device == device && volume.mountpoint.is_none());
    if !available {
        return Err(ShellError::Host(format!(
            "{} is no longer an unmounted removable filesystem",
            device.display()
        )));
    }
    let output = Command::new("udisksctl")
        .args(["mount", "--block-device"])
        .arg(device)
        .stdin(Stdio::null())
        .output()?;
    if output.status.success() {
        return Ok(());
    }
    let detail = String::from_utf8_lossy(&output.stderr).trim().to_owned();
    Err(ShellError::Host(if detail.is_empty() {
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    } else {
        detail
    }))
}

/// Unmounts a removable drive or GVFS volume via `gio mount -u` or `udisksctl unmount`.
pub(crate) fn eject_drive(root: &Path) -> Result<(), ShellError> {
    if !is_ejectable(root) {
        return Err(ShellError::Eject(EjectError::NotDrive));
    }
    if !root.exists() {
        return Err(ShellError::Eject(EjectError::NotFound));
    }
    if let Ok(out) = Command::new("gio")
        .args(["mount", "-u"])
        .arg(root)
        .stdin(Stdio::null())
        .output()
    {
        if out.status.success() {
            return Ok(());
        }
        let err = String::from_utf8_lossy(&out.stderr);
        if err.to_ascii_lowercase().contains("busy") {
            return Err(ShellError::Eject(EjectError::Busy));
        }
    }
    if let Some((dev, _, _)) = proc_mounts().into_iter().find(|(_, dir, _)| dir == root)
        && dev.starts_with("/dev/")
        && let Ok(out) = Command::new("udisksctl")
            .args(["unmount", "-b", &dev])
            .stdin(Stdio::null())
            .output()
    {
        if out.status.success() {
            return Ok(());
        }
        let err = String::from_utf8_lossy(&out.stderr).trim().to_owned();
        if err.to_ascii_lowercase().contains("busy") {
            return Err(ShellError::Eject(EjectError::Busy));
        }
        if !err.is_empty() {
            return Err(ShellError::Eject(EjectError::Shell(err)));
        }
    }
    Err(ShellError::Eject(EjectError::Busy))
}

/// `(free, total)` bytes of the file system holding `path`.
pub(crate) fn space(path: &Path) -> Option<(u64, u64)> {
    let st = statvfs_for(path)?;
    let unit = st.f_frsize;
    Some((st.f_bavail * unit, st.f_blocks * unit))
}

fn statvfs_for(path: &Path) -> Option<libc::statvfs> {
    let c = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut st = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: `c` is a valid NUL-terminated string and `st` is large enough for the result.
    if unsafe { libc::statvfs(c.as_ptr(), st.as_mut_ptr()) } != 0 {
        return None;
    }
    // SAFETY: `statvfs` returned 0, so it initialized `st`.
    Some(unsafe { st.assume_init() })
}

/// Last access time and actual allocated disk bytes (`st_blocks * 512`) for Properties.
pub(crate) fn file_details(path: &Path) -> FileDetails {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return FileDetails::default();
    };
    FileDetails {
        accessed: meta.accessed().ok(),
        size_on_disk: Some(meta.blocks().saturating_mul(512)),
    }
}

/// Volume label, filesystem type and block size for Drive Properties.
pub(crate) fn volume_info(root: &Path) -> Option<VolumeInfo> {
    let mounts = proc_mounts();
    let (_, dir, fs) = mounts
        .iter()
        .filter(|(_, dir, _)| root.starts_with(dir))
        .max_by_key(|(_, dir, _)| dir.as_os_str().len())?;
    let cluster = statvfs_for(root).map_or(0, |st| st.f_bsize);
    let label = volume_label_for_mount(dir).unwrap_or_default();
    Some(VolumeInfo {
        label,
        file_system: fs.clone(),
        cluster,
    })
}

fn volume_label_for_mount(mount: &Path) -> Option<String> {
    let (dev, _, _) = proc_mounts().into_iter().find(|(_, dir, _)| dir == mount)?;
    if !dev.starts_with("/dev/") {
        return None;
    }
    let canon = std::fs::canonicalize(&dev).ok()?;
    let entries = std::fs::read_dir("/dev/disk/by-label").ok()?;
    for entry in entries.flatten() {
        if std::fs::canonicalize(entry.path()).ok().as_ref() == Some(&canon) {
            let raw = entry.file_name().to_string_lossy().into_owned();
            return Some(unescape_udev_name(&raw));
        }
    }
    None
}

fn unescape_udev_name(raw: &str) -> String {
    let mut bytes = Vec::with_capacity(raw.len());
    let src = raw.as_bytes();
    let mut i = 0;
    while i < src.len() {
        if src[i] == b'\\'
            && i + 3 < src.len()
            && src[i + 1] == b'x'
            && let Ok(hex) = std::str::from_utf8(&src[i + 2..i + 4])
            && let Ok(val) = u8::from_str_radix(hex, 16)
        {
            bytes.push(val);
            i += 4;
            continue;
        }
        bytes.push(src[i]);
        i += 1;
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

/// Whether `path` resides on a non-rotational SSD/NVMe device (`/sys/dev/block/*/queue/rotational`).
pub(crate) fn solid_state(path: &Path) -> bool {
    rotational(path) == Some(false)
}

/// Whether `root` resides on a rotational spinning disk.
pub(crate) fn drive_seeks(root: &Path) -> bool {
    rotational(root) == Some(true)
}

fn rotational(path: &Path) -> Option<bool> {
    let dev = std::fs::metadata(path).ok()?.dev();
    let major = libc::major(dev);
    let minor = libc::minor(dev);
    let sys = PathBuf::from(format!("/sys/dev/block/{major}:{minor}"));
    let direct = sys.join("queue/rotational");
    let text = std::fs::read_to_string(&direct).or_else(|_| {
        let real = std::fs::canonicalize(&sys)?;
        std::fs::read_to_string(real.parent().unwrap_or(&real).join("queue/rotational"))
    });
    match text.ok()?.trim() {
        "0" => Some(false),
        "1" => Some(true),
        _ => None,
    }
}

/// GTK/Thunar sidebar bookmarks (`~/.config/gtk-3.0/bookmarks`) synced into Arke Quick Access.
pub(crate) fn gtk_bookmarks() -> Option<Vec<PathBuf>> {
    let file = config_home().join("gtk-3.0/bookmarks");
    let text = std::fs::read_to_string(&file)
        .or_else(|_| std::fs::read_to_string(home().join(".gtk-bookmarks")))
        .ok();
    let Some(text) = text else {
        return Some(Vec::new());
    };
    let mut out = Vec::new();
    for line in text.lines() {
        let Some(uri) = line.split_whitespace().next() else {
            continue;
        };
        if let Some(path) = crate::cli::file_uri_path(uri)
            && path.is_dir()
            && !out.contains(&path)
        {
            out.push(path);
        }
    }
    Some(out)
}

/// Reads recent files from `$XDG_DATA_HOME/recently-used.xbel` (used by Thunar and GTK apps).
pub(crate) fn recent_files(limit: usize) -> Vec<RecentFile> {
    use quick_xml::events::Event;
    use quick_xml::{Reader, XmlVersion};

    if limit == 0 {
        return Vec::new();
    }
    let path = data_home().join("recently-used.xbel");
    let Ok(xml) = std::fs::read_to_string(&path) else {
        return Vec::new();
    };
    let mut reader = Reader::from_str(&xml);
    let mut items: Vec<RecentFile> = Vec::new();
    loop {
        match reader.read_event() {
            Ok(Event::Start(e) | Event::Empty(e)) if e.name().as_ref() == "bookmark" => {
                let mut href: Option<String> = None;
                let mut stamp: Option<SystemTime> = None;
                let mut attrs = e.attributes();
                attrs.with_checks(false);
                for attr in attrs.flatten() {
                    let key = attr.key.local_name();
                    let key = key.as_ref();
                    if key == "href" {
                        href = attr
                            .normalized_value(XmlVersion::Implicit1_0)
                            .ok()
                            .map(std::borrow::Cow::into_owned);
                    } else if matches!(key, "modified" | "visited")
                        && let Ok(val) = attr.normalized_value(XmlVersion::Implicit1_0)
                        && let Ok(ts) = val.parse::<jiff::Timestamp>()
                    {
                        let t = SystemTime::from(ts);
                        if stamp.is_none_or(|prev| t > prev) {
                            stamp = Some(t);
                        }
                    }
                }
                if let Some(uri) = href
                    && let Some(file_path) = crate::cli::file_uri_path(&uri)
                    && file_path.is_file()
                {
                    items.push(RecentFile {
                        path: file_path,
                        used: stamp.unwrap_or(UNIX_EPOCH),
                    });
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
    }
    items.sort_by(|a, b| b.used.cmp(&a.used));
    items.truncate(limit);
    items
}

/// Removes `target` from `$XDG_DATA_HOME/recently-used.xbel`.
pub(crate) fn remove_recent_file(target: &Path) -> Result<(), ShellError> {
    let xbel_path = data_home().join("recently-used.xbel");
    let Ok(xml) = std::fs::read_to_string(&xbel_path) else {
        return Ok(());
    };
    let uri = clipboard::path_to_file_uri(target);
    let needle = format!("href=\"{uri}\"");
    let needle_sq = format!("href='{uri}'");
    if !xml.contains(&needle) && !xml.contains(&needle_sq) {
        return Ok(());
    }
    let mut out = String::with_capacity(xml.len());
    let mut rest = xml.as_str();
    while let Some(start) = rest.find("<bookmark ") {
        out.push_str(&rest[..start]);
        let after = &rest[start..];
        if let Some(end_rel) = after.find("</bookmark>") {
            let block = &after[..end_rel + "</bookmark>".len()];
            if !block.contains(&needle) && !block.contains(&needle_sq) {
                out.push_str(block);
            }
            rest = &after[end_rel + "</bookmark>".len()..];
        } else {
            out.push_str(after);
            rest = "";
            break;
        }
    }
    out.push_str(rest);
    std::fs::write(&xbel_path, out)?;
    Ok(())
}

/// Creates symbolic links in `dest` for each of `sources` (like Thunar's "Make Link").
pub(crate) fn create_shortcuts(
    sources: &[PathBuf],
    dest: &Path,
) -> Result<Vec<PathBuf>, ShellError> {
    let mut created = Vec::with_capacity(sources.len());
    for src in sources {
        let base_name = src
            .file_name()
            .map_or_else(|| "link".to_owned(), |n| n.to_string_lossy().into_owned());
        let link_path = unique_link_path(dest, &base_name);
        symlink(src, &link_path)?;
        created.push(link_path);
    }
    Ok(created)
}

fn unique_link_path(dest: &Path, base_name: &str) -> PathBuf {
    let first = dest.join(base_name);
    if std::fs::symlink_metadata(&first).is_err() {
        return first;
    }
    let path = Path::new(base_name);
    let stem = path
        .file_stem()
        .map_or(base_name, |s| s.to_str().unwrap_or(base_name));
    let ext = path.extension().and_then(|e| e.to_str());
    for n in 1..=10_000_u32 {
        let suffix = if n == 1 {
            "link".to_owned()
        } else {
            format!("link {n}")
        };
        let candidate = match ext {
            Some(e) => dest.join(format!("{stem} ({suffix}).{e}")),
            None => dest.join(format!("{base_name} ({suffix})")),
        };
        if std::fs::symlink_metadata(&candidate).is_err() {
            return candidate;
        }
    }
    dest.join(format!("link-to-{base_name}"))
}

/// Splits a shell-like command line into words respecting quotes and backslash escapes.
pub(crate) fn split_words(line: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut cur = String::new();
    let mut in_word = false;
    let mut single = false;
    let mut double = false;
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        if single {
            if c == '\'' {
                single = false;
            } else {
                cur.push(c);
            }
        } else if double {
            match c {
                '"' => double = false,
                '\\' => {
                    if let Some(next) = chars.next() {
                        cur.push(next);
                    }
                }
                _ => cur.push(c),
            }
        } else {
            match c {
                '\'' => {
                    single = true;
                    in_word = true;
                }
                '"' => {
                    double = true;
                    in_word = true;
                }
                '\\' => {
                    in_word = true;
                    if let Some(next) = chars.next() {
                        cur.push(next);
                    }
                }
                c if c.is_whitespace() => {
                    if in_word {
                        words.push(std::mem::take(&mut cur));
                        in_word = false;
                    }
                }
                _ => {
                    in_word = true;
                    cur.push(c);
                }
            }
        }
    }
    if in_word {
        words.push(cur);
    }
    words
}

/// Runs a typed command line in `dir` (from Arke's address bar).
pub(crate) fn run_in(command_line: &str, dir: &Path) -> Result<(), ShellError> {
    let words = split_words(command_line);
    let Some((prog, args)) = words.split_first() else {
        return Ok(());
    };
    let prog = expand_env(prog);
    Command::new(prog)
        .args(args)
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(drop)
        .map_err(ShellError::Io)
}

/// Starts `program` with pre-formatted `args` directly without a shell.
pub(crate) fn run_program(program: &Path, args: &OsStr) -> Result<(), ShellError> {
    let parsed = split_words(&args.to_string_lossy());
    let mut cmd = Command::new(program);
    cmd.args(&parsed)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if let Some(parent) = program.parent().filter(|p| p.is_dir()) {
        cmd.current_dir(parent);
    }
    cmd.spawn().map(drop).map_err(ShellError::Io)
}

/// Starts `program` (or a `.desktop` launcher) with `files` passed as arguments.
pub(crate) fn run_with_files(program: &Path, files: &[PathBuf]) -> Result<(), ShellError> {
    if program.extension().is_some_and(|e| e == "desktop") {
        return desktop::launch_desktop_file(program, files);
    }
    let mut cmd = Command::new(program);
    cmd.args(files)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if let Some(dir) = files.first().and_then(|f| f.parent()) {
        cmd.current_dir(dir);
    }
    cmd.spawn().map(drop).map_err(ShellError::Io)
}

/// Starts `program` with `args`, detached, without waiting.
pub(crate) fn spawn<I, S>(program: &str, args: I) -> Result<(), ShellError>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(drop)
        .map_err(ShellError::Io)
}

static TERMINAL_COMMAND: LazyLock<RwLock<String>> = LazyLock::new(RwLock::default);

pub(crate) fn set_terminal(command: &str) {
    command.trim().clone_into(&mut TERMINAL_COMMAND.write());
}

pub(crate) fn has_configured_terminal() -> bool {
    !TERMINAL_COMMAND.read().is_empty()
}

/// Keeps the Linux terminal launcher in sync with Settings › Integration › Terminal.
pub(crate) fn follow_terminal_setting(
    store: &gpui::Entity<crate::settings::SettingsStore>,
    cx: &mut gpui::App,
) {
    let apply = |store: &crate::settings::SettingsStore| {
        if store.loaded {
            set_terminal(&store.settings.terminal);
        }
    };
    apply(store.read(cx));
    cx.observe(store, move |store, cx| apply(store.read(cx)))
        .detach();
}

fn format_terminal_command(configured: &str, dir: &Path) -> Option<(String, Vec<String>)> {
    let words = split_words(configured.trim());
    let (prog, rest) = words.split_first()?;
    let prog = expand_env(prog);
    if prog.is_empty() {
        return None;
    }
    let dir_str = dir.to_string_lossy();
    let args = rest
        .iter()
        .map(|arg| {
            expand_env(arg)
                .replace("{dir}", &dir_str)
                .replace("%f", &dir_str)
                .replace("%d", &dir_str)
        })
        .collect();
    Some((prog, args))
}

/// Opens a terminal in `dir`: the Settings command if set, else `$TERMINAL`, else the first common
/// terminal emulator found on `PATH`.
pub(crate) fn open_terminal(dir: &Path) -> Result<(), ShellError> {
    let configured = TERMINAL_COMMAND.read().clone();
    if !configured.is_empty() {
        let Some((prog, args)) = format_terminal_command(&configured, dir) else {
            return Err(ShellError::Io(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "invalid terminal command",
            )));
        };
        return Command::new(&prog)
            .args(&args)
            .current_dir(dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map(drop)
            .map_err(ShellError::Io);
    }

    let candidates = std::env::var("TERMINAL").into_iter().chain(
        [
            "x-terminal-emulator",
            "alacritty",
            "kitty",
            "foot",
            "wezterm",
            "gnome-terminal",
            "konsole",
            "xfce4-terminal",
            "xterm",
        ]
        .map(str::to_owned),
    );
    let mut last = ShellError::Unsupported;
    for term in candidates {
        match Command::new(&term)
            .current_dir(dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(_) => return Ok(()),
            Err(e) => last = ShellError::Io(e),
        }
    }
    Err(last)
}

/// `$VAR`, `${VAR}` and a leading `~` expanded; unknown variables stay as written.
pub(crate) fn expand_env(input: &str) -> String {
    let input = match input.strip_prefix('~') {
        Some(rest) if rest.is_empty() || rest.starts_with('/') => {
            format!("{}{rest}", home().display())
        }
        _ => input.to_owned(),
    };
    let mut out = String::with_capacity(input.len());
    let mut rest = input.as_str();
    while let Some(at) = rest.find('$') {
        out.push_str(&rest[..at]);
        let after = &rest[at + 1..];
        let (name, used) = if let Some(braced) = after.strip_prefix('{') {
            match braced.find('}') {
                Some(end) => (&braced[..end], end + 2),
                None => ("", 0),
            }
        } else {
            let end = after
                .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                .unwrap_or(after.len());
            (&after[..end], end)
        };
        match (!name.is_empty())
            .then(|| std::env::var(name).ok())
            .flatten()
        {
            Some(value) => out.push_str(&value),
            None => out.push_str(&rest[at..at + 1 + used]),
        }
        rest = &after[used..];
    }
    out.push_str(rest);
    out
}

/// UI language from `ARKE_LANG`, else `LC_ALL` / `LC_MESSAGES` / `LANG`.
pub(crate) fn ui_locale() -> String {
    if let Ok(lang) = std::env::var("ARKE_LANG")
        && !lang.trim().is_empty()
    {
        return lang;
    }
    let raw = ["LC_ALL", "LC_MESSAGES", "LANG"]
        .into_iter()
        .find_map(|k| std::env::var(k).ok().filter(|v| !v.is_empty()))
        .unwrap_or_else(|| "en".to_owned());
    let clean = raw
        .split(['.', '@'])
        .next()
        .unwrap_or("en")
        .replace('_', "-");
    if clean.eq_ignore_ascii_case("c") || clean.eq_ignore_ascii_case("posix") {
        return "en".to_owned();
    }
    match clean.as_str() {
        s if s.starts_with("zh-TW") || s.starts_with("zh-HK") => "zh-TW".to_owned(),
        s if s.starts_with("zh") => "zh-CN".to_owned(),
        s if s.starts_with("pt-BR") => "pt-BR".to_owned(),
        s => s.split('-').next().unwrap_or("en").to_owned(),
    }
}

/// BCP-47 user locale name (`en-US`, `vi-VN`, ...) from the POSIX environment.
pub(crate) fn user_locale_name() -> String {
    let raw = ["LC_ALL", "LANG"]
        .into_iter()
        .find_map(|k| std::env::var(k).ok().filter(|v| !v.is_empty()))
        .unwrap_or_else(|| "en_US".to_owned());
    let clean = raw
        .split(['.', '@'])
        .next()
        .unwrap_or("en_US")
        .replace('_', "-");
    if clean.eq_ignore_ascii_case("c") || clean.eq_ignore_ascii_case("posix") {
        "en-US".to_owned()
    } else {
        clean
    }
}

/// `time` in the local time zone as `[year, month, day, hour, minute, second]`.
pub(crate) fn local_parts(time: SystemTime) -> Option<[u16; 6]> {
    let secs = libc::time_t::try_from(time.duration_since(UNIX_EPOCH).ok()?.as_secs()).ok()?;
    let mut tm = std::mem::MaybeUninit::<libc::tm>::uninit();
    // SAFETY: both pointers are valid; `localtime_r` is the thread-safe variant.
    if unsafe { libc::localtime_r(&raw const secs, tm.as_mut_ptr()) }.is_null() {
        return None;
    }
    // SAFETY: `localtime_r` succeeded, so it initialized `tm`.
    let tm = unsafe { tm.assume_init() };
    let part = |v: libc::c_int| u16::try_from(v).ok();
    Some([
        part(tm.tm_year + 1900)?,
        part(tm.tm_mon + 1)?,
        part(tm.tm_mday)?,
        part(tm.tm_hour)?,
        part(tm.tm_min)?,
        part(tm.tm_sec)?,
    ])
}

/// `time` as `YYYY-MM-DD HH:MM` in the local time zone; empty before 1970.
pub(crate) fn local_text(time: SystemTime) -> String {
    local_parts(time).map_or_else(String::new, |[y, mo, d, h, mi, _]| {
        format!("{y:04}-{mo:02}-{d:02} {h:02}:{mi:02}")
    })
}

/// Seconds east of UTC of the local time zone now.
pub(crate) fn utc_offset() -> i64 {
    let mut tm = std::mem::MaybeUninit::<libc::tm>::uninit();
    // SAFETY: a null pointer asks `time()` only to return the current epoch time.
    let now = unsafe { libc::time(std::ptr::null_mut()) };
    // SAFETY: both pointers are valid.
    if unsafe { libc::localtime_r(&raw const now, tm.as_mut_ptr()) }.is_null() {
        return 0;
    }
    // SAFETY: `localtime_r` succeeded, so `tm` is initialized.
    i64::from(unsafe { tm.assume_init() }.tm_gmtoff)
}

/// Whether process `pid` is still alive.
pub(crate) fn process_running(pid: u32) -> bool {
    let Ok(pid) = libc::pid_t::try_from(pid) else {
        return false;
    };
    if pid <= 0 {
        return false;
    }
    // SAFETY: signal 0 performs existence/permission check without sending a signal.
    if unsafe { libc::kill(pid, 0) } == 0 {
        return true;
    }
    std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

/// Executable path of process `pid` from `/proc/<pid>/exe`.
pub(crate) fn process_exe(pid: u32) -> Option<PathBuf> {
    let link = std::fs::read_link(format!("/proc/{pid}/exe")).ok()?;
    let text = link.to_string_lossy();
    Some(match text.strip_suffix(" (deleted)") {
        Some(clean) => PathBuf::from(clean),
        None => link,
    })
}

/// Waits up to `timeout` for process `pid` to exit.
pub(crate) fn wait_for_process(pid: u32, timeout: Duration) {
    let deadline = std::time::Instant::now() + timeout;
    while process_running(pid) && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// Process memory statistics `(working_set, private_bytes, virtual_bytes, pagefile)` from `/proc/self/statm`.
pub(crate) fn memory_use() -> Option<(u64, u64, u64, u64)> {
    let statm = std::fs::read_to_string("/proc/self/statm").ok()?;
    let mut parts = statm.split_whitespace();
    let virt_pages: u64 = parts.next()?.parse().ok()?;
    let rss_pages: u64 = parts.next()?.parse().ok()?;
    let shared_pages: u64 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    // SAFETY: `sysconf(_SC_PAGESIZE)` takes no pointers and is thread-safe.
    let page = u64::try_from(unsafe { libc::sysconf(libc::_SC_PAGESIZE) }).unwrap_or(4096);
    let rss = rss_pages.saturating_mul(page);
    let private = rss_pages.saturating_sub(shared_pages).saturating_mul(page);
    let virt = virt_pages.saturating_mul(page);
    Some((rss, private, virt, 0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn removable_scan_lists_only_unmounted_filesystems_on_removable_devices() {
        let json = r#"{
          "blockdevices": [
            {"name":"/dev/sda","type":"disk","rm":true,"tran":null,"children":[
              {"name":"/dev/sda1","type":"part","rm":true,"tran":null,"fstype":"exfat","label":"Ventoy","mountpoints":[]},
              {"name":"/dev/sda2","type":"part","rm":true,"tran":null,"fstype":"vfat","label":"VTOYEFI","mountpoints":[]},
              {"name":"/dev/sda3","type":"part","rm":true,"tran":null,"fstype":null,"label":null,"mountpoints":[]}
            ]},
            {"name":"/dev/sdb","type":"disk","rm":false,"tran":"usb","children":[
              {"name":"/dev/sdb1","type":"part","rm":false,"tran":null,"fstype":"ext4","label":null,"mountpoints":[]}
            ]},
            {"name":"/dev/nvme0n1","type":"disk","rm":false,"tran":"nvme","children":[
              {"name":"/dev/nvme0n1p1","type":"part","rm":false,"tran":null,"fstype":"vfat","label":null,"mountpoints":["/boot/efi"]},
              {"name":"/dev/nvme0n1p3","type":"part","rm":false,"tran":null,"fstype":"ext4","label":null,"mountpoints":["/"]}
            ]}
          ]
        }"#;
        assert_eq!(
            parse_removable_volumes(json).unwrap(),
            [
                RemovableVolume {
                    device: PathBuf::from("/dev/sda1"),
                    label: "Ventoy".into(),
                    mountpoint: None,
                },
                RemovableVolume {
                    device: PathBuf::from("/dev/sda2"),
                    label: "VTOYEFI".into(),
                    mountpoint: None,
                },
                RemovableVolume {
                    device: PathBuf::from("/dev/sdb1"),
                    label: "sdb1".into(),
                    mountpoint: None,
                },
            ]
        );
    }

    #[test]
    fn split_words_handles_quotes_and_escapes() {
        assert_eq!(
            split_words(r#"code --reuse-window "/home/fus/My Docs" 'a b'"#),
            ["code", "--reuse-window", "/home/fus/My Docs", "a b"]
        );
    }

    #[test]
    fn gvfs_labels_and_udev_escapes_format_cleanly() {
        assert_eq!(
            format_gvfs_label("smb-share:server=nas.local,share=Media"),
            "Media on nas.local"
        );
        assert_eq!(format_gvfs_label("mtp:host=Pixel_8"), "Pixel_8");
        assert_eq!(unescape_udev_name(r"USB\x20Drive"), "USB Drive");
    }

    #[test]
    fn create_shortcuts_makes_numbered_symlinks_on_collision() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("notes.txt");
        std::fs::write(&src, "hi").unwrap();
        let first = create_shortcuts(std::slice::from_ref(&src), dir.path()).unwrap();
        let second = create_shortcuts(std::slice::from_ref(&src), dir.path()).unwrap();
        assert_eq!(first, [dir.path().join("notes (link).txt")]);
        assert_eq!(second, [dir.path().join("notes (link 2).txt")]);
        assert!(first[0].is_symlink());
    }

    #[test]
    fn format_terminal_command_expands_placeholders_and_quoted_programs() {
        let dir = Path::new("/home/fus/My Project");
        assert_eq!(
            format_terminal_command("alacritty", dir),
            Some(("alacritty".to_owned(), Vec::new()))
        );
        assert_eq!(
            format_terminal_command(r#""/usr/bin/alacritty" --working-directory {dir}"#, dir),
            Some((
                "/usr/bin/alacritty".to_owned(),
                vec![
                    "--working-directory".to_owned(),
                    "/home/fus/My Project".to_owned(),
                ]
            ))
        );
        assert_eq!(
            format_terminal_command("xfce4-terminal --working-directory=%f", dir),
            Some((
                "xfce4-terminal".to_owned(),
                vec!["--working-directory=/home/fus/My Project".to_owned()]
            ))
        );
    }
}
