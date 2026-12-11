//! [`Shell`] where Arke isn't ported: no places, system menus, icons or clipboard, and every
//! action the user asks for fails as unsupported. What the trait answers by default (most of
//! it: nothing found, or unsupported) stays as it is.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::shell::{
    ClipboardFiles, FileOp, OpOutcome, OpProgress, Place, SettledOp, Shell, ShellError, ShellMenu,
    Undo, WindowRef,
};

/// The operating system's shell, where Arke has none yet.
#[derive(Default)]
pub(crate) struct SystemShell;

impl Shell for SystemShell {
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
        return super::linux::spawn("xdg-open", [path.as_os_str()]);
        #[cfg(not(target_os = "linux"))]
        Err(ShellError::Unsupported)
    }

    /// `$VAR`, `${VAR}` and a leading `~` are expanded; unknown variables stay as written.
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

    fn set_clipboard_files(&self, _files: &ClipboardFiles) -> Result<u32, ShellError> {
        Err(ShellError::Unsupported)
    }

    fn clipboard_files(&self) -> Result<Option<(ClipboardFiles, u32)>, ShellError> {
        Ok(None)
    }

    fn clear_clipboard_if(&self, _seq: u32) {}

    fn clipboard_seq(&self) -> u32 {
        0
    }

    fn clipboard_has_files(&self) -> bool {
        false
    }

    fn is_local_disk(&self, path: &Path) -> bool {
        #[cfg(target_os = "linux")]
        return super::linux::is_local(path);
        #[cfg(not(target_os = "linux"))]
        false
    }

    fn is_fixed_disk(&self, path: &Path) -> bool {
        #[cfg(target_os = "linux")]
        return super::linux::is_local(path);
        #[cfg(not(target_os = "linux"))]
        false
    }

    fn file_icon(&self, _path: &Path, _size: u32) -> Option<arke_core::thumbs::Thumbnail> {
        None
    }

    fn shell_menu(
        &self,
        _paths: &[PathBuf],
        _background: bool,
        _extended: bool,
    ) -> Result<ShellMenu, ShellError> {
        Err(ShellError::Unsupported)
    }

    fn invoke_shell_menu(
        &self,
        _session: u64,
        _id: u32,
        _client_point: (i32, i32),
        _owner: Option<WindowRef>,
    ) -> Result<(), ShellError> {
        Err(ShellError::Unsupported)
    }

    fn release_shell_menu(&self, _session: u64) {}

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
        return super::linux::set_clipboard_text(text);
        #[cfg(not(target_os = "linux"))]
        {
            let _ = text;
            Err(ShellError::Unsupported)
        }
    }

    /// Opens the folder (or the item's folder) with the desktop's file manager.
    fn reveal_in_explorer(&self, path: &Path, select: bool) -> Result<(), ShellError> {
        #[cfg(target_os = "linux")]
        {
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

    #[cfg(target_os = "linux")]
    fn open_terminal(&self, dir: &Path) -> Result<(), ShellError> {
        super::linux::open_terminal(dir)
    }

    /// No ANSI code page here: the bytes are read as UTF-8.
    fn decode_ansi(&self, bytes: &[u8]) -> String {
        String::from_utf8_lossy(bytes).into_owned()
    }
}

/// `time` as `YYYY-MM-DD HH:MM` in UTC (the local time zone isn't read here, as in
/// `sys::clock`); empty before 1970.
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
