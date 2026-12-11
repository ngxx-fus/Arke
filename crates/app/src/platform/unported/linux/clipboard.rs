//! Linux clipboard integration for files (`x-special/gnome-copied-files` and `text/uri-list`),
//! PNG screenshots (`image/png`), and plain text (`UTF8_STRING` / `text/plain`), interoperable
//! with Thunar, GTK/XFCE/GNOME, KDE/Dolphin, CopyQ and Flameshot over X11 (`xclip`/`xsel`) and
//! Wayland (`wl-copy`/`wl-paste`).
//!
//! UI-thread format and sequence checks read atomics only and never spawn subprocesses; a
//! lightweight background watcher keeps those atomics in step with external clipboard changes.

use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
#[cfg(not(test))]
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
#[cfg(not(test))]
use std::time::Duration;

use crate::shell::{ClipboardData, ClipboardFiles, ShellError};

const GNOME_FILES_MIME: &str = "x-special/gnome-copied-files";
const URI_LIST_MIME: &str = "text/uri-list";
const KDE_CUT_MIME: &str = "application/x-kde-cutselection";
const PNG_MIME: &str = "image/png";

struct ClipboardCache {
    seq: AtomicU32,
    has_files: AtomicBool,
    has_data: AtomicBool,
    signature: parking_lot::Mutex<u64>,
}

static CACHE: ClipboardCache = ClipboardCache {
    seq: AtomicU32::new(1),
    has_files: AtomicBool::new(false),
    has_data: AtomicBool::new(false),
    signature: parking_lot::Mutex::new(0),
};

fn ensure_watcher() {
    #[cfg(not(test))]
    {
        static STARTED: OnceLock<()> = OnceLock::new();
        STARTED.get_or_init(|| {
            let _ = std::thread::Builder::new()
                .name("linux-clipboard-watch".into())
                .spawn(|| {
                    loop {
                        refresh_cache();
                        std::thread::sleep(Duration::from_millis(600));
                    }
                });
        });
    }
}

fn is_wayland() -> bool {
    std::env::var_os("WAYLAND_DISPLAY").is_some()
}

/// Encodes `path` as a `file:///...` URI the way GLib/Thunar does.
pub(crate) fn path_to_file_uri(path: &Path) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let bytes = path.as_os_str().as_bytes();
    let mut out = String::with_capacity(7 + bytes.len());
    out.push_str("file://");
    for &b in bytes {
        if b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'.' | b'_' | b'~') {
            out.push(char::from(b));
        } else {
            out.push('%');
            out.push(char::from(HEX[usize::from(b >> 4)]));
            out.push(char::from(HEX[usize::from(b & 0x0f)]));
        }
    }
    out
}

fn encode_gnome_files(files: &ClipboardFiles) -> String {
    let mut out = String::from(if files.cut { "cut" } else { "copy" });
    for path in &files.paths {
        out.push('\n');
        out.push_str(&path_to_file_uri(path));
    }
    out
}

fn parse_gnome_files(bytes: &[u8]) -> Option<ClipboardFiles> {
    let text = std::str::from_utf8(bytes).ok()?;
    let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
    let cut = match lines.next()? {
        "cut" => true,
        "copy" => false,
        _ => return None,
    };
    let paths: Vec<PathBuf> = lines.filter_map(crate::cli::file_uri_path).collect();
    (!paths.is_empty()).then_some(ClipboardFiles { paths, cut })
}

fn parse_uri_list(bytes: &[u8], cut: bool) -> Option<ClipboardFiles> {
    let text = std::str::from_utf8(bytes).ok()?;
    let paths: Vec<PathBuf> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .filter_map(crate::cli::file_uri_path)
        .collect();
    (!paths.is_empty()).then_some(ClipboardFiles { paths, cut })
}

fn list_targets() -> Vec<String> {
    let output = if is_wayland() {
        Command::new("wl-paste")
            .arg("--list-types")
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()
    } else {
        Command::new("xclip")
            .args(["-selection", "clipboard", "-t", "TARGETS", "-o"])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()
    };
    let Some(output) = output.filter(|o| o.status.success()) else {
        return Vec::new();
    };
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(|l| l.trim().to_owned())
        .filter(|l| !l.is_empty())
        .collect()
}

fn read_target(mime: &str) -> Option<Vec<u8>> {
    let output = if is_wayland() {
        Command::new("wl-paste")
            .args(["--no-newline", "--type", mime])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()
    } else {
        Command::new("xclip")
            .args(["-selection", "clipboard", "-t", mime, "-o"])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()
    };
    output.filter(|o| o.status.success()).map(|o| o.stdout)
}

