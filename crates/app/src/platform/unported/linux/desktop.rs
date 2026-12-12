//! Linux XDG desktop integration: MIME queries, `.desktop` "Open With" apps and icons,
//! `~/Templates` document templates, and context-menu actions including Thunar Custom Actions
//! (`~/.config/Thunar/uca.xml`), executable bit toggling, and symbolic link creation.

use std::collections::HashMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

use arke_core::filetype::{FileKind, kind_for_extension};
use arke_core::thumbs::Thumbnail;
use quick_xml::Reader;
use quick_xml::events::{BytesRef, Event};

use super::clipboard::path_to_file_uri;
use super::{config_home, create_shortcuts, data_home, home, split_words};
use crate::shell::{
    NewFill, NewType, NewTypes, ShellError, ShellMenu, ShellMenuEntry, TypeApp, tidy_separators,
};

const ARKE_DESKTOP_ID: &str = "arke.desktop";

// ─── MIME & XDG `.desktop` applications ("Open With")

/// Queries the XDG MIME type of `path`.
pub(crate) fn query_mime(path: &Path) -> Option<String> {
    if path.is_dir() {
        return Some("inode/directory".to_owned());
    }
    if let Ok(out) = Command::new("xdg-mime")
        .args(["query", "filetype"])
        .arg(path)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        && out.status.success()
    {
        let mime = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        if !mime.is_empty() {
            return Some(mime);
        }
    }
    mime_from_extension(path)
}

fn mime_from_extension(path: &Path) -> Option<String> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    Some(
        match ext.as_str() {
            "txt" | "log" | "md" => "text/plain",
            "rs" | "py" | "js" | "ts" | "c" | "cpp" | "h" | "sh" | "toml" | "yaml" | "yml"
            | "json" => "text/plain",
            "html" | "htm" => "text/html",
            "pdf" => "application/pdf",
            "png" => "image/png",
            "jpg" | "jpeg" => "image/jpeg",
            "gif" => "image/gif",
            "webp" => "image/webp",
            "svg" => "image/svg+xml",
            "mp4" | "mkv" | "webm" => "video/mp4",
            "mp3" | "flac" | "ogg" | "wav" => "audio/mpeg",
            "zip" => "application/zip",
            _ => return None,
        }
        .to_owned(),
    )
}

/// Queries `xdg-mime query default <mime>`.
pub(crate) fn default_desktop_id(mime: &str) -> Option<String> {
    let out = Command::new("xdg-mime")
        .args(["query", "default", mime])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let id = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    (!id.is_empty()).then_some(id)
}

/// Friendly name of the default application for `path` (shown in Properties).
pub(crate) fn default_app(path: &Path) -> Option<String> {
    let mime = query_mime(path)?;
    let id = default_desktop_id(&mime)?;
    let entry = find_desktop_entry(&id)?;
    Some(entry.name)
}

/// Whether `path` (a file) is configured to open with Arke itself (#913).
pub(crate) fn opens_with_arke(path: &Path) -> bool {
    if path.is_dir() {
        return false;
    }
    query_mime(path)
        .and_then(|m| default_desktop_id(&m))
        .is_some_and(|id| id.eq_ignore_ascii_case(ARKE_DESKTOP_ID))
}

/// Opens a chooser for the application used to open `path` on Linux.
pub(crate) fn choose_app(
    path: &Path,
    _owner: Option<crate::shell::WindowRef>,
) -> Result<(), ShellError> {
    // perl-file-mimeinfo's `mimeopen -a` is the only commonly available command whose explicit
    // mode asks the user which associated application to use.
    if Command::new("mimeopen")
        .arg("-a")
        .arg(path)
        .status()
        .is_ok_and(|status| status.success())
    {
        return Ok(());
    }

    // Fall back to the desktop's standard URI opener. It has no way to guarantee a chooser, but
    // gives a useful native open-app flow rather than silently returning Unsupported.
    let status = Command::new("xdg-open")
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|e| ShellError::Io(e))?;
    if status.success() {
        Ok(())
    } else {
        Err(ShellError::Unsupported)
    }
}

