//! Thumbnail and system icon cache, one per app, shared by all tabs and windows.
//!
//! - Thumbnails: up to 3 background threads read via `Fs::read` and decode with
//!   `arke_core::thumbs` (a loader's threads start with work and end after a while without any,
//!   `arke_core::loader`).
//!   Each result is also kept compressed ([`arke_core::thumb_cache`]) in memory and on disk, so
//!   seeing it again costs a 0.1–0.2 ms decode instead of reading the original.
//! - Design files (PSD, PSB, AI) get the thumbnail they carry, on the same threads
//!   (`arke_core::design`, #365); one without falls back to its type's icon.
//! - Office documents and types with a thumbnail provider registered in Windows (found out per
//!   extension in the background, [`start_handler_probe`]) get Windows' thumbnail, made in the
//!   thumbnail host like a video's frame (#777); one Windows makes none for keeps its icon.
//! - An image or PDF Arke can't make a thumbnail of itself (an unusual TIFF, one too big to
//!   decode, an encrypted PDF) gets Windows' the same way (#751, #824).
//! - Photos and videos on a phone get the small picture the phone has of them, one at a time
//!   (#1009); the files themselves aren't read.
//! - System icons: 1 background thread (COM STA), only for `.exe`, `.lnk`, `.ico`, and folders'
//!   custom icons from their `desktop.ini` (#274); the same read tells Windows' own folders
//!   (Desktop, Downloads...) apart, which get Arke's icons for them (#915).
//! - Both only on local fixed drives (cached per drive letter; the check itself runs in the
//!   background).
//! - The visible tab calls [`MediaStore::want`] every frame with visible items first; requests
//!   scrolled away are dropped before work starts (`arke_core::loader`).
//! - Decoded images have a small budget: least recently used ones are freed and removed from the GPU
//!   atlas, but never the ones on screen or one page around it, in any window or pane, nor a
//!   picture of another size standing in for one (`media_budget.rs` has the rules). Scrolling back
//!   decodes them again from the compressed copy, on the UI thread while it fits in a few
//!   milliseconds.
//! - Each view says per frame what it wants: [`MediaStore::drawing`] when it renders, then
//!   [`MediaStore::want`] per list. The loaders are told when the frame ends, if that changed.

use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, LazyLock, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use arke_core::Entry;
use arke_core::filetype::{
    FileKind, MAX_THUMBNAIL_SOURCE, can_audio_thumbnail, can_design_thumbnail,
    can_device_thumbnail, can_handler_thumbnail, can_office_thumbnail, can_oversized_thumbnail,
    can_pdf_thumbnail, can_raw_thumbnail, can_thumbnail, can_video_thumbnail, design_file,
    maybe_transport_stream, sniffed_kind, wants_system_icon, wants_type_icon,
};
use arke_core::loader::Loader;
use arke_core::thumb_cache::{ThumbCache, ThumbKey};
use arke_core::thumbs::{SOURCE_SIZES, THUMBNAIL_SIZE, Thumbnail, decode_thumbnail};
use gpui::{
    App, AppContext, Context, Entity, EntityId, Global, RenderImage, Subscription, Task, WindowId,
};
use parking_lot::Mutex;

use crate::explorer::Services;
use crate::media_budget::{Decoded, Pins};
use crate::shell::KnownFolder;

/// System icon pixel size (the grid shows them at 64 px, the list at 16).
pub(crate) const SYSTEM_ICON_SIZE: u32 = 64;
/// The most a system icon is asked for: the largest frame an icon holds, which Windows keeps
/// sharp (bigger tiles stretch it).
const MAX_ICON_PX: u32 = 256;
/// Path of a type icon's key: `*` can't be in a file name, so it never names a file.
const TYPE_ICON_PREFIX: &str = "*.";
/// Decoded pixel bytes kept, counting what is on screen and a page around it (which stay even past
/// it). A 192px thumbnail is about 150 KB, so roughly 100 fit; the compressed copies cover the rest.
const CACHE_BUDGET: usize = 16 * 1024 * 1024;
/// Compressed thumbnails in memory: 5–15 KB each, so several thousand.
const COMPRESSED_BUDGET: usize = 48 * 1024 * 1024;
/// The disk cache folder's cap (`%LOCALAPPDATA%\Arke\thumbs`): tens of thousands of thumbnails.
const DISK_CAP: u64 = 256 * 1024 * 1024;
/// Time per frame for decoding compressed thumbnails on the UI thread (the rest go to the loader).
const SYNC_DECODE: Duration = Duration::from_millis(3);

/// Thumbnails the background loader was asked for (tests).
#[cfg(test)]
pub(crate) static THUMBNAIL_LOADS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

/// Folders whose listing was read for the pictures on their icon, in order (tests).
#[cfg(test)]
pub(crate) static FOLDER_PICTURE_READS: parking_lot::Mutex<Vec<PathBuf>> =
    parking_lot::Mutex::new(Vec::new());

