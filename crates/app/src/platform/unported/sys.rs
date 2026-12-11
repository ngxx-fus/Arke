//! [`crate::platform::sys`] where Arke isn't ported, grouped as there. What each answers follows
//! the rule of the module above: nothing found, nothing done, unsupported, or a neutral default.

use std::ffi::{OsStr, OsString};
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitCode};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use arke_core::journal::{Cursor, Journal, JournalCallback};
use arke_core::net::{NetProbe, Reach};
use arke_remote::RemoteResult;
use arke_remote::mtp::{Device, NoDevices, Object, Portable};

use super::VirtualDrop;
#[cfg(not(target_os = "linux"))]
use crate::instance::{Asked, Quit, Reply, Request, SendOutcome};
use crate::platform::error::PlatformError;
use crate::platform::{DriveEvent, DropEffect};
use crate::shell::{ShellError, WindowRef};

// ─── The current user, the whole-computer search service and remote places

/// The current user's SID: a Windows notion, so none here.
pub(crate) fn current_user_sid() -> Option<String> {
    None
}

/// The search service's journal of the drives' changes and file tables: there is no service
/// here, so no drive has a position, and following or listing one is unsupported.
#[derive(Default)]
pub(crate) struct SearchServiceJournal;

impl SearchServiceJournal {
    /// The service's journal (there is none to connect to).
    pub(crate) fn new() -> Self {
        Self
    }
}

impl Journal for SearchServiceJournal {
    fn cursor(&self, _root: &Path) -> Option<Cursor> {
        None
    }

    fn follow(
        &self,
        _root: &Path,
        _from: Cursor,
        _on_event: JournalCallback,
    ) -> io::Result<Box<dyn Send>> {
        Err(io::ErrorKind::Unsupported.into())
    }
}

/// Whether the search service is installed: there is none here.
pub(crate) fn search_service_installed() -> bool {
    false
}

/// The installed search service's version: none here.
pub(crate) fn search_service_version() -> Option<String> {
    None
}

/// Whose profile folders the search service lists without contents: no service here.
pub(crate) fn search_service_profiles() -> Option<arke_core::dirsize::Profiles> {
    None
}

/// Where remembered passwords go: nowhere here, nothing is remembered.
pub(crate) use arke_remote::creds::NoSecrets as SystemSecrets;

/// Phones and other portable devices: none are found here.
#[derive(Default)]
pub(crate) struct SystemPortable;

impl SystemPortable {
    /// The devices' backend (none are found).
    pub(crate) fn new() -> Self {
        Self
    }
}

impl Portable for SystemPortable {
    fn devices(&self) -> RemoteResult<Vec<Device>> {
        NoDevices.devices()
    }

    fn list(&self, device: &str, path: &str) -> RemoteResult<Vec<Object>> {
        NoDevices.list(device, path)
    }

    fn stat(&self, device: &str, path: &str) -> RemoteResult<Object> {
        NoDevices.stat(device, path)
    }

    fn read(
        &self,
        device: &str,
        path: &str,
        out: &mut dyn io::Write,
        max: u64,
        sink: &dyn arke_remote::TransferSink,
    ) -> RemoteResult<u64> {
        NoDevices.read(device, path, out, max, sink)
    }
}

// ─── Locale

/// The UI language: `ARKE_LANG` when set, else POSIX locale on Linux, else English.
pub(crate) fn ui_locale() -> String {
    #[cfg(target_os = "linux")]
    return super::linux::ui_locale();
    #[cfg(not(target_os = "linux"))]
    std::env::var("ARKE_LANG").unwrap_or_else(|_| "en".to_owned())
}

/// The user's locale name (`en-US`, `vi-VN`, ...).
pub(crate) fn user_locale_name() -> String {
    #[cfg(target_os = "linux")]
    return super::linux::user_locale_name();
    #[cfg(not(target_os = "linux"))]
    "en-US".to_owned()
}