/// Lists installed XDG applications associated with `path`'s MIME type for "Open with".
pub(crate) fn type_apps(path: &Path, icon_px: u32) -> Vec<TypeApp> {
    let Some(mime) = query_mime(path) else {
        return Vec::new();
    };
    let mut ids = associated_desktop_ids(&mime);
    if mime.starts_with("text/") && mime != "text/plain" {
        for extra in associated_desktop_ids("text/plain") {
            if !ids.contains(&extra) {
                ids.push(extra);
            }
        }
    }
    let mut apps = Vec::new();
    for id in ids {
        if id.eq_ignore_ascii_case(ARKE_DESKTOP_ID) {
            continue;
        }
        let Some(entry) = find_desktop_entry(&id) else {
            continue;
        };
        if entry.no_display || entry.hidden {
            continue;
        }
        let icon = if icon_px > 0 {
            entry
                .icon
                .as_deref()
                .and_then(|name| load_xdg_icon(name, icon_px))
        } else {
            None
        };
        if !apps.iter().any(|a: &TypeApp| a.name == entry.name) {
            apps.push(TypeApp {
                id,
                name: entry.name,
                icon,
            });
        }
    }
    apps
}

/// Opens `path` with the `.desktop` entry named `id` (or an executable path).
pub(crate) fn open_with_type_app(path: &Path, id: &str) -> Result<bool, ShellError> {
    if let Some(entry) = find_desktop_entry(id) {
        launch_entry(&entry, &[path.to_path_buf()])?;
        return Ok(true);
    }
    let as_path = Path::new(id);
    if as_path.is_absolute() && as_path.exists() {
        super::run_with_files(as_path, &[path.to_path_buf()])?;
        return Ok(true);
    }
    Ok(false)
}

/// Launches a `.desktop` file on disk with `files`.
pub(crate) fn launch_desktop_file(
    desktop_file: &Path,
    files: &[PathBuf],
) -> Result<(), ShellError> {
    let text = std::fs::read_to_string(desktop_file)?;
    let entry = parse_desktop_entry(&text, desktop_file).ok_or(ShellError::Unsupported)?;
    launch_entry(&entry, files)
}

#[derive(Clone, Debug)]
struct DesktopEntry {
    path: PathBuf,
    name: String,
    exec: String,
    icon: Option<String>,
    terminal: bool,
    no_display: bool,
    hidden: bool,
}

fn xdg_data_dirs() -> Vec<PathBuf> {
    let mut dirs = vec![data_home()];
    let sys =
        std::env::var("XDG_DATA_DIRS").unwrap_or_else(|_| "/usr/local/share:/usr/share".to_owned());
    for part in sys.split(':').filter(|s| !s.is_empty()) {
        let p = PathBuf::from(part);
        if !dirs.contains(&p) {
            dirs.push(p);
        }
    }
    dirs
}

fn associated_desktop_ids(mime: &str) -> Vec<String> {
    let mut added = Vec::new();
    let mut removed = Vec::new();
    if let Some(def) = default_desktop_id(mime) {
        added.push(def);
    }
    let mut lists = vec![
        config_home().join("mimeapps.list"),
        PathBuf::from("/etc/xdg/mimeapps.list"),
    ];
    for dir in xdg_data_dirs() {
        lists.push(dir.join("applications/mimeapps.list"));
        lists.push(dir.join("applications/mimeinfo.cache"));
    }
    for file in lists {
        let Ok(text) = std::fs::read_to_string(&file) else {
            continue;
        };
        collect_mime_ids(&text, mime, &mut added, &mut removed);
    }
    added.retain(|id| !removed.contains(id));
    added
}

fn collect_mime_ids(text: &str, mime: &str, added: &mut Vec<String>, removed: &mut Vec<String>) {
    let mut section = "";
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(sec) = line.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            section = sec;
            continue;
        }
        let Some((key, val)) = line.split_once('=') else {
            continue;
        };
        if key.trim() != mime {
            continue;
        }
        for id in val.split(';').map(str::trim).filter(|s| !s.is_empty()) {
            if section == "Removed Associations" {
                if !removed.iter().any(|r| r == id) {
                    removed.push(id.to_owned());
                }
            } else if matches!(
                section,
                "Default Applications" | "Added Associations" | "MIME Cache"
            ) && !added.iter().any(|a| a == id)
            {
                added.push(id.to_owned());
            }
        }
    }
}

fn find_desktop_entry(id: &str) -> Option<DesktopEntry> {
    for dir in xdg_data_dirs() {
        let apps = dir.join("applications");
        let direct = apps.join(id);
        if let Ok(text) = std::fs::read_to_string(&direct)
            && let Some(entry) = parse_desktop_entry(&text, &direct)
        {
            return Some(entry);
        }
        if let Some((vendor, rest)) = id.split_once('-') {
            let sub = apps.join(vendor).join(rest);
            if let Ok(text) = std::fs::read_to_string(&sub)
                && let Some(entry) = parse_desktop_entry(&text, &sub)
            {
                return Some(entry);
            }
        }
    }
    None
}

