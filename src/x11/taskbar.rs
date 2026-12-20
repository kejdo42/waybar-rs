// x11/taskbar.rs — X11 replacement for `wlr/taskbar`.
//
// Mirrors `modules/wlr/taskbar.cpp` on top of EWMH `_NET_CLIENT_LIST`: one
// button per normal client window, format around `{icon}`, desktop-entry
// icon lookup, rewrite rules, tooltips, CSS state classes and EWMH click
// actions instead of wlr foreign-toplevel.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use crate::ui::prelude::*;

use crate::a_module::{AModuleBase, IModule, ModuleEvent, MODULE_CLASS};
use crate::util::format::{format as format_args, ArgStore};
use crate::util::icon_loader::IconLoader;
use crate::util::rewrite_string::rewrite_string;
use crate::util::sleeper_thread::SleeperThread;
use crate::util::string::to_single_line;
use crate::x11::connection::{PropertyEventWatcher, X11Connection};
use crate::x11::ewmh;

struct TaskActionConfig {
    on_click: String,
    on_click_middle: String,
    on_click_right: String,
}

#[derive(Clone, PartialEq, Eq)]
struct TaskInfo {
    window: u32,
    title: String,
    app_id: String,
    class_names: Vec<String>,
    active: bool,
    minimized: bool,
    maximized: bool,
    fullscreen: bool,
}

struct TaskWidget {
    button: crate::ui::Button,
    text_before: crate::ui::Label,
    icon: crate::ui::Image,
    text_after: crate::ui::Label,
    lookup_key: String,
    app_info: Option<gio::DesktopAppInfo>,
    display_name: String,
    icon_key: String,
}

struct TaskStyle {
    format_before: String,
    format_after: String,
    format_tooltip: String,
    markup: bool,
    with_icon: bool,
    icon_size: i32,
    rewrite: serde_json::Value,
}

