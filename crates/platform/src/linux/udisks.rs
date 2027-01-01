// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Drives as UDisks2 (the disk service of GNOME, KDE and the rest) knows them: which physical
//! drive a mounted folder is on, whether it can be ejected, what an optical drive holds, and
//! ejecting it. All of it is read from one `GetManagedObjects` call on the system bus, so
//! everything here that asks the bus is for a background thread; [`is_ejectable`] and
//! [`is_optical`] are the exceptions, which only read `/sys` and the mount table to be quick
//! enough for a menu.

use std::collections::HashMap;
use std::ffi::OsString;
use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use parking_lot::Mutex;
use zbus::blocking::Connection;
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

use super::disks;
use super::mounts::{self, Mount};
use crate::disc::{DiscMedia, DriveFacts};
use crate::error::EjectError;

const NAME: &str = "org.freedesktop.UDisks2";
const ROOT: &str = "/org/freedesktop/UDisks2";
const OBJECT_MANAGER: &str = "org.freedesktop.DBus.ObjectManager";
const BLOCK: &str = "org.freedesktop.UDisks2.Block";
const DRIVE: &str = "org.freedesktop.UDisks2.Drive";
const FILESYSTEM: &str = "org.freedesktop.UDisks2.Filesystem";
const ENCRYPTED: &str = "org.freedesktop.UDisks2.Encrypted";

type Props = HashMap<String, OwnedValue>;
type Objects = HashMap<OwnedObjectPath, HashMap<String, Props>>;

/// A block device (a disk, a partition, an unlocked encrypted volume) as far as ejecting goes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Block {
    /// Its object path.
    path: String,
    /// Its `/dev/...` path.
    device: PathBuf,
    /// Filesystem label (when any).
    label: String,
    /// Size in bytes.
    size: u64,
    /// Usage (`filesystem`, `crypto`, ...).
    id_usage: String,
    hint_ignore: bool,
    has_filesystem: bool,
    /// The drive it is on (its object path); none for a device that isn't on one.
    drive: Option<String>,
    /// For an unlocked encrypted volume, the encrypted device under it.
    backing: Option<String>,
    /// Where its file system is mounted.
    mounts: Vec<PathBuf>,
    /// Whether it is an encrypted device that can be locked.
    encrypted: bool,
}

/// An unmounted USB/removable partition reported by UDisks2.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnmountedVolume {
    /// Block device path (e.g. `/dev/sdb1`).
    pub device: PathBuf,
    /// Display label for the volume.
    pub label: String,
    /// Volume size in bytes.
    pub size: u64,
}

/// A physical drive.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "UDisks' own drive properties, each a yes or no"
)]
struct DriveInfo {
    /// Its object path.
    path: String,
    /// The name UDisks gives it (vendor, model, serial); empty when it has none.
    id: String,
    model_name: String,
    connection_bus: String,
    removable: bool,
    ejectable: bool,
    can_power_off: bool,
    optical: bool,
    media_available: bool,
    blank: bool,
    tracks: u32,
}

/// What UDisks said, reduced to what is used.
#[derive(Debug, Default)]
struct Model {
    blocks: Vec<Block>,
    drives: Vec<DriveInfo>,
}

/// What it takes to eject a drive, in the order it is done.
#[derive(Debug, Default, PartialEq, Eq)]
struct Plan {
    /// Block devices whose file systems are unmounted.
    unmount: Vec<String>,
    /// Encrypted devices locked afterwards.
    lock: Vec<String>,
    /// The drive's object path.
    drive: String,
    /// What is done to the drive itself.
    action: Action,
}

#[derive(Debug, Default, PartialEq, Eq)]
enum Action {
    /// Take the disc or the medium out.
    #[default]
    Eject,
    /// Turn the drive off, which a stick or an external disk is safe to pull after.
    PowerOff,
    /// Neither is offered: unmounting was all there is.
    Nothing,
}

// What the bus gave, into the model.

fn text<'a>(props: &'a Props, name: &str) -> Option<&'a str> {
    match &**props.get(name)? {
        Value::Str(s) => Some(s.as_str()),
        _ => None,
    }
}

fn flag(props: &Props, name: &str) -> bool {
    props
        .get(name)
        .is_some_and(|v| matches!(&**v, Value::Bool(true)))
}

