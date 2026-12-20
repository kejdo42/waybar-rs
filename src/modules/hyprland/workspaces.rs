//! hyprland/workspaces — workspace buttons backed by Hyprland IPC.
//!
//! The module snapshots `j/workspaces`, `j/clients`, `j/monitors` and
//! `j/activeworkspace` on every IPC event (with a slow fallback poll), keeping
//! buttons stable by workspace selector. This covers persistent workspaces,
//! window rewrites, special workspaces, CSS state classes, click-to-switch
//! and scroll cycling, including Hyprland 0.57's Lua dispatch protocol.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use regex::Regex;
use serde_json::Value;

use crate::a_module::{AModuleBase, IModule, ScrollDir, MODULE_CLASS};
use crate::modules::hyprland::backend::{Backend, EventCallback, EVENT_RECONNECT};
use crate::util::format::{format as format_args, ArgStore};
use crate::util::regex_collection::RegexCollection;
use crate::util::sleeper_thread::SleeperThread;
use crate::util::string::to_single_line;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum WsKind {
    Numbered,
    Named,
    Special,
}

impl WsKind {
    fn rank(self) -> i32 {
        match self {
            Self::Numbered => 0,
            Self::Named => 1,
            Self::Special => 2,
        }
    }
}

#[derive(Clone, Debug)]
struct WsIdentity {
    address: String,
    raw_name: String,
    name: String,
    kind: WsKind,
    id: i64,
}

#[derive(Clone)]
struct WindowInfo {
    class: String,
    title: String,
}

#[derive(Clone, PartialEq, Eq)]
struct WsEntry {
    key: String,
    address: String,
    raw_name: String,
    name: String,
    id: i64,
    kind: WsKind,
    monitor: String,
    persistent: bool,
    active: bool,
    visible: bool,
    urgent: bool,
    empty: bool,
    windows: String,
    windows_count: i64,
}

#[derive(Clone)]
struct ClickAction {
    address: String,
    name: String,
    kind: WsKind,
    move_to_monitor: bool,
    disable_click: bool,
}

struct WsButton {
    button: crate::ui::Button,
    label: crate::ui::Label,
    action: Rc<RefCell<ClickAction>>,
    classes: Vec<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SortMode {
    Default,
    Name,
    Number,
    Id,
    SpecialCentered,
}

fn config_bool(config: &Value, key: &str, default: bool) -> bool {
    config.get(key).and_then(Value::as_bool).unwrap_or(default)
}

fn json_bool(value: &Value) -> bool {
    value
        .as_bool()
        .or_else(|| value.as_i64().map(|number| number != 0))
        .unwrap_or(false)
}

fn is_special_name(name: &str) -> bool {
    name == "special" || name.starts_with("special:")
}

fn display_special_name(name: &str) -> String {
    name.strip_prefix("special:").unwrap_or(name).to_string()
}

fn workspace_kind_for_address(address: &str) -> WsKind {
    if is_special_name(address) {
        WsKind::Special
    } else if !address.is_empty() && address.chars().all(|c| c.is_ascii_digit()) {
        WsKind::Numbered
    } else {
        WsKind::Named
    }
}

fn workspace_display_name(raw_name: &str, kind: WsKind) -> String {
    if kind == WsKind::Special {
        display_special_name(raw_name)
    } else {
        raw_name.to_string()
    }
}

fn sanitize_css_class(name: &str) -> String {
    let mut result = String::with_capacity(name.len() + 3);
    for c in name.chars() {
        if c.is_alphanumeric() {
            result.extend(c.to_lowercase());
        } else if !result.is_empty() && !result.ends_with('-') {
            result.push('-');
        }
    }
    if result.ends_with('-') {
        result.pop();
    }
    if result.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        result.insert_str(0, "ws-");
    }
    result
}

fn identity_key(identity: &WsIdentity) -> String {
    match identity.kind {
        WsKind::Numbered => format!("num:{}", identity.name),
        WsKind::Named => format!("named:{}", identity.name),
        WsKind::Special => format!("special:{}", identity.name),
    }
}

fn workspace_address(value: &Value) -> String {
    value
        .get("address")
        .and_then(Value::as_str)
        .filter(|address| !address.is_empty())
        .map(str::to_string)
        .or_else(|| {
            value
                .get("id")
                .and_then(Value::as_i64)
                .map(|id| id.to_string())
        })
        .unwrap_or_default()
}

fn parse_identity(value: &Value) -> Option<WsIdentity> {
    if !value.is_object() {
        return None;
    }
    let raw_name = value
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let workspace_type = value.get("type").and_then(Value::as_str).unwrap_or("");
    let id_value = value.get("id").and_then(Value::as_i64);
    if let Some(address) = value.get("address").and_then(Value::as_str) {
        let kind = match workspace_type {
            "special" => WsKind::Special,
            "numbered" => WsKind::Numbered,
            "named" => WsKind::Named,
            _ => {
                if id_value.is_some() {
                    WsKind::Numbered
                } else {
                    WsKind::Named
                }
            }
        };
        return Some(WsIdentity {
            address: address.to_string(),
            raw_name: raw_name.clone(),
            name: workspace_display_name(&raw_name, kind),
            kind,
            id: id_value.unwrap_or(0),
        });
    }
    if let Some(id) = id_value {
        let address = id.to_string();
        let kind = if id > 0 {
            WsKind::Numbered
        } else if is_special_name(&raw_name) {
            WsKind::Special
        } else {
            WsKind::Named
        };
        return Some(WsIdentity {
            address,
            raw_name: raw_name.clone(),
            name: workspace_display_name(&raw_name, kind),
            kind,
            id,
        });
    }
    None
}

