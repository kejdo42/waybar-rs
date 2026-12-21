// bar.cpp / bar.hpp — X11 `BarWindow`, columns, modes, positioning.
//
// GTK4 + X11 + EWMH replacement for upstream GTK3 + gtk-layer-shell
// (Wayland). `setPosition` / `setMode` / `margins` / `exclusive` map to X11
// `_NET_WM_WINDOW_TYPE_DOCK`, `_NET_WM_STRUT`, `_NET_WM_STRUT_PARTIAL`,
// `_NET_WM_STATE`, `WM_NORMAL_HINTS`, `XConfigureWindow`.

use std::cell::RefCell;
use std::rc::Rc;

use serde_json::Value;

use crate::a_module::{event_name, EventType, IModule, ModuleEvent, MODULE_CLASS};
use crate::config::Config;
use crate::group::Group;
use crate::util::hosts_check::valid_host;
use crate::util::kill_signal::{parse_action, KillSignalAction};
use crate::util::module_registry;
use crate::util::safe_signal::SafeSignal;
use crate::util::window_registry;
use waybar_engine::dom::Axis;
use waybar_engine::surface::wayland::{
    WaylandLayer, WaylandLayerConfig, WaylandPosition, WaylandSurfaceOptions,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum Position {
    Left,
    Right,
    #[default]
    Top,
    Bottom,
}

impl Position {
    pub fn from_json(s: &str) -> Option<Position> {
        match s {
            "left" => Some(Position::Left),
            "right" => Some(Position::Right),
            "top" => Some(Position::Top),
            "bottom" => Some(Position::Bottom),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Position::Left => "left",
            Position::Right => "right",
            Position::Top => "top",
            Position::Bottom => "bottom",
        }
    }

    pub fn is_vertical(self) -> bool {
        matches!(self, Position::Left | Position::Right)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum BarLayer {
    #[default]
    Bottom,
    Top,
    Overlay,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct BarMargins {
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
    pub left: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct BarMode {
    pub layer: BarLayer,
    pub exclusive: bool,
    pub passthrough: bool,
    pub visible: bool,
}

impl Default for BarMode {
    fn default() -> Self {
        BarMode {
            layer: BarLayer::Bottom,
            exclusive: true,
            passthrough: false,
            visible: true,
        }
    }
}

pub const MODE_DEFAULT: &str = "default";
pub const MODE_INVISIBLE: &str = "invisible";
pub const DEFAULT_BAR_ID: &str = "bar-0";

pub fn preset_modes() -> Vec<(String, BarMode)> {
    vec![
        (
            "default".to_string(),
            BarMode {
                layer: BarLayer::Bottom,
                exclusive: true,
                passthrough: false,
                visible: true,
            },
        ),
        (
            "dock".to_string(),
            BarMode {
                layer: BarLayer::Bottom,
                exclusive: true,
                passthrough: false,
                visible: true,
            },
        ),
        (
            "hide".to_string(),
            BarMode {
                layer: BarLayer::Overlay,
                exclusive: false,
                passthrough: false,
                visible: true,
            },
        ),
        (
            MODE_INVISIBLE.to_string(),
            BarMode {
                layer: BarLayer::Bottom,
                exclusive: false,
                passthrough: true,
                visible: false,
            },
        ),
        (
            "overlay".to_string(),
            BarMode {
                layer: BarLayer::Overlay,
                exclusive: false,
                passthrough: true,
                visible: true,
            },
        ),
    ]
}

#[derive(Clone, Debug, Default)]
pub struct WaybarOutput {
    pub name: String,
    pub identifier: String,
    pub width: i32,
    pub height: i32,
    pub x: i32,
    pub y: i32,
    /// Root-window dimensions (all monitors) for EWMH root-relative struts.
    pub root_width: i32,
    pub root_height: i32,
}

pub struct Bar {
    pub window: crate::ui::Window,
    pub orientation: crate::ui::Orientation,
    pub position: Position,
    pub visible: bool,
    pub output: WaybarOutput,
    pub config: Value,
    pub x_global: i32,
    pub y_global: i32,
    pub bar_id: String,
    /// `id` separate bar id (CLI `--bar`, `config.id`, `bar-0`); on X11 this
    /// is an app-level id, not a CSS class. `name` remains a CSS class +
    /// `WM_CLASS` instance.
    pub name_class: String,
    pub signal_sigusr1: SafeSignal<()>,
    pub signal_sigusr2: SafeSignal<()>,
    on_sigusr1: KillSignalAction,
    on_sigusr2: KillSignalAction,
    /// Registry ids used to disconnect dispatcher slots on teardown.
    module_ids: Vec<usize>,
    window_id: usize,

    width_: i32,
    height_: i32,
    configured_width_: u32,
    configured_height_: u32,
    margins_: BarMargins,
    passthrough_: bool,
    last_mode_: String,
    configured_modes: Vec<(String, BarMode)>,

    // inner
    pub box_: crate::ui::Box,
    pub left: crate::ui::Box,
    pub center: crate::ui::Box,
    pub right: crate::ui::Box,
    pub modules_left: Vec<Rc<RefCell<Box<dyn IModule>>>>,
    pub modules_center: Vec<Rc<RefCell<Box<dyn IModule>>>>,
    pub modules_right: Vec<Rc<RefCell<Box<dyn IModule>>>>,
    /// Shared so the first-update idle source can dispatch every module.
    pub modules_all: Rc<RefCell<Vec<Rc<RefCell<Box<dyn IModule>>>>>>,
}

fn json_i32(config: &Value, key: &str) -> Option<i32> {
    config.get(key).and_then(|v| v.as_i64()).map(|n| n as i32)
}

fn json_u32(config: &Value, key: &str) -> Option<u32> {
    config.get(key).and_then(|v| v.as_u64()).map(|n| n as u32)
}

fn json_bool(config: &Value, key: &str, default: bool) -> bool {
    config.get(key).and_then(|v| v.as_bool()).unwrap_or(default)
}

fn parse_margins(config: &Value) -> BarMargins {
    // per-side integers win over `margin`.
    let keys = ["margin-top", "margin-right", "margin-bottom", "margin-left"];
    if keys.iter().any(|k| {
        config
            .get(k)
            .map(|v| v.is_i64() || v.is_u64() || v.is_number())
            .unwrap_or(false)
    }) {
        return BarMargins {
            top: json_i32(config, "margin-top").unwrap_or(0),
            right: json_i32(config, "margin-right").unwrap_or(0),
            bottom: json_i32(config, "margin-bottom").unwrap_or(0),
            left: json_i32(config, "margin-left").unwrap_or(0),
        };
    }

    if let Some(margin) = config.get("margin").and_then(|v| v.as_str()) {
        return parse_margin_str(margin);
    }
    if let Some(all) = json_i32(config, "margin") {
        return BarMargins {
            top: all,
            right: all,
            bottom: all,
            left: all,
        };
    }
    BarMargins::default()
}

fn parse_margin_str(margin: &str) -> BarMargins {
    let tokens: Vec<&str> = margin.split_whitespace().collect();
    let stoi = |s: &str| {
        let trimmed = s.trim();
        trimmed
            .strip_suffix("px")
            .unwrap_or(trimmed)
            .trim()
            .parse::<i32>()
            .unwrap_or(0)
    }; // on invalid, warn upstream
       // CSS style; `std::stoi` failure in upstream warns + leaves zeros.
    match tokens.len() {
        1 => {
            let a = stoi(tokens[0]);
            BarMargins {
                top: a,
                right: a,
                bottom: a,
                left: a,
            }
        }
        2 => {
            let v = stoi(tokens[0]);
            let h = stoi(tokens[1]);
            BarMargins {
                top: v,
                right: h,
                bottom: v,
                left: h,
            }
        }
        3 => {
            let t = stoi(tokens[0]);
            let h = stoi(tokens[1]);
            let b = stoi(tokens[2]);
            BarMargins {
                top: t,
                right: h,
                bottom: b,
                left: h,
            }
        }
        4 => BarMargins {
            top: stoi(tokens[0]),
            right: stoi(tokens[1]),
            bottom: stoi(tokens[2]),
            left: stoi(tokens[3]),
        },
        _ => BarMargins::default(),
    }
}

/// Constructed module tree for `group/*` (upstream permits recursive groups).
struct BuiltModule {
    module: Box<dyn IModule>,
    children: Vec<BuiltModule>,
}

enum LoadedModule {
    Plain {
        module: Box<dyn IModule>,
        section: String,
    },
    Group {
        built: BuiltModule,
        section: String,
    },
}

impl Bar {
    pub fn new(output: WaybarOutput, config: Value) -> Self {
        let base_window = crate::ui::Window::new();
        base_window.set_monitor_bounds(
            output.x,
            output.y,
            output.width.max(1) as u32,
            output.height.max(1) as u32,
        );
        base_window.doc().set_output_name(&output.name);
        base_window.set_title("waybar");
        base_window.set_widget_name("waybar");
        base_window.set_decorated(false);

        let name_class = config
            .get("name")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();

        if !output.name.is_empty() {
            base_window.add_css_class(&output.name);
        }
        if !name_class.is_empty() {
            base_window.add_css_class(&name_class);
        }

        let position = config
            .get("position")
            .and_then(|v| v.as_str())
            .and_then(Position::from_json)
            .unwrap_or(Position::Top);
        base_window.add_css_class(position.as_str());

        let orientation = if position.is_vertical() {
            crate::ui::Orientation::Vertical
        } else {
            crate::ui::Orientation::Horizontal
        };

        let box_ = crate::ui::Box::new(orientation, 0);
        let left = crate::ui::Box::new(orientation, 0);
        let center = crate::ui::Box::new(orientation, 0);
        let right = crate::ui::Box::new(orientation, 0);
        left.add_css_class("modules-left");
        center.add_css_class("modules-center");
        right.add_css_class("modules-right");

        if let Some(spacing) = json_i32(&config, "spacing") {
            left.set_spacing(spacing);
            center.set_spacing(spacing);
            right.set_spacing(spacing);
        }

        let configured_width_ = json_u32(&config, "width").unwrap_or(0);
        let configured_height_ = json_u32(&config, "height").unwrap_or(0);
        let width_ = configured_width_ as i32;
        let height_ = configured_height_ as i32;

        // Wayland-only bar keys. `blur` requests a wlroots blur region and
        // `ipc`/`modifier-reset` drive the Sway bar IPC client. X11 has no
        // equivalent compositor protocol; accept the keys so shared configs
        // load unchanged, and keep the parsed values for diagnostics.
        let _blur = json_bool(&config, "blur", false);
        let _ipc = json_bool(&config, "ipc", false);
        let _modifier_reset = config
            .get("modifier-reset")
            .and_then(|v| v.as_str())
            .unwrap_or("press");
        // X11 has no layer-shell natural-size negotiation: give the dock a
        // usable minimum derived from the monitor geometry.
        let vertical = position.is_vertical();
        let request_width = if width_ > 0 {
            width_
        } else if vertical {
            // One-line bar thickness; vertical bars auto-fit their natural
            // CSS width after the first layout pass.
            30
        } else {
            output.width.max(1)
        };
        let request_height = if height_ > 0 {
            height_
        } else if vertical {
            output.height.max(1)
        } else {
            30
        };
        base_window.set_size_request(request_width, request_height);

        let margins_ = parse_margins(&config);

        let mut configured_modes = preset_modes();
        // `modes` object merged into configured modes.
        if let Some(modes) = config.get("modes").and_then(|v| v.as_object()) {
            for (key, value) in modes {
                let mut mode = configured_modes
                    .iter()
                    .find(|(name, _)| name == key)
                    .map(|(_, m)| *m)
                    .unwrap_or(BarMode {
                        layer: BarLayer::Bottom,
                        exclusive: false,
                        passthrough: false,
                        visible: false,
                    });
                apply_mode_json(&mut mode, value);
                if let Some(entry) = configured_modes.iter_mut().find(|(name, _)| name == key) {
                    entry.1 = mode;
                } else {
                    configured_modes.push((key.clone(), mode));
                }
            }
        }

        // `default` mode picks up top-level `layer/exclusive/passthrough/visible`.
        if let Some(default) = configured_modes
            .iter_mut()
            .find(|(name, _)| name == MODE_DEFAULT)
        {
            apply_mode_json(&mut default.1, &config);
        }

        let window_id = window_registry::insert(base_window.clone());
        let mut bar = Self {
            window: base_window,
            orientation,
            position,
            visible: true,
            output,
            config: config.clone(),
            x_global: 0,
            y_global: 0,
            bar_id: config
                .get("id")
                .and_then(|v| v.as_str())
                .unwrap_or(DEFAULT_BAR_ID)
                .to_string(),
            name_class,
            signal_sigusr1: SafeSignal::new(),
            signal_sigusr2: SafeSignal::new(),
            on_sigusr1: parse_action(
                config.get("on-sigusr1").unwrap_or(&Value::Null),
                KillSignalAction::Toggle,
            ),
            on_sigusr2: parse_action(
                config.get("on-sigusr2").unwrap_or(&Value::Null),
                KillSignalAction::Reload,
            ),
            module_ids: Vec::new(),
            window_id,
            width_,
            height_,
            configured_width_,
            configured_height_,
            margins_,
            passthrough_: false,
            last_mode_: MODE_DEFAULT.to_string(),
            configured_modes,
            box_,
            left,
            center,
            right,
            modules_left: Vec::new(),
            modules_center: Vec::new(),
            modules_right: Vec::new(),
            modules_all: Rc::new(RefCell::new(Vec::new())),
        };

        bar.setup_widgets();

        let start_hidden = json_bool(&config, "start_hidden", false);
        let mode = config
            .get("mode")
            .and_then(|v| v.as_str())
            .unwrap_or(MODE_DEFAULT);
        bar.set_mode(mode);
        if start_hidden {
            bar.set_visible(false);
        }
        bar.set_position(position);
        // Create and attach the X11 dock surface. Hints and mode flags are
        // re-applied once the surface exists. `present()` maps the window and
        // resumes modules, matching GTK's map/unmap suspend semantics.
        bar.attach_surface();
        bar
    }

    fn setup_widgets(&mut self) {
        // Packing. `expand-*`, `fixed-center`, `no-center`.
        let expand_left = json_bool(&self.config, "expand-left", false);
        let expand_center = json_bool(&self.config, "expand-center", false);
        let expand_right = json_bool(&self.config, "expand-right", false);
        let no_center = json_bool(&self.config, "no-center", false);
        let fixed_center = json_bool(&self.config, "fixed-center", true);
        self.box_.set_bar_box();

        self.left.set_hexpand(expand_left);
        self.left.set_vexpand(expand_left);
        self.box_.append(&self.left);

        if !no_center {
            if fixed_center {
                // Upstream `box_.set_center_widget(center_)`: the center
                // section keeps its natural size and sits at the surface's
                // center, independent of the left/right widths.
                let axis = if self.orientation == crate::ui::Orientation::Vertical {
                    Axis::Vertical
                } else {
                    Axis::Horizontal
                };
                self.center.set_fixed_center(Some(axis));
            } else {
                // `pack_start(center_, true, expand_center)`: expand along the
                // bar's main axis; fill controls cross-axis growth.
                if self.orientation == crate::ui::Orientation::Vertical {
                    self.center.set_hexpand(expand_center);
                    self.center.set_vexpand(true);
                } else {
                    self.center.set_hexpand(true);
                    self.center.set_vexpand(expand_center);
                }
                self.center.set_halign(crate::ui::Align::Stretch);
            }
            self.box_.append(&self.center);
        }

        self.right.set_hexpand(expand_right);
        self.right.set_vexpand(expand_right);
        self.box_.append(&self.right);

        // `box_.add(box_)`. We attach `box_` itself as the window child.
        self.window.set_child(Some(&self.box_));

        // `enable-bar-scroll`: scroll on the bar background cycles
        // workspaces. Bubble-phase (not capture) so a hovered module's own
        // scroll handler gets first refusal, matching upstream's window-level
        // scroll-event connection.
        let modules_for_bar_scroll = Rc::clone(&self.modules_all);
        self.window.on_scroll(move |_w, dx, dy, _x, _y| {
            let smooth = dx.fract() != 0.0 || dy.fract() != 0.0;
            let modules = modules_for_bar_scroll.borrow();
            for module in modules.iter() {
                let wants = module.borrow().wants_bar_scroll();
                if !wants {
                    continue;
                }
                if module.borrow_mut().handle_bar_scroll(dx, dy, smooth) {
                    return true;
                }
            }
            false
        });
    }

    fn current_mode(&self) -> BarMode {
        self.configured_modes
            .iter()
            .find(|(name, _)| name == &self.last_mode_)
            .map(|(_, mode)| *mode)
            .unwrap_or_default()
    }

    /// Creates the X11 dock surface for this bar and attaches it to the UI
    /// document. Called once at the end of `Bar::new`; failures are logged and
    /// leave the document renderable headlessly.
    fn attach_surface(&mut self) {
        let mode = self.current_mode();
        let geometry = crate::x11_dock::dock_geometry(
            self.position,
            self.width_,
            self.height_,
            self.margins_,
            mode.exclusive,
            &self.output,
        );
        if waybar_engine::surface::wayland::available() {
            let layer_config = self.wayland_layer_config(mode);
            let options = WaylandSurfaceOptions {
                width: geometry.width,
                height: geometry.height,
                layer_config,
                output_name: Some(self.output.name.clone()),
                namespace: if self.name_class.is_empty() {
                    "waybar".to_string()
                } else {
                    self.name_class.clone()
                },
                input_passthrough: self.passthrough_,
                keyboard_interactivity: false,
            };
            match waybar_engine::surface::wayland::WaylandSurface::new_with_options(options) {
                Ok(surface) => {
                    self.window.attach_surface(surface);
                    self.apply_mode(mode);
                }
                Err(error) => log::error!("Failed to create Wayland surface: {error}"),
            }
            return;
        }
        let options = waybar_engine::surface::x11::X11SurfaceOptions {
            x: geometry.x,
            y: geometry.y,
            width: geometry.width,
            height: geometry.height,
            dock: true,
            override_redirect: false,
            visible: false,
            title: "waybar".to_string(),
            class_instance: "waybar".to_string(),
            class_class: "Waybar".to_string(),
            strut: geometry.strut,
            strut_partial: geometry.strut_partial,
            input_passthrough: self.passthrough_,
            stack_above: !matches!(mode.layer, BarLayer::Bottom),
            auto_strut_partial: false,
        };
        match waybar_engine::surface::x11::X11Surface::new_with_options(options) {
            Ok(surface) => {
                self.window.attach_surface(surface);
                self.apply_mode(mode);
            }
            Err(error) => log::error!("Failed to create X11 surface: {error}"),
        }
    }

    fn wayland_layer_config(&self, mode: BarMode) -> WaylandLayerConfig {
        let position = match self.position {
            Position::Top => WaylandPosition::Top,
            Position::Bottom => WaylandPosition::Bottom,
            Position::Left => WaylandPosition::Left,
            Position::Right => WaylandPosition::Right,
        };
        let layer = match mode.layer {
            BarLayer::Bottom => WaylandLayer::Bottom,
            BarLayer::Top => WaylandLayer::Top,
            BarLayer::Overlay => WaylandLayer::Overlay,
        };
        WaylandLayerConfig {
            position,
            margins: [
                self.margins_.top,
                self.margins_.right,
                self.margins_.bottom,
                self.margins_.left,
            ],
            width: self.configured_width_,
            height: self.configured_height_,
            exclusive: mode.exclusive,
            layer,
            popup: false,
        }
    }

    /// Expands the configured bar thickness to the natural CSS height when a
    /// horizontal bar does not pin one (or the styled content needs more room,
    /// e.g. `window#waybar { margin: 10px }`).
    pub fn fit_natural_height(&mut self, natural_height: u32) {
        if self.position.is_vertical() || natural_height == 0 {
            return;
        }
        let natural = natural_height as i32;
        let new_height = if self.height_ > 0 {
            self.height_.max(natural)
        } else {
            natural
        };
        let surface_height = self.window.surface_size().1 as i32;
        if new_height == self.height_ && surface_height >= new_height {
            return;
        }
        self.height_ = new_height;
        let mode = self.current_mode();
        apply_x11_dock(
            &self.window,
            self.position,
            self.width_,
            self.height_,
            self.configured_width_,
            self.configured_height_,
            self.margins_,
            mode.exclusive,
            mode.layer,
            &self.output,
        );
    }

    /// Expands the configured bar thickness to the natural CSS width when a
    /// vertical bar does not pin one.
    pub fn fit_natural_width(&mut self, natural_width: u32) {
        if !self.position.is_vertical() || natural_width == 0 {
            return;
        }
        let natural = natural_width as i32;
        let new_width = if self.width_ > 0 {
            self.width_.max(natural)
        } else {
            natural
        };
        let surface_width = self.window.surface_size().0 as i32;
        if new_width == self.width_ && surface_width >= new_width {
            return;
        }
        self.width_ = new_width;
        let mode = self.current_mode();
        apply_x11_dock(
            &self.window,
            self.position,
            self.width_,
            self.height_,
            self.configured_width_,
            self.configured_height_,
            self.margins_,
            mode.exclusive,
            mode.layer,
            &self.output,
        );
    }

    /// Grows the dock thickness when dynamic module content (clock text,
    /// workspace icons, window titles) overflows the current surface.
    pub fn refit_if_needed(&mut self) {
        let doc = self.window.doc();
        let (need_width, need_height) = doc.content_overflow();
        let (surface_width, surface_height) = doc.surface_size();
        if self.position.is_vertical() {
            if need_width.is_some() {
                // Re-measure at the full surface height instead of trusting a
                // single overflowing node, so a transient layout quirk can
                // never ratchet the bar wider forever.
                let natural = doc.natural_width_for_height(surface_height.max(1));
                self.fit_natural_width(natural);
            }
        } else if need_height.is_some() {
            let natural = doc.natural_height_for_width(surface_width.max(1));
            self.fit_natural_height(natural);
        }
    }

    /// Re-measures natural thickness after a stylesheet or content change so
    /// CSS padding/margins/font changes resize the dock instead of clipping.
    pub fn refit_natural_size(&mut self) {
        let doc = self.window.doc();
        doc.render_now();
        let (width, height) = doc.surface_size();
        if self.position.is_vertical() {
            let natural = doc.natural_width_for_height(height.max(1));
            self.fit_natural_width(natural);
        } else {
            let natural = doc.natural_height_for_width(width.max(1));
            self.fit_natural_height(natural);
        }
        doc.render_now();
    }

    /// Maps the bar window and resumes suspended modules (GTK `map` signal).
    pub fn present(&mut self) {
        self.window.present();
        // KWin reparents and redirects the dock asynchronously after
        // MapWindow; the immediate pre/post-map presents can land before the
        // redirected pixmap exists and leave the bar blank until the next
        // module refresh. One delayed redraw guarantees a frame after the WM
        // has finished mapping the window.
        // Schedule a few one-shot repaints rather than relying on a single
        // timer: compositor reparent/redirect completion latency varies with
        // load, and a missed frame leaves a dock-sized blank/transparent hole.
        for delay_ms in [50u64, 250, 750] {
            let window = self.window.clone();
            crate::ui::glib::timeout_add_local_once(
                std::time::Duration::from_millis(delay_ms),
                move || {
                    window.queue_draw();
                },
            );
        }
        toggle_suspend_all(&self.modules_all, false);
    }

    /// Unmaps the bar window and suspends modules (GTK `unmap` signal).
    pub fn close(&mut self) {
        self.window.close();
        toggle_suspend_all(&self.modules_all, true);
    }

    pub fn set_position(&mut self, position: Position) {
        self.position = position;
        // X11 `_NET_WM_WINDOW_TYPE_DOCK` + `_NET_WM_STRUT*` per `margins_`,
        // `position`, `width_`/`height_`, `output`, `mode.exclusive`.
        let mode = self.current_mode();
        apply_x11_dock(
            &self.window,
            position,
            self.width_,
            self.height_,
            self.configured_width_,
            self.configured_height_,
            self.margins_,
            mode.exclusive,
            mode.layer,
            &self.output,
        );
    }

    pub fn set_mode(&mut self, mode: &str) {
        // remove mode-<last>, add mode-<mode>.
        let old_class = format!("mode-{}", self.last_mode_);
        self.window.remove_css_class(&old_class);
        let mode_name = if self.configured_modes.iter().any(|(name, _)| name == mode) {
            mode.to_string()
        } else {
            log::warn!("Mode '{mode}' not found, falling back to 'default'");
            MODE_DEFAULT.to_string()
        };

        let applied = self
            .configured_modes
            .iter()
            .find(|(name, _)| name == &mode_name)
            .map(|(_, m)| *m)
            .unwrap_or_default();

        let new_class = format!("mode-{mode_name}");
        self.window.add_css_class(&new_class);
        self.apply_mode(applied);
        self.last_mode_ = mode_name;
    }

    fn apply_mode(&mut self, mode: BarMode) {
        // Layer `BOTTOM`/`TOP`/`OVERLAY` → X11 stacking hints; `exclusive`
        // → `_NET_WM_STRUT*`; `passthrough` → empty input region; `visible`
        // → `hidden` + opacity.
        let passthrough = mode.passthrough;
        let visible = mode.visible;

        self.passthrough_ = passthrough;
        set_passthrough(&self.window, passthrough);
        self.set_visible_style(visible);

        apply_x11_dock(
            &self.window,
            self.position,
            self.width_,
            self.height_,
            self.configured_width_,
            self.configured_height_,
            self.margins_,
            mode.exclusive,
            mode.layer,
            &self.output,
        );
    }

    fn set_visible_style(&mut self, visible: bool) {
        self.visible = visible;
        if visible {
            self.window.remove_css_class("hidden");
            self.window.set_opacity(1.0);
        } else {
            self.window.add_css_class("hidden");
            self.window.set_opacity(0.0);
        }
    }

    pub fn set_visible(&mut self, visible: bool) {
        if visible {
            let mode = self
                .config
                .get("mode")
                .and_then(|v| v.as_str())
                .unwrap_or(MODE_DEFAULT)
                .to_string();
            self.set_mode(&mode);
        } else {
            self.set_mode(MODE_INVISIBLE);
        }
    }

    pub fn toggle(&mut self) {
        let v = self.visible;
        self.set_visible(!v);
    }

    pub fn show(&mut self) {
        self.set_visible(true);
    }

    pub fn hide(&mut self) {
        self.set_visible(false);
    }

    /// `Bar::handleSignal` — forward RT signals to every module.
    pub fn handle_signal(&mut self, signum: i32) {
        for module in self.modules_all.borrow().iter() {
            module.borrow_mut().refresh(signum);
        }
    }

    /// `Bar::getOnSigusr1Action` / `getOnSigusr2Action`.
    pub fn on_sigusr1_action(&self) -> KillSignalAction {
        self.on_sigusr1
    }
    pub fn on_sigusr2_action(&self) -> KillSignalAction {
        self.on_sigusr2
    }

    /// `Bar::toggleSuspend` — suspend/resume every `disable-on-sleep` module.
    pub fn toggle_suspend(&mut self, suspend: bool) {
        toggle_suspend_all(&self.modules_all, suspend);
    }

    pub fn render(&self) {
        self.window.queue_draw();
    }

    /// Updates the output geometry used for dock placement, struts and popup
    /// clamping when RandR/Wayland reports a resolution or position change.
    pub fn update_output(&mut self, output: WaybarOutput) {
        if self.output.name == output.name
            && self.output.width == output.width
            && self.output.height == output.height
            && self.output.x == output.x
            && self.output.y == output.y
            && self.output.root_width == output.root_width
            && self.output.root_height == output.root_height
        {
            return;
        }
        self.output = output;
        self.window.set_monitor_bounds(
            self.output.x,
            self.output.y,
            self.output.width.max(1) as u32,
            self.output.height.max(1) as u32,
        );
        let mode = self.current_mode();
        apply_x11_dock(
            &self.window,
            self.position,
            self.width_,
            self.height_,
            self.configured_width_,
            self.configured_height_,
            self.margins_,
            mode.exclusive,
            mode.layer,
            &self.output,
        );
        let width = self.window.width();
        let height = self.window.height();
        self.configure_global_offset(width, height);
    }

    /// `Bar::configureGlobalOffset` — real allocated size → root coordinates.
    pub fn configure_global_offset(&mut self, width: i32, height: i32) {
        let monitor_width = self.output.width.max(1);
        let monitor_height = self.output.height.max(1);
        let margins = self.margins_;
        let centered_x = if width + margins.left + margins.right >= monitor_width {
            margins.left
        } else {
            (monitor_width - width) / 2
        };
        let centered_y = if height + margins.top + margins.bottom >= monitor_height {
            margins.top
        } else {
            (monitor_height - height) / 2
        };
        let (x, y) = match self.position {
            Position::Bottom => (centered_x, monitor_height - height - margins.bottom),
            Position::Left => (margins.left, centered_y),
            Position::Right => (monitor_width - width - margins.right, centered_y),
            Position::Top => (centered_x, margins.top),
        };
        self.x_global = x + self.output.x;
        self.y_global = y + self.output.y;
        let window = self.window.clone();
        self.x11_hints().apply(&window);
        self.window.queue_draw();
    }

    /// `getModules`. Constructs modules from `modules-left/center/right`
    /// through `Factory`, with `format-alt` preprocessing + `hosts` filtering.
    pub fn load_modules(&mut self, factory: &mut crate::factory::Factory<'_>) {
        // `setupAltFormatKeyForModuleList` runs before construction.
        for key in ["modules-left", "modules-center", "modules-right"] {
            setup_alt_format_list(&mut self.config, key);
        }

        let left = module_list(&self.config, "modules-left");
        let center = module_list(&self.config, "modules-center");
        let right = module_list(&self.config, "modules-right");
        let no_center = json_bool(&self.config, "no-center", false);

        let mut loaded = Vec::new();
        for (names, section) in [
            (left, "modules-left"),
            (center, "modules-center"),
            (right, "modules-right"),
        ] {
            if section == "modules-center" && no_center {
                continue;
            }
            for name in names {
                // `config[ref]["hosts"]` filtering.
                if let Some(section) = self.config.get(&name) {
                    if section.get("hosts").is_some() && !valid_host(section) {
                        continue;
                    }
                }

                if name.starts_with("group/") && name.len() > 6 {
                    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        self.build_group(
                            &name,
                            factory,
                            self.orientation == crate::ui::Orientation::Vertical,
                        )
                    })) {
                        Ok(Ok(built)) => loaded.push(LoadedModule::Group {
                            built,
                            section: section.to_string(),
                        }),
                        Ok(Err(e)) => log::warn!("module {name}: {e}"),
                        Err(_) => log::warn!("module {name}: construction panicked"),
                    }
                    continue;
                }

                match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    factory.make_module(&name, section)
                })) {
                    Ok(Some(module)) => loaded.push(LoadedModule::Plain {
                        module,
                        section: section.to_string(),
                    }),
                    Ok(None) => log::warn!("module {name}: construction failed"),
                    Err(_) => log::warn!("module {name}: construction panicked"),
                }
            }
        }

        for item in loaded {
            match item {
                LoadedModule::Plain { module, section } => {
                    self.add_module(module, &section);
                }
                LoadedModule::Group { built, section } => {
                    let BuiltModule { module, children } = built;
                    let group_rc = self.register_module(module);
                    self.attach_registered_module(Rc::clone(&group_rc), &section);
                    self.install_group_children(group_rc, children);
                }
            }
        }

        // Upstream schedules one idle source draining the first pending
        // update of every module (including group children).
        let modules = Rc::clone(&self.modules_all);
        glib::idle_add_local_once(move || {
            for module in modules.borrow().iter() {
                let dp = module.borrow().base().dp.clone();
                dp.dispatch_pending();
            }
        });
    }

    /// Recursively registers group descendants (upstream supports groups
    /// nested inside groups) and hooks each child's update to its immediate
    /// parent group for `always-visible-class` visibility management.
    fn install_group_children(
        &mut self,
        group_rc: Rc<RefCell<Box<dyn IModule>>>,
        children: Vec<BuiltModule>,
    ) {
        for BuiltModule { module, children } in children {
            let child_rc = self.register_module(module);
            let widget = child_rc.borrow().widget().clone();
            let group_weak = Rc::downgrade(&group_rc);
            let widget_for_hook = widget.clone();
            child_rc.borrow_mut().base_mut().update_hook = Some(Rc::new(move || {
                if let Some(group) = group_weak.upgrade() {
                    if let Ok(mut guard) = group.try_borrow_mut() {
                        guard.manage_visibility(&widget_for_hook);
                    }
                }
            }));
            if !children.is_empty() {
                self.install_group_children(child_rc, children);
            }
        }
    }

    /// `group/*` construction with recursive child groups, matching upstream
    /// `Bar::getModules(factory, pos, group)`.
    fn build_group(
        &self,
        name: &str,
        factory: &mut crate::factory::Factory<'_>,
        parent_vertical: bool,
    ) -> anyhow::Result<BuiltModule> {
        let (group_name, id) = crate::factory::split_name_id(&name[6..]);
        let config = self
            .config
            .get(name)
            .cloned()
            .unwrap_or(serde_json::Value::Null);
        if config
            .get("modules")
            .and_then(serde_json::Value::as_array)
            .is_none()
        {
            log::warn!("Group definition '{name}' has not been found, group will be hidden");
        }
        let mut group = Group::new_owned(&group_name, &id, &config, parent_vertical);
        let child_vertical = group.box_.orientation() == crate::ui::Orientation::Vertical;

        let children = config
            .get("modules")
            .and_then(serde_json::Value::as_array)
            .cloned()
            .unwrap_or_default();
        let mut built_children = Vec::new();
        for child in children {
            let Some(child_name) = child.as_str() else {
                continue;
            };
            if let Some(section) = self.config.get(child_name) {
                if section.get("hosts").is_some() && !valid_host(section) {
                    continue;
                }
            }
            if child_name.starts_with("group/") && child_name.len() > 6 {
                match self.build_group(child_name, factory, child_vertical) {
                    Ok(built) => {
                        group.add_widget(built.module.widget());
                        built_children.push(built);
                    }
                    Err(e) => log::warn!("module {child_name}: {e}"),
                }
                continue;
            }
            match factory.make_module(child_name, name) {
                Some(module) => {
                    group.add_widget(module.widget());
                    built_children.push(BuiltModule {
                        module,
                        children: Vec::new(),
                    });
                }
                None => log::warn!("module {child_name}: construction failed"),
            }
        }
        Ok(BuiltModule {
            module: Box::new(group),
            children: built_children,
        })
    }

    pub fn add_module(&mut self, module: Box<dyn IModule>, section: &str) {
        let rc = self.register_module(module);
        self.attach_registered_module(rc, section);
    }

    fn attach_registered_module(&mut self, rc: Rc<RefCell<Box<dyn IModule>>>, section: &str) {
        let (expand, widget) = {
            let module = rc.borrow();
            (module.expand_enabled(), module.widget().clone())
        };
        match section {
            "modules-left" => {
                widget.set_hexpand(expand);
                widget.set_vexpand(expand);
                self.left.append(&widget);
                self.modules_left.push(rc);
            }
            "modules-center" => {
                widget.set_hexpand(expand);
                widget.set_vexpand(expand);
                self.center.append(&widget);
                self.modules_center.push(rc);
            }
            "modules-right" => {
                widget.set_hexpand(expand);
                widget.set_vexpand(expand);
                // Upstream reverses `modules_right_` and calls `pack_end` for
                // each in that order; GTK's pack_end stack yields the original
                // config order left-to-right (last config entry is rightmost).
                self.right.append(&widget);
                self.modules_right.push(rc);
            }
            _ => {}
        }
    }

    /// Wires events + dispatcher for a module without packing it into a
    /// column. Used for `group/*` children.
    pub fn register_module(&mut self, module: Box<dyn IModule>) -> Rc<RefCell<Box<dyn IModule>>> {
        let rc = Rc::new(RefCell::new(module));

        {
            let mut module = rc.borrow_mut();
            module.post_attach(Rc::downgrade(&rc));
            let base = module.base_mut();
            let enable_click = base.enable_click;
            let enable_scroll = base.enable_scroll;

            // `AModule::dp.connect([module]{ module->update(); })`. The slot
            // only carries an id; the main-thread registry resolves it.
            let id = module_registry::insert(Rc::clone(&rc));
            self.module_ids.push(id);
            base.dp.connect(move || {
                module_registry::update(id);
            });

            if enable_click {
                let weak = Rc::downgrade(&rc);
                base.event_box
                    .on_press(move |widget, button, n_press, x, y| {
                        let Some(module) = weak.upgrade() else {
                            return false;
                        };
                        let doc = module.borrow().base().event_box.doc();
                        let (x, y) = local_coords(widget, x, y);
                        let mut module = module.borrow_mut();
                        let event_type = match n_press {
                            2 => EventType::TwoButtonPress,
                            3 => EventType::ThreeButtonPress,
                            _ => EventType::ButtonPress,
                        };
                        crate::ui::with_current(doc, || {
                            dispatch_click(&mut **module, button, event_type, x, y)
                        })
                    });
                let weak = Rc::downgrade(&rc);
                base.event_box.on_release(move |widget, button, x, y| {
                    let Some(module) = weak.upgrade() else {
                        return;
                    };
                    let doc = module.borrow().base().event_box.doc();
                    let (x, y) = local_coords(widget, x, y);
                    let mut module = module.borrow_mut();
                    crate::ui::with_current(doc, || {
                        dispatch_click(&mut **module, button, EventType::ButtonRelease, x, y);
                    });
                });
            }

            if enable_scroll {
                let weak = Rc::downgrade(&rc);
                base.event_box.on_scroll(move |_widget, dx, dy, _x, _y| {
                    if let Some(module) = weak.upgrade() {
                        let doc = module.borrow().base().event_box.doc();
                        let smooth = dx.fract() != 0.0 || dy.fract() != 0.0;
                        return crate::ui::with_current(doc, || {
                            module.borrow_mut().handle_scroll(dx, dy, smooth)
                        });
                    }
                    false
                });
            }

            let weak = Rc::downgrade(&rc);
            base.event_box.on_enter(move |_widget| {
                if let Some(module) = weak.upgrade() {
                    let doc = module.borrow().base().event_box.doc();
                    crate::ui::with_current(doc, || {
                        module.borrow_mut().handle_mouse_enter();
                    });
                }
            });
            let weak = Rc::downgrade(&rc);
            base.event_box.on_leave(move |_widget| {
                if let Some(module) = weak.upgrade() {
                    let doc = module.borrow().base().event_box.doc();
                    crate::ui::with_current(doc, || {
                        module.borrow_mut().handle_mouse_leave();
                    });
                }
            });
        }

        self.modules_all.borrow_mut().push(Rc::clone(&rc));
        rc
    }
}