/// An object path property; `None` for no object (`/`).
fn object(props: &Props, name: &str) -> Option<String> {
    match &**props.get(name)? {
        Value::ObjectPath(p) if p.as_str() != "/" => Some(p.as_str().to_owned()),
        _ => None,
    }
}

/// A NUL-terminated byte-string property into a `PathBuf`.
fn byte_path(props: &Props, name: &str) -> PathBuf {
    let Some(Value::Array(bytes)) = props.get(name).map(|v| &**v) else {
        return PathBuf::new();
    };
    let raw: Vec<u8> = bytes
        .inner()
        .iter()
        .filter_map(|b| match b {
            Value::U8(n) => Some(*n),
            _ => None,
        })
        .take_while(|&n| n != 0)
        .collect();
    if raw.is_empty() {
        PathBuf::new()
    } else {
        PathBuf::from(OsString::from_vec(raw))
    }
}

fn u64_prop(props: &Props, name: &str) -> u64 {
    match props.get(name).map(|v| &**v) {
        Some(Value::U64(n)) => *n,
        _ => 0,
    }
}

/// The paths of a `MountPoints` property: byte strings that end with a NUL.
fn mount_points(props: &Props) -> Vec<PathBuf> {
    let Some(Value::Array(points)) = props.get("MountPoints").map(|v| &**v) else {
        return Vec::new();
    };
    points
        .inner()
        .iter()
        .filter_map(|point| {
            let Value::Array(bytes) = point else {
                return None;
            };
            let bytes: Vec<u8> = bytes
                .inner()
                .iter()
                .filter_map(|b| match b {
                    Value::U8(n) => Some(*n),
                    _ => None,
                })
                .take_while(|&n| n != 0)
                .collect();
            (!bytes.is_empty()).then(|| PathBuf::from(OsString::from_vec(bytes)))
        })
        .collect()
}

