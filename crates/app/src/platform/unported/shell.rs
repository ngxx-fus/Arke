//! [`Shell`] implementation for non-Windows targets: wired to the full Linux backend on
//! `target_os = "linux"`, with honest neutral stand-ins elsewhere.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::home::RecentFile;
use crate::shell::{
    ClipboardData, ClipboardFiles, FileDetails, FileOp, NewFill, NewTypes, OpOutcome, OpProgress,
    Place, RecycledItem, SettledOp, Shell, ShellError, ShellMenu, TypeApp, Undo, VolumeInfo,
    WindowRef,
};

/// The operating system's [`Shell`] implementation.
#[derive(Default)]
pub(crate) struct SystemShell;

impl Shell for SystemShell {
    fn file_details(&self, path: &Path) -> FileDetails {
        #[cfg(target_os = "linux")]
        return super::linux::file_details(path);
        #[cfg(not(target_os = "linux"))]
        {
            let _ = path;
            FileDetails::default()
        }
    }

    fn quick_access_pinned(&self) -> Option<Vec<PathBuf>> {
        #[cfg(target_os = "linux")]
        return super::linux::gtk_bookmarks();
        #[cfg(not(target_os = "linux"))]
        None
    }

    fn default_app(&self, path: &Path) -> Option<String> {
        #[cfg(target_os = "linux")]
        return super::linux::desktop::default_app(path);
        #[cfg(not(target_os = "linux"))]
        {
            let _ = path;
            None
        }
    }

    fn volume_info(&self, root: &Path) -> Option<VolumeInfo> {
        #[cfg(target_os = "linux")]
        return super::linux::volume_info(root);
        #[cfg(not(target_os = "linux"))]
        {
            let _ = root;
            None
        }
    }

    fn load_places(&self) -> Vec<Place> {
        #[cfg(target_os = "linux")]
        return super::linux::places();
        #[cfg(not(target_os = "linux"))]
        Vec::new()
    }

    #[cfg(target_os = "linux")]
    fn disk_spaces(&self, roots: &[PathBuf]) -> Vec<(PathBuf, (u64, u64))> {
        roots
            .iter()
            .filter_map(|r| super::linux::space(r).map(|s| (r.clone(), s)))
            .collect()
    }

    fn open(&self, path: &Path, _sort: Option<arke_core::SortSpec>) -> Result<(), ShellError> {
        #[cfg(target_os = "linux")]
        {
            if super::linux::desktop::opens_with_arke(path) {
                return Err(ShellError::OpensWithArke);
            }
            return super::linux::spawn("xdg-open", [path.as_os_str()]);
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = path;
            Err(ShellError::Unsupported)
        }
    }

    fn opens_with_arke(&self, path: &Path) -> bool {
        #[cfg(target_os = "linux")]
        return super::linux::desktop::opens_with_arke(path);
        #[cfg(not(target_os = "linux"))]
        {
            let _ = path;
            false
        }
    }

    fn expand_env(&self, input: &str) -> String {
        #[cfg(target_os = "linux")]
        return super::linux::expand_env(input);
        #[cfg(not(target_os = "linux"))]
        input.to_owned()
    }

    fn format_time(&self, time: SystemTime) -> String {
        #[cfg(target_os = "linux")]
        return super::linux::local_text(time);
        #[cfg(not(target_os = "linux"))]
        utc_text(time)
    }

    #[cfg(target_os = "linux")]
    fn local_parts(&self, time: SystemTime) -> Option<[u16; 6]> {
        super::linux::local_parts(time)
    }

    fn file_op(&self, op: &FileOp, _owner: Option<WindowRef>) -> Result<OpOutcome, ShellError> {
        #[cfg(target_os = "linux")]
        return super::linux::file_ops::perform(op, &Arc::new(OpProgress::default())).0;
        #[cfg(not(target_os = "linux"))]
        {
            let _ = op;
            Err(ShellError::Unsupported)
        }
    }

    fn file_op_undoable(
        &self,
        op: &FileOp,
        _owner: Option<WindowRef>,
    ) -> (Result<OpOutcome, ShellError>, Option<Undo>) {
        #[cfg(target_os = "linux")]
        return super::linux::file_ops::perform(op, &Arc::new(OpProgress::default()));
        #[cfg(not(target_os = "linux"))]
        {
            let _ = op;
            (Err(ShellError::Unsupported), None)
        }
    }

