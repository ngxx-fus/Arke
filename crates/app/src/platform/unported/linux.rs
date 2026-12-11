//! The Linux pieces the stand-in shell uses: XDG folders, mounted disks, the local time zone,
//! and launching through `xdg-open`.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::shell::{KnownFolder, Place, PlaceKind, ShellError};

pub(super) mod file_ops;

fn home() -> PathBuf {
    std::env::var_os("HOME").map_or_else(|| PathBuf::from("/"), PathBuf::from)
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

/// Home, the XDG folders that exist, the root file system and mounted removable or extra disks.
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
            mount.file_name().map_or_else(
                || mount.display().to_string(),
                |n| n.to_string_lossy().into_owned(),
            )
        };
        let space = space(&mount);
        out.push(Place {
            label,
            path: mount,
            kind: PlaceKind::Drive { remote, space },
        });
    }
    out
}

const NETWORK_FS: [&str; 7] = [
    "nfs",
    "nfs4",
    "cifs",
    "smb3",
    "sshfs",
    "fuse.sshfs",
    "davfs",
];

/// The root, and what is mounted under `/media`, `/run/media`, `/mnt` or the home folder, as
/// (mount point, is on the network).
fn mounts() -> Vec<(PathBuf, bool)> {
    let text = std::fs::read_to_string("/proc/self/mounts").unwrap_or_default();
    let home = home();
    let mut out: Vec<(PathBuf, bool)> = Vec::new();
    for line in text.lines() {
        let mut fields = line.split_whitespace();
        let (Some(_dev), Some(dir), Some(fs)) = (fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        // /proc/mounts escapes spaces and tabs as octal.
        let dir = PathBuf::from(
            dir.replace("\\040", " ")
                .replace("\\011", "\t")
                .replace("\\134", "\\"),
        );
        let shown = dir == Path::new("/")
            || ["/media", "/run/media", "/mnt"]
                .iter()
                .any(|p| dir.starts_with(p) && dir != Path::new(p))
            || (dir.starts_with(&home) && dir != home && !fs.starts_with("fuse.portal"));
        if shown && !out.iter().any(|(d, _)| *d == dir) {
            out.push((dir, NETWORK_FS.contains(&fs)));
        }
    }
    out
}

/// Whether `path` is on a local (not network) file system.
pub(crate) fn is_local(path: &Path) -> bool {
    let text = std::fs::read_to_string("/proc/self/mounts").unwrap_or_default();
    let best = text
        .lines()
        .filter_map(|line| {
            let mut f = line.split_whitespace();
            let (_, dir, fs) = (f.next()?, f.next()?, f.next()?);
            path.starts_with(dir).then_some((dir.len(), fs))
        })
        .max_by_key(|(len, _)| *len);
    best.is_none_or(|(_, fs)| !NETWORK_FS.contains(&fs))
}

/// (free, total) bytes of the file system holding `path`.
pub(crate) fn space(path: &Path) -> Option<(u64, u64)> {
    use std::os::unix::ffi::OsStrExt;
    let c = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut st = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: `c` is a valid NUL-terminated string and `st` is large enough for the result.
    if unsafe { libc::statvfs(c.as_ptr(), st.as_mut_ptr()) } != 0 {
        return None;
    }
    // SAFETY: statvfs returned 0, so it filled `st`.
    let st = unsafe { st.assume_init() };
    let unit = st.f_frsize;
    Some((st.f_bavail * unit, st.f_blocks * unit))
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

/// Opens a terminal in `dir`: `$TERMINAL`, else the first common one found.
pub(crate) fn open_terminal(dir: &Path) -> Result<(), ShellError> {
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

/// Puts `text` on the clipboard through `xclip`, `xsel` or `wl-copy`.
pub(crate) fn set_clipboard_text(text: &str) -> Result<(), ShellError> {
    use std::io::Write;
    let tools: [(&str, &[&str]); 3] = [
        ("wl-copy", &[]),
        ("xclip", &["-selection", "clipboard"]),
        ("xsel", &["--clipboard", "--input"]),
    ];
    let wayland = std::env::var_os("WAYLAND_DISPLAY").is_some();
    let mut last = ShellError::Unsupported;
    for (tool, args) in tools {
        if (tool == "wl-copy") != wayland {
            continue;
        }
        match Command::new(tool)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(mut child) => {
                if let Some(mut stdin) = child.stdin.take() {
                    stdin.write_all(text.as_bytes())?;
                }
                return Ok(());
            }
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

/// `time` in the local time zone as [year, month, day, hour, minute, second].
pub(crate) fn local_parts(time: SystemTime) -> Option<[u16; 6]> {
    let secs = libc::time_t::try_from(time.duration_since(UNIX_EPOCH).ok()?.as_secs()).ok()?;
    let mut tm = std::mem::MaybeUninit::<libc::tm>::uninit();
    // SAFETY: both pointers are valid; localtime_r is the thread-safe variant.
    if unsafe { libc::localtime_r(&raw const secs, tm.as_mut_ptr()) }.is_null() {
        return None;
    }
    // SAFETY: localtime_r succeeded, so it filled `tm`.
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
    // SAFETY: a null pointer asks time() only to return the value.
    let now = unsafe { libc::time(std::ptr::null_mut()) };
    // SAFETY: both pointers are valid.
    if unsafe { libc::localtime_r(&raw const now, tm.as_mut_ptr()) }.is_null() {
        return 0;
    }
    // SAFETY: localtime_r succeeded.
    i64::from(unsafe { tm.assume_init() }.tm_gmtoff)
}
