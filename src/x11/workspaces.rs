// x11/workspaces.rs — X11 replacement for the Wayland `*/workspaces` and
// `*/tags` modules.
//
// EWMH desktops (`_NET_NUMBER_OF_DESKTOPS`, `_NET_DESKTOP_NAMES`,
// `_NET_CURRENT_DESKTOP`) are rendered as individual `GtkButton`s inside a
// `#workspaces` box, mirroring `modules/sway/workspaces.cpp`: format
// placeholders, `format-icons`, CSS state classes, sorting, persistent
// workspaces, ignore rules, window rewrites, click-to-switch and scroll
// cycling.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::time::Duration;

use regex::Regex;

use crate::a_module::{AModuleBase, IModule, ScrollDir, MODULE_CLASS};
use crate::util::format::{format as format_args, ArgStore};
use crate::util::regex_collection::RegexCollection;
use crate::util::sleeper_thread::SleeperThread;
use crate::util::string::to_single_line;
use crate::x11::connection::{PropertyEventWatcher, X11Connection};
use crate::x11::ewmh;

#[derive(Clone)]
struct WindowInfo {
    class: String,
    title: String,
}

#[derive(Clone, PartialEq, Eq)]
struct WsEntry {
    name: String,
    num: i32,
    desktop_index: Option<u32>,
    persistent: bool,
    focused: bool,
    urgent: bool,
    empty: bool,
    windows: String,
}

struct WsButton {
    button: crate::ui::Button,
    label: crate::ui::Label,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SortMode {
    Default,
    Name,
    Number,
    Id,
    Coordinates,
}

pub struct Workspaces {
    pub base: AModuleBase,
    box_: crate::ui::Box,
    buttons: HashMap<String, WsButton>,
    order: Vec<String>,
    output_name: String,
    is_tags: bool,
    sort_mode: SortMode,
    custom_sort: HashMap<String, u16>,
    format_icons: serde_json::Value,
    tooltips: HashMap<String, String>,
    ignore_workspaces: Vec<Regex>,
    persistent_workspaces: Vec<(String, Option<String>)>,
    current_only: bool,
    hide_empty: bool,
    num_tags: Option<usize>,
    tag_labels: Vec<String>,
    hide_vacant: bool,
    tag_filter: Option<HashSet<u64>>,
    display_condition: String,
    format_window_separator: String,
    window_rewrite: Option<RegexCollection>,
    window_rewrite_group_threshold: usize,
    window_rewrite_group_format: String,
    max_windows: usize,
    disable_markup: bool,
    reverse_scroll: bool,
    wraparound_disabled: bool,
    disable_auto_back_and_forth: bool,
    enable_bar_scroll: bool,
    module_scroll_enabled: bool,
    #[allow(
        dead_code,
        reason = "EWMH desktops have no hidden state; every desktop is visible"
    )]
    ignore_hidden: bool,
    #[allow(dead_code, reason = "no distinct output in the EWMH backend")]
    no_switch_output: bool,
    #[allow(dead_code, reason = "Sway mouse_warping has no X11 equivalent")]
    warp_on_scroll: bool,
    #[allow(dead_code, reason = "overview mode has no EWMH equivalent")]
    overview_label: String,
    #[allow(dead_code, reason = "embedded window widgets are not implemented yet")]
    workspace_taskbar_enabled: bool,
    #[allow(dead_code, reason = "tag bitmasks have no EWMH equivalent")]
    set_tags: Vec<u64>,
    #[allow(dead_code, reason = "tag bitmasks have no EWMH equivalent")]
    toggle_tags: Vec<u64>,
    last_focused: Rc<Cell<Option<u32>>>,
    last_seen: Option<u32>,
    xconn: Option<X11Connection>,
    last_entries: Option<Vec<WsEntry>>,
    _property_watcher: Option<PropertyEventWatcher>,
    #[allow(dead_code, reason = "retained so the periodic worker lives until drop")]
    thread_: SleeperThread,
}

fn config_bool(config: &serde_json::Value, key: &str, default: bool) -> bool {
    config.get(key).and_then(|v| v.as_bool()).unwrap_or(default)
}

