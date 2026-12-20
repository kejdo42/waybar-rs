// upower.cpp — UPower devices via D-Bus.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use crate::ui::prelude::*;

use crate::a_icon_label::AIconLabel;
use crate::a_module::{AModuleBase, IModule, ModuleEvent};
use crate::util::format::{format as format_args, ArgStore};
use crate::util::gtk_icon::DefaultGtkIconThemeWrapper;
use crate::util::string::to_single_line;

const UPOWER: &str = "org.freedesktop.UPower";
const UPOWER_PATH: &str = "/org/freedesktop/UPower";
const DEVICE_IFACE: &str = "org.freedesktop.UPower.Device";
const DISPLAY_DEVICE_PATH: &str = "/org/freedesktop/UPower/devices/DisplayDevice";
const NO_BATTERY: &str = "battery-missing-symbolic";

fn system_bus() -> Option<gio::DBusConnection> {
    gio::bus_get_sync(gio::BusType::System, None::<&gio::Cancellable>).ok()
}

fn parse_properties_reply(reply: &glib::Variant) -> Option<glib::VariantDict> {
    // `GetAll` returns `(a{sv})`; child 0 is already the dictionary, not a
    // `v`-boxed variant (calling `get::<Variant>()` here trips
    // `g_variant_get_variant`'s type assertion).
    let asv = reply.child_value(0);
    if asv.type_().as_str() != "a{sv}" {
        return None;
    }
    Some(glib::VariantDict::new(Some(&asv)))
}

fn properties(bus: &gio::DBusConnection, path: &str, iface: &str) -> Option<glib::VariantDict> {
    let params = glib::Variant::tuple_from_iter([iface.to_variant()]);
    let reply = bus
        .call_sync(
            Some(UPOWER),
            path,
            "org.freedesktop.DBus.Properties",
            "GetAll",
            Some(&params),
            None,
            gio::DBusCallFlags::NONE,
            2000,
            None::<&gio::Cancellable>,
        )
        .ok()?;
    parse_properties_reply(&reply)
}

fn device_status(state: u32) -> &'static str {
    match state {
        1 | 5 => "charging",
        2 | 6 => "discharging",
        4 => "full",
        3 => "empty",
        _ => "unknown-status",
    }
}

fn device_kind_icon(kind: u32) -> &'static str {
    match kind {
        1 => "ac-adapter-symbolic",
        2 => "battery-symbolic",
        3 => "uninterruptible-power-supply-symbolic",
        4 => "video-display-symbolic",
        5 => "input-mouse-symbolic",
        6 => "input-keyboard-symbolic",
        7 => "pda-symbolic",
        8 => "phone-symbolic",
        9 => "multimedia-player-symbolic",
        10 => "computer-apple-ipad-symbolic",
        11 => "computer-symbolic",
        12 => "input-gaming-symbolic",
        13 => "input-tablet-symbolic",
        14 => "input-touchpad-symbolic",
        15 => "modem-symbolic",
        16 => "network-wired-symbolic",
        17 => "audio-headset-symbolic",
        18 => "audio-headphones-symbolic",
        19 | 20 => "audio-speakers-symbolic",
        21 => "camera-web-symbolic",
        22 => "printer-symbolic",
        23 => "scanner-symbolic",
        24 => "camera-photo-symbolic",
        25 => "bluetooth-active-symbolic",
        26..=28 => "battery-symbolic",
        _ => "battery-symbolic",
    }
}

/// `secondsToString` from upstream upower.cpp.
fn seconds_to_string(seconds: i64) -> String {
    if seconds <= 0 {
        return String::new();
    }
    let days = seconds / 86_400;
    let hours = (seconds % 86_400) / 3_600;
    let minutes = (seconds % 3_600) / 60;
    if days > 0 {
        format!("{days}d {hours}h {minutes}min")
    } else if hours > 0 {
        format!("{hours}h {minutes}min")
    } else if minutes > 0 {
        format!("{minutes}min")
    } else {
        String::new()
    }
}

#[derive(Clone, Default)]
struct UpDeviceInfo {
    kind: u32,
    state: u32,
    percentage: f64,
    time_to_empty: i64,
    time_to_full: i64,
    temperature: f64,
    icon_name: String,
    native_path: String,
    model: String,
}

