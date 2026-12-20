// sni — StatusNotifierItem tray implementation shared by `tray` and
// `wlr/taskbar` X11 replacements.

pub mod host;
pub mod icon_manager;
pub mod item;
pub mod menu;
pub mod tray;
pub mod watcher;

pub use tray::Tray;