fn parse_desktop_entry(text: &str, path: &Path) -> Option<DesktopEntry> {
    let lang = super::ui_locale();
    let lang_key = format!("Name[{lang}]");
    let mut in_entry = false;
    let mut name: Option<String> = None;
    let mut localized_name: Option<String> = None;
    let mut exec: Option<String> = None;
    let mut icon: Option<String> = None;
    let mut terminal = false;
    let mut no_display = false;
    let mut hidden = false;

    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') {
            in_entry = line == "[Desktop Entry]";
            continue;
        }
        if !in_entry {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let (k, v) = (k.trim(), v.trim());
        match k {
            "Name" => name = Some(v.to_owned()),
            _ if k == lang_key => localized_name = Some(v.to_owned()),
            "Exec" => exec = Some(v.to_owned()),
            "Icon" if !v.is_empty() => icon = Some(v.to_owned()),
            "Terminal" => terminal = v.eq_ignore_ascii_case("true"),
            "NoDisplay" => no_display = v.eq_ignore_ascii_case("true"),
            "Hidden" => hidden = v.eq_ignore_ascii_case("true"),
            _ => {}
        }
    }
    Some(DesktopEntry {
        path: path.to_path_buf(),
        name: localized_name.or(name)?,
        exec: exec?,
        icon,
        terminal,
        no_display,
        hidden,
    })
}

fn launch_entry(entry: &DesktopEntry, files: &[PathBuf]) -> Result<(), ShellError> {
    let argv = expand_desktop_exec(&entry.exec, entry, files);
    let Some((prog, args)) = argv.split_first() else {
        return Err(ShellError::Unsupported);
    };
    let cwd = files.first().and_then(|f| {
        if f.is_dir() {
            Some(f.as_path())
        } else {
            f.parent()
        }
    });
    if entry.terminal {
        for term in std::env::var("TERMINAL").into_iter().chain(
            [
                "x-terminal-emulator",
                "alacritty",
                "kitty",
                "xfce4-terminal",
                "xterm",
            ]
            .map(str::to_owned),
        ) {
            let mut cmd = Command::new(&term);
            cmd.arg("-e")
                .arg(prog)
                .args(args)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            if let Some(dir) = cwd {
                cmd.current_dir(dir);
            }
            if cmd.spawn().is_ok() {
                return Ok(());
            }
        }
    }
    let mut cmd = Command::new(prog);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    cmd.spawn().map(drop).map_err(ShellError::Io)
}

fn expand_desktop_exec(exec: &str, entry: &DesktopEntry, files: &[PathBuf]) -> Vec<String> {
    let tokens = split_words(exec);
    let mut out = Vec::with_capacity(tokens.len() + files.len());
    let mut used_files = false;
    for tok in tokens {
        match tok.as_str() {
            "%f" => {
                used_files = true;
                if let Some(first) = files.first() {
                    out.push(first.to_string_lossy().into_owned());
                }
            }
            "%F" => {
                used_files = true;
                for f in files {
                    out.push(f.to_string_lossy().into_owned());
                }
            }
            "%u" => {
                used_files = true;
                if let Some(first) = files.first() {
                    out.push(path_to_file_uri(first));
                }
            }
            "%U" => {
                used_files = true;
                for f in files {
                    out.push(path_to_file_uri(f));
                }
            }
            "%i" => {
                if let Some(icon) = &entry.icon {
                    out.push("--icon".to_owned());
                    out.push(icon.clone());
                }
            }
            "%c" => out.push(entry.name.clone()),
            "%k" => out.push(entry.path.to_string_lossy().into_owned()),
            "%d" | "%D" | "%n" | "%N" | "%v" | "%m" => {}
            _ => {
                let mut replaced = String::with_capacity(tok.len());
                let mut chars = tok.chars().peekable();
                while let Some(c) = chars.next() {
                    if c == '%' {
                        match chars.peek().copied() {
                            Some('%') => {
                                chars.next();
                                replaced.push('%');
                            }
                            Some('f') => {
                                chars.next();
                                used_files = true;
                                if let Some(first) = files.first() {
                                    replaced.push_str(&first.to_string_lossy());
                                }
                            }
                            Some('u') => {
                                chars.next();
                                used_files = true;
                                if let Some(first) = files.first() {
                                    replaced.push_str(&path_to_file_uri(first));
                                }
                            }
                            Some('c') => {
                                chars.next();
                                replaced.push_str(&entry.name);
                            }
                            Some('k') => {
                                chars.next();
                                replaced.push_str(&entry.path.to_string_lossy());
                            }
                            Some(_) => {
                                chars.next();
                            }
                            None => replaced.push('%'),
                        }
                    } else {
                        replaced.push(c);
                    }
                }
                if !replaced.is_empty() {
                    out.push(replaced);
                }
            }
        }
    }
    if !used_files {
        for f in files {
            out.push(f.to_string_lossy().into_owned());
        }
    }
    out
}

