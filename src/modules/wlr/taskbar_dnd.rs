// wlr/taskbar_dnd.cpp — drag-and-drop target helpers.
//
// The X11 taskbar relies on the window manager for moving windows, so no
// foreign-toplevel DnD data needs to be synthesized. Kept as a no-op for
// call-site parity with the Wayland implementation.

/// Installs a text/uri-list drop target. X11 windows are moved by the WM, so
/// there is no drop target to install on the engine surface.
pub fn add_drop_target(_widget: &crate::ui::Widget) {}