/// The language the system shows its own texts in: not known here.
pub(crate) fn system_display_locale() -> Option<&'static str> {
    None
}

/// The locale text is laid out in for UI language `ui`: the system's is kept.
pub(crate) fn text_locale(_ui: &str, _system: &str) -> Option<&'static str> {
    None
}

// ─── System UI preferences: the defaults Windows ships with, nothing read from the system

/// Whether access keys are always underlined: not by default.
pub(crate) fn keyboard_cues_always() -> bool {
    false
}

/// The double-click time: Windows' default, 500 ms.
pub(crate) fn double_click_time() -> Duration {
    Duration::from_millis(500)
}

/// How long the pointer rests before it counts as hovering: Windows' default, 400 ms.
pub(crate) fn mouse_hover_time() -> Duration {
    Duration::from_millis(400)
}

/// Whether the mouse event being handled came from a finger or a pen: not told here.
pub(crate) fn pointer_is_touch_or_pen() -> bool {
    false
}

/// Re-reads the system's animation and scrollbar settings: none are read here, the widgets keep
/// their defaults.
pub(crate) fn refresh_ui_settings() {}

/// [`refresh_ui_settings`], and the animation setting applied to GPUI, as on Windows.
pub(crate) fn sync_ui_settings(cx: &mut gpui::App) {
    refresh_ui_settings();
    cx.set_reduce_motion(!crate::motion::enabled());
}

/// Gives a window a dark or light frame: the frame is the system's here, left as it is.
pub(crate) fn set_dark_frame(_window: WindowRef, _dark: bool) {}

/// Whether the system draws Mica behind windows: not here.
pub(crate) fn supports_mica() -> bool {
    false
}

/// The system's accent color: not read here.
pub(crate) fn system_accent() -> Option<u32> {
    None
}

// ─── Arke's own windows: the system's handles to them aren't used here, so nothing is moved,
// raised, restored or labelled, and no other program sends them requests

/// Arke's windows front to back: not known here.
pub(crate) fn windows_front_to_back() -> Vec<isize> {
    Vec::new()
}

/// Brings `window` to the foreground: left to the system here.
pub(crate) fn bring_to_front(_window: WindowRef, _also: Option<u32>) {}

/// Moves `window` to `bounds` on a monitor: left where it is here.
pub(crate) fn move_window(
    _window: WindowRef,
    _monitor: u64,
    _screen: gpui::Bounds<gpui::Pixels>,
    _bounds: gpui::Bounds<gpui::Pixels>,
) {
}

/// Restores `window` from maximized or minimized: left as it is here.
pub(crate) fn restore_window(_window: WindowRef) {}

/// Answers requests other programs send to Arke's windows: none arrive here.
pub(crate) fn serve_window_requests(
    _handler: impl Fn(isize, &[u8]) -> Option<Vec<u8>> + Send + Sync + 'static,
) {
}

/// Labels `window` as Arke's on the taskbar: no taskbar identity here.
pub(crate) fn label_app_window(_window: WindowRef) {}

/// Takes Arke's taskbar identity for this process: none here.
pub(crate) fn take_taskbar_identity() {}

// ─── Process and system

/// Whether background work may run now: nothing here says otherwise.
pub(crate) fn background_work_ok() -> bool {
    true
}

/// The current time, for date filters in global search. The local time zone isn't read here,
/// so times are UTC.
pub(crate) fn clock() -> arke_core::index_query::Clock {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX));
    #[cfg(target_os = "linux")]
    let utc_offset = super::linux::utc_offset();
    #[cfg(not(target_os = "linux"))]
    let utc_offset = 0;
    arke_core::index_query::Clock { now, utc_offset }
}

/// Lowers this thread's I/O priority: left as it is here.
pub(crate) fn lower_io_priority() {}

