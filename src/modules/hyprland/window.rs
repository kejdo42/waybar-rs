//! hyprland/window — focused (or per-output) Hyprland window title.

use std::sync::Arc;

use serde_json::Value;

use crate::a_app_icon_label::AAppIconLabel;
use crate::a_module::{AModuleBase, IModule, ModuleEvent};
use crate::modules::hyprland::backend::{Backend, EventCallback, EVENT_RECONNECT};
use crate::util::format::{format as format_args, ArgStore};
use crate::util::rewrite_string::rewrite_string;
use crate::util::sleeper_thread::SleeperThread;
use crate::util::string::to_single_line;

#[derive(Default)]
struct WindowData {
    class_name: String,
    initial_class_name: String,
    title: String,
    initial_title: String,
    fullscreen: bool,
    grouped: bool,
}

#[derive(Default)]
struct ActiveWorkspace {
    address: String,
    windows: i64,
    last_window: String,
    last_window_title: String,
}

fn json_bool(value: &Value) -> bool {
    value
        .as_bool()
        .or_else(|| value.as_i64().map(|number| number != 0))
        .unwrap_or(false)
}

fn workspace_address(workspace: &Value) -> String {
    workspace
        .get("address")
        .and_then(Value::as_str)
        .filter(|address| !address.is_empty())
        .map(str::to_string)
        .or_else(|| {
            workspace
                .get("id")
                .and_then(Value::as_i64)
                .map(|id| id.to_string())
        })
        .unwrap_or_default()
}

fn parse_workspace(value: &Value) -> ActiveWorkspace {
    ActiveWorkspace {
        address: workspace_address(value),
        windows: value.get("windows").and_then(Value::as_i64).unwrap_or(0),
        last_window: value
            .get("lastwindow")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        last_window_title: value
            .get("lastwindowtitle")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
    }
}

fn parse_window_data(value: &Value) -> WindowData {
    WindowData {
        class_name: value
            .get("class")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        initial_class_name: value
            .get("initialClass")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        title: value
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        initial_title: value
            .get("initialTitle")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        fullscreen: value.get("fullscreen").map(json_bool).unwrap_or(false),
        grouped: value
            .get("grouped")
            .and_then(Value::as_array)
            .is_some_and(|grouped| !grouped.is_empty()),
    }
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

pub struct Window {
    app: AAppIconLabel,
    bar_output: String,
    rewrite: Value,
    fallback: String,
    separate_outputs: bool,
    tooltip_format: String,
    old_app_class: Option<String>,
    registration_ids: Vec<usize>,
    #[allow(
        dead_code,
        reason = "retained so the periodic fallback lives until drop"
    )]
    thread_: SleeperThread,
}

impl Window {
    pub fn new(id: &str, config: &serde_json::Value, bar_output: &str) -> Self {
        let app = AAppIconLabel::new(config, "window", id, "{title}", 1, true, false, false);
        let ipc = Backend::instance();
        let dp = app.icon_label.label_base.base.dp.clone();
        let callback: EventCallback = Arc::new(move |event| {
            if event == EVENT_RECONNECT
                || matches!(
                    event.split_once(">>").map(|(name, _)| name),
                    Some(
                        "activewindow"
                            | "activewindowv2"
                            | "openwindow"
                            | "closewindow"
                            | "movewindow"
                            | "movewindowv2"
                            | "fullscreen"
                            | "changefloatingmode"
                            | "workspace"
                            | "workspacev2"
                            | "focusedmon"
                            | "focusedmonv2"
                    )
                )
            {
                dp.emit();
            }
        });
        let mut registration_ids = Vec::new();
        for event in [
            "activewindow",
            "activewindowv2",
            "openwindow",
            "closewindow",
            "movewindow",
            "movewindowv2",
            "fullscreen",
            "changefloatingmode",
            "workspace",
            "workspacev2",
            "focusedmon",
            "focusedmonv2",
            EVENT_RECONNECT,
        ] {
            registration_ids.push(ipc.register(event, Arc::clone(&callback)));
        }
        let dp = app.icon_label.label_base.base.dp.clone();
        let mut thread_ = SleeperThread::new();
        let handle = thread_.handle();
        thread_.set(move || {
            dp.emit();
            handle.sleep_for(std::time::Duration::from_secs(3));
        });
        Self {
            app,
            bar_output: bar_output.to_string(),
            rewrite: config.get("rewrite").cloned().unwrap_or(Value::Null),
            fallback: config
                .get("fallback")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            separate_outputs: config
                .get("separate-outputs")
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
            tooltip_format: config
                .get("tooltip-format")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            old_app_class: None,
            registration_ids,
            thread_,
        }
    }