/// Compressed thumbnails in memory and on disk, for every window. Tests keep them in memory only.
pub(crate) fn thumb_cache() -> &'static ThumbCache {
    static CACHE: OnceLock<ThumbCache> = OnceLock::new();
    CACHE.get_or_init(|| {
        let dir = crate::paths::thumbs_dir().filter(|_| !cfg!(test));
        ThumbCache::new(COMPRESSED_BUDGET, dir.map(|d| (d, DISK_CAP)))
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum MediaKind {
    Thumbnail,
    SystemIcon,
    /// A video's thumbnail: a frame, from Windows, made in a separate process (`thumb_host.rs`);
    /// for an audio file its cover art, the same way.
    Video,
    /// A PDF's first page, rendered by Windows in process (the same renderer as the preview).
    Pdf,
    /// A folder's custom icon, named by its `desktop.ini` (#274), at `px` (up to the 256 px of
    /// an `.ico`'s largest frame, which then fills a large tile like a thumbnail).
    FolderIcon,
    /// The first pictures of a folder, as two small prints on a transparent square that the
    /// icons view draws between the folder icon's back and its front (#324). Made from one read of
    /// the folder's listing and the pictures' own thumbnails.
    FolderPictures,
    /// The small picture a phone has of one of its photos or videos (#1009).
    Device,
}

impl MediaKind {
    /// A picture of the content (shown like a photo), not an icon.
    pub(crate) const fn is_picture(self) -> bool {
        matches!(
            self,
            Self::Thumbnail | Self::Video | Self::Pdf | Self::FolderPictures | Self::Device
        )
    }
}

/// File path plus mtime and size: an edited file gets a new key and never a stale thumbnail.
/// Thumbnails also carry the size they are decoded at (one of [`SOURCE_SIZES`]).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct MediaKey {
    pub(crate) path: PathBuf,
    modified: Option<SystemTime>,
    size: u64,
    pub(crate) kind: MediaKind,
    /// Longest side to decode a thumbnail at. For system icons the physical size they are drawn at
    /// (see [`icon_source_px`]), or 0 for the fixed [`SYSTEM_ICON_SIZE`].
    px: u32,
}

/// Per extension: whether the registered icon is the file itself (so no type icon exists), as
/// far as the background lookup ([`start_icon_probe`]) has found out; `false` until it answers.
#[derive(Default)]
struct PerFileIcons {
    known: HashMap<String, bool>,
    asked: HashSet<String>,
}

static PER_FILE_ICONS: LazyLock<Mutex<PerFileIcons>> = LazyLock::new(Mutex::default);
static PROBE: OnceLock<flume::Sender<String>> = OnceLock::new();

/// A file as listed: path, modified time and size (an edited file is another one).
type FileVersion = (PathBuf, Option<SystemTime>, u64);

/// Per extension: whether Windows has a thumbnail provider registered for it, as far as the
/// background lookup ([`start_handler_probe`]) has found out; `false` until it answers.
#[derive(Default)]
struct ThumbnailHandlers {
    known: HashMap<String, bool>,
    asked: HashSet<String>,
}

static THUMBNAIL_HANDLERS: LazyLock<Mutex<ThumbnailHandlers>> = LazyLock::new(Mutex::default);
static HANDLER_PROBE: OnceLock<flume::Sender<String>> = OnceLock::new();

/// Whether a thumbnail provider is registered for `ext`. The registry is read on the probe's
/// thread, never here (UI thread): until it has answered, the answer is no and the file keeps its
/// type icon.
fn has_thumbnail_handler(ext: &str) -> bool {
    let mut state = THUMBNAIL_HANDLERS.lock();
    if let Some(&known) = state.known.get(ext) {
        return known;
    }
    if let Some(probe) = HANDLER_PROBE.get()
        && state.asked.insert(ext.to_owned())
    {
        let _ = probe.send(ext.to_owned());
    }
    drop(state);
    false
}

/// Starts the thread that finds out for each extension asked about whether Windows has a
/// thumbnail provider for it (`source`; the registry is never read on the UI thread). `changed`
/// runs after an answer arrived, so views ask for the thumbnails.
pub(crate) fn start_handler_probe(
    source: impl Fn(&str) -> bool + Send + 'static,
    changed: impl Fn() + Send + 'static,
) {
    let (tx, rx) = flume::unbounded::<String>();
    if HANDLER_PROBE.set(tx).is_err() {
        return;
    }
    let spawned = std::thread::Builder::new()
        .name("thumb-handler-probe".into())
        .spawn(move || {
            while let Ok(ext) = rx.recv() {
                let has = source(&ext);
                THUMBNAIL_HANDLERS.lock().known.insert(ext, has);
                if has {
                    changed();
                }
            }
        });
    if let Err(e) = spawned {
        log::warn!("thumbnail handler probe thread: {e}");
    }
}

/// Files found to have no thumbnail (design files, and types that have a thumbnail provider
/// registered but made none for this file) this run: they get their type's icon instead, and
/// aren't read again until they change.
static NO_PREVIEW: LazyLock<Mutex<HashSet<FileVersion>>> = LazyLock::new(Mutex::default);
/// Forgotten past this many, so a long session over many folders doesn't grow it for good.
const NO_PREVIEW_MAX: usize = 4096;

fn has_no_preview(path: &Path, entry: &Entry) -> bool {
    NO_PREVIEW
        .lock()
        .contains(&(path.to_path_buf(), entry.modified, entry.size))
}

fn remember_no_preview(key: &MediaKey) {
    remember(&mut NO_PREVIEW.lock(), key);
}

fn remember(files: &mut HashSet<FileVersion>, key: &MediaKey) {
    if files.len() >= NO_PREVIEW_MAX {
        files.clear();
    }
    files.insert((key.path.clone(), key.modified, key.size));
}

/// Images and PDFs Arke couldn't make a thumbnail of this run: Windows is asked instead (#751),
/// by the loader that waits for the thumbnail host, so the others' threads don't.
static ASK_WINDOWS: LazyLock<Mutex<HashSet<FileVersion>>> = LazyLock::new(Mutex::default);

fn asks_windows(path: &Path, entry: &Entry) -> bool {
    let files = ASK_WINDOWS.lock();
    // Nearly always empty: asked for every picture in every frame, so the path isn't copied then.
    !files.is_empty() && files.contains(&(path.to_path_buf(), entry.modified, entry.size))
}

/// Side a phone's picture is kept at, whatever size it is drawn at: they are small, and another
/// icon size shouldn't ask the phone again.
const DEVICE_PX: u32 = 384;

/// Largest side a folder's custom icon is asked at: an `.ico`'s largest frame.
const FOLDER_ICON_MAX: u32 = 256;

fn icon_is_per_file(ext: &str) -> bool {
    let mut state = PER_FILE_ICONS.lock();
    if let Some(&known) = state.known.get(ext) {
        return known;
    }
    if let Some(probe) = PROBE.get()
        && state.asked.insert(ext.to_owned())
    {
        let _ = probe.send(ext.to_owned());
    }
    drop(state);
    false
}

/// Starts the thread that reads the `DefaultIcon` registered for each extension asked about
/// (`source`; the registry is never read on the UI thread). `changed` runs after answers
/// arrived, so views ask for the right icons.
pub(crate) fn start_icon_probe(
    source: impl Fn(&str) -> Option<String> + Send + 'static,
    changed: impl Fn() + Send + 'static,
) {
    let (tx, rx) = flume::unbounded::<String>();
    if PROBE.set(tx).is_err() {
        return;
    }
    let spawned = std::thread::Builder::new()
        .name("icon-probe".into())
        .spawn(move || {
            while let Ok(ext) = rx.recv() {
                let per_file = source(&ext)
                    .is_some_and(|icon| arke_core::filetype::default_icon_is_the_file(&icon));
                PER_FILE_ICONS.lock().known.insert(ext, per_file);
                changed();
            }
        });
    if let Err(e) = spawned {
        log::warn!("icon probe thread: {e}");
    }
}

impl MediaKey {
    /// Whether (and which) media this item needs, with thumbnails at the default size. With
    /// `thumbnails` false (Details view) only system icons.
    pub(crate) fn for_entry(dir: &Path, entry: &Entry, thumbnails: bool) -> Option<Self> {
        Self::sized(dir, entry, thumbnails.then_some(THUMBNAIL_SIZE))
    }

    /// Like [`Self::for_entry`], with thumbnails decoded at `thumbnail_px` (`None`: no
    /// thumbnails). `entry.name` may be a nested tree row's relative path.
    pub(crate) fn sized(dir: &Path, entry: &Entry, thumbnail_px: Option<u32>) -> Option<Self> {
        Self::at(dir.join(&*entry.name), entry, thumbnail_px)
    }

    /// Key for the file at `path` (whose listing entry is `entry`).
    pub(crate) fn at(path: PathBuf, entry: &Entry, thumbnail_px: Option<u32>) -> Option<Self> {
        if entry.is_dir_like() {
            return Self::folder_icon(path, entry, thumbnail_px);
        }
        // A design file's own thumbnail (#365), until it turns out to have none: then its type's
        // icon, below. Without thumbnails (Details) that icon at once.
        if let Some(px) = thumbnail_px
            && can_design_thumbnail(entry)
            && !has_no_preview(&path, entry)
        {
            return Some(Self {
                path,
                modified: entry.modified,
                size: entry.size,
                kind: MediaKind::Thumbnail,
                px,
            });
        }
        // A camera raw file's own preview (#333), until it turns out to carry none this can show:
        // then its type's icon, below.
        if let Some(px) = thumbnail_px
            && can_raw_thumbnail(entry)
            && !has_no_preview(&path, entry)
        {
            return Some(Self {
                path,
                modified: entry.modified,
                size: entry.size,
                kind: MediaKind::Thumbnail,
                px,
            });
        }
        // A type the theme has no icon for but Windows has a thumbnail provider for (a macro
        // document, a Visio drawing, a font): the thumbnail Windows makes in the thumbnail host,
        // until it turns out to have none for this file: then the type's icon, below.
        if let Some(px) = thumbnail_px
            && can_handler_thumbnail(entry)
            && !has_no_preview(&path, entry)
            && has_thumbnail_handler(entry.extension())
        {
            return Some(Self {
                path,
                modified: entry.modified,
                size: entry.size,
                kind: MediaKind::Video,
                px,
            });
        }
        if wants_type_icon(entry)
            && !entry.is_cloud_placeholder()
            && icon_is_per_file(entry.extension())
        {
            // The registered icon is the file's own (`%1`): ask for this file, like `.ico`. Not
            // for an online-only cloud file: reading it would download it.
            return Some(Self {
                path,
                modified: entry.modified,
                size: entry.size,
                kind: MediaKind::SystemIcon,
                px: 0,
            });
        }
        if let Some(key) = Self::type_icon(entry) {
            return Some(key);
        }
        let (kind, px) = if wants_system_icon(entry) {
            (MediaKind::SystemIcon, 0)
        } else if can_video_thumbnail(entry)
            || can_audio_thumbnail(entry)
            || maybe_transport_stream(entry)
            || can_office_thumbnail(entry)
            || can_oversized_thumbnail(entry)
            || ((can_thumbnail(entry) || can_pdf_thumbnail(entry)) && asks_windows(&path, entry))
        {
            // Made by Windows in the thumbnail host. A `.ts` file is a video only if its first
            // bytes say so, which the loader reads (D703): TypeScript keeps its icon. An Office
            // document without a thumbnail from Windows keeps its icon too.
            (MediaKind::Video, thumbnail_px?)
        } else if can_pdf_thumbnail(entry) {
            (MediaKind::Pdf, thumbnail_px?)
        } else {
            (
                MediaKind::Thumbnail,
                thumbnail_px.filter(|_| can_thumbnail(entry))?,
            )
        };
        Some(Self {
            path,
            modified: entry.modified,
            size: entry.size,
            kind,
            px,
        })
    }

    /// Key for an item whose file isn't read for a thumbnail ([`crate::explorer::Explorer`]'s
    /// `media_ok` said no): on a phone the picture the phone has of a photo or video, with
    /// `thumbnails`, until it turns out to have none; else the type's icon.
    pub(crate) fn unread(dir: &Path, entry: &Entry, thumbnails: bool) -> Option<Self> {
        if thumbnails
            && can_device_thumbnail(entry)
            && arke_core::remote::RemoteUrl::from_path(dir).is_some_and(|url| url.scheme.is_mtp())
        {
            let path = dir.join(&*entry.name);
            if !has_no_preview(&path, entry) {
                return Some(Self {
                    path,
                    modified: entry.modified,
                    size: entry.size,
                    kind: MediaKind::Device,
                    px: DEVICE_PX,
                });
            }
        }
        Self::type_icon(entry)
    }

    /// Key for a folder's custom icon: only folders Windows would read a `desktop.ini` for (the
    /// read-only or system attribute, `localized::may_have_name`), so most folders ask nothing; a
    /// folder whose `desktop.ini` names no icon keeps the theme's. With thumbnails (the icons
    /// view) it is asked at the thumbnail size, so it fills the tile as Explorer's extra large
    /// icons do; otherwise at the list icon's size ([`Self::with_icon_px`]).
    fn folder_icon(path: PathBuf, entry: &Entry, thumbnail_px: Option<u32>) -> Option<Self> {
        (crate::localized::may_have_name(entry.attributes) && !entry.is_cloud_placeholder()).then(
            || Self {
                path,
                modified: entry.modified,
                size: 0,
                kind: MediaKind::FolderIcon,
                px: thumbnail_px.map_or(0, |px| px.min(FOLDER_ICON_MAX)),
            },
        )
    }

    /// Whether the icons view shows the pictures a folder holds on its icon (#324): a plain
    /// folder, not one with a custom icon of its own ([`Self::folder_icon`]), a link (it may lead
    /// anywhere, a network share included) or an online-only cloud folder (listing it downloads).
    pub(crate) fn shows_pictures(entry: &Entry) -> bool {
        entry.kind == arke_core::EntryKind::Dir
            && !entry.is_cloud_placeholder()
            && !crate::localized::may_have_name(entry.attributes)
    }

    /// Key for the pictures on the icon of the folder `entry` in `dir`, at `px` (the tile's
    /// thumbnail size). `None` for a folder that shows none ([`Self::shows_pictures`]) or that was
    /// found to hold none. The folder's modified time is part of the key, so adding or removing
    /// a file makes a new one.
    pub(crate) fn folder_pictures(dir: &Path, entry: &Entry, px: u32) -> Option<Self> {
        if !Self::shows_pictures(entry) {
            return None;
        }
        let path = dir.join(&*entry.name);
        let pictures = !has_no_preview(&path, entry);
        pictures.then_some(Self {
            path,
            modified: entry.modified,
            size: 0,
            kind: MediaKind::FolderPictures,
            px,
        })
    }

    /// Key for the custom icon of the folder at `path`, as a favorite shows it (`px`: the
    /// physical size it is drawn at). Not knowing the folder's attributes, the loader checks them.
    pub(crate) fn favorite_icon(path: PathBuf, px: u32) -> Self {
        Self {
            path,
            modified: None,
            size: 0,
            kind: MediaKind::FolderIcon,
            px,
        }
    }

    /// Key for the icon Windows has for `entry`'s type ([`wants_type_icon`]): one per
    /// extension, shared by every file of that type. Reads no file, so also for folders where
    /// thumbnails and file icons aren't loaded (network shares).
    pub(crate) fn type_icon(entry: &Entry) -> Option<Self> {
        (wants_type_icon(entry)
            && (entry.is_cloud_placeholder() || !icon_is_per_file(entry.extension())))
        .then(|| Self {
            path: PathBuf::from(format!("{TYPE_ICON_PREFIX}{}", entry.extension())),
            modified: None,
            size: 0,
            kind: MediaKind::SystemIcon,
            px: 0,
        })
    }

    /// A system icon key that wants its icon at `px` physical pixels (see [`icon_source_px`]), so
    /// it is drawn 1:1 instead of being shrunk by the GPU. Other kinds are returned as they are.
    pub(crate) fn with_icon_px(mut self, px: u32) -> Self {
        // A folder icon asked at the thumbnail size keeps it.
        if self.kind == MediaKind::SystemIcon
            || (self.kind == MediaKind::FolderIcon && self.px == 0)
        {
            self.px = px;
        }
        self
    }

    /// The extension of a [`Self::type_icon`] key.
    fn type_icon_extension(&self) -> Option<&str> {
        self.path.to_str()?.strip_prefix(TYPE_ICON_PREFIX)
    }

    fn thumb_key(&self) -> ThumbKey {
        ThumbKey {
            path: self.path.clone(),
            modified: self.modified,
            size: self.size,
            px: self.px,
        }
    }
}

enum MediaEvent {
    Loaded(MediaKey, Option<Thumbnail>),
    /// A folder's `desktop.ini` says it is one of Windows' own folders (#915): it has no picture,
    /// and the list draws Arke's icon for that folder.
    Known(MediaKey, KnownFolder),
    /// The thumbnail host couldn't be asked: nothing is kept, so the item is asked again the next
    /// time it's wanted (by then the host may start).
    Unavailable(MediaKey),
    LocalDisk(PathBuf, bool),
}

struct GlobalMedia(Entity<MediaStore>);

impl Global for GlobalMedia {}

pub(crate) struct MediaStore {
    services: Services,
    /// Decoded images; a `None` means loading failed (not retried until the file changes).
    decoded: Decoded<MediaKey, Arc<RenderImage>>,
    /// What each view on screen wants, by view and window.
    pins: Pins<MediaKey, EntityId, WindowId>,
    thumbs: Loader<MediaKey>,
    icons: Loader<MediaKey>,
    videos: Loader<MediaKey>,
    pdfs: Loader<MediaKey>,
    folder_pictures: Loader<MediaKey>,
    devices: Loader<MediaKey>,
    /// Compressed thumbnails were decoded on the UI thread this frame (eviction is due after it).
    decoded_in_frame: bool,
    /// The loaders are told what is wanted at the end of the next frame even if it didn't change
    /// (the thumbnail host couldn't be asked, and may start now).
    resend: bool,
    local_disk: HashMap<PathBuf, bool>,
    local_pending: HashSet<PathBuf>,
    /// Folders whose `desktop.ini` says they are one of Windows' own (#915), by path, as the
    /// latest read of it found. Only folders Windows made hold such a file, six per profile, so
    /// it stays small; it goes with the decoded images ([`MediaStore::drop_decoded`]).
    known: HashMap<PathBuf, KnownFolder>,
    tx: flume::Sender<MediaEvent>,
    _task: Task<()>,
    _window_closed: Subscription,
}

/// Drive root (`C:\`); `None` for UNC or relative paths (never thumbnailed).
fn drive_root(path: &Path) -> Option<PathBuf> {
    match path.components().next()? {
        Component::Prefix(p) if matches!(p.kind(), std::path::Prefix::Disk(_)) => Some(
            PathBuf::from(format!("{}\\", p.as_os_str().to_string_lossy())),
        ),
        _ => None,
    }
}

/// Windows caches the local-disk check per drive; Linux has no drive roots, so it checks each
/// absolute directory once (the shell resolves its mount).
fn media_probe_path(path: &Path) -> Option<PathBuf> {
    drive_root(path).or_else(|| {
        #[cfg(target_os = "linux")]
        {
            path.is_absolute().then(|| path.to_path_buf())
        }
        #[cfg(not(target_os = "linux"))]
        {
            None
        }
    })
}

/// Physical side a system icon drawn `logical` pixels wide on a display scaled by `scale` is
/// extracted at: the size it covers on screen, never above [`MAX_ICON_PX`] (the largest frame
/// Windows keeps) and never below 16. At 150% a 64 px tile icon is asked for at 96 px, not at 64
/// and stretched (#748).
pub(crate) fn icon_source_px(logical: f32, scale: f32) -> u32 {
    let physical = (logical * scale.max(1.)).round().clamp(16., 256.);
    // In 16..=256 after the clamp.
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "clamped"
    )]
    let px = physical as u32;
    px.min(MAX_ICON_PX)
}