/// Opens `target` in the system's file manager when it isn't Arke itself.
pub(crate) fn open_in_explorer(target: &str) -> bool {
    #[cfg(target_os = "linux")]
    {
        let arke_is_default = super::linux::desktop::default_desktop_id("inode/directory")
            .is_some_and(|id| id.eq_ignore_ascii_case("arke.desktop"));
        if !arke_is_default {
            return super::linux::spawn("xdg-open", [target]).is_ok();
        }
        return false;
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = target;
        false
    }
}

/// Runs `exe` as administrator and waits for it: not supported here.
pub(crate) fn run_elevated(_exe: &Path, _args: &str) -> io::Result<u32> {
    Err(io::ErrorKind::Unsupported.into())
}

/// The Windows version: none here.
pub(crate) fn windows_version() -> Option<(u32, u32, u32)> {
    None
}

/// Whether the network connection is metered: not known here, so not.
pub(crate) fn connection_metered() -> bool {
    false
}

/// Whether the system is shutting down: not told here.
pub(crate) fn shutting_down() -> bool {
    false
}

// ─── Drives: no drive letters here, and nothing is known about the disks

/// Whether the drive at `root` is a spinning disk.
pub(crate) fn drive_seeks(root: &Path) -> bool {
    #[cfg(target_os = "linux")]
    return super::linux::drive_seeks(root);
    #[cfg(not(target_os = "linux"))]
    {
        let _ = root;
        false
    }
}

/// The device behind drive letter `letter`: no drive letters here.
pub(crate) fn dos_device(_letter: char) -> Option<String> {
    None
}

/// The fixed drives' roots for whole-computer search.
pub(crate) fn fixed_drive_roots() -> Vec<PathBuf> {
    #[cfg(target_os = "linux")]
    return super::linux::fixed_drive_roots();
    #[cfg(not(target_os = "linux"))]
    Vec::new()
}

/// The network drives' roots.
pub(crate) fn network_drive_roots() -> Vec<PathBuf> {
    #[cfg(target_os = "linux")]
    return super::linux::network_drive_roots();
    #[cfg(not(target_os = "linux"))]
    Vec::new()
}

/// Whether `path` is on the network.
pub(crate) fn is_network_path(path: &Path) -> bool {
    #[cfg(target_os = "linux")]
    return super::linux::is_network_path(path);
    #[cfg(not(target_os = "linux"))]
    {
        let _ = path;
        false
    }
}

/// The room left on the drive holding `dir`: not known here.
pub(crate) fn free_space(dir: &Path) -> Option<u64> {
    #[cfg(target_os = "linux")]
    return super::linux::space(dir).map(|(free, _)| free);
    #[cfg(not(target_os = "linux"))]
    {
        let _ = dir;
        None
    }
}

/// Network paths: no mapped drives to resolve, and whether a server answers isn't known.
pub(crate) struct SystemNetProbe;

impl NetProbe for SystemNetProbe {
    fn unc(&self, _path: &Path) -> Option<PathBuf> {
        None
    }

    fn reach(&self, _server: &str) -> Reach {
        Reach::Unknown
    }
}

// ─── File operations and drags from other programs: no fast paths, and nothing a drop carries
// but its paths

/// Follows the "fast copy" setting: there is no fast path here.
pub(crate) fn set_fast_copy(_on: bool) {}

/// Follows the "fast recycle" setting: there is no fast path here.
pub(crate) fn set_fast_recycle(_on: bool) {}

/// Whether dropped paths stand for virtual files: never here.
pub(crate) fn is_virtual_drop(_paths: &[PathBuf]) -> bool {
    false
}

/// Whether dropped paths stand for a drop for the shell: never here.
pub(crate) fn is_shell_drop(_paths: &[PathBuf]) -> bool {
    false
}

/// Hands the drop being handled to the shell's drop target in `dest`: no drop carries one here.
pub(crate) fn drop_for_shell(
    _dest: &Path,
    _modifiers: gpui::Modifiers,
) -> Option<Result<(), ShellError>> {
    None
}