fn config_string(config: &serde_json::Value, key: &str) -> String {
    config
        .get(key)
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string()
}

fn trim_workspace_name(name: &str) -> String {
    match name.find(':') {
        Some(pos) => name[pos + 1..].to_string(),
        None => name.to_string(),
    }
}

fn convert_workspace_name_to_num(name: &str) -> i32 {
    let first = name.chars().next();
    if first.is_some_and(|c| c.is_ascii_digit()) {
        let digits: String = name.chars().take_while(|c| c.is_ascii_digit()).collect();
        if let Ok(num) = digits.parse::<i32>() {
            return num;
        }
    }
    -1
}

/// Convert a workspace name to a CSS class the same way
/// `hyprland/workspace.cpp` does: lowercase, collapse non-alphanumerics to
/// `-`, and prefix digit-leading names with `ws-`.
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

fn get_icon(
    format_icons: &serde_json::Value,
    raw_name: &str,
    escaped_name: &str,
    focused: bool,
    urgent: bool,
    persistent: bool,
) -> String {
    let Some(map) = format_icons.as_object() else {
        return escaped_name.to_string();
    };
    let get_string =
        |key: &str| -> Option<String> { map.get(key).and_then(|v| v.as_str()).map(str::to_string) };
    let trimmed = trim_workspace_name(raw_name);

    // `high-priority-named`: list of workspace names checked first.
    if let Some(items) = map.get("high-priority-named").and_then(|v| v.as_array()) {
        for item in items {
            let Some(member) = item.as_str() else {
                continue;
            };
            if member == raw_name {
                if let Some(icon) = get_string(raw_name) {
                    return icon;
                }
                return escaped_name.to_string();
            }
            if trim_workspace_name(member) == trimmed {
                if let Some(icon) = get_string(&trimmed) {
                    return icon;
                }
                return escaped_name.to_string();
            }
        }
    }
    if urgent {
        if let Some(icon) = get_string(&format!("urgent:{raw_name}")) {
            return icon;
        }
        if let Some(icon) = get_string("urgent") {
            return icon;
        }
    }
    if focused {
        if let Some(icon) = get_string(&format!("active:{raw_name}")) {
            return icon;
        }
        if let Some(icon) = get_string("active") {
            return icon;
        }
    }
    if let Some(icon) = get_string(raw_name) {
        return icon;
    }
    if persistent {
        if let Some(icon) = get_string("persistent") {
            return icon;
        }
    }
    if let Some(icon) = get_string(&trimmed) {
        return icon;
    }
    if focused {
        if let Some(icon) = get_string("visible") {
            return icon;
        }
    }
    if let Some(icon) = get_string("default") {
        return icon;
    }
    escaped_name.to_string()
}

fn select_tooltip(
    tooltips: &HashMap<String, String>,
    raw_name: &str,
    focused: bool,
    urgent: bool,
    persistent: bool,
    empty: bool,
) -> Option<String> {
    if tooltips.is_empty() {
        return None;
    }
    let get = |key: &str| tooltips.get(key).cloned();
    let trimmed = trim_workspace_name(raw_name);
    if urgent {
        if let Some(value) = get(&format!("urgent:{raw_name}")) {
            return Some(value);
        }
        if let Some(value) = get("urgent") {
            return Some(value);
        }
    }
    if focused {
        if let Some(value) = get(&format!("active:{raw_name}")) {
            return Some(value);
        }
        if let Some(value) = get("active") {
            return Some(value);
        }
    }
    if let Some(value) = get(raw_name) {
        return Some(value);
    }
    if let Some(value) = get(&trimmed) {
        return Some(value);
    }
    if empty {
        if let Some(value) = get("empty") {
            return Some(value);
        }
    }
    if persistent {
        if let Some(value) = get("persistent") {
            return Some(value);
        }
    }
    if focused {
        if let Some(value) = get("visible") {
            return Some(value);
        }
    }
    tooltips
        .get("default")
        .or_else(|| tooltips.get(""))
        .cloned()
}