/// What a folder's `desktop.ini` makes its icon.
enum FolderLook {
    /// The icon it names (#274).
    Icon(Thumbnail),
    /// It is one of the folders Windows makes (Desktop, Downloads...), by the icon or name
    /// Windows wrote for it: drawn with Arke's own icon for that folder (#915).
    Known(KnownFolder),
}

/// The look of the folder `dir`, its icon at `px`, as its `desktop.ini` says (#274, #915);
/// `None` when it says nothing the list shows, the folder isn't one Windows reads a
/// `desktop.ini` for, or it names an icon Windows gives a folder of its own that Arke has no icon
/// for (those keep the plain folder). Reads the disk: background thread. Nothing is ever written.
fn folder_look(
    fs: &dyn arke_core::Fs,
    shell: &dyn crate::shell::Shell,
    dir: &Path,
    px: u32,
) -> Option<FolderLook> {
    if !fs
        .stat(dir)
        .is_ok_and(|e| crate::localized::may_have_name(e.attributes))
    {
        return None;
    }
    let (spec, name) = crate::localized::read_look(fs, dir)?;
    let expand = |text: &str| shell.expand_env(text);
    let windows = PathBuf::from(shell.expand_env("%SystemRoot%"));
    let Some(spec) = spec else {
        // No icon named: the name Windows gives one of its folders, if it is one.
        return name
            .and_then(|name| crate::localized::known_by_name(&name, expand, &windows))
            .map(FolderLook::Known);
    };
    let file = crate::localized::icon_file(dir, &spec.file, expand);
    if crate::localized::is_windows_default(&file, spec.index, &windows) {
        return crate::localized::known_by_icon(&file, spec.index).map(FolderLook::Known);
    }
    shell
        .icon_resource(&file, spec.index, px)
        .or_else(|| {
            // Some tools write the file as `@name.ico`.
            let bare = spec.file.strip_prefix('@')?;
            shell.icon_resource(
                &crate::localized::icon_file(dir, bare, expand),
                spec.index,
                px,
            )
        })
        .map(FolderLook::Icon)
}

