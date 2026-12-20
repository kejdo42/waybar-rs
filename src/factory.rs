// factory.cpp / factory.hpp — module registry.
//
// GTK4 + X11 registry. X11-compatible modules are registered; Wayland-only
// module names are listed but construct nothing until an X11 replacement
// exists. Wayland module names map to X11 implementations where an equivalent
// exists.

use serde_json::Value;

use crate::a_module::IModule;
use crate::bar::Bar;

/// Split `name` at the first `#`. Returns `(ref, id)`; `id=""` if no `#`.
pub fn split_name_id(name: &str) -> (String, String) {
    match name.find('#') {
        Some(hash_pos) => (
            name[..hash_pos].to_string(),
            name[hash_pos + 1..].to_string(),
        ),
        None => (name.to_string(), String::new()),
    }
}

/// X11-compatible keys (intrinsic; no inherent Wayland protocol/compositor
/// dependency). Prefix keys shown as patterns. `group/` is handled by `Bar`.
pub const X11_COMPATIBLE_MODULES: [&str; 38] = [
    "backlight",
    "backlight/slider",
    "battery",
    "bluetooth",
    "cava",
    "cffi/", // `cffi/<name>`
    "clock",
    "cpu",
    "cpu_frequency",
    "cpu_graph",
    "cpu_usage",
    "custom/",       // `custom/<name>`
    "custom-graph/", // `custom-graph/<name>`
    "disk",
    "gamemode",
    "gps",
    "idle_inhibitor",
    "image",
    "inhibitor",
    "jack",
    "keyboard-state",
    "load",
    "memory",
    "mpd",
    "mpris",
    "network",
    "power-profiles-daemon",
    "privacy",
    "pulseaudio",
    "pulseaudio/slider",
    "sndio",
    "systemd-failed-units",
    "temperature",
    "tray",
    "upower",
    "user",
    "wireplumber",
    "wwan",
];

/// Wayland-only keys upstream. The native Hyprland modules listed here are
/// dispatched by explicit factory arms; the remaining entries are disabled
/// unless a native replacement is implemented. Kept for registry parity.
pub const WAYLAND_ONLY_MODULES: [&str; 31] = [
    "sway/mode",
    "sway/workspaces",
    "sway/window",
    "sway/language",
    "sway/scratchpad",
    "wlr/taskbar",
    "ext/workspaces",
    "river/mode",
    "river/tags",
    "river/window",
    "river/layout",
    "dwl/tags",
    "dwl/window",
    "hyprland/window",
    "hyprland/windowcount",
    "hyprland/language",
    "hyprland/submap",
    "hyprland/workspaces",
    "niri/language",
    "niri/window",
    "niri/workspaces",
    "mango/window",
    "mango/workspaces",
    "mango/language",
    "mango/keymode",
    "mango/layout",
    "umbriel/window",
    "umbriel/workspaces",
    "umbriel/layout",
    "wayfire/window",
    "wayfire/workspaces",
];

/// Every registered name (prefix keys shown as `x/`-prefixed patterns), for
/// `factory` tests + X11 registry printing. `group/` handled in `bar`.
pub fn registered_modules() -> Vec<&'static str> {
    let mut list = Vec::new();
    list.extend_from_slice(&X11_COMPATIBLE_MODULES);
    list.extend_from_slice(&WAYLAND_ONLY_MODULES);
    list
}

