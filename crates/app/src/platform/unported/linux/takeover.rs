//! Linux default file-manager registration (`arke.desktop`, `inode/directory` in `mimeapps.list`,
//! XFCE `helpers.rc`, and D-Bus `org.freedesktop.FileManager1.service`) plus the live
//! `org.freedesktop.FileManager1` D-Bus server (`ShowFolders`, `ShowItems`, `ShowItemProperties`).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use gpui::{App, Entity};

use super::{config_home, data_home};
use crate::explorer;
use crate::instance::{OPEN_TIMEOUT, OpenRequest, Page, Request, SendOutcome};
use crate::open_request::unix_ms_now;
use crate::paths;
use crate::settings::SettingsStore;
use crate::shell::ShellError;

/// CLI flag passed by `~/.local/share/dbus-1/services/org.freedesktop.FileManager1.service`.
pub(crate) const DBUS_SERVICE_ARG: &str = "--dbus-service";

const ARKE_SVG: &[u8] = include_bytes!("../../../../assets/brand/arke.svg");
const ARKE_PNG_96: &[u8] = include_bytes!("../../../../assets/brand/arke-96.png");
const PREV_HANDLER_FILE: &str = "arke/previous-file-manager.txt";

/// Whether `arg` starts Arke in D-Bus file-manager service mode.
pub(crate) fn is_server_start_arg(arg: &str) -> bool {
    arg == DBUS_SERVICE_ARG
}

/// Whether this Arke copy is allowed to manage the user's file-manager registration.
pub(crate) fn registration_allowed() -> bool {
    !paths::is_portable()
}

fn desktop_file_path() -> PathBuf {
    data_home().join("applications/arke.desktop")
}

fn autostart_file_path() -> PathBuf {
    config_home().join("autostart/arke.desktop")
}

fn dbus_service_file_path() -> PathBuf {
    data_home().join("dbus-1/services/org.freedesktop.FileManager1.service")
}

fn xfce_helper_file_path() -> PathBuf {
    data_home().join("xfce4/helpers/arke.desktop")
}

fn prev_handler_store() -> PathBuf {
    data_home().join(PREV_HANDLER_FILE)
}

fn install_icons() {
    let icons = data_home().join("icons/hicolor");
    let svg_dir = icons.join("scalable/apps");
    let png_dir = icons.join("96x96/apps");
    if std::fs::create_dir_all(&svg_dir).is_ok() {
        let _ = std::fs::write(svg_dir.join("arke.svg"), ARKE_SVG);
    }
    if std::fs::create_dir_all(&png_dir).is_ok() {
        let _ = std::fs::write(png_dir.join("arke.png"), ARKE_PNG_96);
    }
}

/// Writes or removes `~/.local/share/applications/arke.desktop` (and Arke's hicolor icons).
pub(crate) fn set_start_menu(on: bool) -> Result<(), ShellError> {
    let path = desktop_file_path();
    if !on {
        match std::fs::remove_file(&path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(ShellError::Io(e)),
        }
        return Ok(());
    }
    let exe = std::env::current_exe()?;
    write_desktop_entry_for(&exe)
}

/// Writes `arke.desktop` and icons pointing to `exe`.
pub(crate) fn write_desktop_entry_for(exe: &Path) -> Result<(), ShellError> {
    install_icons();
    let path = desktop_file_path();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let exe_str = exe.display();
    let content = format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name=Arke\n\
         GenericName=File Manager\n\
         Comment=Fast file manager\n\
         Exec=\"{exe_str}\" %U\n\
         TryExec={exe_str}\n\
         Icon=arke\n\
         Terminal=false\n\
         StartupNotify=true\n\
         StartupWMClass=arke\n\
         Categories=System;FileTools;FileManager;Utility;\n\
         MimeType=inode/directory;\n\
         Keywords=file manager;explorer;thunar;folders;directory;files;trash;\n\
         Actions=open-home;open-computer;open-trash;\n\
         \n\
         [Desktop Action open-home]\n\
         Name=Home\n\
         Exec=\"{exe_str}\" --home\n\
         \n\
         [Desktop Action open-computer]\n\
         Name=Computer\n\
         Exec=\"{exe_str}\" computer:///\n\
         \n\
         [Desktop Action open-trash]\n\
         Name=Trash\n\
         Exec=\"{exe_str}\" trash:///\n"
    );
    std::fs::write(&path, content)?;
    let _ = Command::new("update-desktop-database")
        .arg(data_home().join("applications"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    Ok(())
}

/// Writes or removes `~/.config/autostart/arke.desktop` (`arke --background`).
pub(crate) fn set_autostart(on: bool) -> Result<(), ShellError> {
    let path = autostart_file_path();
    if !on {
        match std::fs::remove_file(&path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(ShellError::Io(e)),
        }
        return Ok(());
    }
    let exe = std::env::current_exe()?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let content = format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name=Arke\n\
         Comment=Keep Arke resident for instant folder opening\n\
         Exec=\"{}\" --background\n\
         Icon=arke\n\
         Terminal=false\n\
         StartupNotify=false\n\
         X-GNOME-Autostart-enabled=true\n",
        exe.display()
    );
    std::fs::write(&path, content)?;
    Ok(())
}