/// The pictures on the icon of the folder `dir`, at `px`: one read of its listing, then the
/// thumbnails of its first pictures (those the grid made for the same size are taken from the
/// cache, the others made and kept for it), laid out by [`arke_core::folder_pictures::compose`].
/// `None` when it holds no picture. Reads the disk: background thread. Nothing is ever written
/// but the thumbnail cache.
fn folder_pictures(fs: &dyn arke_core::Fs, dir: &Path, px: u32) -> Option<Thumbnail> {
    #[cfg(test)]
    FOLDER_PICTURE_READS.lock().push(dir.to_path_buf());
    let listing = fs.read_dir(dir).ok()?;
    let mut photos = Vec::new();
    for entry in arke_core::folder_pictures::pick(listing) {
        if photos.len() == arke_core::folder_pictures::MAX_PICTURES {
            break;
        }
        let path = dir.join(&*entry.name);
        let key = ThumbKey {
            path: path.clone(),
            modified: entry.modified,
            size: entry.size,
            px,
        };
        let photo = thumb_cache().load(&key, || {
            fs.read(&path, MAX_THUMBNAIL_SOURCE)
                .ok()
                .and_then(|bytes| decode_thumbnail(&bytes, px.max(1)).ok())
        });
        photos.extend(photo);
    }
    arke_core::folder_pictures::compose(&photos, px)
}

/// Side to ask Windows for a system icon of a key with `px` (0: the fixed size).
const fn icon_request_px(px: u32) -> u32 {
    if px == 0 {
        SYSTEM_ICON_SIZE
    } else if px > MAX_ICON_PX {
        MAX_ICON_PX
    } else {
        px
    }
}

/// Brings an icon bigger than `px` down to `px` on its longest side by averaging the pixels each
/// new pixel covers (so a line one new pixel wide stays fully opaque), working
/// on premultiplied colour so transparent pixels don't darken the edge. `px` 0 or an icon not
/// bigger than `px` is returned as it is (never enlarged). `None` for a malformed bitmap.
pub(crate) fn fit_icon(icon: Thumbnail, px: u32) -> Option<Thumbnail> {
    let longest = icon.width.max(icon.height);
    if px == 0 || longest <= px {
        return Some(icon);
    }
    if icon.width == 0
        || icon.height == 0
        || icon.rgba.len() != icon.width as usize * icon.height as usize * 4
    {
        return None;
    }
    let width = (icon.width * px / longest).max(1);
    let height = (icon.height * px / longest).max(1);
    let mut rgba = icon.rgba;
    for p in rgba.as_chunks_mut::<4>().0 {
        let a = u16::from(p[3]);
        for c in &mut p[..3] {
            *c = ((u16::from(*c) * a + 127) / 255) as u8;
        }
    }
    let mut rgba = box_shrink(&rgba, (icon.width, icon.height), (width, height));
    for p in rgba.as_chunks_mut::<4>().0 {
        let a = u32::from(p[3]);
        if a != 0 && a != 255 {
            for c in &mut p[..3] {
                *c = ((u32::from(*c) * 255 + a / 2) / a).min(255) as u8;
            }
        }
    }
    Some(Thumbnail {
        width,
        height,
        rgba,
    })
}

/// Area average of premultiplied RGBA `src` (`from` pixels) down to `to` pixels: each output pixel
/// is the mean of the source area it covers, partial source pixels weighted by their overlap.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "pixel arithmetic on bounded sizes"
)]
fn box_shrink(src: &[u8], from: (u32, u32), to: (u32, u32)) -> Vec<u8> {
    let (sw, sh) = (from.0 as usize, from.1 as usize);
    let (dw, dh) = (to.0 as usize, to.1 as usize);
    let (xs, ys) = (sw as f32 / dw as f32, sh as f32 / dh as f32);
    // Source pixels a span covers, with their overlap.
    let span = |start: f32, len: f32, max: usize| {
        let end = start + len;
        (start.floor() as usize..(end.ceil() as usize).min(max)).map(move |i| {
            let w = (end.min(i as f32 + 1.) - start.max(i as f32)).max(0.);
            (i, w)
        })
    };
    let mut out = vec![0u8; dw * dh * 4];
    for dy in 0..dh {
        for dx in 0..dw {
            let (mut sum, mut total) = ([0f32; 4], 0f32);
            for (y, wy) in span(dy as f32 * ys, ys, sh) {
                for (x, wx) in span(dx as f32 * xs, xs, sw) {
                    let w = wx * wy;
                    let p = &src[(y * sw + x) * 4..(y * sw + x) * 4 + 4];
                    for (s, &c) in sum.iter_mut().zip(p) {
                        *s += f32::from(c) * w;
                    }
                    total += w;
                }
            }
            let o = &mut out[(dy * dw + dx) * 4..(dy * dw + dx) * 4 + 4];
            for (o, s) in o.iter_mut().zip(sum) {
                *o = (s / total.max(f32::EPSILON) + 0.5).min(255.) as u8;
            }
        }
    }
    out
}

pub(crate) fn to_render_image(t: Thumbnail) -> Option<Arc<RenderImage>> {
    let mut bgra = t.rgba;
    for p in bgra.as_chunks_mut::<4>().0 {
        p.swap(0, 2);
    }
    let buffer = image::RgbaImage::from_raw(t.width, t.height, bgra)?;
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(buffer)])))
}

/// Pixels with less alpha than this are ignored when judging an icon (rounding noise).
const FAINT_ALPHA: u8 = 16;
/// Brightest channel a "dark" glyph pixel may have.
const DARK_MAX: u8 = 96;
/// Widest spread between a pixel's channels for it to count as gray.
const GRAY_SPREAD: u8 = 24;

/// Whether BGRA `pixels` are a monochrome dark glyph: every visible pixel is a dark, near-gray
/// color. Windows hands out these for the light theme, and they vanish on a dark menu.
pub(crate) fn is_dark_mono(pixels: &[u8]) -> bool {
    let mut seen = false;
    for p in pixels.as_chunks::<4>().0 {
        if p[3] < FAINT_ALPHA {
            continue;
        }
        let hi = p[0].max(p[1]).max(p[2]);
        let lo = p[0].min(p[1]).min(p[2]);
        if hi > DARK_MAX || hi - lo > GRAY_SPREAD {
            return false;
        }
        seen = true;
    }
    seen
}