/// Total registered keys in upstream Factory == 69 (66 exact + 3 prefix;
/// `group/` is in Bar). We expose which keys are known.
pub fn is_registered(ref_: &str) -> bool {
    if ref_.starts_with("custom/") && ref_.len() > 7 {
        return true;
    }
    if ref_.starts_with("custom-graph/") && ref_.len() > 13 {
        return true;
    }
    if ref_.starts_with("cffi/") && ref_.len() > 5 {
        return true;
    }
    if ref_.starts_with("group/") && ref_.len() > 6 {
        return true;
    }
    let exact: &[&str] = &[
        "battery",
        "gamemode",
        "upower",
        "privacy",
        "mpris",
        "idle_inhibitor",
        "memory",
        "cpu",
        "cpu_graph",
        "cpu_frequency",
        "cpu_usage",
        "load",
        "clock",
        "user",
        "disk",
        "image",
        "tray",
        "network",
        "backlight",
        "backlight/slider",
        "keyboard-state",
        "pulseaudio",
        "pulseaudio/slider",
        "mpd",
        "sndio",
        "bluetooth",
        "power-profiles-daemon",
        "inhibitor",
        "jack",
        "wireplumber",
        "cava",
        "systemd-failed-units",
        "gps",
        "wwan",
        "temperature",
        // Wayland-only keys recognized but constructing nothing.
        "sway/mode",
        "sway/workspaces",
        "sway/window",
        "sway/language",
        "sway/scratchpad",
        "wlr/taskbar",
        "ext/workspaces",
        "river/mode",
        "river/tags",
        "river/window",
        "river/layout",
        "dwl/tags",
        "dwl/window",
        "hyprland/window",
        "hyprland/windowcount",
        "hyprland/language",
        "hyprland/submap",
        "hyprland/workspaces",
        "niri/language",
        "niri/window",
        "niri/workspaces",
        "mango/window",
        "mango/workspaces",
        "mango/language",
        "mango/keymode",
        "mango/layout",
        "umbriel/window",
        "umbriel/workspaces",
        "umbriel/layout",
        "wayfire/window",
        "wayfire/workspaces",
    ];
    exact.contains(&ref_)
}

/// Wayland names that map to native X11 modules on this target.
pub const X11_WORKSPACE_ALIASES: &[&str] = &[
    "workspaces",
    "wlr/workspaces",
    "sway/workspaces",
    "hyprland/workspaces",
    "niri/workspaces",
    "mango/workspaces",
    "river/tags",
    "dwl/tags",
    "wayfire/workspaces",
    "umbriel/workspaces",
    "ext/workspaces",
];

pub const X11_WINDOW_ALIASES: &[&str] = &[
    "window",
    "sway/window",
    "hyprland/window",
    "niri/window",
    "mango/window",
    "river/window",
    "dwl/window",
    "wayfire/window",
    "umbriel/window",
];

pub const X11_KEYBOARD_ALIASES: &[&str] = &[
    "keyboard-state",
    "sway/language",
    "hyprland/language",
    "niri/language",
    "mango/language",
];

pub const NO_X11_ANALOG: &[&str] = &[
    "sway/mode",
    "sway/scratchpad",
    "mango/keymode",
    "mango/layout",
    "river/mode",
    "river/layout",
    "umbriel/layout",
    "sway/bar",
];

pub struct Factory<'a> {
    /// Snapshot of the bar output name; cloning it here keeps `Factory`
    /// independent of the `&Bar` borrow so `Bar::load_modules` can mutate
    /// the bar while the factory is alive.
    output_name: String,
    window: crate::ui::Window,
    vertical: bool,
    config_: &'a Value,
}

impl<'a> Factory<'a> {
    pub fn new(bar: &Bar, config: &'a Value) -> Self {
        Self {
            output_name: bar.output.name.clone(),
            window: bar.window.clone(),
            vertical: bar.orientation == crate::ui::Orientation::Vertical,
            config_: config,
        }
    }