    fn active_workspace(&self, ipc: &Backend) -> Option<ActiveWorkspace> {
        let monitors = ipc.query_json("monitors")?;
        if monitors.is_array() {
            let monitor = monitors.as_array().and_then(|monitors| {
                if self.separate_outputs {
                    monitors.iter().find(|monitor| {
                        monitor.get("name").and_then(Value::as_str)
                            == Some(self.bar_output.as_str())
                    })
                } else {
                    monitors
                        .iter()
                        .find(|monitor| json_bool(monitor.get("focused").unwrap_or(&Value::Null)))
                }
            });
            let Some(monitor) = monitor else {
                return Some(ActiveWorkspace::default());
            };
            let special = monitor.get("specialWorkspace").and_then(|value| {
                let raw_name = value.get("name").and_then(Value::as_str).unwrap_or("");
                let address = workspace_address(value);
                if raw_name.is_empty() || address.is_empty() || address == "0" {
                    None
                } else {
                    Some(parse_workspace(value))
                }
            });
            let active = if let Some(special) = special {
                special
            } else {
                match monitor.get("activeWorkspace") {
                    Some(value) => parse_workspace(value),
                    None => return Some(ActiveWorkspace::default()),
                }
            };
            if active.address.is_empty() {
                return Some(ActiveWorkspace::default());
            }
            let workspaces = ipc.query_json("workspaces")?;
            if let Some(list) = workspaces.as_array() {
                if let Some(workspace) = list
                    .iter()
                    .find(|workspace| workspace_address(workspace) == active.address)
                {
                    return Some(parse_workspace(workspace));
                }
            }
            return Some(ActiveWorkspace::default());
        }
        // Fallback for a compositor without monitor payloads.
        ipc.query_json("activeworkspace")
            .map(|value| Some(parse_workspace(&value)))
            .unwrap_or(None)
    }