/// A Windows menu icon, with a copy drawn in the dark theme's text color when the icon is a dark
/// monochrome glyph. Made once, where the icon is decoded, not per frame.
#[derive(Clone)]
pub(crate) struct MenuIcon {
    image: Arc<RenderImage>,
    light_on_dark: Option<Arc<RenderImage>>,
}

impl MenuIcon {
    pub(crate) fn new(image: Arc<RenderImage>) -> Self {
        let light_on_dark = recolored(&image);
        Self {
            image,
            light_on_dark,
        }
    }

    /// The image to draw in the current theme.
    pub(crate) fn shown(&self) -> Arc<RenderImage> {
        match &self.light_on_dark {
            Some(twin) if crate::theme::is_dark() => Arc::clone(twin),
            _ => Arc::clone(&self.image),
        }
    }

    /// The icon as Windows gave it.
    pub(crate) const fn original(&self) -> &Arc<RenderImage> {
        &self.image
    }
}

/// `image` redrawn in the dark theme's text color, keeping each pixel's alpha, if it is a dark
/// monochrome glyph.
fn recolored(image: &RenderImage) -> Option<Arc<RenderImage>> {
    let size = image.size(0);
    let (w, h) = (
        u32::try_from(size.width.0).ok()?,
        u32::try_from(size.height.0).ok()?,
    );
    let bytes = image.as_bytes(0).filter(|b| is_dark_mono(b))?;
    let ink = crate::theme::dark_text();
    let [b, g, r] = [ink.b, ink.g, ink.r].map(|c| (c.clamp(0., 1.) * 255.).round() as u8);
    let mut pixels = bytes.to_vec();
    for p in pixels.as_chunks_mut::<4>().0 {
        p[..3].copy_from_slice(&[b, g, r]);
    }
    let buffer = image::RgbaImage::from_raw(w, h, pixels)?;
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(buffer)])))
}

impl MediaStore {
    /// The global media cache, if a view has made it already (a page that has no services of its
    /// own, such as the Recycle Bin's, takes what is there).
    pub(crate) fn existing(cx: &App) -> Option<Entity<Self>> {
        cx.try_global::<GlobalMedia>().map(|g| g.0.clone())
    }

    /// Get the global media cache, creating it on first use.
    pub(crate) fn global(services: &Services, cx: &mut App) -> Entity<Self> {
        if let Some(g) = cx.try_global::<GlobalMedia>() {
            return g.0.clone();
        }
        let services = services.clone();
        let store = cx.new(|cx| Self::new(services, cx));
        cx.set_global(GlobalMedia(store.clone()));
        store
    }

    #[expect(clippy::too_many_lines, reason = "one short loader per kind of media")]
    fn new(services: Services, cx: &mut Context<Self>) -> Self {
        let (tx, rx) = flume::unbounded::<MediaEvent>();
        let thumbs = {
            let fs = Arc::clone(&services.fs);
            let tx = tx.clone();
            Loader::new("thumbnail", 3, move |key: &MediaKey| {
                #[cfg(test)]
                THUMBNAIL_LOADS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let ext = key
                    .path
                    .extension()
                    .and_then(|ext| ext.to_str())
                    .map_or_else(String::new, str::to_ascii_lowercase);
                let design = design_file(&ext);
                let raw = arke_core::raw::is_raw_extension(&ext);
                let thumb = thumb_cache().load(&key.thumb_key(), || match design {
                    // Only the part that holds the picture is read, however big the file is.
                    Some(design) => arke_core::thumbs::design_thumbnail(
                        fs.as_ref(),
                        &key.path,
                        design,
                        key.px.max(1),
                    ),
                    // A camera raw file: the preview it carries (#333), the same way.
                    None if raw => {
                        arke_core::thumbs::raw_thumbnail(fs.as_ref(), &key.path, key.px.max(1))
                    }
                    None => {
                        let bytes = fs.read(&key.path, MAX_THUMBNAIL_SOURCE).ok()?;
                        let thumb = decode_thumbnail(&bytes, key.px.max(1)).ok();
                        if thumb.is_none() {
                            // Too big to decode here (#824), or a kind of file the decoder doesn't
                            // know (#751): asked of Windows from now on.
                            remember(&mut ASK_WINDOWS.lock(), key);
                        }
                        thumb
                    }
                });
                if (design.is_some() || raw) && thumb.is_none() {
                    remember_no_preview(key);
                }
                let _ = tx.send(MediaEvent::Loaded(key.clone(), thumb));
            })
        };
        let icons = {
            let shell = Arc::clone(&services.shell);
            let fs = Arc::clone(&services.fs);
            let tx = tx.clone();
            Loader::new("system-icon", 1, move |key: &MediaKey| {
                // Asked at the size it is drawn at (Windows then returns its hand-made small
                // frame), and brought down to exactly that: drawn from a bigger bitmap the GPU
                // samples every few source pixels and drops one-pixel lines.
                let icon = if key.kind == MediaKind::FolderIcon {
                    let px = if key.px == 0 {
                        SYSTEM_ICON_SIZE
                    } else {
                        key.px
                    };
                    match folder_look(fs.as_ref(), shell.as_ref(), &key.path, px) {
                        Some(FolderLook::Known(kind)) => {
                            let _ = tx.send(MediaEvent::Known(key.clone(), kind));
                            return;
                        }
                        Some(FolderLook::Icon(icon)) => Some(icon),
                        None => None,
                    }
                } else {
                    match key.type_icon_extension() {
                        Some(ext) => shell.type_icon(ext, key.px),
                        None => shell.file_icon(&key.path, icon_request_px(key.px)),
                    }
                }
                .and_then(|icon| fit_icon(icon, key.px));
                let _ = tx.send(MediaEvent::Loaded(key.clone(), icon));
            })
        };
        let videos = {
            let shell = Arc::clone(&services.shell);
            let fs = Arc::clone(&services.fs);
            let tx = tx.clone();
            // Videos Windows had no thumbnail for: not asked again this run (each try can take
            // seconds, and a broken file stays broken). A changed file has a new key. Not when the
            // host couldn't be asked at all: that's not the file's doing.
            let failed: Arc<parking_lot::Mutex<HashSet<ThumbKey>>> = Arc::default();
            // One at a time: the host makes them one by one anyway.
            Loader::new("video-thumbnail", 1, move |key: &MediaKey| {
                let thumb_key = key.thumb_key();
                let thumb = if failed.lock().contains(&thumb_key) {
                    None
                } else if is_ts_path(&key.path)
                    && !is_ts_stream(fs.as_ref(), &key.path, key.modified, key.size)
                {
                    // TypeScript, not a recording: Windows isn't asked.
                    failed.lock().insert(thumb_key);
                    None
                } else {
                    let mut unavailable = false;
                    let made = thumb_cache().load(&thumb_key, || {
                        shell
                            .video_thumbnail(&key.path, key.px.max(1))
                            .unwrap_or_else(|_| {
                                unavailable = true;
                                None
                            })
                    });
                    if unavailable {
                        let _ = tx.send(MediaEvent::Unavailable(key.clone()));
                        return;
                    }
                    if made.is_none() {
                        failed.lock().insert(thumb_key);
                        // A type with a registered provider that made none for this file goes
                        // back to its type icon.
                        remember_no_preview(key);
                    }
                    made
                };
                let _ = tx.send(MediaEvent::Loaded(key.clone(), thumb));
            })
        };
        let pdfs = {
            let shell = Arc::clone(&services.shell);
            let tx = tx.clone();
            // Rendered in the thumbnail host, like videos: a damaged file can stall or crash the
            // renderer, and the host is ended after a timeout. A failed or unsupported file
            // (encrypted, damaged) stays a type icon: the store remembers the `None`. A host that
            // can't be asked at all says nothing about the file, so nothing is remembered.
            Loader::new("pdf-thumbnail", 2, move |key: &MediaKey| {
                let mut unavailable = false;
                let thumb = thumb_cache().load(&key.thumb_key(), || {
                    shell
                        .pdf_thumbnail(&key.path, key.px.max(1))
                        .unwrap_or_else(|_| {
                            unavailable = true;
                            None
                        })
                });
                if unavailable {
                    let _ = tx.send(MediaEvent::Unavailable(key.clone()));
                    return;
                }
                if thumb.is_none() {
                    // The renderer can't open it; a PDF program's thumbnail provider may (#751).
                    remember(&mut ASK_WINDOWS.lock(), key);
                }
                let _ = tx.send(MediaEvent::Loaded(key.clone(), thumb));
            })
        };
        let devices = {
            let shell = Arc::clone(&services.shell);
            let tx = tx.clone();
            // One at a time, as a phone answers; what scrolled away is forgotten, so opening
            // another folder waits for one picture at most.
            Loader::new("device-thumbnail", 1, move |key: &MediaKey| {
                let thumb = thumb_cache().load(&key.thumb_key(), || {
                    let picture = shell
                        .device_thumbnail(&key.path)
                        .inspect_err(|e| log::info!("no picture from the device: {e}"))
                        .ok()?;
                    let thumb = picture.and_then(|bytes| decode_thumbnail(&bytes, key.px).ok());
                    if thumb.is_none() {
                        remember_no_preview(key);
                    }
                    thumb
                });
                let _ = tx.send(MediaEvent::Loaded(key.clone(), thumb));
            })
        };
        let folder_pictures = {
            let fs = Arc::clone(&services.fs);
            let tx = tx.clone();
            // Two at a time, and only the folders on screen and a page around them: the queue
            // forgets the rest when a view scrolls on, so a folder of thousands of subfolders is
            // never read all at once. One that holds no picture is remembered (until it changes)
            // and keeps the plain folder icon, which is what it shows until then.
            Loader::new("folder-pictures", 2, move |key: &MediaKey| {
                let thumb = thumb_cache().load(&key.thumb_key(), || {
                    folder_pictures(fs.as_ref(), &key.path, key.px)
                });
                if thumb.is_none() {
                    remember_no_preview(key);
                }
                let _ = tx.send(MediaEvent::Loaded(key.clone(), thumb));
            })
        };
        thumb_cache().count_in_background();
        let task = cx.spawn(async move |this, cx| {
            while let Ok(event) = rx.recv_async().await {
                if this.update(cx, |this, cx| this.handle(event, cx)).is_err() {
                    break;
                }
            }
        });
        // A closed window's views pin nothing anymore.
        let this = cx.weak_entity();
        let window_closed = cx.on_window_closed(move |cx, window| {
            let _ = this.update(cx, |this, cx| {
                if this.pins.forget_window(window) {
                    this.apply_wanted();
                    this.evict(cx);
                }
            });
        });
        Self {
            services,
            decoded: Decoded::new(CACHE_BUDGET),
            pins: Pins::default(),
            thumbs,
            icons,
            videos,
            pdfs,
            folder_pictures,
            devices,
            decoded_in_frame: false,
            resend: false,
            local_disk: HashMap::new(),
            local_pending: HashSet::new(),
            known: HashMap::new(),
            tx,
            _task: task,
            _window_closed: window_closed,
        }
    }