/// The virtual files of the drop being handled: there are none to read here.
pub(crate) fn take_virtual_drop() -> Option<Result<VirtualDrop, ShellError>> {
    None
}

/// What a thread is set up as for reading dropped or copied data: nothing needs setting up
/// here, so dropping it does nothing.
pub(crate) struct ThreadSetup;

/// Sets this thread up for the clipboard's data: nothing to set up here.
pub(crate) fn clipboard_thread() -> ThreadSetup {
    ThreadSetup
}

/// Asks the program that put files on the clipboard for them: not asked here.
pub(crate) fn ask_for_clipboard_files() -> Option<ThreadSetup> {
    None
}

/// Sets this thread up for a drop's data: nothing to set up here.
pub(crate) fn drop_thread() -> ThreadSetup {
    ThreadSetup
}

/// Whether the source of the drag from another program allows `effect`: true, as with no such
/// drag (the source isn't asked here).
pub(crate) fn drop_allows(_effect: DropEffect) -> bool {
    true
}

#[cfg(test)]
thread_local! {
    static SHOWN_DROP_EFFECT: std::cell::Cell<Option<Option<DropEffect>>> =
        const { std::cell::Cell::new(None) };
    static RIGHT_BUTTON_DROP: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Shows what a drop where the cursor is would do: the cursor is the system's here.
pub(crate) fn show_drop_effect(effect: Option<DropEffect>) {
    #[cfg(test)]
    SHOWN_DROP_EFFECT.with(|cell| cell.set(Some(effect)));
    let _ = effect;
}

/// Tests: takes the last effect [`show_drop_effect`] was asked to show.
#[cfg(test)]
pub(crate) fn take_shown_drop_effect() -> Option<Option<DropEffect>> {
    SHOWN_DROP_EFFECT.with(|cell| cell.take())
}

/// Whether the drag from another program is made with the right button: not told here.
pub(crate) fn dropped_with_right_button() -> bool {
    #[cfg(test)]
    return RIGHT_BUTTON_DROP.with(std::cell::Cell::get);
    #[cfg(not(test))]
    false
}

/// Tests: pretends the drag from another program is made with the right button.
#[cfg(test)]
pub(crate) fn set_right_button_drop(right: bool) {
    RIGHT_BUTTON_DROP.with(|cell| cell.set(right));
}

/// Tests: sets a file's access and modification times to `when`.
#[cfg(test)]
pub(crate) fn set_file_times(path: &Path, when: SystemTime) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let dur = when.duration_since(UNIX_EPOCH).unwrap_or_default();
        let spec = libc::timespec {
            tv_sec: libc::time_t::try_from(dur.as_secs()).unwrap_or(0),
            tv_nsec: libc::c_long::from(dur.subsec_nanos()),
        };
        let c = std::ffi::CString::new(path.as_os_str().as_bytes())
            .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
        let times = [spec, spec];
        // SAFETY: `c` is NUL-terminated and `times` points to two valid `timespec` structs.
        if unsafe { libc::utimensat(libc::AT_FDCWD, c.as_ptr(), times.as_ptr(), 0) } != 0 {
            return Err(io::Error::last_os_error());
        }
        return Ok(());
    }
    #[cfg(not(unix))]
    {
        let _ = (path, when);
        Err(io::ErrorKind::Unsupported.into())
    }
}

/// Tests: the account's folder label, or the localized fallback for a drive root.
#[cfg(test)]
pub(crate) fn profile_label(path: &Path) -> String {
    let text = path.to_string_lossy();
    let trimmed = text.trim_end_matches(['/', '\\']);
    if let Some((_, tail)) = trimmed.rsplit_once(['/', '\\'])
        && !tail.is_empty()
        && !tail.ends_with(':')
    {
        return tail.to_owned();
    }
    rust_i18n::t!("place.profile").into_owned()
}

