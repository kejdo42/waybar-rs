// x11/bar.rs — X11 dock placement helpers used by `Bar`.
//
// `crate::bar::X11Hints` carries an owned snapshot so EWMH properties can be
// reapplied after the GTK window is realized (upstream's `onMap`).

pub use crate::bar::X11Hints;

/// Applies the dock hints to a realized X11 window.
pub fn apply_hints(hints: &X11Hints, window: &crate::ui::Window) {
    hints.apply(window);
}