fn read_plain_text() -> Option<String> {
    let bytes = if is_wayland() {
        read_target("text/plain;charset=utf-8").or_else(|| read_target("text/plain"))
    } else {
        read_target("UTF8_STRING")
            .or_else(|| read_target("text/plain;charset=utf-8"))
            .or_else(|| read_target("STRING"))
            .or_else(|| {
                Command::new("xsel")
                    .args(["--clipboard", "--output"])
                    .stdin(Stdio::null())
                    .stderr(Stdio::null())
                    .output()
                    .ok()
                    .filter(|o| o.status.success())
                    .map(|o| o.stdout)
            })
    }?;
    String::from_utf8(bytes).ok().filter(|s| !s.is_empty())
}

fn write_target(mime: Option<&str>, bytes: &[u8]) -> Result<(), ShellError> {
    if is_wayland() {
        let mut cmd = Command::new("wl-copy");
        if let Some(m) = mime {
            cmd.args(["--type", m]);
        }
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(ShellError::Io)?;
        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(bytes)?;
        }
        let _ = child.wait();
        return Ok(());
    }

    let mut xclip_args = vec!["-selection", "clipboard"];
    if let Some(m) = mime {
        xclip_args.extend(["-t", m]);
    }
    match Command::new("xclip")
        .args(&xclip_args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(mut child) => {
            if let Some(mut stdin) = child.stdin.take() {
                stdin.write_all(bytes)?;
            }
            let _ = child.wait();
            return Ok(());
        }
        Err(e) if mime.is_some() => return Err(ShellError::Io(e)),
        Err(_) => {}
    }

    let mut child = Command::new("xsel")
        .args(["--clipboard", "--input"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(ShellError::Io)?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(bytes)?;
    }
    let _ = child.wait();
    Ok(())
}

#[cfg(not(test))]
fn targets_have_files(targets: &[String]) -> bool {
    targets
        .iter()
        .any(|t| t == GNOME_FILES_MIME || t == URI_LIST_MIME)
}

#[cfg(not(test))]
fn targets_have_data(targets: &[String]) -> bool {
    targets.iter().any(|t| {
        matches!(
            t.as_str(),
            PNG_MIME | "UTF8_STRING" | "STRING" | "text/plain" | "text/plain;charset=utf-8"
        )
    })
}

fn fingerprint(targets: &[String], sample: &[u8]) -> u64 {
    let mut buf = Vec::with_capacity(sample.len() + 64);
    for t in targets {
        buf.extend_from_slice(t.as_bytes());
        buf.push(b'\n');
    }
    buf.push(0);
    buf.extend_from_slice(sample);
    arke_core::hash::fnv1a(&buf)
}

fn note_change(has_files: bool, has_data: bool, sig: u64) -> u32 {
    CACHE.has_files.store(has_files, Ordering::Release);
    CACHE.has_data.store(has_data, Ordering::Release);
    let mut guard = CACHE.signature.lock();
    if *guard != sig {
        *guard = sig;
        drop(guard);
        CACHE.seq.fetch_add(1, Ordering::AcqRel) + 1
    } else {
        drop(guard);
        CACHE.seq.load(Ordering::Acquire)
    }
}

#[cfg(not(test))]
fn refresh_cache() {
    let targets = list_targets();
    let has_files = targets_have_files(&targets);
    let has_data = !has_files && targets_have_data(&targets);
    let sample = if targets.iter().any(|t| t == GNOME_FILES_MIME) {
        read_target(GNOME_FILES_MIME).unwrap_or_default()
    } else if targets.iter().any(|t| t == URI_LIST_MIME) {
        read_target(URI_LIST_MIME).unwrap_or_default()
    } else {
        Vec::new()
    };
    let sig = fingerprint(&targets, &sample);
    let _ = note_change(has_files, has_data, sig);
}

/// Puts `files` on the clipboard as `x-special/gnome-copied-files`, interoperable with Thunar.
pub(crate) fn set_files(files: &ClipboardFiles) -> Result<u32, ShellError> {
    if files.paths.is_empty() {
        return Err(ShellError::ClipboardEmpty);
    }
    let payload = encode_gnome_files(files);
    write_target(Some(GNOME_FILES_MIME), payload.as_bytes())?;
    let targets = vec![GNOME_FILES_MIME.to_owned()];
    let sig = fingerprint(&targets, payload.as_bytes());
    CACHE.has_files.store(true, Ordering::Release);
    CACHE.has_data.store(false, Ordering::Release);
    *CACHE.signature.lock() = sig;
    Ok(CACHE.seq.fetch_add(1, Ordering::AcqRel) + 1)
}

