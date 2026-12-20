// power_profiles_daemon.cpp — net.hadess.PowerProfiles over D-Bus.

use std::collections::HashMap;

use crate::ui::prelude::*;

use crate::a_label::ALabel;
use crate::a_module::{AModuleBase, IModule, ModuleEvent};
use crate::modules::start_periodic;
use crate::util::format::{format as format_args, ArgStore};

const SERVICE: &str = "net.hadess.PowerProfiles";
const PATH: &str = "/net/hadess/PowerProfiles";
const IFACE: &str = "net.hadess.PowerProfiles";

#[derive(Clone, Debug, PartialEq, Eq)]
struct ProfileInfo {
    name: String,
    driver: String,
    cpu_driver: String,
    platform_driver: String,
}

/// Mirrors `populateInitState`'s per-profile driver resolution:
/// recent daemons split `Driver` into `CpuDriver`/`PlatformDriver`, older
/// daemons only expose `Driver`, and a fully missing driver becomes
/// `"Unavailable"`.
fn profile_info(fields: &HashMap<String, glib::Variant>) -> Option<ProfileInfo> {
    let get = |key: &str| {
        fields
            .get(key)
            .and_then(|value| value.get::<String>())
            .unwrap_or_default()
    };
    let name = get("Profile");
    if name.is_empty() {
        log::error!(
            "Power profiles daemon: power-profiles-daemon sent us an empty power profile name. Something is wrong."
        );
        return None;
    }
    let mut driver = get("Driver");
    let mut cpu_driver = get("CpuDriver");
    let mut platform_driver = get("PlatformDriver");
    if cpu_driver.is_empty() {
        cpu_driver = driver.clone();
    }
    if platform_driver.is_empty() {
        platform_driver = driver.clone();
    }
    if driver.is_empty() {
        driver = cpu_driver.clone();
    }
    if driver.is_empty() {
        driver = "Unavailable".to_string();
        cpu_driver = "Unavailable".to_string();
        platform_driver = "Unavailable".to_string();
        log::warn!("Cannot find power profiles daemon driver.");
    }
    Some(ProfileInfo {
        name,
        driver,
        cpu_driver,
        platform_driver,
    })
}

pub struct PowerProfilesDaemon {
    pub label_base: ALabel,
    profile: String,
    profiles: Vec<ProfileInfo>,
    connected: bool,
    current_class: String,
    _thread: crate::util::sleeper_thread::SleeperThread,
}

impl PowerProfilesDaemon {
    pub fn new(id: &str, config: &serde_json::Value) -> Self {
        let label_base = ALabel::new(
            config,
            "power-profiles-daemon",
            id,
            "{icon}",
            5,
            false,
            true,
            true,
        );
        let _thread = start_periodic(&label_base);
        Self {
            label_base,
            profile: String::new(),
            profiles: Vec::new(),
            connected: false,
            current_class: String::new(),
            _thread,
        }
    }

    fn bus() -> Option<gio::DBusConnection> {
        gio::bus_get_sync(gio::BusType::System, None::<&gio::Cancellable>).ok()
    }

    /// Reads `ActiveProfile` and `Profiles` in one `Properties.GetAll` call.
    fn fetch_state(bus: &gio::DBusConnection) -> Option<(String, Vec<ProfileInfo>)> {
        let params = glib::Variant::tuple_from_iter([IFACE.to_variant()]);
        let reply = bus
            .call_sync(
                Some(SERVICE),
                PATH,
                "org.freedesktop.DBus.Properties",
                "GetAll",
                Some(&params),
                None,
                gio::DBusCallFlags::NONE,
                2000,
                None::<&gio::Cancellable>,
            )
            .ok()?;
        let asv = reply.child_value(0);
        if asv.type_().as_str() != "a{sv}" {
            return None;
        }
        let dict = glib::VariantDict::new(Some(&asv));
        let active: String = dict
            .lookup::<String>("ActiveProfile")
            .ok()
            .flatten()
            .unwrap_or_default();
        if active.is_empty() {
            return None;
        }
        let profiles = dict
            .lookup::<Vec<HashMap<String, glib::Variant>>>("Profiles")
            .ok()
            .flatten()
            .map(|entries| entries.iter().filter_map(profile_info).collect())
            .unwrap_or_default();
        Some((active, profiles))
    }

    fn set_profile(&mut self, profile: &str) {
        let Some(bus) = Self::bus() else {
            return;
        };
        let value = glib::Variant::from_variant(&profile.to_variant());
        let params = glib::Variant::tuple_from_iter([
            IFACE.to_variant(),
            "ActiveProfile".to_variant(),
            value,
        ]);
        let result = bus.call_sync(
            Some(SERVICE),
            PATH,
            "org.freedesktop.DBus.Properties",
            "Set",
            Some(&params),
            None,
            gio::DBusCallFlags::NONE,
            2000,
            None::<&gio::Cancellable>,
        );
        match result {
            Ok(_) => {
                self.profile = profile.to_string();
                self.label_base.base.dp.emit();
            }
            Err(error) => log::error!("Failed to set the active power profile: {error}"),
        }
    }

