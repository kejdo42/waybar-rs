// systemd_failed_units.cpp — failed systemd units over D-Bus.

use crate::ui::prelude::*;

use crate::a_label::ALabel;
use crate::a_module::{AModuleBase, IModule, ModuleEvent};
use crate::modules::start_periodic;
use crate::util::format::{format as format_args, ArgStore};

const SYSTEMD: &str = "org.freedesktop.systemd1";
const MANAGER: &str = "/org/freedesktop/systemd1";
const MANAGER_IFACE: &str = "org.freedesktop.systemd1.Manager";

#[derive(Clone)]
struct FailedUnit {
    name: String,
    description: String,
    load_state: String,
    active_state: String,
    sub_state: String,
    scope: String,
}

pub struct SystemdFailedUnits {
    pub label_base: ALabel,
    failed: usize,
    units: Vec<FailedUnit>,
    list: String,
    _thread: crate::util::sleeper_thread::SleeperThread,
}

impl SystemdFailedUnits {
    pub fn new(id: &str, config: &serde_json::Value) -> Self {
        let label_base = ALabel::new(
            config,
            "systemd-failed-units",
            id,
            "{nr_failed} failed",
            1,
            false,
            false,
            false,
        );
        let _thread = start_periodic(&label_base);
        Self {
            label_base,
            failed: 0,
            units: Vec::new(),
            list: String::new(),
            _thread,
        }
    }