impl Drop for Bar {
    fn drop(&mut self) {
        for id in self.module_ids.drain(..) {
            module_registry::remove(id);
        }
        window_registry::remove(self.window_id);
    }
}

/// Mirrors `AModule::handleUserEvent` followed by `AModule::doAction`.
/// Returns whether the module handled the event (stopping propagation to
/// parent group drawers, as GTK signal handling does upstream).
fn dispatch_click(
    module: &mut dyn IModule,
    button: u32,
    event_type: EventType,
    x: f64,
    y: f64,
) -> bool {
    let event = ModuleEvent {
        button,
        event_type: Some(event_type),
        x,
        y,
        width: module.base().event_box.width(),
        height: module.base().event_box.height(),
    };
    let name = event_name(button, event_type).map(str::to_string);
    let action = name
        .as_deref()
        .and_then(|name| module.base().resolve_action(name))
        .map(str::to_string);
    let handled = match event_type {
        EventType::ButtonRelease => module.handle_release(event),
        _ => module.handle_toggle(event),
    };
    if let Some(action) = action {
        module.do_action(&action);
        return true;
    }
    handled
}

fn apply_mode_json(mode: &mut BarMode, value: &Value) {
    if let Some(layer) = value.get("layer").and_then(|v| v.as_str()) {
        mode.layer = match layer {
            "bottom" | "bot" => BarLayer::Bottom,
            "top" => BarLayer::Top,
            "overlay" => BarLayer::Overlay,
            "background" => BarLayer::Bottom,
            _ => mode.layer,
        };
    }
    if let Some(exclusive) = value.get("exclusive").and_then(|v| v.as_bool()) {
        mode.exclusive = exclusive;
    }
    if let Some(passthrough) = value.get("passthrough").and_then(|v| v.as_bool()) {
        mode.passthrough = passthrough;
    }
    if let Some(visible) = value.get("visible").and_then(|v| v.as_bool()) {
        mode.visible = visible;
    }
}

