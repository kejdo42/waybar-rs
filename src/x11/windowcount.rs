// x11/windowcount.rs — window count of the active EWMH desktop.
//
// Replaces the Wayland `windowcount` modules: counts normal clients on the
// current desktop and applies `format-empty` / `format-windowed` /
// `format-fullscreen`, plus the `empty` and `fullscreen` CSS classes.

use crate::a_label::ALabel;
use crate::a_module::{AModuleBase, IModule, ModuleEvent};
use crate::modules::start_periodic;
use crate::util::format::{format as format_args, ArgStore};
use crate::util::sleeper_thread::SleeperThread;
use crate::x11::connection::X11Connection;
use crate::x11::ewmh;

pub struct WindowCount {
    pub label_base: ALabel,
    format_empty: String,
    format_windowed: String,
    format_fullscreen: String,
    separate_outputs: bool,
    #[allow(dead_code, reason = "retained so the periodic worker lives until drop")]
    thread_: SleeperThread,
}

impl WindowCount {
    pub fn new(id: &str, config: &serde_json::Value) -> Self {
        let label_base = ALabel::new(config, "windowcount", id, "{count}", 1, false, false, false);
        let thread_ = start_periodic(&label_base);
        Self {
            label_base,
            format_empty: config
                .get("format-empty")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            format_windowed: config
                .get("format-windowed")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            format_fullscreen: config
                .get("format-fullscreen")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            separate_outputs: config
                .get("separate-outputs")
                .and_then(|v| v.as_bool())
                .unwrap_or(true),
            thread_,
        }
    }

    pub fn update_inner(&mut self) {
        let Ok(x) = X11Connection::connect() else {
            return;
        };
        let mut desktop = ewmh::current_desktop(&x);
        if !self.separate_outputs {
            let active = ewmh::active_window(&x);
            if active != 0 {
                if let Some(active_desktop) =
                    ewmh::window_desktop(&x, active).filter(|d| *d != u32::MAX)
                {
                    desktop = active_desktop;
                }
            }
        }

        let fullscreen_atom = x.atom("_NET_WM_STATE_FULLSCREEN").ok();
        let mut count = 0i64;
        let mut has_fullscreen = false;
        for window in ewmh::client_list(&x) {
            if window == 0 || !ewmh::is_taskbar_window(&x, window) {
                continue;
            }
            let window_desktop = ewmh::window_desktop(&x, window);
            let on_desktop = match window_desktop {
                Some(d) if d != u32::MAX => d == desktop,
                _ => true,
            };
            if !on_desktop {
                continue;
            }
            count += 1;
            if let Some(atom) = fullscreen_atom {
                if ewmh::window_states(&x, window).contains(&atom) {
                    has_fullscreen = true;
                }
            }
        }

        let format = if count == 0 && !self.format_empty.is_empty() {
            &self.format_empty
        } else if !has_fullscreen && !self.format_windowed.is_empty() {
            &self.format_windowed
        } else if has_fullscreen && !self.format_fullscreen.is_empty() {
            &self.format_fullscreen
        } else {
            &self.label_base.format
        };

        let mut args = ArgStore::new();
        args.add("count", count);
        args.push(count);
        let rendered = format_args(format, &args);
        self.label_base.set_label_markup(&rendered);

        // Upstream `setClass` adds empty/fullscreen to the bar root window.
        let root = self.label_base.base.event_box.root();
        let label_widget = self.label_base.label.widget().inner();
        let widget = root.as_ref().unwrap_or(label_widget);
        if count == 0 {
            widget.add_css_class("empty");
        } else {
            widget.remove_css_class("empty");
        }
        if has_fullscreen {
            widget.add_css_class("fullscreen");
        } else {
            widget.remove_css_class("fullscreen");
        }

        self.label_base.base.update();
    }
}

impl IModule for WindowCount {
    fn handle_toggle(&mut self, e: ModuleEvent) -> bool {
        self.label_base.handle_toggle(e)
    }

    fn base(&self) -> &AModuleBase {
        &self.label_base.base
    }
    fn base_mut(&mut self) -> &mut AModuleBase {
        &mut self.label_base.base
    }

    fn update(&mut self) {
        self.update_inner();
    }

    fn widget(&self) -> &crate::ui::Widget {
        self.label_base.base.event_box.as_ref()
    }

    fn do_action(&mut self, _name: &str) {}
}