    /// `makeModule`. Construction dispatch; modules are added per phase. An
    /// unimplemented registered name returns `None` rather than panicking;
    /// callers log + disable, matching Bar's per-module error handling.
    pub fn make_module(&mut self, name: &str, pos: &str) -> Option<Box<dyn IModule>> {
        let _ = pos;
        let (ref_, id) = split_name_id(name);
        let cfg = self.config_.get(name).cloned().unwrap_or(Value::Null);

        match ref_.as_str() {
            // Phase 4.
            "clock" => Some(Box::new(crate::modules::clock::Clock::new(&id, &cfg))),
            "battery" => Some(Box::new(crate::modules::battery::Battery::new(
                &id,
                &cfg,
                self.window.clone(),
            ))),

            "bluetooth" => Some(Box::new(crate::modules::bluetooth::Bluetooth::new(
                &id, &cfg,
            ))),
            "power-profiles-daemon" => Some(Box::new(
                crate::modules::power_profiles_daemon::PowerProfilesDaemon::new(&id, &cfg),
            )),
            "systemd-failed-units" => Some(Box::new(
                crate::modules::systemd_failed_units::SystemdFailedUnits::new(&id, &cfg),
            )),
            "upower" => Some(Box::new(crate::modules::upower::Upower::new(&id, &cfg))),

            "backlight" => match crate::modules::backlight::Backlight::new(&id, &cfg) {
                Ok(module) => Some(Box::new(module)),
                Err(e) => {
                    log::warn!("module backlight: {e}");
                    None
                }
            },

            "backlight/slider" => {
                match crate::modules::backlight_slider::BacklightSlider::new(&id, &cfg) {
                    Ok(module) => Some(Box::new(module)),
                    Err(e) => {
                        log::warn!("module backlight/slider: {e}");
                        None
                    }
                }
            }
            "cpu" => Some(Box::new(crate::modules::cpu::Cpu::new(&id, &cfg))),
            "cpu_frequency" => Some(Box::new(crate::modules::cpu_frequency::CpuFrequency::new(
                &id, &cfg,
            ))),
            "cpu_graph" => Some(Box::new(crate::modules::cpu_graph::CpuGraph::new(
                &id, &cfg,
            ))),
            "cpu_usage" => Some(Box::new(crate::modules::cpu_usage::CpuUsage::new(
                &id, &cfg,
            ))),
            "disk" => Some(Box::new(crate::modules::disk::Disk::new(&id, &cfg))),
            "gps" => Some(Box::new(crate::modules::gps::Gps::new(&id, &cfg))),
            "jack" => Some(Box::new(crate::modules::jack::Jack::new(&id, &cfg))),
            "gamemode" => match crate::modules::gamemode::Gamemode::new(&id, &cfg) {
                Ok(module) => Some(Box::new(module)),
                Err(e) => {
                    log::warn!("module gamemode: {e}");
                    None
                }
            },
            "keyboard-state" => {
                match crate::modules::keyboard_state::KeyboardState::new(&id, self.vertical, &cfg) {
                    Ok(module) => Some(Box::new(module)),
                    Err(e) => {
                        log::warn!("module keyboard-state: {e}");
                        None
                    }
                }
            }
            "idle_inhibitor" => Some(Box::new(
                crate::modules::idle_inhibitor::IdleInhibitor::new(&id, &cfg),
            )),
            "image" => Some(Box::new(crate::modules::image::Image::new(&id, &cfg))),
            "inhibitor" => match crate::modules::inhibitor::Inhibitor::new(&id, &cfg) {
                Ok(module) => Some(Box::new(module)),
                Err(e) => {
                    log::warn!("module inhibitor: {e}");
                    None
                }
            },
            "sndio" => Some(Box::new(crate::modules::sndio::Sndio::new(&id, &cfg))),
            "cava" => Some(Box::new(crate::modules::cava::Cava::new(&id, &cfg))),
            "tray" => Some(Box::new(crate::modules::sni::Tray::new(&id, &cfg))),
            "wlr/taskbar" => Some(Box::new(crate::modules::wlr::taskbar::WlrTaskbar::new(
                &id,
                &cfg,
                self.vertical,
            ))),
            "windowcount" => Some(Box::new(crate::x11::windowcount::WindowCount::new(
                &id, &cfg,
            ))),
            "hyprland/windowcount" => Some(Box::new(
                crate::modules::hyprland::windowcount::WindowCount::new(
                    &id,
                    &cfg,
                    &self.output_name,
                ),
            )),
            "hyprland/window" => Some(Box::new(crate::modules::hyprland::window::Window::new(
                &id,
                &cfg,
                &self.output_name,
            ))),
            "hyprland/language" => Some(Box::new(
                crate::modules::hyprland::language::Language::new(&id, &cfg),
            )),
            "hyprland/workspaces" => {
                let output_name = self.output_name.clone();
                Some(Box::new(
                    crate::modules::hyprland::workspaces::Workspaces::new(
                        &id,
                        &cfg,
                        self.vertical,
                        &output_name,
                    ),
                ))
            }
            "load" => Some(Box::new(crate::modules::load::Load::new(&id, &cfg))),
            "privacy" => {
                let orientation = if self.vertical {
                    crate::ui::Orientation::Vertical
                } else {
                    crate::ui::Orientation::Horizontal
                };
                match crate::modules::privacy::Privacy::new(&id, &cfg, orientation, pos) {
                    Ok(module) => Some(Box::new(module)),
                    Err(e) => {
                        log::warn!("module privacy: {e}");
                        None
                    }
                }
            }
            "pulseaudio" => match crate::modules::pulseaudio::Pulseaudio::new(&id, &cfg) {
                Ok(module) => Some(Box::new(module)),
                Err(e) => {
                    log::warn!("module pulseaudio: {e}");
                    None
                }
            },
            "pulseaudio/slider" => {
                match crate::modules::pulseaudio_slider::PulseaudioSlider::new(&id, &cfg) {
                    Ok(module) => Some(Box::new(module)),
                    Err(e) => {
                        log::warn!("module pulseaudio/slider: {e}");
                        None
                    }
                }
            }
            "memory" => Some(Box::new(crate::modules::memory::Memory::new(&id, &cfg))),
            "mpd" => Some(Box::new(crate::modules::mpd::Mpd::new(&id, &cfg))),
            "mpris" => Some(Box::new(crate::modules::mpris::Mpris::new(&id, &cfg))),
            "network" => Some(Box::new(crate::modules::network::Network::new(&id, &cfg))),
            "temperature" => Some(Box::new(crate::modules::temperature::Temperature::new(
                &id, &cfg,
            ))),
            "user" => Some(Box::new(crate::modules::user::User::new(&id, &cfg))),
            "wireplumber" => match crate::modules::wireplumber::Wireplumber::new(&id, &cfg) {
                Ok(module) => Some(Box::new(module)),
                Err(e) => {
                    log::warn!("module wireplumber: {e}");
                    None
                }
            },
            "wwan" => Some(Box::new(crate::modules::wwan::Wwan::new(&id, &cfg))),
            "hyprland/submap" => Some(Box::new(
                crate::modules::hyprland::submap::HyprlandSubmap::new(&id, &cfg),
            )),
            _ if ref_.starts_with("cffi/") && ref_.len() > 5 => {
                let cffi = crate::modules::cffi::Cffi::from_config(&ref_, &cfg);
                log::warn!(
                    "module {ref_}: CFFI libraries expose GTK3 widgets and cannot be embedded in a GTK4 bar; module_path '{}' is not loaded",
                    cffi.module_path
                );
                Some(Box::new(crate::a_module::DisabledModule::new(
                    &ref_, &id, &cfg,
                )))
            }
            _ if ref_.starts_with("custom/") && ref_.len() > 7 => {
                let custom_name = ref_.trim_start_matches("custom/").to_string();
                let output_name = self.output_name.clone();
                Some(Box::new(crate::modules::custom::Custom::new(
                    &custom_name,
                    &id,
                    &cfg,
                    &output_name,
                )))
            }
            _ if ref_.starts_with("custom-graph/") && ref_.len() > 13 => {
                let custom_name = ref_.trim_start_matches("custom-graph/").to_string();
                let output_name = self.output_name.clone();
                Some(Box::new(crate::modules::custom_graph::CustomGraph::new(
                    &custom_name,
                    &id,
                    &cfg,
                    &output_name,
                )))
            }
            // Wayland-only names map to X11 equivalents on the X11 target;
            // modules without an analog are constructed but disabled with a
            // warning.
            _ if X11_WORKSPACE_ALIASES.contains(&ref_.as_str()) => {
                let output_name = self.output_name.clone();
                Some(Box::new(crate::x11::workspaces::Workspaces::new(
                    &id,
                    &cfg,
                    self.vertical,
                    &output_name,
                    &ref_,
                )))
            }
            _ if X11_WINDOW_ALIASES.contains(&ref_.as_str()) => {
                Some(Box::new(crate::x11::window::Window::new(&id, &cfg)))
            }
            _ if X11_KEYBOARD_ALIASES.contains(&ref_.as_str()) => Some(Box::new(
                crate::x11::keyboard::Keyboard::new(&id, &cfg, &ref_),
            )),
            _ if NO_X11_ANALOG.contains(&ref_.as_str()) => Some(Box::new(
                crate::a_module::DisabledModule::new(&ref_, &id, &cfg),
            )),
            _ => {
                log::warn!("Unknown module: {name}");
                None
            }
        }
    }
}