fn parse_selector(selector: &str) -> (WsKind, String) {
    if selector.len() > "special:".len() && selector.starts_with("special:") {
        return (WsKind::Special, selector["special:".len()..].to_string());
    }
    if selector.len() > "name:".len() && selector.starts_with("name:") {
        return (WsKind::Named, selector["name:".len()..].to_string());
    }
    (workspace_kind_for_address(selector), selector.to_string())
}

fn identity_from_selector(selector: &str, monitor: &str) -> WsIdentity {
    let (kind, name) = parse_selector(selector);
    let raw_name = if kind == WsKind::Special {
        format!("special:{name}")
    } else {
        name.clone()
    };
    let id = selector.parse::<i64>().unwrap_or(-1);
    let _ = monitor;
    WsIdentity {
        address: selector.to_string(),
        raw_name,
        name,
        kind,
        id,
    }
}

fn selector_matches_identity(selector: &str, identity: &WsIdentity) -> bool {
    let (kind, name) = parse_selector(selector);
    (identity.kind == kind && identity.name == name) || identity.address == selector
}

fn window_rewrite_priority(rule: &mut String) -> i32 {
    let has_title = rule.contains("title");
    let has_class = rule.contains("class");
    match (has_title, has_class) {
        (true, true) => 3,
        (true, false) => 2,
        (false, true) => 1,
        (false, false) => 0,
    }
}

fn select_map_string(map: &HashMap<String, String>, entry: &WsEntry) -> Option<String> {
    if map.is_empty() {
        return None;
    }
    let get = |key: &str| map.get(key).cloned();
    let name = &entry.name;
    if entry.urgent {
        if let Some(value) = get(&format!("urgent:{name}")) {
            return Some(value);
        }
        if let Some(value) = get("urgent") {
            return Some(value);
        }
    }
    if entry.active && entry.kind == WsKind::Special {
        if let Some(value) = get(&format!("active:{name}")) {
            return Some(value);
        }
        if let Some(value) = get(name) {
            return Some(value);
        }
    }
    if entry.active {
        if let Some(value) = get(&format!("active:{name}")) {
            return Some(value);
        }
        if let Some(value) = get("active") {
            return Some(value);
        }
    }
    if entry.kind == WsKind::Special {
        if let Some(value) = get(&format!("special:{name}")) {
            return Some(value);
        }
        if let Some(value) = get("special") {
            return Some(value);
        }
    }
    if let Some(value) = get(name) {
        return Some(value);
    }
    if entry.visible {
        if let Some(value) = get("visible") {
            return Some(value);
        }
    }
    if entry.empty {
        if let Some(value) = get("empty") {
            return Some(value);
        }
    }
    if entry.persistent {
        if let Some(value) = get("persistent") {
            return Some(value);
        }
    }
    get("default")
}

fn select_icon(format_icons: &Value, entry: &WsEntry) -> String {
    let mut map = HashMap::new();
    if let Some(object) = format_icons.as_object() {
        for (key, value) in object {
            if let Some(value) = value.as_str() {
                map.insert(key.clone(), value.to_string());
            }
        }
    }
    if map.is_empty() {
        return entry.name.clone();
    }
    select_map_string(&map, entry).unwrap_or_else(|| entry.name.clone())
}

pub struct Workspaces {
    pub base: AModuleBase,
    box_: crate::ui::Box,
    buttons: HashMap<String, WsButton>,
    order: Vec<String>,
    output_name: String,
    format: String,
    format_icons: Value,
    tooltips: HashMap<String, String>,
    ignore_workspaces: Vec<Regex>,
    persistent_config: Value,
    all_outputs: bool,
    show_special: bool,
    special_visible_only: bool,
    persistent_only: bool,
    active_only: bool,
    hide_active: bool,
    move_to_monitor: bool,
    unique_icons: bool,
    enable_bar_scroll: bool,
    module_scroll_enabled: bool,
    sort_mode: SortMode,
    custom_sort: HashMap<String, u16>,
    format_window_separator: String,
    window_rewrite: Option<RegexCollection>,
    window_rewrite_uses_title: bool,
    window_rewrite_group_threshold: usize,
    window_rewrite_group_format: String,
    max_windows: usize,
    urgent_workspaces: Arc<Mutex<HashSet<String>>>,
    last_entries: Option<Vec<WsEntry>>,
    registration_ids: Vec<usize>,
    #[allow(
        dead_code,
        reason = "retained so the periodic fallback lives until drop"
    )]
    thread_: SleeperThread,
}

