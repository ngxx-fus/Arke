//! The command line: the flags `arke.exe` reads, and the folder argument as the shell
//! passes it. `lib.rs` has the usage.

use std::path::PathBuf;

use crate::bench::BenchMode;
use crate::instance::{NEW_WINDOW_ARG, Page};
use crate::{platform, text_input, update};

/// What `--bench` asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BenchArg {
    /// Opens a window and measures it (`bench.rs`)
    Window(BenchMode),
    /// `--bench index`: headless index benchmark, no window (`bench_index.rs`)
    Index,
    /// `--bench list`: headless list-and-sort of 100,000 items (`bench_list.rs`)
    List,
}

#[expect(
    clippy::struct_excessive_bools,
    reason = "One bool per command line flag"
)]
pub(crate) struct Args {
    pub(crate) path: Option<PathBuf>,
    pub(crate) bench: Option<BenchArg>,
    pub(crate) bench_out: Option<PathBuf>,
    pub(crate) resident: bool,
    pub(crate) quit: bool,
    /// Stay in the background without opening a window (used for autostart at Windows sign-in)
    pub(crate) background: bool,
    /// Open a page instead of a folder (`--home`, or the folder handler got Home / the Recycle Bin)
    pub(crate) page: Option<Page>,
    /// Undo the folder handler registration, then exit
    pub(crate) restore_explorer: bool,
    /// A window of its own, not a tab in the window used last (`--new-window`)
    pub(crate) new_window: bool,
    /// Search the whole computer for this text in the window that opens (`--search <text>`)
    pub(crate) search: Option<String>,
    /// Started by COM for the folder verbs (`-Embedding`, `platform/windows/folder_com.rs`): like
    /// `--background`, and when another Arke is resident, pass the calls on to it
    pub(crate) embedding: bool,
    /// Started by the installer (`--from-setup`, or an update's `--after-update 0`): starts again
    /// through the desktop shell (#414)
    pub(crate) from_setup: bool,
}

pub(crate) fn parse_args() -> Args {
    parse_args_from(std::env::args_os().skip(1))
}

/// The command line as text, for reading flags (`--indexd`, `--uninstall`, `--api`, the update
/// hand-off). `std::env::args` panics on an argument that isn't valid Unicode, such as a folder
/// whose name has a lone surrogate; here such an argument keeps U+FFFD in its place. The folder
/// argument itself is read as an `OsString` ([`parse_args`]).
pub(crate) fn text_args() -> Vec<String> {
    text_args_from(std::env::args_os())
}

fn text_args_from(it: impl Iterator<Item = std::ffi::OsString>) -> Vec<String> {
    it.map(|arg| arg.to_string_lossy().into_owned()).collect()
}

fn parse_args_from(mut it: impl Iterator<Item = std::ffi::OsString>) -> Args {
    let mut args = Args {
        path: None,
        bench: None,
        bench_out: None,
        resident: true,
        quit: false,
        background: false,
        page: None,
        restore_explorer: false,
        new_window: false,
        search: None,
        embedding: false,
        from_setup: false,
    };
    while let Some(arg) = it.next() {
        match arg.to_str() {
            Some("--bench") => {
                args.bench = Some(match it.next().as_ref().and_then(|s| s.to_str()) {
                    Some("index") => BenchArg::Index,
                    Some("list") => BenchArg::List,
                    Some("scroll") => BenchArg::Window(BenchMode::Scroll),
                    Some("scroll-grid") => BenchArg::Window(BenchMode::ScrollGrid),
                    _ => BenchArg::Window(BenchMode::Startup),
                });
            }
            Some("--bench-out") => args.bench_out = it.next().map(PathBuf::from),
            Some("--no-resident") => args.resident = false,
            Some("--quit" | "-q") => args.quit = true,
            Some("--background" | "--daemon" | "--gapplication-service") => args.background = true,
            // Win+E's registration (platform/windows/folder_handler.rs). It used to open Home; now
            // Win+E starts like Arke itself, last tabs included (#73). The name stays: it is in the
            // registry.
            Some("--home") => {}
            Some("trash://" | "trash:///") => {
                args.path = None;
                args.page = Some(Page::RecycleBin);
            }
            Some("computer://" | "computer:///") => {
                args.path = None;
                args.page = Some(Page::Home);
            }
            Some("--restore-explorer") => args.restore_explorer = true,
            Some(NEW_WINDOW_ARG) => args.new_window = true,
            // Text to search for; a missing or empty one is ignored.
            Some("--search") => {
                args.search = it
                    .next()
                    .and_then(|text| text.into_string().ok())
                    .map(|text| text.trim().to_owned())
                    .filter(|text| !text.is_empty());
            }
            // Started again without RedirectionGuard (`platform/src/windows/redirection_guard.rs`):
            // nothing to do.
            Some(platform::sys::RELAUNCHED_ARG) => {}
            Some(platform::sys::FROM_SETUP_ARG) => args.from_setup = true,
            // Just updated: the old process's pid follows (already waited for at the start of
            // app_main); 0 from the installer, which started this copy.
            Some(update::AFTER_UPDATE_ARG) => {
                if it.next().is_some_and(|pid| pid == "0") {
                    args.from_setup = true;
                }
                update::mark_just_updated();
            }
            Some(flag) if platform::takeover::is_server_start_arg(flag) => args.embedding = true,
            // An empty argument (`arke.exe ""`, a shortcut with an empty %1) names no folder.
            _ if arg.is_empty() => {}
            _ => args.path = Some(path_arg(&arg)),
        }
    }
    // Updated in the background with no window open: the next window opens where the settings
    // say, as after any background start; there were no tabs to bring back.
    if args.background {
        update::start_handled();
    }
    args
}

