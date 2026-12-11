//! "Open folders in Arke": Arke stands in for the system's file manager, so folders other
//! programs open (and their "Show in folder") show in Arke.
//!
//! What shared code needs of it: [`OpenRequest`], a folder the system's file manager would have
//! shown, and the entry points main.rs starts, follows the setting with and stops. On Windows
//! (`platform/windows/`) these are the folder handler registration (`folder_handler.rs`), the COM
//! class the folder verbs call (`folder_com.rs`), a watcher that takes over File Explorer's new
//! windows (`takeover.rs`), a Win+E hook (`e_hook.rs`) and a stand-in shell window that collects
//! what a "Show in folder" caller selects (`openinfolder.rs`).

pub(crate) use arke_platform::takeover::OpenRequest;

// The watcher for the system file manager's new windows; requests arrive on its channel.
#[cfg(not(windows))]
pub(crate) use super::unported::takeover::Watcher;
#[cfg(windows)]
pub(crate) use super::windows::takeover::Watcher;

// The system's "open the file manager" key, where it skips the registration (Windows: Win+E
// with File Explorer's direct launch): a hook that takes it, and whether it is needed.
#[cfg(not(windows))]
pub(crate) use super::unported::takeover::{KeyHook, key_skips_handler};
#[cfg(windows)]
pub(crate) use super::windows::e_hook::{
    Hook as KeyHook, direct_launch_active as key_skips_handler,
};

// The system calling the resident Arke to open folders (Windows: the folder verbs' COM class):
// answering while resident, passing calls on when started for them while another Arke is
// resident, and the argument the system starts Arke with for that.
#[cfg(not(windows))]
pub(crate) use super::unported::takeover::{forward_until_idle, is_server_start_arg, serve};
#[cfg(windows)]
pub(crate) use super::windows::folder_com::{
    forward_until_idle, is_embedding_arg as is_server_start_arg, serve,
};

// "Show in folder" while Arke is the folder handler: what the caller selects, collected for the
// running Arke.
#[cfg(not(windows))]
pub(crate) use super::unported::takeover::{ShowInFolder, catch_show_in_folder};
#[cfg(windows)]
pub(crate) use super::windows::openinfolder::{
    Linger as ShowInFolder, start as catch_show_in_folder,
};

// Programs running as administrator, which the per-user registration doesn't reach (Windows: Arke's
// COM class registered machine-wide with administrator approval, #451): what Settings shows about
// it, and asking for approval again.
#[cfg(all(not(windows), test))]
pub(crate) use super::unported::takeover::{
    AdminProgramsJob, AdminProgramsStatus, set_admin_programs_for_test,
};
#[cfg(not(windows))]
pub(crate) use super::unported::takeover::{admin_programs_status, fix_admin_programs};
#[cfg(all(windows, test))]
pub(crate) use super::windows::machine_class::{
    Job as AdminProgramsJob, Status as AdminProgramsStatus,
    set_for_test as set_admin_programs_for_test,
};
#[cfg(windows)]
pub(crate) use super::windows::machine_class::{
    fix as fix_admin_programs, status as admin_programs_status,
};

/// Redraws the view of `cx` when what Settings shows about programs run as administrator changes
/// (`redraw::follow`).
#[cfg(windows)]
pub(crate) fn observe_admin_programs<V: 'static>(cx: &mut gpui::Context<V>) -> gpui::Subscription {
    cx.observe_global::<super::windows::machine_class::State>(|_, cx| cx.notify())
}

// The registration that makes Arke the file manager: whether this process may touch it, keeping
// it in step with the setting, `--restore-explorer`, and what it is now (for a bug report).
#[cfg(not(windows))]
pub(crate) use super::unported::takeover::{
    describe_registration, follow_registration, registration_allowed, restore_cli,
};
#[cfg(windows)]
pub(crate) use super::windows::folder_handler::{
    describe as describe_registration, follow_registration, restore_cli,
    shell_allowed as registration_allowed,
};