fn load_xdg_icon(icon_name: &str, px: u32) -> Option<Thumbnail> {
    let icon_path = resolve_icon_png(icon_name)?;
    let bytes = std::fs::read(&icon_path).ok()?;
    let img = image::load_from_memory(&bytes).ok()?;
    let side = px.clamp(16, 128);
    let resized = img.resize(side, side, image::imageops::FilterType::Triangle);
    let rgba = resized.to_rgba8();
    let (width, height) = rgba.dimensions();
    Some(Thumbnail {
        width,
        height,
        rgba: rgba.into_raw(),
    })
}

fn resolve_icon_png(name: &str) -> Option<PathBuf> {
    let direct = Path::new(name);
    if direct.is_absolute()
        && direct
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("png") || e.eq_ignore_ascii_case("ico"))
        && direct.is_file()
    {
        return Some(direct.to_path_buf());
    }
    let stem = name.strip_suffix(".png").unwrap_or(name);
    for root in xdg_data_dirs() {
        for theme in ["hicolor", "Adwaita", "Papirus", "breeze"] {
            for size in ["48x48", "32x32", "64x64", "128x128", "24x24", "16x16"] {
                let candidate = root
                    .join("icons")
                    .join(theme)
                    .join(size)
                    .join("apps")
                    .join(format!("{stem}.png"));
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }
    let pixmap = PathBuf::from(format!("/usr/share/pixmaps/{stem}.png"));
    pixmap.is_file().then_some(pixmap)
}

// ─── `~/Templates` (`XDG_TEMPLATES_DIR`) for the "New" menu

fn templates_dir() -> PathBuf {
    let cfg = config_home().join("user-dirs.dirs");
    if let Ok(text) = std::fs::read_to_string(&cfg) {
        for line in text.lines() {
            if let Some(val) = line.trim().strip_prefix("XDG_TEMPLATES_DIR=") {
                let val = val.trim().trim_matches('"');
                let dir = match val.strip_prefix("$HOME") {
                    Some(rest) => home().join(rest.trim_start_matches('/')),
                    None => PathBuf::from(val),
                };
                if dir != home() {
                    return dir;
                }
            }
        }
    }
    home().join("Templates")
}

/// Scans `~/Templates` (`XDG_TEMPLATES_DIR`) so files placed there show under "New", as in Thunar.
pub(crate) fn new_file_types() -> NewTypes {
    let dir = templates_dir();
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return NewTypes::default();
    };
    let mut types = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        let ext = Path::new(&name)
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| format!(".{}", e.to_ascii_lowercase()))
            .unwrap_or_default();
        let stem = Path::new(&name)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or(&name)
            .to_owned();
        if stem.is_empty() {
            continue;
        }
        types.push(NewType {
            ext,
            label: stem.clone(),
            item_name: Some(stem),
            fill: NewFill::Template(path),
            rename: true,
            icon: None,
        });
    }
    types.sort_by(|a, b| a.label.cmp(&b.label));
    NewTypes {
        types,
        shortcut: None,
    }
}

/// Populates a newly created file at `path` from its template or initial bytes.
pub(crate) fn fill_new_file(path: &Path, fill: &NewFill) -> Result<(), ShellError> {
    match fill {
        NewFill::Empty => Ok(()),
        NewFill::Template(template) => {
            std::fs::copy(template, path)?;
            Ok(())
        }
        NewFill::Data(bytes) => {
            std::fs::write(path, bytes)?;
            Ok(())
        }
        NewFill::Command(cmd) => {
            let line = arke_platform::shell_new::command_for(cmd, path);
            let dir = path.parent().unwrap_or_else(|| Path::new("/"));
            super::run_in(&line, dir)
        }
    }
}

// ─── Linux Context Menu ("More options"): Thunar Custom Actions (`uca.xml`) + file actions

#[derive(Clone, Debug)]
enum MenuAction {
    OpenTerminal {
        dir: PathBuf,
    },
    ThunarCommand {
        command: String,
        paths: Vec<PathBuf>,
        working_dir: PathBuf,
    },
    ToggleExecutable {
        path: PathBuf,
        make_exec: bool,
    },
    MakeSymlinks {
        paths: Vec<PathBuf>,
        dest: PathBuf,
    },
}

