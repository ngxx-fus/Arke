//! Arke's per-user XDG Desktop Portal FileChooser backend and its registration.

use std::collections::HashMap;
use std::ffi::OsStr;
use std::io::{Read, Write};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use ashpd::backend::file_chooser::FileChooserImpl;
use ashpd::backend::request::RequestImpl;
use ashpd::desktop::HandleToken;
use ashpd::desktop::file_chooser::{
    OpenFileOptions, SaveFileOptions, SaveFilesOptions, SelectedFiles,
};
use ashpd::{MaybeAppID, PortalError, Uri, WindowIdentifierType};
use gpui::{App, Entity};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

fn config_home() -> PathBuf {
    arke_platform::linux::xdg::config_home().unwrap_or_else(|| PathBuf::from("/tmp"))
}

fn data_home() -> PathBuf {
    arke_platform::linux::xdg::data_home().unwrap_or_else(|| PathBuf::from("/tmp"))
}
use crate::explorer;
use crate::settings::SettingsStore;

pub(crate) const SERVICE_ARG: &str = "--portal-service";
const SERVICE_NAME: &str = "org.freedesktop.impl.portal.desktop.arke";
const PORTAL_ID: &str = "arke";
const PORTAL_INTERFACE: &str = "org.freedesktop.impl.portal.FileChooser";
const PREFERRED_KEY: &str = "org.freedesktop.impl.portal.FileChooser";
const REGISTRATION_PATH: &str = "xdg-desktop-portal/portals/arke.portal";
const DBUS_SERVICE_PATH: &str = "dbus-1/services/org.freedesktop.impl.portal.desktop.arke.service";
const PREVIOUS_PATH: &str = "arke/portal-file-chooser.json";

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct PickerRequest {
    pub(crate) title: String,
    pub(crate) accept_label: Option<String>,
    pub(crate) mode: PickerMode,
    pub(crate) current_folder: Option<Vec<u8>>,
    pub(crate) current_file: Option<Vec<u8>>,
    pub(crate) current_name: Option<String>,
    pub(crate) multiple: bool,
    pub(crate) directory: bool,
    pub(crate) filters: Vec<PickerFilter>,
    pub(crate) current_filter: Option<usize>,
    pub(crate) choices: Vec<PickerChoice>,
    pub(crate) save_files: Vec<Vec<u8>>,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub(crate) enum PickerMode {
    Open,
    Save,
    SaveFiles,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct PickerFilter {
    pub(crate) label: String,
    pub(crate) patterns: Vec<String>,
    pub(crate) mime_types: Vec<String>,
}

impl PickerFilter {
    pub(crate) fn is_unrestricted(&self) -> bool {
        (self.patterns.is_empty() && self.mime_types.is_empty())
            || self.patterns.iter().any(|pattern| pattern == "*")
            || self
                .mime_types
                .iter()
                .any(|mime| mime_base(mime) == "*/*")
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct PickerChoice {
    pub(crate) id: String,
    pub(crate) label: String,
    pub(crate) options: Vec<(String, String)>,
    pub(crate) selected: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct PickerResponse {
    pub(crate) paths: Vec<Vec<u8>>,
    pub(crate) choices: Vec<(String, String)>,
    pub(crate) current_filter: Option<usize>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct PreviousPreferred {
    value: Option<String>,
    installed: Option<String>,
    config_existed: bool,
    descriptor: Option<Vec<u8>>,
    installed_descriptor: Option<Vec<u8>>,
    dbus_service: Option<Vec<u8>>,
    installed_dbus_service: Option<Vec<u8>>,
}

fn registration_path() -> PathBuf {
    data_home().join(REGISTRATION_PATH)
}

fn dbus_service_path() -> PathBuf {
    data_home().join(DBUS_SERVICE_PATH)
}

fn preferred_path() -> PathBuf {
    config_home().join("xdg-desktop-portal/portals.conf")
}

fn previous_path() -> PathBuf {
    data_home().join(PREVIOUS_PATH)
}

fn portal_env_path() -> PathBuf {
    config_home().join("environment.d/90-arke-portal.conf")
}

fn write_if_changed(path: &Path, contents: &[u8]) -> std::io::Result<bool> {
    if std::fs::read(path).ok().as_deref() == Some(contents) {
        return Ok(false);
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, contents)?;
    Ok(true)
}

fn sync_gtk_portal_env(on: bool) {
    let args: &[&str] = if on {
        &["GTK_USE_PORTAL=1"]
    } else {
        &["GTK_USE_PORTAL="]
    };
    let _ = Command::new("dbus-update-activation-environment")
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

fn restart_xdg_desktop_portal() {
    let _ = Command::new("pkill")
        .args(["-x", "xdg-desktop-portal"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

fn quote_desktop_arg(value: &str) -> String {
    format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
}

fn portal_descriptor(executable: &Path) -> String {
    format!(
        "[portal]\n\
         DBusName={SERVICE_NAME}\n\
         Interfaces={PORTAL_INTERFACE};\n\
         Exec={} {SERVICE_ARG}\n",
        quote_desktop_arg(&executable.to_string_lossy())
    )
}

fn dbus_service_descriptor(executable: &Path) -> String {
    format!(
        "[D-BUS Service]\n\
         Name={SERVICE_NAME}\n\
         Exec={} {SERVICE_ARG}\n",
        quote_desktop_arg(&executable.to_string_lossy())
    )
}

fn preferred_value(contents: &str, key: &str) -> Option<String> {
    let mut in_preferred = false;
    for line in contents.lines() {
        let line = line.trim();
        if line.starts_with('[') && line.ends_with(']') {
            in_preferred = line.eq_ignore_ascii_case("[preferred]");
        } else if in_preferred
            && let Some((name, value)) = line.split_once('=')
            && name.trim() == key
        {
            return Some(value.trim().to_owned());
        }
    }
    None
}

fn with_arke_preferred(prior: Option<&str>) -> String {
    let fallback = prior
        .unwrap_or_default()
        .split(';')
        .map(str::trim)
        .filter(|backend| !backend.is_empty() && *backend != PORTAL_ID)
        .collect::<Vec<_>>()
        .join(";");
    if fallback.is_empty() {
        format!("{PORTAL_ID};*")
    } else {
        format!("{PORTAL_ID};{fallback}")
    }
}

fn replace_preferred_value(contents: &str, key: &str, value: Option<&str>) -> String {
    let mut lines = Vec::new();
    let mut in_preferred = false;
    let mut saw_preferred = false;
    let mut inserted = false;
    for line in contents.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            if in_preferred && !inserted {
                if let Some(value) = value {
                    lines.push(format!("{key}={value}"));
                    inserted = true;
                }
            }
            in_preferred = trimmed.eq_ignore_ascii_case("[preferred]");
            saw_preferred |= in_preferred;
            lines.push(line.to_owned());
            continue;
        }
        if in_preferred
            && trimmed
                .split_once('=')
                .is_some_and(|(name, _)| name.trim() == key)
        {
            if !inserted {
                if let Some(value) = value {
                    lines.push(format!("{key}={value}"));
                    inserted = true;
                }
            }
            continue;
        }
        lines.push(line.to_owned());
    }
    if in_preferred && !inserted {
        if let Some(value) = value {
            lines.push(format!("{key}={value}"));
        }
    } else if !saw_preferred && let Some(value) = value {
        if !lines.is_empty() {
            lines.push(String::new());
        }
        lines.push("[preferred]".to_owned());
        lines.push(format!("{key}={value}"));
    }
    let mut output = lines.join("\n");
    if !output.is_empty() {
        output.push('\n');
    }
    output
}

fn set_portal_registration(on: bool) -> std::io::Result<()> {
    if on {
        let executable = std::env::current_exe()?;
        let config_path = preferred_path();
        let descriptor_path = registration_path();
        let dbus_service_path = dbus_service_path();
        let previous_path = previous_path();
        let config_existed = config_path.exists();
        let existing_descriptor = match std::fs::read(&descriptor_path) {
            Ok(contents) => Some(contents),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => return Err(error),
        };
        let existing_dbus_service = match std::fs::read(&dbus_service_path) {
            Ok(contents) => Some(contents),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => return Err(error),
        };
        let original = match std::fs::read_to_string(&config_path) {
            Ok(contents) => contents,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(error) => return Err(error),
        };
        let prior = preferred_value(&original, PREFERRED_KEY);
        let selected = with_arke_preferred(prior.as_deref());
        let saved_previous = match std::fs::read(&previous_path) {
            Ok(contents) => Some(contents),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => return Err(error),
        };
        let mut previous = if let Some(saved_previous) = saved_previous {
            let mut previous = serde_json::from_slice::<PreviousPreferred>(&saved_previous)?;
            if prior != previous.installed {
                previous.value = prior.clone();
                previous.config_existed = config_existed;
            }
            if existing_descriptor != previous.installed_descriptor {
                previous.descriptor = existing_descriptor;
            }
            if existing_dbus_service != previous.installed_dbus_service {
                previous.dbus_service = existing_dbus_service;
            }
            previous
        } else {
            PreviousPreferred {
                value: prior,
                installed: None,
                config_existed,
                descriptor: existing_descriptor,
                installed_descriptor: None,
                dbus_service: existing_dbus_service,
                installed_dbus_service: None,
            }
        };
        previous.installed = Some(selected.clone());
        let descriptor = portal_descriptor(&executable);
        previous.installed_descriptor = Some(descriptor.as_bytes().to_vec());
        let dbus_service = dbus_service_descriptor(&executable);
        previous.installed_dbus_service = Some(dbus_service.as_bytes().to_vec());
        if let Some(parent) = previous_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&previous_path, serde_json::to_vec(&previous)?)?;
        let new_config = replace_preferred_value(&original, PREFERRED_KEY, Some(&selected));
        let mut changed = write_if_changed(&config_path, new_config.as_bytes())?;
        changed |= write_if_changed(&descriptor_path, descriptor.as_bytes())?;
        changed |= write_if_changed(&dbus_service_path, dbus_service.as_bytes())?;
        let _ = write_if_changed(&portal_env_path(), b"GTK_USE_PORTAL=1\n");
        sync_gtk_portal_env(true);
        if changed {
            restart_xdg_desktop_portal();
        }
    } else {
        let previous_path = previous_path();
        let previous = match std::fs::read(&previous_path) {
            Ok(bytes) => serde_json::from_slice::<PreviousPreferred>(&bytes)?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error),
        };
        let config_path = preferred_path();
        let existing = match std::fs::read_to_string(&config_path) {
            Ok(contents) => contents,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(error) => return Err(error),
        };
        if let Some(parent) = config_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let currently_selected = preferred_value(&existing, PREFERRED_KEY);
        let mut resulting_preferred = currently_selected.clone();
        if currently_selected == previous.installed {
            let restored =
                replace_preferred_value(&existing, PREFERRED_KEY, previous.value.as_deref());
            resulting_preferred = previous.value.clone();
            if !previous.config_existed && restored == "[preferred]\n" {
                remove_if_exists(&config_path)?;
            } else if existing != restored {
                std::fs::write(&config_path, restored)?;
            }
        }
        let still_preferred = resulting_preferred
            .as_deref()
            .is_some_and(|value| value.split(';').any(|entry| entry.trim() == PORTAL_ID));
        if !still_preferred {
            let descriptor_path = registration_path();
            let current_descriptor = match std::fs::read(&descriptor_path) {
                Ok(contents) => Some(contents),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
                Err(error) => return Err(error),
            };
            if current_descriptor == previous.installed_descriptor {
                if let Some(previous_descriptor) = previous.descriptor {
                    std::fs::write(descriptor_path, previous_descriptor)?;
                } else {
                    remove_if_exists(&descriptor_path)?;
                }
            }
            let dbus_service_path = dbus_service_path();
            let current_dbus_service = match std::fs::read(&dbus_service_path) {
                Ok(contents) => Some(contents),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
                Err(error) => return Err(error),
            };
            if current_dbus_service == previous.installed_dbus_service {
                if let Some(previous_dbus_service) = previous.dbus_service {
                    std::fs::write(dbus_service_path, previous_dbus_service)?;
                } else {
                    remove_if_exists(&dbus_service_path)?;
                }
            }
        }
        remove_if_exists(&portal_env_path())?;
        remove_if_exists(&previous_path)?;
        sync_gtk_portal_env(false);
        restart_xdg_desktop_portal();
    }
    Ok(())
}

fn remove_if_exists(path: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

/// Keeps the portal backend registration in sync with its independent Settings toggle.
pub(crate) fn follow_registration(store: &Entity<SettingsStore>, cx: &mut App) {
    if crate::paths::is_portable() {
        return;
    }
    let mut applied = None;
    let mut apply = move |store: &SettingsStore| {
        if !store.loaded {
            return;
        }
        let wanted = store.settings.file_chooser_portal;
        if applied == Some(wanted) {
            return;
        }
        applied = Some(wanted);
        explorer::spawn_thread(
            "linux-file-chooser-portal",
            move || match set_portal_registration(wanted) {
                Ok(()) if wanted => log::info!("registered Arke as the XDG FileChooser backend"),
                Ok(()) => log::info!("restored the previous XDG FileChooser backend registration"),
                Err(error) => log::warn!("could not update XDG FileChooser registration: {error}"),
            },
        );
    };
    apply(store.read(cx));
    cx.observe(store, move |store, cx| apply(store.read(cx)))
        .detach();
}

struct FileChooserBackend {
    active: Arc<Mutex<HashMap<HandleToken, Arc<AtomicBool>>>>,
}

impl FileChooserBackend {
    fn new() -> Self {
        Self {
            active: Arc::default(),
        }
    }

    async fn choose(
        &self,
        token: HandleToken,
        request: PickerRequest,
    ) -> Result<PickerResponse, PortalError> {
        let cancelled = Arc::new(AtomicBool::new(false));
        self.active
            .lock()
            .insert(token.clone(), Arc::clone(&cancelled));
        let _active_guard = ActiveRequestGuard {
            active: Arc::clone(&self.active),
            token: token.clone(),
        };
        let (sender, receiver) = futures::channel::oneshot::channel();
        let thread_cancelled = Arc::clone(&cancelled);
        let spawn = std::thread::Builder::new()
            .name("arke-portal-picker".to_owned())
            .spawn(move || {
                let result = run_picker_process(request, thread_cancelled);
                let _ = sender.send(result);
            });
        if let Err(error) = spawn {
            self.active.lock().remove(&token);
            return Err(PortalError::Failed(format!(
                "Could not start Arke's picker: {error}"
            )));
        }
        let result = receiver.await.map_err(|error| {
            PortalError::Failed(format!(
                "Arke's picker process stopped unexpectedly: {error}"
            ))
        })??;
        if result.paths.is_empty() {
            return Err(PortalError::Cancelled(
                "user cancelled the file chooser".to_owned(),
            ));
        }
        Ok(result)
    }
}

struct ActiveRequestGuard {
    active: Arc<Mutex<HashMap<HandleToken, Arc<AtomicBool>>>>,
    token: HandleToken,
}

impl Drop for ActiveRequestGuard {
    fn drop(&mut self) {
        self.active.lock().remove(&self.token);
    }
}

#[ashpd::async_trait::async_trait]
impl RequestImpl for FileChooserBackend {
    async fn close(&self, token: HandleToken) {
        if let Some(cancelled) = self.active.lock().get(&token) {
            cancelled.store(true, Ordering::Release);
        }
    }
}

#[ashpd::async_trait::async_trait]
impl FileChooserImpl for FileChooserBackend {
    async fn open_file(
        &self,
        token: HandleToken,
        _app_id: Option<MaybeAppID>,
        _window_identifier: Option<WindowIdentifierType>,
        title: &str,
        options: OpenFileOptions,
    ) -> ashpd::backend::Result<SelectedFiles> {
        let request = PickerRequest {
            title: title.to_owned(),
            accept_label: options.accept_label().map(str::to_owned),
            mode: PickerMode::Open,
            current_folder: options
                .current_folder()
                .map(|path| path.as_ref().as_os_str().as_bytes().to_vec()),
            current_file: None,
            current_name: None,
            multiple: options.multiple().unwrap_or(false),
            directory: options.directory().unwrap_or(false),
            filters: filters(options.filters()),
            current_filter: options.current_filter().and_then(|current| {
                options
                    .filters()
                    .iter()
                    .position(|filter| filter == current)
            }),
            choices: choices(options.choices()),
            save_files: Vec::new(),
        };
        let response = self.choose(token, request).await?;
        let mut selected = SelectedFiles::default();
        for path in response.paths {
            selected = selected.uri(path_uri(&path)?);
        }
        for (key, value) in response.choices {
            selected = selected.choice(&key, &value);
        }
        selected = selected.current_filter(
            response
                .current_filter
                .and_then(|index| options.filters().get(index).cloned()),
        );
        Ok(selected)
    }

    async fn save_file(
        &self,
        token: HandleToken,
        _app_id: Option<MaybeAppID>,
        _window_identifier: Option<WindowIdentifierType>,
        title: &str,
        options: SaveFileOptions,
    ) -> ashpd::backend::Result<SelectedFiles> {
        let request = PickerRequest {
            title: title.to_owned(),
            accept_label: options.accept_label().map(str::to_owned),
            mode: PickerMode::Save,
            current_folder: options
                .current_folder()
                .map(|path| path.as_ref().as_os_str().as_bytes().to_vec()),
            current_file: options
                .current_file()
                .map(|path| path.as_ref().as_os_str().as_bytes().to_vec()),
            current_name: options.current_name().map(str::to_owned),
            multiple: false,
            directory: false,
            filters: filters(options.filters()),
            current_filter: options.current_filter().and_then(|current| {
                options
                    .filters()
                    .iter()
                    .position(|filter| filter == current)
            }),
            choices: choices(options.choices()),
            save_files: Vec::new(),
        };
        let response = self.choose(token, request).await?;
        let mut selected = SelectedFiles::default();
        for path in response.paths {
            selected = selected.uri(path_uri(&path)?);
        }
        for (key, value) in response.choices {
            selected = selected.choice(&key, &value);
        }
        selected = selected.current_filter(
            response
                .current_filter
                .and_then(|index| options.filters().get(index).cloned()),
        );
        Ok(selected.writable(Some(true)))
    }

    async fn save_files(
        &self,
        token: HandleToken,
        _app_id: Option<MaybeAppID>,
        _window_identifier: Option<WindowIdentifierType>,
        title: &str,
        options: SaveFilesOptions,
    ) -> ashpd::backend::Result<SelectedFiles> {
        let request = PickerRequest {
            title: title.to_owned(),
            accept_label: options.accept_label().map(str::to_owned),
            mode: PickerMode::SaveFiles,
            current_folder: options
                .current_folder()
                .map(|path| path.as_ref().as_os_str().as_bytes().to_vec()),
            current_file: None,
            current_name: None,
            multiple: false,
            directory: true,
            filters: Vec::new(),
            current_filter: None,
            choices: choices(options.choices()),
            save_files: options
                .files()
                .iter()
                .map(|file| file.as_ref().as_os_str().as_bytes().to_vec())
                .collect(),
        };
        let response = self.choose(token, request).await?;
        let mut selected = SelectedFiles::default();
        let folder = response
            .paths
            .first()
            .map(|path| PathBuf::from(std::ffi::OsString::from_vec(path.clone())))
            .ok_or_else(|| PortalError::Cancelled("user cancelled".to_owned()))?;
        for file in options.files() {
            let name = file.as_ref().as_os_str();
            if Path::new(name).components().count() != 1
                || name == OsStr::new(".")
                || name == OsStr::new("..")
            {
                return Err(PortalError::InvalidArgument(
                    "SaveFiles accepts only file names".to_owned(),
                ));
            }
            let target = unique_save_path(&folder, name).ok_or_else(|| {
                PortalError::Failed(format!(
                    "Could not find an unused name for {}",
                    name.to_string_lossy()
                ))
            })?;
            selected = selected.uri(path_uri(target.as_os_str().as_bytes())?);
        }
        for (key, value) in response.choices {
            selected = selected.choice(&key, &value);
        }
        Ok(selected)
    }
}

fn unique_save_path(folder: &Path, name: &OsStr) -> Option<PathBuf> {
    let original = folder.join(name);
    if !original.exists() {
        return Some(original);
    }
    let stem = Path::new(name).file_stem().unwrap_or(name);
    let extension = Path::new(name).extension();
    for index in 1u32.. {
        let mut candidate = std::ffi::OsString::from(stem);
        candidate.push(format!(" ({index})"));
        if let Some(extension) = extension {
            candidate.push(".");
            candidate.push(extension);
        }
        let path = folder.join(candidate);
        if !path.exists() {
            return Some(path);
        }
    }
    None
}

fn filters(filters: &[ashpd::desktop::file_chooser::FileFilter]) -> Vec<PickerFilter> {
    filters
        .iter()
        .map(|filter| PickerFilter {
            label: filter.label().to_owned(),
            patterns: filter
                .pattern_filters()
                .into_iter()
                .map(str::to_owned)
                .collect(),
            mime_types: filter
                .mimetype_filters()
                .into_iter()
                .map(str::to_owned)
                .collect(),
        })
        .collect()
}

pub(crate) fn matches_picker_filter(path: &Path, filter: &PickerFilter) -> bool {
    if filter.is_unrestricted() {
        return true;
    }
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    filter
        .patterns
        .iter()
        .any(|pattern| glob_matches(pattern, &name))
        || (!filter.mime_types.is_empty()
            && mime_guess::from_path(path).iter_raw().any(|mime| {
                filter
                    .mime_types
                    .iter()
                    .any(|candidate| mime_matches(candidate, mime))
            }))
}

fn mime_base(mime: &str) -> &str {
    mime.split(';').next().unwrap_or(mime).trim()
}

fn mime_matches(candidate: &str, actual: &str) -> bool {
    let candidate = mime_base(candidate);
    if candidate == "*/*" {
        return true;
    }
    if let Some(prefix) = candidate.strip_suffix("/*") {
        return actual
            .split_once('/')
            .is_some_and(|(kind, _)| kind.eq_ignore_ascii_case(prefix));
    }
    candidate.eq_ignore_ascii_case(actual)
}

fn glob_matches(pattern: &str, name: &str) -> bool {
    let name: Vec<_> = name.chars().collect();
    let mut previous = vec![false; name.len() + 1];
    previous[0] = true;
    for token in pattern.chars() {
        let mut current = vec![false; name.len() + 1];
        if token == '*' {
            current[0] = previous[0];
            for index in 1..=name.len() {
                current[index] = previous[index] || current[index - 1];
            }
        } else {
            for index in 1..=name.len() {
                current[index] = previous[index - 1]
                    && (token == '?' || token.eq_ignore_ascii_case(&name[index - 1]));
            }
        }
        previous = current;
    }
    previous[name.len()]
}

fn choices(choices: &[ashpd::desktop::file_chooser::Choice]) -> Vec<PickerChoice> {
    choices
        .iter()
        .map(|choice| PickerChoice {
            id: choice.id().to_owned(),
            label: choice.label().to_owned(),
            options: choice
                .pairs()
                .into_iter()
                .map(|(key, value)| (key.to_owned(), value.to_owned()))
                .collect(),
            selected: choice.initial_selection().to_owned(),
        })
        .collect()
}

fn path_uri(bytes: &[u8]) -> ashpd::backend::Result<Uri> {
    let path = PathBuf::from(std::ffi::OsString::from_vec(bytes.to_vec()));
    let absolute = std::path::absolute(path).map_err(|error| {
        PortalError::Failed(format!("Could not resolve selected path: {error}"))
    })?;
    let encoded = absolute
        .as_os_str()
        .as_bytes()
        .iter()
        .map(|&byte| {
            if byte.is_ascii_alphanumeric()
                || matches!(
                    byte,
                    b'-' | b'.'
                        | b'_'
                        | b'~'
                        | b'!'
                        | b'$'
                        | b'&'
                        | b'\''
                        | b'('
                        | b')'
                        | b'*'
                        | b'+'
                        | b','
                        | b';'
                        | b'='
                        | b':'
                        | b'@'
                        | b'/'
                )
            {
                char::from(byte).to_string()
            } else {
                format!("%{byte:02X}")
            }
        })
        .collect::<String>();
    Uri::parse(&format!("file://{encoded}"))
        .map_err(|error| PortalError::Failed(format!("Invalid selected file URI: {error}")))
}

fn run_picker_process(
    request: PickerRequest,
    cancelled: Arc<AtomicBool>,
) -> Result<PickerResponse, PortalError> {
    let executable = std::env::current_exe()
        .map_err(|error| PortalError::Failed(format!("Could not find Arke executable: {error}")))?;
    let executable = if executable.exists() {
        executable
    } else if let Some(stripped) = executable
        .to_str()
        .and_then(|s| s.strip_suffix(" (deleted)"))
        .map(PathBuf::from)
        .filter(|p| p.exists())
    {
        stripped
    } else {
        std::env::args_os()
            .next()
            .map(PathBuf::from)
            .unwrap_or(executable)
    };
    let mut child = Command::new(executable)
        .arg("--portal-picker")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| PortalError::Failed(format!("Could not launch Arke's picker: {error}")))?;
    let payload = serde_json::to_vec(&request).map_err(|error| {
        PortalError::Failed(format!("Could not encode picker request: {error}"))
    })?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(&payload).map_err(|error| {
            PortalError::Failed(format!("Could not send picker request: {error}"))
        })?;
    }
    loop {
        if cancelled.load(Ordering::Acquire) {
            if child
                .try_wait()
                .map_err(|error| {
                    PortalError::Failed(format!("Could not inspect cancelled picker: {error}"))
                })?
                .is_none()
            {
                child.kill().map_err(|error| {
                    PortalError::Failed(format!("Could not close the cancelled picker: {error}"))
                })?;
            }
            let _ = child.wait();
            return Err(PortalError::Cancelled(
                "request closed by caller".to_owned(),
            ));
        }
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(error) => {
                return Err(PortalError::Failed(format!(
                    "Could not monitor picker process: {error}"
                )));
            }
        }
    }
    let output = child
        .wait_with_output()
        .map_err(|error| PortalError::Failed(format!("Could not read picker result: {error}")))?;
    if !output.status.success() {
        return Err(PortalError::Failed(format!(
            "Arke's picker exited with {}",
            output.status
        )));
    }
    serde_json::from_slice(&output.stdout)
        .map_err(|error| PortalError::Failed(format!("Invalid picker response: {error}")))
}

/// Starts the isolated UI process used for a portal chooser request.
pub(crate) fn run_picker_cli() -> std::process::ExitCode {
    let mut input = Vec::new();
    if let Err(error) = std::io::stdin().read_to_end(&mut input) {
        log::error!("could not read portal picker request: {error}");
        return std::process::ExitCode::FAILURE;
    }
    let request = match serde_json::from_slice::<PickerRequest>(&input) {
        Ok(request) => request,
        Err(error) => {
            log::error!("invalid portal picker request: {error}");
            return std::process::ExitCode::FAILURE;
        }
    };
    super::picker::run(request)
}

/// Runs the ashpd FileChooser backend on the session bus.
pub(crate) fn run_service() -> std::process::ExitCode {
    let _ = env_logger::try_init();
    let executor = match futures::executor::ThreadPool::new() {
        Ok(executor) => executor,
        Err(error) => {
            log::error!("could not create portal backend executor: {error}");
            return std::process::ExitCode::FAILURE;
        }
    };
    let result = futures::executor::block_on(async {
        let builder = ashpd::backend::Builder::new(SERVICE_NAME)
            .map_err(|error| error.to_string())?
            .with_spawn(executor)
            .file_chooser(FileChooserBackend::new());
        builder.build().await.map_err(|error| error.to_string())
    });
    match result {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            log::error!("XDG FileChooser backend stopped: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preferred_edit_preserves_other_portal_settings() {
        let initial = "[preferred]\ndefault=gtk\norg.freedesktop.impl.portal.ScreenCast=gnome\n";
        let enabled = replace_preferred_value(initial, PREFERRED_KEY, Some("arke;gtk"));
        assert!(enabled.contains("default=gtk\n"));
        assert!(enabled.contains("org.freedesktop.impl.portal.ScreenCast=gnome\n"));
        assert_eq!(
            preferred_value(&enabled, PREFERRED_KEY).as_deref(),
            Some("arke;gtk")
        );
        assert_eq!(
            replace_preferred_value(&enabled, PREFERRED_KEY, None),
            initial
        );
    }

    #[test]
    fn preferred_backend_moves_arke_ahead_of_existing_entries_without_duplicates() {
        assert_eq!(
            with_arke_preferred(Some("gtk;arke;gnome")),
            "arke;gtk;gnome"
        );
    }

    #[test]
    fn save_files_uses_a_unique_name_when_the_destination_exists() {
        let temp = tempfile::tempdir().expect("tempdir");
        let folder = temp.path();
        std::fs::write(folder.join("report.txt"), b"existing").expect("existing file");
        assert_eq!(
            unique_save_path(folder, OsStr::new("report.txt")),
            Some(folder.join("report (1).txt"))
        );
    }

    #[test]
    fn preferred_edit_adds_section_if_missing_and_removes_only_its_key() {
        let enabled = replace_preferred_value("", PREFERRED_KEY, Some("arke;*"));
        assert_eq!(
            replace_preferred_value(&enabled, PREFERRED_KEY, None),
            "[preferred]\n"
        );
    }

    #[test]
    fn dbus_service_descriptor_quotes_the_executable_path() {
        assert_eq!(
            dbus_service_descriptor(Path::new("/home/user/Arke app")),
            "[D-BUS Service]\nName=org.freedesktop.impl.portal.desktop.arke\nExec=\"/home/user/Arke app\" --portal-service\n"
        );
    }

    #[test]
    fn previous_registration_defaults_new_dbus_fields_for_older_state() {
        let previous = serde_json::from_str::<PreviousPreferred>(
            r#"{"value":null,"installed":null,"config_existed":false,"descriptor":null,"installed_descriptor":null}"#,
        )
        .expect("older registration state");
        assert!(previous.dbus_service.is_none());
        assert!(previous.installed_dbus_service.is_none());
    }

    #[test]
    fn file_uri_percent_encodes_reserved_path_characters() {
        let uri = path_uri(b"/tmp/a b#c").expect("absolute local path is valid");
        assert_eq!(uri.as_str(), "file:///tmp/a%20b%23c");
    }

    #[test]
    fn picker_filters_match_globs_case_insensitively_and_mime_types() {
        let path = Path::new("/tmp/Photo.PNG");
        let filter = PickerFilter {
            label: "Images".to_owned(),
            patterns: vec!["*.png".to_owned()],
            mime_types: Vec::new(),
        };
        assert!(matches_picker_filter(path, &filter));

        let mime_filter = PickerFilter {
            label: "PNG".to_owned(),
            patterns: Vec::new(),
            mime_types: vec!["image/png".to_owned()],
        };
        assert!(matches_picker_filter(path, &mime_filter));
        assert!(!matches_picker_filter(
            path,
            &PickerFilter {
                label: "JPEG".to_owned(),
                patterns: vec!["*.jpg".to_owned()],
                mime_types: Vec::new(),
            }
        ));
    }

    #[test]
    fn unrestricted_picker_filters_cover_all_files() {
        for filter in [
            PickerFilter {
                label: "All Files".to_owned(),
                patterns: vec!["*".to_owned()],
                mime_types: Vec::new(),
            },
            PickerFilter {
                label: "All files".to_owned(),
                patterns: Vec::new(),
                mime_types: Vec::new(),
            },
            PickerFilter {
                label: "Any MIME".to_owned(),
                patterns: Vec::new(),
                mime_types: vec!["*/*".to_owned()],
            },
        ] {
            assert!(filter.is_unrestricted());
            assert!(matches_picker_filter(Path::new("/tmp/Photo.PNG"), &filter));
            assert!(matches_picker_filter(Path::new("/tmp/README"), &filter));
        }

        assert!(
            !PickerFilter {
                label: "Images".to_owned(),
                patterns: vec!["*.png".to_owned()],
                mime_types: Vec::new(),
            }
            .is_unrestricted()
        );
    }

    #[test]
    fn picker_filters_match_wildcard_and_secondary_mime_types() {
        let images = PickerFilter {
            label: "Images".to_owned(),
            patterns: Vec::new(),
            mime_types: vec!["image/*".to_owned()],
        };
        assert!(matches_picker_filter(Path::new("/tmp/photo.png"), &images));
        assert!(matches_picker_filter(Path::new("/tmp/pic.webp"), &images));
        assert!(!matches_picker_filter(Path::new("/tmp/doc.pdf"), &images));
        assert!(!matches_picker_filter(Path::new("/tmp/README"), &images));

        let video = PickerFilter {
            label: "Video".to_owned(),
            patterns: Vec::new(),
            mime_types: vec!["VIDEO/*".to_owned()],
        };
        assert!(matches_picker_filter(Path::new("/tmp/clip.mp4"), &video));
        assert!(matches_picker_filter(Path::new("/tmp/clip.webm"), &video));
        assert!(!matches_picker_filter(Path::new("/tmp/photo.png"), &video));

        let text_param = PickerFilter {
            label: "Text".to_owned(),
            patterns: Vec::new(),
            mime_types: vec!["text/plain; charset=utf-8".to_owned()],
        };
        assert!(matches_picker_filter(
            Path::new("/tmp/notes.txt"),
            &text_param
        ));

        assert!(mime_matches("image/*", "image/webp"));
        assert!(mime_matches("IMAGE/PNG", "image/png"));
        assert!(mime_matches("text/plain; charset=utf-8", "text/plain"));
        assert!(!mime_matches("image/*", "video/mp4"));
    }
}