impl Workspaces {
    pub fn new(
        id: &str,
        config: &serde_json::Value,
        vertical: bool,
        output_name: &str,
        module_ref: &str,
    ) -> Self {
        let disable_scroll = config_bool(config, "disable-scroll", false);
        // `disable-scroll` governs the module-local controller only when
        // `enable-bar-scroll` is not used; bar-wide scrolling is wired by Bar.
        let base = AModuleBase::new(config, "workspaces", id, false, !disable_scroll);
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

        let module_ref = module_ref.to_string();
        let is_tags = module_ref.ends_with("/tags");

        let mut custom_sort = HashMap::new();
        if let Some(items) = config.get("custom-sort").and_then(|v| v.as_array()) {
            let mut priority = 0u16;
            for item in items {
                let Some(name) = item.as_str() else {
                    continue;
                };
                custom_sort.insert(name.to_string(), priority);
                let trimmed = trim_workspace_name(name);
                if trimmed != name {
                    custom_sort.insert(trimmed, priority);
                }
                priority = priority.saturating_add(1);
            }
        }

        let mut ignore_workspaces = Vec::new();
        if let Some(items) = config.get("ignore-workspaces").and_then(|v| v.as_array()) {
            for item in items {
                let Some(rule) = item.as_str() else {
                    continue;
                };
                match Regex::new(&format!("(?i)^(?:{rule})$")) {
                    Ok(re) => ignore_workspaces.push(re),
                    Err(e) => log::error!("Invalid rule {rule}: {e}"),
                }
            }
        }

        let mut persistent_workspaces = Vec::new();
        if let Some(map) = config
            .get("persistent-workspaces")
            .and_then(|v| v.as_object())
        {
            for (name, targets) in map {
                let target = if let Some(items) = targets.as_array() {
                    if items.is_empty() {
                        None
                    } else if items
                        .iter()
                        .any(|v| v.as_str().is_some_and(|o| o == output_name))
                    {
                        Some(output_name.to_string())
                    } else {
                        continue;
                    }
                } else {
                    None
                };
                persistent_workspaces.push((name.clone(), target));
            }
        }

        let mut sort_mode = match config
            .get("sort-by")
            .and_then(|v| v.as_str())
            .unwrap_or("default")
        {
            "name" => SortMode::Name,
            "number" => SortMode::Number,
            "id" => SortMode::Id,
            // Special workspaces do not exist on X11; the closest behaviour
            // is the default numeric desktop order.
            "special-centered" => SortMode::Default,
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
            } else if config_bool(config, "sort-by-coordinates", false) {
                sort_mode = SortMode::Coordinates;
            }
        }

        let num_tags = if is_tags {
            Some(
                config
                    .get("num-tags")
                    .and_then(|v| v.as_u64())
                    .map(|n| (n as usize).min(32))
                    .unwrap_or(9),
            )
        } else {
            config
                .get("num-tags")
                .and_then(|v| v.as_u64())
                .map(|n| (n as usize).min(32))
        };

        let tag_labels = config
            .get("tag-labels")
            .and_then(|v| v.as_array())
            .map(|items| {
                items
                    .iter()
                    .map(|v| v.as_str().map(str::to_string).unwrap_or_default())
                    .collect()
            })
            .unwrap_or_default();

        let mut tag_filter = None;
        if let Some(value) = config.get("tag-filter") {
            let source = if let Some(items) = value.as_array() {
                Some(items)
            } else if let Some(map) = value.as_object() {
                map.get(output_name).and_then(|v| v.as_array())
            } else {
                None
            };
            if let Some(items) = source {
                let mut set = HashSet::new();
                for item in items {
                    if let Some(tag) = item.as_u64() {
                        set.insert(tag);
                    }
                }
                tag_filter = Some(set);
            }
        }

        let mut tooltips = HashMap::new();
        if let Some(map) = config.get("tooltips").and_then(|v| v.as_object()) {
            for (name, value) in map {
                if let Some(format) = value.as_str() {
                    tooltips.insert(name.clone(), format.to_string());
                }
            }
            tooltips
                .entry("default".to_string())
                .or_insert_with(|| "{name}".to_string());
            tooltips.entry(String::new()).or_default();
        }