fn program_exists_on_path(prog: &str) -> bool {
    let expanded = super::expand_env(prog);
    let path = Path::new(&expanded);
    if path.components().count() > 1 {
        return path.is_file();
    }
    std::env::var_os("PATH")
        .is_some_and(|paths| std::env::split_paths(&paths).any(|dir| dir.join(path).is_file()))
}

static NEXT_SESSION: AtomicU64 = AtomicU64::new(1);
static SESSIONS: parking_lot::Mutex<Option<HashMap<u64, HashMap<u32, MenuAction>>>> =
    parking_lot::Mutex::new(None);

/// Builds the Linux shell menu ("Show more options") for `paths`: Thunar Custom Actions from
/// `~/.config/Thunar/uca.xml` plus Linux-specific file actions (executable toggle, Make Link).
pub(crate) fn shell_menu(
    paths: &[PathBuf],
    background: bool,
    _extended: bool,
) -> Result<ShellMenu, ShellError> {
    let session = NEXT_SESSION.fetch_add(1, Ordering::Relaxed);
    let mut next_id: u32 = 1;
    let mut actions: HashMap<u32, MenuAction> = HashMap::new();
    let mut entries: Vec<ShellMenuEntry> = Vec::new();
    let mut submenus: Vec<(String, Vec<ShellMenuEntry>)> = Vec::new();

    let working_dir = if background {
        paths.first().cloned().unwrap_or_else(home)
    } else {
        paths
            .first()
            .and_then(|p| p.parent().map(Path::to_path_buf))
            .unwrap_or_else(home)
    };

    // 1. Thunar Custom Actions (`~/.config/Thunar/uca.xml`)
    for uca in load_thunar_uca() {
        if !uca.matches(paths, background) {
            continue;
        }
        let id = next_id;
        next_id += 1;
        let icon = uca.icon.as_deref().and_then(|name| load_xdg_icon(name, 24));
        let is_open_terminal_here = uca.name.trim().eq_ignore_ascii_case("Open Terminal Here");
        let uca_prog_missing = split_words(&uca.command)
            .first()
            .is_none_or(|prog| !program_exists_on_path(prog));
        let menu_action =
            if is_open_terminal_here && (super::has_configured_terminal() || uca_prog_missing) {
                let dir = paths
                    .first()
                    .filter(|p| p.is_dir())
                    .cloned()
                    .unwrap_or_else(|| working_dir.clone());
                MenuAction::OpenTerminal { dir }
            } else {
                MenuAction::ThunarCommand {
                    command: uca.command,
                    paths: paths.to_vec(),
                    working_dir: working_dir.clone(),
                }
            };
        actions.insert(id, menu_action);
        let item = ShellMenuEntry::Item {
            id,
            verb: None,
            label: uca.name,
            access: None,
            enabled: true,
            checked: false,
            default: false,
            icon,
        };
        match uca.submenu.filter(|s| !s.trim().is_empty()) {
            Some(sub_name) => {
                if let Some((_, children)) = submenus.iter_mut().find(|(n, _)| *n == sub_name) {
                    children.push(item);
                } else {
                    submenus.push((sub_name, vec![item]));
                }
            }
            None => entries.push(item),
        }
    }

    for (label, children) in submenus {
        entries.push(ShellMenuEntry::Submenu {
            label,
            access: None,
            enabled: true,
            icon: None,
            children,
            lazy: None,
        });
    }

    // 2. Built-in Linux actions (Make Executable / Remove Executable, Make Link)
    if !background && !paths.is_empty() {
        entries.push(ShellMenuEntry::Separator);
        if let [only] = paths
            && let Ok(meta) = std::fs::symlink_metadata(only)
            && meta.is_file()
        {
            let mode = meta.permissions().mode();
            let is_exec = (mode & 0o111) != 0;
            let id = next_id;
            next_id += 1;
            actions.insert(
                id,
                MenuAction::ToggleExecutable {
                    path: only.clone(),
                    make_exec: !is_exec,
                },
            );
            entries.push(ShellMenuEntry::Item {
                id,
                verb: None,
                label: if is_exec {
                    "Remove Executable Permission".to_owned()
                } else {
                    "Make Executable".to_owned()
                },
                access: None,
                enabled: true,
                checked: is_exec,
                default: false,
                icon: None,
            });
        }

        let id = next_id;
        actions.insert(
            id,
            MenuAction::MakeSymlinks {
                paths: paths.to_vec(),
                dest: working_dir,
            },
        );
        entries.push(ShellMenuEntry::Item {
            id,
            verb: None,
            label: "Make Link".to_owned(),
            access: None,
            enabled: true,
            checked: false,
            default: false,
            icon: None,
        });
    }

    let entries = tidy_separators(entries);
    if !actions.is_empty() {
        let mut map = SESSIONS.lock();
        let sessions = map.get_or_insert_with(HashMap::new);
        if sessions.len() > 32
            && let Some(&oldest) = sessions.keys().min()
        {
            sessions.remove(&oldest);
        }
        sessions.insert(session, actions);
    }

    Ok(ShellMenu {
        session,
        entries,
        partial: false,
        filling: Vec::new(),
    })
}