/// A folder argument as the shell passes it. The registered command is `"arke.exe" "%1"`, and for a
/// drive root `%1` ends in a backslash (`"C:\"`), which the command line rules read as an escaped
/// quote: the argument arrives as `C:"`. The quote is the leftover of that, so it goes and the
/// backslash comes back.
#[cfg(windows)]
fn path_arg(arg: &std::ffi::OsStr) -> PathBuf {
    let mut units: Vec<u16> = platform::sys::os_str_to_wide(arg);
    if units.last() == Some(&u16::from(b'"')) {
        units.pop();
        if units.last() != Some(&u16::from(b'\\')) {
            units.push(u16::from(b'\\'));
        }
    }
    PathBuf::from(platform::sys::os_string_from_wide(&units))
}

/// A folder argument: other systems pass arguments whole, or as `file://` URIs from `.desktop`
/// `%U` launchers, with no Windows quoting rules to undo.
#[cfg(not(windows))]
fn path_arg(arg: &std::ffi::OsStr) -> PathBuf {
    if let Some(text) = arg.to_str()
        && let Some(uri_path) = file_uri_path(text)
    {
        return uri_path;
    }
    PathBuf::from(arg)
}

/// Decodes a local `file:///...` or `file://localhost/...` URI into a [`PathBuf`].
#[cfg(not(windows))]
pub(crate) fn file_uri_path(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    let encoded = rest
        .strip_prefix("localhost/")
        .map(|p| format!("/{p}"))
        .or_else(|| rest.starts_with('/').then(|| rest.to_owned()))?;
    let bytes: Vec<u8> = percent_encoding::percent_decode_str(&encoded).collect();
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        Some(PathBuf::from(std::ffi::OsStr::from_bytes(&bytes)))
    }
    #[cfg(not(unix))]
    {
        String::from_utf8(bytes).ok().map(PathBuf::from)
    }
}

impl Args {
    /// The window benchmark to run, if any.
    pub(crate) const fn window_bench(&self) -> Option<BenchMode> {
        match self.bench {
            Some(BenchArg::Window(mode)) => Some(mode),
            _ => None,
        }
    }
}

/// The text input's edit menu in the words of Arke's own menus (`menu.*`).
pub(crate) fn edit_label(command: text_input::EditCommand) -> gpui::SharedString {
    use rust_i18n::t;
    use text_input::EditCommand;
    match command {
        EditCommand::Undo => t!("menu.undo"),
        EditCommand::Cut => t!("menu.cut"),
        EditCommand::Copy => t!("menu.copy"),
        EditCommand::Paste => t!("menu.paste"),
        EditCommand::Delete => t!("menu.delete"),
        EditCommand::SelectAll => t!("menu.select_all"),
    }
    .into_owned()
    .into()
}

#[cfg(test)]
mod arg_tests {
    use super::*;

    fn parse(args: &[&str]) -> Args {
        parse_args_from(args.iter().map(std::ffi::OsString::from))
    }

    /// A folder whose name has a lone surrogate (valid on NTFS, not valid Unicode) no longer
    /// panics at startup: the flags are still read, the folder keeps its exact name.
    #[cfg(windows)]
    #[test]
    fn a_folder_name_that_isnt_unicode_doesnt_stop_startup() {
        let mut wide: Vec<u16> = r"C:\a".encode_utf16().collect();
        wide.push(0xD800);
        let folder = crate::platform::sys::os_string_from_wide(&wide);
        let flags = text_args_from(["arke.exe".into(), "--api".into(), folder.clone()].into_iter());
        assert_eq!(flags[1], "--api");
        assert_eq!(flags[2], "C:\\a\u{FFFD}");
        let args = parse_args_from([folder].into_iter());
        let kept: Vec<u16> = crate::platform::sys::os_str_to_wide(args.path.unwrap().as_os_str());
        assert_eq!(kept, wide, "the folder argument is read as it is");
    }