/// `setupAltFormatKeyForModule`. Converts a string `format-alt-click` into
/// the button number ALabel expects; missing/invalid values become `1`.
fn setup_alt_format_key(config: &mut Value, name: &str) {
    let has_alt = config
        .get(name)
        .map(|section| section.get("format-alt").is_some())
        .unwrap_or(false);
    if !has_alt {
        return;
    }
    let existing = config
        .get(name)
        .and_then(|section| section.get("format-alt-click"));
    // Already-normalized numeric values stay as configured so calling this
    // helper on both the bar config and the factory config is idempotent.
    let button = match existing {
        Some(Value::Number(number)) => number.as_u64().unwrap_or(1),
        Some(Value::String(click)) => match click.as_str() {
            "click-right" => 3,
            "click-middle" => 2,
            "click-backward" => 8,
            "click-forward" => 9,
            _ => 1,
        },
        _ => 1,
    };
    if let Some(section) = config.get_mut(name).and_then(Value::as_object_mut) {
        section.insert("format-alt-click".to_string(), Value::from(button));
    }
}

/// `setupAltFormatKeyForModuleList`. Group references are followed one level
/// into `config[ref]["modules"]`, matching upstream.
pub(crate) fn setup_alt_format_list(config: &mut Value, key: &str) {
    let Some(list) = config.get(key).and_then(Value::as_array).cloned() else {
        return;
    };
    for entry in list {
        let Some(name) = entry.as_str() else {
            continue;
        };
        if name.starts_with("group/") && name.len() > 6 {
            let children = config
                .get(name)
                .and_then(|section| section.get("modules"))
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            for child in children {
                if let Some(child) = child.as_str() {
                    setup_alt_format_key(config, child);
                }
            }
        } else {
            setup_alt_format_key(config, name);
        }
    }
}

