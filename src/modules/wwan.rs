// wwan.cpp — ModemManager modem state and signal quality over D-Bus.

use crate::ui::prelude::*;

use crate::a_label::ALabel;
use crate::a_module::{AModuleBase, IModule, ModuleEvent};
use crate::modules::start_periodic;
use crate::util::format::{format as format_args, ArgStore};
use crate::util::string::to_single_line;

const MM: &str = "org.freedesktop.ModemManager1";
const ROOT: &str = "/org/freedesktop/ModemManager1";
const MODEM_IFACE: &str = "org.freedesktop.ModemManager1.Modem";
const SIM_IFACE: &str = "org.freedesktop.ModemManager1.Sim";
const DEFAULT_FORMAT: &str = "{state}";

pub struct Wwan {
    pub label_base: ALabel,
    state_: String,
    _thread: crate::util::sleeper_thread::SleeperThread,
}

fn modem_state_display(state: i32) -> &'static str {
    match state {
        -1 => "Failed",
        0 => "Unknown",
        1 => "Initializing",
        2 => "Locked",
        3 => "Disabled",
        4 => "Disabling",
        5 => "Enabling",
        6 => "Enabled",
        7 => "Searching",
        8 => "Registered",
        9 => "Disconnecting",
        10 => "Connecting",
        11 => "Connected",
        _ => "Unknown",
    }
}

fn modem_state_format_string(state: i32) -> &'static str {
    match state {
        -1 => "failed",
        2 => "locked",
        3 => "disabled",
        6 => "enabled",
        7 => "searching",
        8 => "registered",
        11 => "connected",
        _ => "",
    }
}

fn power_state_display(state: u32) -> &'static str {
    match state {
        1 => "Off",
        2 => "Low",
        3 => "On",
        _ => "Unknown",
    }
}

fn preferred_mode_display(mode: u32) -> &'static str {
    match mode {
        1 => "CS",
        2 => "2G",
        4 => "3G",
        8 => "4G",
        16 => "5G",
        _ => "No Service",
    }
}

fn current_modes_display(allowed: u32) -> String {
    let mut parts: Vec<&str> = Vec::new();
    if allowed & 1 != 0 {
        parts.push("CS");
    }
    if allowed & 2 != 0 {
        parts.push("2G");
    }
    if allowed & 4 != 0 {
        parts.push("3G");
    }
    if allowed & 8 != 0 {
        parts.push("4G");
    }
    if allowed & 16 != 0 {
        parts.push("5G");
    }
    parts.join(" | ")
}

impl Wwan {
    pub fn new(id: &str, config: &serde_json::Value) -> Self {
        let label_base = ALabel::new(config, "wwan", id, DEFAULT_FORMAT, 5, false, false, false);
        let _thread = start_periodic(&label_base);
        Self {
            label_base,
            state_: String::new(),
            _thread,
        }
    }

    fn bus() -> Option<gio::DBusConnection> {
        gio::bus_get_sync(gio::BusType::System, None::<&gio::Cancellable>).ok()
    }

    fn modems(bus: &gio::DBusConnection) -> Vec<String> {
        let Some(reply) = bus
            .call_sync(
                Some(MM),
                ROOT,
                "org.freedesktop.DBus.ObjectManager",
                "GetManagedObjects",
                None::<&glib::Variant>,
                None,
                gio::DBusCallFlags::NONE,
                -1,
                None::<&gio::Cancellable>,
            )
            .ok()
        else {
            return Vec::new();
        };
        let objects = reply.child_value(0);
        let mut paths = Vec::new();
        for index in 0..objects.n_children() {
            let entry = objects.child_value(index);
            if entry.n_children() < 2 {
                continue;
            }
            let Some(path) = entry.child_value(0).get::<String>() else {
                continue;
            };
            if !path.contains("/Modem/") {
                continue;
            }
            let interfaces = entry.child_value(1);
            let has_modem = (0..interfaces.n_children()).any(|iface_index| {
                interfaces
                    .child_value(iface_index)
                    .child_value(0)
                    .get::<String>()
                    .as_deref()
                    == Some(MODEM_IFACE)
            });
            if has_modem {
                paths.push(path);
            }
        }
        paths
    }

    fn property(
        bus: &gio::DBusConnection,
        path: &str,
        iface: &str,
        key: &str,
    ) -> Option<glib::Variant> {
        let params = glib::Variant::tuple_from_iter([iface.to_variant(), key.to_variant()]);
        bus.call_sync(
            Some(MM),
            path,
            "org.freedesktop.DBus.Properties",
            "Get",
            Some(&params),
            None,
            gio::DBusCallFlags::NONE,
            -1,
            None::<&gio::Cancellable>,
        )
        .ok()
        .and_then(|reply| reply.child_value(0).get::<glib::Variant>())
    }

    fn string_property(bus: &gio::DBusConnection, path: &str, iface: &str, key: &str) -> String {
        Self::property(bus, path, iface, key)
            .and_then(|value| value.get::<String>())
            .unwrap_or_default()
    }

