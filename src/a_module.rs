// AModule.cpp / AModule.hpp — base module.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::{Rc, Weak};
use std::sync::Arc;

use crate::util::coalescing_dispatcher::CoalescingDispatcher;
use crate::util::command;
use crate::util::format::{format as format_args, ArgStore};
use crate::util::safe_signal::SafeSignal;

pub const MODULE_CLASS: &str = "module";

/// `IModule`. Every module owns an `AModuleBase`; exposing it lets `Bar`
/// wire GTK4 event controllers and the update dispatcher once, while derived
/// modules keep overriding `do_action` and their own event hooks.
pub trait IModule {
    fn base(&self) -> &AModuleBase;
    fn base_mut(&mut self) -> &mut AModuleBase;

    /// Called by `Bar` once the module is wrapped in an `Rc`, so modules can
    /// wire self-referential GTK callbacks (sliders, timers) without an
    /// unsafe self-pointer.
    fn post_attach(&mut self, _weak: Weak<RefCell<Box<dyn IModule>>>) {}

    fn update(&mut self);
    fn widget(&self) -> &crate::ui::Widget;
    fn do_action(&mut self, name: &str);

    /// `Group` delegates child visibility management through this hook.
    fn manage_visibility(&mut self, _widget: &crate::ui::Widget) {}

    /// `AModule::expandEnabled()`.
    fn expand_enabled(&self) -> bool {
        self.base().expand_enabled()
    }
    /// `AModule::shouldSuspend`. `disable-on-sleep`.
    fn should_suspend(&self) -> bool {
        self.base().should_suspend()
    }
    /// `AModule::suspend`.
    fn suspend(&mut self) {
        self.base_mut().suspend();
    }
    /// `AModule::resume`.
    fn resume(&mut self) {
        self.base_mut().resume();
    }
    /// `AModule::refresh` (SIGRTMIN+N).
    fn refresh(&mut self, should_refresh: i32) {
        self.base_mut().refresh(should_refresh);
    }

    /// `AModule::handleToggle`. Derived modules with custom click behaviour
    /// override this; the default dispatches base user events.
    fn handle_toggle(&mut self, event: ModuleEvent) -> bool {
        self.base_mut().handle_toggle(event)
    }
    /// `AModule::handleRelease`.
    fn handle_release(&mut self, event: ModuleEvent) -> bool {
        self.base_mut().handle_release(event)
    }
    /// `AModule::handleScroll`.
    fn handle_scroll(&mut self, dx: f64, dy: f64, smooth: bool) -> bool {
        self.dispatch_base_scroll(dx, dy, smooth)
    }
    /// Base scroll dispatch: resolve `actions`/`do_action` mappings and run
    /// literal `on-scroll-*` shell commands, as `AModule::handleScroll` does.
    fn dispatch_base_scroll(&mut self, dx: f64, dy: f64, smooth: bool) -> bool {
        let dir = self.base_mut().get_scroll_dir(dx, dy, smooth);
        let event_name = match dir {
            ScrollDir::Up => "on-scroll-up",
            ScrollDir::Down => "on-scroll-down",
            ScrollDir::Left => "on-scroll-left",
            ScrollDir::Right => "on-scroll-right",
            ScrollDir::None => "",
        };
        if !event_name.is_empty() {
            let action = self.base().resolve_action(event_name).map(str::to_string);
            if let Some(action) = action {
                self.do_action(&action);
            }
            let cmd = self
                .base()
                .config
                .get(event_name)
                .and_then(|v| v.as_str())
                .map(str::to_string);
            if let Some(cmd) = cmd {
                let pid = command::fork_exec(&cmd, "");
                self.base_mut().pid_children.push(pid);
            }
        }
        self.base().dp.emit();
        true
    }
    /// Whether this module registers `enable-bar-scroll`: scroll events
    /// anywhere on the bar cycle its workspaces.
    fn wants_bar_scroll(&self) -> bool {
        false
    }
    /// Bar-wide scroll callback. Only called when `wants_bar_scroll` is true.
    fn handle_bar_scroll(&mut self, _dx: f64, _dy: f64, _smooth: bool) -> bool {
        false
    }
    /// `AModule::handleMouseEnter`.
    fn handle_mouse_enter(&mut self) {
        self.base_mut().handle_mouse_enter();
    }
    /// `AModule::handleMouseLeave`.
    fn handle_mouse_leave(&mut self) {
        self.base_mut().handle_mouse_leave();
    }
    /// `ASlider::onValueChanged`; overridden by slider modules.
    fn on_value_changed(&mut self) {}
    /// Idle-inhibitor timeout callback.
    fn idle_timeout(&mut self) {}
    /// Group drawer reveal after `reveal-delay`.
    fn group_reveal(&mut self) {}
}

/// A registered module with no X11 equivalent (Wayland-only upstream).
/// Such modules are constructed but disabled with a warning rather than
/// rejected by the factory.
pub struct DisabledModule {
    pub base: AModuleBase,
}