impl UpDeviceInfo {
    fn from_props(dict: &glib::VariantDict) -> Self {
        Self {
            // UPower's D-Bus interface names the kind property "Type".
            kind: dict
                .lookup::<u32>("Type")
                .ok()
                .flatten()
                .or_else(|| dict.lookup::<u32>("Kind").ok().flatten())
                .unwrap_or(0),
            state: dict.lookup("State").ok().flatten().unwrap_or(0),
            percentage: dict.lookup("Percentage").ok().flatten().unwrap_or(0.0),
            time_to_empty: dict.lookup("TimeToEmpty").ok().flatten().unwrap_or(0),
            time_to_full: dict.lookup("TimeToFull").ok().flatten().unwrap_or(0),
            temperature: dict.lookup("Temperature").ok().flatten().unwrap_or(0.0),
            icon_name: dict.lookup("IconName").ok().flatten().unwrap_or_default(),
            native_path: dict.lookup("NativePath").ok().flatten().unwrap_or_default(),
            model: dict.lookup("Model").ok().flatten().unwrap_or_default(),
        }
    }

    fn is_valid(&self) -> bool {
        self.kind != 0 && self.kind != 1
    }

    fn time_string(&self) -> String {
        match self.state {
            1 | 5 => seconds_to_string(self.time_to_full),
            2 | 6 => seconds_to_string(self.time_to_empty),
            _ => String::new(),
        }
    }

    fn format(&self, template: &str) -> String {
        let mut temp_args = ArgStore::new();
        temp_args.add("temperature", self.temperature);
        let temperature = format_args("{temperature:-.2g}C", &temp_args);

        let mut args = ArgStore::new();
        args.add("percentage", format!("{}%", self.percentage.round() as i64));
        args.add("time", self.time_string());
        args.add("temperature", temperature);
        args.add(
            "model",
            glib::markup_escape_text(&to_single_line(&self.model)).to_string(),
        );
        args.add(
            "native-path",
            glib::markup_escape_text(&self.native_path).to_string(),
        );
        format_args(template, &args)
    }
}

struct NameWatcher(Option<Box<dyn FnOnce()>>);

impl Drop for NameWatcher {
    fn drop(&mut self) {
        if let Some(cleanup) = self.0.take() {
            cleanup();
        }
    }
}

struct DbusSubscriptions {
    connection: gio::DBusConnection,
    ids: Vec<gio::SignalSubscriptionId>,
}

impl Drop for DbusSubscriptions {
    fn drop(&mut self) {
        for id in self.ids.drain(..) {
            self.connection.signal_unsubscribe(id);
        }
    }
}

pub struct Upower {
    pub icon_label: AIconLabel,
    show_icon: bool,
    hide_if_empty: bool,
    icon_size: i32,
    tooltip_spacing: i32,
    tooltip_format: String,
    tooltip_box: crate::ui::Box,
    devices: Vec<UpDeviceInfo>,
    native_path: String,
    model: String,
    last_status: String,
    up_running: Arc<AtomicBool>,
    sleeping: Arc<AtomicBool>,
    _watcher: NameWatcher,
    _subscriptions: Option<DbusSubscriptions>,
}