/// Runs entry `id` from `session` and releases the session.
pub(crate) fn invoke_shell_menu(session: u64, id: u32) -> Result<(), ShellError> {
    let action = {
        let mut guard = SESSIONS.lock();
        let Some(sessions) = guard.as_mut() else {
            return Err(ShellError::MenuExpired);
        };
        let Some(mut entries) = sessions.remove(&session) else {
            return Err(ShellError::MenuExpired);
        };
        entries.remove(&id).ok_or(ShellError::MenuExpired)?
    };
    match action {
        MenuAction::OpenTerminal { dir } => super::open_terminal(&dir),
        MenuAction::ThunarCommand {
            command,
            paths,
            working_dir,
        } => {
            let expanded = expand_uca_command(&command, &paths);
            Command::new("sh")
                .args(["-c", &expanded])
                .current_dir(&working_dir)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .map(drop)
                .map_err(ShellError::Io)
        }
        MenuAction::ToggleExecutable { path, make_exec } => {
            let meta = std::fs::metadata(&path)?;
            let mut perms = meta.permissions();
            let mode = perms.mode();
            let new_mode = if make_exec {
                mode | ((mode & 0o444) >> 2) | 0o100
            } else {
                mode & !0o111
            };
            perms.set_mode(new_mode);
            std::fs::set_permissions(&path, perms)?;
            Ok(())
        }
        MenuAction::MakeSymlinks { paths, dest } => {
            let _ = create_shortcuts(&paths, &dest)?;
            Ok(())
        }
    }
}

/// Releases `session` when the context menu closes.
pub(crate) fn release_shell_menu(session: u64) {
    if let Some(sessions) = SESSIONS.lock().as_mut() {
        sessions.remove(&session);
    }
}

// ─── Thunar Custom Actions (`~/.config/Thunar/uca.xml`)

#[derive(Clone, Debug, Default)]
struct ThunarAction {
    name: String,
    submenu: Option<String>,
    icon: Option<String>,
    command: String,
    patterns: String,
    range: String,
    directories: bool,
    audio_files: bool,
    image_files: bool,
    video_files: bool,
    text_files: bool,
    other_files: bool,
}

impl ThunarAction {
    fn any_type_flag(&self) -> bool {
        self.directories
            || self.audio_files
            || self.image_files
            || self.video_files
            || self.text_files
            || self.other_files
    }

    fn matches(&self, paths: &[PathBuf], background: bool) -> bool {
        if self.name.is_empty() || self.command.is_empty() || paths.is_empty() {
            return false;
        }
        if background {
            return self.directories || !self.any_type_flag();
        }
        if !matches_range(&self.range, paths.len()) {
            return false;
        }
        let patterns: Vec<&str> = self
            .patterns
            .split(';')
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .collect();
        for path in paths {
            if !self.matches_kind(path) {
                return false;
            }
            if !patterns.is_empty() {
                let file_name = path
                    .file_name()
                    .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
                if !patterns.iter().any(|pat| glob_match(pat, &file_name)) {
                    return false;
                }
            }
        }
        true
    }

    fn matches_kind(&self, path: &Path) -> bool {
        if !self.any_type_flag() {
            return true;
        }
        if path.is_dir() {
            return self.directories;
        }
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or_default();
        match kind_for_extension(ext) {
            FileKind::Image => self.image_files,
            FileKind::Audio => self.audio_files,
            FileKind::Video => self.video_files,
            FileKind::Code | FileKind::Text => self.text_files || self.other_files,
            _ => self.other_files,
        }
    }
}

fn matches_range(range: &str, count: usize) -> bool {
    let r = range.trim();
    if r.is_empty() || r == "*" {
        return true;
    }
    if let Some((lo, hi)) = r.split_once('-') {
        let min = lo.trim().parse::<usize>().unwrap_or(0);
        let max = hi.trim().parse::<usize>().unwrap_or(usize::MAX);
        return count >= min && count <= max;
    }
    r.parse::<usize>().is_ok_and(|exact| count == exact)
}

