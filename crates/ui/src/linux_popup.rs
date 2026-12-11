//! X11 support for menu windows. GPUI's Wayland backend creates anchored popups itself; X11
//! instead uses a small override-redirect window that this module positions after its first draw.

use x11rb::{
    connection::Connection,
    protocol::{
        randr::ConnectionExt as _,
        shape::{ConnectionExt as _, SK, SO},
        xproto::{AtomEnum, ConfigureWindowAux, ConnectionExt as _, StackMode, Window as XWindow},
    },
    rust_connection::RustConnection,
};

use crate::popup::{Monitor, ScreenRect};

fn connect() -> Option<(RustConnection, usize)> {
    x11rb::connect(None).ok()
}

#[cfg_attr(
    any(test, feature = "test-support"),
    expect(dead_code, reason = "popup tests provide fixed monitor geometry")
)]
fn scale_factor(connection: &RustConnection, root: XWindow) -> f32 {
    let Ok(atom) = connection.intern_atom(false, b"RESOURCE_MANAGER") else {
        return 1.;
    };
    let Ok(atom) = atom.reply() else {
        return 1.;
    };
    let Ok(property) = connection.get_property(false, root, atom.atom, AtomEnum::STRING, 0, 16_384)
    else {
        return 1.;
    };
    let Ok(property) = property.reply() else {
        return 1.;
    };
    let Ok(resources) = std::str::from_utf8(&property.value) else {
        return 1.;
    };
    resources
        .lines()
        .find_map(|line| {
            let (key, value) = line.split_once(':')?;
            (key.trim() == "Xft.dpi")
                .then(|| value.trim().parse::<f32>().ok())
                .flatten()
        })
        .filter(|dpi| dpi.is_finite() && *dpi > 0.)
        .map_or(1., |dpi| dpi / 96.)
}

/// Every active XRandR monitor. X11 does not expose a portable per-monitor work area here, so use
/// the monitor bounds and the scale from Xft's resource database.
#[cfg_attr(
    any(test, feature = "test-support"),
    expect(dead_code, reason = "popup tests provide fixed monitor geometry")
)]
pub(crate) fn monitors() -> Vec<Monitor> {
    let Some((connection, screen_index)) = connect() else {
        return Vec::new();
    };
    let Some(screen) = connection.setup().roots.get(screen_index) else {
        return Vec::new();
    };
    let scale = scale_factor(&connection, screen.root);
    let monitors = connection
        .randr_get_monitors(screen.root, true)
        .ok()
        .and_then(|cookie| cookie.reply().ok());

    match monitors {
        Some(reply) if !reply.monitors.is_empty() => reply
            .monitors
            .into_iter()
            .map(|monitor| {
                let bounds = ScreenRect::new(
                    i32::from(monitor.x),
                    i32::from(monitor.y),
                    i32::from(monitor.width),
                    i32::from(monitor.height),
                );
                Monitor {
                    bounds,
                    work: bounds,
                    scale,
                }
            })
            .collect(),
        _ => {
            let bounds = ScreenRect::new(
                0,
                0,
                i32::from(screen.width_in_pixels),
                i32::from(screen.height_in_pixels),
            );
            vec![Monitor {
                bounds,
                work: bounds,
                scale,
            }]
        }
    }
}

/// Moves and maps an X11 override-redirect popup without activating it.
pub(crate) fn move_popup(window: isize, frame: ScreenRect) {
    let Some((connection, _)) = connect() else {
        log::debug!("could not connect to X11 to position a popup");
        return;
    };
    let window = window as XWindow;
    let moved = (|| {
        connection
            .configure_window(
                window,
                &ConfigureWindowAux::new()
                    .x(frame.left)
                    .y(frame.top)
                    .width(frame.width().max(1) as u32)
                    .height(frame.height().max(1) as u32)
                    .stack_mode(StackMode::ABOVE),
            )
            .map_err(|error| error.to_string())?
            .check()
            .map_err(|error| error.to_string())?;
        connection
            .map_window(window)
            .map_err(|error| error.to_string())?
            .check()
            .map_err(|error| error.to_string())?;
        connection.flush().map_err(|error| error.to_string())
    })();
    if let Err(error) = moved {
        log::debug!("could not move an X11 popup window: {error}");
    }
}

/// Makes a fading popup transparent to mouse input.
pub(crate) fn pass_mouse_through(window: isize) {
    let Some((connection, _)) = connect() else {
        return;
    };
    let passed = connection
        .shape_rectangles(
            SO::SET,
            SK::INPUT,
            x11rb::protocol::xproto::ClipOrdering::UNSORTED,
            window as XWindow,
            0,
            0,
            &[],
        )
        .map_err(|error| error.to_string())
        .and_then(|cookie| cookie.check().map_err(|error| error.to_string()));
    if let Err(error) = passed {
        log::debug!("could not pass mouse input through an X11 popup: {error}");
    }
}

/// Keep the shadow area interactive so `PopupView` can dismiss the menu and forward clicks to
/// Arke's window, matching the behavior of native Windows menu popups.
pub(crate) fn set_hit_area(_window: isize, _area: ScreenRect) {}
