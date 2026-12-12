//! What the sidebar's events and menu rows do in the window, and the drives' own actions
//! (leave, eject, disconnect, the system's network drive dialogs).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use gpui::{Context, Entity, Window};
use rust_i18n::t;

use super::{Sidebar, SidebarAction, SidebarEvent};
use crate::explorer::Explorer;
use crate::settings::{SettingsStore, SidebarSection};
use crate::shell::PlaceKind;
use crate::workspace::Workspace;

impl Workspace {
    /// Does what the sidebar asked.
    pub(in crate::workspace) fn on_sidebar_event(
        &mut self,
        _: &Entity<Sidebar>,
        event: &SidebarEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            SidebarEvent::Open { path, modifiers } => {
                self.open_clicked(path.clone(), *modifiers, window, cx);
            }
            SidebarEvent::OpenMiddle { path, modifiers } => {
                self.open_middle_clicked(path.clone(), *modifiers, window, cx);
            }
            SidebarEvent::ToggleFolder { path, favorite } => {
                self.toggle_expand(path.clone(), *favorite, cx);
            }
            SidebarEvent::Action(action) => {
                self.run_sidebar_action(action.clone(), window, cx);
            }
            SidebarEvent::OpenMenu { position, items } => {
                self.open_sidebar_menu(*position, items.clone(), cx);
            }
            SidebarEvent::FolderMenu {
                path,
                depth,
                favorite,
                position,
            } => {
                let menu = if *favorite && *depth == 0 {
                    self.favorite_menu(path, cx)
                } else {
                    self.tree_menu(path, *depth, cx)
                };
                self.open_sidebar_menu(*position, menu, cx);
            }
        }
    }

    /// Removes a saved remote location, and its saved password unless another saved location
    /// uses the same account.
    fn forget_remote(&self, url: &Path, cx: &mut Context<Self>) {
        SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(|st| st.forget_remote_place(url), cx);
        });
        let Some(gone) = arke_core::remote::RemoteUrl::from_path(url) else {
            return;
        };
        let still_used = SettingsStore::global(cx)
            .read(cx)
            .settings
            .remote_places
            .iter()
            .filter_map(|p| arke_core::remote::RemoteUrl::from_path(&p.url))
            .any(|u| u.same_origin(&gone));
        if !still_used {
            let remotes = Arc::clone(&self.services.remotes);
            crate::explorer::spawn_thread("remote-forget", move || remotes.forget(&gone));
        }
    }

    #[expect(clippy::too_many_lines, reason = "One arm per sidebar action")]
    pub(in crate::workspace) fn run_sidebar_action(
        &mut self,
        action: SidebarAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // "Show hidden items ›" and the way back from it change the open menu, which stays.
        if let SidebarAction::Layout(layout) = &action
            && layout.stays_open()
        {
            self.open_menu_level(layout, cx);
            return;
        }
        self.menu = None;
        match action {
            SidebarAction::ShelfToHere { .. }
            | SidebarAction::ShelfClear
            | SidebarAction::ShelfRemove(_)
            | SidebarAction::ShelfReveal(_) => self.run_shelf_action(&action, window, cx),
            SidebarAction::OpenRecycleInNewTab => self.open_recycle(true, window, cx),
            SidebarAction::EmptyRecycleBin => {
                self.ask_recycle_whole(crate::recycle_bin::Job::Purge, window, cx);
            }
            SidebarAction::RestoreAllRecycled => {
                self.ask_recycle_whole(crate::recycle_bin::Job::Restore, window, cx);
            }
            SidebarAction::SetRecyclePinned(pinned) => {
                Self::set_recycle_pinned(pinned, cx);
                if pinned {
                    // Back among the favorites: they show, so it does (#308).
                    Self::show_section(SidebarSection::Favorites, true, cx);
                } else {
                    // Off the sidebar it is still a click away, on Home among the drives (#31).
                    self.active_view().update(cx, |e, cx| {
                        e.notice.text = Some(t!("sidebar.recycle_on_home").into_owned());
                        cx.notify();
                    });
                }
            }
            SidebarAction::SetSidebarPeek(on) => Self::set_sidebar_peek(on, cx),
            SidebarAction::Layout(layout) => self.run_layout_action(layout, window, cx),
            SidebarAction::ToggleFollow(on) => self.set_follow(!on, cx),
            SidebarAction::OpenFile(path) => {
                crate::search_history::SearchHistory::record(&path, false, cx);
                let shell = Arc::clone(&self.services.shell);
                crate::explorer::spawn_thread("home-open", move || {
                    if let Err(err) = shell.open(&path, None) {
                        log::info!("cannot open {}: {err}", path.display());
                    }
                });
            }
            SidebarAction::RevealFile(path) => {
                self.run_home_event(&crate::home::HomeEvent::Reveal(path), window, cx);
            }
            SidebarAction::RemoveRecent(path) => {
                self.remove_recent_on_home(&path, cx);
            }
            SidebarAction::CopyPath(path) => {
                let shell = Arc::clone(&self.services.shell);
                crate::explorer::spawn_thread("copy-path", move || {
                    let _ = shell.set_clipboard_text(&path.display().to_string());
                });
            }
            SidebarAction::Properties(path, folder) => {
                self.active_view()
                    .update(cx, |e, cx| e.open_properties(vec![(path, folder)], cx));
            }
            SidebarAction::OpenTerminal(path) => {
                let shell = Arc::clone(&self.services.shell);
                crate::explorer::spawn_thread("terminal", move || {
                    if let Err(e) = shell.open_terminal(&path) {
                        log::info!("terminal at {}: {e}", path.display());
                    }
                });
            }
            SidebarAction::OpenInExplorer(path) => {
                let shell = Arc::clone(&self.services.shell);
                crate::explorer::spawn_thread("reveal", move || {
                    let _ = shell.reveal_in_explorer(&path, false);
                });
            }
            SidebarAction::FormatDrive(path) => {
                let shell = Arc::clone(&self.services.shell);
                let owner = crate::explorer::Explorer::owner_from(window);
                crate::explorer::spawn_thread("format", move || {
                    if let Err(e) = shell.format_drive(&path, owner) {
                        log::info!("format {}: {e}", path.display());
                    }
                });
            }
            SidebarAction::DiskCleanup(path) => {
                let shell = Arc::clone(&self.services.shell);
                crate::explorer::spawn_thread("cleanup", move || {
                    if let Err(e) = shell.disk_cleanup(&path) {
                        log::info!("disk cleanup {}: {e}", path.display());
                    }
                });
            }
            SidebarAction::OpenInNewTab(path) => {
                let at = self.tabs.len();
                self.open_folder_tab(path, at, true, window, cx);
            }
            SidebarAction::TogglePin(path) => {
                let places = Arc::clone(&self.active_view().read(cx).places);
                let mut went = None;
                SettingsStore::global(cx).update(cx, |s, cx| {
                    s.update(|st| went = st.toggle_pin(&path, &places), cx);
                });
                if went == Some(crate::settings::PinPlace::List) {
                    crate::workspace::flash_pin(path);
                    self.active_view().update(cx, |e, cx| {
                        e.notice.text = Some(t!("sidebar.pinned_to_list").into_owned());
                        cx.notify();
                    });
                }
            }
            SidebarAction::MoveToList(path) => {
                let places = Arc::clone(&self.active_view().read(cx).places);
                SettingsStore::global(cx).update(cx, |s, cx| {
                    s.update(|st| st.move_to_list(&path, &places), cx);
                });
            }
            SidebarAction::MoveToTiles(path) => {
                let places = Arc::clone(&self.active_view().read(cx).places);
                SettingsStore::global(cx).update(cx, |s, cx| {
                    s.update(
                        |st| {
                            st.move_to_tiles(&path, &places);
                        },
                        cx,
                    );
                });
            }
            SidebarAction::HistoryJump {
                pane,
                back,
                steps,
                loc,
            } => {
                self.jump_in_history(pane, back, steps, &loc, window, cx);
            }
            SidebarAction::TimelineStep { back, to, .. } => {
                self.timeline_step_to(back, to, window, cx);
            }
            SidebarAction::CloseTab(ix) => self.close_tab(ix, window, cx),
            SidebarAction::DuplicateTab(ix) => self.duplicate_tab(ix, window, cx),
            SidebarAction::CloseOtherTabs(ix) => self.close_other_tabs(ix, window, cx),
            SidebarAction::CloseAllTabs => self.close_all_tabs(window, cx),
            SidebarAction::CloseTabsAfter(ix) => self.close_tabs_after(ix, window, cx),
            SidebarAction::CloseDuplicateTabs => self.close_duplicate_tabs(window, cx),
            SidebarAction::RenameTab(ix) => self.start_tab_rename(ix, window, cx),
            SidebarAction::TogglePinTab(ix) => self.toggle_pin(ix, cx),
            SidebarAction::ReopenClosedTab => {
                self.reopen_closed_tab(&super::super::ReopenClosedTab, window, cx);
            }
            SidebarAction::Unsplit(ix) => {
                let keep = self.tabs.get(ix).map_or(0, |t| t.active_pane);
                self.unsplit(ix, keep, window, cx);
            }
            SidebarAction::CloseSide(ix) => self.close_side(ix, window, cx),
            SidebarAction::SwitchToTab(ix) => self.activate(ix, window, cx),
            SidebarAction::NewTab => {
                self.open_palette(&super::super::OpenPalette, window, cx);
            }
            SidebarAction::OpenWorkspaces
            | SidebarAction::SaveWorkspace
            | SidebarAction::MoreWorkspaces => self.open_workspaces(window, cx),
            SidebarAction::OpenWorkspace { name, .. } => {
                self.open_saved_workspace(&name, window, cx);
            }
            SidebarAction::OpenCommandPalette => {
                self.open_command_palette(&super::super::OpenCommandPalette, window, cx);
            }
            SidebarAction::TabsToSide => {
                SettingsStore::global(cx).update(cx, |s, cx| {
                    s.update(
                        |st| st.tab_layout = crate::settings::TabLayout::Vertical,
                        cx,
                    );
                });
            }
            SidebarAction::MapDrive => {
                // Free drive letters (D to Z), derived from the drives already listed instead of asking the system.
                let used: Vec<char> = self
                    .active_view()
                    .read(cx)
                    .places
                    .iter()
                    .filter(|p| matches!(p.kind, PlaceKind::Drive { .. }))
                    .filter_map(|p| p.path.to_string_lossy().chars().next())
                    .map(|c| c.to_ascii_uppercase())
                    .collect();
                let letters = ('D'..='Z').filter(|c| !used.contains(c)).collect();
                self.open_net_dialog(
                    crate::net_dialog::NetDialogKind::Map { letters },
                    None,
                    window,
                    cx,
                );
            }
            SidebarAction::DisconnectDrive(drive) => self.disconnect_drive(drive, cx),
            SidebarAction::EjectDrive(drive) => self.eject_drive(drive, cx),
            SidebarAction::MountDrive(device) => self.mount_drive(device, cx),
            SidebarAction::ToggleSearchNetwork(path) => {
                crate::global_search::toggle_network(path, cx);
            }
            SidebarAction::RenamePlace(path) => self.start_place_rename(&path, window, cx),
            SidebarAction::RenameFavorite(path) => self.start_favorite_rename(&path, window, cx),
            SidebarAction::ForgetShare(share) => {
                SettingsStore::global(cx).update(cx, |s, cx| {
                    s.update(|st| st.forget_share(&share), cx);
                });
            }
            SidebarAction::ForgetRemote(url) => self.forget_remote(&url, cx),
            SidebarAction::RequireSecure(url) => {
                crate::remote_shell::revoke_insecure_http(&self.services.remotes, &url, cx);
            }
            SidebarAction::WindowMinimize => window.minimize_window(),
            SidebarAction::WindowMaximize => window.zoom_window(),
            SidebarAction::WindowRestore => {
                if let Some(hwnd) = Explorer::owner_from(window) {
                    crate::platform::sys::restore_window(hwnd);
                }
            }
            SidebarAction::WindowClose => window.remove_window(),
            SidebarAction::OpenSettings => {
                self.open_settings(&super::super::OpenSettings, window, cx);
            }
        }
        cx.notify();
    }

    /// Moves every tab showing a folder on `drive` to the user folder, so nothing in Arke keeps
    /// the drive busy. Used by Arke's own eject and when Windows asks to remove the drive.
    pub(crate) fn leave_drive(&mut self, drive: &Path, cx: &mut Context<Self>) {
        let home = super::super::home();
        let views: Vec<_> = self
            .tabs
            .iter()
            .flat_map(|t| t.panes.iter().map(|p| p.view.clone()))
            .collect();
        for view in views {
            let on_drive = view
                .read(cx)
                .display_path()
                .is_some_and(|p| on_drive(p, drive));
            if on_drive {
                // A page over the tab (the Recycle Bin, Home) stays where it is, and the folder
                // it returns to is the user folder with nothing of the drive left.
                let covered = self.keep_pages_over(view.entity_id(), &home);
                let home = home.clone();
                // Pinned tabs too: nothing may keep the drive busy.
                view.update(cx, |v, cx| {
                    if covered {
                        v.leave_removed_drive(home, cx);
                    } else {
                        v.navigate_unlocked(home, arke_core::NavKind::New, cx);
                    }
                });
            }
        }
    }

    /// Mounts an unmounted filesystem, then refreshes the places shown in every active pane.
    pub(in crate::workspace) fn mount_drive(&mut self, device: PathBuf, cx: &mut Context<Self>) {
        let shell = Arc::clone(&self.active_view().read(cx).services.shell);
        let view = self.active_view().clone();
        let (tx, rx) = flume::bounded(1);
        let target = device.clone();
        crate::explorer::spawn_thread("mount-drive", move || {
            let _ = tx.send(shell.mount_drive(&target));
        });
        cx.spawn(async move |this, cx| {
            let result = rx
                .recv_async()
                .await
                .unwrap_or(Err(crate::shell::ShellError::Unsupported));
            let _ = this.update(cx, |this, cx| match result {
                Ok(()) => this.reload_all_places(cx),
                Err(error) => {
                    log::info!("mount {} failed: {error}", device.display());
                    view.update(cx, |v, cx| {
                        v.notice.text = Some(
                            t!("mount.failed", name = device.display(), error = error).into_owned(),
                        );
                        cx.notify();
                    });
                }
            });
        })
        .detach();
    }

    /// Moves tabs on this drive to the user folder first (Arke's own watchers must not block the eject),
    /// then asks Windows to eject. Reports who holds the drive if it is in use.
    fn eject_drive(&mut self, drive: PathBuf, cx: &mut Context<Self>) {
        self.eject_drive_by(drive, false, cx);
    }

    /// [`Self::eject_drive`], by Arke (`windows` false) or by the shell's own eject verb, as File
    /// Explorer's menu does (`windows`). Arke never forces an eject: refused because a program
    /// holds the drive, the notice offers Retry and "Eject with Windows", where Windows asks itself
    /// whether to force it. After Windows' own eject the drive is either gone (ejected) or still
    /// there (its dialog was cancelled, which it doesn't report): only the first is said.
    fn eject_drive_by(&mut self, drive: PathBuf, windows: bool, cx: &mut Context<Self>) {
        self.leave_drive(&drive, cx);
        let shell = Arc::clone(&self.active_view().read(cx).services.shell);
        let view = self.active_view().clone();
        let (tx, rx) = flume::bounded(1);
        let target = drive.clone();
        crate::explorer::spawn_thread("eject", move || {
            // Give tabs time to drop their watchers on this drive.
            std::thread::sleep(std::time::Duration::from_millis(300));
            let result = if windows {
                shell.eject_with_windows(&target).map(|()| !target.exists())
            } else {
                shell.eject_drive(&target).map(|()| true)
            };
            let _ = tx.send(result);
        });
        cx.spawn(async move |this, cx| {
            // No reply (thread gone) has no reason.
            let result = rx
                .recv_async()
                .await
                .unwrap_or(Err(crate::shell::ShellError::Unsupported));
            let name = drive.display().to_string();
            let _ = this.update(cx, |this, cx| {
                let busy = matches!(
                    &result,
                    Err(crate::shell::ShellError::Eject(
                        crate::shell::EjectError::Busy | crate::shell::EjectError::BusyBy { .. }
                    ))
                );
                let notice = match result {
                    Ok(true) => {
                        this.reload_all_places(cx);
                        t!("eject.done", name = name).into_owned()
                    }
                    // Windows' own dialog was cancelled: nothing happened.
                    Ok(false) => return,
                    Err(error) => {
                        log::info!("eject {name} failed: {error}");
                        t!("eject.failed", name = name, error = error).into_owned()
                    }
                };
                let actions = if busy && !windows {
                    Self::eject_actions(&drive, &notice, cx)
                } else {
                    Vec::new()
                };
                view.update(cx, |v, cx| {
                    v.notice.text = Some(notice);
                    v.notice.actions = actions;
                    cx.notify();
                });
            });
        })
        .detach();
    }

    /// Retry and "Eject with Windows" on the notice that `drive` is in use (`notice`).
    fn eject_actions(
        drive: &std::path::Path,
        notice: &str,
        cx: &Context<Self>,
    ) -> Vec<crate::explorer::NoticeAction> {
        let action = |label: String, windows: bool| {
            let workspace = cx.entity().downgrade();
            let drive = drive.to_path_buf();
            crate::explorer::NoticeAction {
                text: notice.to_owned(),
                label: label.into(),
                run: std::rc::Rc::new(move |cx: &mut gpui::App| {
                    let drive = drive.clone();
                    let _ = workspace.update(cx, |ws, cx| ws.eject_drive_by(drive, windows, cx));
                }),
            }
        };
        vec![
            action(t!("toast.retry").into_owned(), false),
            action(t!("eject.with_windows").into_owned(), true),
        ]
    }

    fn disconnect_drive(&mut self, drive: PathBuf, cx: &mut Context<Self>) {
        let shell = Arc::clone(&self.active_view().read(cx).services.shell);
        let view = self.active_view().clone();
        let (tx, rx) = flume::bounded(1);
        let target = drive.clone();
        crate::explorer::spawn_thread("net-disconnect", move || {
            let _ = tx.send(shell.net_disconnect(&target));
        });
        cx.spawn(async move |this, cx| {
            let result = match rx.recv_async().await {
                Ok(result) => result.map_err(|e| e.to_string()),
                Err(_) => Err(String::new()),
            };
            let _ = this.update(cx, |this, cx| match result {
                Ok(()) => this.reload_all_places(cx),
                Err(error) => {
                    log::info!("disconnect {} failed: {error}", drive.display());
                    view.update(cx, |v, cx| {
                        v.notice.text = Some(
                            t!(
                                "net.disconnect_failed",
                                name = drive.display(),
                                error = error
                            )
                            .into_owned(),
                        );
                        cx.notify();
                    });
                }
            });
        })
        .detach();
    }

    /// Windows' own map/disconnect network drive dialog, used when chosen from Arke's dialog.
    /// It has "Reconnect at sign-in", which is left for the user to decide there.
    pub(in crate::workspace) fn system_drive_dialog(
        &mut self,
        map: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let shell = Arc::clone(&self.active_view().read(cx).services.shell);
        let owner = Explorer::owner_from(window);
        let (tx, rx) = flume::bounded(1);
        crate::explorer::spawn_thread("net-drive-dialog", move || {
            let result = if map {
                shell.map_drive_dialog(owner)
            } else {
                shell.disconnect_drive_dialog(owner)
            };
            let _ = tx.send(result);
        });
        cx.spawn(async move |this, cx| match rx.recv_async().await {
            Ok(Ok(true)) => {
                let _ = this.update(cx, |this, cx| {
                    for tab in &this.tabs {
                        for pane in &tab.panes {
                            pane.view.read(cx).reload_places();
                        }
                    }
                });
            }
            Ok(Err(err)) => log::warn!("network drive dialog failed: {err}"),
            _ => {}
        })
        .detach();
    }
}

/// Whether `path` is on the drive whose root is `drive` (letters in any case).
fn on_drive(path: &Path, drive: &Path) -> bool {
    arke_core::watches::volume_key(path)
        .is_some_and(|v| arke_core::watches::volume_key(drive) == Some(v))
}
