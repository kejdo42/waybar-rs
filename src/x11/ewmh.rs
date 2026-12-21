// x11/ewmh.rs — EWMH queries and messages used by the X11 module set.

use x11rb::protocol::xproto::AtomEnum;

use super::connection::X11Connection;

pub fn desktop_count(x: &X11Connection) -> u32 {
    x.atom("_NET_NUMBER_OF_DESKTOPS")
        .ok()
        .and_then(|atom| x.property_u32(x.root(), atom).ok())
        .and_then(|values| values.first().copied())
        .unwrap_or(1)
        .max(1)
}

pub fn current_desktop(x: &X11Connection) -> u32 {
    x.atom("_NET_CURRENT_DESKTOP")
        .ok()
        .and_then(|atom| x.property_u32(x.root(), atom).ok())
        .and_then(|values| values.first().copied())
        .unwrap_or(0)
}

pub fn desktop_names(x: &X11Connection) -> Vec<String> {
    let Some(atom) = x.atom("_NET_DESKTOP_NAMES").ok() else {
        return (0..desktop_count(x)).map(|i| (i + 1).to_string()).collect();
    };
    let Ok(raw) = x.property_string(x.root(), atom) else {
        return (0..desktop_count(x)).map(|i| (i + 1).to_string()).collect();
    };
    let names: Vec<String> = raw.split('\0').map(str::to_string).collect();
    if names.len() as u32 >= desktop_count(x) {
        names
    } else {
        (0..desktop_count(x))
            .map(|i| {
                names
                    .get(i as usize)
                    .cloned()
                    .unwrap_or_else(|| (i + 1).to_string())
            })
            .collect()
    }
}

pub fn client_list(x: &X11Connection) -> Vec<u32> {
    x.atom("_NET_CLIENT_LIST")
        .ok()
        .and_then(|atom| x.property_u32(x.root(), atom).ok())
        .unwrap_or_default()
}

pub fn active_window(x: &X11Connection) -> u32 {
    x.atom("_NET_ACTIVE_WINDOW")
        .ok()
        .and_then(|atom| x.property_u32(x.root(), atom).ok())
        .and_then(|values| values.first().copied())
        .unwrap_or(0)
}

/// `_NET_WM_NAME` (UTF8_STRING) with a `WM_NAME` fallback.
pub fn window_title(x: &X11Connection, window: u32) -> String {
    let net_name = x
        .atom("_NET_WM_NAME")
        .ok()
        .and_then(|atom| x.property_string(window, atom).ok())
        .unwrap_or_default();
    if !net_name.is_empty() {
        return net_name;
    }
    x.property_string(window, AtomEnum::WM_NAME.into())
        .unwrap_or_default()
}

/// `WM_CLASS` is two NUL-separated strings: instance and class.
pub fn window_class(x: &X11Connection, window: u32) -> String {
    x.property_string(window, AtomEnum::WM_CLASS.into())
        .unwrap_or_default()
        .split('\0')
        .find(|part| !part.is_empty())
        .unwrap_or_default()
        .to_string()
}

pub fn minimized(x: &X11Connection, window: u32) -> bool {
    let Ok(state_atom) = x.atom("_NET_WM_STATE") else {
        return false;
    };
    let Ok(hidden) = x.atom("_NET_WM_STATE_HIDDEN") else {
        return false;
    };
    x.property_u32(window, state_atom)
        .map(|states| states.contains(&hidden))
        .unwrap_or(false)
}

/// `_NET_CURRENT_DESKTOP` ClientMessage.
pub fn switch_desktop(x: &X11Connection, desktop: u32) {
    if let Ok(atom) = x.atom("_NET_CURRENT_DESKTOP") {
        let _ = x.send_client_message(x.root(), atom, [desktop, 0, 0, 0, 0]);
    }
}

/// `_NET_ACTIVE_WINDOW` ClientMessage; `source=2` means a normal application,
/// `timestamp=0` asks the WM to use the current time.
pub fn activate_window(x: &X11Connection, window: u32, desktop: u32) {
    if let Ok(atom) = x.atom("_NET_ACTIVE_WINDOW") {
        let _ = x.send_client_message(window, atom, [2, 0, 0, 0, desktop]);
    }
}

/// Reads a 32-bit window property by name; empty when unset.
pub fn window_property_u32(x: &X11Connection, window: u32, name: &str) -> Vec<u32> {
    x.atom(name)
        .ok()
        .and_then(|atom| x.property_u32(window, atom).ok())
        .unwrap_or_default()
}

/// `_NET_WM_WINDOW_TYPE` atoms (empty when the client did not set any).
pub fn window_types(x: &X11Connection, window: u32) -> Vec<u32> {
    window_property_u32(x, window, "_NET_WM_WINDOW_TYPE")
}

/// `_NET_WM_STATE` atoms (empty when unset).
pub fn window_states(x: &X11Connection, window: u32) -> Vec<u32> {
    window_property_u32(x, window, "_NET_WM_STATE")
}

/// `_NET_WM_DESKTOP`; `u32::MAX` means "all desktops".
pub fn window_desktop(x: &X11Connection, window: u32) -> Option<u32> {
    window_property_u32(x, window, "_NET_WM_DESKTOP")
        .first()
        .copied()
}

/// `WM_CLASS` as `(instance, class)`; either may be empty.
pub fn window_class_pair(x: &X11Connection, window: u32) -> (String, String) {
    let raw = x
        .property_string(window, AtomEnum::WM_CLASS.into())
        .unwrap_or_default();
    let mut parts = raw
        .split('\0')
        .filter(|part| !part.is_empty())
        .map(str::to_string);
    let instance = parts.next().unwrap_or_default();
    let class = parts.next().unwrap_or_default();
    (instance, class)
}

