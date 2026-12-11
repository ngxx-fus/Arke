//! System queries the rest of Arke makes, one implementation per operating system with the same
//! signatures (no trait object: tests don't replace these). Grouped as in the port plan. Where
//! Arke isn't ported, the stand-ins of `unported/sys.rs` take these names; what only Windows'
//! helper processes use (the menu and thumbnail hosts) has none.

// The current user's SID as text (`None` when it can't be read)
#[cfg(not(windows))]
pub(crate) use super::unported::sys::current_user_sid;
#[cfg(windows)]
pub(crate) use arke_indexd::sec::current_user_sid;

// The whole-computer search service (Windows: arke-indexd, `arke.exe --indexd`): whether it is
// installed and its version, its journal of the drives' changes and file tables, and whose
// profile folders it lists without contents
#[cfg(not(windows))]
pub(crate) use super::unported::sys::{
    SearchServiceJournal, search_service_installed, search_service_profiles, search_service_version,
};
#[cfg(windows)]
pub(crate) use arke_indexd::client::{
    ServiceJournal as SearchServiceJournal, installed as search_service_installed,
    installed_version as search_service_version, profiles as search_service_profiles,
};

// Remote places: where remembered passwords go (Windows: Credential Manager), and phones and
// other portable devices (Windows: WPD)
#[cfg(not(windows))]
pub(crate) use super::unported::sys::{SystemPortable, SystemSecrets};
#[cfg(windows)]
pub(crate) use arke_remote::{
    creds::CredentialManager as SystemSecrets, wpd::Wpd as SystemPortable,
};

// Text: bytes in a code page to and from Unicode (`None`: a character has no place in it), and
// an indirect string such as `@%SystemRoot%\system32\shell32.dll,-21769` resolved (empty when it
// can't be)
#[cfg(windows)]
pub(crate) use super::windows::text::{
    decode as decode_code_page, encode as encode_code_page,
    resolve_indirect as resolve_indirect_string,
};

// Locale
#[cfg(not(windows))]
pub(crate) use super::unported::sys::{
    system_display_locale, text_locale, ui_locale, user_locale_name,
};
#[cfg(windows)]
pub(crate) use super::windows::{system_display_locale, text_locale, ui_locale, user_locale_name};

// System UI preferences
#[cfg(not(windows))]
pub(crate) use super::unported::sys::keyboard_cues_always;
#[cfg(not(windows))]
pub(crate) use super::unported::sys::{
    double_click_time, mouse_hover_time, pointer_is_touch_or_pen, refresh_ui_settings,
    set_dark_frame, supports_mica, sync_ui_settings, system_accent,
};
#[cfg(windows)]
pub(crate) use super::windows::menu::keyboard_cues_always;
#[cfg(windows)]
pub(crate) use super::windows::{
    double_click_time, mouse_hover_time, pointer_is_touch_or_pen, refresh_ui_settings,
    set_dark_frame, supports_mica, sync_ui_settings, system_accent,
};

// Arke's own windows
// Requests other programs send to one of Arke's windows (Windows: `WM_COPYDATA`), answered with
// the handler's bytes, and Arke's windows front to back (their HWNDs)
#[cfg(not(windows))]
pub(crate) use super::unported::sys::serve_window_requests;
#[cfg(not(windows))]
pub(crate) use super::unported::sys::windows_front_to_back;
#[cfg(not(windows))]
pub(crate) use super::unported::sys::{bring_to_front, move_window, restore_window};
#[cfg(windows)]
pub(crate) use super::windows::windows_front_to_back;
#[cfg(windows)]
pub(crate) use super::windows::{bring_to_front, move_window, restore_window};
#[cfg(windows)]
pub(crate) use gpui_windows::set_copydata_handler as serve_window_requests;
// Arke's identity on the taskbar: the process takes it before its first window, and each window
// as it opens, so that a pin starts a plain Arke (#589)
#[cfg(not(windows))]
pub(crate) use super::unported::sys::{label_app_window, take_taskbar_identity};
#[cfg(windows)]
pub(crate) use super::windows::{label_app_window, take_taskbar_identity};