        let window_rewrite = if config.get("window-rewrite").is_some_and(|v| v.is_object()) {
            let default_repr = config
                .get("window-rewrite-default")
                .and_then(|v| v.as_str())
                .unwrap_or("?");
            Some(RegexCollection::new(
                config
                    .get("window-rewrite")
                    .unwrap_or(&serde_json::Value::Null),
                default_repr,
                window_rewrite_priority,
                true,
            ))
        } else {
            None
        };

        let set_tags = config
            .get("set-tags")
            .and_then(|v| v.as_array())
            .map(|items| items.iter().filter_map(|v| v.as_u64()).collect())
            .unwrap_or_default();
        let toggle_tags = config
            .get("toggle-tags")
            .and_then(|v| v.as_array())
            .map(|items| items.iter().filter_map(|v| v.as_u64()).collect())
            .unwrap_or_default();

        let workspace_taskbar_enabled = config
            .get("workspace-taskbar")
            .and_then(|v| v.get("enable"))
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        if workspace_taskbar_enabled {
            log::warn!(
                "workspaces: workspace-taskbar.enable uses embedded window widgets and is not implemented; falling back to text window rewrites"
            );
        }

        let dp = base.dp.clone();
        let event_dp = dp.clone();
        let property_watcher = PropertyEventWatcher::start(move || event_dp.emit());
        // Property events drive immediate updates; keep a slow fallback poll
        // when the watcher is active (and the original cadence otherwise).
        let poll_interval = if property_watcher.is_some() {
            Duration::from_secs(5)
        } else {
            Duration::from_millis(500)
        };
        let mut thread_ = SleeperThread::new();
        let handle = thread_.handle();
        thread_.set(move || {
            dp.emit();
            handle.sleep_for(poll_interval);
        });