impl Workspaces {
    pub fn new(id: &str, config: &Value, vertical: bool, output_name: &str) -> Self {
        let disable_scroll = config_bool(config, "disable-scroll", false);
        // Upstream constructs the workspaces module with scroll handling off;
        // module-level scroll is enabled only by on-scroll-*/actions config,
        // while enable-bar-scroll connects the bar window handler.
        let base = AModuleBase::new(config, "workspaces", id, false, false);
        let orientation = if vertical {
            crate::ui::Orientation::Vertical
        } else {
            crate::ui::Orientation::Horizontal
        };
        let box_ = crate::ui::Box::new(orientation, 0);
        box_.set_widget_name("workspaces");
        box_.add_css_class(MODULE_CLASS);
        if !id.is_empty() {
            box_.add_css_class(id);
        }
        base.event_box.append(&box_);

        let mut custom_sort = HashMap::new();
        if let Some(items) = config.get("custom-sort").and_then(Value::as_array) {
            let mut priority = 0u16;
            for item in items {
                if let Some(name) = item.as_str() {
                    custom_sort.insert(name.to_string(), priority);
                    priority = priority.saturating_add(1);
                }
            }
        }

        let mut ignore_workspaces = Vec::new();
        if let Some(items) = config.get("ignore-workspaces").and_then(Value::as_array) {
            for item in items {
                let Some(rule) = item.as_str() else {
                    continue;
                };
                match Regex::new(&format!("(?i)^(?:{rule})$")) {
                    Ok(re) => ignore_workspaces.push(re),
                    Err(error) => log::error!("Invalid rule {rule}: {error}"),
                }
            }
        }

        let mut sort_mode = match config
            .get("sort-by")
            .and_then(Value::as_str)
            .unwrap_or("default")
        {
            "name" => SortMode::Name,
            "number" => SortMode::Number,
            "id" => SortMode::Id,
            "special-centered" => SortMode::SpecialCentered,
            _ => SortMode::Default,
        };
        if sort_mode == SortMode::Default {
            if config_bool(config, "sort-by-id", false)
                || config_bool(config, "sort-by-number", false)
            {
                sort_mode = SortMode::Id;
            } else if config_bool(config, "sort-by-name", false)
                || config_bool(config, "alphabetical_sort", false)
            {
                sort_mode = SortMode::Name;
            }
        }

        let mut tooltips = HashMap::new();
        if let Some(map) = config.get("tooltips").and_then(Value::as_object) {
            for (name, value) in map {
                if let Some(format) = value.as_str() {
                    tooltips.insert(name.clone(), format.to_string());
                }
            }
        }
        tooltips
            .entry("default".to_string())
            .or_insert_with(|| "{name}".to_string());
        tooltips.entry(String::new()).or_default();

        let window_rewrite_uses_title = config
            .get("window-rewrite")
            .and_then(Value::as_object)
            .is_some_and(|map| map.keys().any(|key| key.contains("title")));
        let window_rewrite = if config.get("window-rewrite").is_some_and(Value::is_object) {
            let default_repr = config
                .get("window-rewrite-default")
                .and_then(Value::as_str)
                .unwrap_or("?");
            Some(RegexCollection::new(
                config.get("window-rewrite").unwrap_or(&Value::Null),
                default_repr,
                window_rewrite_priority,
                true,
            ))
        } else {
            None
        };

        let workspace_taskbar_enabled = config
            .get("workspace-taskbar")
            .and_then(|taskbar| taskbar.get("enable"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if workspace_taskbar_enabled {
            log::warn!(
                "workspaces: workspace-taskbar.enable is not implemented yet; using text window rewrites"
            );
        }

        let format = config
            .get("format")
            .and_then(Value::as_str)
            .unwrap_or("{name}")
            .to_string();

        let mut module = Self {
            base,
            box_,
            buttons: HashMap::new(),
            order: Vec::new(),
            output_name: output_name.to_string(),
            format,
            format_icons: config.get("format-icons").cloned().unwrap_or(Value::Null),
            tooltips,
            ignore_workspaces,
            persistent_config: config
                .get("persistent-workspaces")
                .cloned()
                .unwrap_or(Value::Null),
            all_outputs: config_bool(config, "all-outputs", false),
            show_special: config_bool(config, "show-special", false),
            special_visible_only: config_bool(config, "special-visible-only", false),
            persistent_only: config_bool(config, "persistent-only", false),
            active_only: config_bool(config, "active-only", false)
                || config_bool(config, "current-only", false),
            hide_active: config_bool(config, "hide-active", false),
            move_to_monitor: config_bool(config, "move-to-monitor", false),
            unique_icons: config_bool(config, "unique-icons", false),
            enable_bar_scroll: config_bool(config, "enable-bar-scroll", false),
            module_scroll_enabled: !disable_scroll,
            sort_mode,
            custom_sort,
            format_window_separator: config
                .get("format-window-separator")
                .or_else(|| config.get("window-rewrite-separator"))
                .and_then(Value::as_str)
                .unwrap_or(" ")
                .to_string(),
            window_rewrite,
            window_rewrite_uses_title,
            window_rewrite_group_threshold: config
                .get("window-rewrite-group-threshold")
                .and_then(Value::as_i64)
                .unwrap_or(0)
                .max(0) as usize,
            window_rewrite_group_format: config
                .get("window-rewrite-group-format")
                .and_then(Value::as_str)
                .unwrap_or("{icon}×{count}")
                .to_string(),
            max_windows: config
                .get("max-windows")
                .and_then(Value::as_i64)
                .unwrap_or(0)
                .max(0) as usize,
            urgent_workspaces: Arc::new(Mutex::new(HashSet::new())),
            last_entries: None,
            registration_ids: Vec::new(),
            thread_: SleeperThread::new(),
        };

        let ipc = Backend::instance();
        let dp = module.base.dp.clone();
        let urgent_workspaces = Arc::clone(&module.urgent_workspaces);
        let callback: EventCallback = Arc::new(move |event| {
            if event == EVENT_RECONNECT {
                dp.emit();
                return;
            }
            if let Some((name, payload)) = event.split_once(">>") {
                if name == "urgent" {
                    let address = if payload.starts_with("0x") {
                        payload.to_string()
                    } else {
                        format!("0x{payload}")
                    };
                    if let Some(clients) = Backend::instance().query_json("clients") {
                        if let Some(list) = clients.as_array() {
                            if let Some(client) = list.iter().find(|client| {
                                client.get("address").and_then(Value::as_str)
                                    == Some(address.as_str())
                            }) {
                                if let Some(workspace) = client.get("workspace") {
                                    let workspace = workspace_address(workspace);
                                    if !workspace.is_empty() {
                                        urgent_workspaces.lock().unwrap().insert(workspace);
                                    }
                                }
                            }
                        }
                    }
                }
                if matches!(
                    name,
                    "workspace"
                        | "workspacev2"
                        | "createworkspace"
                        | "createworkspacev2"
                        | "destroyworkspace"
                        | "destroyworkspacev2"
                        | "moveworkspace"
                        | "moveworkspacev2"
                        | "renameworkspace"
                        | "activespecial"
                        | "focusedmon"
                        | "focusedmonv2"
                        | "openwindow"
                        | "closewindow"
                        | "movewindow"
                        | "movewindowv2"
                        | "windowtitlev2"
                        | "activewindowv2"
                        | "urgent"
                        | "configreloaded"
                        | "changeworkspaceid"
                ) {
                    dp.emit();
                }
            }
        });
        for event in [
            "workspace",
            "workspacev2",
            "createworkspace",
            "createworkspacev2",
            "destroyworkspace",
            "destroyworkspacev2",
            "moveworkspace",
            "moveworkspacev2",
            "renameworkspace",
            "activespecial",
            "focusedmon",
            "focusedmonv2",
            "openwindow",
            "closewindow",
            "movewindow",
            "movewindowv2",
            "windowtitlev2",
            "activewindowv2",
            "urgent",
            "configreloaded",
            "changeworkspaceid",
            EVENT_RECONNECT,
        ] {
            module
                .registration_ids
                .push(ipc.register(event, Arc::clone(&callback)));
        }

        let dp = module.base.dp.clone();
        let mut thread_ = SleeperThread::new();
        let handle = thread_.handle();
        thread_.set(move || {
            dp.emit();
            handle.sleep_for(std::time::Duration::from_secs(3));
        });
        module.thread_ = thread_;
        module
    }

    pub fn bar_scroll_wanted(&self) -> bool {
        self.enable_bar_scroll
    }

    pub fn bar_scroll(&mut self, dx: f64, dy: f64, smooth: bool) -> bool {
        let has_custom = ["on-scroll-up", "on-scroll-down"]
            .iter()
            .any(|key| self.base.config.get(*key).is_some_and(Value::is_string));
        if has_custom {
            return self.dispatch_base_scroll(dx, dy, smooth);
        }
        self.scroll(dx, dy, smooth)
    }

    fn persistent_workspaces_for_monitor(&self, monitors: &Value) -> Vec<String> {
        let Some(map) = self.persistent_config.as_object() else {
            return Vec::new();
        };
        if map.is_empty() {
            return Vec::new();
        }
        let current_monitor = self.output_name.as_str();
        let monitor_in_config = map.keys().any(|key| key == current_monitor);
        let monitor_id = monitors
            .as_array()
            .and_then(|list| {
                list.iter()
                    .find(|monitor| {
                        monitor.get("name").and_then(Value::as_str) == Some(current_monitor)
                    })
                    .and_then(|monitor| monitor.get("id").and_then(Value::as_i64))
            })
            .unwrap_or(0);
        let mut result = Vec::new();
        for (key, value) in map {
            let can_create = key == current_monitor || (key == "*" && !monitor_in_config);
            if let Some(amount) = value.as_i64() {
                if can_create {
                    for index in 0..amount.max(0) {
                        result.push((monitor_id * amount + index + 1).to_string());
                    }
                }
            } else if let Some(items) = value.as_array() {
                if !items.is_empty() {
                    if can_create {
                        for item in items {
                            if let Some(name) = item.as_str() {
                                result.push(name.to_string());
                            } else if item.is_number() {
                                result.push(item.to_string());
                            }
                        }
                    } else if items
                        .iter()
                        .any(|monitor| monitor.as_str() == Some(current_monitor))
                    {
                        result.push(key.clone());
                    }
                } else {
                    result.push(key.clone());
                }
            } else {
                result.push(key.clone());
            }
        }
        result
    }

    fn render_windows(&mut self, infos: &[WindowInfo]) -> String {
        let Some(rules) = self.window_rewrite.as_mut() else {
            return String::new();
        };
        let unique_icons = self.unique_icons;
        let max_windows = self.max_windows;
        let mut reprs = Vec::new();
        for info in infos {
            if max_windows > 0 && reprs.len() >= max_windows {
                break;
            }
            let class = glib::markup_escape_text(&to_single_line(&info.class)).to_string();
            let title = glib::markup_escape_text(&to_single_line(&info.title)).to_string();
            let key = if self.window_rewrite_uses_title {
                format!("class<{class}> title<{title}>")
            } else {
                format!("class<{class}>")
            };
            let mut matched = false;
            let repr = rules.get(&key, &mut matched);
            let mut args = ArgStore::new();
            args.add("class", class);
            args.add("title", title.clone());
            args.add("name", title);
            let rendered = format_args(&repr, &args);
            if unique_icons
                && !rendered.is_empty()
                && reprs.iter().any(|existing: &String| existing == &rendered)
            {
                continue;
            }
            if !rendered.is_empty() {
                reprs.push(rendered);
            }
        }
        if self.window_rewrite_group_threshold > 0 {
            let mut groups: Vec<(String, usize)> = Vec::new();
            for repr in reprs {
                if let Some(found) = groups.iter_mut().find(|(icon, _)| *icon == repr) {
                    found.1 += 1;
                } else {
                    groups.push((repr, 1));
                }
            }
            let mut expanded = Vec::new();
            for (icon, count) in groups {
                if count >= self.window_rewrite_group_threshold {
                    let mut args = ArgStore::new();
                    args.add("icon", icon.clone());
                    args.add("count", count);
                    expanded.push(format_args(&self.window_rewrite_group_format, &args));
                } else {
                    for _ in 0..count {
                        expanded.push(icon.clone());
                    }
                }
            }
            reprs = expanded;
        }
        reprs.join(&self.format_window_separator)
    }

    fn snapshot(&mut self) -> Option<Vec<WsEntry>> {
        let ipc = Backend::instance();
        let workspaces = ipc.query_json("workspaces")?;
        let clients = ipc.query_json("clients")?;
        let monitors = ipc.query_json("monitors")?;
        let active_workspace = ipc.query_json("activeworkspace")?;

        let mut focused_address = workspace_address(&active_workspace);
        let mut focused_special = String::new();
        let mut visible_addresses: HashSet<String> = HashSet::new();
        let mut visible_specials: HashSet<String> = HashSet::new();
        if let Some(list) = monitors.as_array() {
            for monitor in list {
                let focused = json_bool(monitor.get("focused").unwrap_or(&Value::Null));
                if let Some(special) = monitor.get("specialWorkspace") {
                    let address = workspace_address(special);
                    let raw = special
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    if !address.is_empty() && address != "0" && !raw.is_empty() {
                        let display = display_special_name(raw);
                        visible_addresses.insert(address);
                        visible_specials.insert(display.clone());
                        if focused {
                            focused_special = display;
                        }
                    }
                }
                if let Some(active) = monitor.get("activeWorkspace") {
                    let address = workspace_address(active);
                    if !address.is_empty() {
                        visible_addresses.insert(address.clone());
                        if focused && focused_special.is_empty() {
                            focused_address = address;
                        }
                    }
                }
            }
        }
        if !focused_special.is_empty() {
            focused_address.clear();
        }

        let mut clients_by_workspace: HashMap<String, Vec<WindowInfo>> = HashMap::new();
        if let Some(list) = clients.as_array() {
            for client in list {
                let Some(workspace) = client.get("workspace") else {
                    continue;
                };
                let address = workspace_address(workspace);
                if address.is_empty() {
                    continue;
                }
                let class = client
                    .get("class")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let title = client
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                clients_by_workspace
                    .entry(address)
                    .or_default()
                    .push(WindowInfo { class, title });
            }
        }

        let all_live_addresses: HashSet<String> = workspaces
            .as_array()
            .map(|list| {
                list.iter()
                    .filter_map(parse_identity)
                    .map(|identity| identity.address)
                    .collect()
            })
            .unwrap_or_default();
        let persistent_names = self.persistent_workspaces_for_monitor(&monitors);
        let mut live_entries = Vec::new();
        let mut consumed_persistent: HashSet<String> = HashSet::new();
        let mut live_identities: Vec<WsIdentity> = Vec::new();

        if let Some(list) = workspaces.as_array() {
            for workspace in list {
                let Some(identity) = parse_identity(workspace) else {
                    continue;
                };
                if workspace.get("address").is_none() && identity.kind == WsKind::Special {
                    // Older Hyprland reports special workspaces only by name.
                }
                if self
                    .ignore_workspaces
                    .iter()
                    .any(|rule| rule.is_match(&identity.raw_name) || rule.is_match(&identity.name))
                {
                    continue;
                }
                let monitor = workspace
                    .get("monitor")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                if !self.all_outputs && monitor != self.output_name {
                    continue;
                }
                if identity.kind == WsKind::Special && !self.show_special {
                    continue;
                }
                let active = match identity.kind {
                    WsKind::Special => {
                        !focused_special.is_empty() && identity.name == focused_special
                    }
                    _ => identity.address == focused_address,
                };
                let visible = visible_addresses.contains(&identity.address)
                    || (identity.kind == WsKind::Special
                        && visible_specials.contains(&identity.name));
                let windows_count = workspace
                    .get("windows")
                    .and_then(Value::as_i64)
                    .unwrap_or(0);
                let persistent = json_bool(workspace.get("ispersistent").unwrap_or(&Value::Null))
                    || json_bool(workspace.get("persistent-rule").unwrap_or(&Value::Null))
                    || json_bool(workspace.get("persistent-config").unwrap_or(&Value::Null))
                    || persistent_names
                        .iter()
                        .any(|name| selector_matches_identity(name, &identity));
                if let Some(name) = persistent_names
                    .iter()
                    .find(|name| selector_matches_identity(name, &identity))
                {
                    consumed_persistent.insert(name.clone());
                }
                let infos = clients_by_workspace
                    .get(&identity.address)
                    .map(Vec::as_slice)
                    .unwrap_or(&[]);
                let windows = self.render_windows(infos);
                live_identities.push(identity.clone());
                live_entries.push(WsEntry {
                    key: identity_key(&identity),
                    address: identity.address,
                    raw_name: identity.raw_name,
                    name: identity.name,
                    id: identity.id,
                    kind: identity.kind,
                    monitor,
                    persistent,
                    active,
                    visible,
                    urgent: false,
                    empty: windows_count == 0,
                    windows,
                    windows_count,
                });
            }
        }

        for name in persistent_names {
            if consumed_persistent.contains(&name) {
                continue;
            }
            let identity = identity_from_selector(&name, &self.output_name);
            if self
                .ignore_workspaces
                .iter()
                .any(|rule| rule.is_match(&identity.raw_name) || rule.is_match(&identity.name))
            {
                continue;
            }
            if identity.kind == WsKind::Special && !self.show_special {
                continue;
            }
            // A live workspace may have been filtered out by monitor/output;
            // still treat it as existing when matching persistent entries.
            if live_identities.iter().any(|live| {
                (live.kind == identity.kind && live.name == identity.name)
                    || live.address == identity.address
            }) {
                continue;
            }
            live_entries.push(WsEntry {
                key: identity_key(&identity),
                address: identity.address,
                raw_name: identity.raw_name,
                name: identity.name,
                id: identity.id,
                kind: identity.kind,
                monitor: self.output_name.clone(),
                persistent: true,
                active: false,
                visible: false,
                urgent: false,
                empty: true,
                windows: String::new(),
                windows_count: 0,
            });
        }

        let urgent = {
            let mut urgent = self.urgent_workspaces.lock().unwrap();
            urgent.retain(|address| all_live_addresses.contains(address));
            urgent.clone()
        };
        for entry in &mut live_entries {
            entry.urgent = urgent.contains(&entry.address);
            if entry.active && entry.urgent {
                entry.urgent = false;
                self.urgent_workspaces
                    .lock()
                    .unwrap()
                    .remove(&entry.address);
            }
        }
        live_entries.retain(|entry| {
            if self.persistent_only && !entry.persistent {
                return false;
            }
            if self.hide_active
                && entry.active
                && !entry.persistent
                && entry.kind != WsKind::Special
            {
                return false;
            }
            if self.active_only
                && !entry.active
                && !entry.persistent
                && !entry.visible
                && entry.kind != WsKind::Special
            {
                return false;
            }
            if self.special_visible_only && entry.kind == WsKind::Special && !entry.visible {
                return false;
            }
            true
        });
        Some(live_entries)
    }

    fn sort_entries(&self, entries: &mut Vec<WsEntry>) {
        if !self.custom_sort.is_empty() {
            entries.sort_by(|a, b| {
                let pa = self.custom_sort.get(&a.name);
                let pb = self.custom_sort.get(&b.name);
                match (pa, pb) {
                    (Some(pa), Some(pb)) if pa != pb => pa.cmp(pb),
                    (Some(_), None) => std::cmp::Ordering::Less,
                    (None, Some(_)) => std::cmp::Ordering::Greater,
                    _ => compare_default(a, b),
                }
            });
            return;
        }
        match self.sort_mode {
            SortMode::Name => entries.sort_by(|a, b| a.name.cmp(&b.name)),
            SortMode::Number => {
                entries.sort_by(
                    |a, b| match (a.name.parse::<i64>(), b.name.parse::<i64>()) {
                        (Ok(na), Ok(nb)) => na.cmp(&nb),
                        _ => a.name.cmp(&b.name),
                    },
                )
            }
            SortMode::Id => entries.sort_by(compare_id),
            SortMode::SpecialCentered => {
                entries.sort_by(compare_default);
                let mut specials = Vec::new();
                let mut normals = Vec::new();
                for entry in entries.drain(..) {
                    if entry.kind == WsKind::Special {
                        specials.push(entry);
                    } else {
                        normals.push(entry);
                    }
                }
                let center = normals.len() / 2;
                let tail = normals.split_off(center);
                *entries = normals;
                entries.extend(specials);
                entries.extend(tail);
            }
            SortMode::Default => entries.sort_by(compare_default),
        }
    }

    fn update_inner(&mut self) {
        let Some(mut entries) = self.snapshot() else {
            self.base.update();
            return;
        };
        self.sort_entries(&mut entries);
        if self.last_entries.as_ref() == Some(&entries) {
            self.base.update();
            return;
        }
        self.last_entries = Some(entries.clone());

        let order: Vec<String> = entries.iter().map(|entry| entry.key.clone()).collect();
        let id_set: HashSet<String> = order.iter().cloned().collect();
        let stale: Vec<String> = self
            .buttons
            .keys()
            .filter(|key| !id_set.contains(*key))
            .cloned()
            .collect();
        for key in stale {
            if let Some(ws) = self.buttons.remove(&key) {
                ws.button.destroy();
            }
        }

        for entry in &entries {
            if self.buttons.contains_key(&entry.key) {
                continue;
            }
            let button = crate::ui::Button::new();
            button.set_has_frame(false);
            button.add_css_class("flat");
            button.set_widget_name(&format!("hyprland-workspace-{}", entry.name));
            let label = crate::ui::Label::new(None);
            label.add_css_class("workspace-label");
            button.set_child(Some(&label));
            let action = Rc::new(RefCell::new(ClickAction {
                address: entry.address.clone(),
                name: entry.name.clone(),
                kind: entry.kind,
                move_to_monitor: self.move_to_monitor,
                disable_click: config_bool(&self.base.config, "disable-click", false),
            }));
            let action_ref = Rc::clone(&action);
            button.on_press(move |_widget, _button, n_press, _x, _y| {
                if n_press != 1 {
                    return false;
                }
                let action = action_ref.borrow().clone();
                if action.disable_click {
                    return true;
                }
                let ipc = Backend::instance();
                match action.kind {
                    WsKind::Numbered => {
                        if action.move_to_monitor {
                            ipc.dispatch("focusworkspaceoncurrentmonitor", &action.address);
                        } else {
                            ipc.dispatch("workspace", &action.address);
                        }
                    }
                    WsKind::Named => {
                        let selector = format!("name:{}", action.name);
                        if action.move_to_monitor {
                            ipc.dispatch("focusworkspaceoncurrentmonitor", &selector);
                        } else {
                            ipc.dispatch("workspace", &selector);
                        }
                    }
                    WsKind::Special => {
                        ipc.dispatch("togglespecialworkspace", &action.name);
                    }
                }
                true
            });
            let button_enter = button.clone();
            button.on_enter(move |_widget| {
                button_enter.add_css_class("workspace-hover");
            });
            let button_leave = button.clone();
            button.on_leave(move |_widget| {
                button_leave.remove_css_class("workspace-hover");
            });
            let key = entry.key.clone();
            self.box_.append(&button);
            self.buttons.insert(
                key,
                WsButton {
                    button,
                    label,
                    action,
                    classes: Vec::new(),
                },
            );
        }

        if self.order != order {
            for (index, key) in order.iter().enumerate() {
                if let Some(ws) = self.buttons.get(key) {
                    let button = ws.button.clone();
                    if index == 0 {
                        self.box_
                            .reorder_child_after(&button, None::<&crate::ui::Widget>);
                    } else if let Some(previous) = self.buttons.get(&order[index - 1]) {
                        self.box_
                            .reorder_child_after(&button, Some(&previous.button));
                    }
                }
            }
            self.order = order;
        }

        for entry in &entries {
            let icon = select_icon(&self.format_icons, entry);
            let mut args = ArgStore::new();
            args.add("id", entry.address.clone());
            args.add("name", entry.name.clone());
            args.add("icon", icon.clone());
            args.add("windows", entry.windows.clone());
            args.add("output", self.output_name.clone());
            args.add("monitor", self.output_name.clone());
            let text = format_args(&self.format, &args);
            if let Some(ws) = self.buttons.get_mut(&entry.key) {
                {
                    let mut action = ws.action.borrow_mut();
                    action.address = entry.address.clone();
                    action.name = entry.name.clone();
                    action.kind = entry.kind;
                    action.move_to_monitor = self.move_to_monitor;
                    action.disable_click = config_bool(&self.base.config, "disable-click", false);
                }
                ws.label.set_markup(&text);
                let mut desired = Vec::new();
                for (class, enabled) in [
                    ("active", entry.active),
                    ("special", entry.kind == WsKind::Special),
                    ("empty", entry.empty),
                    ("persistent", entry.persistent),
                    ("urgent", entry.urgent),
                    ("visible", entry.visible),
                    ("hosting-monitor", entry.monitor == self.output_name),
                ] {
                    if enabled {
                        desired.push(class.to_string());
                    }
                }
                let name_class = sanitize_css_class(&entry.name);
                if !name_class.is_empty() {
                    desired.push(name_class);
                }
                for class in ws.classes.iter().filter(|class| !desired.contains(class)) {
                    ws.button.remove_css_class(class);
                }
                for class in desired.iter().filter(|class| !ws.classes.contains(class)) {
                    ws.button.add_css_class(class);
                }
                ws.classes = desired;
                if self.base.tooltip_enabled() {
                    if let Some(tooltip_template) = select_map_string(&self.tooltips, entry) {
                        if tooltip_template.is_empty() {
                            ws.button.set_has_tooltip(false);
                        } else {
                            let mut tooltip_args = ArgStore::new();
                            tooltip_args
                                .add("id", glib::markup_escape_text(&entry.address).to_string());
                            tooltip_args
                                .add("name", glib::markup_escape_text(&entry.name).to_string());
                            tooltip_args.add("icon", icon.clone());
                            tooltip_args.add("windows", entry.windows.clone());
                            tooltip_args.add("output", self.output_name.clone());
                            tooltip_args.add("monitor", self.output_name.clone());
                            let tooltip = format_args(&tooltip_template, &tooltip_args);
                            ws.button.set_tooltip_markup(Some(&tooltip));
                        }
                    }
                }
            }
        }
        self.base.update();
    }

    fn scroll(&mut self, dx: f64, dy: f64, smooth: bool) -> bool {
        match self.base.get_scroll_dir(dx, dy, smooth) {
            ScrollDir::Up | ScrollDir::Left => {
                let arg = if self.all_outputs { "e-1" } else { "m-1" };
                Backend::instance().dispatch("workspace", arg);
                true
            }
            ScrollDir::Down | ScrollDir::Right => {
                let arg = if self.all_outputs { "e+1" } else { "m+1" };
                Backend::instance().dispatch("workspace", arg);
                true
            }
            ScrollDir::None => true,
        }
    }
}

impl WsEntry {
    fn number(&self) -> Option<i32> {
        if self.kind == WsKind::Numbered {
            self.address.parse::<i32>().ok()
        } else {
            None
        }
    }
}

fn compare_default(a: &WsEntry, b: &WsEntry) -> std::cmp::Ordering {
    if a.kind.rank() != b.kind.rank() {
        return a.kind.rank().cmp(&b.kind.rank());
    }
    let a_number = a.number();
    let b_number = b.number();
    if a_number.is_some() != b_number.is_some() {
        return a_number.is_some().cmp(&b_number.is_some()).reverse();
    }
    if let (Some(a_number), Some(b_number)) = (a_number, b_number) {
        return a_number.cmp(&b_number);
    }
    a.name.cmp(&b.name)
}

fn compare_id(a: &WsEntry, b: &WsEntry) -> std::cmp::Ordering {
    let a_number = a.number();
    let b_number = b.number();
    if a_number.is_some() != b_number.is_some() {
        return a_number.is_some().cmp(&b_number.is_some()).reverse();
    }
    if let (Some(a_number), Some(b_number)) = (a_number, b_number) {
        return a_number.cmp(&b_number);
    }
    if a.kind.rank() != b.kind.rank() {
        return a.kind.rank().cmp(&b.kind.rank());
    }
    a.name.cmp(&b.name)
}

impl IModule for Workspaces {
    fn base(&self) -> &AModuleBase {
        &self.base
    }

    fn base_mut(&mut self) -> &mut AModuleBase {
        &mut self.base
    }

    fn update(&mut self) {
        self.update_inner();
    }

    fn widget(&self) -> &crate::ui::Widget {
        self.base.event_box.as_ref()
    }

    fn do_action(&mut self, _name: &str) {}

    fn wants_bar_scroll(&self) -> bool {
        self.bar_scroll_wanted()
    }

    fn handle_bar_scroll(&mut self, dx: f64, dy: f64, smooth: bool) -> bool {
        self.bar_scroll(dx, dy, smooth)
    }

    fn handle_scroll(&mut self, dx: f64, dy: f64, smooth: bool) -> bool {
        if [
            "on-scroll-up",
            "on-scroll-down",
            "on-scroll-left",
            "on-scroll-right",
        ]
        .iter()
        .any(|key| {
            self.base
                .config
                .get(*key)
                .map(Value::is_string)
                .unwrap_or(false)
        }) {
            return self.dispatch_base_scroll(dx, dy, smooth);
        }
        if !self.module_scroll_enabled {
            return false;
        }
        self.scroll(dx, dy, smooth)
    }
}

impl Drop for Workspaces {
    fn drop(&mut self) {
        let ipc = Backend::instance();
        for id in self.registration_ids.drain(..) {
            ipc.unregister(id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitizes_workspace_css_names() {
        assert_eq!(sanitize_css_class("1"), "ws-1");
        assert_eq!(sanitize_css_class("special:foo"), "special-foo");
        assert_eq!(sanitize_css_class("My Workspace!"), "my-workspace");
    }

    #[test]
    fn parses_numbered_named_and_special_identities() {
        let numbered = parse_identity(&serde_json::json!({
            "id": 2, "name": "2", "type": "normal", "address": "2"
        }))
        .unwrap();
        assert_eq!(numbered.kind, WsKind::Numbered);
        assert_eq!(numbered.name, "2");

        let named = parse_identity(&serde_json::json!({
            "id": -1, "name": "web", "type": "named", "address": "web"
        }))
        .unwrap();
        assert_eq!(named.kind, WsKind::Named);
        assert_eq!(named.name, "web");

        let special = parse_identity(&serde_json::json!({
            "id": -99, "name": "special:magic", "type": "special", "address": "special:magic"
        }))
        .unwrap();
        assert_eq!(special.kind, WsKind::Special);
        assert_eq!(special.name, "magic");
    }

    #[test]
    fn workspace_identity_matches_upstream_schema_edge_cases() {
        assert!(parse_identity(&serde_json::json!({"name": "orphan"})).is_none());

        // Normal schema with an integer id is numbered even when renamed.
        let renamed = parse_identity(&serde_json::json!({
            "id": 3, "address": "3", "type": "normal", "name": "code"
        }))
        .unwrap();
        assert_eq!(renamed.kind, WsKind::Numbered);
        assert_eq!(renamed.name, "code");

        // Without an id, type=normal is named.
        let named = parse_identity(&serde_json::json!({
            "address": "web", "type": "normal", "name": "web"
        }))
        .unwrap();
        assert_eq!(named.kind, WsKind::Named);

        // Legacy sign-encoded ids.
        let special = parse_identity(&serde_json::json!({
            "id": -99, "name": "special:special"
        }))
        .unwrap();
        assert_eq!(special.kind, WsKind::Special);
        assert_eq!(special.address, "-99");
        assert_eq!(special.name, "special");

        let legacy_named = parse_identity(&serde_json::json!({
            "id": -99, "name": "specialfoo"
        }))
        .unwrap();
        assert_eq!(legacy_named.kind, WsKind::Named);
    }

    #[test]
    fn parses_workspace_selectors_and_separates_named_from_special() {
        let named = identity_from_selector("name:web", "Virtual-1");
        assert_eq!(named.kind, WsKind::Named);
        assert_eq!(named.name, "web");
        assert_eq!(named.raw_name, "web");

        let special = identity_from_selector("special:spotify", "Virtual-1");
        assert_eq!(special.kind, WsKind::Special);
        assert_eq!(special.name, "spotify");
        assert_eq!(special.raw_name, "special:spotify");

        let bare = identity_from_selector("special", "Virtual-1");
        assert_eq!(bare.kind, WsKind::Special);
        assert_eq!(bare.name, "special");
        assert_eq!(bare.raw_name, "special:special");

        let live_special = parse_identity(&serde_json::json!({
            "id": -99, "address": "special:foo", "type": "special", "name": "special:foo"
        }))
        .unwrap();
        assert!(!selector_matches_identity("foo", &live_special));
        assert!(selector_matches_identity("special:foo", &live_special));
    }

    fn test_entry(address: &str, name: &str, kind: WsKind) -> WsEntry {
        WsEntry {
            key: identity_key(&WsIdentity {
                address: address.to_string(),
                raw_name: name.to_string(),
                name: name.to_string(),
                kind,
                id: 0,
            }),
            address: address.to_string(),
            raw_name: name.to_string(),
            name: name.to_string(),
            id: 0,
            kind,
            monitor: String::new(),
            persistent: false,
            active: false,
            visible: false,
            urgent: false,
            empty: false,
            windows: String::new(),
            windows_count: 0,
        }
    }

    #[test]
    fn workspace_order_derives_numbers_from_address() {
        let two = test_entry("2", "2", WsKind::Numbered);
        let ten = test_entry("10", "10", WsKind::Numbered);
        let renamed = test_entry("3", "code", WsKind::Numbered);
        let numberless = test_entry("99999999999999", "15", WsKind::Numbered);
        let named = test_entry("-1377", "web", WsKind::Named);
        let special = test_entry("-99", "special", WsKind::Special);

        assert!(compare_default(&two, &ten).is_lt());
        assert!(compare_default(&renamed, &ten).is_lt());
        assert!(compare_default(&two, &numberless).is_lt());
        assert!(compare_default(&numberless, &named).is_lt());
        assert!(compare_default(&named, &special).is_lt());
        // A named workspace named "15" does not participate in numeric order.
        assert!(compare_default(&ten, &named).is_lt());
    }
}
