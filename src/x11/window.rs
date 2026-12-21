// x11/window.rs — focused window title, X11 replacement for sway/window etc.

use serde_json::Value;

use crate::a_app_icon_label::AAppIconLabel;
use crate::a_module::{AModuleBase, IModule, ModuleEvent};
use crate::modules::start_periodic;
use crate::util::format::{format as format_args, ArgStore};
use crate::util::rewrite_string::rewrite_string;
use crate::util::sleeper_thread::SleeperThread;
use crate::util::string::to_single_line;
use crate::x11::connection::X11Connection;
use crate::x11::ewmh;

pub struct Window {
    app: AAppIconLabel,
    rewrite: Value,
    fallback: String,
    hide_empty: bool,
    hide_inactive: bool,
    show_empty: Option<bool>,
    separate_outputs: bool,
    all_outputs: bool,
    offscreen_css: bool,
    offscreen_css_text: String,
    show_focused_workspace_name: bool,
    show_hidden_marks: bool,
    tooltip_format: String,
    old_app_class: Option<String>,
    #[allow(dead_code, reason = "retained so the periodic worker lives until drop")]
    thread_: SleeperThread,
}

fn escape(text: &str) -> String {
    glib::markup_escape_text(&to_single_line(text)).to_string()
}

fn is_bar_state_class(name: &str) -> bool {
    matches!(
        name,
        "hidden"
            | "top"
            | "bottom"
            | "left"
            | "right"
            | "empty"
            | "solo"
            | "tabbed"
            | "stacked"
            | "tiled"
            | "floating"
            | "swallowing"
            | "fullscreen"
    ) || name.starts_with("mode-")
        || name.starts_with("battery-")
        || name.starts_with("toplevel-")
}

impl Window {
    pub fn new(id: &str, config: &serde_json::Value) -> Self {
        let app = AAppIconLabel::new(config, "window", id, "{}", 1, false, false, false);
        let thread_ = start_periodic(&app.icon_label.label_base);
        Self {
            app,
            rewrite: config.get("rewrite").cloned().unwrap_or(Value::Null),
            fallback: config
                .get("fallback")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            hide_empty: config
                .get("hide-empty")
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
            hide_inactive: config
                .get("hide-inactive")
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
            show_empty: config.get("show-empty").and_then(|v| v.as_bool()),
            separate_outputs: config
                .get("separate-outputs")
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
            all_outputs: config
                .get("all-outputs")
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
            offscreen_css: config
                .get("offscreen-css")
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
            offscreen_css_text: config
                .get("offscreen-css-text")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            show_focused_workspace_name: config
                .get("show-focused-workspace-name")
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
            show_hidden_marks: config
                .get("show-hidden-marks")
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
            tooltip_format: config
                .get("tooltip-format")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            old_app_class: None,
            thread_,
        }
    }