// Process and system
// Whether the system is shutting down, and whether the network connection is metered
#[cfg(not(windows))]
pub(crate) use super::unported::sys::{
    background_work_ok, clock, lower_io_priority, open_in_explorer, run_elevated, windows_version,
};
#[cfg(not(windows))]
pub(crate) use super::unported::sys::{connection_metered, shutting_down};
#[cfg(windows)]
pub(crate) use super::windows::{
    background_work_ok, clock, lower_io_priority, open_in_explorer, run_elevated, windows_version,
};
#[cfg(windows)]
pub(crate) use super::windows::{connection_metered, shutting_down};

// Drives
#[cfg(not(windows))]
pub(crate) use super::unported::sys::drive_seeks;
#[cfg(not(windows))]
pub(crate) use super::unported::sys::{dos_device, fixed_drive_roots, network_drive_roots};
#[cfg(windows)]
pub(crate) use super::windows::eject::seeks as drive_seeks;
#[cfg(windows)]
pub(crate) use super::windows::{dos_device, fixed_drive_roots, network_drive_roots};
// Whether a path is on the network (a UNC path or a mapped drive), without network access
#[cfg(not(windows))]
pub(crate) use super::unported::sys::is_network_path;
#[cfg(windows)]
pub(crate) use super::windows::is_network_path;

// Network: where a mapped drive points, whether a server answers
#[cfg(not(windows))]
pub(crate) use super::unported::sys::SystemNetProbe;
#[cfg(windows)]
pub(crate) use super::windows::net::WinNetProbe as SystemNetProbe;

// File operations: the settings for the fast paths, and drops that stand for virtual files
#[cfg(not(windows))]
pub(crate) use super::unported::sys::is_virtual_drop;
#[cfg(not(windows))]
pub(crate) use super::unported::sys::set_fast_copy;
#[cfg(not(windows))]
pub(crate) use super::unported::sys::set_fast_recycle;
#[cfg(windows)]
pub(crate) use super::windows::fast_copy::set_enabled as set_fast_copy;
#[cfg(windows)]
pub(crate) use super::windows::fast_recycle::set_enabled as set_fast_recycle;
#[cfg(windows)]
pub(crate) use super::windows::is_virtual_drop;
// Drops for the shell's drop target (a source naming no files, #553): which they are, and handing
// the one being handled on
#[cfg(not(windows))]
pub(crate) use super::unported::sys::{drop_for_shell, is_shell_drop};
#[cfg(windows)]
pub(crate) use super::windows::{drop_for_shell, is_shell_drop};
// The menu host's side of a drop for the shell: dropping the marshaled data object on the folder
#[cfg(windows)]
pub(crate) use super::windows::shell_drop::drop_on_folder as drop_marshaled_on_folder;
// The menu host's side of ejecting an optical drive: the shell's `eject` verb on the drive
#[cfg(windows)]
pub(crate) use super::windows::eject::eject_with_shell_verb;
// The virtual files of the drop being handled (`None`: nothing to read), and setting a thread up
// to read and write them, or the clipboard's
#[cfg(not(windows))]
pub(crate) use super::unported::sys::take_virtual_drop;
#[cfg(not(windows))]
pub(crate) use super::unported::sys::{ask_for_clipboard_files, clipboard_thread, drop_thread};
#[cfg(windows)]
pub(crate) use super::windows::take_virtual_drop;
#[cfg(windows)]
pub(crate) use super::windows::{ask_for_clipboard_files, clipboard_thread, drop_thread};
// Drags from other programs: what a drop where the cursor is would do, shown on the cursor (while
// a drag move is handled), and whether the drag's source allows an effect (true with no such drag)
#[cfg(not(windows))]
pub(crate) use super::unported::sys::{drop_allows, show_drop_effect};
#[cfg(windows)]
pub(crate) use super::windows::{drop_allows, show_drop_effect};
// Drags from other programs: whether the one under way is made with the right button, whose drop
// asks what to do (false with no such drag)
#[cfg(not(windows))]
pub(crate) use super::unported::sys::dropped_with_right_button;
#[cfg(all(not(windows), test))]
pub(crate) use super::unported::sys::set_right_button_drop;
#[cfg(windows)]
pub(crate) use super::windows::dropped_with_right_button;
#[cfg(all(windows, test))]
pub(crate) use super::windows::set_right_button_drop;
// Tests: what the cursor of a drag from another program last showed
#[cfg(all(not(windows), test))]
pub(crate) use super::unported::sys::take_shown_drop_effect;
#[cfg(all(windows, test))]
pub(crate) use super::windows::take_shown_drop_effect;
// Runs `f` on a thread of its own set up as the system's file operations need (Windows: a
// single-threaded apartment for the copy engine, #461), and waits for it
#[cfg(not(windows))]
pub(crate) use super::unported::sys::run_on_file_op_thread;
#[cfg(windows)]
pub(crate) use super::windows::fileops::run_on_sta as run_on_file_op_thread;