fn module_list(config: &Value, key: &str) -> Vec<String> {
    match config.get(key) {
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(|v| v.as_str().map(str::to_string))
            .collect(),
        _ => Vec::new(),
    }
}

/// `setPassThrough`. Empty input region for passthrough; reset otherwise.
fn set_passthrough(window: &crate::ui::Window, passthrough: bool) {
    crate::x11_dock::set_input_passthrough(window, passthrough);
}

/// Converts surface coordinates delivered by the engine into widget-local
/// coordinates, matching GTK gesture coordinates.
fn local_coords(widget: &crate::ui::Widget, x: f64, y: f64) -> (f64, f64) {
    match widget.layout_rect() {
        Some(rect) => (x - f64::from(rect.x), y - f64::from(rect.y)),
        None => (x, y),
    }
}

/// `Bar::toggleSuspend` over the shared module list; also used by the
/// map/unmap handlers installed in `Bar::new`.
fn toggle_suspend_all(modules: &Rc<RefCell<Vec<Rc<RefCell<Box<dyn IModule>>>>>>, suspend: bool) {
    for module in modules.borrow().iter() {
        let mut module = module.borrow_mut();
        if !module.should_suspend() {
            continue;
        }
        if suspend {
            module.suspend();
        } else {
            module.resume();
        }
    }
}