pub struct Taskbar {
    pub base: AModuleBase,
    box_: crate::ui::Box,
    tasks: HashMap<u32, TaskWidget>,
    order: Vec<u32>,
    style: TaskStyle,
    actions: TaskActionConfig,
    ignore_list: HashSet<String>,
    squash_list: HashSet<String>,
    app_id_map: HashMap<String, String>,
    active_first: bool,
    active_only: bool,
    sort_by_app_id: bool,
    bar_css_states: bool,
    vertical: bool,
    icon_loader: IconLoader,
    last_tasks: Option<Vec<TaskInfo>>,
    xconn: Option<X11Connection>,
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

fn state_string(info: &TaskInfo, shortened: bool) -> String {
    let mut parts = Vec::new();
    if info.minimized {
        parts.push(if shortened { "m" } else { "minimized" });
    }
    if info.maximized {
        parts.push(if shortened { "M" } else { "maximized" });
    }
    if info.active {
        parts.push(if shortened { "A" } else { "active" });
    }
    if info.fullscreen {
        parts.push(if shortened { "F" } else { "fullscreen" });
    }
    if shortened {
        parts.concat()
    } else {
        parts.join(" ")
    }
}

fn set_label_text(label: &crate::ui::Label, text: &str, markup: bool) {
    if markup {
        label.set_markup(text);
    } else {
        label.set_label(text);
    }
    label.set_visible(!text.is_empty());
}

fn is_builtin_action(action: &str) -> bool {
    matches!(
        action,
        "activate" | "minimize" | "minimize-raise" | "maximize" | "fullscreen" | "close"
    )
}

/// Runs a built-in task action. Returns true when the action was consumed;
/// unknown values fall through to the module event box as shell commands.
fn run_action(window: u32, action: &str) -> bool {
    if !is_builtin_action(action) {
        return false;
    }
    let Ok(x) = X11Connection::connect() else {
        return true;
    };
    run_action_on(&x, window, action);
    true
}

fn run_action_on(x: &X11Connection, window: u32, action: &str) {
    let active = ewmh::active_window(x) == window;
    let minimized = ewmh::minimized(x, window);
    match action {
        "activate" => {
            let desktop = ewmh::window_desktop(x, window).filter(|d| *d != u32::MAX);
            if let Some(desktop) = desktop {
                if desktop != ewmh::current_desktop(x) {
                    ewmh::switch_desktop(x, desktop);
                }
            }
            ewmh::activate_window(x, window, desktop.unwrap_or(0));
        }
        "minimize" => {
            if minimized {
                ewmh::activate_window(x, window, 0);
            } else {
                ewmh::minimize_window(x, window);
            }
        }
        "minimize-raise" => {
            if minimized {
                ewmh::activate_window(x, window, 0);
            } else if active {
                ewmh::minimize_window(x, window);
            } else {
                ewmh::activate_window(x, window, 0);
            }
        }
        "maximize" => ewmh::toggle_maximized(x, window),
        "fullscreen" => ewmh::toggle_fullscreen(x, window),
        "close" => ewmh::close_window(x, window),
        _ => {}
    }
}

impl Taskbar {
    pub fn new(id: &str, config: &serde_json::Value, vertical: bool) -> Self {
        let mut base = AModuleBase::new(config, "taskbar", id, false, false);
        // Upstream `Taskbar` registers its built-in action names so the module
        // event box treats them as module actions rather than shell commands.
        for event in ["on-click", "on-click-middle", "on-click-right"] {
            if let Some(action) = config.get(event).and_then(|v| v.as_str()) {
                if is_builtin_action(action) {
                    base.event_action_map
                        .insert(event.to_string(), action.to_string());
                }
            }
        }
        let orientation = if vertical {
            crate::ui::Orientation::Vertical
        } else {
            crate::ui::Orientation::Horizontal
        };
        let box_ = crate::ui::Box::new(orientation, 0);
        box_.set_widget_name("taskbar");
        box_.add_css_class(MODULE_CLASS);
        if !id.is_empty() {
            box_.add_css_class(id);
        }
        box_.add_css_class("empty");
        base.event_box.append(&box_);

        let homogeneous = config_bool(config, "homogeneous", false);
        if homogeneous {
            box_.set_homogeneous(true);
            box_.set_hexpand(true);
        }

        // Icon themes: array or single string.
        let mut icon_loader = IconLoader::new();
        match config.get("icon-theme") {
            Some(serde_json::Value::Array(items)) => {
                for item in items {
                    if let Some(theme) = item.as_str() {
                        icon_loader.add_custom_icon_theme(theme);
                    }
                }
            }
            Some(serde_json::Value::String(theme)) => {
                icon_loader.add_custom_icon_theme(theme);
            }
            _ => {}
        }

        let mut with_icon = false;
        let mut format_before = String::new();
        let mut format_after = String::new();
        match config.get("format").and_then(|v| v.as_str()) {
            Some(format) => {
                let parts = crate::util::string::split(format, "{icon}", 1);
                format_before = parts.first().cloned().unwrap_or_default();
                if parts.len() > 1 {
                    with_icon = true;
                    format_after = parts.get(1).cloned().unwrap_or_default();
                }
            }
            None => {
                with_icon = true;
            }
        }

        let tooltip_enabled = config_bool(config, "tooltip", true);
        let format_tooltip = if tooltip_enabled {
            config
                .get("tooltip-format")
                .and_then(|v| v.as_str())
                .unwrap_or("{title}")
                .to_string()
        } else {
            String::new()
        };

        let style = TaskStyle {
            format_before,
            format_after,
            format_tooltip,
            markup: config_bool(config, "markup", false),
            with_icon,
            icon_size: config
                .get("icon-size")
                .and_then(|v| v.as_i64())
                .unwrap_or(16) as i32,
            rewrite: config
                .get("rewrite")
                .cloned()
                .unwrap_or(serde_json::Value::Null),
        };

        let actions = TaskActionConfig {
            on_click: config_string(config, "on-click"),
            on_click_middle: config_string(config, "on-click-middle"),
            on_click_right: config_string(config, "on-click-right"),
        };

        let string_set = |key: &str| -> HashSet<String> {
            config
                .get(key)
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default()
        };
        let ignore_list = string_set("ignore-list");
        let squash_list = string_set("squash-list");

        let mut app_id_map = HashMap::new();
        if let Some(map) = config.get("app_ids-mapping").and_then(|v| v.as_object()) {
            for (from, to) in map {
                if let Some(to) = to.as_str() {
                    app_id_map.insert(from.clone(), to.to_string());
                }
            }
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
            tasks: HashMap::new(),
            order: Vec::new(),
            style,
            actions,
            ignore_list,
            squash_list,
            app_id_map,
            active_first: config_bool(config, "active-first", false),
            active_only: config_bool(config, "active-only", false),
            sort_by_app_id: config_bool(config, "sort-by-app-id", false),
            bar_css_states: config_bool(config, "bar-css-states", false),
            vertical,
            icon_loader,
            last_tasks: None,
            xconn: None,
            _property_watcher: property_watcher,
            thread_,
        }
    }