/// Reads files copied or cut in Arke, Thunar, GTK apps, KDE/Dolphin or CopyQ.
pub(crate) fn get_files() -> Result<Option<(ClipboardFiles, u32)>, ShellError> {
    let targets = list_targets();
    if targets.iter().any(|t| t == GNOME_FILES_MIME)
        && let Some(raw) = read_target(GNOME_FILES_MIME)
        && let Some(files) = parse_gnome_files(&raw)
    {
        let seq = note_change(true, false, fingerprint(&targets, &raw));
        return Ok(Some((files, seq)));
    }
    if targets.iter().any(|t| t == URI_LIST_MIME)
        && let Some(raw) = read_target(URI_LIST_MIME)
    {
        let kde_cut = targets.iter().any(|t| t == KDE_CUT_MIME)
            && read_target(KDE_CUT_MIME).is_some_and(|b| b.first().copied() == Some(b'1'));
        if let Some(files) = parse_uri_list(&raw, kde_cut) {
            let seq = note_change(true, false, fingerprint(&targets, &raw));
            return Ok(Some((files, seq)));
        }
    }
    Ok(None)
}

/// Puts plain `text` on the clipboard and updates the cached state.
pub(crate) fn set_text(text: &str) -> Result<(), ShellError> {
    write_target(None, text.as_bytes())?;
    CACHE.has_files.store(false, Ordering::Release);
    CACHE.has_data.store(!text.is_empty(), Ordering::Release);
    *CACHE.signature.lock() = arke_core::hash::fnv1a(text.as_bytes());
    let _ = CACHE.seq.fetch_add(1, Ordering::AcqRel);
    Ok(())
}

/// Clears the clipboard after a cut-and-paste when `seq` is still current.
pub(crate) fn clear_if(expected: u32) {
    if CACHE.seq.load(Ordering::Acquire) != expected {
        return;
    }
    if is_wayland() {
        let _ = Command::new("wl-copy")
            .arg("--clear")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    } else {
        let _ = write_target(None, b"");
    }
    CACHE.has_files.store(false, Ordering::Release);
    CACHE.has_data.store(false, Ordering::Release);
    *CACHE.signature.lock() = 0;
    let _ = CACHE.seq.fetch_add(1, Ordering::AcqRel);
}

/// Current clipboard sequence number (UI-thread safe).
pub(crate) fn seq() -> u32 {
    ensure_watcher();
    CACHE.seq.load(Ordering::Acquire)
}

/// Whether the clipboard currently holds file URIs (UI-thread safe).
pub(crate) fn has_files() -> bool {
    ensure_watcher();
    CACHE.has_files.load(Ordering::Acquire)
}

/// Whether the clipboard currently holds a PNG image or plain text (UI-thread safe).
pub(crate) fn has_data() -> bool {
    ensure_watcher();
    CACHE.has_data.load(Ordering::Acquire)
}

/// Reads a PNG image or plain text from the clipboard when no files are copied.
pub(crate) fn get_data() -> Result<Option<ClipboardData>, ShellError> {
    let targets = list_targets();
    if targets.iter().any(|t| t == PNG_MIME)
        && let Some(png) = read_target(PNG_MIME)
        && png.starts_with(b"\x89PNG\r\n\x1a\n")
    {
        return Ok(Some(ClipboardData::Png(png)));
    }
    if let Some(text) = read_plain_text() {
        return Ok(Some(ClipboardData::Text(text)));
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gnome_copied_files_round_trip_preserves_cut_spaces_and_unicode() {
        let original = ClipboardFiles {
            paths: vec![
                PathBuf::from("/home/fus/Tài liệu/báo cáo #1.pdf"),
                PathBuf::from("/tmp/100% done.txt"),
            ],
            cut: true,
        };
        let wire = encode_gnome_files(&original);
        assert!(wire.starts_with("cut\nfile:///home/fus/"));
        assert_eq!(parse_gnome_files(wire.as_bytes()), Some(original));
    }

    #[test]
    fn uri_list_skips_comments_and_respects_cut_flag() {
        let raw = b"# comment\r\nfile:///home/fus/Downloads/a%20b.zip\r\nhttps://example.com\r\n";
        let parsed = parse_uri_list(raw, false).unwrap();
        assert!(!parsed.cut);
        assert_eq!(parsed.paths, [PathBuf::from("/home/fus/Downloads/a b.zip")]);
    }
}