    fn handle(&mut self, event: MediaEvent, cx: &mut Context<Self>) {
        match event {
            MediaEvent::Loaded(key, thumb) => {
                // Tell the queue the result was taken (it's redone only if evicted and requested
                // again).
                match key.kind {
                    MediaKind::Thumbnail => self.thumbs.acknowledge(&key),
                    MediaKind::SystemIcon | MediaKind::FolderIcon => self.icons.acknowledge(&key),
                    MediaKind::Video => self.videos.acknowledge(&key),
                    MediaKind::Pdf => self.pdfs.acknowledge(&key),
                    MediaKind::FolderPictures => self.folder_pictures.acknowledge(&key),
                    MediaKind::Device => self.devices.acknowledge(&key),
                }
                if key.kind == MediaKind::FolderIcon {
                    // Its desktop.ini was read again and says otherwise now.
                    self.known.remove(&key.path);
                }
                self.insert(key, thumb);
                self.evict(cx);
            }
            MediaEvent::Known(key, kind) => {
                self.icons.acknowledge(&key);
                self.known.insert(key.path.clone(), kind);
                // No picture: not asked again until evicted, like a folder with no custom icon.
                self.insert(key, None);
                self.evict(cx);
            }
            MediaEvent::Unavailable(key) => {
                match key.kind {
                    MediaKind::Pdf => self.pdfs.acknowledge(&key),
                    _ => self.videos.acknowledge(&key),
                }
                // Asked again when the next frame ends.
                self.resend = true;
            }
            MediaEvent::LocalDisk(root, local) => {
                self.local_pending.remove(&root);
                self.local_disk.insert(root, local);
            }
        }
        cx.notify();
    }

    fn insert(&mut self, key: MediaKey, thumb: Option<Thumbnail>) {
        let image = thumb.and_then(to_render_image);
        let pixels = image.as_deref().map_or(0, image_bytes);
        // A copy made while one was already here (decoded in the frame while the loader made it
        // too) was never drawn: dropping it is enough.
        drop(self.decoded.insert(key, image, pixels));
    }

    /// Frees the least recently used decoded images over the budget, except the ones a view wants
    /// and the other-size pictures standing in for those still loading.
    fn evict(&mut self, cx: &mut App) {
        if !self.decoded.over_budget() {
            return;
        }
        let stand_ins: HashSet<MediaKey> = self
            .pins
            .pinned()
            .filter(|key| !self.decoded.contains(key))
            .filter_map(|key| self.stand_in(key))
            .collect();
        let pins = &self.pins;
        for image in self
            .decoded
            .evict(|key| pins.is_pinned(key) || stand_ins.contains(key))
        {
            // Remove from every window's GPU atlas; dropping the reference alone leaves the
            // texture in video memory.
            drop_image_later(image, cx);
        }
    }

    /// Loaded thumbnails and icons (for the benchmark report).
    pub(crate) fn loaded_count(&self) -> usize {
        self.decoded.image_count()
    }

    /// Loaded entries (tests).
    #[cfg(test)]
    pub(crate) fn loaded(&self) -> Vec<(PathBuf, MediaKind)> {
        let mut v: Vec<_> = self
            .decoded
            .iter()
            .filter(|(_, img)| img.is_some())
            .map(|(k, _)| (k.path.clone(), k.kind))
            .collect();
        v.sort_by(|a, b| a.0.cmp(&b.0));
        v
    }

    /// Frees every decoded image and forgets what was wanted, like scrolling far away and back.
    /// Used when the last window closes, and by tests.
    pub(crate) fn drop_decoded(&mut self, cx: &mut App) {
        for image in self.decoded.drain() {
            drop_image_later(image, cx);
        }
        self.known.clear();
        self.pins.clear();
        self.decoded_in_frame = false;
    }

    /// Decoded bytes held (tests).
    #[cfg(test)]
    pub(crate) const fn decoded_bytes(&self) -> usize {
        self.decoded.bytes()
    }

    /// With no window open: frees decoded images and the in-memory compressed thumbnails. The
    /// disk cache stays, so the next window gets its thumbnails back without decoding again.
    pub(crate) fn release_all(cx: &mut App) {
        if let Some(store) = cx.try_global::<GlobalMedia>().map(|g| g.0.clone()) {
            store.update(cx, |store, cx| store.drop_decoded(cx));
        }
        thumb_cache().release_memory();
    }

    /// Which of Windows' own folders the folder at `path` is, as its `desktop.ini` says (#915),
    /// once its custom icon was looked for ([`MediaKind::FolderIcon`]).
    pub(crate) fn known_folder(&self, path: &Path) -> Option<KnownFolder> {
        self.known.get(path).copied()
    }

    /// Whether any folder was found to be one of Windows' own by its `desktop.ini`: until then
    /// rows don't look ([`Self::known_folder`]).
    pub(crate) fn knows_folders(&self) -> bool {
        !self.known.is_empty()
    }

    /// Loaded image (`None` if failed or not loaded yet).
    pub(crate) fn get(&self, key: &MediaKey) -> Option<Arc<RenderImage>> {
        self.decoded.image(key).cloned()
    }

    /// Like [`Self::get`], but while a thumbnail isn't loaded at this size yet, the same file's
    /// thumbnail at the closest other size (after an icon size change the grid keeps its pictures
    /// instead of blinking to type icons).
    pub(crate) fn get_or_nearby(&self, key: &MediaKey) -> Option<Arc<RenderImage>> {
        if self.decoded.contains(key) {
            return self.get(key);
        }
        self.stand_in(key).and_then(|other| self.get(&other))
    }