    fn snapshot(&mut self) -> Vec<TaskInfo> {
        if self.xconn.is_none() {
            self.xconn = X11Connection::connect().ok();
        }
        let Some(x) = self.xconn.as_ref() else {
            return Vec::new();
        };
        let active = ewmh::active_window(x);
        let own_pid = std::process::id();
        let mut result = Vec::new();
        for window in ewmh::client_list(x) {
            if window == 0 {
                continue;
            }
            if ewmh::window_pid(x, window) == Some(own_pid) {
                continue;
            }
            if !ewmh::is_taskbar_window(x, window) {
                continue;
            }
            let (instance, class) = ewmh::window_class_pair(x, window);
            let mut app_id = if instance.is_empty() {
                class.clone()
            } else {
                instance.clone()
            };
            if let Some(mapped) = self.app_id_map.get(&app_id) {
                app_id = mapped.clone();
            }
            let title = ewmh::window_title(x, window);
            if self.ignore_list.contains(&app_id) || self.ignore_list.contains(&title) {
                continue;
            }
            let states = ewmh::window_states(x, window);
            let has_state =
                |name: &str| x.atom(name).ok().is_some_and(|atom| states.contains(&atom));
            let minimized = has_state("_NET_WM_STATE_HIDDEN");
            let maximized = has_state("_NET_WM_STATE_MAXIMIZED_VERT")
                || has_state("_NET_WM_STATE_MAXIMIZED_HORZ");
            let fullscreen = has_state("_NET_WM_STATE_FULLSCREEN");
            let mut class_names = Vec::new();
            if !instance.is_empty() {
                class_names.push(instance);
            }
            if !class.is_empty() {
                class_names.push(class);
            }
            result.push(TaskInfo {
                window,
                title,
                app_id,
                class_names,
                active: window == active,
                minimized,
                maximized,
                fullscreen,
            });
        }
        result
    }

    fn create_widget(&self, window: u32) -> TaskWidget {
        let button = crate::ui::Button::new();
        button.set_has_frame(false);
        button.add_css_class("flat");

        let content = crate::ui::Box::new(
            if self.vertical {
                crate::ui::Orientation::Vertical
            } else {
                crate::ui::Orientation::Horizontal
            },
            0,
        );

        let expand = config_bool(&self.base.config, "expand", false) && !self.vertical;
        let truncate = config_bool(&self.base.config, "truncate", false);

        let text_before = crate::ui::Label::new(None);
        let icon = crate::ui::Image::new();
        let text_after = crate::ui::Label::new(None);
        icon.set_pixel_size(self.style.icon_size);
        icon.set_visible(false);

        if expand {
            button.set_hexpand(true);
            content.set_hexpand(true);
            for label in [&text_before, &text_after] {
                label.set_ellipsize(crate::ui::pango::EllipsizeMode::End);
                label.set_single_line_mode(true);
                label.set_width_chars(1);
                label.set_xalign(0.0);
                label.set_hexpand(true);
            }
        }
        if truncate {
            for label in [&text_before, &text_after] {
                label.set_single_line_mode(true);
                label.set_ellipsize(crate::ui::pango::EllipsizeMode::End);
                label.set_wrap(false);
            }
        }
        if let Some(justify) = self.base.config.get("justify").and_then(|v| v.as_str()) {
            match justify {
                "left" => content.set_halign(crate::ui::Align::Start),
                "right" => content.set_halign(crate::ui::Align::End),
                "center" => content.set_halign(crate::ui::Align::Center),
                _ => {}
            }
        }

        content.append(&text_before);
        content.append(&icon);
        content.append(&text_after);
        button.set_child(Some(&content));

        // Per-task click handling, like `Task::handle_clicked`.
        let on_click = self.actions.on_click.clone();
        let on_click_middle = self.actions.on_click_middle.clone();
        let on_click_right = self.actions.on_click_right.clone();
        button.on_press(move |_widget, button_num, _n_press, _x, _y| {
            let action = match button_num {
                1 => on_click.as_str(),
                2 => on_click_middle.as_str(),
                3 => on_click_right.as_str(),
                _ => "",
            };
            run_action(window, action)
        });

        TaskWidget {
            button,
            text_before,
            icon,
            text_after,
            lookup_key: String::new(),
            app_info: None,
            display_name: String::new(),
            icon_key: String::new(),
        }
    }