/// Runs `f` as the system's file operations need: nothing needs a thread of its own here, so it
/// runs on this one.
pub(crate) fn run_on_file_op_thread<T: Send>(f: impl FnOnce() -> T + Send) -> io::Result<T> {
    Ok(f())
}

/// Whether a program has `path` open: not told here, so not.
pub(crate) fn file_in_use(_path: &Path) -> bool {
    false
}

/// The HTTP transport for WebDAV: none here, and the log says so.
pub(crate) fn webdav_transport() -> Option<Arc<dyn arke_remote::dav::Transport>> {
    log::info!("WebDAV: no HTTP transport on this system yet");
    None
}

/// Whether the system's cloud file API is there: not here.
pub(crate) fn cloud_files_available() -> bool {
    false
}

// ─── Arke's process: how it starts and ends, priority, consoles and crashes

/// What the system needs before Arke's process ends: nothing here.
pub(crate) fn before_quit() {}

/// Sums the Recycle Bin ahead of the first delete: no fast Recycle Bin here.
pub(crate) fn warm_up_recycle_bin() {}

/// The platform's one-shot helper commands: none here.
pub(crate) fn run_helper(_args: &[String]) -> Option<ExitCode> {
    None
}

/// What a starting Arke does about running as administrator: here it always starts as usual.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ElevationPlan {
    /// Start as usual, resident included.
    Normal,
}

/// The plan for this process: as usual, elevation isn't looked at here.
pub(crate) fn elevation_plan() -> ElevationPlan {
    ElevationPlan::Normal
}

/// Starts Arke again without administrator rights: never needed here, so it runs on.
pub(crate) fn start_unelevated(_plan: ElevationPlan) -> bool {
    false
}

/// Marks a copy started again without a mitigation; the same as on Windows, so it never reads
/// as a path.
pub(crate) const RELAUNCHED_ARG: &str = "--relaunched";

/// The remembered RedirectionGuard policy setting: no such mitigation here, so it stays as
/// stored.
pub(crate) fn remembered_redirection_policy(stored: bool) -> bool {
    stored
}

/// Starts Arke again without RedirectionGuard: no such mitigation here, so it runs on.
pub(crate) fn restart_unguarded(_by_policy: impl FnOnce() -> bool) -> bool {
    false
}

/// The desktop's account's light or dark mode when Arke runs as another account: not known here.
pub(crate) fn desktop_user_light_theme() -> Option<bool> {
    None
}

/// Marks an Arke the installer starts; the same as on Windows, so it never reads as a path.
pub(crate) const FROM_SETUP_ARG: &str = "--from-setup";

/// Starts Arke again outside the installer: no installer here, so it runs on.
pub(crate) fn restart_outside_setup(_from_setup: bool) -> bool {
    false
}

/// Reaches the terminal that started Arke: its output already does here.
pub(crate) fn attach_parent_console() -> bool {
    false
}

/// Ends a helper process with Arke: not arranged here.
pub(crate) fn end_with_arke(_child: &Child) {}

/// This process's memory use.
pub(crate) fn memory_use() -> Option<(u64, u64, u64, u64)> {
    #[cfg(target_os = "linux")]
    return super::linux::memory_use();
    #[cfg(not(target_os = "linux"))]
    None
}

/// Calls `handler` when a crash is about to end the process: not hooked here.
pub(crate) fn on_crash(_handler: fn(u32, usize, &str)) {}

/// Whether the process `pid` still runs.
pub(crate) fn process_running(pid: u32) -> bool {
    #[cfg(target_os = "linux")]
    return super::linux::process_running(pid);
    #[cfg(not(target_os = "linux"))]
    {
        let _ = pid;
        true
    }
}

/// Lowers or restores the whole process's priority in the background: left as it is here.
pub(crate) fn set_background_priority(_background: bool) {}