    #[cfg(windows)]
    #[test]
    fn the_shells_drive_root_argument_gets_its_backslash_back() {
        // `"arke.exe" "C:\"` arrives as `C:"`.
        assert_eq!(parse(&["C:\""]).path, Some(PathBuf::from(r"C:\")));
        assert_eq!(
            parse(&[r#"D:\my docs""#]).path,
            Some(PathBuf::from(r"D:\my docs\"))
        );
        assert_eq!(
            parse(&[r"D:\my docs"]).path,
            Some(PathBuf::from(r"D:\my docs"))
        );
        assert_eq!(parse(&[r"C:\"]).path, Some(PathBuf::from(r"C:\")));
    }

    /// The copy started again without RedirectionGuard reads its arguments like the first one.
    #[test]
    fn the_relaunch_marker_is_not_a_path() {
        use crate::platform::sys::RELAUNCHED_ARG;
        let args = parse(&[RELAUNCHED_ARG]);
        assert!(args.path.is_none() && args.page.is_none() && !args.new_window);
        let args = parse(&[RELAUNCHED_ARG, r"D:\work", "--new-window"]);
        assert_eq!(args.path, Some(PathBuf::from(r"D:\work")));
        assert!(args.new_window);
    }

    /// #414: an Arke the installer started knows it, from `--from-setup` or an update's pid 0; one
    /// the old Arke started after updating itself (its pid) doesn't.
    #[test]
    fn a_start_by_the_installer_is_told() {
        use crate::platform::sys::FROM_SETUP_ARG;
        for setup in [
            &[FROM_SETUP_ARG][..],
            &["--after-update", "0"],
            &[FROM_SETUP_ARG, "--background"],
        ] {
            let args = parse(setup);
            assert!(args.from_setup && args.path.is_none(), "{setup:?}");
        }
        assert!(!parse(&["--after-update", "4242"]).from_setup);
        assert!(!parse(&["--background"]).from_setup);
        assert!(!parse(&[]).from_setup);
    }

    #[test]
    fn home_and_restore_flags_are_not_paths() {
        let args = parse(&["--home"]);
        assert!(args.page.is_none() && args.path.is_none() && !args.restore_explorer);
        let args = parse(&["--restore-explorer"]);
        assert!(args.restore_explorer && args.path.is_none() && args.page.is_none());
    }

    #[test]
    fn search_takes_the_text_after_it() {
        assert_eq!(
            parse(&["--search", "tax return"]).search.as_deref(),
            Some("tax return")
        );
        let args = parse(&["--search", "  notes ", r"C:\work"]);
        assert_eq!(args.search.as_deref(), Some("notes"));
        assert_eq!(args.path, Some(PathBuf::from(r"C:\work")));
        assert_eq!(parse(&["--search"]).search, None);
        assert_eq!(parse(&["--search", " "]).search, None);
        assert_eq!(parse(&[r"C:\work"]).search, None);
    }

    #[test]
    fn new_window_is_a_flag_not_a_path() {
        let args = parse(&["--new-window", r"C:\work"]);
        assert!(args.new_window);
        assert_eq!(args.path, Some(PathBuf::from(r"C:\work")));
        assert!(!parse(&[r"C:\work"]).new_window);
    }

    #[test]
    fn an_empty_argument_names_no_folder() {
        assert_eq!(parse(&[""]).path, None);
        assert_eq!(
            parse(&["", r"C:\work"]).path,
            Some(PathBuf::from(r"C:\work"))
        );
    }

    #[test]
    fn bench_index_runs_without_a_window_bench() {
        let args = parse(&["--bench", "index", "--bench-out", r"C:\out.txt"]);
        assert_eq!(args.bench, Some(BenchArg::Index));
        assert_eq!(args.window_bench(), None);
        assert_eq!(args.bench_out, Some(PathBuf::from(r"C:\out.txt")));
        assert_eq!(args.path, None);
    }

    #[test]
    fn bench_list_takes_a_folder_and_no_window() {
        let args = parse(&[r"C:\big", "--bench", "list"]);
        assert_eq!(args.bench, Some(BenchArg::List));
        assert_eq!(args.window_bench(), None);
        assert_eq!(args.path, Some(PathBuf::from(r"C:\big")));
    }

    #[test]
    fn window_benches_still_parse() {
        let args = parse(&[r"C:\big", "--bench", "scroll"]);
        assert_eq!(args.window_bench(), Some(BenchMode::Scroll));
        assert_eq!(args.path, Some(PathBuf::from(r"C:\big")));
        assert_eq!(parse(&["--bench"]).window_bench(), Some(BenchMode::Startup));
    }

    #[cfg(not(windows))]
    #[test]
    fn desktop_uris_and_thunar_flags_parse() {
        assert_eq!(
            parse(&["file:///home/fus/My%20Docs/a%23b"]).path,
            Some(PathBuf::from("/home/fus/My Docs/a#b"))
        );
        assert_eq!(
            parse(&["file://localhost/tmp/test"]).path,
            Some(PathBuf::from("/tmp/test"))
        );
        let trash = parse(&["trash:///"]);
        assert_eq!(trash.page, Some(Page::RecycleBin));
        assert_eq!(trash.path, None);
        let comp = parse(&["computer:///"]);
        assert_eq!(comp.page, Some(Page::Home));
        assert!(parse(&["--daemon"]).background);
        assert!(parse(&["-q"]).quit);
    }
}
