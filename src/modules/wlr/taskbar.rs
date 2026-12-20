// wlr/taskbar.cpp — X11-compatible alias. The native X11 taskbar in
// `src/x11/taskbar.rs` provides the same module name, formats and actions
// using EWMH `_NET_CLIENT_LIST` instead of wlr foreign-toplevel.

pub use crate::x11::taskbar::Taskbar as WlrTaskbar;
