//! Runs the XDG FileChooser request in Arke's regular Explorer window.

use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use gpui::{AppContext, TitlebarOptions, WindowBounds, WindowOptions, size};
use parking_lot::Mutex;

use super::portal::{PickerRequest, PickerResponse};
use crate::explorer::Services;
use crate::platform::SystemShell;
use crate::settings::SettingsStore;
use crate::workspace::Workspace;
use crate::{Assets, commands, folder_views, saved_workspaces, search_history, settings, shelf};
use arke_core::RealFs;

fn services(cx: &mut gpui::App) -> Services {
    let store = SettingsStore::init(settings::default_path(), cx);
    commands::init(&store, cx);
    crate::follow_settings::follow_language_setting(&store, cx);
    folder_views::FolderViewStore::init(folder_views::default_path(), cx);
    search_history::SearchHistory::init(search_history::default_path(), cx);
    saved_workspaces::WorkspaceStore::init(saved_workspaces::default_path(), cx);
    shelf::ShelfStore::init(shelf::default_path(), cx);

    let remotes = crate::remote_shell::start(&store, cx);
    Services {
        fs: Arc::new(arke_remote::RoutingFs::new(
            Arc::new(RealFs),
            Arc::clone(&remotes),
        )),
        shell: Arc::new(crate::remote_shell::RemoteShell::new(
            Arc::new(SystemShell),
            Arc::clone(&remotes),
        )),
        remotes,
    }
}

fn start_folder(request: &PickerRequest) -> PathBuf {
    let current_file = request
        .current_file
        .as_ref()
        .map(|bytes| PathBuf::from(std::ffi::OsString::from_vec(bytes.clone())));
    request
        .current_folder
        .as_ref()
        .map(|bytes| PathBuf::from(std::ffi::OsString::from_vec(bytes.clone())))
        .or_else(|| {
            current_file
                .as_ref()
                .and_then(|path| path.parent().map(Path::to_path_buf))
        })
        .filter(|path| path.is_absolute())
        .unwrap_or_else(|| {
            std::env::var_os("HOME")
                .filter(|h| !h.is_empty())
                .map_or_else(|| PathBuf::from("/"), PathBuf::from)
        })
}

/// Opens Arke's normal workspace and writes the chosen paths to stdout as JSON.
pub(crate) fn run(request: PickerRequest) -> std::process::ExitCode {
    rust_i18n::set_locale(&crate::platform::sys::ui_locale());
    let result = Arc::new(Mutex::new(None));
    let result_for_window = Arc::clone(&result);
    let request_for_window = request.clone();
    let open_error = Arc::new(Mutex::new(None));
    let open_error_for_app = Arc::clone(&open_error);
    gpui_platform::application()
        .with_assets(Assets)
        .with_quit_mode(gpui::QuitMode::LastWindowClosed)
        .run(move |cx| {
            crate::platform::sys::sync_ui_settings(cx);
            let services = services(cx);
            crate::follow_settings::follow_drive_removals(cx, &services);
            let start_path = start_folder(&request_for_window);
            let bounds = WindowBounds::Windowed(gpui::Bounds::centered(
                None,
                crate::window_place::default_window_size(cx),
                cx,
            ));
            let opened = cx.open_window(
                WindowOptions {
                    window_bounds: Some(bounds),
                    titlebar: Some(TitlebarOptions {
                        title: Some("Arke".into()),
                        appears_transparent: true,
                        ..Default::default()
                    }),
                    focus: true,
                    window_min_size: Some(size(
                        crate::theme::scaled_px(720.),
                        crate::theme::scaled_px(480.),
                    )),
                    window_background: if crate::theme::mica() {
                        gpui::WindowBackgroundAppearance::MicaBackdrop
                    } else {
                        gpui::WindowBackgroundAppearance::Opaque
                    },
                    app_id: Some("arke-file-picker".to_owned()),
                    ..Default::default()
                },
                move |window, cx| {
                    cx.new(|cx| {
                        if let Some(hwnd) = crate::shell::window_ref(window) {
                            crate::platform::sys::label_app_window(hwnd);
                        }
                        let mut workspace = Workspace::new(
                            services,
                            start_path,
                            false,
                            None,
                            None,
                            Instant::now(),
                            window,
                            cx,
                        );
                        workspace.set_portal_picker(request_for_window, result_for_window, cx);
                        workspace
                    })
                },
            );
            if let Err(error) = opened {
                log::error!("could not open Arke's portal picker window: {error}");
                *open_error_for_app.lock() = Some(error.to_string());
                cx.quit();
            }
        });
    if open_error.lock().is_some() {
        return std::process::ExitCode::FAILURE;
    }
    let response = result.lock().take().unwrap_or(PickerResponse {
        paths: Vec::new(),
        choices: Vec::new(),
        current_filter: None,
    });
    match serde_json::to_writer(std::io::stdout(), &response) {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            log::error!("could not return the portal picker result: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}