    pub fn update_inner(&mut self) {
        let Ok(x) = X11Connection::connect() else {
            return;
        };
        // Openbox (and other EWMH WMs) can leave `_NET_ACTIVE_WINDOW` pointing
        // at a destroyed client after the last window closes. Only accept an
        // active window that is still present in `_NET_CLIENT_LIST` and is a
        // normal taskbar window; otherwise the bar would stay in "solo" mode.
        let clients = ewmh::client_list(&x);
        let raw_active = ewmh::active_window(&x);
        let active = if raw_active != 0
            && clients.contains(&raw_active)
            && ewmh::is_taskbar_window(&x, raw_active)
        {
            raw_active
        } else {
            0
        };
        let (title, app_id, class) = if active == 0 {
            (String::new(), String::new(), String::new())
        } else {
            let (instance, class) = ewmh::window_class_pair(&x, active);
            let app_id = if instance.is_empty() {
                class.clone()
            } else {
                instance
            };
            (ewmh::window_title(&x, active), app_id, class)
        };

        // Count windows on the current desktop for the bar-root state classes.
        // EWMH has no tiling-layout hint, so >1 windows is reported as tiled;
        // a workspace with no focused window is empty unless it contains
        // floating-only windows.
        let current_desktop = ewmh::current_desktop(&x);
        let mut window_count = 0usize;
        for window in clients {
            if window == 0 || !ewmh::is_taskbar_window(&x, window) {
                continue;
            }
            let desktop = match ewmh::window_desktop(&x, window) {
                Some(u32::MAX) | None => current_desktop,
                Some(desktop) => desktop,
            };
            if desktop == current_desktop {
                window_count += 1;
            }
        }
        let mode = if active == 0 {
            if window_count == 0 {
                "empty"
            } else if window_count == 1 {
                "solo"
            } else {
                "tiled"
            }
        } else if window_count <= 1 {
            "solo"
        } else {
            "tiled"
        };

        let root = self.app.icon_label.label_base.base.event_box.root();
        if let Some(root) = root.as_ref() {
            for state in ["empty", "solo", "floating", "tabbed", "stacked", "tiled"] {
                if mode == state {
                    root.add_css_class(state);
                } else {
                    root.remove_css_class(state);
                }
            }
            if let Some(old) = self.old_app_class.take() {
                root.remove_css_class(&old);
            }
            if mode == "solo"
                && !app_id.is_empty()
                && !is_bar_state_class(&app_id)
                && !root.css_classes().iter().any(|class| class == &app_id)
            {
                root.add_css_class(&app_id);
                self.old_app_class = Some(app_id.clone());
            }
        }
        self.app.update_app_icon_name(&app_id, &class);
        let label_base = &mut self.app.icon_label.label_base;

        let mut display_title = title.clone();
        if display_title.is_empty() && !self.fallback.is_empty() {
            display_title = self.fallback.clone();
        }
        let title_arg = escape(&display_title);
        let app_id_arg = escape(&app_id);
        let class_arg = escape(&class);

        let mut args = ArgStore::new();
        args.add("title", title_arg.clone());
        args.add("app_id", app_id_arg.clone());
        args.add("class", class_arg.clone());
        args.add("initialTitle", title_arg.clone());
        args.add("initialClass", class_arg.clone());
        args.add("shell", "x11");
        args.add("marks", "");
        // Wayland compositor layout isn't exposed through EWMH; keep the
        // placeholder resolvable for configs like `[{layout}]{title}`.
        args.add("layout", "");

        let mut rendered = format_args(&label_base.format, &args);
        rendered = rewrite_string(&rendered, &self.rewrite);

        let mut visible = true;
        if self.hide_inactive && active == 0 {
            visible = false;
        }
        if self.hide_empty && rendered.is_empty() {
            visible = false;
        }
        if self.show_empty == Some(false) && active == 0 {
            visible = false;
        }
        label_base.base.event_box.set_visible(visible);
        if visible {
            label_base.set_label_markup(&rendered);
        }

        if label_base.base.tooltip_enabled() {
            let tooltip = if self.tooltip_format.is_empty() {
                rendered
            } else {
                format_args(&self.tooltip_format, &args)
            };
            if !tooltip.is_empty() {
                label_base.set_tooltip_markup(&tooltip);
            }
        }
        // X11 exposes a single global focus, so the compositor-specific
        // per-output options have no distinct state to render. Keep them
        // parsed so configs are accepted; the bar output is the only output.
        let _ = (
            self.separate_outputs,
            self.all_outputs,
            self.offscreen_css,
            &self.offscreen_css_text,
            self.show_focused_workspace_name,
            self.show_hidden_marks,
        );

        label_base.base.update();
        self.app.update_app_icon();
    }
}

impl IModule for Window {
    fn handle_toggle(&mut self, e: ModuleEvent) -> bool {
        self.app.icon_label.label_base.handle_toggle(e)
    }

    fn base(&self) -> &AModuleBase {
        &self.app.icon_label.label_base.base
    }
    fn base_mut(&mut self) -> &mut AModuleBase {
        &mut self.app.icon_label.label_base.base
    }

    fn update(&mut self) {
        self.update_inner();
    }

    fn widget(&self) -> &crate::ui::Widget {
        self.app.widget()
    }

    fn do_action(&mut self, _name: &str) {}
}