/// Owned snapshot used to apply EWMH hints after the X11 surface exists.
#[derive(Clone)]
pub struct X11Hints {
    position: Position,
    width: i32,
    height: i32,
    configured_width: u32,
    configured_height: u32,
    margins: BarMargins,
    exclusive: bool,
    layer: BarLayer,
    output: WaybarOutput,
}

impl X11Hints {
    pub fn apply(&self, window: &crate::ui::Window) {
        apply_x11_dock(
            window,
            self.position,
            self.width,
            self.height,
            self.configured_width,
            self.configured_height,
            self.margins,
            self.exclusive,
            self.layer,
            &self.output,
        );
    }
}

impl Bar {
    pub fn x11_hints(&self) -> X11Hints {
        let exclusive = self
            .configured_modes
            .iter()
            .find(|(name, _)| name == &self.last_mode_)
            .map(|(_, mode)| mode.exclusive)
            .unwrap_or(true);
        X11Hints {
            position: self.position,
            width: self.width_,
            height: self.height_,
            configured_width: self.configured_width_,
            configured_height: self.configured_height_,
            margins: self.margins_,
            exclusive,
            layer: self.current_mode().layer,
            output: self.output.clone(),
        }
    }
}

/// X11 EWMH hints: `_NET_WM_WINDOW_TYPE_DOCK`, `_NET_WM_STRUT`,
/// `_NET_WM_STRUT_PARTIAL`, `_NET_WM_STATE`, `WM_NORMAL_HINTS`, `XConfigureWindow`.
fn apply_x11_dock(
    window: &crate::ui::Window,
    position: Position,
    width: i32,
    height: i32,
    configured_width: u32,
    configured_height: u32,
    margins: BarMargins,
    exclusive: bool,
    layer: BarLayer,
    output: &WaybarOutput,
) {
    let _ = MODULE_CLASS;
    crate::x11_dock::apply_dock_hints(
        window, position, width, height, margins, exclusive, layer, output,
    );
    // No-op for the X11 backend; the Wayland layer surface applies anchors,
    // margins, layer, exclusive zone and explicit sizes.
    let wayland_position = match position {
        Position::Top => WaylandPosition::Top,
        Position::Bottom => WaylandPosition::Bottom,
        Position::Left => WaylandPosition::Left,
        Position::Right => WaylandPosition::Right,
    };
    let wayland_layer = match layer {
        BarLayer::Bottom => WaylandLayer::Bottom,
        BarLayer::Top => WaylandLayer::Top,
        BarLayer::Overlay => WaylandLayer::Overlay,
    };
    window.configure_layer(&WaylandLayerConfig {
        position: wayland_position,
        margins: [margins.top, margins.right, margins.bottom, margins.left],
        width: configured_width,
        height: configured_height,
        exclusive,
        layer: wayland_layer,
        popup: false,
    });
}

/// Register a `Config`-aware constructor convenience.
pub fn from_config(
    config: &mut Config,
    output_name: &str,
    identifier: &str,
    width: i32,
    height: i32,
) -> Vec<Value> {
    config.get_output_configs(output_name, identifier, width, height)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn alt_format_key_setup_is_idempotent() {
        let mut config = json!({
            "modules-left": ["network", "group/g"],
            "network": {"format-alt": "B"},
            "group/g": {"modules": ["clock"]},
            "clock": {"format-alt": "C", "format-alt-click": "click-right"}
        });
        setup_alt_format_list(&mut config, "modules-left");
        assert_eq!(config["network"]["format-alt-click"], 1);
        assert_eq!(config["clock"]["format-alt-click"], 3);
        // A second pass (bar config after factory config) must keep values.
        setup_alt_format_list(&mut config, "modules-left");
        assert_eq!(config["network"]["format-alt-click"], 1);
        assert_eq!(config["clock"]["format-alt-click"], 3);
    }
}
