//! The rows about how Arke starts and runs: starting with Windows, the tray and staying in the
//! background (General), where a new window opens and the single window (Tabs and windows), and
//! opening folders in place of File Explorer, Win+E and the Start menu (Integration). A portable
//! copy writes nothing outside its folder, so what would is dimmed there (#345).

use std::borrow::Cow;

use gpui::{AnyElement, App, Context, div, prelude::*};
use rust_i18n::t;

use super::rows::{card, choice, needs, sub_row, sub_row_with, switch};
use super::{Page, SettingsPanel};
use crate::assets::Icon;
use crate::settings::StartLocation;

/// `row`, dimmed in a portable copy.
fn unless_portable(row: AnyElement) -> AnyElement {
    needs(!crate::paths::is_portable(), row)
}

pub(super) fn autostart(p: &Page<'_>, _: &mut Context<SettingsPanel>) -> AnyElement {
    unless_portable(card(
        Icon::Bolt,
        t!("settings.autostart"),
        Some(t!("settings.autostart_desc")),
        switch("autostart", p.s.autostart, |st| {
            st.autostart = !st.autostart;
        }),
    ))
}

pub(super) fn tray_icon(p: &Page<'_>, _: &mut Context<SettingsPanel>) -> AnyElement {
    card(
        Icon::Tray,
        t!("settings.tray"),
        None,
        switch("tray-icon", p.s.tray_icon, |st| {
            st.tray_icon = !st.tray_icon;
        }),
    )
}

pub(super) fn keep_running(p: &Page<'_>, cx: &mut Context<SettingsPanel>) -> AnyElement {
    // Run as administrator or another account alone, this copy never stays in the background
    // (#1118): said, so the switch doesn't seem to do nothing.
    let alone = cx.has_global::<crate::explorer::AdminAlone>();
    card(
        Icon::Power,
        t!("settings.keep_running"),
        // Said before it happens, while it would (#34).
        Some(if alone {
            t!("settings.keep_running_alone")
        } else if p.s.open_folders_in_arke {
            t!("settings.keep_running_takeover")
        } else {
            t!("settings.keep_running_desc")
        }),
        switch("keep-running", p.s.keep_running, |st| {
            st.keep_running = !st.keep_running;
            // Taking over Explorer only works while Arke stays in the background.
            if !st.keep_running {
                st.open_folders_in_arke = false;
            }
        }),
    )
}

pub(super) fn quit_on_last_window_close(
    p: &Page<'_>,
    _: &mut Context<SettingsPanel>,
) -> AnyElement {
    sub_row_with(
        t!("settings.quit_on_last_window_close"),
        Some(t!("settings.quit_on_last_window_close_desc")),
        switch(
            "quit-on-last-window-close",
            p.s.quit_on_last_window_close,
            |st| st.quit_on_last_window_close = !st.quit_on_last_window_close,
        ),
    )
}

/// Where a new window opens.
pub(super) fn start_options() -> [(StartLocation, Cow<'static, str>); 4] {
    [
        (StartLocation::HomePage, t!("home.title")),
        (StartLocation::Home, t!("settings.start_home")),
        (StartLocation::LastFolder, t!("settings.start_last")),
        (StartLocation::LastSession, t!("settings.start_session")),
    ]
}

pub(super) fn start_location(p: &Page<'_>, _: &mut Context<SettingsPanel>) -> AnyElement {
    card(
        Icon::WindowStart,
        t!("settings.start"),
        None,
        choice(
            "start",
            &start_options(),
            p.s.start_location,
            |st, v| st.start_location = v,
            p.ui,
        ),
    )
}

pub(super) fn single_window(p: &Page<'_>, _: &mut Context<SettingsPanel>) -> AnyElement {
    card(
        Icon::Window,
        t!("settings.single_window"),
        Some(t!("settings.single_window_desc")),
        switch("single-window", p.s.single_window, |st| {
            st.single_window = !st.single_window;
        }),
    )
}

/// "Open folders in Arke". While it is on but programs running as administrator still open File
/// Explorer (the approval to register Arke for them was declined, or the setting was on before
/// Arke asked), a line under it says so, with "Fix" to ask again (#451, #629).
pub(super) fn takeover(p: &Page<'_>, cx: &mut Context<SettingsPanel>) -> AnyElement {
    let on = p.s.open_folders_in_arke;
    let row = card(
        Icon::Folder,
        t!("settings.takeover"),
        Some(t!("settings.takeover_desc")),
        switch("takeover", on, |st| {
            st.open_folders_in_arke = !st.open_folders_in_arke;
            if st.open_folders_in_arke {
                st.keep_running = true;
            }
        }),
    );
    unless_portable(admin_line(row, on, cx))
}

/// Registers Arke as the XDG FileChooser backend independently of folder handling.
pub(super) fn file_chooser_portal(p: &Page<'_>, _: &mut Context<SettingsPanel>) -> AnyElement {
    card(
        Icon::Folder,
        t!("settings.file_chooser_portal"),
        Some(t!("settings.file_chooser_portal_desc")),
        switch("file-chooser-portal", p.s.file_chooser_portal, |st| {
            st.file_chooser_portal = !st.file_chooser_portal;
        }),
    )
}

/// `row` with the line about programs running as administrator under it, while it applies.
fn admin_line(row: AnyElement, on: bool, cx: &App) -> AnyElement {
    let status = crate::platform::takeover::admin_programs_status(cx);
    if !status.shows_line(on) {
        return row;
    }
    let fix = crate::components::Button::new(
        "takeover-admin-fix",
        t!("settings.takeover_admin_fix").to_string(),
    )
    .uac_shield()
    .in_row()
    .key_stop()
    .disabled(status.busy)
    .on_click(|_, _, cx| crate::platform::takeover::fix_admin_programs(cx))
    .into_any_element();
    div()
        .flex()
        .flex_col()
        .child(row)
        .child(sub_row(t!("settings.takeover_admin"), fix))
        .into_any_element()
}

/// Win+E too: a line of "Open folders in Arke", which it turns on.
pub(super) fn win_e(p: &Page<'_>, _: &mut Context<SettingsPanel>) -> AnyElement {
    unless_portable(sub_row_with(
        t!("settings.win_e"),
        Some(t!("settings.win_e_desc")),
        // Off while Arke doesn't open folders, whatever was chosen before: it does nothing then
        // (#34). The choice is kept for when folders open in Arke again.
        switch(
            "win-e",
            p.s.win_e_opens_arke && p.s.open_folders_in_arke,
            |st| {
                st.win_e_opens_arke = !(st.win_e_opens_arke && st.open_folders_in_arke);
                // Only means something while Arke opens folders.
                if st.win_e_opens_arke {
                    st.open_folders_in_arke = true;
                    st.keep_running = true;
                }
            },
        ),
    ))
}

/// The Start menu shortcut; not shown for an installed copy, whose installer made one.
pub(super) fn start_menu(p: &Page<'_>, _: &mut Context<SettingsPanel>) -> AnyElement {
    unless_portable(card(
        Icon::WindowStart,
        t!("settings.start_menu"),
        None,
        switch("start-menu", p.s.start_menu, |st| {
            st.start_menu = !st.start_menu;
            st.start_menu_offered = true;
        }),
    ))
}