// Whether a program has a file open (opening it without sharing fails)
#[cfg(not(windows))]
pub(crate) use super::unported::sys::file_in_use;
#[cfg(windows)]
pub(crate) use super::windows::file_in_use;
// Tests: sets all of a file's times, the creation time included
#[cfg(all(not(windows), test))]
pub(crate) use super::unported::sys::set_file_times;
#[cfg(all(windows, test))]
pub(crate) use super::windows::set_file_times;

// The HTTP transport for WebDAV (`None`: there is none here; why is logged)
#[cfg(not(windows))]
pub(crate) use super::unported::sys::webdav_transport;
#[cfg(windows)]
pub(crate) use super::windows::webdav_transport;

// Cloud files: whether the system's cloud file API is there
#[cfg(not(windows))]
pub(crate) use super::unported::sys::cloud_files_available;
#[cfg(windows)]
pub(crate) use super::windows::cloud::available as cloud_files_available;

// The room left on the drive holding a folder (extracting stops before it fills a drive)
#[cfg(not(windows))]
pub(crate) use super::unported::sys::free_space;
#[cfg(windows)]
pub(crate) use super::windows::free_space;

// Tests: a temp folder whose path is longer than `MAX_PATH`, and the profile folder's label.
#[cfg(all(not(windows), test))]
pub(crate) use super::unported::sys::profile_label;
#[cfg(all(windows, test))]
pub(crate) use super::windows::{long_tempdir, profile_label};

// Arke's process: what the system needs as it starts and before it ends
#[cfg(not(windows))]
pub(crate) use super::unported::sys::before_quit;
#[cfg(windows)]
pub(crate) use super::windows::before_quit;
// The platform's one-shot helper commands of arke.exe (`None`: not one of them)
#[cfg(not(windows))]
pub(crate) use super::unported::sys::run_helper;
#[cfg(not(windows))]
pub(crate) use super::unported::sys::warm_up_recycle_bin;
#[cfg(windows)]
pub(crate) use super::windows::fast_recycle::warm_up as warm_up_recycle_bin;
#[cfg(windows)]
pub(crate) use super::windows::run_helper;

// Arke's process: how it was started. A copy started with rights or restrictions the desktop's
// programs don't have (Windows: as administrator alone, or with the RedirectionGuard an installer
// passed on) starts again through the desktop shell; `RELAUNCHED_ARG` marks that copy.
#[cfg(not(windows))]
pub(crate) use super::unported::sys::{
    ElevationPlan, desktop_user_light_theme, elevation_plan, start_unelevated,
};
#[cfg(not(windows))]
pub(crate) use super::unported::sys::{
    FROM_SETUP_ARG, RELAUNCHED_ARG, remembered_redirection_policy, restart_outside_setup,
    restart_unguarded,
};
#[cfg(windows)]
pub(crate) use super::windows::elevation::{
    Plan as ElevationPlan, desktop_user_light_theme, plan as elevation_plan, start_unelevated,
};
#[cfg(windows)]
pub(crate) use super::windows::redirection_guard::{
    FROM_SETUP_ARG, RELAUNCHED_ARG, remembered_policy as remembered_redirection_policy,
    restart_outside_setup, restart_unguarded,
};

