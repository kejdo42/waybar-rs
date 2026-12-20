// bluetooth.cpp — BlueZ devices over D-Bus.

use std::collections::HashMap;

use crate::ui::prelude::*;

use crate::a_label::ALabel;
use crate::a_module::{AModuleBase, IModule, ModuleEvent};
use crate::modules::start_periodic;
use crate::util::format::{format as format_args, ArgStore};
use crate::util::rfkill::{Rfkill, RFKILL_TYPE_BLUETOOTH};
use crate::util::string::to_single_line;

const BLUEZ: &str = "org.bluez";
const ROOT: &str = "/";
const ADAPTER_IFACE: &str = "org.bluez.Adapter1";
const DEVICE_IFACE: &str = "org.bluez.Device1";
const BATTERY_IFACE: &str = "org.bluez.Battery1";

#[derive(Default)]
struct AdapterInfo {
    path: String,
    address: String,
    address_type: String,
    alias: String,
    powered: bool,
    discoverable: bool,
    discovering: bool,
    pairable: bool,
}

#[derive(Default, Clone)]
struct DeviceInfo {
    alias: String,
    address: String,
    address_type: String,
    adapter: String,
    battery: Option<u8>,
}

pub struct Bluetooth {
    pub label_base: ALabel,
    rfkill: Rfkill,
    _thread: crate::util::sleeper_thread::SleeperThread,
}

impl Bluetooth {
    pub fn new(id: &str, config: &serde_json::Value) -> Self {
        let label_base = ALabel::new(
            config,
            "bluetooth",
            id,
            " {status}",
            10,
            false,
            false,
            false,
        );
        let rfkill = Rfkill::new(RFKILL_TYPE_BLUETOOTH);
        let dp = label_base.base.dp.clone();
        rfkill.connect(move |_event| dp.emit());
        let _thread = start_periodic(&label_base);
        Self {
            label_base,
            rfkill,
            _thread,
        }
    }

    fn bus() -> Option<gio::DBusConnection> {
        gio::bus_get_sync(gio::BusType::System, None::<&gio::Cancellable>).ok()
    }