    /// For a picture not loaded at its own size: the key of the same file's picture at the closest
    /// other size that is loaded.
    fn stand_in(&self, key: &MediaKey) -> Option<MediaKey> {
        if !key.kind.is_picture() {
            return None;
        }
        let mut others: Vec<u32> = SOURCE_SIZES.into_iter().filter(|&s| s != key.px).collect();
        others.sort_by_key(|&s| s.abs_diff(key.px));
        let mut probe = key.clone();
        others.into_iter().find_map(|px| {
            probe.px = px;
            self.decoded.image(&probe).is_some().then(|| probe.clone())
        })
    }

    /// Whether this folder can get thumbnails and system icons. The first time a drive or path is
    /// seen this returns false, and a redraw follows once the background check finishes (disks are
    /// never probed on the UI thread).
    pub(crate) fn media_allowed(&mut self, dir: &Path) -> bool {
        let Some(root) = media_probe_path(dir) else {
            return false;
        };
        if let Some(&local) = self.local_disk.get(&root) {
            return local;
        }
        if self.local_pending.insert(root.clone()) {
            let shell = Arc::clone(&self.services.shell);
            let tx = self.tx.clone();
            let spawned = std::thread::Builder::new()
                .name("local-disk".into())
                .spawn(move || {
                    let local = shell.is_local_disk(&root);
                    let _ = tx.send(MediaEvent::LocalDisk(root, local));
                });
            if let Err(err) = spawned {
                log::error!("cannot spawn thread: {err}");
            }
        }
        false
    }

    /// Already probed and known to be a network location (thumbnails there load only with "Show
    /// thumbnails on network locations" on). Still-probing locations count as not remote (redraws
    /// when done).
    pub(crate) fn known_remote(&mut self, dir: &Path) -> bool {
        match media_probe_path(dir) {
            // Drive letter: probed and not local (mapped network drive)
            Some(root) => self.local_disk.get(&root) == Some(&false),
            // \\server\share is always remote
            None => matches!(
                dir.components().next(),
                Some(Component::Prefix(p))
                    if matches!(p.kind(), std::path::Prefix::UNC(..) | std::path::Prefix::VerbatimUNC(..))
            ),
        }
    }

    /// `view` (an explorer pane) starts drawing in `window`. What it asks for until the frame ends
    /// replaces what it wanted before, so asking for nothing lets its pictures go; views of this
    /// window that don't draw now (a tab switched away) stop holding theirs.
    pub(crate) fn drawing(&mut self, window: WindowId, view: EntityId, cx: &mut Context<Self>) {
        self.open_frame(cx);
        self.pins.drawing(window, view);
    }

    /// Items `view`'s main list needs now (in priority order); it may ask several times per frame
    /// (one list per group). Already cached ones are skipped; ones with a compressed copy in memory
    /// are decoded right away while that stays within a few milliseconds, so scrolling back shows
    /// them in the same frame.
    pub(crate) fn want(&mut self, view: EntityId, keys: Vec<MediaKey>, cx: &mut Context<Self>) {
        self.open_frame(cx);
        let start = Instant::now();
        for key in &keys {
            if start.elapsed() > SYNC_DECODE {
                break;
            }
            if !key.kind.is_picture() || self.decoded.contains(key) {
                continue;
            }
            if let Some(thumb) = thumb_cache()
                .in_memory(&key.thumb_key())
                .and_then(|bytes| arke_core::thumb_cache::decode(&bytes))
            {
                self.insert(key.clone(), Some(thumb));
                self.decoded_in_frame = true;
            }
        }
        self.pins.want(view, false, keys);
    }

    /// Items for `view`'s side column: queued after every main list and never cancel them.
    pub(crate) fn want_side(
        &mut self,
        view: EntityId,
        keys: Vec<MediaKey>,
        cx: &mut Context<Self>,
    ) {
        self.open_frame(cx);
        self.pins.want(view, true, keys);
    }

    /// Ends the frame once the update under way is done. Not now: this runs while a window draws,
    /// and `drop_image` skips the window being updated, so its GPU atlas would keep every freed
    /// thumbnail.
    fn open_frame(&mut self, cx: &mut Context<Self>) {
        if self.pins.frame_open() {
            return;
        }
        let this = cx.entity();
        cx.defer(move |cx| this.update(cx, Self::end_frame));
    }

    /// What the views asked for this frame takes effect: the loaders hear of it (only if it
    /// changed) and what no view holds anymore may be evicted.
    fn end_frame(&mut self, cx: &mut Context<Self>) {
        let changed = self.pins.end_frame();
        let resend = std::mem::take(&mut self.resend);
        let decoded = std::mem::take(&mut self.decoded_in_frame);
        if changed || resend {
            self.apply_wanted();
        }
        if changed || decoded {
            self.evict(cx);
        }
    }

    fn apply_wanted(&mut self) {
        let keys = self.pins.wanted();
        let (mut thumbs, mut icons, mut videos) = (Vec::new(), Vec::new(), Vec::new());
        let (mut pdfs, mut folders, mut devices) = (Vec::new(), Vec::new(), Vec::new());
        for key in &keys {
            if self.decoded.contains(key) {
                continue;
            }
            match key.kind {
                MediaKind::Thumbnail => thumbs.push(key.clone()),
                MediaKind::SystemIcon | MediaKind::FolderIcon => icons.push(key.clone()),
                MediaKind::Video => videos.push(key.clone()),
                MediaKind::Pdf => pdfs.push(key.clone()),
                MediaKind::FolderPictures => folders.push(key.clone()),
                MediaKind::Device => devices.push(key.clone()),
            }
        }
        self.thumbs.set_wanted(thumbs);
        self.icons.set_wanted(icons);
        self.videos.set_wanted(videos);
        self.pdfs.set_wanted(pdfs);
        self.folder_pictures.set_wanted(folders);
        self.devices.set_wanted(devices);
        // Wanted ones become the most recently used, the first (on screen) last: once no view
        // holds them, they are the last to go.
        for key in keys.iter().rev() {
            self.decoded.touch(key);
        }
    }
}

/// Whether `path` ends in `.ts` (any case): a video only if its content says so.
fn is_ts_path(path: &Path) -> bool {
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("ts"))
}

/// Whether the `.ts` file at `path` (as listed: `modified`, `size`) is a recording, read and
/// remembered by [`sniffed_kind`] so the preview and Quick Look know it too. Background thread.
fn is_ts_stream(
    fs: &dyn arke_core::Fs,
    path: &Path,
    modified: Option<SystemTime>,
    size: u64,
) -> bool {
    let name = path
        .file_name()
        .map_or_default(|n| n.to_string_lossy().into_owned());
    let entry = Entry::new(name, arke_core::EntryKind::File, size, modified, 0);
    sniffed_kind(fs, path, &entry) == FileKind::Video
}

fn image_bytes(image: &RenderImage) -> usize {
    let size = image.size(0);
    (size.width.0 as usize) * (size.height.0 as usize) * 4
}

/// Frees `image` from every window's GPU atlas once the update under way is done. GPUI leaves out
/// the window it is updating, and nearly everything runs inside one (rendering, key and mouse
/// handlers), so dropping it right away kept that window's copy in video memory: the preview pane
/// kept every picture it had shown, about 7 MB each.
pub(crate) fn drop_image_later(image: Arc<RenderImage>, cx: &mut App) {
    cx.defer(move |cx| cx.drop_image(image, None));
}

#[cfg(test)]
mod dark_mono_tests {
    use super::{MenuIcon, is_dark_mono};
    use gpui::RenderImage;
    use std::sync::Arc;

    /// BGRA pixels from (b, g, r, a) tuples.
    fn px(list: &[[u8; 4]]) -> Vec<u8> {
        list.concat()
    }

    #[test]
    fn dark_gray_glyph_is_mono() {
        assert!(is_dark_mono(&px(&[
            [20, 20, 20, 255],
            [30, 30, 30, 255],
            [0, 0, 0, 0]
        ])));
    }

    #[test]
    fn colored_icon_is_not_mono() {
        assert!(!is_dark_mono(&px(&[
            [200, 120, 30, 255],
            [20, 20, 20, 255]
        ])));
        assert!(!is_dark_mono(&px(&[[30, 30, 90, 255]])));
    }

