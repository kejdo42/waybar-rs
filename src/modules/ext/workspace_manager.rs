// ext/workspace_manager — X11 EWMH desktop management helpers.

use crate::x11::connection::X11Connection;
use crate::x11::ewmh;

pub fn desktops() -> Vec<String> {
    X11Connection::connect()
        .map(|x| ewmh::desktop_names(&x))
        .unwrap_or_default()
}

pub fn activate(desktop: u32) {
    if let Ok(x) = X11Connection::connect() {
        ewmh::switch_desktop(&x, desktop);
    }
}