    fn manager_property(bus: &gio::DBusConnection, key: &str) -> Option<glib::Variant> {
        let params = glib::Variant::tuple_from_iter([MANAGER_IFACE.to_variant(), key.to_variant()]);
        bus.call_sync(
            Some(SYSTEMD),
            MANAGER,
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

    fn system_state(bus: &gio::DBusConnection) -> String {
        Self::manager_property(bus, "SystemState")
            .and_then(|value| value.get::<String>())
            .map(|state| glib::markup_escape_text(&state).to_string())
            .unwrap_or_else(|| "unknown".to_string())
    }

    fn failed_count(bus: &gio::DBusConnection) -> u32 {
        Self::manager_property(bus, "NFailedUnits")
            .and_then(|value| value.get::<u32>())
            .unwrap_or(0)
    }

    /// `org.freedesktop.systemd1.Manager.ListUnits` returns
    /// `a(ssssssouso)`: name, description, load_state, active_state,
    /// sub_state, followed, unit_path, job_id, job_type, job_path.
    fn failed_units(bus: &gio::DBusConnection, scope: &str) -> Vec<FailedUnit> {
        let Some(reply) = bus
            .call_sync(
                Some(SYSTEMD),
                MANAGER,
                MANAGER_IFACE,
                "ListUnits",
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
        let rows = reply.child_value(0);
        let mut units = Vec::new();
        for index in 0..rows.n_children() {
            let row = rows.child_value(index);
            if row.n_children() < 5 {
                continue;
            }
            let active_state = row.child_value(3).get::<String>().unwrap_or_default();
            let sub_state = row.child_value(4).get::<String>().unwrap_or_default();
            if active_state != "failed" && sub_state != "failed" {
                continue;
            }
            units.push(FailedUnit {
                name: row.child_value(0).get::<String>().unwrap_or_default(),
                description: row.child_value(1).get::<String>().unwrap_or_default(),
                load_state: row.child_value(2).get::<String>().unwrap_or_default(),
                active_state,
                sub_state,
                scope: scope.to_string(),
            });
        }
        units
    }

    pub fn update_inner(&mut self) {
        let config = self.label_base.base.config.clone();
        let want_system = config
            .get("system")
            .and_then(|v| v.as_bool())
            .unwrap_or(true);
        let want_user = config.get("user").and_then(|v| v.as_bool()).unwrap_or(true);
        let system_bus = if want_system {
            gio::bus_get_sync(gio::BusType::System, None::<&gio::Cancellable>).ok()
        } else {
            None
        };
        let user_bus = if want_user {
            gio::bus_get_sync(gio::BusType::Session, None::<&gio::Cancellable>).ok()
        } else {
            None
        };

        let system_state = if !want_system {
            "ignored".to_string()
        } else if let Some(bus) = &system_bus {
            Self::system_state(bus)
        } else {
            "unknown".to_string()
        };
        let user_state = if !want_user {
            "ignored".to_string()
        } else if let Some(bus) = &user_bus {
            Self::system_state(bus)
        } else {
            "unknown".to_string()
        };
        let overall_state = if (system_state == "running" || system_state == "ignored")
            && (user_state == "running" || user_state == "ignored")
        {
            "ok"
        } else {
            "degraded"
        };

        let mut nr_failed_system = 0u32;
        let mut nr_failed_user = 0u32;
        let mut units = Vec::new();
        if overall_state == "degraded" {
            if let Some(bus) = &system_bus {
                nr_failed_system = Self::failed_count(bus);
            }
            if let Some(bus) = &user_bus {
                nr_failed_user = Self::failed_count(bus);
            }
            let total = nr_failed_system + nr_failed_user;
            if self.label_base.base.tooltip_enabled() && total > 0 {
                if let Some(bus) = &system_bus {
                    units.extend(Self::failed_units(bus, "system"));
                }
                if let Some(bus) = &user_bus {
                    units.extend(Self::failed_units(bus, "user"));
                }
            }
        }
        let failed = (nr_failed_system + nr_failed_user) as usize;
        self.failed = failed;
        self.units = units;

        let hide_on_ok = config
            .get("hide-on-ok")
            .and_then(|v| v.as_bool())
            .unwrap_or(true);
        if overall_state == "ok" && hide_on_ok {
            self.label_base.base.event_box.set_visible(false);
            return;
        }
        self.label_base.base.event_box.set_visible(true);

        // `BuildTooltipFailedList`: one `- ` prefixed line per unit, formatted
        // with `tooltip-unit-format` and markup-escaped placeholder values.
        let unit_format = config
            .get("tooltip-unit-format")
            .and_then(|v| v.as_str())
            .unwrap_or("{name}: {description}");
        let mut lines = Vec::with_capacity(self.units.len());
        for unit in &self.units {
            let mut unit_args = ArgStore::new();
            unit_args.add("name", glib::markup_escape_text(&unit.name).to_string());
            unit_args.add(
                "description",
                glib::markup_escape_text(&unit.description).to_string(),
            );
            unit_args.add(
                "load_state",
                glib::markup_escape_text(&unit.load_state).to_string(),
            );
            unit_args.add(
                "active_state",
                glib::markup_escape_text(&unit.active_state).to_string(),
            );
            unit_args.add(
                "sub_state",
                glib::markup_escape_text(&unit.sub_state).to_string(),
            );
            unit_args.add("scope", &unit.scope);
            lines.push(format!("- {}", format_args(unit_format, &unit_args)));
        }
        self.list = lines.join("\n");

        let mut args = ArgStore::new();
        args.add("nr_failed", self.failed as i64);
        args.add("nr_failed_system", i64::from(nr_failed_system));
        args.add("nr_failed_user", i64::from(nr_failed_user));
        args.add("system_state", system_state.as_str());
        args.add("user_state", user_state.as_str());
        args.add("overall_state", overall_state);
        args.add("failed_units_list", self.list.clone());

        let format = if self.failed == 0 {
            config
                .get("format-ok")
                .and_then(|v| v.as_str())
                .unwrap_or(&self.label_base.format)
                .to_string()
        } else {
            self.label_base.format.clone()
        };
        let rendered = format_args(&format, &args);
        self.label_base.label.set_markup(&rendered);

        if self.label_base.base.tooltip_enabled() {
            let (tooltip_key, default_format) = if overall_state == "ok" {
                (
                    "tooltip-format-ok",
                    "System: {system_state}\nUser: {user_state}",
                )
            } else {
                (
                    "tooltip-format",
                    "System: {system_state}\nUser: {user_state}\nFailed units ({nr_failed}):\n{failed_units_list}",
                )
            };
            let tooltip_format = config
                .get(tooltip_key)
                .and_then(|v| v.as_str())
                .unwrap_or(default_format);
            if tooltip_format.is_empty() {
                self.label_base.set_tooltip_markup("");
            } else {
                let tooltip = format_args(tooltip_format, &args);
                self.label_base.set_tooltip_markup(&tooltip);
            }
        }
        self.label_base.label.remove_css_class("ok");
        self.label_base.label.remove_css_class("degraded");
        self.label_base.label.add_css_class(overall_state);
        self.label_base.base.update();
    }
}

impl IModule for SystemdFailedUnits {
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