impl Upower {
    pub fn new(id: &str, config: &serde_json::Value) -> Self {
        let icon_label = AIconLabel::new(config, "upower", id, "{percentage}", 0, true, true, true);
        icon_label.box_.set_spacing(0);

        let box_orientation = icon_label.box_.orientation();
        let tooltip_orientation = if box_orientation == crate::ui::Orientation::Horizontal {
            crate::ui::Orientation::Vertical
        } else {
            crate::ui::Orientation::Horizontal
        };
        let tooltip_box = crate::ui::Box::new(tooltip_orientation, 0);

        let icon_size = config
            .get("icon-size")
            .and_then(|v| v.as_i64())
            .unwrap_or(20) as i32;
        icon_label.image.set_pixel_size(icon_size);

        let show_icon = config
            .get("show-icon")
            .and_then(|v| v.as_bool())
            .unwrap_or(true);
        if !show_icon {
            icon_label.box_.remove(&icon_label.image);
        }

        let native_path = config
            .get("native-path")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let model = config
            .get("model")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let hide_if_empty = config
            .get("hide-if-empty")
            .and_then(|v| v.as_bool())
            .unwrap_or(true);
        let tooltip_spacing = config
            .get("tooltip-spacing")
            .and_then(|v| v.as_i64())
            .unwrap_or(4) as i32;
        if let Some(padding) = config.get("tooltip-padding").and_then(|v| v.as_i64()) {
            let padding = padding as i32;
            tooltip_box.set_margin_top(padding);
            tooltip_box.set_margin_bottom(padding);
            tooltip_box.set_margin_start(padding);
            tooltip_box.set_margin_end(padding);
        }
        let tooltip_format = config
            .get("tooltip-format")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();

        let tooltip_enabled = icon_label.label_base.base.tooltip_enabled();
        icon_label.box_.set_has_tooltip(tooltip_enabled);
        if tooltip_enabled {
            icon_label.box_.set_custom_tooltip(&tooltip_box);
        }

        let dp = icon_label.label_base.base.dp.clone();
        let up_running = Arc::new(AtomicBool::new(true));
        let sleeping = Arc::new(AtomicBool::new(false));

        // Watch the UPower D-Bus name.
        let watcher_running = Arc::clone(&up_running);
        let watcher_vanished = Arc::clone(&up_running);
        let watcher = gio::bus_watch_name(
            gio::BusType::System,
            UPOWER,
            gio::BusNameWatcherFlags::AUTO_START,
            move |_connection, _name, _owner| {
                watcher_running.store(true, Ordering::SeqCst);
            },
            move |_connection, _name| {
                watcher_vanished.store(false, Ordering::SeqCst);
            },
        );
        let watcher = NameWatcher(Some(Box::new(move || gio::bus_unwatch_name(watcher))));

        // Subscribe device add/remove, device property changes and
        // PrepareForSleep.
        let subscriptions = system_bus().map(|connection| {
            let mut ids = Vec::new();

            let sleep_id = {
                let sleep_dp = dp.clone();
                let sleeping = Arc::clone(&sleeping);
                connection.signal_subscribe(
                    Some("org.freedesktop.login1"),
                    Some("org.freedesktop.login1.Manager"),
                    Some("PrepareForSleep"),
                    Some("/org/freedesktop/login1"),
                    None,
                    gio::DBusSignalFlags::NONE,
                    move |_connection, _sender, _path, _interface, _signal, parameters| {
                        if let Some(is_sleeping) = parameters.child_value(0).get::<bool>() {
                            if !is_sleeping {
                                sleeping.store(false, Ordering::SeqCst);
                                sleep_dp.emit();
                            } else {
                                sleeping.store(true, Ordering::SeqCst);
                            }
                        }
                    },
                )
            };
            ids.push(sleep_id);

            let added_dp = dp.clone();
            ids.push(connection.signal_subscribe(
                Some(UPOWER),
                Some(UPOWER),
                Some("DeviceAdded"),
                Some(UPOWER_PATH),
                None,
                gio::DBusSignalFlags::NONE,
                move |_connection, _sender, _path, _interface, _signal, _parameters| {
                    added_dp.emit();
                },
            ));

            let removed_dp = dp.clone();
            ids.push(connection.signal_subscribe(
                Some(UPOWER),
                Some(UPOWER),
                Some("DeviceRemoved"),
                Some(UPOWER_PATH),
                None,
                gio::DBusSignalFlags::NONE,
                move |_connection, _sender, _path, _interface, _signal, _parameters| {
                    removed_dp.emit();
                },
            ));

            let changed_dp = dp.clone();
            ids.push(connection.signal_subscribe(
                Some(UPOWER),
                Some("org.freedesktop.DBus.Properties"),
                Some("PropertiesChanged"),
                None,
                Some(DEVICE_IFACE),
                gio::DBusSignalFlags::NONE,
                move |_connection, _sender, _path, _interface, _signal, _parameters| {
                    changed_dp.emit();
                },
            ));

            DbusSubscriptions { connection, ids }
        });

        Self {
            icon_label,
            show_icon,
            hide_if_empty,
            icon_size,
            tooltip_spacing,
            tooltip_format,
            tooltip_box,
            devices: Vec::new(),
            native_path,
            model,
            last_status: String::new(),
            up_running,
            sleeping,
            _watcher: watcher,
            _subscriptions: subscriptions,
        }
    }