    fn object_paths(bus: &gio::DBusConnection) -> Vec<String> {
        bus.call_sync(
            Some(BLUEZ),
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
        .and_then(|reply| reply.child_value(0).get::<HashMap<String, glib::Variant>>())
        .map(|objects| objects.into_keys().collect())
        .unwrap_or_default()
    }

    fn property(
        bus: &gio::DBusConnection,
        path: &str,
        iface: &str,
        key: &str,
    ) -> Option<glib::Variant> {
        let params = glib::Variant::tuple_from_iter([iface.to_variant(), key.to_variant()]);
        bus.call_sync(
            Some(BLUEZ),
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

    fn string_property(
        bus: &gio::DBusConnection,
        path: &str,
        iface: &str,
        key: &str,
    ) -> Option<String> {
        Self::property(bus, path, iface, key).and_then(|v| v.get::<String>())
    }

    fn bool_property(bus: &gio::DBusConnection, path: &str, iface: &str, key: &str) -> bool {
        Self::property(bus, path, iface, key)
            .and_then(|v| v.get::<bool>())
            .unwrap_or(false)
    }

    fn u8_property(bus: &gio::DBusConnection, path: &str, iface: &str, key: &str) -> Option<u8> {
        Self::property(bus, path, iface, key).and_then(|v| v.get::<u8>())
    }

    fn adapter_info(bus: &gio::DBusConnection, path: &str) -> Option<AdapterInfo> {
        // Only paths actually implementing org.bluez.Adapter1 (querying a
        // non-adapter path returns an error, which we treat as absent).
        let powered =
            Self::property(bus, path, ADAPTER_IFACE, "Powered").and_then(|v| v.get::<bool>());
        let powered = powered?;
        Some(AdapterInfo {
            path: path.to_string(),
            address: Self::string_property(bus, path, ADAPTER_IFACE, "Address").unwrap_or_default(),
            address_type: Self::string_property(bus, path, ADAPTER_IFACE, "AddressType")
                .unwrap_or_default(),
            alias: Self::string_property(bus, path, ADAPTER_IFACE, "Alias").unwrap_or_default(),
            powered,
            discoverable: Self::bool_property(bus, path, ADAPTER_IFACE, "Discoverable"),
            discovering: Self::bool_property(bus, path, ADAPTER_IFACE, "Discovering"),
            pairable: Self::bool_property(bus, path, ADAPTER_IFACE, "Pairable"),
        })
    }

    fn device_info(bus: &gio::DBusConnection, path: &str) -> Option<DeviceInfo> {
        let connected =
            Self::property(bus, path, DEVICE_IFACE, "Connected").and_then(|v| v.get::<bool>())?;
        if !connected {
            return None;
        }
        let name = Self::string_property(bus, path, DEVICE_IFACE, "Name").unwrap_or_default();
        let alias =
            Self::string_property(bus, path, DEVICE_IFACE, "Alias").unwrap_or_else(|| name.clone());
        let address = Self::string_property(bus, path, DEVICE_IFACE, "Address").unwrap_or_default();
        let address_type =
            Self::string_property(bus, path, DEVICE_IFACE, "AddressType").unwrap_or_default();
        let mut adapter =
            Self::string_property(bus, path, DEVICE_IFACE, "Adapter").unwrap_or_default();
        if adapter.is_empty() {
            // Older BlueZ releases do not expose Device1.Adapter; the object
            // path still identifies the controller (`/org/bluez/hciX/dev_...`).
            adapter = path
                .rsplit_once("/dev_")
                .map(|(controller, _)| controller.to_string())
                .unwrap_or_default();
        }
        let battery = Self::u8_property(bus, path, BATTERY_IFACE, "Percentage").or_else(|| {
            Self::u8_property(bus, path, DEVICE_IFACE, "BatteryPercentage").or_else(|| {
                Self::u8_property(bus, &format!("{path}/battery"), BATTERY_IFACE, "Percentage")
            })
        });
        Some(DeviceInfo {
            alias,
            address,
            address_type,
            adapter,
            battery,
        })
    }

    pub fn update_inner(&mut self) {
        let Some(bus) = Self::bus() else {
            self.label_base.label.set_label("");
            return;
        };
        let config = self.label_base.base.config.clone();
        let paths = Self::object_paths(&bus);

        // Upstream selects the configured controller by alias (with
        // "controller-alias" taking precedence over "controller").
        let controller_alias_filter = config
            .get("controller-alias")
            .and_then(|v| v.as_str())
            .or_else(|| config.get("controller").and_then(|v| v.as_str()));
        let adapters: Vec<AdapterInfo> = paths
            .iter()
            .filter_map(|path| Self::adapter_info(&bus, path))
            .collect();
        let controller = match controller_alias_filter {
            Some(wanted) => adapters.iter().find(|a| a.alias == wanted),
            None => adapters.first(),
        };

        let mut devices: Vec<DeviceInfo> = Vec::new();
        if let Some(controller) = controller {
            for path in &paths {
                if path == &controller.path {
                    continue;
                }
                if let Some(device) = Self::device_info(&bus, path) {
                    if device.adapter == controller.path {
                        devices.push(device);
                    }
                }
            }
        }

        // `format-device-preference` picks the first matching device;
        // otherwise the last connected device (matching upstream back()).
        let preference: Vec<String> = config
            .get("format-device-preference")
            .and_then(|v| v.as_array())
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| item.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        let selected: Option<&DeviceInfo> = preference
            .iter()
            .find_map(|wanted| devices.iter().find(|d| &d.alias == wanted))
            .or_else(|| devices.last());
        let selected = selected.cloned().unwrap_or_default();

        let mut state = match controller {
            None => "no-controller",
            Some(c) if !c.powered => "off",
            Some(_) if !devices.is_empty() => "connected",
            Some(_) => "on",
        };
        let rfkill_disabled = self.rfkill.get_state();
        if rfkill_disabled {
            state = "disabled";
        }
        let battery_available = state == "connected" && selected.battery.is_some();
        let battery = selected.battery.unwrap_or(0) as i64;

        let rfkill_state = if rfkill_disabled {
            "disabled"
        } else {
            "enabled"
        };
        let icon = self.label_base.get_icon_with_alts(
            0,
            &[state.to_string(), rfkill_state.to_string()],
            0,
        );

        // CSS state classes.
        for class in [
            "connected",
            "on",
            "off",
            "disabled",
            "no-controller",
            "discoverable",
            "discovering",
            "pairable",
        ] {
            self.label_base.label.remove_css_class(class);
        }
        self.label_base.label.add_css_class(state);
        if let Some(c) = controller {
            if c.discoverable {
                self.label_base.label.add_css_class("discoverable");
            }
            if c.discovering {
                self.label_base.label.add_css_class("discovering");
            }
            if c.pairable {
                self.label_base.label.add_css_class("pairable");
            }
        }

        let format_connected_battery = config
            .get("format-connected-battery")
            .and_then(|v| v.as_str());
        let mut icon_label = icon.clone();
        let mut icon_tooltip = icon.clone();
        if !self.label_base.alt {
            let chosen = if battery_available && format_connected_battery.is_some() {
                format_connected_battery.unwrap_or_default().to_string()
            } else if let Some(f) = config
                .get(format!("format-{state}"))
                .and_then(|v| v.as_str())
            {
                f.to_string()
            } else if let Some(f) = config.get("format").and_then(|v| v.as_str()) {
                f.to_string()
            } else {
                self.label_base.default_format.clone()
            };
            self.label_base.format = chosen;
            if battery_available && format_connected_battery.is_some() {
                icon_label = self.label_base.get_icon(battery as u16, "", 0);
            }
        }
        let format_string = self.label_base.format.clone();
        let tooltip_connected_battery = config
            .get("tooltip-format-connected-battery")
            .and_then(|v| v.as_str());
        if battery_available && tooltip_connected_battery.is_some() {
            icon_tooltip = self.label_base.get_icon(battery as u16, "", 0);
        }

        let controller_address = controller
            .map(|c| c.address.clone())
            .unwrap_or_else(|| "null".to_string());
        let controller_address_type = controller
            .map(|c| c.address_type.clone())
            .unwrap_or_else(|| "null".to_string());
        let controller_alias = controller
            .map(|c| glib::markup_escape_text(&to_single_line(&c.alias)).to_string())
            .unwrap_or_else(|| "null".to_string());
        let device_alias = glib::markup_escape_text(&to_single_line(&selected.alias)).to_string();

        let mut args = ArgStore::new();
        args.add("status", state);
        args.add("num_connections", devices.len());
        args.add("controller_address", controller_address.clone());
        args.add("controller_address_type", controller_address_type.clone());
        args.add("controller_alias", controller_alias.clone());
        args.add("device_address", selected.address.clone());
        args.add("device_address_type", selected.address_type.clone());
        args.add("device_alias", device_alias.clone());
        args.add("icon", icon_label.clone());
        args.add("device_battery_percentage", battery);
        args.add("device_battery_percentage_peripheral", 0i64);

        // Enumerated connected devices for tooltips.
        let enumerate_format = config
            .get("tooltip-format-enumerate-connected-battery")
            .and_then(|v| v.as_str())
            .filter(|_| devices.iter().any(|d| d.battery.is_some()))
            .or_else(|| {
                config
                    .get("tooltip-format-enumerate-connected")
                    .and_then(|v| v.as_str())
            });
        let mut enumerate_parts: Vec<String> = Vec::new();
        if let Some(template) = enumerate_format {
            let battery_template = config
                .get("tooltip-format-enumerate-connected-battery")
                .and_then(|v| v.as_str());
            for device in &devices {
                let use_battery = device.battery.is_some() && battery_template.is_some();
                let template = if use_battery {
                    battery_template.unwrap_or(template)
                } else if config.get("tooltip-format-enumerate-connected").is_some() {
                    config
                        .get("tooltip-format-enumerate-connected")
                        .and_then(|v| v.as_str())
                        .unwrap_or(template)
                } else {
                    continue;
                };
                let dev_alias =
                    glib::markup_escape_text(&to_single_line(&device.alias)).to_string();
                let dev_icon = if use_battery {
                    self.label_base
                        .get_icon(device.battery.unwrap_or(0) as u16, "", 0)
                } else {
                    String::new()
                };
                let mut eargs = ArgStore::new();
                eargs.add("device_address", device.address.clone());
                eargs.add("device_address_type", device.address_type.clone());
                eargs.add("device_alias", dev_alias);
                eargs.add("icon", dev_icon);
                eargs.add(
                    "device_battery_percentage",
                    i64::from(device.battery.unwrap_or(0)),
                );
                eargs.add("device_battery_percentage_peripheral", 0i64);
                eargs.add("status", state);
                eargs.add("num_connections", devices.len());
                eargs.add("controller_address", controller_address.clone());
                eargs.add("controller_address_type", controller_address_type.clone());
                eargs.add("controller_alias", controller_alias.clone());
                enumerate_parts.push(format_args(template, &eargs));
            }
        }
        let device_enumerate = enumerate_parts.join("\n");
        args.add("device_enumerate", device_enumerate);

        if format_string.is_empty() {
            self.label_base.base.event_box.set_visible(false);
        } else {
            self.label_base.base.event_box.set_visible(true);
            let rendered = format_args(&format_string, &args);
            self.label_base.label.set_markup(&rendered);
        }

        if self.label_base.base.tooltip_enabled() {
            let tooltip_template = if battery_available && tooltip_connected_battery.is_some() {
                tooltip_connected_battery.map(str::to_string)
            } else if let Some(f) = config
                .get(format!("tooltip-format-{state}"))
                .and_then(|v| v.as_str())
            {
                Some(f.to_string())
            } else {
                config
                    .get("tooltip-format")
                    .and_then(|v| v.as_str())
                    .map(str::to_string)
            };
            if let Some(template) = tooltip_template {
                let mut targs = args.clone();
                targs.add("icon", icon_tooltip);
                let tooltip = format_args(&template, &targs);
                self.label_base.set_tooltip_markup(&tooltip);
            } else {
                self.label_base.set_tooltip_markup("");
            }
        }
        self.label_base.base.update();
    }
}

impl IModule for Bluetooth {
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
