//! The sidebar's menus (a folder's, a favorite's, a tab's, the window's, the back and
//! forward history's): their rows, and the panel they are drawn in.

use std::path::Path;

use arke_core::filetype::FileKind;
use gpui::{
    AnimationExt, AnyElement, App, ClickEvent, Context, KeyDownEvent, MouseDownEvent, Pixels,
    Point, SharedString, Window, div, prelude::*, px, svg,
};
use rust_i18n::t;

use super::tree::place_default_name;
use super::{SidebarAction, SidebarRow, row};
use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::explorer::{
    Cues, MenuConfirm, MenuDismiss, MenuDown, MenuEnd, MenuHome, MenuLeft, MenuRight, MenuUp,
    access_key_text, access_text, assign_access, kind_icon,
};
use crate::settings::{FAVORITES_MAX, SettingsStore};
use crate::shell::{Access, PlaceKind};
use crate::theme::{self, UiFont as _};
use crate::workspace::{Tab, Workspace};

/// How many saved workspaces a tab's menu lists by name; the rest are in the Workspaces panel.
const MENU_WORKSPACES: usize = 8;

/// Where a folder's menu was opened, for [`Workspace::folder_menu`].
#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::workspace) enum MenuFor {
    /// A row of the tree under This PC or Network, or a drive or network card on Home; `depth` 0
    /// is the place itself.
    Tree { depth: usize },
    /// A favorite in the sidebar: a tile, a row of a name too long for one, a pinned list row.
    Favorite,
    /// A favorite card on Home (Home shows the tiles only).
    HomeFavorite,
}

/// The icon on the left of a menu row, as the file list's menu has one on each of Arke's own
/// rows. `None`: the row keeps the icon's room empty.
const fn menu_glyph(action: &SidebarAction) -> Option<Icon> {
    use SidebarAction as A;
    Some(match action {
        A::OpenInNewTab(_) | A::OpenRecycleInNewTab | A::SwitchToTab(_) => Icon::TabOpen,
        A::TogglePin(_) | A::SetRecyclePinned(_) | A::TogglePinTab(_) => Icon::Pin,
        A::MoveToList(_) => Icon::ViewList,
        A::MoveToTiles(_) => Icon::ViewGrid,
        A::RenamePlace(_) | A::RenameFavorite(_) | A::RenameTab(_) => Icon::Rename,
        A::OpenTerminal(_) => Icon::Terminal,
        A::OpenInExplorer(_) => Icon::Explorer,
        A::CopyPath(_) => Icon::CopyPath,
        A::Properties(..) => Icon::Info,
        A::OpenFile(_) => Icon::Open,
        A::RevealFile(_) | A::ShelfReveal(_) | A::HistoryJump { .. } | A::TimelineStep { .. } => {
            Icon::Folder
        }
        A::EjectDrive(_) => Icon::ArrowUp,
        A::MountDrive(_) => Icon::Drive,
        A::FormatDrive(_) => Icon::Drive,
        A::DiskCleanup(_) | A::EmptyRecycleBin => Icon::Trash,
        A::DisconnectDrive(_) => Icon::Power,
        A::MapDrive => Icon::NetDrive,
        A::ToggleSearchNetwork(_) => Icon::Search,
        A::RequireSecure(_) => Icon::Globe,
        A::ForgetShare(_)
        | A::ForgetRemote(_)
        | A::RemoveRecent(_)
        | A::ShelfRemove(_)
        | A::ShelfClear
        | A::CloseTab(_)
        | A::CloseSide(_) => Icon::Close,
        A::DuplicateTab(_) => Icon::TabNew,
        A::NewTab => Icon::Plus,
        A::OpenWorkspaces | A::SaveWorkspace => Icon::Workspaces,
        A::OpenCommandPalette => Icon::Bolt,
        A::TabsToSide => Icon::TabsSide,
        A::ReopenClosedTab | A::RestoreAllRecycled => Icon::Restore,
        A::Unsplit(_) => Icon::Split,
        A::ShelfToHere { is_move: false } => Icon::Copy,
        A::ShelfToHere { is_move: true } => Icon::Cut,
        A::WindowMinimize => Icon::WinMin,
        A::WindowMaximize => Icon::WinMax,
        A::WindowRestore => Icon::WinRestore,
        A::WindowClose => Icon::WinClose,
        A::OpenSettings => Icon::Settings,
        A::SetSidebarPeek(_) => Icon::Sidebar,
        A::ToggleFollow(true) => Icon::Check,
        A::Layout(action) => return action.glyph(),
        // The saved workspaces under "Save tabs as workspace…" are a list of names, set in under
        // its icon.
        A::ToggleFollow(false)
        | A::CloseOtherTabs(_)
        | A::CloseAllTabs
        | A::CloseTabsAfter(_)
        | A::CloseDuplicateTabs
        | A::OpenWorkspace { .. }
        | A::MoreWorkspaces => return None,
    })
}