impl DisabledModule {
    pub fn new(name: &str, id: &str, config: &serde_json::Value) -> Self {
        log::warn!("module {name} has no X11 implementation; disabling it");
        Self {
            base: AModuleBase::new(config, name, id, false, false),
        }
    }
}

impl IModule for DisabledModule {
    fn base(&self) -> &AModuleBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut AModuleBase {
        &mut self.base
    }

    fn update(&mut self) {
        self.base.event_box.set_visible(false);
    }

    fn widget(&self) -> &crate::ui::Widget {
        self.base.event_box.as_ref()
    }

    fn do_action(&mut self, _name: &str) {}
}

/// Maps `(button, event type)` to the configured event name. Mirrors
/// upstream `eventMap_`.
pub fn event_name(button: u32, event_type: EventType) -> Option<&'static str> {
    event_map()
        .iter()
        .find(|((b, ty), _)| *b == button && *ty == event_type)
        .map(|(_, name)| *name)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ScrollDir {
    None,
    Up,
    Down,
    Left,
    Right,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EventType {
    ButtonPress,
    ButtonRelease,
    TwoButtonPress,
    ThreeButtonPress,
    ButtonPressOther,
}

/// `(button, event type) -> event name`, mirroring upstream `eventMap_`.
pub fn event_map() -> &'static [((u32, EventType), &'static str)] {
    &[
        ((1, EventType::ButtonPress), "on-click"),
        ((1, EventType::ButtonRelease), "on-click-release"),
        ((1, EventType::TwoButtonPress), "on-double-click"),
        ((1, EventType::ThreeButtonPress), "on-triple-click"),
        ((2, EventType::ButtonPress), "on-click-middle"),
        ((2, EventType::ButtonRelease), "on-click-middle-release"),
        ((2, EventType::TwoButtonPress), "on-double-click-middle"),
        ((2, EventType::ThreeButtonPress), "on-triple-click-middle"),
        ((3, EventType::ButtonPress), "on-click-right"),
        ((3, EventType::ButtonRelease), "on-click-right-release"),
        ((3, EventType::TwoButtonPress), "on-double-click-right"),
        ((3, EventType::ThreeButtonPress), "on-triple-click-right"),
        ((8, EventType::ButtonPress), "on-click-backward"),
        ((8, EventType::ButtonRelease), "on-click-backward-release"),
        ((8, EventType::TwoButtonPress), "on-double-click-backward"),
        ((8, EventType::ThreeButtonPress), "on-triple-click-backward"),
        ((9, EventType::ButtonPress), "on-click-forward"),
        ((9, EventType::ButtonRelease), "on-click-forward-release"),
        ((9, EventType::TwoButtonPress), "on-double-click-forward"),
        ((9, EventType::ThreeButtonPress), "on-triple-click-forward"),
        ((10, EventType::ButtonPress), "on-click-copy"),
    ]
}

#[derive(Clone, Copy, Debug, Default)]
pub struct ModuleEvent {
    pub button: u32,
    pub event_type: Option<EventType>,
    pub x: f64,
    pub y: f64,
    pub width: i32,
    pub height: i32,
}

pub struct AModuleBase {
    pub pid_children: Vec<i32>,
    pub name: String,
    pub config: serde_json::Value,
    pub event_box: crate::ui::Box,

    /// Emitting on this dispatcher triggers an `update()` call. Starts
    /// pending: Bar runs the first update from the main loop, so emits before
    /// then never write to the dispatcher pipe.
    pub dp: CoalescingDispatcher,

    pub signal_updated: SafeSignal<()>,
    /// Main-thread-only hook invoked after each `update()` (Group uses it to
    /// run `manage_visibility` on child updates without Send bounds).
    pub update_hook: Option<Rc<dyn Fn()>>,

    pub event_action_map: HashMap<String, String>,

    is_tooltip: bool,
    is_expand: bool,
    pub has_user_events: bool,
    pub enable_click: bool,
    pub enable_scroll: bool,
    pub distance_scrolled_y: f64,
    pub distance_scrolled_x: f64,
    pub disable_on_sleep: bool,
    pub menu_: Option<crate::ui::Menu>,

    cursor_timeout_source: Option<glib::SourceId>,
}

impl AModuleBase {
    pub fn new(
        config: &serde_json::Value,
        name: &str,
        id: &str,
        mut enable_click: bool,
        mut enable_scroll: bool,
    ) -> Self {
        let is_tooltip = config
            .get("tooltip")
            .and_then(|v| v.as_bool())
            .unwrap_or(true);
        let is_expand = config
            .get("expand")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let disable_on_sleep = config
            .get("disable-on-sleep")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);

        let mut event_action_map = HashMap::new();