        Self {
            base,
            box_,
            buttons: HashMap::new(),
            order: Vec::new(),
            output_name: output_name.to_string(),
            is_tags,
            sort_mode,
            custom_sort,
            format_icons: config
                .get("format-icons")
                .cloned()
                .unwrap_or(serde_json::Value::Null),
            tooltips,
            ignore_workspaces,
            persistent_workspaces,
            current_only: config_bool(config, "current-only", false)
                || config_bool(config, "active-only", false),
            hide_empty: config_bool(config, "hide-empty", false),
            num_tags,
            tag_labels,
            hide_vacant: config_bool(config, "hide-vacant", false),
            tag_filter,
            display_condition: config_string(config, "display-condition"),
            format_window_separator: config
                .get("format-window-separator")
                .and_then(|v| v.as_str())
                .unwrap_or(" ")
                .to_string(),
            window_rewrite,
            window_rewrite_group_threshold: config
                .get("window-rewrite-group-threshold")
                .and_then(|v| v.as_i64())
                .unwrap_or(0)
                .max(0) as usize,
            window_rewrite_group_format: config
                .get("window-rewrite-group-format")
                .and_then(|v| v.as_str())
                .unwrap_or("{icon}×{count}")
                .to_string(),
            max_windows: config
                .get("max-windows")
                .and_then(|v| v.as_i64())
                .unwrap_or(0)
                .max(0) as usize,
            disable_markup: config_bool(config, "disable-markup", false),
            reverse_scroll: config_bool(config, "reverse-scroll", false),
            wraparound_disabled: config_bool(config, "disable-scroll-wraparound", false),
            disable_auto_back_and_forth: config_bool(config, "disable-auto-back-and-forth", false),
            enable_bar_scroll: config_bool(config, "enable-bar-scroll", false),
            module_scroll_enabled: !disable_scroll,
            ignore_hidden: config_bool(config, "ignore-hidden", true),
            no_switch_output: config_bool(config, "no-switch-output", false),
            warp_on_scroll: config_bool(config, "warp-on-scroll", true),
            overview_label: config_string(config, "overview-label"),
            workspace_taskbar_enabled,
            set_tags,
            toggle_tags,
            last_focused: Rc::new(Cell::new(None)),
            last_seen: None,
            xconn: None,
            last_entries: None,
            _property_watcher: property_watcher,
            thread_,
        }
    }

    pub fn bar_scroll_wanted(&self) -> bool {
        self.enable_bar_scroll
    }

    pub fn bar_scroll(&mut self, dx: f64, dy: f64, smooth: bool) -> bool {
        self.scroll(dx, dy, smooth)
    }

    fn desktop_snapshot(&mut self) -> (Vec<WsEntry>, u32, u32) {
        if self.xconn.is_none() {
            self.xconn = X11Connection::connect().ok();
        }
        let Some(x) = self.xconn.as_ref() else {
            return (Vec::new(), 0, 1);
        };
        let count = ewmh::desktop_count(x);
        let current = ewmh::current_desktop(x);
        let mut names = ewmh::desktop_names(x);
        names.truncate(count as usize);
        while names.len() < count as usize {
            names.push((names.len() + 1).to_string());
        }

        let mut window_counts = vec![0u32; count as usize];
        let mut urgent = vec![false; count as usize];
        let mut windows_by_desktop: Vec<Vec<WindowInfo>> = vec![Vec::new(); count as usize];
        let attention = x.atom("_NET_WM_STATE_DEMANDS_ATTENTION").ok();
        for window in ewmh::client_list(x) {
            if window == 0 || !ewmh::is_taskbar_window(x, window) {
                continue;
            }
            let Some(raw_desktop) = ewmh::window_desktop(x, window) else {
                continue;
            };
            // Sticky windows belong to every desktop; show them on the
            // current one so the workspace representation matches what the
            // user sees.
            let desktop = if raw_desktop == u32::MAX {
                current
            } else {
                raw_desktop
            };
            if desktop >= count {
                continue;
            }
            window_counts[desktop as usize] += 1;
            if let Some(atom) = attention {
                if ewmh::window_states(x, window).contains(&atom) {
                    urgent[desktop as usize] = true;
                }
            }
            let (instance, class) = ewmh::window_class_pair(x, window);
            let class = if class.is_empty() { instance } else { class };
            windows_by_desktop[desktop as usize].push(WindowInfo {
                class,
                title: ewmh::window_title(x, window),
            });
        }

        // Render `{windows}` for every desktop while `self.window_rewrite`
        // is mutably borrowed (the regex collection caches results).
        let mut windows_strings = Vec::with_capacity(count as usize);
        for infos in &windows_by_desktop {
            windows_strings.push(self.render_windows(infos));
        }

        let mut entries = Vec::new();
        let tag_count = self.num_tags.unwrap_or(count as usize);
        for index in 0..tag_count {
            let in_range = index < names.len();
            let name = if self.is_tags {
                self.tag_labels
                    .get(index)
                    .filter(|label| !label.is_empty())
                    .cloned()
                    .unwrap_or_else(|| {
                        if in_range {
                            names[index].clone()
                        } else {
                            (index + 1).to_string()
                        }
                    })
            } else if in_range {
                names[index].clone()
            } else {
                continue;
            };

            if self
                .ignore_workspaces
                .iter()
                .any(|rule| rule.is_match(&name))
            {
                continue;
            }
            if let Some(filter) = &self.tag_filter {
                if !filter.contains(&((index + 1) as u64)) {
                    continue;
                }
            }

            let empty = !in_range || window_counts[index] == 0;
            let focused = index as u32 == current;
            if self.hide_vacant && !focused && empty {
                continue;
            }
            if self.display_condition == "only-populated" && empty && !focused {
                continue;
            }
            let named = if self.is_tags {
                true
            } else {
                name != (index + 1).to_string()
            };
            if self.display_condition == "keep-named" && !named && empty && !focused {
                continue;
            }
            if self.current_only && !focused {
                continue;
            }
            if self.hide_empty && empty && !focused && !self.is_tags {
                continue;
            }

            entries.push(WsEntry {
                name,
                num: (index + 1) as i32,
                desktop_index: if in_range { Some(index as u32) } else { None },
                persistent: false,
                focused,
                urgent: in_range && urgent[index],
                empty,
                windows: windows_strings.get(index).cloned().unwrap_or_default(),
            });
        }

        // Persistent workspaces not currently provided by the window manager.
        if !self.is_tags {
            let existing: HashSet<String> = entries.iter().map(|e| e.name.clone()).collect();
            for (name, _target) in &self.persistent_workspaces {
                if existing.contains(name) {
                    continue;
                }
                let num = convert_workspace_name_to_num(name);
                let desktop_index = if num > 0 && (num as u32) <= count {
                    Some((num - 1) as u32)
                } else {
                    None
                };
                entries.push(WsEntry {
                    name: name.clone(),
                    num: if num >= 0 { num } else { -1 },
                    desktop_index,
                    persistent: true,
                    focused: false,
                    urgent: false,
                    empty: true,
                    windows: String::new(),
                });
            }
        }

        (entries, current, count)
    }

    fn render_windows(&mut self, infos: &[WindowInfo]) -> String {
        let Some(rules) = self.window_rewrite.as_mut() else {
            return String::new();
        };
        let mut reprs = Vec::new();
        for info in infos {
            if self.max_windows > 0 && reprs.len() >= self.max_windows {
                break;
            }
            let class = glib::markup_escape_text(&to_single_line(&info.class)).to_string();
            let title = glib::markup_escape_text(&to_single_line(&info.title)).to_string();
            let key = format!("class<{class}> title<{title}>");
            let mut matched = false;
            let repr = rules.get(&key, &mut matched);
            let mut args = ArgStore::new();
            args.add("class", class);
            args.add("title", title.clone());
            args.add("name", title);
            reprs.push(format_args(&repr, &args));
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
            reprs = groups
                .into_iter()
                .filter_map(|(icon, count)| {
                    if count >= self.window_rewrite_group_threshold {
                        let mut args = ArgStore::new();
                        args.add("icon", icon);
                        args.add("count", count);
                        Some(format_args(&self.window_rewrite_group_format, &args))
                    } else {
                        Some(icon)
                    }
                })
                .collect();
        }

        reprs.join(&self.format_window_separator)
    }

    fn sort_entries(&self, entries: &mut [WsEntry]) {
        if !self.custom_sort.is_empty() {
            entries.sort_by(|a, b| {
                let pa = self
                    .custom_sort
                    .get(&a.name)
                    .or_else(|| self.custom_sort.get(&trim_workspace_name(&a.name)));
                let pb = self
                    .custom_sort
                    .get(&b.name)
                    .or_else(|| self.custom_sort.get(&trim_workspace_name(&b.name)));
                match (pa, pb) {
                    (Some(pa), Some(pb)) if pa != pb => pa.cmp(pb),
                    (Some(_), None) => std::cmp::Ordering::Less,
                    (None, Some(_)) => std::cmp::Ordering::Greater,
                    _ => a.num.cmp(&b.num).then_with(|| a.name.cmp(&b.name)),
                }
            });
            return;
        }
        match self.sort_mode {
            SortMode::Name => entries.sort_by(|a, b| {
                if let (Ok(na), Ok(nb)) = (a.name.parse::<i64>(), b.name.parse::<i64>()) {
                    na.cmp(&nb).then_with(|| a.name.cmp(&b.name))
                } else {
                    a.name.cmp(&b.name)
                }
            }),
            SortMode::Number => entries.sort_by(|a, b| {
                let na = convert_workspace_name_to_num(&a.name);
                let nb = convert_workspace_name_to_num(&b.name);
                na.cmp(&nb).then_with(|| a.name.cmp(&b.name))
            }),
            SortMode::Id | SortMode::Coordinates => entries.sort_by_key(|e| {
                (
                    e.desktop_index.unwrap_or(u32::MAX),
                    convert_workspace_name_to_num(&e.name),
                )
            }),
            SortMode::Default => entries.sort_by_key(|e| e.num),
        }
    }

    fn update_button(
        ws: &mut WsButton,
        entry: &WsEntry,
        format_icons: &serde_json::Value,
        tooltips: &HashMap<String, String>,
        disable_markup: bool,
        config: &serde_json::Value,
        output_name: &str,
        is_tags: bool,
    ) {
        let raw_name = &entry.name;
        let escaped_name = if disable_markup {
            raw_name.clone()
        } else {
            glib::markup_escape_text(raw_name).to_string()
        };
        let trimmed = trim_workspace_name(&escaped_name);

        let icon = get_icon(
            format_icons,
            raw_name,
            &escaped_name,
            entry.focused,
            entry.urgent,
            entry.persistent,
        );

        let format = if entry.num < 0 {
            config
                .get("format-for-negative-index")
                .and_then(|v| v.as_str())
                .or_else(|| config.get("format").and_then(|v| v.as_str()))
                .unwrap_or("{value}")
                .to_string()
        } else {
            config
                .get("format")
                .and_then(|v| v.as_str())
                .unwrap_or("{value}")
                .to_string()
        };

        let mut args = ArgStore::new();
        args.add("index", entry.num);
        args.add("id", entry.num);
        args.add("name", trimmed);
        args.add("value", escaped_name.clone());
        args.add("output", output_name.to_string());
        args.add("monitor", output_name.to_string());
        args.add("icon", icon);
        args.add("windows", entry.windows.clone());
        let text = format_args(&format, &args);
        if disable_markup {
            ws.label.set_label(&text);
        } else {
            ws.label.set_markup(&text);
        }

        set_class(&ws.button, "focused", entry.focused);
        set_class(&ws.button, "active", entry.focused);
        set_class(&ws.button, "visible", entry.focused);
        set_class(&ws.button, "urgent", entry.urgent);
        set_class(&ws.button, "persistent", entry.persistent);
        set_class(&ws.button, "empty", entry.empty);
        set_class(&ws.button, "current_output", entry.desktop_index.is_some());
        if is_tags {
            set_class(&ws.button, "occupied", !entry.empty);
            set_class(&ws.button, "output", entry.desktop_index.is_some());
            set_class(&ws.button, &format!("tag-{}", entry.num), true);
        }
        let name_class = sanitize_css_class(raw_name);
        if !name_class.is_empty() {
            ws.button.add_css_class(&name_class);
        }

        // `output-classes`: map the bar output name to a CSS class.
        if let Some(class) = config
            .get("output-classes")
            .and_then(|v| v.as_object())
            .and_then(|map| map.get(output_name))
            .and_then(|v| v.as_str())
        {
            ws.button.add_css_class(class);
        }

        // `tooltips`: select by state/name like `selectString`.
        let tooltip_format = select_tooltip(
            tooltips,
            raw_name,
            entry.focused,
            entry.urgent,
            entry.persistent,
            entry.empty,
        );
        if let Some(tooltip_format) = tooltip_format {
            if tooltip_format.is_empty() {
                ws.button.set_has_tooltip(false);
            } else {
                let tooltip = format_args(&tooltip_format, &args);
                ws.button.set_tooltip_markup(Some(&tooltip));
            }
        }
    }

    fn switch_relative(&mut self, delta: i32) -> bool {
        let Ok(x) = X11Connection::connect() else {
            return false;
        };
        let count = ewmh::desktop_count(&x) as i32;
        if count <= 1 {
            return false;
        }
        let current = ewmh::current_desktop(&x) as i32;
        let mut next = current + delta;
        if self.wraparound_disabled {
            next = next.clamp(0, count - 1);
        } else {
            next = next.rem_euclid(count);
        }
        if next != current {
            self.last_focused.set(Some(current as u32));
            ewmh::switch_desktop(&x, next as u32);
            return true;
        }
        false
    }

    fn scroll(&mut self, dx: f64, dy: f64, smooth: bool) -> bool {
        let mut dir = match self.base.get_scroll_dir(dx, dy, smooth) {
            ScrollDir::Up | ScrollDir::Left => -1,
            ScrollDir::Down | ScrollDir::Right => 1,
            ScrollDir::None => return true,
        };
        if self.reverse_scroll {
            dir = -dir;
        }
        self.switch_relative(dir);
        true
    }

    pub fn update_inner(&mut self) {
        let (mut entries, current, _count) = self.desktop_snapshot();
        if self.last_seen != Some(current) {
            if let Some(previous) = self.last_seen {
                self.last_focused.set(Some(previous));
            }
            self.last_seen = Some(current);
        }
        self.sort_entries(&mut entries);

        // Polling twice a second should not rewrite 20 labels/classes and
        // re-run formatting when the workspace snapshot is unchanged.
        if self.last_entries.as_ref() == Some(&entries) {
            self.base.update();
            return;
        }
        self.last_entries = Some(entries.clone());

        let order: Vec<String> = entries.iter().map(|e| e.name.clone()).collect();
        let id_set: HashSet<String> = order.iter().cloned().collect();
        let stale: Vec<String> = self
            .buttons
            .keys()
            .filter(|name| !id_set.contains(*name))
            .cloned()
            .collect();
        for name in stale {
            if let Some(ws) = self.buttons.remove(&name) {
                ws.button.destroy();
            }
        }

        let config = self.base.config.clone();
        let format_icons = self.format_icons.clone();
        let tooltips = self.tooltips.clone();
        let disable_markup = self.disable_markup;
        let is_tags = self.is_tags;
        let output_name = self.output_name.clone();
        let disable_click = config_bool(&config, "disable-click", false);
        let disable_auto = self.disable_auto_back_and_forth;
        let last_focused = Rc::clone(&self.last_focused);

        for entry in &entries {
            if !self.buttons.contains_key(&entry.name) {
                let button = crate::ui::Button::new();
                button.set_has_frame(false);
                button.add_css_class("flat");
                let widget_name = if is_tags {
                    format!("river-tag-{}", entry.num)
                } else {
                    format!("sway-workspace-{}", entry.name)
                };
                button.set_widget_name(&widget_name);
                button.add_css_class(&format!("workspace-index-{}", entry.num));
                let label = crate::ui::Label::new(None);
                button.set_child(Some(&label));
                if let Some(desktop_index) = entry.desktop_index {
                    let last_focused = Rc::clone(&last_focused);
                    button.on_press(move |_widget, _button, _n_press, _x, _y| {
                        if disable_click {
                            return false;
                        }
                        if let Ok(x) = X11Connection::connect() {
                            let current = ewmh::current_desktop(&x);
                            let target = if desktop_index == current && !disable_auto {
                                last_focused
                                    .get()
                                    .filter(|previous| *previous != current)
                                    .unwrap_or(desktop_index)
                            } else {
                                desktop_index
                            };
                            if target != current {
                                last_focused.set(Some(current));
                                ewmh::switch_desktop(&x, target);
                            }
                        }
                        // Let the press bubble to the module event box so a
                        // configured `on-click` command still runs, matching
                        // GTK signal propagation from the child GtkButton.
                        false
                    });
                }
                self.box_.append(&button);
                self.buttons
                    .insert(entry.name.clone(), WsButton { button, label });
            }
        }

        if self.order != order {
            for (index, name) in order.iter().enumerate() {
                if let Some(ws) = self.buttons.get(name) {
                    let button = ws.button.clone();
                    if index == 0 {
                        self.box_
                            .reorder_child_after(&button, None::<&crate::ui::Widget>);
                    } else if let Some(prev) = self.buttons.get(&order[index - 1]) {
                        self.box_.reorder_child_after(&button, Some(&prev.button));
                    }
                }
            }
            self.order = order;
        }

        for entry in &entries {
            if let Some(ws) = self.buttons.get_mut(&entry.name) {
                Self::update_button(
                    ws,
                    entry,
                    &format_icons,
                    &tooltips,
                    disable_markup,
                    &config,
                    &output_name,
                    is_tags,
                );
            }
        }

        self.base.update();
    }
}

fn set_class(widget: &crate::ui::Widget, class: &str, enabled: bool) {
    if enabled {
        widget.add_css_class(class);
    } else {
        widget.remove_css_class(class);
    }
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
        // Hyprland/Niri workspaces run configured `on-scroll-*` commands and
        // delegate to the base handler instead of cycling desktops; prefer
        // those commands whenever present.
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
                .map(|value| value.is_string())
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