/// This thread at background priority: not supported here.
pub(crate) fn set_thread_background_priority() -> Result<(), impl std::fmt::Display> {
    Err::<(), _>(PlatformError::Unsupported)
}

/// Waits for the process `pid` to end.
pub(crate) fn wait_for_process(pid: u32, timeout: Duration) {
    #[cfg(target_os = "linux")]
    super::linux::wait_for_process(pid, timeout);
    #[cfg(not(target_os = "linux"))]
    let _ = (pid, timeout);
}

/// `command` starts without any console: consoles aren't the system's here, it is left as it is.
pub(crate) fn without_any_console(command: &mut Command) -> &mut Command {
    command
}

/// `command` starts without a console window: none opens here, it is left as it is.
pub(crate) fn without_console(command: &mut Command) -> &mut Command {
    command
}

// ─── Video in Quick Look: the video host plays nothing here. `Shell::open_video` finds no
// player, and a host started anyway answers every video with an error.

/// What the video host asks the player to open, as on Windows.
pub(crate) struct VideoOpenRequest<'a> {
    /// The video file.
    pub(crate) path: &'a Path,
    /// The adapter Arke renders with.
    pub(crate) adapter_luid: u64,
    /// Arke's process.
    pub(crate) arke_pid: u32,
    /// The largest frame worth making, in device pixels.
    pub(crate) max_width: u32,
    /// See `max_width`.
    pub(crate) max_height: u32,
}

/// A video opened and ready to play, as on Windows.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct VideoOpened {
    /// The frames' width.
    pub(crate) width: u32,
    /// The frames' height.
    pub(crate) height: u32,
    /// Length in seconds, when known.
    pub(crate) duration: Option<f64>,
    /// Whether it has sound.
    pub(crate) has_audio: bool,
    /// The ring's texture handles in Arke's process.
    pub(crate) handles: Vec<u64>,
    /// The adapter the decoder got.
    pub(crate) adapter_luid: u64,
}

/// What the player reports between ticks, as on Windows.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum VideoEvent {
    /// Playback started.
    Playing,
    /// Playback paused.
    Paused,
    /// Playback reached the end.
    Ended,
    /// The picture changed size: a new ring of textures.
    Resized {
        /// The new frames' width.
        width: u32,
        /// The new frames' height.
        height: u32,
        /// The new ring's handles.
        handles: Vec<u64>,
    },
    /// Playback failed.
    Error(String),
}

/// The player the video host runs: none opens here, so there is no value of this type, and none
/// of its methods but [`VideoPlayer::open`] runs.
pub(crate) enum VideoPlayer {}

impl VideoPlayer {
    /// Opens a video: not supported here.
    pub(crate) fn open(_request: &VideoOpenRequest<'_>) -> io::Result<(Self, VideoOpened)> {
        Err(io::ErrorKind::Unsupported.into())
    }

    /// Plays.
    pub(crate) fn play(&self) {
        match *self {}
    }

    /// Pauses.
    pub(crate) fn pause(&self) {
        match *self {}
    }

    /// Moves to `seconds`.
    pub(crate) fn seek(&self, _seconds: f64) {
        match *self {}
    }

    /// Sets the volume (0 to 1).
    pub(crate) fn set_volume(&self, _volume: f64) {
        match *self {}
    }

    /// Mutes or unmutes.
    pub(crate) fn set_muted(&self, _muted: bool) {
        match *self {}
    }

    /// Whether it plays.
    pub(crate) fn playing(&self) -> bool {
        match *self {}
    }

    /// Where playback is, in seconds.
    pub(crate) fn position(&self) -> f64 {
        match *self {}
    }

    /// What happened since the last call.
    pub(crate) fn events(&mut self) -> Vec<VideoEvent> {
        match *self {}
    }

    /// A new frame, if one is ready: its texture and position.
    pub(crate) fn tick(&mut self) -> Option<(usize, f64)> {
        match *self {}
    }
}