        // Configure module action map.
        if let Some(actions) = config.get("actions").and_then(|v| v.as_object()) {
            let mut index = 0usize;
            for (key, value) in actions {
                if let Some(mapping) = value.as_str() {
                    if event_action_map.contains_key(key) {
                        log::warn!("Duplicate action is ignored: {key}");
                    } else {
                        event_action_map.insert(key.clone(), mapping.to_string());
                        enable_click = true;
                        enable_scroll = true;
                    }
                } else {
                    log::warn!("Wrong actions section configuration. See config by index: {index}");
                }
                index += 1;
            }
        }

        // A module with any configured scroll handler always receives scroll
        // events, even when its constructor did not request scrolling
        // (upstream `AModule` registers the controller for `on-scroll-*`).
        if [
            "on-scroll-up",
            "on-scroll-down",
            "on-scroll-left",
            "on-scroll-right",
        ]
        .iter()
        .any(|key| {
            config
                .get(*key)
                .map(|value| value.is_string())
                .unwrap_or(false)
        }) {
            enable_scroll = true;
        }

        // Upstream's module EventBox carries no CSS name/classes; the module
        // widget itself (label, box, graph, scale, ...) gets `name`, `id` and
        // `MODULE_CLASS`.
        let event_box = crate::ui::Box::new(crate::ui::Orientation::Horizontal, 0);
        // Waybar's GtkEventBox wrapper is matched by the `widget` CSS type
        // selector (`.modules-left > widget:first-child > #workspaces`).
        event_box.set_tag("widget");
        let _ = (name, id);

        // `hasUserEvents`: any non-release event name with string/bool config.
        let has_user_events = event_map().iter().any(|((_, event_type), event_name)| {
            *event_type != EventType::ButtonRelease
                && config
                    .get(*event_name)
                    .map(|v| v.is_string() || v.is_boolean())
                    .unwrap_or(false)
        });

        // GTK4 event controllers are installed by `Bar::add_module`, which
        // owns the `Rc<RefCell<Box<dyn IModule>>>` needed to dispatch to the
        // concrete module (`do_action`, custom `handle_scroll`, ...).
        let has_release_event = event_map().iter().any(|((_, event_type), event_name)| {
            *event_type == EventType::ButtonRelease
                && config
                    .get(*event_name)
                    .map(|v| v.is_string())
                    .unwrap_or(false)
        });
        let enable_click = enable_click || has_user_events || has_release_event;

        // Cursor configuration.
        if let Some(cursor) = config.get("cursor") {
            if cursor.is_boolean() {
                if cursor.as_bool().unwrap_or(false) {
                    set_cursor_on(&event_box, "pointer");
                } else {
                    set_cursor_on(&event_box, "default");
                }
            } else if let Some(name) = cursor.as_str() {
                set_cursor_on(&event_box, name);
            } else if cursor.is_number() {
                log::warn!(
                    "Numeric 'cursor' values are not supported in GTK4; use a cursor name string (module {name})"
                );
            } else {
                log::warn!("unknown cursor option configured on module {name}");
            }
        }