    pub fn update_inner(&mut self) {
        if let Some(bus) = Self::bus() {
            if let Some((active, profiles)) = Self::fetch_state(&bus) {
                self.connected = true;
                self.profile = active;
                self.profiles = profiles;
            } else {
                self.connected = false;
            }
        } else {
            self.connected = false;
        }
        let active_info = self
            .profiles
            .iter()
            .find(|info| info.name == self.profile)
            .cloned();
        if !self.connected || active_info.is_none() {
            self.label_base.base.event_box.set_visible(false);
            self.label_base.base.update();
            return;
        }
        self.label_base.base.event_box.set_visible(true);
        let active_info = active_info.expect("checked above");

        if !self.current_class.is_empty() {
            self.label_base.label.remove_css_class(&self.current_class);
        }
        self.label_base.label.add_css_class(&self.profile);
        self.current_class = self.profile.clone();

        let format = if self.label_base.alt {
            self.label_base.format.clone()
        } else {
            let format_key = format!("format-{}", self.profile);
            self.label_base
                .base
                .config
                .get(&format_key)
                .and_then(|v| v.as_str())
                .map(str::to_string)
                .unwrap_or_else(|| self.label_base.format.clone())
        };
        let mut args = ArgStore::new();
        args.add("profile", active_info.name.clone());
        args.add("driver", active_info.driver);
        args.add("cpu_driver", active_info.cpu_driver);
        args.add("platform_driver", active_info.platform_driver);
        args.add("icon", self.label_base.get_icon(0, &self.profile, 1));
        let rendered = format_args(&format, &args);
        self.label_base.set_label_markup(&rendered);

        let tooltip_format = self
            .label_base
            .base
            .config
            .get("tooltip-format")
            .and_then(|v| v.as_str())
            .map(str::to_string)
            .unwrap_or_else(|| {
                "Power profile: {profile}\nCPU driver: {cpu_driver}\nPlatform driver: {platform_driver}"
                    .to_string()
            });
        if self.label_base.base.tooltip_enabled() {
            let tooltip = format_args(&tooltip_format, &args);
            self.label_base.set_tooltip_markup(&tooltip);
        }
        self.label_base.base.update();
    }

    pub fn handle_toggle(&mut self, event: ModuleEvent) -> bool {
        if self.connected && !self.profiles.is_empty() {
            let count = self.profiles.len();
            let current = self
                .profiles
                .iter()
                .position(|info| info.name == self.profile)
                .unwrap_or(0);
            let next = if event.button == 1 {
                (current + 1) % count
            } else {
                (current + count - 1) % count
            };
            let name = self.profiles[next].name.clone();
            self.set_profile(&name);
        }
        // Upstream consumes the click (`return true`) and does not invoke the
        // generic ALabel toggle handler.
        true
    }
}

impl IModule for PowerProfilesDaemon {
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

    fn do_action(&mut self, name: &str) {
        match name {
            "power-saver" | "balanced" | "performance" => {
                if self.connected {
                    self.set_profile(name)
                }
            }
            _ => {}
        }
    }

    fn handle_toggle(&mut self, event: ModuleEvent) -> bool {
        PowerProfilesDaemon::handle_toggle(self, event)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fields(pairs: &[(&str, &str)]) -> HashMap<String, glib::Variant> {
        pairs
            .iter()
            .map(|(key, value)| ((*key).to_string(), (*value).to_variant()))
            .collect()
    }

    #[test]
    fn profile_driver_fallbacks_match_upstream() {
        let legacy = profile_info(&fields(&[
            ("Profile", "balanced"),
            ("Driver", "intel_pstate"),
        ]))
        .expect("profile");
        assert_eq!(legacy.cpu_driver, "intel_pstate");
        assert_eq!(legacy.platform_driver, "intel_pstate");
        assert_eq!(legacy.driver, "intel_pstate");

        let split = profile_info(&fields(&[
            ("Profile", "performance"),
            ("Driver", "multiple"),
            ("CpuDriver", "intel_pstate"),
            ("PlatformDriver", "placeholder"),
        ]))
        .expect("profile");
        assert_eq!(split.driver, "multiple");
        assert_eq!(split.cpu_driver, "intel_pstate");
        assert_eq!(split.platform_driver, "placeholder");

        let missing = profile_info(&fields(&[("Profile", "power-saver")])).expect("profile");
        assert_eq!(missing.driver, "Unavailable");
        assert_eq!(missing.cpu_driver, "Unavailable");
        assert_eq!(missing.platform_driver, "Unavailable");

        assert!(profile_info(&fields(&[("Driver", "x")])).is_none());
    }
}
