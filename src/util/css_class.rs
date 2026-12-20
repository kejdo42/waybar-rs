// css_class.hpp — CSS-class helpers.

use crate::ui::Widget;

/// Whether `name` is a class Waybar sets on the bar window for its own state.
pub fn is_bar_state_class(name: &str) -> bool {
    const NAMES: [&str; 13] = [
        "hidden",
        "top",
        "bottom",
        "left",
        "right",
        "empty",
        "solo",
        "tabbed",
        "stacked",
        "tiled",
        "floating",
        "swallowing",
        "fullscreen",
    ];
    const PREFIXES: [&str; 3] = ["mode-", "battery-", "toplevel-"];
    NAMES.contains(&name) || PREFIXES.iter().any(|p| name.starts_with(p))
}

/// GTK interns every class name as a GQuark. Only add a name that a loaded
/// stylesheet already interned, so external app ids cannot pollute the class
/// list. Returns whether the class was added.
pub fn try_add_class(widget: &Widget, name: &str) -> bool {
    if name.is_empty() {
        return false;
    }
    if !widget.doc().has_class_in_css(name) {
        return false;
    }
    widget.add_css_class(name);
    true
}

/// Add a window's app_id for `window#waybar.<app_id>` unless it names bar state
/// or a class the widget already has. Returns whether it was added.
pub fn add_app_id_class(widget: &Widget, app_id: &str) -> bool {
    if app_id.is_empty() || is_bar_state_class(app_id) || widget.has_css_class(app_id) {
        return false;
    }
    try_add_class(widget, app_id)
}