    pub fn update_inner(&mut self) {
        let config = self.label_base.base.config.clone();
        let Some(bus) = Self::bus() else {
            self.label_base.base.event_box.set_visible(false);
            return;
        };
        let paths = Self::modems(&bus);
        let configured_path = config.get("path").and_then(|v| v.as_str());
        let configured_imei = config.get("imei").and_then(|v| v.as_str());
        let mut selected_path = None;
        for path in paths {
            if let Some(wanted) = configured_path {
                if Self::string_property(&bus, &path, MODEM_IFACE, "Physdev") != wanted {
                    continue;
                }
            }
            if let Some(wanted) = configured_imei {
                if Self::string_property(&bus, &path, MODEM_IFACE, "EquipmentIdentifier") != wanted
                {
                    continue;
                }
            }
            selected_path = Some(path);
            break;
        }
        let Some(path) = selected_path else {
            self.label_base.base.event_box.set_visible(false);
            return;
        };

        let state: i32 = Self::property(&bus, &path, MODEM_IFACE, "State")
            .and_then(|value| value.get::<i32>())
            .unwrap_or(0);
        let hide_disconnected = config
            .get("hide-disconnected")
            .and_then(|v| v.as_bool())
            .unwrap_or(true);
        if hide_disconnected && state != 11 {
            self.label_base.base.event_box.set_visible(false);
            return;
        }
        self.label_base.base.event_box.set_visible(true);

        // ModemManager `SignalQuality` is `(ub)`: uint32 percentage + recent flag.
        let quality: i64 = Self::property(&bus, &path, MODEM_IFACE, "SignalQuality")
            .and_then(|value| value.child_value(0).get::<u32>())
            .map(|value| i64::from(value.min(100)))
            .unwrap_or(0);
        let imei = glib::markup_escape_text(&Self::string_property(
            &bus,
            &path,
            MODEM_IFACE,
            "EquipmentIdentifier",
        ))
        .to_string();
        let sim_path = Self::string_property(&bus, &path, MODEM_IFACE, "Sim");
        let operator = if sim_path.is_empty() || sim_path == "/" {
            "No SIM".to_string()
        } else {
            Self::string_property(&bus, &sim_path, SIM_IFACE, "OperatorName")
        };
        let operator = glib::markup_escape_text(&to_single_line(&operator)).to_string();
        let power_state = Self::property(&bus, &path, MODEM_IFACE, "PowerState")
            .and_then(|value| value.get::<u32>())
            .map(power_state_display)
            .unwrap_or("Unknown");
        let (allowed_modes, preferred_mode) =
            Self::property(&bus, &path, MODEM_IFACE, "CurrentModes")
                .map(|value| {
                    (
                        value.child_value(0).get::<u32>().unwrap_or(0),
                        value.child_value(1).get::<u32>().unwrap_or(0),
                    )
                })
                .unwrap_or((0, 0));
        let current_modes = current_modes_display(allowed_modes);
        let preferred_mode = preferred_mode_display(preferred_mode);

        let state_fmt = modem_state_format_string(state);
        let mut tooltip_format = String::new();
        if !self.label_base.alt {
            if !self.state_.is_empty() {
                self.label_base.label.remove_css_class(&self.state_);
            }
            let state_format_key = format!("format-{state_fmt}");
            self.label_base.default_format = config
                .get(&state_format_key)
                .and_then(|v| v.as_str())
                .or_else(|| config.get("format").and_then(|v| v.as_str()))
                .unwrap_or(DEFAULT_FORMAT)
                .to_string();
            let tooltip_key = format!("tooltip-format-{state_fmt}");
            if let Some(template) = config.get(&tooltip_key).and_then(|v| v.as_str()) {
                tooltip_format = template.to_string();
            }
            if !state_fmt.is_empty() {
                self.label_base.label.add_css_class(state_fmt);
            }
            self.label_base.format = self.label_base.default_format.clone();
            self.state_ = state_fmt.to_string();
        }
        let format = self.label_base.format.clone();

        let mut args = ArgStore::new();
        args.add("state", modem_state_display(state));
        args.add("current_modes", current_modes);
        args.add("preferred_mode", preferred_mode);
        args.add("signal_quality", quality);
        args.add("quality", quality);
        args.add(
            "icon",
            self.label_base
                .get_icon(quality.clamp(0, 100) as u16, "", 0),
        );
        args.add("power_state", power_state);
        args.add("imei", imei);
        args.add("operator_name", operator);
        let rendered = format_args(&format, &args);
        self.label_base.label.set_markup(&rendered);

        if self.label_base.base.tooltip_enabled() {
            if tooltip_format.is_empty() {
                if let Some(template) = config.get("tooltip-format").and_then(|v| v.as_str()) {
                    tooltip_format = template.to_string();
                }
            }
            if tooltip_format.is_empty() {
                self.label_base.set_tooltip_markup(&rendered);
            } else {
                let tooltip = format_args(&tooltip_format, &args);
                self.label_base.set_tooltip_markup(&tooltip);
            }
        }
        self.label_base.base.update();
    }
}

impl IModule for Wwan {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modem_state_and_mode_strings_match_modemmanager() {
        assert_eq!(modem_state_display(-1), "Failed");
        assert_eq!(modem_state_display(6), "Enabled");
        assert_eq!(modem_state_display(11), "Connected");
        assert_eq!(modem_state_format_string(11), "connected");
        assert_eq!(modem_state_format_string(10), "");
        assert_eq!(power_state_display(1), "Off");
        assert_eq!(power_state_display(2), "Low");
        assert_eq!(power_state_display(3), "On");
        assert_eq!(current_modes_display(1 | 4 | 16), "CS | 3G | 5G");
        assert_eq!(preferred_mode_display(8), "4G");
        assert_eq!(preferred_mode_display(0), "No Service");
    }
}