    fn rebuild_tooltip(&mut self) {
        while let Some(child) = self.tooltip_box.first_child() {
            child.destroy();
        }
        let orientation = self.icon_label.box_.orientation();
        for device in &self.devices {
            if !device.is_valid() {
                continue;
            }
            let row = crate::ui::Box::new(orientation, self.tooltip_spacing);
            let dev_box = crate::ui::Box::new(orientation, 0);
            let usr_box = crate::ui::Box::new(orientation, 0);

            let mut dev_icon_name = device_kind_icon(device.kind);
            if !DefaultGtkIconThemeWrapper::has_icon(dev_icon_name) {
                dev_icon_name = NO_BATTERY;
            }
            let dev_icon = crate::ui::Image::from_icon_name(dev_icon_name);
            dev_icon.set_pixel_size(self.icon_size);
            let dev_label = crate::ui::Label::new(Some(&device.model));
            dev_label.set_max_width_chars(50);
            dev_label.set_ellipsize(crate::ui::pango::EllipsizeMode::End);
            dev_label.set_single_line_mode(true);
            dev_box.append(&dev_icon);
            dev_box.append(&dev_label);

            let usr_icon_name = if device.icon_name.is_empty()
                || !DefaultGtkIconThemeWrapper::has_icon(&device.icon_name)
            {
                NO_BATTERY
            } else {
                device.icon_name.as_str()
            };
            let usr_icon = crate::ui::Image::from_icon_name(usr_icon_name);
            usr_icon.set_pixel_size(self.icon_size);
            let usr_label = crate::ui::Label::new(None);
            usr_label.set_markup(&device.format(&self.tooltip_format));
            usr_box.append(&usr_icon);
            usr_box.append(&usr_label);

            row.append(&dev_box);
            row.append(&usr_box);
            self.tooltip_box.append(&row);
        }
        self.tooltip_box.set_visible(true);
    }

    pub fn update_inner(&mut self) {
        if !self.up_running.load(Ordering::SeqCst) || self.sleeping.load(Ordering::SeqCst) {
            if self.hide_if_empty {
                self.icon_label.box_.set_visible(false);
            }
            return;
        }

        let bus = system_bus();
        let mut devices = Vec::new();
        if let Some(bus) = &bus {
            let paths = bus
                .call_sync(
                    Some(UPOWER),
                    UPOWER_PATH,
                    UPOWER,
                    "EnumerateDevices",
                    None::<&glib::Variant>,
                    None,
                    gio::DBusCallFlags::NONE,
                    2000,
                    None::<&gio::Cancellable>,
                )
                .ok()
                .and_then(|reply| reply.child_value(0).get::<Vec<String>>())
                .unwrap_or_default();
            for path in paths {
                if path.is_empty() || path == DISPLAY_DEVICE_PATH {
                    continue;
                }
                if let Some(dict) = properties(bus, &path, DEVICE_IFACE) {
                    devices.push(UpDeviceInfo::from_props(&dict));
                }
            }
        }

        let has_device_filter = !self.native_path.is_empty() || !self.model.is_empty();
        let display = if has_device_filter {
            devices
                .iter()
                .find(|device| {
                    if !self.native_path.is_empty() {
                        device.native_path == self.native_path
                    } else {
                        device.model == self.model
                    }
                })
                .cloned()
        } else {
            bus.as_ref()
                .and_then(|bus| properties(bus, DISPLAY_DEVICE_PATH, DEVICE_IFACE))
                .map(|dict| UpDeviceInfo::from_props(&dict))
        };

        self.devices = devices;
        self.rebuild_tooltip();

        // Don't update the widget if UPower's display device isn't available.
        if display.is_none() && self.hide_if_empty {
            self.icon_label.box_.set_visible(false);
            return;
        }

        let display_device = display.clone().unwrap_or_default();
        let valid = display.is_some() && display_device.is_valid();

        let status = device_status(display_device.state);
        if !self.last_status.is_empty() && self.icon_label.box_.has_css_class(&self.last_status) {
            self.icon_label.box_.remove_css_class(&self.last_status);
        }
        if !self.icon_label.box_.has_css_class(status) {
            self.icon_label.box_.add_css_class(status);
        }
        self.last_status = status.to_string();

        if self.devices.is_empty() && !valid && self.hide_if_empty {
            self.icon_label.box_.set_visible(false);
            self.icon_label.label_base.base.update();
            return;
        }

        let rendered = if display.is_some() {
            display_device.format(&self.icon_label.label_base.format)
        } else {
            String::new()
        };
        self.icon_label.label_base.set_label_markup(&rendered);

        if self.show_icon {
            let icon_name = if display_device.icon_name.is_empty()
                || !DefaultGtkIconThemeWrapper::has_icon(&display_device.icon_name)
            {
                NO_BATTERY
            } else {
                display_device.icon_name.as_str()
            };
            self.icon_label.image.set_icon_name(Some(icon_name));
        }

        self.icon_label.box_.set_visible(true);
        self.icon_label.label_base.base.update();
    }
}