        Self {
            pid_children: Vec::new(),
            name: name.to_string(),
            config: config.clone(),
            event_box,
            dp: CoalescingDispatcher::new(true),
            signal_updated: SafeSignal::new(),
            update_hook: None,
            event_action_map,
            is_tooltip,
            is_expand,
            has_user_events: enable_click || has_user_events,
            enable_click,
            enable_scroll,
            distance_scrolled_y: 0.0,
            distance_scrolled_x: 0.0,
            disable_on_sleep,
            menu_: None,
            cursor_timeout_source: None,
        }
    }

    pub fn module_class() -> &'static str {
        MODULE_CLASS
    }

    pub fn update(&mut self) {
        if let Some(cmd) = self.config.get("on-update").and_then(|v| v.as_str()) {
            self.pid_children.push(command::fork_exec(cmd, ""));
        }
        self.signal_updated.emit(());
        if let Some(hook) = self.update_hook.clone() {
            hook();
        }
    }

    /// `doAction(name)`. Base dispatches to `do_action(mapping)`; derived
    /// classes override. We expose the event-name -> module-action lookup.
    pub fn resolve_action<'a>(&'a self, name: &'a str) -> Option<&'a str> {
        if name.is_empty() {
            return None;
        }
        self.event_action_map
            .get(name)
            .map(String::as_str)
            .filter(|mapped| *mapped != name)
    }

    pub fn tooltip_enabled(&self) -> bool {
        self.is_tooltip
    }

    pub fn expand_enabled(&self) -> bool {
        self.is_expand
    }

    pub fn should_suspend(&self) -> bool {
        self.disable_on_sleep
    }

    pub fn suspend(&mut self) {}
    pub fn resume(&mut self) {}
    pub fn refresh(&mut self, _should_refresh: i32) {}

    pub fn resolve_format(&self, default_format: &str, state: &str) -> String {
        if !state.is_empty() {
            let key = format!("format-{state}");
            if let Some(s) = self.config.get(&key).and_then(|v| v.as_str()) {
                return s.to_string();
            }
        }
        if let Some(s) = self.config.get("format").and_then(|v| v.as_str()) {
            return s.to_string();
        }
        default_format.to_string()
    }

    pub fn resolve_tooltip_format(&self, default_format: &str, state: &str) -> String {
        if !state.is_empty() {
            let key = format!("tooltip-format-{state}");
            if let Some(s) = self.config.get(&key).and_then(|v| v.as_str()) {
                return s.to_string();
            }
        }
        if let Some(s) = self.config.get("tooltip-format").and_then(|v| v.as_str()) {
            return s.to_string();
        }
        default_format.to_string()
    }

    pub fn update_tooltip(
        &self,
        widget: &crate::ui::Widget,
        default_format: &str,
        args: &ArgStore,
    ) {
        if !self.tooltip_enabled() {
            return;
        }
        let format = self.resolve_tooltip_format(default_format, "");
        widget.set_tooltip_markup(Some(&format_args(&format, args)));
    }

    pub fn event_box_widget(&self) -> &crate::ui::Widget {
        self.event_box.as_ref()
    }

    // ---- event handling ----

    pub fn handle_mouse_enter(&mut self) {
        if let Some(child) = self.event_box.first_child() {
            child.set_state_flags(crate::ui::StateFlags::PRELIGHT, false);
        }
        if self.has_user_events && !self.config.get("cursor").is_some() {
            set_cursor_on(&self.event_box, "pointer");
        }
    }

    pub fn handle_mouse_leave(&mut self) {
        if let Some(child) = self.event_box.first_child() {
            child.unset_state_flags(crate::ui::StateFlags::PRELIGHT);
        }
        if self.has_user_events && !self.config.get("cursor").is_some() {
            set_cursor_on(&self.event_box, "default");
        }
    }

    pub fn handle_toggle(&mut self, e: ModuleEvent) -> bool {
        self.handle_user_event(e)
    }

    pub fn handle_release(&mut self, e: ModuleEvent) -> bool {
        self.handle_user_event(e)
    }

    fn handle_user_event(&mut self, e: ModuleEvent) -> bool {
        let mut handled = false;

        let rec = e
            .event_type
            .and_then(|event_type| {
                event_map()
                    .iter()
                    .find(|((button, ty), _)| *button == e.button && *ty == event_type)
            })
            .map(|(_, name)| *name);

        let rec_name = if let Some(rec_name) = rec {
            if self.event_action_map.contains_key(rec_name) {
                handled = true;
            }
            // `AModule::doAction(rec_name)` — dispatch mapping. Derived
            // classes receive it; base checks registration.
            rec_name
        } else {
            self.dp.emit();
            return false;
        };

        let format_name = rec_name;

        // Check that a menu has been configured.
        if let Some(menu_event) = self.config.get("menu").and_then(|v| v.as_str()) {
            if format_name == menu_event && self.menu_.is_some() {
                handled = true;
                if let Some(child) = self.event_box.first_child() {
                    child.unset_state_flags(crate::ui::StateFlags::PRELIGHT);
                }
                if let Some(menu) = &self.menu_ {
                    menu.popup(&self.event_box);
                }
            }
        }

        // Second call user scripts.
        let mut cmd = String::new();
        if !format_name.is_empty() {
            let action_it = self.event_action_map.get(format_name);
            let is_module_action = action_it.is_some()
                && self.config.get(format_name).and_then(|v| v.as_str())
                    == action_it.map(String::as_str);
            if is_module_action
                || !self
                    .config
                    .get(format_name)
                    .map(|v| v.is_string())
                    .unwrap_or(false)
            {
                if is_module_action
                    || self
                        .config
                        .get(format_name)
                        .map(|v| v.is_boolean())
                        .unwrap_or(false)
                {
                    handled = true;
                }
            } else if let Some(command_str) = self.config.get(format_name).and_then(|v| v.as_str())
            {
                cmd = command_str.to_string();
                handled = true;
            }
        }

        if !cmd.is_empty() {
            let mut rendered = cmd.clone();
            if cmd.contains("{x}") || cmd.contains("{y}") {
                let width = e.width.max(1);
                let height = e.height.max(1);
                let mut args = ArgStore::new();
                args.add("x", (100.0 * e.x / f64::from(width)).round() as i64);
                args.add("y", (100.0 * e.y / f64::from(height)).round() as i64);
                match std::panic::catch_unwind(|| format_args(&cmd, &args)) {
                    Ok(formatted) => rendered = formatted,
                    Err(_) => {
                        log::warn!("Failed to format command '{cmd}'; running it unformatted.");
                    }
                }
            }
            self.pid_children.push(command::fork_exec(&rendered, ""));
        }

        self.dp.emit();
        handled
    }

    pub fn get_scroll_dir(&mut self, dx: f64, dy: f64, smooth: bool) -> ScrollDir {
        // `reverse-scrolling`, `reverse-mouse-scrolling`.
        let reverse = self
            .config
            .get("reverse-scrolling")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        // GTK4 does not tell us the source device type here; `reverse_mouse`
        // applies to wheel events, which we cannot distinguish without the
        // controller's device; fall back to `reverse`.
        let reverse_mouse = self
            .config
            .get("reverse-mouse-scrolling")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let reverse = reverse || reverse_mouse;

        let threshold = self
            .config
            .get("smooth-scrolling-threshold")
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0);

        if !smooth {
            // Discrete scrolling (GDK_SCROLL_UP/DOWN/LEFT/RIGHT).
            if dy < 0.0 {
                return if reverse {
                    ScrollDir::Down
                } else {
                    ScrollDir::Up
                };
            }
            if dy > 0.0 {
                return if reverse {
                    ScrollDir::Up
                } else {
                    ScrollDir::Down
                };
            }
            if dx > 0.0 {
                return ScrollDir::Right;
            }
            if dx < 0.0 {
                return ScrollDir::Left;
            }
            return ScrollDir::None;
        }

        // SMOOTH accumulation.
        self.distance_scrolled_y += dy;
        self.distance_scrolled_x += dx;

        let mut dir = ScrollDir::None;
        if self.distance_scrolled_y < -threshold {
            dir = if reverse {
                ScrollDir::Down
            } else {
                ScrollDir::Up
            };
        } else if self.distance_scrolled_y > threshold {
            dir = if reverse {
                ScrollDir::Up
            } else {
                ScrollDir::Down
            };
        } else if self.distance_scrolled_x > threshold {
            dir = ScrollDir::Right;
        } else if self.distance_scrolled_x < -threshold {
            dir = ScrollDir::Left;
        }

        match dir {
            ScrollDir::Up | ScrollDir::Down => self.distance_scrolled_y = 0.0,
            ScrollDir::Left | ScrollDir::Right => self.distance_scrolled_x = 0.0,
            ScrollDir::None => {}
        }
        dir
    }

    pub fn handle_scroll(&mut self, dx: f64, dy: f64, smooth: bool) -> bool {
        let dir = self.get_scroll_dir(dx, dy, smooth);
        let event_name = match dir {
            ScrollDir::Up => "on-scroll-up",
            ScrollDir::Down => "on-scroll-down",
            ScrollDir::Left => "on-scroll-left",
            ScrollDir::Right => "on-scroll-right",
            ScrollDir::None => "",
        };

        if !event_name.is_empty() {
            // Module actions + user scripts.
            if let Some(cmd) = self.config.get(event_name).and_then(|v| v.as_str()) {
                let cmd = cmd.to_string();
                self.pid_children.push(command::fork_exec(&cmd, ""));
            }
        }

        self.dp.emit();
        true
    }
}