/// Closes a texture handle a video host gave: none are given here.
pub(crate) fn close_shared_handle(_handle: u64) {}

/// A finer timer for the video host: left as it is here.
pub(crate) fn precise_video_timer() {}

// ─── Arke's own socket: resident mode on Linux, stand-ins elsewhere

#[cfg(target_os = "linux")]
pub(crate) use super::linux::ipc::{
    Listener, ask, listen, quit_resident_of, resident_exists, send, serve,
};
#[cfg(target_os = "linux")]
pub(crate) use super::linux::process_exe;

#[cfg(not(target_os = "linux"))]
/// Holding it makes this process the resident Arke: never held here.
pub(crate) enum Listener {}

#[cfg(not(target_os = "linux"))]
/// Asks the resident Arke an integration API request: there is none.
pub(crate) fn ask(_json: &str, _timeout: Duration) -> Asked {
    Asked::NoServer
}

#[cfg(not(target_os = "linux"))]
/// Becomes the resident Arke: not here.
pub(crate) fn listen() -> Option<Listener> {
    None
}

#[cfg(not(target_os = "linux"))]
/// The program the process `pid` runs: not read here.
pub(crate) fn process_exe(_pid: u32) -> Option<PathBuf> {
    None
}

#[cfg(not(target_os = "linux"))]
/// Asks the resident Arke running `exe` to quit: there is none.
pub(crate) fn quit_resident_of(_exe: &Path, _timeout: Duration) -> Quit {
    Quit::Gone
}

#[cfg(not(target_os = "linux"))]
/// Whether a resident Arke runs: never here.
pub(crate) fn resident_exists() -> bool {
    false
}

#[cfg(not(target_os = "linux"))]
/// Hands a request to the resident Arke: there is none.
pub(crate) fn send(_req: &Request, _timeout: Duration) -> SendOutcome {
    SendOutcome::NoServer
}

#[cfg(not(target_os = "linux"))]
/// Serves requests as the resident Arke: no listener exists here to serve with.
pub(crate) fn serve<R: Into<Reply>>(
    listener: Listener,
    _handler: impl Fn(Request) -> R + Send + 'static,
) {
    match listener {}
}

// ─── OS strings as 16-bit units (protocols, the command line): through UTF-8 here, so bytes
// that aren't UTF-8 come back replaced

/// `s` as UTF-16 units.
pub(crate) fn os_str_to_wide(s: &OsStr) -> Vec<u16> {
    s.to_string_lossy().encode_utf16().collect()
}

/// The OS string `units` stand for.
pub(crate) fn os_string_from_wide(units: &[u16]) -> OsString {
    OsString::from(String::from_utf16_lossy(units))
}

/// The command line: the arguments joined by spaces, as the system doesn't keep it whole here.
pub(crate) fn raw_command_line() -> String {
    std::env::args_os()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join(" ")
}

// ─── Drives coming and going, the jump list, file types

/// Drives and devices coming and going.
pub(crate) fn watch_drives() -> flume::Receiver<DriveEvent> {
    #[cfg(target_os = "linux")]
    return super::linux::watch_drives();
    #[cfg(not(target_os = "linux"))]
    flume::unbounded::<DriveEvent>().1
}

/// Replaces the taskbar's jump list: there is none here, nothing to update.
pub(crate) fn update_jump_list(_pinned: &[PathBuf], _recent: &[PathBuf]) -> Result<(), ShellError> {
    Ok(())
}

/// The icon the system registered for files of type `ext`: none known here.
pub(crate) fn registered_default_icon(_ext: &str) -> Option<String> {
    None
}

/// Whether the system has a thumbnail provider for files of type `ext`: none known here.
pub(crate) fn has_thumbnail_handler(_ext: &str) -> bool {
    false
}

/// What the system calls files of type `ext`: none known here, Arke's own names stay.
pub(crate) fn registered_type_name(_ext: &str) -> Option<String> {
    None
}