    #[test]
    fn gray_antialiased_edges_stay_mono() {
        assert!(is_dark_mono(&px(&[
            [10, 10, 10, 255],
            [60, 60, 60, 128],
            [90, 90, 90, 40],
            [0, 0, 0, 0],
        ])));
    }

    #[test]
    fn empty_or_transparent_is_not_mono() {
        assert!(!is_dark_mono(&[]));
        assert!(!is_dark_mono(&px(&[[0, 0, 0, 0], [5, 5, 5, 0]])));
    }

    #[test]
    fn light_gray_glyph_is_not_mono() {
        assert!(!is_dark_mono(&px(&[[220, 220, 220, 255]])));
    }

    #[test]
    fn twin_keeps_alpha_and_changes_color() {
        let buffer =
            image::RgbaImage::from_raw(2, 1, px(&[[10, 10, 10, 255], [0, 0, 0, 0]])).unwrap();
        let image = Arc::new(RenderImage::new(vec![image::Frame::new(buffer)]));
        let icon = MenuIcon::new(image);
        let twin = icon.light_on_dark.as_ref().expect("dark glyph gets a twin");
        let bytes = twin.as_bytes(0).unwrap();
        assert_eq!([bytes[3], bytes[7]], [255, 0]);
        assert!(bytes[0] > 100);
        // The original is untouched.
        assert_eq!(icon.original().as_bytes(0).unwrap()[0], 10);
    }
}

#[cfg(test)]
mod icon_fit_tests {
    use super::{MediaKey, MediaKind, fit_icon, icon_request_px, icon_source_px};
    use arke_core::thumbs::Thumbnail;
    use std::path::PathBuf;

    /// `side` x `side`, opaque `ink` in the first `stripe` columns, transparent elsewhere.
    fn left_stripe(side: u32, stripe: u32, ink: [u8; 4]) -> Thumbnail {
        let mut rgba = Vec::new();
        for _ in 0..side {
            for x in 0..side {
                rgba.extend_from_slice(if x < stripe { &ink } else { &[0, 0, 0, 0] });
            }
        }
        Thumbnail {
            width: side,
            height: side,
            rgba,
        }
    }

    #[test]
    fn an_icon_at_its_size_is_untouched() {
        let icon = left_stripe(16, 1, [10, 120, 10, 255]);
        assert_eq!(fit_icon(icon.clone(), 16), Some(icon.clone()));
        assert_eq!(fit_icon(icon.clone(), 0), Some(icon.clone()));
        // Never enlarged.
        assert_eq!(fit_icon(icon.clone(), 64), Some(icon));
    }

    #[test]
    fn an_opaque_left_column_survives_the_shrink() {
        // Content touching the left edge: a stripe 4 px wide in 64 is one column in 16.
        let small = fit_icon(left_stripe(64, 4, [10, 120, 10, 255]), 16).unwrap();
        assert_eq!((small.width, small.height), (16, 16));
        for y in 0..16usize {
            let p = &small.rgba[y * 16 * 4..y * 16 * 4 + 4];
            assert!(p[3] >= 250, "row {y} left column faded: {p:?}");
            assert!(p[0].abs_diff(10) <= 12 && p[1].abs_diff(120) <= 12, "{p:?}");
        }
        // The right half stays empty.
        assert_eq!(small.rgba[15 * 4 + 3], 0);
    }

    #[test]
    fn transparent_pixels_do_not_darken_the_edge() {
        // White on the left half, transparent black on the right.
        let icon = left_stripe(64, 32, [255, 255, 255, 255]);
        let small = fit_icon(icon, 16).unwrap();
        for p in small.rgba.as_chunks::<4>().0 {
            if p[3] >= 128 {
                assert!(p[..3].iter().all(|&c| c >= 240), "dark fringe: {p:?}");
            }
        }
    }

    #[test]
    fn the_longest_side_is_fitted_and_the_ratio_kept() {
        let wide = Thumbnail {
            width: 64,
            height: 32,
            rgba: vec![255; 64 * 32 * 4],
        };
        let small = fit_icon(wide, 16).unwrap();
        assert_eq!((small.width, small.height), (16, 8));
        let broken = Thumbnail {
            width: 64,
            height: 64,
            rgba: vec![0; 10],
        };
        assert!(fit_icon(broken, 16).is_none());
    }

    #[test]
    fn icons_are_asked_at_the_physical_size_they_are_drawn() {
        assert_eq!(icon_source_px(16., 1.), 16);
        assert_eq!(icon_source_px(16., 1.25), 20);
        assert_eq!(icon_source_px(16., 1.5), 24);
        assert_eq!(icon_source_px(16., 2.), 32);
        // Tile icons are asked at their drawn size too, scale included (#748).
        assert_eq!(icon_source_px(48., 2.), 96);
        assert_eq!(icon_source_px(64., 1.5), 96);
        assert_eq!(icon_source_px(128., 1.), 128);
        assert_eq!(icon_source_px(160., 1.5), 240);
        // The largest frame is the limit; a scale below 1 doesn't shrink it.
        assert_eq!(icon_source_px(160., 2.), 256);
        assert_eq!(icon_source_px(16., 0.5), 16);
        assert_eq!(icon_request_px(0), 64);
        assert_eq!(icon_request_px(20), 20);
        assert_eq!(icon_request_px(96), 96);
        assert_eq!(icon_request_px(300), 256);
    }

    #[test]
    fn only_system_icon_keys_take_a_size() {
        let key = |kind| MediaKey {
            path: PathBuf::from(r"C:\a.exe"),
            modified: None,
            size: 1,
            kind,
            px: 0,
        };
        assert_eq!(key(MediaKind::SystemIcon).with_icon_px(20).px, 20);
        assert_eq!(key(MediaKind::Thumbnail).with_icon_px(20).px, 0);
        assert_ne!(
            key(MediaKind::SystemIcon).with_icon_px(16),
            key(MediaKind::SystemIcon).with_icon_px(20),
            "each size is its own picture"
        );
    }
}

#[cfg(test)]
mod folder_picture_tests {
    use super::{MediaKey, MediaKind, remember_no_preview};
    use arke_core::{Entry, EntryKind};
    use std::path::{Path, PathBuf};
    use std::time::{Duration, SystemTime};

    fn folder(kind: EntryKind, attributes: u32, secs: u64) -> Entry {
        let modified = SystemTime::UNIX_EPOCH + Duration::from_secs(secs);
        Entry::new("Trip", kind, 0, Some(modified), attributes)
    }

    #[test]
    fn only_plain_local_folders_get_their_pictures() {
        let dir = Path::new(r"C:\album");
        let key = |entry: &Entry| MediaKey::folder_pictures(dir, entry, 192);
        let plain = key(&folder(EntryKind::Dir, 0x10, 1)).expect("a plain folder");
        assert_eq!(plain.kind, MediaKind::FolderPictures);
        assert_eq!(plain.path, PathBuf::from(r"C:\album\Trip"));
        assert_eq!(plain.px, 192);
        // A custom icon of its own (read-only or system: Windows reads its desktop.ini).
        assert!(key(&folder(EntryKind::Dir, 0x11, 1)).is_none());
        assert!(key(&folder(EntryKind::Dir, 0x14, 1)).is_none());
        // Online-only cloud folder: listing it downloads.
        assert!(key(&folder(EntryKind::Dir, 0x40_0010, 1)).is_none());
        // A link may lead to a network share.
        assert!(key(&folder(EntryKind::Link { is_dir: true }, 0x400, 1)).is_none());
        assert!(key(&folder(EntryKind::File, 0, 1)).is_none());
    }

    #[test]
    fn a_changed_folder_is_asked_again_and_an_empty_one_is_remembered_until_then() {
        let dir = Path::new(r"C:\album-key");
        let at = |secs, px| MediaKey::folder_pictures(dir, &folder(EntryKind::Dir, 0x10, secs), px);
        let before = at(1, 96).expect("a key");
        assert_ne!(
            before,
            at(2, 96).expect("a key"),
            "a new modified time is another picture"
        );
        assert_ne!(before, at(1, 192).expect("a key"), "and so is another size");

        remember_no_preview(&before);
        assert!(at(1, 96).is_none(), "found to hold none: not read again");
        assert!(at(2, 96).is_some(), "until it changes");
    }
}