fn set_cursor_on(widget: &crate::ui::Widget, c: &str) {
    widget.set_cursor_from_name(Some(c));
}

/// `setCursor`. Retries once after a second if the widget is not realized,
/// matching upstream; the engine applies cursor hints on the surface.
pub fn set_cursor(
    event_box: &crate::ui::Widget,
    c: &str,
    timeout_source: &mut Option<glib::SourceId>,
) {
    if event_box.is_realized() {
        event_box.set_cursor_from_name(Some(c));
    } else {
        if let Some(source) = timeout_source.take() {
            crate::util::remove_source(source);
        }
        let widget = event_box.clone();
        let c = c.to_string();
        let source = glib::timeout_add_local_once(std::time::Duration::from_secs(1), move || {
            set_cursor_on(&widget, &c);
        });
        *timeout_source = Some(source);
    }
}

impl Drop for AModuleBase {
    fn drop(&mut self) {
        if let Some(source) = self.cursor_timeout_source.take() {
            crate::util::remove_source(source);
        }
        for pid in &self.pid_children {
            if *pid != -1 {
                // SAFETY: `killpg` targets the child's process group created
                // with `setpgid(0, 0)` in `command::fork_exec`; killing an
                // already-reaped pid is a harmless `ESRCH`. `SIGTERM` is a
                // valid signal number.
                unsafe {
                    libc::killpg(*pid, libc::SIGTERM);
                }
            }
        }
        if let Some(menu) = self.menu_.take() {
            drop(menu);
        }
    }
}

/// `forkExec` + `forgetReapedChildren`. We have no shared `reap` list in this
/// port; we simply bound process-group signalling to live children.
pub fn forget_reaped_children(pids: &mut Vec<i32>) {
    crate::util::child_reaper::forget_reaped_children(pids);
}

/// Build an [`ArgStore`], convenience re-export.
pub fn arg_store() -> ArgStore {
    ArgStore::new()
}

#[allow(dead_code, reason = "re-exported helper for downstream modules")]
fn _unused(_: Arc<()>) {}