fn glob_match(pattern: &str, text: &str) -> bool {
    if pattern == "*" {
        return true;
    }
    let p: Vec<char> = pattern.to_lowercase().chars().collect();
    let t: Vec<char> = text.to_lowercase().chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star_pi, mut star_ti) = (None, 0usize);
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_pi = Some(pi);
            pi += 1;
            star_ti = ti;
        } else if let Some(sp) = star_pi {
            pi = sp + 1;
            star_ti += 1;
            ti = star_ti;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

fn load_thunar_uca() -> Vec<ThunarAction> {
    let path = config_home().join("Thunar/uca.xml");
    let Ok(xml) = std::fs::read_to_string(&path) else {
        return Vec::new();
    };
    parse_thunar_uca(&xml)
}

fn xml_ref_char(r: &BytesRef<'_>) -> Option<char> {
    if let Ok(Some(c)) = r.resolve_char_ref() {
        return Some(c);
    }
    match &**r {
        "lt" => Some('<'),
        "gt" => Some('>'),
        "amp" => Some('&'),
        "apos" => Some('\''),
        "quot" => Some('"'),
        _ => None,
    }
}

fn append_uca_field(act: &mut ThunarAction, tag: &str, piece: &str) {
    match tag {
        "name" => act.name.push_str(piece),
        "submenu" => act.submenu.get_or_insert_with(String::new).push_str(piece),
        "icon" => act.icon.get_or_insert_with(String::new).push_str(piece),
        "command" => act.command.push_str(piece),
        "patterns" => act.patterns.push_str(piece),
        "range" => act.range.push_str(piece),
        _ => {}
    }
}

fn parse_thunar_uca(xml: &str) -> Vec<ThunarAction> {
    let mut reader = Reader::from_str(xml);
    let mut out = Vec::new();
    let mut current: Option<ThunarAction> = None;
    let mut tag = String::new();
    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) => {
                let name = e.name().as_ref().to_owned();
                if name == "action" {
                    current = Some(ThunarAction::default());
                    tag.clear();
                } else if let Some(act) = current.as_mut() {
                    apply_uca_flag(act, &name);
                    tag = name;
                }
            }
            Ok(Event::Empty(e)) => {
                if let Some(act) = current.as_mut() {
                    apply_uca_flag(act, e.name().as_ref());
                }
            }
            Ok(Event::Text(e)) => {
                if let Some(act) = current.as_mut()
                    && !tag.is_empty()
                {
                    append_uca_field(act, &tag, &e.xml10_content());
                }
            }
            Ok(Event::CData(e)) => {
                if let Some(act) = current.as_mut()
                    && !tag.is_empty()
                {
                    append_uca_field(act, &tag, &e);
                }
            }
            Ok(Event::GeneralRef(r)) => {
                if let Some(act) = current.as_mut()
                    && !tag.is_empty()
                    && let Some(ch) = xml_ref_char(&r)
                {
                    let mut buf = [0u8; 4];
                    append_uca_field(act, &tag, ch.encode_utf8(&mut buf));
                }
            }
            Ok(Event::End(e)) => {
                if e.name().as_ref() == "action" {
                    if let Some(mut act) = current.take()
                        && !act.name.trim().is_empty()
                        && !act.command.trim().is_empty()
                    {
                        if act.patterns.trim().is_empty() {
                            act.patterns = "*".to_owned();
                        }
                        out.push(act);
                    }
                } else {
                    tag.clear();
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
    }
    out
}

fn apply_uca_flag(act: &mut ThunarAction, tag: &str) {
    match tag {
        "directories" => act.directories = true,
        "audio-files" => act.audio_files = true,
        "image-files" => act.image_files = true,
        "video-files" => act.video_files = true,
        "text-files" => act.text_files = true,
        "other-files" => act.other_files = true,
        _ => {}
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum QuoteState {
    None,
    Single,
    Double,
}

fn quote_value(val: &str, quote: QuoteState) -> String {
    match quote {
        QuoteState::None => format!("'{}'", val.replace('\'', "'\\''")),
        QuoteState::Single => val.replace('\'', "'\\''"),
        QuoteState::Double => {
            let mut out = String::with_capacity(val.len());
            for c in val.chars() {
                if matches!(c, '"' | '\\' | '$' | '`') {
                    out.push('\\');
                }
                out.push(c);
            }
            out
        }
    }
}

/// Expands Thunar `uca.xml` field codes (`%f`, `%F`, `%u`, `%U`, `%d`, `%D`, `%n`, `%N`, `%%`),
/// quoting paths safely according to whether the placeholder sits outside quotes or inside `'...'`/`"..."`.
fn expand_uca_command(command: &str, paths: &[PathBuf]) -> String {
    let dir_of = |p: &Path| -> String {
        if p.is_dir() {
            p.to_string_lossy().into_owned()
        } else {
            p.parent()
                .unwrap_or_else(|| Path::new("."))
                .to_string_lossy()
                .into_owned()
        }
    };
    let name_of = |p: &Path| -> String {
        p.file_name().map_or_else(
            || p.to_string_lossy().into_owned(),
            |n| n.to_string_lossy().into_owned(),
        )
    };
    let join_many = |items: Vec<String>, q: QuoteState| -> String {
        items
            .into_iter()
            .map(|s| quote_value(&s, q))
            .collect::<Vec<_>>()
            .join(" ")
    };

    let mut out = String::with_capacity(command.len() + 64);
    let mut quote = QuoteState::None;
    let mut chars = command.chars().peekable();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (QuoteState::None, '\'') => {
                quote = QuoteState::Single;
                out.push(c);
                continue;
            }
            (QuoteState::Single, '\'') => {
                quote = QuoteState::None;
                out.push(c);
                continue;
            }
            (QuoteState::None, '"') => {
                quote = QuoteState::Double;
                out.push(c);
                continue;
            }
            (QuoteState::Double, '"') => {
                quote = QuoteState::None;
                out.push(c);
                continue;
            }
            (QuoteState::None | QuoteState::Double, '\\') => {
                out.push(c);
                if let Some(next) = chars.next() {
                    out.push(next);
                }
                continue;
            }
            _ => {}
        }
        if c == '%'
            && let Some(&code) = chars.peek()
        {
            let replacement = match code {
                '%' => Some("%".to_owned()),
                'f' => paths
                    .first()
                    .map(|p| quote_value(&p.to_string_lossy(), quote)),
                'F' => Some(join_many(
                    paths
                        .iter()
                        .map(|p| p.to_string_lossy().into_owned())
                        .collect(),
                    quote,
                )),
                'u' => paths
                    .first()
                    .map(|p| quote_value(&path_to_file_uri(p), quote)),
                'U' => Some(join_many(
                    paths.iter().map(|p| path_to_file_uri(p)).collect(),
                    quote,
                )),
                'd' => paths.first().map(|p| quote_value(&dir_of(p), quote)),
                'D' => Some(join_many(paths.iter().map(|p| dir_of(p)).collect(), quote)),
                'n' => paths.first().map(|p| quote_value(&name_of(p), quote)),
                'N' => Some(join_many(paths.iter().map(|p| name_of(p)).collect(), quote)),
                _ => None,
            };
            if let Some(rep) = replacement {
                chars.next();
                out.push_str(&rep);
                continue;
            }
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thunar_uca_xml_parses_and_expands_safely_inside_and_outside_quotes() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<actions>
<action>
    <icon>utilities-terminal</icon>
    <name>Open Terminal Here</name>
    <command>alacritty --working-directory=%f</command>
    <patterns>*</patterns>
    <directories/>
</action>
<action>
    <name>Copy Absolute Path</name>
    <command>copyq add &quot;%F&quot; &amp;&amp; notify-send &quot;Copied: %n&quot;</command>
    <range>1-5</range>
    <patterns>*.txt;*.md</patterns>
    <text-files/>
</action>
</actions>"#;
        let actions = parse_thunar_uca(xml);
        assert_eq!(actions.len(), 2);

        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("my $note.txt");
        std::fs::write(&file, "hi").unwrap();

        assert!(actions[0].matches(&[dir.path().to_path_buf()], true));
        assert!(!actions[0].matches(std::slice::from_ref(&file), false));
        assert!(actions[1].matches(std::slice::from_ref(&file), false));

        let cmd0 = expand_uca_command(&actions[0].command, &[PathBuf::from("/tmp/a b")]);
        assert_eq!(cmd0, "alacritty --working-directory='/tmp/a b'");

        let cmd1 = expand_uca_command(&actions[1].command, &[file]);
        assert!(
            cmd1.contains(r#"my \$note.txt""#),
            "escaped inside double quotes: {cmd1}"
        );
    }

    #[test]
    fn glob_matcher_handles_wildcards_case_insensitively() {
        assert!(glob_match("*.PNG", "Screenshot_1.png"));
        assert!(glob_match("report_?.pdf", "Report_2.PDF"));
        assert!(!glob_match("*.jpg", "photo.png"));
    }
}