/// The `access.*` name of the letter that picks a row, the same as the file list's menu has for
/// the same command (#795). `None` for the rows that take none: a history folder, a section.
fn access_name(label: &str, action: &SidebarAction) -> Option<&'static str> {
    use SidebarAction as A;
    Some(match action {
        A::OpenInNewTab(_) | A::OpenRecycleInNewTab => "open_tab",
        // "Add" and "Remove" are one row with two texts, and each has its own letter.
        A::TogglePin(_) if label != t!("sidebar.remove_favorite") => "fav_add",
        A::TogglePin(_) | A::SetRecyclePinned(false) => "fav_remove",
        A::EmptyRecycleBin => "empty_bin",
        A::RestoreAllRecycled => "restore_all",
        A::MoveToList(_) => "move_list",
        A::MoveToTiles(_) => "move_tiles",
        A::RenamePlace(_) | A::RenameFavorite(_) => "rename",
        A::DisconnectDrive(_) => "disconnect",
        A::EjectDrive(_) => "eject",
        A::FormatDrive(_) => "format",
        A::DiskCleanup(_) => "cleanup",
        A::ToggleSearchNetwork(_) => "search_net",
        A::ForgetShare(_) | A::ForgetRemote(_) => "forget",
        A::RequireSecure(_) => "secure",
        A::OpenTerminal(_) => "terminal",
        A::OpenInExplorer(_) => "open_explorer",
        A::CopyPath(_) => "copy_path",
        A::Properties(..) => "props",
        A::OpenFile(_) => "open",
        A::RevealFile(_) => "file_location",
        A::TogglePinTab(_) => "pin_tab",
        A::DuplicateTab(_) => "dup_tab",
        A::CloseTab(_) => "close_tab",
        A::CloseOtherTabs(_) => "close_others",
        A::CloseAllTabs => "close_all",
        A::CloseTabsAfter(_) => "close_right",
        A::CloseDuplicateTabs => "close_dups",
        A::RenameTab(_) => "rename_tab",
        A::ReopenClosedTab => "reopen_tab",
        A::Unsplit(_) => "unsplit",
        A::CloseSide(_) => "close_side",
        A::SaveWorkspace => "save_ws",
        A::WindowMinimize => "win_min",
        A::WindowMaximize => "win_max",
        A::WindowRestore => "win_restore",
        A::WindowClose => "win_close",
        A::OpenSettings => "settings",
        A::MapDrive
        | A::MountDrive(_)
        | A::RemoveRecent(_)
        | A::SetSidebarPeek(_)
        | A::ToggleFollow(_)
        | A::ShelfToHere { .. }
        | A::ShelfClear
        | A::ShelfRemove(_)
        | A::ShelfReveal(_)
        | A::HistoryJump { .. }
        | A::TimelineStep { .. }
        | A::SwitchToTab(_)
        | A::NewTab
        | A::OpenWorkspaces
        | A::OpenWorkspace { .. }
        | A::MoreWorkspaces
        | A::OpenCommandPalette
        | A::TabsToSide
        | A::Layout(_)
        | A::SetRecyclePinned(true) => return None,
    })
}