/// `menu-file` + `menu-actions` — parses the GtkBuilder XML menu subset into
/// the UI runtime's [`crate::ui::Menu`] representation. Each `menu-actions`
/// entry maps an item id to a shell command executed via `command::fork_exec`.
pub fn build_menu(config: &serde_json::Value) -> Option<crate::ui::Menu> {
    let _menu_event = config.get("menu").and_then(|v| v.as_str())?;
    let menu_file = config.get("menu-file").and_then(|v| v.as_str())?;
    let expanded = expand_tilde(menu_file);
    let xml = match std::fs::read_to_string(&expanded) {
        Ok(xml) => xml,
        Err(e) => {
            log::warn!("Failed to open menu-file '{expanded}': {e}");
            return None;
        }
    };
    let document = parse_gtk_builder_xml(&xml)?;
    let menu_object = find_menu_object(&document).or_else(|| {
        log::warn!("Failed to get 'menu' object from GtkBuilder file '{expanded}'");
        None
    })?;

    let actions = config
        .get("menu-actions")
        .and_then(|v| v.as_object())
        .cloned()
        .unwrap_or_default();

    let mut menu = crate::ui::Menu::default();
    let mut next_id = 0i32;
    menu.entries = parse_menu_entries(menu_object, &mut next_id, &actions, &mut menu);
    if menu.entries.is_empty() {
        return None;
    }
    Some(menu)
}

/// Minimal element representation for the GtkBuilder XML subset used by
/// Waybar `.xml` menu files.
#[derive(Clone, Debug, Default)]
struct XmlNode {
    name: String,
    attrs: Vec<(String, String)>,
    children: Vec<XmlNode>,
    text: String,
}

impl XmlNode {
    fn attr(&self, key: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.as_str())
    }

    fn property_text(&self, property: &str) -> Option<&str> {
        self.children
            .iter()
            .find(|child| child.name == "property" && child.attr("name") == Some(property))
            .map(|child| child.text.as_str())
    }
}

fn decode_xml_entities(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(index) = rest.find('&') {
        out.push_str(&rest[..index]);
        let after_amp = &rest[index + 1..];
        if let Some(semi) = after_amp.find(';') {
            let entity = &after_amp[..semi];
            let decoded = match entity {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                _ if entity.starts_with("#x") || entity.starts_with("#X") => {
                    u32::from_str_radix(&entity[2..], 16)
                        .ok()
                        .and_then(char::from_u32)
                }
                _ if entity.starts_with('#') => {
                    entity[1..].parse::<u32>().ok().and_then(char::from_u32)
                }
                _ => None,
            };
            if let Some(ch) = decoded {
                out.push(ch);
                rest = &after_amp[semi + 1..];
                continue;
            }
        }
        out.push('&');
        rest = after_amp;
    }
    out.push_str(rest);
    out
}

fn parse_tag_attrs(content: &str) -> (String, Vec<(String, String)>) {
    let bytes = content.as_bytes();
    let len = bytes.len();
    let mut p = 0usize;
    while p < len && !bytes[p].is_ascii_whitespace() {
        p += 1;
    }
    let name = content[..p].to_string();
    let mut attrs = Vec::new();
    while p < len {
        while p < len && bytes[p].is_ascii_whitespace() {
            p += 1;
        }
        if p >= len {
            break;
        }
        let attr_start = p;
        while p < len && bytes[p] != b'=' && !bytes[p].is_ascii_whitespace() {
            p += 1;
        }
        let attr_name = content[attr_start..p].to_string();
        while p < len && bytes[p].is_ascii_whitespace() {
            p += 1;
        }
        if p < len && bytes[p] == b'=' {
            p += 1;
        }
        while p < len && bytes[p].is_ascii_whitespace() {
            p += 1;
        }
        if p >= len {
            break;
        }
        let value = if bytes[p] == b'"' || bytes[p] == b'\'' {
            let quote = bytes[p];
            p += 1;
            let start = p;
            while p < len && bytes[p] != quote {
                p += 1;
            }
            let value = &content[start..p];
            if p < len {
                p += 1;
            }
            value
        } else {
            let start = p;
            while p < len && !bytes[p].is_ascii_whitespace() {
                p += 1;
            }
            &content[start..p]
        };
        attrs.push((attr_name, decode_xml_entities(value)));
    }
    (name, attrs)
}

fn find_tag_end(xml: &str, start: usize) -> Option<usize> {
    let bytes = xml.as_bytes();
    let mut quote: Option<u8> = None;
    let mut i = start;
    while i < bytes.len() {
        let byte = bytes[i];
        match quote {
            Some(q) if byte == q => quote = None,
            Some(_) => {}
            None if byte == b'"' || byte == b'\'' => quote = Some(byte),
            None if byte == b'>' => return Some(i),
            None => {}
        }
        i += 1;
    }
    None
}