impl IModule for Upower {
    fn handle_toggle(&mut self, e: ModuleEvent) -> bool {
        self.icon_label.label_base.handle_toggle(e)
    }

    fn base(&self) -> &AModuleBase {
        &self.icon_label.label_base.base
    }
    fn base_mut(&mut self) -> &mut AModuleBase {
        &mut self.icon_label.label_base.base
    }

    fn update(&mut self) {
        self.update_inner();
    }

    fn widget(&self) -> &crate::ui::Widget {
        self.icon_label.label_base.base.event_box.as_ref()
    }

    fn do_action(&mut self, _name: &str) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seconds_to_string_matches_upstream_shapes() {
        assert_eq!(seconds_to_string(0), "");
        assert_eq!(seconds_to_string(-5), "");
        assert_eq!(seconds_to_string(59), "");
        assert_eq!(seconds_to_string(60), "1min");
        assert_eq!(seconds_to_string(3_600), "1h 0min");
        assert_eq!(seconds_to_string(86_400 + 2 * 3_600 + 3 * 60), "1d 2h 3min");
    }

    #[test]
    fn properties_getall_reply_uses_asv_child_directly() {
        let dict = glib::VariantDict::new(None);
        dict.insert_value("Type", &2u32.to_variant());
        dict.insert_value("Percentage", &70.0f64.to_variant());
        let asv = dict.end();
        let boxed_child = glib::Variant::from_variant(&asv);
        let reply = glib::Variant::tuple_from_iter([asv]);
        let parsed = parse_properties_reply(&reply).expect("(a{sv}) reply");
        assert_eq!(parsed.lookup::<u32>("Type").expect("type"), Some(2));
        assert_eq!(
            parsed.lookup::<f64>("Percentage").expect("percentage"),
            Some(70.0)
        );

        // A v-boxed child must not be treated as the dictionary itself.
        let boxed = glib::Variant::tuple_from_iter([boxed_child]);
        assert!(parse_properties_reply(&boxed).is_none());
    }

    #[test]
    fn device_status_and_kind_icons_follow_upower_enums() {
        assert_eq!(device_status(1), "charging");
        assert_eq!(device_status(5), "charging");
        assert_eq!(device_status(2), "discharging");
        assert_eq!(device_status(6), "discharging");
        assert_eq!(device_status(4), "full");
        assert_eq!(device_status(3), "empty");
        assert_eq!(device_status(0), "unknown-status");
        assert_eq!(device_kind_icon(1), "ac-adapter-symbolic");
        assert_eq!(device_kind_icon(2), "battery-symbolic");
        assert_eq!(device_kind_icon(6), "input-keyboard-symbolic");
        assert_eq!(device_kind_icon(19), "audio-speakers-symbolic");
        assert_eq!(device_kind_icon(20), "audio-speakers-symbolic");
        assert_eq!(device_kind_icon(29), "battery-symbolic");
    }
}