    fn file_op_tracked(
        &self,
        op: &FileOp,
        _owner: Option<WindowRef>,
        progress: &Arc<OpProgress>,
    ) -> (Result<OpOutcome, ShellError>, Option<Undo>) {
        #[cfg(target_os = "linux")]
        return super::linux::file_ops::perform(op, progress);
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (op, progress);
            (Err(ShellError::Unsupported), None)
        }
    }

    fn file_op_settled(
        &self,
        op: &SettledOp,
        _owner: Option<WindowRef>,
        progress: &Arc<OpProgress>,
    ) -> (Result<OpOutcome, ShellError>, Option<Undo>) {
        #[cfg(target_os = "linux")]
        return super::linux::file_ops::perform_settled(op, progress);
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (op, progress);
            (Err(ShellError::Unsupported), None)
        }
    }

    fn recycle_bin(
        &self,
        found: &mut dyn FnMut(Vec<RecycledItem>) -> bool,
    ) -> Result<(), ShellError> {
        #[cfg(target_os = "linux")]
        return super::linux::file_ops::recycle_bin(found);
        #[cfg(not(target_os = "linux"))]
        {
            let _ = found;
            Ok(())
        }
    }

    fn recycle_purge(
        &self,
        items: &[RecycledItem],
        progress: &OpProgress,
    ) -> Result<OpOutcome, ShellError> {
        #[cfg(target_os = "linux")]
        return super::linux::file_ops::recycle_purge(items, progress);
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (items, progress);
            Err(ShellError::Unsupported)
        }
    }

    fn set_clipboard_files(&self, files: &ClipboardFiles) -> Result<u32, ShellError> {
        #[cfg(target_os = "linux")]
        return super::linux::clipboard::set_files(files);
        #[cfg(not(target_os = "linux"))]
        {
            let _ = files;
            Err(ShellError::Unsupported)
        }
    }

    fn clipboard_files(&self) -> Result<Option<(ClipboardFiles, u32)>, ShellError> {
        #[cfg(target_os = "linux")]
        return super::linux::clipboard::get_files();
        #[cfg(not(target_os = "linux"))]
        Ok(None)
    }

    fn clear_clipboard_if(&self, seq: u32) {
        #[cfg(target_os = "linux")]
        super::linux::clipboard::clear_if(seq);
        #[cfg(not(target_os = "linux"))]
        let _ = seq;
    }

    fn clipboard_seq(&self) -> u32 {
        #[cfg(target_os = "linux")]
        return super::linux::clipboard::seq();
        #[cfg(not(target_os = "linux"))]
        0
    }

    fn clipboard_has_files(&self) -> bool {
        #[cfg(target_os = "linux")]
        return super::linux::clipboard::has_files();
        #[cfg(not(target_os = "linux"))]
        false
    }

    fn clipboard_has_data(&self) -> bool {
        #[cfg(target_os = "linux")]
        return super::linux::clipboard::has_data();
        #[cfg(not(target_os = "linux"))]
        false
    }

    fn clipboard_data(&self) -> Result<Option<ClipboardData>, ShellError> {
        #[cfg(target_os = "linux")]
        return super::linux::clipboard::get_data();
        #[cfg(not(target_os = "linux"))]
        Ok(None)
    }

    fn is_local_disk(&self, path: &Path) -> bool {
        #[cfg(target_os = "linux")]
        return super::linux::is_local(path);
        #[cfg(not(target_os = "linux"))]
        {
            let _ = path;
            false
        }
    }

    fn is_fixed_disk(&self, path: &Path) -> bool {
        #[cfg(target_os = "linux")]
        return super::linux::is_fixed(path);
        #[cfg(not(target_os = "linux"))]
        {
            let _ = path;
            false
        }
    }

    fn has_recycle_bin(&self, path: &Path) -> bool {
        #[cfg(target_os = "linux")]
        return super::linux::is_local(path);
        #[cfg(not(target_os = "linux"))]
        {
            let _ = path;
            true
        }
    }

    fn file_icon(&self, _path: &Path, _size: u32) -> Option<arke_core::thumbs::Thumbnail> {
        None
    }

    fn shell_menu(
        &self,
        paths: &[PathBuf],
        background: bool,
        extended: bool,
    ) -> Result<ShellMenu, ShellError> {
        #[cfg(target_os = "linux")]
        return super::linux::desktop::shell_menu(paths, background, extended);
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (paths, background, extended);
            Err(ShellError::Unsupported)
        }
    }

    fn invoke_shell_menu(
        &self,
        session: u64,
        id: u32,
        _client_point: (i32, i32),
        _owner: Option<WindowRef>,
    ) -> Result<(), ShellError> {
        #[cfg(target_os = "linux")]
        return super::linux::desktop::invoke_shell_menu(session, id);
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (session, id);
            Err(ShellError::Unsupported)
        }
    }

    fn release_shell_menu(&self, session: u64) {
        #[cfg(target_os = "linux")]
        super::linux::desktop::release_shell_menu(session);
        #[cfg(not(target_os = "linux"))]
        let _ = session;
    }

    fn new_file_types(&self) -> NewTypes {
        #[cfg(target_os = "linux")]
        return super::linux::desktop::new_file_types();
        #[cfg(not(target_os = "linux"))]
        NewTypes::default()
    }

    fn fill_new_file(&self, path: &Path, fill: &NewFill) -> Result<(), ShellError> {
        #[cfg(target_os = "linux")]
        return super::linux::desktop::fill_new_file(path, fill);
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (path, fill);
            Err(ShellError::Unsupported)
        }
    }

    fn undo(&self, undo: &Undo, _owner: Option<WindowRef>) -> Result<OpOutcome, ShellError> {
        #[cfg(target_os = "linux")]
        return super::linux::file_ops::undo(undo, &Arc::new(OpProgress::default()));
        #[cfg(not(target_os = "linux"))]
        {
            let _ = undo;
            Err(ShellError::Unsupported)
        }
    }

    fn undo_tracked(
        &self,
        undo: &Undo,
        _owner: Option<WindowRef>,
        progress: &Arc<OpProgress>,
    ) -> Result<OpOutcome, ShellError> {
        #[cfg(target_os = "linux")]
        return super::linux::file_ops::undo(undo, progress);
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (undo, progress);
            Err(ShellError::Unsupported)
        }
    }

    fn set_clipboard_text(&self, text: &str) -> Result<(), ShellError> {
        #[cfg(target_os = "linux")]
        return super::linux::clipboard::set_text(text);
        #[cfg(not(target_os = "linux"))]
        {
            let _ = text;
            Err(ShellError::Unsupported)
        }
    }

    fn reveal_in_explorer(&self, path: &Path, select: bool) -> Result<(), ShellError> {
        #[cfg(target_os = "linux")]
        {
            let arke_is_default = super::linux::desktop::default_desktop_id("inode/directory")
                .is_some_and(|id| id.eq_ignore_ascii_case("arke.desktop"));
            if arke_is_default && let Ok(exe) = std::env::current_exe() {
                let target = if select {
                    path
                } else if path.is_file() {
                    path.parent().unwrap_or(path)
                } else {
                    path
                };
                return super::linux::spawn(
                    &exe.to_string_lossy(),
                    [OsStr::new("--new-window"), target.as_os_str()],
                );
            }
            let dir = if select || path.is_file() {
                path.parent().unwrap_or(path)
            } else {
                path
            };
            return super::linux::spawn("xdg-open", [dir.as_os_str()]);
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (path, select);
            Err(ShellError::Unsupported)
        }
    }

    fn create_shortcuts(
        &self,
        sources: &[PathBuf],
        dest: &Path,
    ) -> Result<Vec<PathBuf>, ShellError> {
        #[cfg(target_os = "linux")]
        return super::linux::create_shortcuts(sources, dest);
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (sources, dest);
            Err(ShellError::Unsupported)
        }
    }

    fn recent_files(&self, limit: usize) -> Vec<RecentFile> {
        #[cfg(target_os = "linux")]
        return super::linux::recent_files(limit);
        #[cfg(not(target_os = "linux"))]
        {
            let _ = limit;
            Vec::new()
        }
    }

    fn remove_recent_file(&self, path: &Path) -> Result<(), ShellError> {
        #[cfg(target_os = "linux")]
        return super::linux::remove_recent_file(path);
        #[cfg(not(target_os = "linux"))]
        {
            let _ = path;
            Err(ShellError::Unsupported)
        }
    }

    fn is_ejectable(&self, root: &Path) -> bool {
        #[cfg(target_os = "linux")]
        return super::linux::is_ejectable(root);
        #[cfg(not(target_os = "linux"))]
        {
            let _ = root;
            false
        }
    }

    fn eject_drive(&self, root: &Path) -> Result<(), ShellError> {
        #[cfg(target_os = "linux")]
        return super::linux::eject_drive(root);
        #[cfg(not(target_os = "linux"))]
        {
            let _ = root;
            Err(ShellError::Unsupported)
        }
    }

    fn mount_drive(&self, device: &Path) -> Result<(), ShellError> {
        #[cfg(target_os = "linux")]
        return super::linux::mount_drive(device);
        #[cfg(not(target_os = "linux"))]
        {
            let _ = device;
            Err(ShellError::Unsupported)
        }
    }

    fn choose_app(
        &self,
        path: &Path,
        owner: Option<crate::shell::WindowRef>,
    ) -> Result<(), ShellError> {
        #[cfg(target_os = "linux")]
        return super::linux::desktop::choose_app(path, owner);
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (path, owner);
            Err(ShellError::Unsupported)
        }
    }

    fn type_apps(&self, path: &Path, icon_px: u32) -> Vec<TypeApp> {
        #[cfg(target_os = "linux")]
        return super::linux::desktop::type_apps(path, icon_px);
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (path, icon_px);
            Vec::new()
        }
    }

    fn open_with_type_app(&self, path: &Path, id: &str) -> Result<bool, ShellError> {
        #[cfg(target_os = "linux")]
        return super::linux::desktop::open_with_type_app(path, id);
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (path, id);
            Err(ShellError::Unsupported)
        }
    }

    #[cfg(target_os = "linux")]
    fn open_terminal(&self, dir: &Path) -> Result<(), ShellError> {
        super::linux::open_terminal(dir)
    }

    fn run_in(&self, command_line: &str, dir: &Path) -> Result<(), ShellError> {
        #[cfg(target_os = "linux")]
        return super::linux::run_in(command_line, dir);
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (command_line, dir);
            Err(ShellError::Unsupported)
        }
    }

    fn run_program(&self, program: &Path, args: &OsStr) -> Result<(), ShellError> {
        #[cfg(target_os = "linux")]
        return super::linux::run_program(program, args);
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (program, args);
            Err(ShellError::Unsupported)
        }
    }

    fn run_with_files(&self, program: &Path, files: &[PathBuf]) -> Result<(), ShellError> {
        #[cfg(target_os = "linux")]
        return super::linux::run_with_files(program, files);
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (program, files);
            Err(ShellError::Unsupported)
        }
    }

    fn solid_state(&self, path: &Path) -> bool {
        #[cfg(target_os = "linux")]
        return super::linux::solid_state(path);
        #[cfg(not(target_os = "linux"))]
        {
            let _ = path;
            false
        }
    }

    fn set_autostart(&self, on: bool) -> Result<(), ShellError> {
        #[cfg(target_os = "linux")]
        return super::linux::takeover::set_autostart(on);
        #[cfg(not(target_os = "linux"))]
        {
            let _ = on;
            Ok(())
        }
    }

    fn set_start_menu(&self, on: bool) -> Result<(), ShellError> {
        #[cfg(target_os = "linux")]
        return super::linux::takeover::set_start_menu(on);
        #[cfg(not(target_os = "linux"))]
        {
            let _ = on;
            Ok(())
        }
    }

    fn decode_ansi(&self, bytes: &[u8]) -> String {
        String::from_utf8_lossy(bytes).into_owned()
    }
}

/// `time` as `YYYY-MM-DD HH:MM` in UTC; empty before 1970.
#[cfg_attr(
    target_os = "linux",
    expect(dead_code, reason = "Linux reads the local time zone")
)]
fn utc_text(time: SystemTime) -> String {
    let Some(secs) = time
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|since| i64::try_from(since.as_secs()).ok())
    else {
        return String::new();
    };
    let (year, month, day) = arke_core::time::civil_from_days(secs.div_euclid(86_400));
    let of_day = secs.rem_euclid(86_400);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}",
        of_day / 3600,
        of_day % 3600 / 60
    )
}
