//! hyprland/windowcount — number of windows on the active Hyprland workspace.

use std::sync::Arc;

use serde_json::Value;

use crate::a_app_icon_label::AAppIconLabel;
use crate::a_module::{AModuleBase, IModule, ModuleEvent};
use crate::modules::hyprland::backend::{Backend, EventCallback, EVENT_RECONNECT};
use crate::util::format::{format as format_args, ArgStore};
use crate::util::sleeper_thread::SleeperThread;

#[derive(Default)]
struct CountWorkspace {
    windows: i64,
    has_fullscreen: bool,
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

fn parse_workspace(value: &Value) -> CountWorkspace {
    CountWorkspace {
        windows: value.get("windows").and_then(Value::as_i64).unwrap_or(0),
        has_fullscreen: json_bool(value.get("hasfullscreen").unwrap_or(&Value::Null)),
    }
}

pub struct WindowCount {
    app: AAppIconLabel,
    bar_output: String,
    format_empty: String,
    format_windowed: String,
    format_fullscreen: String,
    separate_outputs: bool,
    registration_ids: Vec<usize>,
    #[allow(
        dead_code,
        reason = "retained so the periodic fallback lives until drop"
    )]
    thread_: SleeperThread,
}

impl WindowCount {
    pub fn new(id: &str, config: &serde_json::Value, bar_output: &str) -> Self {
        let app = AAppIconLabel::new(config, "windowcount", id, "{count}", 1, true, false, false);
        let ipc = Backend::instance();
        let dp = app.icon_label.label_base.base.dp.clone();
        let callback: EventCallback = Arc::new(move |event| {
            if event == EVENT_RECONNECT
                || matches!(
                    event.split_once(">>").map(|(name, _)| name),
                    Some(
                        "fullscreen"
                            | "workspace"
                            | "workspacev2"
                            | "focusedmon"
                            | "focusedmonv2"
                            | "openwindow"
                            | "closewindow"
                            | "movewindow"
                            | "movewindowv2"
                    )
                )
            {
                dp.emit();
            }
        });
        let mut registration_ids = Vec::new();
        for event in [
            "fullscreen",
            "workspace",
            "workspacev2",
            "focusedmon",
            "focusedmonv2",
            "openwindow",
            "closewindow",
            "movewindow",
            "movewindowv2",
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
            registration_ids,
            thread_,
        }
    }

    fn active_workspace(&self, ipc: &Backend) -> Option<CountWorkspace> {
        if !self.separate_outputs {
            let value = ipc.query_json("activeworkspace")?;
            return Some(parse_workspace(&value));
        }
        let monitors = ipc.query_json("monitors")?;
        let Some(monitor) = monitors.as_array().and_then(|list| {
            list.iter().find(|monitor| {
                monitor.get("name").and_then(Value::as_str) == Some(self.bar_output.as_str())
            })
        }) else {
            return Some(CountWorkspace::default());
        };
        let Some(active) = monitor.get("activeWorkspace") else {
            return Some(CountWorkspace::default());
        };
        let address = workspace_address(active);
        if address.is_empty() {
            return Some(CountWorkspace::default());
        }
        let workspaces = ipc.query_json("workspaces")?;
        if let Some(list) = workspaces.as_array() {
            if let Some(workspace) = list
                .iter()
                .find(|workspace| workspace_address(workspace) == address)
            {
                return Some(parse_workspace(workspace));
            }
        }
        Some(CountWorkspace::default())
    }

    pub fn update_inner(&mut self) {
        let ipc = Backend::instance();
        // Keep the last rendered state when the compositor socket is
        // transiently unavailable instead of flashing an empty workspace.
        let Some(workspace) = self.active_workspace(ipc) else {
            return;
        };
        let format = if workspace.windows == 0 && !self.format_empty.is_empty() {
            &self.format_empty
        } else if !workspace.has_fullscreen && !self.format_windowed.is_empty() {
            &self.format_windowed
        } else if workspace.has_fullscreen && !self.format_fullscreen.is_empty() {
            &self.format_fullscreen
        } else if !self.app.icon_label.label_base.format.is_empty() {
            &self.app.icon_label.label_base.format
        } else {
            "{}"
        };
        let mut args = ArgStore::new();
        args.push(workspace.windows.max(0) as usize);
        args.add("count", workspace.windows.max(0) as usize);
        let rendered = format_args(format, &args);
        let label_base = &mut self.app.icon_label.label_base;
        label_base.set_label_markup(&rendered);
        if label_base.base.tooltip_enabled() {
            let tooltip_format = label_base
                .base
                .config
                .get("tooltip-format")
                .and_then(|v| v.as_str());
            if let Some(tooltip_format) = tooltip_format {
                let tooltip = format_args(tooltip_format, &args);
                label_base.set_tooltip_markup(&tooltip);
            }
        }
        let root = label_base.base.event_box.root();
        if let Some(root) = root.as_ref() {
            if workspace.windows == 0 {
                root.add_css_class("empty");
            } else {
                root.remove_css_class("empty");
            }
            if workspace.has_fullscreen {
                root.add_css_class("fullscreen");
            } else {
                root.remove_css_class("fullscreen");
            }
        }
        label_base.base.update();
        self.app.update_app_icon();
    }
}

impl IModule for WindowCount {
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

impl Drop for WindowCount {
    fn drop(&mut self) {
        let ipc = Backend::instance();
        for id in self.registration_ids.drain(..) {
            ipc.unregister(id);
        }
    }
}