    fn update_widget(
        style: &TaskStyle,
        icon_loader: &IconLoader,
        task: &mut TaskWidget,
        info: &TaskInfo,
    ) {
        let lookup_key = format!("{}\u{1f}{}", info.app_id, info.class_names.join("\u{1f}"));
        if task.lookup_key != lookup_key {
            let mut app_info = IconLoader::get_app_info_from_app_id_list(&info.app_id);
            if app_info.is_none() {
                for class_name in &info.class_names {
                    if let Some(found) = IconLoader::get_app_info_from_app_id_list(class_name) {
                        app_info = Some(found);
                        break;
                    }
                    let lower = class_name.to_lowercase();
                    if lower != *class_name {
                        if let Some(found) = IconLoader::get_app_info_from_app_id_list(&lower) {
                            app_info = Some(found);
                            break;
                        }
                    }
                }
            }
            if app_info.is_none() && !info.title.is_empty() {
                app_info = IconLoader::get_app_info_from_app_id_list(&info.title);
            }
            task.display_name = match app_info.as_ref() {
                Some(app) => app.display_name().to_string(),
                None => {
                    if info.title.is_empty() {
                        info.app_id.clone()
                    } else {
                        info.title.clone()
                    }
                }
            };
            task.app_info = app_info;
            task.lookup_key = lookup_key.clone();
            task.icon_key.clear();
        }

        if style.with_icon && task.icon_key != lookup_key {
            let mut loaded = false;
            if let Some(app_info) = task.app_info.as_ref() {
                loaded = icon_loader.image_load_icon(&task.icon, Some(app_info), style.icon_size);
            }
            if !loaded {
                let mut candidates = vec![info.app_id.clone()];
                for class_name in &info.class_names {
                    candidates.push(class_name.clone());
                    candidates.push(class_name.to_lowercase());
                }
                candidates.push("application-x-executable".to_string());
                candidates.push("image-missing".to_string());
                for candidate in candidates {
                    if icon_loader.image_load_icon_by_name(&task.icon, &candidate, style.icon_size)
                    {
                        loaded = true;
                        break;
                    }
                }
            }
            task.icon.set_visible(loaded);
            task.icon_key = lookup_key;
        } else if !style.with_icon {
            task.icon.set_visible(false);
        }

        let title = to_single_line(&info.title).into_owned();
        let name = to_single_line(&task.display_name).into_owned();
        let app_id = to_single_line(&info.app_id).into_owned();
        let state = state_string(info, false);
        let short_state = state_string(info, true);

        let (title_arg, name_arg, app_id_arg) = if style.markup {
            (
                glib::markup_escape_text(&title).to_string(),
                glib::markup_escape_text(&name).to_string(),
                glib::markup_escape_text(&app_id).to_string(),
            )
        } else {
            (title, name, app_id)
        };

        let mut args = ArgStore::new();
        args.add("title", title_arg);
        args.add("name", name_arg);
        args.add("app_id", app_id_arg);
        args.add("state", state);
        args.add("short_state", short_state);

        if !style.format_before.is_empty() {
            let mut text = format_args(&style.format_before, &args);
            text = rewrite_string(&text, &style.rewrite);
            set_label_text(&task.text_before, &text, style.markup);
        } else {
            task.text_before.set_visible(false);
        }
        if !style.format_after.is_empty() {
            let mut text = format_args(&style.format_after, &args);
            text = rewrite_string(&text, &style.rewrite);
            set_label_text(&task.text_after, &text, style.markup);
        } else {
            task.text_after.set_visible(false);
        }

        let names: [(&str, bool); 4] = [
            ("active", info.active),
            ("minimized", info.minimized),
            ("maximized", info.maximized),
            ("fullscreen", info.fullscreen),
        ];
        for (class, enabled) in names {
            if enabled {
                task.button.add_css_class(class);
            } else {
                task.button.remove_css_class(class);
            }
        }

        if !style.format_tooltip.is_empty() {
            let mut tooltip = format_args(&style.format_tooltip, &args);
            tooltip = rewrite_string(&tooltip, &style.rewrite);
            let markup = if style.markup {
                tooltip
            } else {
                glib::markup_escape_text(&tooltip).to_string()
            };
            task.button.set_has_tooltip(true);
            task.button.set_tooltip_markup(Some(&markup));
        } else {
            task.button.set_has_tooltip(false);
            task.button.set_tooltip_markup(None);
        }
    }