/// Registers `exe` as the desktop's default file manager (`inode/directory`, `exo-open`, and
/// D-Bus `org.freedesktop.FileManager1`).
pub(crate) fn register_file_manager(exe: &Path) -> Result<(), ShellError> {
    if let Some(current) = super::desktop::default_desktop_id("inode/directory")
        && !current.eq_ignore_ascii_case("arke.desktop")
    {
        let store = prev_handler_store();
        if let Some(parent) = store.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(&store, format!("{current}\n"));
    }

    write_desktop_entry_for(exe)?;

    let _ = Command::new("xdg-mime")
        .args(["default", "arke.desktop", "inode/directory"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    set_mimeapps_directory_handler("arke.desktop")?;

    // D-Bus activation service for Firefox / Chromium / VS Code / FDM "Show in Folder"
    let dbus_path = dbus_service_file_path();
    if let Some(parent) = dbus_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let service = format!(
        "[D-BUS Service]\n\
         Name=org.freedesktop.FileManager1\n\
         Exec=\"{}\" {DBUS_SERVICE_ARG}\n",
        exe.display()
    );
    std::fs::write(&dbus_path, service)?;

    // XFCE `exo-open --launch FileManager` helper
    let helper_path = xfce_helper_file_path();
    if let Some(parent) = helper_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let helper = format!(
        "[Desktop Entry]\n\
         Version=1.0\n\
         Icon=arke\n\
         Type=X-XFCE-Helper\n\
         Name=Arke\n\
         StartupNotify=true\n\
         X-XFCE-Binaries={};\n\
         X-XFCE-Category=FileManager\n\
         X-XFCE-Commands=%B;\n\
         X-XFCE-CommandsWithParameter=%B \"%s\";\n",
        exe.display()
    );
    let _ = std::fs::write(&helper_path, helper);
    update_xfce_helpers_rc(Some("arke"));

    Ok(())
}

/// Undoes Arke's default file-manager registration (`arke --restore-explorer` or toggling off).
pub(crate) fn restore_cli() -> bool {
    let fallback = std::fs::read_to_string(prev_handler_store())
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("arke.desktop"))
        .unwrap_or_else(|| "thunar.desktop".to_owned());

    let _ = std::fs::remove_file(dbus_service_file_path());
    let _ = Command::new("xdg-mime")
        .args(["default", &fallback, "inode/directory"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    let ok = set_mimeapps_directory_handler(&fallback).is_ok();
    if fallback.to_ascii_lowercase().contains("thunar") {
        update_xfce_helpers_rc(Some("Thunar"));
    }
    ok
}

fn set_mimeapps_directory_handler(desktop_id: &str) -> std::io::Result<()> {
    let path = config_home().join("mimeapps.list");
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let existing = std::fs::read_to_string(&path).unwrap_or_default();
    let mut lines: Vec<String> = Vec::new();
    let mut in_default = false;
    let mut saw_default_section = false;
    let mut replaced = false;

    for line in existing.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            if in_default && !replaced {
                lines.push(format!("inode/directory={desktop_id}"));
                replaced = true;
            }
            in_default = trimmed == "[Default Applications]";
            if in_default {
                saw_default_section = true;
            }
            lines.push(line.to_owned());
            continue;
        }
        if in_default
            && trimmed
                .split_once('=')
                .is_some_and(|(k, _)| k.trim() == "inode/directory")
        {
            if !replaced {
                lines.push(format!("inode/directory={desktop_id}"));
                replaced = true;
            }
            continue;
        }
        lines.push(line.to_owned());
    }
    if in_default && !replaced {
        lines.push(format!("inode/directory={desktop_id}"));
    } else if !saw_default_section {
        if !lines.is_empty() {
            lines.push(String::new());
        }
        lines.push("[Default Applications]".to_owned());
        lines.push(format!("inode/directory={desktop_id}"));
    }
    let mut out = lines.join("\n");
    out.push('\n');
    std::fs::write(&path, out)
}

fn update_xfce_helpers_rc(helper: Option<&str>) {
    let rc_path = config_home().join("xfce4/helpers.rc");
    let existing = std::fs::read_to_string(&rc_path).unwrap_or_default();
    if existing.is_empty() && !rc_path.parent().is_some_and(Path::is_dir) {
        return;
    }
    let mut lines: Vec<String> = existing
        .lines()
        .filter(|l| !l.trim_start().starts_with("FileManager="))
        .map(str::to_owned)
        .collect();
    if let Some(name) = helper {
        lines.push(format!("FileManager={name}"));
    }
    if let Some(parent) = rc_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let mut out = lines.join("\n");
    if !out.is_empty() {
        out.push('\n');
    }
    let _ = std::fs::write(&rc_path, out);
}

/// Keeps XDG `inode/directory` and D-Bus `FileManager1` registration in sync with Settings.
pub(crate) fn follow_registration(store: &Entity<SettingsStore>, _resident: bool, cx: &mut App) {
    if !registration_allowed() {
        return;
    }
    let mut applied: Option<bool> = None;
    let mut apply = move |store: &SettingsStore| {
        if !store.loaded {
            return;
        }
        let wanted = store.settings.open_folders_in_arke;
        if applied == Some(wanted) {
            return;
        }
        let first = applied.is_none();
        applied = Some(wanted);
        if first && !wanted {
            return;
        }
        explorer::spawn_thread("linux-folder-handler", move || {
            if wanted {
                match std::env::current_exe()
                    .map_err(ShellError::Io)
                    .and_then(|e| register_file_manager(&e))
                {
                    Ok(()) => log::info!("registered Arke as Linux default file manager"),
                    Err(err) => log::warn!("failed to register Linux file manager: {err}"),
                }
            } else {
                let _ = restore_cli();
            }
        });
    };
    apply(store.read(cx));
    cx.observe(store, move |store, cx| apply(store.read(cx)))
        .detach();
}

/// Diagnostic summary of current XDG and D-Bus file-manager handlers.
pub(crate) fn describe_registration() -> Vec<String> {
    let mut lines = Vec::new();
    let default_mime = super::desktop::default_desktop_id("inode/directory")
        .unwrap_or_else(|| "<unset>".to_owned());
    lines.push(format!("xdg-mime inode/directory: {default_mime}"));
    lines.push(format!(
        "dbus FileManager1 service override: {}",
        dbus_service_file_path().exists()
    ));
    lines
}

// ─── Live D-Bus `org.freedesktop.FileManager1` server

struct FileManager1 {
    last_activity_ms: Arc<AtomicU64>,
}

#[zbus::interface(name = "org.freedesktop.FileManager1")]
impl FileManager1 {
    fn show_folders(&self, uris: Vec<String>, _startup_id: String) {
        self.touch();
        for uri in uris {
            dispatch_uri(&uri, false);
        }
    }

    fn show_items(&self, uris: Vec<String>, _startup_id: String) {
        self.touch();
        dispatch_items(&uris);
    }

    fn show_item_properties(&self, uris: Vec<String>, _startup_id: String) {
        self.touch();
        dispatch_items(&uris);
    }

    #[zbus(property)]
    fn open_locations(&self) -> Vec<String> {
        Vec::new()
    }

    #[zbus(property)]
    fn open_windows_with_locations(&self) -> HashMap<String, Vec<String>> {
        HashMap::new()
    }
}

impl FileManager1 {
    fn touch(&self) {
        self.last_activity_ms
            .store(unix_ms_now(), Ordering::Relaxed);
    }
}

fn parse_location(raw: &str) -> (Option<PathBuf>, Option<Page>) {
    let trimmed = raw.trim();
    if matches!(trimmed, "trash://" | "trash:///") {
        return (None, Some(Page::RecycleBin));
    }
    if matches!(trimmed, "computer://" | "computer:///") {
        return (None, Some(Page::Home));
    }
    if let Some(path) = crate::cli::file_uri_path(trimmed) {
        return (Some(path), None);
    }
    if trimmed.starts_with('/') {
        return (Some(PathBuf::from(trimmed)), None);
    }
    (None, None)
}

fn dispatch_uri(raw: &str, new_window: bool) {
    let (path, page) = parse_location(raw);
    if path.is_none() && page.is_none() {
        return;
    }
    let req = Request::Open(OpenRequest {
        path: path.clone(),
        bench: None,
        bench_out: None,
        launched_unix_ms: unix_ms_now(),
        page,
        new_window,
    });
    if super::ipc::send(&req, OPEN_TIMEOUT) == SendOutcome::Delivered {
        return;
    }
    spawn_self(path.as_deref(), page);
}

fn dispatch_items(uris: &[String]) {
    let mut by_folder: Vec<(PathBuf, Vec<PathBuf>)> = Vec::new();
    for uri in uris {
        let (Some(item), None) = parse_location(uri) else {
            dispatch_uri(uri, false);
            continue;
        };
        let Some(parent) = item.parent().filter(|p| !p.as_os_str().is_empty()) else {
            dispatch_uri(uri, false);
            continue;
        };
        if let Some((_, list)) = by_folder.iter_mut().find(|(dir, _)| dir == parent) {
            list.push(item);
        } else {
            by_folder.push((parent.to_path_buf(), vec![item]));
        }
    }
    for (folder, items) in by_folder {
        let req = Request::Select {
            folder: folder.clone(),
            items: items.clone(),
        };
        if super::ipc::send(&req, OPEN_TIMEOUT) != SendOutcome::Delivered
            && let Some(first) = items.first()
        {
            spawn_self(Some(first), None);
        }
    }
}

fn spawn_self(path: Option<&Path>, page: Option<Page>) {
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let mut cmd = Command::new(exe);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    match page {
        Some(Page::RecycleBin) => {
            cmd.arg("trash:///");
        }
        Some(Page::Home) => {
            cmd.arg("computer:///");
        }
        None => {
            if let Some(p) = path {
                cmd.arg(p);
            }
        }
    }
    let _ = cmd.spawn();
}

fn start_dbus_connection(
    last_activity_ms: Arc<AtomicU64>,
) -> zbus::Result<zbus::blocking::Connection> {
    let handler = FileManager1 { last_activity_ms };
    let conn = zbus::blocking::connection::Builder::session()?
        .serve_at("/org/freedesktop/FileManager1", handler)?
        .build()?;
    conn.request_name_with_flags(
        "org.freedesktop.FileManager1",
        zbus::fdo::RequestNameFlags::AllowReplacement
            | zbus::fdo::RequestNameFlags::ReplaceExisting,
    )?;
    Ok(conn)
}

/// Claims and serves `org.freedesktop.FileManager1` on the session D-Bus while Arke is resident.
pub(crate) fn serve() -> flume::Receiver<bool> {
    let (tx, rx) = flume::bounded(1);
    let _ = std::thread::Builder::new()
        .name("arke-dbus-filemanager1".into())
        .spawn(move || {
            let activity = Arc::new(AtomicU64::new(unix_ms_now()));
            match start_dbus_connection(activity) {
                Ok(_conn) => {
                    log::info!("serving org.freedesktop.FileManager1 on session D-Bus");
                    let _ = tx.send(true);
                    loop {
                        std::thread::park();
                    }
                }
                Err(err) => {
                    log::warn!("could not serve org.freedesktop.FileManager1 on D-Bus: {err}");
                    let _ = tx.send(false);
                }
            }
        });
    rx
}

/// Started via D-Bus activation while another Arke is already resident: serves `FileManager1`
/// briefly and forwards calls to the resident Unix socket until idle.
pub(crate) fn forward_until_idle() {
    let activity = Arc::new(AtomicU64::new(unix_ms_now()));
    let Ok(_conn) = start_dbus_connection(Arc::clone(&activity)) else {
        return;
    };
    loop {
        std::thread::sleep(Duration::from_secs(2));
        let idle_ms = unix_ms_now().saturating_sub(activity.load(Ordering::Relaxed));
        if idle_ms > 15_000 {
            break;
        }
    }
}