    pub fn update_inner(&mut self) {
        let ipc = Backend::instance();
        // Keep last state when the compositor socket fails mid-session.
        let Some(workspace) = self.active_workspace(ipc) else {
            return;
        };
        let mut focused = false;
        let mut data = WindowData::default();
        let mut last_window_title = workspace.last_window_title.clone();
        let mut solo = false;
        let mut all_floating = false;
        let mut swallowing = false;
        let mut fullscreen = false;
        let mut solo_class = String::new();

        if workspace.windows > 0 {
            let Some(clients) = ipc.query_json("clients") else {
                return;
            };
            if let Some(clients) = clients.as_array() {
                let workspace_clients: Vec<&Value> = clients
                    .iter()
                    .filter(|client| {
                        let identity = client
                            .get("workspace")
                            .map(workspace_address)
                            .unwrap_or_default();
                        identity == workspace.address
                            && json_bool(client.get("mapped").unwrap_or(&Value::Null))
                    })
                    .collect();
                let mut last_window = workspace.last_window.clone();
                if last_window == "0x0" && !workspace_clients.is_empty() {
                    if let Some(first) = workspace_clients.iter().min_by_key(|client| {
                        client
                            .get("focusHistoryID")
                            .and_then(Value::as_i64)
                            .unwrap_or(i64::MAX)
                    }) {
                        last_window = first
                            .get("address")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string();
                        last_window_title = first
                            .get("title")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string();
                    }
                }
                if let Some(active) = clients.iter().find(|client| {
                    client.get("address").and_then(Value::as_str) == Some(last_window.as_str())
                }) {
                    focused = true;
                    data = parse_window_data(active);
                    swallowing = workspace_clients.iter().any(|client| {
                        client
                            .get("swallowing")
                            .and_then(Value::as_str)
                            .is_some_and(|address| !address.is_empty() && address != "0x0")
                    });
                    let visible: Vec<&&Value> = workspace_clients
                        .iter()
                        .filter(|client| !json_bool(client.get("hidden").unwrap_or(&Value::Null)))
                        .collect();
                    solo = visible
                        .iter()
                        .filter(|client| !json_bool(client.get("floating").unwrap_or(&Value::Null)))
                        .count()
                        == 1;
                    all_floating = !visible.is_empty()
                        && visible.iter().all(|client| {
                            json_bool(client.get("floating").unwrap_or(&Value::Null))
                        });
                    fullscreen = data.fullscreen;
                    if fullscreen {
                        solo = true;
                    }
                    if solo {
                        solo_class = data.class_name.clone();
                    }
                }
            }
            if focused {
                self.app
                    .update_app_icon_name(&data.class_name, &data.initial_class_name);
            } else {
                self.app.update_app_icon_name("", "");
            }
        } else {
            self.app.update_app_icon_name("", "");
        }

        let root = self.app.icon_label.label_base.base.event_box.root();
        if let Some(root) = root.as_ref() {
            for (class, enabled) in [
                ("empty", workspace.windows == 0),
                ("solo", solo),
                ("floating", all_floating),
                ("swallowing", swallowing),
                ("fullscreen", fullscreen),
            ] {
                if enabled {
                    root.add_css_class(class);
                } else {
                    root.remove_css_class(class);
                }
            }
            let desired_class =
                if solo && !solo_class.is_empty() && !is_bar_state_class(&solo_class) {
                    Some(solo_class)
                } else {
                    None
                };
            if desired_class != self.old_app_class {
                if let Some(old) = self.old_app_class.take() {
                    root.remove_css_class(&old);
                }
                if let Some(class) = desired_class {
                    if crate::util::css_class::add_app_id_class(root, &class) {
                        self.old_app_class = Some(class);
                    }
                }
            }
        }

        let window_name = escape(&last_window_title);
        let initial_title = escape(&data.initial_title);
        let class_name = escape(&data.class_name);
        let initial_class = escape(&data.initial_class_name);
        let _ = data.title;
        let _ = data.grouped;

        let label_base = &mut self.app.icon_label.label_base;
        let mut display_title = window_name.clone();
        if display_title.is_empty() && !self.fallback.is_empty() {
            display_title = self.fallback.clone();
        }
        let mut args = ArgStore::new();
        args.add("title", display_title);
        args.add("initialTitle", initial_title);
        args.add("class", class_name);
        args.add("initialClass", initial_class);
        args.add("shell", "hyprland");
        args.add("layout", "");

        let mut rendered = if label_base.format.is_empty() {
            String::new()
        } else {
            rewrite_string(&format_args(&label_base.format, &args), &self.rewrite)
        };
        if !label_base.format.is_empty() && rendered.is_empty() {
            rendered = String::new();
        }
        label_base.base.event_box.set_visible(true);
        if label_base.format.is_empty() {
            label_base.label.set_visible(false);
        } else {
            label_base.label.set_visible(true);
            label_base.set_label_markup(&rendered);
        }
        if label_base.base.tooltip_enabled() {
            let tooltip = if !self.tooltip_format.is_empty() {
                format_args(&self.tooltip_format, &args)
            } else if !label_base.format.is_empty() {
                rendered
            } else {
                String::new()
            };
            if !tooltip.is_empty() {
                label_base.set_tooltip_markup(&tooltip);
            }
        }
        label_base.base.update();
        self.app.update_app_icon();
    }
}

impl IModule for Window {
    fn handle_toggle(&mut self, event: ModuleEvent) -> bool {
        self.app.icon_label.label_base.handle_toggle(event)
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

impl Drop for Window {
    fn drop(&mut self) {
        let ipc = Backend::instance();
        for id in self.registration_ids.drain(..) {
            ipc.unregister(id);
        }
    }
}