    pub fn update_inner(&mut self) {
        let mut tasks = self.snapshot();

        // Squash-list: collapse duplicate instances into one button.
        if !self.squash_list.is_empty() {
            let mut seen_ids = HashSet::new();
            let mut seen_titles = HashSet::new();
            let mut filtered = Vec::new();
            for task in tasks {
                let matches = self.squash_list.contains("*")
                    || self.squash_list.contains(&task.app_id)
                    || self.squash_list.contains(&task.title);
                if matches && (seen_ids.contains(&task.app_id) || seen_titles.contains(&task.title))
                {
                    continue;
                }
                seen_ids.insert(task.app_id.clone());
                seen_titles.insert(task.title.clone());
                filtered.push(task);
            }
            tasks = filtered;
        }

        if self.sort_by_app_id {
            tasks.sort_by(|a, b| a.app_id.cmp(&b.app_id));
        }
        if self.active_first {
            if let Some(pos) = tasks.iter().position(|t| t.active) {
                let active = tasks.remove(pos);
                tasks.insert(0, active);
            }
        }
        if self.active_only {
            tasks.retain(|t| t.active);
        }

        if self.last_tasks.as_ref() == Some(&tasks) {
            return;
        }
        self.last_tasks = Some(tasks.clone());

        let order: Vec<u32> = tasks.iter().map(|t| t.window).collect();
        let id_set: HashSet<u32> = order.iter().copied().collect();

        let stale: Vec<u32> = self
            .tasks
            .keys()
            .filter(|id| !id_set.contains(id))
            .copied()
            .collect();
        for id in stale {
            if let Some(task) = self.tasks.remove(&id) {
                task.button.destroy();
            }
        }

        for info in &tasks {
            if !self.tasks.contains_key(&info.window) {
                let widget = self.create_widget(info.window);
                self.box_.append(&widget.button);
                self.tasks.insert(info.window, widget);
            }
        }

        // Keep buttons in the taskbar order.
        if self.order != order {
            for (index, id) in order.iter().enumerate() {
                if let Some(task) = self.tasks.get(id) {
                    let button = task.button.clone();
                    if index == 0 {
                        self.box_
                            .reorder_child_after(&button, None::<&crate::ui::Widget>);
                    } else if let Some(prev) = self.tasks.get(&order[index - 1]) {
                        self.box_.reorder_child_after(&button, Some(&prev.button));
                    }
                }
            }
            self.order = order.clone();
        }

        for info in &tasks {
            if let Some(task) = self.tasks.get_mut(&info.window) {
                Self::update_widget(&self.style, &self.icon_loader, task, info);
            }
        }

        if self.tasks.is_empty() {
            self.box_.add_css_class("empty");
        } else {
            self.box_.remove_css_class("empty");
        }

        self.apply_bar_css_states(&tasks);
        self.base.update();
    }

    /// `bar-css-states`: expose aggregated toplevel state on `window#waybar`.
    fn apply_bar_css_states(&self, tasks: &[TaskInfo]) {
        if !self.bar_css_states {
            return;
        }
        let Some(window) = self.base.event_box.root() else {
            return;
        };
        let active = tasks.iter().find(|task| task.active);
        let has_active = active.is_some();
        let has_maximized = tasks.iter().any(|task| !task.minimized && task.maximized);
        let has_fullscreen = tasks.iter().any(|task| !task.minimized && task.fullscreen);
        let set = |name: &str, enabled: bool| {
            if enabled {
                window.add_css_class(name);
            } else {
                window.remove_css_class(name);
            }
        };
        set("toplevel-active", has_active);
        set("toplevel-maximized", has_maximized);
        set(
            "toplevel-minimized",
            active.is_some_and(|task| task.minimized),
        );
        set("toplevel-fullscreen", has_fullscreen);
    }
}

impl IModule for Taskbar {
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

    fn handle_toggle(&mut self, event: ModuleEvent) -> bool {
        self.base.handle_toggle(event)
    }
}