fn parse_gtk_builder_xml(xml: &str) -> Option<XmlNode> {
    let mut stack = vec![XmlNode {
        name: "#document".to_string(),
        ..XmlNode::default()
    }];
    let mut i = 0usize;
    while i < xml.len() {
        if xml.as_bytes()[i] == b'<' {
            let rest = &xml[i..];
            if let Some(after) = rest.strip_prefix("<!--") {
                let end = after.find("-->")?;
                i += 4 + end + 3;
                continue;
            }
            if let Some(after) = rest.strip_prefix("<![CDATA[") {
                let end = after.find("]]>")?;
                if let Some(current) = stack.last_mut() {
                    current.text.push_str(&after[..end]);
                }
                i += 9 + end + 3;
                continue;
            }
            if let Some(after) = rest.strip_prefix("<?") {
                let end = after.find("?>")?;
                i += 2 + end + 2;
                continue;
            }
            if rest.starts_with("<!") {
                let end = find_tag_end(xml, i + 2)?;
                i = end + 1;
                continue;
            }
            if rest.starts_with("</") {
                let end = find_tag_end(xml, i + 2)?;
                let name = xml[i + 2..end].trim();
                if stack.len() > 1 {
                    if let Some(position) = stack.iter().rposition(|node| node.name == name) {
                        while stack.len() > position + 1 {
                            let node = stack.pop()?;
                            stack.last_mut()?.children.push(node);
                        }
                        if stack.len() > 1 {
                            let node = stack.pop()?;
                            stack.last_mut()?.children.push(node);
                        }
                    }
                }
                i = end + 1;
                continue;
            }
            let end = find_tag_end(xml, i + 1)?;
            let mut content = &xml[i + 1..end];
            let self_closing = content.trim_end().ends_with('/');
            if self_closing {
                content = content.trim_end();
                content = &content[..content.len() - 1];
            }
            let (name, attrs) = parse_tag_attrs(content);
            let node = XmlNode {
                name,
                attrs,
                children: Vec::new(),
                text: String::new(),
            };
            if self_closing {
                stack.last_mut()?.children.push(node);
            } else {
                stack.push(node);
            }
            i = end + 1;
        } else {
            let next_lt = xml[i..].find('<').map(|offset| i + offset);
            let end = next_lt.unwrap_or(xml.len());
            let text = decode_xml_entities(&xml[i..end]);
            if let Some(current) = stack.last_mut() {
                current.text.push_str(&text);
            }
            i = end;
        }
    }
    while stack.len() > 1 {
        let node = stack.pop()?;
        stack.last_mut()?.children.push(node);
    }
    stack.pop()
}

fn find_menu_object(node: &XmlNode) -> Option<&XmlNode> {
    if node.name == "object"
        && node.attr("id") == Some("menu")
        && node.attr("class") == Some("GtkMenu")
    {
        return Some(node);
    }
    for child in &node.children {
        if let Some(found) = find_menu_object(child) {
            return Some(found);
        }
    }
    None
}

fn xml_bool(raw: &str) -> Option<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" => Some(true),
        "false" | "0" | "no" => Some(false),
        _ => None,
    }
}

fn find_descendant_property(node: &XmlNode, property: &str) -> Option<String> {
    for child in &node.children {
        if child.name == "property" && child.attr("name") == Some(property) {
            return Some(child.text.clone());
        }
    }
    for child in &node.children {
        if let Some(found) = find_descendant_property(child, property) {
            return Some(found);
        }
    }
    None
}

fn parse_menu_entries(
    menu_object: &XmlNode,
    next_id: &mut i32,
    actions: &serde_json::Map<String, serde_json::Value>,
    menu: &mut crate::ui::Menu,
) -> Vec<crate::ui::PopupMenuItem> {
    let mut entries = Vec::new();
    for child in &menu_object.children {
        if child.name != "child" {
            continue;
        }
        for object in &child.children {
            if object.name != "object" {
                continue;
            }
            if let Some(entry) = parse_menu_item(object, next_id, actions, menu) {
                entries.push(entry);
            }
        }
    }
    entries
}