/// The access keys of a menu's rows, one key to one row (`assign_access`).
fn menu_access(items: &[SidebarRow]) -> Vec<Option<Access>> {
    let rows: Vec<(Option<&'static str>, &str)> = items
        .iter()
        .map(|(label, action)| (access_name(label, action), &**label))
        .collect();
    assign_access(&rows)
}

/// A line goes above row `ix`: it starts another group than the row above.
fn line_before(items: &[SidebarRow], ix: usize) -> bool {
    ix.checked_sub(1)
        .and_then(|above| items.get(above))
        .zip(items.get(ix))
        .is_some_and(|((_, a), (_, b))| menu_group(a) != menu_group(b))
}

/// Rows of one group stay together and a line parts the groups, as in the file list's menu: a
/// menu is built in this order, so the lines fall where the kind of action changes.
const fn menu_group(action: &SidebarAction) -> u8 {
    use SidebarAction as A;
    match action {
        A::OpenInNewTab(_)
        | A::OpenRecycleInNewTab
        | A::OpenFile(_)
        | A::RevealFile(_)
        | A::ShelfReveal(_) => 0,
        A::TogglePin(_)
        | A::SetRecyclePinned(_)
        | A::MoveToList(_)
        | A::MoveToTiles(_)
        | A::RenamePlace(_)
        | A::RenameFavorite(_) => 1,
        // The Recycle Bin row's own commands, a group of their own between opening and the
        // favorites' rows; a recent file's own row, after its properties (in another menu).
        A::EmptyRecycleBin | A::RestoreAllRecycled | A::RemoveRecent(_) => 13,
        A::DisconnectDrive(_)
        | A::EjectDrive(_)
        | A::MountDrive(_)
        | A::FormatDrive(_)
        | A::DiskCleanup(_)
        | A::ToggleSearchNetwork(_)
        | A::ForgetShare(_)
        | A::ForgetRemote(_)
        | A::RequireSecure(_)
        | A::MapDrive => 2,
        A::OpenTerminal(_) | A::OpenInExplorer(_) | A::CopyPath(_) | A::Properties(..) => 3,
        A::TogglePinTab(_) | A::RenameTab(_) | A::DuplicateTab(_) => 4,
        A::CloseTab(_)
        | A::CloseOtherTabs(_)
        | A::CloseTabsAfter(_)
        | A::CloseDuplicateTabs
        | A::CloseAllTabs
        | A::ReopenClosedTab => 5,
        A::Unsplit(_) | A::CloseSide(_) => 6,
        A::WindowMinimize | A::WindowMaximize | A::WindowRestore | A::WindowClose => 7,
        A::OpenSettings => 8,
        A::ShelfToHere { .. } => 9,
        A::ShelfClear | A::ShelfRemove(_) => 10,
        A::HistoryJump { .. } | A::TimelineStep { .. } => 11,
        A::SetSidebarPeek(_) => 12,
        A::ToggleFollow(_) => 14,
        // The "All tabs" list: the tabs, then what the title row had no room for.
        A::SwitchToTab(_) => 16,
        A::NewTab | A::OpenWorkspaces => 17,
        // A tab's menu with the tabs in the title bar: what the strip's own row has buttons for.
        A::OpenCommandPalette | A::TabsToSide => 18,
        // Saving the tabs as a workspace, and the saved ones to open.
        A::SaveWorkspace | A::OpenWorkspace { .. } | A::MoreWorkspaces => 19,
        A::Layout(action) => 20 + action.group(),
    }
}

/// Whether `path` is the drive Windows runs from (`%SystemDrive%`).
fn is_system_drive(path: &Path) -> bool {
    std::env::var("SystemDrive").is_ok_and(|d| {
        path.to_string_lossy()
            .trim_end_matches('\\')
            .eq_ignore_ascii_case(d.trim_end_matches('\\'))
    })
}

/// The menu of a recent file on Home. "Open file location" goes to it in Arke, as the same row
/// does for a shortcut in the file list (File Explorer's rows say "Windows File Explorer").
pub(in crate::workspace) fn file_menu(path: &Path) -> Vec<SidebarRow> {
    let path = path.to_path_buf();
    vec![
        row(t!("menu.open"), SidebarAction::OpenFile(path.clone())),
        row(
            t!("menu.open_file_location"),
            SidebarAction::RevealFile(path.clone()),
        ),
        row(t!("menu.copy_path"), SidebarAction::CopyPath(path.clone())),
        row(
            t!("menu.properties"),
            SidebarAction::Properties(path.clone(), false),
        ),
        row(t!("menu.remove_recent"), SidebarAction::RemoveRecent(path)),
    ]
}

pub(in crate::workspace) struct SidebarMenu {
    position: Point<Pixels>,
    items: Vec<(SharedString, SidebarAction)>,
    /// The tabs when it opened: rows name tabs by index, so a tab opened or closed meanwhile
    /// would make them act on the wrong one; the menu closes instead.
    tabs: Vec<u64>,
    /// The window it is drawn in (`popup.rs`).
    popup: crate::popup::Single,
    /// The keys while it is open: its element in the window takes the keyboard when it is first
    /// drawn, so the arrow keys, Enter and Esc work and a screen reader is in the menu (#795).
    focus: gpui::FocusHandle,
    /// Whether it has taken the keyboard yet.
    has_keys: bool,
    /// The row the arrow keys are on.
    highlighted: Option<usize>,
    /// While a list opened from a row ("Show hidden items ›") is shown in its place: the rows it
    /// came from and that row, which Left and its first row go back to.
    parent: Option<(Vec<SidebarRow>, usize)>,
    /// The letter that picks each row (#795), and whether the underlines are drawn.
    access: Vec<Option<Access>>,
    cues: Cues,
}

/// The second, dimmer text of a menu row: the folder a history entry is in.
fn menu_detail(action: &SidebarAction) -> Option<SharedString> {
    match action {
        SidebarAction::HistoryJump { loc, .. } | SidebarAction::TimelineStep { loc, .. } => loc
            .as_folder()
            .and_then(arke_core::path::parent)
            .map(|p| p.display().to_string().into()),
        // How many tabs a saved workspace opens, as its row in the Workspaces panel says.
        SidebarAction::OpenWorkspace { tabs, .. } => {
            Some(tn!("workspaces.tabs", *tabs).into_owned().into())
        }
        _ => None,
    }
}

impl Workspace {
    /// The menu of a favorite in the sidebar, on a tile or in the list.
    pub(super) fn favorite_menu(&self, path: &Path, cx: &mut Context<Self>) -> Vec<SidebarRow> {
        self.folder_menu(path, MenuFor::Favorite, cx)
    }

    /// The menu of a folder, wherever it is: the tree, a favorite (tile, list row or card on
    /// Home), a drive or network card on Home. One builder, so the same folder has the same rows
    /// in the same order everywhere, and drives only add their own:
    /// open in a new tab | favorites (add or remove, move, rename) | drive or network place
    /// (disconnect, eject, format, cleanup, search, forget) | Terminal, File Explorer, copy path,
    /// properties.
    /// Built when the menu opens, not each time the row is drawn.
    #[expect(clippy::too_many_lines, reason = "the groups of rows, top to bottom")]
    pub(in crate::workspace) fn folder_menu(
        &self,
        path: &Path,
        at: MenuFor,
        cx: &mut Context<Self>,
    ) -> Vec<SidebarRow> {
        let place = path.to_path_buf();
        let store = SettingsStore::global(cx);
        let view = self.active_view().read(cx);
        let places = &view.places;
        let settings = &store.read(cx).settings;
        let favorite = matches!(at, MenuFor::Favorite | MenuFor::HomeFavorite);
        // The place itself (a drive, a network place, a favorite), not a folder in its tree.
        let top = !matches!(at, MenuFor::Tree { depth } if depth > 0);
        if top
            && places
                .iter()
                .any(|p| p.path == path && p.kind == PlaceKind::UnmountedDrive)
        {
            return vec![row(t!("sidebar.mount"), SidebarAction::MountDrive(place))];
        }
        let mut items = vec![row(
            t!("sidebar.open_in_new_tab"),
            SidebarAction::OpenInNewTab(place.clone()),
        )];

        // Favorites. "Add" and "Remove" take the same row, so it stays put either way.
        items.push(row(
            if settings.is_pinned(path, places) {
                t!("sidebar.remove_favorite")
            } else {
                t!("sidebar.add_favorite")
            },
            SidebarAction::TogglePin(place.clone()),
        ));
        let on_tiles = settings.tiles(places).iter().any(|p| p == path);
        let in_list = settings.pinned.iter().any(|p| p == path);
        if on_tiles && favorite {
            items.push(row(
                // Home shows the tiles only: there is no list below them there.
                if at == MenuFor::HomeFavorite {
                    t!("home.move_to_sidebar_list")
                } else {
                    t!("sidebar.move_to_list")
                },
                SidebarAction::MoveToList(place.clone()),
            ));
        } else if in_list && top && settings.tiles(places).len() < FAVORITES_MAX {
            items.push(row(
                t!("sidebar.move_to_tiles"),
                SidebarAction::MoveToTiles(place.clone()),
            ));
        }
        if favorite {
            // The name the favorite shows (#259), not the place's.
            items.push(row(
                t!("menu.rename"),
                SidebarAction::RenameFavorite(place.clone()),
            ));
        } else if top && place_default_name(settings, places, path).is_some() {
            items.push(row(
                t!("menu.rename"),
                SidebarAction::RenamePlace(place.clone()),
            ));
        }

        // A drive's or network place's own rows.
        if top {
            let kind = places.iter().find(|p| p.path == path).map(|p| p.kind);
            let mapped = matches!(kind, Some(PlaceKind::Drive { remote: true, .. }));
            let drive = matches!(kind, Some(PlaceKind::Drive { remote: false, .. }));
            let net_place = settings.net_places.iter().any(|p| p == path);
            if mapped {
                items.push(row(
                    t!("sidebar.disconnect_drive"),
                    SidebarAction::DisconnectDrive(place.clone()),
                ));
            }
            if drive && view.services.shell.is_ejectable(path) {
                items.push(row(
                    if cfg!(target_os = "linux") {
                        t!("sidebar.unmount")
                    } else {
                        t!("sidebar.eject")
                    },
                    SidebarAction::EjectDrive(place.clone()),
                ));
            }
            // A disc can't be formatted or cleaned up here: File Explorer doesn't offer either.
            if drive && !view.services.shell.is_optical(path) {
                if !is_system_drive(path) {
                    items.push(row(
                        t!("menu.format_drive"),
                        SidebarAction::FormatDrive(place.clone()),
                    ));
                }
                items.push(row(
                    t!("menu.disk_cleanup"),
                    SidebarAction::DiskCleanup(place.clone()),
                ));
            }
            if mapped || net_place {
                items.push(row(
                    if crate::global_search::is_searched(settings, path) {
                        t!("sidebar.unsearch_network")
                    } else {
                        t!("sidebar.search_network")
                    },
                    SidebarAction::ToggleSearchNetwork(place.clone()),
                ));
            }
            if net_place {
                items.push(row(
                    t!("sidebar.forget_share"),
                    SidebarAction::ForgetShare(place.clone()),
                ));
            }
            if settings.remote_places.iter().any(|p| p.url == path) {
                // Only offered once plain http was allowed for it, so the choice stays visible
                // and can be taken back (#252).
                if crate::remote_shell::insecure_http_allowed(&self.services.remotes, path) {
                    items.push(row(
                        t!("sidebar.require_secure"),
                        SidebarAction::RequireSecure(place.clone()),
                    ));
                }
                items.push(row(
                    t!("sidebar.forget_share"),
                    SidebarAction::ForgetRemote(place.clone()),
                ));
            }
        }

        // What the file list's menu has for a folder. An SFTP or WebDAV location is no folder
        // Windows can open; a bare `\\server` only lists its shares (no Terminal or Properties).
        let remote = arke_core::remote::is_remote(path);
        let server = arke_core::net::bare_server(path).is_some();
        if !remote && !server {
            items.push(row(
                t!("menu.open_terminal"),
                SidebarAction::OpenTerminal(place.clone()),
            ));
        }
        if !remote {
            items.push(row(
                t!("menu.open_in_explorer"),
                SidebarAction::OpenInExplorer(place.clone()),
            ));
        }
        items.push(row(
            t!("menu.copy_path"),
            SidebarAction::CopyPath(place.clone()),
        ));
        if !remote && !server {
            items.push(row(
                t!("menu.properties"),
                SidebarAction::Properties(place, true),
            ));
        }
        items
    }

    /// The menu of a place's row in the tree (`depth` 0) or of a folder in its tree, and of a
    /// drive or network card on Home.
    pub(in crate::workspace) fn tree_menu(
        &self,
        path: &Path,
        depth: usize,
        cx: &mut Context<Self>,
    ) -> Vec<SidebarRow> {
        self.folder_menu(path, MenuFor::Tree { depth }, cx)
    }

    // --- Context menu ---

    /// Row `ix` of the open menu, held to be chosen later (`run_menu_row_for_test`): a click
    /// that arrives after the menu closed under it, which a test can't time through the window.
    #[cfg(test)]
    pub(crate) fn menu_row_for_test(&self, ix: usize) -> Option<crate::workspace::nav::MenuRow> {
        let tabs = self.tab_ids();
        self.menu
            .as_ref()
            .filter(|m| m.tabs == tabs)?
            .items
            .get(ix)
            .map(|(_, a)| crate::workspace::nav::MenuRow(a.clone()))
    }

    pub(in crate::workspace) fn open_sidebar_menu(
        &mut self,
        position: Point<Pixels>,
        items: Vec<(SharedString, SidebarAction)>,
        cx: &mut Context<Self>,
    ) {
        let tabs = self.tab_ids();
        // As a Windows menu: the underlines come with the first key, unless it is set to show
        // them always or the menu was opened from the keyboard (`show_menu_cues`).
        let mut cues = Cues::default();
        if crate::platform::sys::keyboard_cues_always() {
            cues.pressed();
        }
        self.menu = Some(SidebarMenu {
            position,
            access: menu_access(&items),
            cues,
            items,
            tabs,
            popup: crate::popup::Single::new(),
            focus: cx.focus_handle(),
            has_keys: false,
            highlighted: None,
            parent: None,
        });
        cx.stop_propagation();
        cx.notify();
    }

    /// "Show hidden items ›" (`action`): the open menu lists the area's hidden items in its place,
    /// under a first row that goes back; that row (or Left) brings the menu it came from back, on
    /// the row that opened the list. The keyboard stays in the menu, on the first item when it
    /// was used to get here.
    pub(in crate::workspace) fn open_menu_level(
        &mut self,
        action: &super::super::arrange::LayoutAction,
        cx: &mut Context<Self>,
    ) {
        use super::super::arrange::LayoutAction;
        let hidden = match action {
            LayoutAction::Hidden(area) => SettingsStore::try_global(cx)
                .map_or_else(Vec::new, |s| {
                    crate::layout::hidden_items(*area, &s.read(cx).settings)
                }),
            _ => Vec::new(),
        };
        let Some(menu) = self.menu.as_mut() else {
            return;
        };
        let keyed = menu.highlighted.is_some();
        match action {
            LayoutAction::Hidden(_) => {
                let from = menu.highlighted.or_else(|| {
                    menu.items
                        .iter()
                        .position(|(_, a)| matches!(a, SidebarAction::Layout(l) if l.opens_list()))
                });
                let mut rows: Vec<SidebarRow> = vec![row(
                    t!("layout.show_hidden"),
                    SidebarAction::Layout(LayoutAction::Back),
                )];
                rows.extend(
                    hidden.into_iter().map(|item| {
                        row(item.name(), SidebarAction::Layout(LayoutAction::Show(item)))
                    }),
                );
                let parent = std::mem::replace(&mut menu.items, rows);
                menu.parent = Some((parent, from.unwrap_or(0)));
                // On the first item, or on the way back when nothing is hidden any more.
                let first = usize::from(menu.items.len() > 1);
                menu.highlighted = keyed.then_some(first);
            }
            LayoutAction::Back => {
                let Some((items, at)) = menu.parent.take() else {
                    return;
                };
                menu.items = items;
                menu.highlighted = keyed.then_some(at);
            }
            _ => return,
        }
        menu.access = menu_access(&menu.items);
        cx.notify();
    }

    /// The open menu was opened from the keyboard: its access keys are underlined from the start.
    pub(in crate::workspace) fn show_menu_cues(&mut self) {
        if let Some(menu) = self.menu.as_mut() {
            menu.cues.pressed();
        }
    }

    /// The open menu is a back or forward menu with `pane`'s folders.
    pub(in crate::workspace) fn menu_lists_history_of(&self, pane: gpui::EntityId) -> bool {
        self.menu.as_ref().is_some_and(|m| {
            m.items
                .iter()
                .any(|(_, a)| matches!(a, SidebarAction::HistoryJump { pane: p, .. } if *p == pane))
        })
    }

    /// The labels of the open menu (a tab's, a place's, the back or forward history).
    #[cfg(test)]
    pub(crate) fn menu_labels(&self) -> Option<Vec<String>> {
        let menu = self.menu.as_ref()?;
        Some(menu.items.iter().map(|(l, _)| l.to_string()).collect())
    }

    /// The second line of each row of the open menu ("" for none).
    #[cfg(test)]
    pub(crate) fn menu_details(&self) -> Option<Vec<String>> {
        let menu = self.menu.as_ref()?;
        Some(
            menu.items
                .iter()
                .map(|(_, a)| menu_detail(a).map_or_default(|d| d.to_string()))
                .collect(),
        )
    }

    /// Which rows of the open menu have a check.
    #[cfg(test)]
    pub(crate) fn menu_checks(&self) -> Option<Vec<bool>> {
        let menu = self.menu.as_ref()?;
        Some(
            menu.items
                .iter()
                .map(|(_, a)| matches!(a, SidebarAction::ToggleFollow(true)))
                .collect(),
        )
    }

    /// The window the open menu is drawn in.
    #[cfg(test)]
    pub(crate) fn menu_window(&self) -> Option<gpui::AnyWindowHandle> {
        self.menu.as_ref()?.popup.window()
    }

    fn tab_ids(&self) -> Vec<u64> {
        self.tabs.iter().map(|t| t.id).collect()
    }

    /// Closes the open menu if tabs were opened or closed since it opened (before paint, and
    /// before running a row).
    pub(in crate::workspace) fn drop_stale_menu(&mut self) {
        // Once a frame: the tabs are only listed while a menu is open.
        if self.menu.is_some() {
            let tabs = self.tab_ids();
            if self.menu.as_ref().is_some_and(|m| m.tabs != tabs) {
                self.menu = None;
            }
        }
    }

    /// The row of the open menu the arrow keys are on.
    #[cfg(test)]
    pub(crate) fn menu_highlighted(&self) -> Option<usize> {
        self.menu.as_ref()?.highlighted
    }

    /// The open menu takes the keyboard the first time it is drawn, wherever it was opened from
    /// (a click, Shift+F10 on Home), and gives it back once it closes: to where it was, unless
    /// what the menu ran put it somewhere else (#795). The window's popups never take the focus,
    /// so the keys and what a screen reader reads stay in this window (`popup.rs`).
    fn sync_menu_keys(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.menu.as_mut() {
            Some(menu) if !menu.has_keys => {
                menu.has_keys = true;
                let mine = menu.focus.clone();
                match (self.menu_return.as_mut(), window.focused(cx)) {
                    // From another menu: still back to where the keyboard was before that one.
                    (Some((_, was)), now) if now.as_ref().is_none_or(|now| now == was) => {
                        *was = mine;
                    }
                    (_, Some(now)) => self.menu_return = Some((now, mine)),
                    (_, None) => {}
                }
                window.focus(&menu.focus, cx);
            }
            Some(_) => {}
            None => {
                if let Some((back, menu)) = self.menu_return.take()
                    && window.focused(cx).is_none_or(|now| now == menu)
                {
                    window.focus(&back, cx);
                }
            }
        }
    }

    /// Whether the open menu has the keyboard.
    pub(in crate::workspace) fn menu_has_keys(&self, window: &Window) -> bool {
        self.menu
            .as_ref()
            .is_some_and(|m| m.has_keys && m.focus.is_focused(window))
    }

    /// Up and Down: the row before or after, round the ends, as in a Windows menu.
    fn sidebar_menu_step(&mut self, forward: bool, cx: &mut Context<Self>) {
        let Some(menu) = self.menu.as_mut() else {
            return;
        };
        let count = menu.items.len();
        if count == 0 {
            return;
        }
        menu.highlighted = Some(match (menu.highlighted, forward) {
            (None, true) => 0,
            (None, false) => count - 1,
            (Some(ix), true) => (ix + 1) % count,
            (Some(ix), false) => (ix + count - 1) % count,
        });
        cx.notify();
    }

    /// Home and End: the first or the last row.
    fn sidebar_menu_edge(&mut self, last: bool, cx: &mut Context<Self>) {
        let Some(menu) = self.menu.as_mut() else {
            return;
        };
        let Some(end) = menu.items.len().checked_sub(1) else {
            return;
        };
        menu.highlighted = Some(if last { end } else { 0 });
        cx.notify();
    }

    /// Enter: runs the highlighted row, as its click does (nothing when it can't run now).
    fn sidebar_menu_confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.drop_stale_menu();
        let Some((_, action)) = self
            .menu
            .as_ref()
            .and_then(|m| m.highlighted.and_then(|ix| m.items.get(ix)))
        else {
            return;
        };
        let action = action.clone();
        if self.menu_row_enabled(&action) {
            self.run_sidebar_action(action, window, cx);
        }
        cx.notify();
    }

    /// A letter or digit: runs the row with that access key (#795), as Windows does. Any key
    /// shows the underlines. Ctrl and Alt make it a shortcut of something else.
    fn sidebar_menu_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mods = event.keystroke.modifiers;
        if mods.control || mods.alt || mods.platform || mods.function {
            return;
        }
        let Some(menu) = self.menu.as_mut() else {
            return;
        };
        menu.cues.pressed();
        cx.notify();
        let mut chars = event
            .keystroke
            .key_char
            .as_deref()
            .unwrap_or_default()
            .chars();
        let (Some(typed), None) = (chars.next(), chars.next()) else {
            return;
        };
        if !typed.is_alphanumeric() {
            return;
        }
        cx.stop_propagation();
        // One row has a key (`assign_access`); a row that can't run now doesn't answer to it.
        let hit = self.menu.as_ref().and_then(|menu| {
            menu.access.iter().enumerate().find_map(|(ix, access)| {
                let (_, action) = menu.items.get(ix)?;
                (access.is_some_and(|a| a.matches(typed)) && self.menu_row_enabled(action))
                    .then_some(ix)
            })
        });
        if let Some(ix) = hit {
            if let Some(menu) = self.menu.as_mut() {
                menu.highlighted = Some(ix);
            }
            self.sidebar_menu_confirm(window, cx);
        }
    }

    /// The open menu's rows as a screen reader is told them, under the element that has the keys,
    /// the highlighted one read as focused: a screen reader follows the active window only, and
    /// the menu's own window never is (#322, #795). Only while one is attached.
    fn told_menu_rows(&self, cx: &App) -> Vec<AnyElement> {
        let Some(menu) = self.menu.as_ref().filter(|_| crate::a11y::active()) else {
            return Vec::new();
        };
        menu.items
            .iter()
            .enumerate()
            .map(|(ix, (label, action))| {
                let checked = matches!(action, SidebarAction::ToggleFollow(true));
                div()
                    .id(("sidebar-menu-a11y", ix))
                    .a11y_menu_item(
                        label.clone(),
                        self.menu_row_enabled(action),
                        checked,
                        menu.highlighted == Some(ix),
                    )
                    .when_some(
                        self.menu_shortcut(action, cx),
                        gpui::StatefulInteractiveElement::aria_keyshortcuts,
                    )
                    .when_some(menu.access.get(ix).copied().flatten(), |d, access| {
                        gpui::StatefulInteractiveElement::aria_access_key(
                            d,
                            access_key_text(access),
                        )
                    })
                    .into_any_element()
            })
            .collect()
    }

    /// While the tab, sidebar or history menu is open, what stays in the window: its keys, the
    /// rows as a screen reader is told them, and closing it on a press anywhere in the window. The
    /// menu is drawn in a window of its own (`popup.rs`).
    pub(in crate::workspace) fn render_sidebar_menu(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        self.sync_menu_keys(window, cx);
        let told = self.told_menu_rows(cx);
        let menu = self.menu.as_mut()?;
        let focus = menu.focus.clone();
        let at = crate::popup::to_screen(window, menu.position);
        menu.popup.ensure(
            || crate::popup::Anchor::At(at.0, at.1),
            |this: &mut Self| this.menu.as_mut().map(|m| &mut m.popup),
            Self::sidebar_menu_panel,
            |this, _, cx| {
                this.menu = None;
                cx.notify();
            },
            window,
            cx,
        );
        Some(
            div()
                .id("sidebar-menu-keys")
                .role(gpui::Role::Menu)
                .when(crate::a11y::active(), |d| {
                    d.aria_label(t!("a11y.context_menu").into_owned())
                })
                .children(told)
                .absolute()
                .size_0()
                // The same keys as the file list's menu (`explorer/menu.rs`).
                .key_context("ContextMenu")
                .track_focus(&focus)
                .on_action(cx.listener(|this, _: &MenuUp, _, cx| {
                    this.sidebar_menu_step(false, cx);
                }))
                .on_action(cx.listener(|this, _: &MenuDown, _, cx| {
                    this.sidebar_menu_step(true, cx);
                }))
                .on_action(cx.listener(|this, _: &MenuHome, _, cx| {
                    this.sidebar_menu_edge(false, cx);
                }))
                .on_action(cx.listener(|this, _: &MenuEnd, _, cx| {
                    this.sidebar_menu_edge(true, cx);
                }))
                // Right opens the list a row opens ("Show hidden items ›"), Left goes back from
                // it; otherwise they do nothing (and don't reach what is behind).
                .on_action(cx.listener(|this, _: &MenuLeft, _, cx| {
                    if this.menu.as_ref().is_some_and(|m| m.parent.is_some()) {
                        this.open_menu_level(&super::super::arrange::LayoutAction::Back, cx);
                    }
                }))
                .on_action(cx.listener(|this, _: &MenuRight, _, cx| {
                    let opens = this.menu.as_ref().and_then(|m| {
                        let (_, action) = m.items.get(m.highlighted?)?;
                        match action {
                            SidebarAction::Layout(layout) if layout.opens_list() => {
                                Some(layout.clone())
                            }
                            _ => None,
                        }
                    });
                    if let Some(layout) = opens {
                        this.open_menu_level(&layout, cx);
                    }
                }))
                .on_action(cx.listener(|this, _: &MenuConfirm, window, cx| {
                    this.sidebar_menu_confirm(window, cx);
                }))
                .on_action(cx.listener(|this, _: &MenuDismiss, _, cx| {
                    this.menu = None;
                    cx.notify();
                }))
                .on_key_down(cx.listener(Self::sidebar_menu_key))
                .on_mouse_down_out(cx.listener(|this, _: &MouseDownEvent, _, cx| {
                    this.menu = None;
                    cx.notify();
                }))
                .into_any_element(),
        )
    }

    /// The key or click shown on the right of a menu row, as the file list's menu shows its
    /// keys: Ctrl+click for "Open in new tab" (nothing else tells it), and the tab and window
    /// keys as they are set in Settings.
    fn menu_shortcut(&self, action: &SidebarAction, cx: &App) -> Option<SharedString> {
        use SidebarAction as A;
        let store = SettingsStore::try_global(cx);
        let key = |id: &str| {
            let overrides = store
                .as_ref()
                .map_or_else(Default::default, |s| s.read(cx).settings.shortcuts.clone());
            crate::commands::find(id)
                .and_then(|c| crate::commands::shown_key(c, &overrides, cx))
                .map(SharedString::from)
        };
        match action {
            A::OpenInNewTab(_) | A::OpenRecycleInNewTab => {
                Some(t!("menu.ctrl_click").into_owned().into())
            }
            // The key works on the active tab: the whole tab unless it is split, else its active
            // side.
            A::CloseTab(ix)
                if *ix == self.active && !self.tabs.get(*ix).is_some_and(Tab::is_split) =>
            {
                key("close_tab")
            }
            A::CloseSide(ix) if *ix == self.active => key("close_tab"),
            A::ReopenClosedTab => key("reopen_closed_tab"),
            A::OpenSettings => key("open_settings"),
            A::OpenCommandPalette => key("command_palette"),
            A::NewTab => key("go_to_folder"),
            A::WindowClose => Some("Alt+F4".into()),
            A::Layout(action) => action.shortcut(),
            _ => None,
        }
    }

    /// Whether a menu row can run now; one that can't is shown gray (Reopen closed tab with none
    /// closed).
    fn menu_row_enabled(&self, action: &SidebarAction) -> bool {
        !matches!(action, SidebarAction::ReopenClosedTab) || !self.closed.is_empty()
    }

    /// The tab, sidebar or history menu's panel, drawn in its own window. It looks like the file
    /// list's menu: an icon on each row, the key on the right, lines between groups of rows.
    #[expect(
        clippy::too_many_lines,
        reason = "one row builder, shared by every sidebar menu"
    )]
    fn sidebar_menu_panel(
        &mut self,
        max_h: Pixels,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let menu = self.menu.as_ref()?;
        let owner = menu.popup.owner();
        let mut rows: Vec<AnyElement> = Vec::with_capacity(menu.items.len() * 2);
        for (ix, (label, action)) in menu.items.iter().enumerate() {
            if line_before(&menu.items, ix) {
                rows.push(
                    div()
                        // A screen reader tells the groups apart by the line, as the eye does.
                        .id(("sidebar-menu-line", ix))
                        .role(gpui::Role::Splitter)
                        .h(px(1.))
                        .my(theme::s_4())
                        .mx(theme::s_8())
                        .bg(theme::line())
                        .into_any_element(),
                );
            }
            let action = action.clone();
            let folder = matches!(
                action,
                SidebarAction::HistoryJump { .. } | SidebarAction::TimelineStep { .. }
            );
            // Where a history folder is, so two folders of the same name tell apart.
            let detail = menu_detail(&action);
            let shortcut = self.menu_shortcut(&action, cx);
            let enabled = self.menu_row_enabled(&action);
            // "Expand to open folder" in the menu of the sidebar's empty space has its check.
            let checked = matches!(action, SidebarAction::ToggleFollow(true));
            // A history folder is drawn as a folder; the other rows get their command's icon.
            let glyph = if folder { None } else { menu_glyph(&action) };
            let mark = div()
                .size(theme::icon())
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .when(folder, |d| {
                    d.child(kind_icon(FileKind::Folder, theme::icon()))
                })
                .children(glyph.map(|glyph| {
                    svg()
                        .path(glyph.path())
                        .size(theme::icon())
                        .text_color(if enabled {
                            theme::text_muted()
                        } else {
                            theme::text_disabled()
                        })
                }));
            let highlighted = menu.highlighted == Some(ix);
            let access = menu.access.get(ix).copied().flatten();
            rows.push(
                div()
                    .id(("sidebar-menu-item", ix))
                    .a11y_menu_item(label.clone(), enabled, checked, false)
                    .when_some(
                        shortcut.clone(),
                        gpui::StatefulInteractiveElement::aria_keyshortcuts,
                    )
                    .when_some(access, |d, access| {
                        gpui::StatefulInteractiveElement::aria_access_key(
                            d,
                            access_key_text(access),
                        )
                    })
                    .h(theme::h_ctl_sm() + theme::s_4())
                    .mx(theme::s_4())
                    .px(theme::s_8())
                    .flex()
                    .items_center()
                    .gap(theme::s_8())
                    .rounded(theme::r_8())
                    .when(enabled, |d| {
                        d.cursor_pointer().hover(|s| s.bg(theme::wash()))
                    })
                    // The row the arrow keys are on, as the file list's menu shows it.
                    .when(highlighted, |d| d.bg(theme::wash()))
                    .when(!enabled, |d| d.text_color(theme::text_disabled()))
                    .child(mark)
                    .child(
                        div()
                            .when(folder, gpui::Styled::flex_none)
                            .when(!folder, |d| d.flex_1().min_w_0().truncate())
                            .child(access_text(label.clone(), access, menu.cues)),
                    )
                    .when_some(detail, |d, detail| {
                        d.child(
                            div()
                                .min_w_0()
                                .max_w(crate::theme::scaled_px(320.))
                                .truncate()
                                .text_size(theme::fs_12())
                                .text_color(theme::text_muted())
                                .child(detail),
                        )
                    })
                    .when_some(shortcut, |d, s| {
                        d.child(
                            div()
                                .flex_none()
                                .pl(theme::s_16())
                                .text_size(theme::fs_12())
                                .text_color(theme::text_subtle())
                                .child(s),
                        )
                    })
                    // "Show hidden items ›": it opens a list.
                    .when(
                        matches!(&action, SidebarAction::Layout(layout) if layout.opens_list()),
                        |d| {
                            d.child(
                                svg()
                                    .path(Icon::ChevronRight.path())
                                    .flex_none()
                                    .size(theme::icon_sm())
                                    .text_color(theme::text_subtle()),
                            )
                        },
                    )
                    .on_click(crate::popup::listener_in(
                        owner,
                        cx,
                        move |this, _: &ClickEvent, window, cx| {
                            this.drop_stale_menu();
                            if this.menu.is_some() && enabled {
                                this.run_sidebar_action(action.clone(), window, cx);
                            }
                            cx.notify();
                        },
                    ))
                    .into_any_element(),
            );
        }
        Some(
            div()
                .id("sidebar-menu")
                .role(gpui::Role::Menu)
                .occlude()
                // As wide as the file list's menu at least.
                .min_w(crate::theme::scaled_px(240.))
                .max_h(max_h)
                .overflow_y_scroll()
                .py(theme::s_4())
                .rounded(theme::r_12())
                .bg(theme::overlay())
                .shadow(theme::elev_menu())
                .ui_font()
                .text_size(theme::fs_14())
                .text_color(theme::text())
                .children(rows)
                // Like the list's context menu: fades in, again for each new menu.
                .with_animation(
                    gpui::ElementId::Name(format!("sidebar-menu-{:?}", menu.position).into()),
                    crate::motion::menu_enter(),
                    crate::motion::fade_in,
                )
                .into_any_element(),
        )
    }

    /// Right click on the draggable title bar area: Arke's window menu instead of the Windows system menu.
    pub(crate) fn open_window_menu(
        &mut self,
        position: Point<Pixels>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let items = Self::window_menu_rows(window);
        self.open_sidebar_menu(position, items, cx);
    }

    /// Right click on the tab strip's own row after its tabs: the window menu, then "Edit
    /// layout…", which can't be hidden away from here.
    pub(crate) fn open_strip_menu(
        &mut self,
        position: Point<Pixels>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let mut items = Self::window_menu_rows(window);
        items.push(super::super::arrange::edit_row());
        self.open_sidebar_menu(position, items, cx);
    }

    /// The rows of the window menu.
    fn window_menu_rows(window: &Window) -> Vec<(SharedString, SidebarAction)> {
        let size = if window.is_maximized() {
            (t!("window.restore"), SidebarAction::WindowRestore)
        } else {
            (t!("window.maximize"), SidebarAction::WindowMaximize)
        };
        vec![
            // As in a browser's menu on the tab bar's empty space (#668).
            (
                t!("sidebar.reopen_closed_tab").to_string().into(),
                SidebarAction::ReopenClosedTab,
            ),
            (
                t!("window.minimize").to_string().into(),
                SidebarAction::WindowMinimize,
            ),
            (size.0.to_string().into(), size.1),
            (
                t!("window.close").to_string().into(),
                SidebarAction::WindowClose,
            ),
            (
                t!("settings.menu").to_string().into(),
                SidebarAction::OpenSettings,
            ),
        ]
    }

    // --- Tabs ---

    /// The Tabs heading's menu in the sidebar: saving the tabs as a workspace and the saved ones
    /// to open, then where the heading goes and the sidebar's own rows.
    pub(super) fn tabs_heading_menu(cx: &App) -> Vec<SidebarRow> {
        let mut items = Self::workspace_menu_rows(cx);
        items.extend(super::sections::item_menu(crate::layout::Item::Tabs, cx));
        items
    }

    /// "Save tabs as workspace…", then the saved workspaces by name, each opened with one click
    /// (#829): the first [`MENU_WORKSPACES`] of them, and "More workspaces…" for the rest.
    fn workspace_menu_rows(cx: &App) -> Vec<SidebarRow> {
        let mut items = vec![row(
            t!("workspaces.save_tabs"),
            SidebarAction::SaveWorkspace,
        )];
        let Some(store) = crate::saved_workspaces::WorkspaceStore::try_global(cx) else {
            return items;
        };
        let list = store.read(cx).workspaces().list();
        items.extend(list.iter().take(MENU_WORKSPACES).map(|saved| {
            (
                SharedString::from(saved.name.clone()),
                SidebarAction::OpenWorkspace {
                    name: saved.name.clone(),
                    tabs: saved.tabs.len(),
                },
            )
        }));
        if list.len() > MENU_WORKSPACES {
            items.push(row(t!("workspaces.more"), SidebarAction::MoreWorkspaces));
        }
        items
    }

    #[expect(
        clippy::too_many_lines,
        reason = "a tab's menu rows in order, each with when it shows"
    )]
    pub(super) fn tab_menu(&self, ix: usize, cx: &App) -> Vec<(SharedString, SidebarAction)> {
        let pinned = self.tabs.get(ix).is_some_and(|t| t.pinned);
        let split = self.tabs.get(ix).is_some_and(Tab::is_split);
        // The tab's folder can go in the sidebar's favorites (the same as a folder's own menu:
        // the tiles, then the list below once they are full).
        let folder = self
            .tabs
            .get(ix)
            .map(Tab::view)
            .filter(|view| self.page_title(view.entity_id()).is_none())
            .and_then(|view| view.read(cx).display_path().map(Path::to_path_buf))
            .map(|path| {
                let places = &self.active_view().read(cx).places;
                let favorite = SettingsStore::try_global(cx)
                    .is_some_and(|s| s.read(cx).settings.is_pinned(&path, places));
                (
                    if favorite {
                        t!("sidebar.remove_favorite")
                    } else {
                        t!("sidebar.add_favorite")
                    }
                    .to_string()
                    .into(),
                    SidebarAction::TogglePin(path),
                )
            });
        let mut items = vec![(
            if pinned {
                t!("sidebar.unpin_tab")
            } else {
                t!("sidebar.pin_tab")
            }
            .to_string()
            .into(),
            SidebarAction::TogglePinTab(ix),
        )];
        // Only a pinned tab with one folder can be named; the name goes with the pin.
        let nameable = pinned
            && !split
            && self
                .tabs
                .get(ix)
                .is_some_and(|t| self.page_title(t.view().entity_id()).is_none());
        if nameable {
            items.push(row(t!("menu.rename"), SidebarAction::RenameTab(ix)));
        }
        items.push((
            t!("sidebar.duplicate_tab").to_string().into(),
            SidebarAction::DuplicateTab(ix),
        ));
        items.extend(folder);
        // Its key (Ctrl+W) is on the right of the row (`menu_shortcut`).
        items.push(row(t!("sidebar.close_tab"), SidebarAction::CloseTab(ix)));
        // Pinned tabs are spared by both, so offer them only when they would close something.
        let others = self
            .tabs
            .iter()
            .enumerate()
            .any(|(i, t)| i != ix && !t.pinned);
        if others {
            items.push((
                t!("sidebar.close_other_tabs").to_string().into(),
                SidebarAction::CloseOtherTabs(ix),
            ));
        }
        if self.tabs.iter().skip(ix + 1).any(|t| !t.pinned) {
            // The vertical list has them below the tab, the strip to its right.
            let label = if Self::horizontal_tabs(cx) {
                t!("sidebar.close_tabs_right")
            } else {
                t!("sidebar.close_tabs_below")
            };
            items.push((label.to_string().into(), SidebarAction::CloseTabsAfter(ix)));
        }
        if !self.duplicate_tabs(cx).is_empty() {
            items.push((
                t!("sidebar.close_duplicate_tabs").to_string().into(),
                SidebarAction::CloseDuplicateTabs,
            ));
        }
        if self.tabs.iter().any(|t| !t.pinned) && self.tabs.len() > 1 {
            items.push((
                t!("sidebar.close_all_tabs").to_string().into(),
                SidebarAction::CloseAllTabs,
            ));
        }
        // Always there, gray with nothing to reopen, so the command is found before it is needed
        // (#668).
        items.push((
            t!("sidebar.reopen_closed_tab").to_string().into(),
            SidebarAction::ReopenClosedTab,
        ));
        if split {
            items.push((
                t!("sidebar.unsplit").to_string().into(),
                SidebarAction::Unsplit(ix),
            ));
            items.push((
                t!("sidebar.close_side").to_string().into(),
                SidebarAction::CloseSide(ix),
            ));
        }
        // Saving the tabs as a workspace, then the saved ones, each opened in one step.
        items.extend(Self::workspace_menu_rows(cx));
        // Tabs in the title bar: what the strip's own row has buttons for (U-2-2).
        if crate::explorer::tabs_in_title_bar(cx) {
            items.push((
                t!("cmd.command_palette").to_string().into(),
                SidebarAction::OpenCommandPalette,
            ));
            items.push((
                t!("sidebar.tabs_to_side").to_string().into(),
                SidebarAction::TabsToSide,
            ));
        }
        items
    }
}