// Arke's processes: priority and memory while waiting in the background, and starting helpers
#[cfg(not(windows))]
pub(crate) use super::unported::sys::{
    attach_parent_console, end_with_arke, memory_use, on_crash, process_running,
    set_background_priority, set_thread_background_priority, wait_for_process, without_any_console,
    without_console,
};
#[cfg(windows)]
pub(crate) use super::windows::process::{
    allow_foreground, as_background_helper, attach_parent_console, cap_working_set, end_with_arke,
    has_visible_window, keep_stdio_private, lift_working_set_cap, memory_use, on_crash,
    process_running, set_background_priority, set_memory_priority_low,
    set_thread_background_priority, trim_working_set, wait_for_process, without_any_console,
    without_console,
};
#[cfg(all(windows, test))]
pub(crate) use super::windows::process::{in_helper_job, process_alive};

// Thumbnails made in this process (`thumb_host.rs` runs these in its helper process): a video's,
// as the system's file manager shows it, and a PDF page. Test builds fake what the host makes.
#[cfg(all(windows, not(test)))]
pub(crate) use super::windows::icons::video_thumbnail as make_video_thumbnail;
#[cfg(all(windows, not(test)))]
pub(crate) use super::windows::pdf::render_page as render_pdf_page;
// A video's or audio file's details (frame size, length, bitrate) from the system's property
// handlers, which `thumb_host.rs` also keeps out of Arke's process.
#[cfg(all(windows, not(test)))]
pub(crate) use arke_platform::windows::media_info::media_details as read_media_details;

// Video in Quick Look (#37): closing a closed video's texture handles, and the player
// `video_host.rs` runs in its helper process with the 1 ms timer it plays by (test builds play
// with a fake player)
#[cfg(not(windows))]
pub(crate) use super::unported::sys::VideoPlayer;
#[cfg(not(windows))]
pub(crate) use super::unported::sys::{
    VideoEvent, VideoOpenRequest, VideoOpened, close_shared_handle, precise_video_timer,
};
#[cfg(all(windows, not(test)))]
pub(crate) use arke_platform::windows::video::Player as VideoPlayer;
#[cfg(windows)]
pub(crate) use arke_platform::windows::video::{
    OpenRequest as VideoOpenRequest, Opened as VideoOpened, PlayerEvent as VideoEvent,
    close_shared_handle, precise_timer as precise_video_timer,
};

// Arke's own pipe: the resident process listens on it, later launches send it what to open
#[cfg(not(windows))]
pub(crate) use super::unported::sys::{
    Listener, ask, listen, process_exe, quit_resident_of, resident_exists, send, serve,
};
#[cfg(windows)]
pub(crate) use super::windows::pipe::{
    Listener, ask, listen, process_exe, quit_resident_of, resident_exists, send, serve,
};

// OS strings as the system's 16-bit units, exactly (protocols, the command line), and the
// command line as the system passed it
#[cfg(not(windows))]
pub(crate) use super::unported::sys::{os_str_to_wide, os_string_from_wide, raw_command_line};
#[cfg(windows)]
pub(crate) use super::windows::{os_str_to_wide, os_string_from_wide, raw_command_line};

// Drives and devices coming and going
#[cfg(not(windows))]
pub(crate) use super::unported::sys::watch_drives;
#[cfg(windows)]
pub(crate) use super::windows::devnotify::start as watch_drives;

// The taskbar's list of pinned and recent folders
#[cfg(not(windows))]
pub(crate) use super::unported::sys::update_jump_list;
#[cfg(windows)]
pub(crate) use super::windows::update_jump_list;

// What the system calls a file type, and the icon it registered for it
#[cfg(not(windows))]
pub(crate) use super::unported::sys::{
    has_thumbnail_handler, registered_default_icon, registered_type_name,
};
#[cfg(windows)]
pub(crate) use super::windows::dragimage::{
    has_thumbnail_handler, registered_default_icon, registered_type_name,
};