fn parse_menu_item(
    node: &XmlNode,
    next_id: &mut i32,
    actions: &serde_json::Map<String, serde_json::Value>,
    menu: &mut crate::ui::Menu,
) -> Option<crate::ui::PopupMenuItem> {
    let class = node.attr("class")?.to_string();
    let object_id = node.attr("id").unwrap_or("").to_string();

    if class == "GtkSeparatorMenuItem" {
        let entry_id = *next_id;
        *next_id += 1;
        if !object_id.is_empty() {
            let command = actions
                .get(&object_id)
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            menu.commands.insert(object_id, command);
        }
        return Some(crate::ui::PopupMenuItem {
            id: entry_id,
            label: String::new(),
            enabled: true,
            separator: true,
            checked: None,
            children: Vec::new(),
        });
    }

    let is_check = class == "GtkCheckMenuItem" || class == "GtkRadioMenuItem";
    let is_item = class == "GtkMenuItem"
        || class == "GtkImageMenuItem"
        || is_check
        || class == "GtkModelButton"
        || class.ends_with("MenuItem");
    if !is_item {
        return None;
    }

    let entry_id = *next_id;
    *next_id += 1;
    let command = actions
        .get(&object_id)
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    if !object_id.is_empty() {
        menu.commands.insert(object_id.clone(), command.clone());
        if !command.is_empty() {
            menu.popup_commands.insert(entry_id, command);
        }
    }

    let label = node
        .property_text("label")
        .map(str::to_string)
        .or_else(|| find_descendant_property(node, "label"))
        .unwrap_or_else(|| object_id.clone());
    let enabled = node
        .property_text("sensitive")
        .and_then(xml_bool)
        .unwrap_or(true);
    let checked = if is_check {
        Some(
            node.property_text("active")
                .and_then(xml_bool)
                .unwrap_or(false),
        )
    } else {
        None
    };

    let mut children = Vec::new();
    for child in &node.children {
        if child.name == "child" {
            for submenu in &child.children {
                if submenu.name == "object" && submenu.attr("class") == Some("GtkMenu") {
                    children = parse_menu_entries(submenu, next_id, actions, menu);
                }
            }
        } else if child.name == "property" && child.attr("name") == Some("submenu") {
            for submenu in &child.children {
                if submenu.name == "object" && submenu.attr("class") == Some("GtkMenu") {
                    children = parse_menu_entries(submenu, next_id, actions, menu);
                }
            }
        }
    }

    if !object_id.is_empty() {
        menu.items.push(crate::ui::MenuItem {
            id: object_id,
            label: label.clone(),
        });
    }

    Some(crate::ui::PopupMenuItem {
        id: entry_id,
        label,
        enabled,
        separator: false,
        checked,
        children,
    })
}

fn expand_tilde(path: &str) -> String {
    if let Some(rest) = path.strip_prefix("~/") {
        if let Some(home) = std::env::var_os("HOME") {
            return format!("{}/{}", home.to_string_lossy(), rest);
        }
    } else if let Some(rest) = path.strip_prefix("$HOME/") {
        if let Some(home) = std::env::var_os("HOME") {
            return format!("{}/{}", home.to_string_lossy(), rest);
        }
    } else if path == "~" || path == "$HOME" {
        if let Some(home) = std::env::var_os("HOME") {
            return home.to_string_lossy().into_owned();
        }
    }
    path.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nested_menu_file_parses_submenus_and_actions() {
        let path =
            std::env::temp_dir().join(format!("waybar-rs-nested-menu-{}.xml", std::process::id()));
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<interface>
  <object class="GtkMenu" id="menu">
    <child>
      <object class="GtkMenuItem" id="power">
        <property name="label">Power</property>
        <child>
          <object class="GtkMenu" id="power_submenu">
            <child>
              <object class="GtkMenuItem" id="suspend">
                <property name="label">Suspend</property>
              </object>
            </child>
            <child>
              <object class="GtkCheckMenuItem" id="lock">
                <property name="label">Lock &amp; dim</property>
                <property name="active">True</property>
              </object>
            </child>
          </object>
        </child>
      </object>
    </child>
    <child>
      <object class="GtkSeparatorMenuItem" id="separator"/>
    </child>
    <child>
      <object class="GtkMenuItem" id="quit">
        <property name="label">Quit</property>
      </object>
    </child>
  </object>
</interface>"#;
        std::fs::write(&path, xml).unwrap();
        let config = serde_json::json!({
            "menu": "on-click",
            "menu-file": path.to_string_lossy(),
            "menu-actions": {
                "suspend": "echo suspend",
                "quit": "echo quit"
            }
        });
        let menu = build_menu(&config).expect("menu parsed");
        let _ = std::fs::remove_file(&path);

        assert_eq!(menu.entries.len(), 3);
        assert_eq!(menu.entries[0].label, "Power");
        assert_eq!(menu.entries[0].children.len(), 2);
        assert_eq!(menu.entries[0].children[0].label, "Suspend");
        assert_eq!(menu.entries[0].children[1].label, "Lock & dim");
        assert_eq!(menu.entries[0].children[1].checked, Some(true));
        assert!(menu.entries[1].separator);
        assert_eq!(menu.entries[2].label, "Quit");

        let suspend_id = menu.entries[0].children[0].id;
        let quit_id = menu.entries[2].id;
        assert_eq!(
            menu.popup_commands.get(&suspend_id).map(String::as_str),
            Some("echo suspend")
        );
        assert_eq!(
            menu.popup_commands.get(&quit_id).map(String::as_str),
            Some("echo quit")
        );
        assert_eq!(
            menu.commands.get("suspend").map(String::as_str),
            Some("echo suspend")
        );
    }
}