fn media_compatibility(props: &Props) -> Vec<String> {
    match props.get("MediaCompatibility").map(|v| &**v) {
        Some(Value::Array(items)) => items
            .inner()
            .iter()
            .filter_map(|v| match v {
                Value::Str(s) => Some(s.as_str().to_owned()),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

fn model(objects: &Objects) -> Model {
    let mut model = Model::default();
    for (path, interfaces) in objects {
        if let Some(props) = interfaces.get(DRIVE) {
            let optical = flag(props, "Optical")
                || media_compatibility(props)
                    .iter()
                    .any(|m| m.starts_with("optical_"));
            model.drives.push(DriveInfo {
                path: path.as_str().to_owned(),
                id: text(props, "Id").unwrap_or_default().to_owned(),
                model_name: text(props, "Model").unwrap_or_default().to_owned(),
                connection_bus: text(props, "ConnectionBus").unwrap_or_default().to_owned(),
                removable: flag(props, "Removable"),
                ejectable: flag(props, "Ejectable"),
                can_power_off: flag(props, "CanPowerOff"),
                optical,
                media_available: flag(props, "MediaAvailable"),
                blank: flag(props, "OpticalBlank"),
                tracks: match props.get("OpticalNumTracks").map(|v| &**v) {
                    Some(Value::U32(n)) => *n,
                    _ => 0,
                },
            });
        }
        if let Some(block) = interfaces.get(BLOCK) {
            model.blocks.push(Block {
                path: path.as_str().to_owned(),
                device: byte_path(block, "Device"),
                label: text(block, "IdLabel").unwrap_or_default().to_owned(),
                size: u64_prop(block, "Size"),
                id_usage: text(block, "IdUsage").unwrap_or_default().to_owned(),
                hint_ignore: flag(block, "HintIgnore"),
                has_filesystem: interfaces.contains_key(FILESYSTEM),
                drive: object(block, "Drive"),
                backing: object(block, "CryptoBackingDevice"),
                mounts: interfaces.get(FILESYSTEM).map_or_default(mount_points),
                encrypted: interfaces.contains_key(ENCRYPTED),
            });
        }
    }
    model
}

// What the model says.

impl Model {
    /// The drive `block` is on: its own, or that of the encrypted device under it.
    fn drive_of(&self, block: &Block) -> Option<&DriveInfo> {
        let mut at = block;
        // Encrypted devices stack at most a few deep.
        for _ in 0..4 {
            if let Some(drive) = &at.drive {
                return self.drives.iter().find(|d| d.path == *drive);
            }
            let under = at.backing.as_ref()?;
            at = self.blocks.iter().find(|b| b.path == *under)?;
        }
        None
    }

    /// The drive whose file system is mounted at `root`, or whose block device is `root`.
    fn drive_at(&self, root: &Path) -> Option<&DriveInfo> {
        let block = self
            .blocks
            .iter()
            .find(|b| b.mounts.iter().any(|m| m == root) || (!b.device.as_os_str().is_empty() && b.device == root))?;
        self.drive_of(block)
    }

    fn block_for(&self, root: &Path) -> Option<&Block> {
        self.blocks
            .iter()
            .find(|b| b.mounts.iter().any(|m| m == root) || (!b.device.as_os_str().is_empty() && b.device == root))
    }

    /// Whether anything is mounted at `root`.
    fn is_mounted(&self, root: &Path) -> bool {
        self.blocks
            .iter()
            .any(|b| b.mounts.iter().any(|m| m == root))
    }

    /// What ejecting the drive at `root` takes.
    fn plan(&self, root: &Path) -> Result<Plan, EjectError> {
        let drive = match self.drive_at(root) {
            Some(drive) => drive,
            None if self.is_mounted(root) => return Err(EjectError::NotFound),
            None => return Err(EjectError::NotDrive),
        };
        let ours: Vec<&Block> = self
            .blocks
            .iter()
            .filter(|b| self.drive_of(b).is_some_and(|d| d.path == drive.path))
            .collect();
        let unmount = ours
            .iter()
            .filter(|b| !b.mounts.is_empty())
            .map(|b| b.path.clone())
            .collect();
        // Only a volume that has been unlocked has a device on top of it.
        let lock = ours
            .iter()
            .filter(|b| {
                b.encrypted
                    && self
                        .blocks
                        .iter()
                        .any(|o| o.backing.as_ref() == Some(&b.path))
            })
            .map(|b| b.path.clone())
            .collect();
        let action = if drive.optical {
            Action::Eject
        } else if drive.can_power_off {
            Action::PowerOff
        } else if drive.ejectable {
            Action::Eject
        } else {
            Action::Nothing
        };
        Ok(Plan {
            unmount,
            lock,
            drive: drive.path.clone(),
            action,
        })
    }
}

impl DriveInfo {
    /// What the disc in the drive is.
    fn media(&self) -> DiscMedia {
        DiscMedia::from_facts(DriveFacts {
            optical: self.optical,
            media_present: self.media_available,
            volume_recognized: !self.blank,
            tracks: self.tracks,
        })
    }
}

// The bus.

fn model_now() -> zbus::Result<Model> {
    let bus = Connection::system()?;
    Ok(model(&objects(&bus)?))
}

fn objects(bus: &Connection) -> zbus::Result<Objects> {
    let reply = bus.call_method(
        Some(NAME),
        ROOT,
        Some(OBJECT_MANAGER),
        "GetManagedObjects",
        &(),
    )?;
    reply.body().deserialize::<Objects>()
}

/// Calls `method` of `interface` on the object `path`, with no options.
fn call(bus: &Connection, path: &str, interface: &str, method: &str) -> zbus::Result<()> {
    let options: HashMap<&str, Value<'_>> = HashMap::new();
    bus.call_method(Some(NAME), path, Some(interface), method, &(options,))?;
    Ok(())
}

/// The error UDisks answered with, as the reason the user is told. A drive in use is the one
/// failure with a name of its own.
fn eject_error(error: &zbus::Error) -> EjectError {
    match error {
        zbus::Error::MethodError(name, detail, _) => match name.as_str() {
            "org.freedesktop.UDisks2.Error.DeviceBusy" => EjectError::Busy,
            // No UDisks on the bus (a server, a minimal desktop).
            "org.freedesktop.DBus.Error.ServiceUnknown"
            | "org.freedesktop.DBus.Error.NameHasNoOwner" => EjectError::NotFound,
            _ => EjectError::Shell(
                detail
                    .clone()
                    .filter(|d| !d.is_empty())
                    .unwrap_or_else(|| name.as_str().to_owned()),
            ),
        },
        other => EjectError::Shell(other.to_string()),
    }
}

/// A file system mounted at `points` is in use: by the programs that have something open there
/// or run there, as GNOME's "Volume is busy" names them; [`EjectError::Busy`] when none of the
/// user's own does (another user's program, the kernel's swap or loop device).
fn busy_by<'a>(points: impl Iterator<Item = &'a PathBuf>) -> EjectError {
    let mut names: Vec<String> = Vec::new();
    for point in points {
        for holder in crate::linux::open_files::holders(point) {
            if !names.contains(&holder.app) {
                names.push(holder.app);
            }
        }
    }
    if names.is_empty() {
        EjectError::Busy
    } else {
        EjectError::BusyBy {
            name: names.join(", "),
        }
    }
}

/// Whether `error` is UDisks saying the file system was not mounted: unmounting what is already
/// unmounted is what was asked for.
fn is_not_mounted(error: &zbus::Error) -> bool {
    matches!(error, zbus::Error::MethodError(name, _, _)
        if name.as_str() == "org.freedesktop.UDisks2.Error.NotMounted")
}

/// Ejects the drive the folder mounted at `root` is on: every file system on the drive is
/// unmounted (the system may ask for the user's password), encrypted volumes are locked, and the
/// drive is ejected, or powered off when it can be and isn't optical. [`EjectError::Busy`] when a
/// file system is in use. Asks the system bus; polkit may show its own prompt: a background
/// thread.
pub fn eject(root: &Path) -> Result<(), EjectError> {
    let bus = Connection::system().map_err(|e| eject_error(&e))?;
    let model = model(&objects(&bus).map_err(|e| eject_error(&e))?);
    let plan = model.plan(root)?;
    for block in &plan.unmount {
        match call(&bus, block, FILESYSTEM, "Unmount") {
            Err(e) if is_not_mounted(&e) => {}
            Err(e) => {
                return Err(match eject_error(&e) {
                    EjectError::Busy => busy_by(
                        model
                            .blocks
                            .iter()
                            .filter(|b| b.path == *block)
                            .flat_map(|b| &b.mounts),
                    ),
                    other => other,
                });
            }
            Ok(()) => {}
        }
    }
    for block in &plan.lock {
        call(&bus, block, ENCRYPTED, "Lock").map_err(|e| eject_error(&e))?;
    }
    let done = match plan.action {
        Action::Eject => call(&bus, &plan.drive, DRIVE, "Eject"),
        Action::PowerOff => call(&bus, &plan.drive, DRIVE, "PowerOff"),
        Action::Nothing => Ok(()),
    };
    done.map_err(|e| eject_error(&e))
}

/// What the disc in the optical drive the folder at `root` is on is; not optical when `root`
/// isn't on a drive UDisks knows. A bus call: background thread.
pub fn disc_media(root: &Path) -> DiscMedia {
    model_now()
        .ok()
        .and_then(|m| m.drive_at(root).map(DriveInfo::media))
        .unwrap_or(DiscMedia::NotOptical)
}

/// The key of the physical drive the folder at `path` is on: UDisks's name for it, so two
/// partitions of one disk share it; the mount's device where UDisks can't say (a logical volume,
/// no UDisks); `None` when `path` is on no mount. A share's key is its address. Asked once for
/// each device. A bus call: background thread.
pub fn drive_key(path: &Path) -> Option<String> {
    static KNOWN: LazyLock<Mutex<HashMap<String, String>>> =
        LazyLock::new(|| Mutex::new(HashMap::new()));
    let all = mounts::mounts();
    let real = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let mount = mounts::mount_of(&all, &real)?;
    if mount.is_network() {
        return Some(format!("net:{}", mount.source));
    }
    let device = format!("{}:{}", mount.source, mount.point.display());
    if let Some(key) = KNOWN.lock().get(&device) {
        return Some(key.clone());
    }
    let named = model_now()
        .ok()
        .and_then(|m| m.drive_at(&mount.point).map(|d| d.id.clone()))
        .filter(|id| !id.is_empty());
    Some(match named {
        Some(id) => {
            let key = format!("disk:{id}");
            KNOWN.lock().insert(device, key.clone());
            key
        }
        None => format!("dev:{}", mount.source),
    })
}

// What `/sys` and the mount table say, for a menu.

/// What the kernel tells of the device behind a mount, without a bus call.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Class {
    optical: bool,
    removable: bool,
    /// On the USB bus: an external disk, which doesn't say it is removable.
    usb: bool,
}

fn class_of(mount: &Mount) -> Class {
    let device = std::fs::canonicalize(&mount.source).ok();
    let name = device
        .as_ref()
        .and_then(|d| d.file_name())
        .map_or_default(|n| n.to_string_lossy().into_owned());
    let optical = is_optical_name(&name);
    let usb = std::fs::canonicalize(Path::new("/sys/class/block").join(&name)).is_ok_and(|p| {
        p.components()
            .any(|c| c.as_os_str().as_bytes().starts_with(b"usb"))
    });
    Class {
        optical,
        removable: disks::kind_of_mount(mount).is_some_and(|k| k.removable),
        usb,
    }
}

/// Whether a block device's name (`sr0`, `scd1`) is a CD or DVD drive's.
fn is_optical_name(name: &str) -> bool {
    ["sr", "scd"].iter().any(|prefix| {
        name.strip_prefix(prefix)
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
    })
}

/// Unmounted USB or removable partitions with a mountable filesystem.
pub fn unmounted_usb_partitions() -> Vec<UnmountedVolume> {
    let Ok(model) = model_now() else {
        return Vec::new();
    };
    let mut out: Vec<UnmountedVolume> = model
        .blocks
        .iter()
        .filter(|b| {
            b.has_filesystem
                && b.mounts.is_empty()
                && !b.hint_ignore
                && b.id_usage == "filesystem"
                && !b.device.as_os_str().is_empty()
        })
        .filter_map(|b| {
            let drive = model.drive_of(b)?;
            if !(drive.removable || drive.connection_bus == "usb") {
                return None;
            }
            let label = if !b.label.trim().is_empty() {
                b.label.trim().to_owned()
            } else if !drive.model_name.trim().is_empty() {
                drive.model_name.trim().to_owned()
            } else {
                b.device
                    .file_name()
                    .map_or_else(|| "USB Drive".to_owned(), |n| n.to_string_lossy().into_owned())
            };
            Some(UnmountedVolume {
                device: b.device.clone(),
                label,
                size: b.size,
            })
        })
        .collect();
    out.sort_by(|a, b| a.device.cmp(&b.device));
    out
}

/// Whether `path` is an unmounted `/dev/...` block device node.
pub fn is_unmounted_block(path: &Path) -> bool {
    use std::os::unix::fs::FileTypeExt as _;
    path.starts_with("/dev")
        && std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_block_device())
}

/// Mounts the block device `device` (e.g. `/dev/sdb1`) via UDisks2 and returns its mount point.
pub fn mount_device(device: &Path) -> Result<PathBuf, EjectError> {
    let bus = Connection::system().map_err(|e| eject_error(&e))?;
    let model = model(&objects(&bus).map_err(|e| eject_error(&e))?);
    let block = model
        .blocks
        .iter()
        .find(|b| b.device == device && b.has_filesystem)
        .ok_or(EjectError::NotFound)?;
    if let Some(existing) = block.mounts.first() {
        return Ok(existing.clone());
    }
    let options: HashMap<&str, Value<'_>> = HashMap::new();
    let reply = bus
        .call_method(
            Some(NAME),
            block.path.as_str(),
            Some(FILESYSTEM),
            "Mount",
            &(options,),
        )
        .map_err(|e| eject_error(&e))?;
    let mount_path = reply
        .body()
        .deserialize::<String>()
        .map_err(|e| eject_error(&e))?;
    Ok(PathBuf::from(mount_path))
}

/// Formats the filesystem on the block device at `root` (either mount point or `/dev/...`).
pub fn format_device(root: &Path, fs_type: &str, label: &str) -> Result<(), String> {
    let bus = Connection::system().map_err(|e| e.to_string())?;
    let model = model(&objects(&bus).map_err(|e| e.to_string())?);
    let block = model
        .block_for(root)
        .ok_or_else(|| "Device not found in UDisks2".to_owned())?;
    if !block.mounts.is_empty() {
        match call(&bus, &block.path, FILESYSTEM, "Unmount") {
            Err(e) if is_not_mounted(&e) => {}
            Err(e) => return Err(eject_error(&e).to_string()),
            Ok(()) => {}
        }
    }
    let mut options: HashMap<&str, Value<'_>> = HashMap::new();
    if !label.trim().is_empty() {
        options.insert("label", Value::from(label.trim()));
    }
    if fs_type == "ext4" {
        options.insert("take-ownership", Value::from(true));
    }
    bus.call_method(
        Some(NAME),
        block.path.as_str(),
        Some(BLOCK),
        "Format",
        &(fs_type, options),
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

/// Watches UDisks2 on the system bus for added/removed block devices (including unmounted USBs).
pub fn watch_udisks(tx: flume::Sender<crate::DriveEvent>) {
    crate::spawn_thread("udisks-watch", move || {
        let Ok(bus) = Connection::system() else {
            return;
        };
        let Ok(rule) = zbus::MatchRule::builder()
            .msg_type(zbus::message::Type::Signal)
            .interface(OBJECT_MANAGER)
            .and_then(|b| b.sender(NAME))
            .map(zbus::match_rule::Builder::build)
        else {
            return;
        };
        let Ok(signals) = zbus::blocking::MessageIterator::for_match_rule(rule, &bus, None) else {
            return;
        };
        for signal in signals {
            if signal.is_ok() && tx.send(crate::DriveEvent::Changed).is_err() {
                return;
            }
        }
    });
}

/// The class of the mount at `root`; `None` for a share or a path on no mount.
fn class_at(root: &Path) -> Option<Class> {
    if is_unmounted_block(root) {
        return Some(class_of_device(root));
    }
    let all = mounts::mounts();
    let real = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let mount = mounts::mount_of(&all, &real)?;
    (!mount.is_network()).then(|| class_of(mount))
}

fn class_of_device(dev: &Path) -> Class {
    let canonical = std::fs::canonicalize(dev).unwrap_or_else(|_| dev.to_path_buf());
    let name = canonical
        .file_name()
        .map_or_default(|n| n.to_string_lossy().into_owned());
    let optical = is_optical_name(&name);
    let sys_block = Path::new("/sys/class/block").join(&name);
    let usb = std::fs::canonicalize(&sys_block).is_ok_and(|p| {
        p.components()
            .any(|c| c.as_os_str().as_bytes().starts_with(b"usb"))
    });
    let removable = std::fs::read_to_string(sys_block.join("removable"))
        .or_else(|_| {
            std::fs::canonicalize(&sys_block)
                .ok()
                .and_then(|p| p.parent().map(|par| std::fs::read_to_string(par.join("removable"))))
                .unwrap_or(Err(std::io::Error::from(std::io::ErrorKind::NotFound)))
        })
        .is_ok_and(|s| s.trim() == "1");
    Class {
        optical,
        removable,
        usb,
    }
}

/// Whether the folder at `root` is on a drive that can be taken out: a stick or a card (the
/// kernel's removable flag), an external USB disk, or an optical drive. Reads `/sys`, no bus.
pub fn is_ejectable(root: &Path) -> bool {
    class_at(root).is_some_and(|c| c.optical || c.removable || c.usb)
}

/// Whether the folder at `root` is on an optical drive (`/dev/sr0`). No bus, no disc access.
pub fn is_optical(root: &Path) -> bool {
    class_at(root).is_some_and(|c| c.optical)
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::{Action, Block, DriveInfo, Model, Plan, is_optical_name};
    use crate::disc::DiscMedia;
    use crate::error::EjectError;

    fn drive(path: &str, id: &str) -> DriveInfo {
        DriveInfo {
            path: path.into(),
            id: id.into(),
            ..DriveInfo::default()
        }
    }

    fn block(path: &str, drive: Option<&str>, mount: Option<&str>) -> Block {
        Block {
            path: path.into(),
            drive: drive.map(Into::into),
            mounts: mount.map(PathBuf::from).into_iter().collect(),
            ..Block::default()
        }
    }

    /// A stick with two partitions (one mounted, one unlocked from encryption), and a disc.
    fn model() -> Model {
        let stick = DriveInfo {
            can_power_off: true,
            ejectable: true,
            ..drive("/d/stick", "Kingston-DT")
        };
        let disc = DriveInfo {
            optical: true,
            media_available: true,
            can_power_off: true,
            ..drive("/d/sr0", "QEMU-DVD")
        };
        let mut crypt = block("/b/sdb2", Some("/d/stick"), None);
        crypt.encrypted = true;
        let mut clear = block("/b/dm0", None, Some("/media/me/secret"));
        clear.backing = Some("/b/sdb2".into());
        Model {
            blocks: vec![
                block("/b/sdb1", Some("/d/stick"), Some("/media/me/STICK")),
                crypt,
                clear,
                block("/b/sr0", Some("/d/sr0"), Some("/media/me/DISC")),
                block("/b/lvm", None, Some("/")),
            ],
            drives: vec![stick, disc],
        }
    }

    #[test]
    fn a_mount_is_found_through_its_block_and_encrypted_device() {
        let m = model();
        let id = |root: &str| m.drive_at(Path::new(root)).map(|d| d.id.as_str());
        assert_eq!(id("/media/me/STICK"), Some("Kingston-DT"));
        // The unlocked volume is on the drive its encrypted device is on.
        assert_eq!(id("/media/me/secret"), Some("Kingston-DT"));
        assert_eq!(id("/media/me/DISC"), Some("QEMU-DVD"));
        assert_eq!(id("/"), None);
        assert_eq!(id("/nowhere"), None);
    }

    #[test]
    fn ejecting_a_stick_unmounts_every_volume_locks_and_powers_off() {
        let plan = model().plan(Path::new("/media/me/STICK")).unwrap();
        let mut unmount = plan.unmount.clone();
        unmount.sort();
        assert_eq!(unmount, ["/b/dm0", "/b/sdb1"]);
        assert_eq!(plan.lock, ["/b/sdb2"]);
        assert_eq!(plan.drive, "/d/stick");
        assert_eq!(plan.action, Action::PowerOff);
    }

    #[test]
    fn a_disc_is_ejected_not_powered_off() {
        let plan = model().plan(Path::new("/media/me/DISC")).unwrap();
        assert_eq!(
            plan,
            Plan {
                unmount: vec!["/b/sr0".into()],
                lock: Vec::new(),
                drive: "/d/sr0".into(),
                action: Action::Eject,
            }
        );
    }

    #[test]
    fn what_is_not_a_known_drive_says_why() {
        let m = model();
        // Mounted, but UDisks has no drive for it (a logical volume).
        assert!(matches!(m.plan(Path::new("/")), Err(EjectError::NotFound)));
        assert!(matches!(
            m.plan(Path::new("/media/me/other")),
            Err(EjectError::NotDrive)
        ));
    }

    #[test]
    fn a_drive_that_cannot_be_ejected_is_only_unmounted() {
        let mut m = model();
        m.drives[0].can_power_off = false;
        m.drives[0].ejectable = false;
        assert_eq!(
            m.plan(Path::new("/media/me/STICK")).unwrap().action,
            Action::Nothing
        );
        m.drives[0].ejectable = true;
        assert_eq!(
            m.plan(Path::new("/media/me/STICK")).unwrap().action,
            Action::Eject
        );
    }

    #[test]
    fn a_disc_is_blank_when_udisks_says_so() {
        let mut d = drive("/d/sr0", "x");
        assert_eq!(d.media(), DiscMedia::NotOptical);
        d.optical = true;
        assert_eq!(d.media(), DiscMedia::NoDisc);
        d.media_available = true;
        d.blank = true;
        assert_eq!(d.media(), DiscMedia::Blank);
        d.blank = false;
        assert_eq!(d.media(), DiscMedia::Readable);
    }

    #[test]
    fn optical_devices_are_told_by_their_names() {
        for (name, optical) in [
            ("sr0", true),
            ("scd1", true),
            ("sda", false),
            ("sr", false),
            ("sri0", false),
            ("", false),
        ] {
            assert_eq!(is_optical_name(name), optical, "{name}");
        }
    }
}