/// `_NET_WM_PID`.
pub fn window_pid(x: &X11Connection, window: u32) -> Option<u32> {
    window_property_u32(x, window, "_NET_WM_PID")
        .first()
        .copied()
}

/// `_NET_WM_STATE` request: `change` is 0=remove, 1=add, 2=toggle.
pub fn change_window_state(
    x: &X11Connection,
    window: u32,
    change: u32,
    atom1: u32,
    atom2: u32,
    source: u32,
) {
    if let Ok(message) = x.atom("_NET_WM_STATE") {
        let _ = x.send_client_message(window, message, [change, atom1, atom2, source, 0]);
    }
}

/// ICCCM `WM_CHANGE_STATE` with `IconicState` (3) to minimize an X11 window.
pub fn minimize_window(x: &X11Connection, window: u32) {
    use x11rb::connection::Connection as _;
    use x11rb::protocol::xproto::ConnectionExt as _;
    use x11rb::wrapper::ConnectionExt as _;
    let Ok(change_state) = x.atom("WM_CHANGE_STATE") else {
        return;
    };
    let data = [3u32, 0, 0, 0, 0];
    let event = x11rb::protocol::xproto::ClientMessageEvent {
        response_type: x11rb::protocol::xproto::CLIENT_MESSAGE_EVENT,
        format: 32,
        sequence: 0,
        window,
        type_: change_state,
        data: data.into(),
    };
    let _ = x.conn.send_event(
        false,
        x.root(),
        x11rb::protocol::xproto::EventMask::SUBSTRUCTURE_REDIRECT
            | x11rb::protocol::xproto::EventMask::SUBSTRUCTURE_NOTIFY,
        event,
    );
    let _ = x.conn.flush();
    // Callers often use a short-lived connection; wait until the server has
    // accepted the ClientMessage so the WM cannot miss it on close.
    let _ = x.conn.sync();
}

/// `_NET_CLOSE_WINDOW` for a normal application (`source=2`).
pub fn close_window(x: &X11Connection, window: u32) {
    if let Ok(atom) = x.atom("_NET_CLOSE_WINDOW") {
        let _ = x.send_client_message(window, atom, [0, 2, 0, 0, 0]);
    }
}

/// True when the window advertises `_NET_WM_STATE_SKIP_TASKBAR`.
pub fn skip_taskbar(x: &X11Connection, window: u32) -> bool {
    let state = x.atom("_NET_WM_STATE_SKIP_TASKBAR").ok();
    state.is_some_and(|atom| window_states(x, window).contains(&atom))
}

/// True when the window has one of the `_NET_WM_STATE_*` atoms in `names`.
pub fn state_contains_any(x: &X11Connection, window: u32, names: &[&str]) -> bool {
    let states = window_states(x, window);
    names
        .iter()
        .any(|name| x.atom(name).ok().is_some_and(|atom| states.contains(&atom)))
}

/// Whether an X11 client looks like something a taskbar should list.
///
/// Wayland foreign-toplevel only reports regular application windows, while
/// EWMH `_NET_CLIENT_LIST` also contains docks, desktops, panels and
/// skip-taskbar windows. Reject those here.
pub fn is_taskbar_window(x: &X11Connection, window: u32) -> bool {
    let types = window_types(x, window);
    if !types.is_empty() {
        const REJECTED: [&str; 12] = [
            "_NET_WM_WINDOW_TYPE_DESKTOP",
            "_NET_WM_WINDOW_TYPE_DOCK",
            "_NET_WM_WINDOW_TYPE_TOOLBAR",
            "_NET_WM_WINDOW_TYPE_MENU",
            "_NET_WM_WINDOW_TYPE_UTILITY",
            "_NET_WM_WINDOW_TYPE_SPLASH",
            "_NET_WM_WINDOW_TYPE_DROPDOWN_MENU",
            "_NET_WM_WINDOW_TYPE_POPUP_MENU",
            "_NET_WM_WINDOW_TYPE_TOOLTIP",
            "_NET_WM_WINDOW_TYPE_NOTIFICATION",
            "_NET_WM_WINDOW_TYPE_COMBO",
            "_NET_WM_WINDOW_TYPE_DND",
        ];
        for name in REJECTED {
            if x.atom(name).ok().is_some_and(|atom| types.contains(&atom)) {
                return false;
            }
        }
    }
    !state_contains_any(
        x,
        window,
        &["_NET_WM_STATE_SKIP_TASKBAR", "_NET_WM_STATE_SKIP_PAGER"],
    )
}

/// Toggles `_NET_WM_STATE_MAXIMIZED_{VERT,HORZ}` on a window.
pub fn toggle_maximized(x: &X11Connection, window: u32) {
    if let (Ok(vert), Ok(horz)) = (
        x.atom("_NET_WM_STATE_MAXIMIZED_VERT"),
        x.atom("_NET_WM_STATE_MAXIMIZED_HORZ"),
    ) {
        change_window_state(x, window, 2, vert, horz, 2);
    }
}

/// Toggles `_NET_WM_STATE_FULLSCREEN` on a window.
pub fn toggle_fullscreen(x: &X11Connection, window: u32) {
    if let Ok(full) = x.atom("_NET_WM_STATE_FULLSCREEN") {
        change_window_state(x, window, 2, full, 0, 2);
    }
}
