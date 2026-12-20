// inhibitor.cpp / inhibitor.hpp — logind inhibitors, `what`, `{status}`, `{icon}`.

use std::os::fd::RawFd;

use gio::prelude::*;

use crate::a_label::ALabel;
use crate::a_module::{AModuleBase, IModule, ModuleEvent};
use crate::util::format::{format as format_args, ArgStore};

const VALID_INHIBITORS: &[&str] = &[
    "idle",
    "shutdown",
    "sleep",
    "handle-power-key",
    "handle-suspend-key",
    "handle-hibernate-key",
    "handle-lid-switch",
];

fn check_inhibitor(inhibitor: &str) -> anyhow::Result<String> {
    if VALID_INHIBITORS.contains(&inhibitor) {
        Ok(inhibitor.to_string())
    } else {
        anyhow::bail!("invalid logind inhibitor {inhibitor}")
    }
}

fn get_inhibitors(config: &serde_json::Value) -> anyhow::Result<String> {
    let mut inhibitors = "idle".to_string();
    let what = config
        .get("what")
        .cloned()
        .unwrap_or(serde_json::Value::Null);
    if what.is_null() {
        return Ok(inhibitors);
    }
    if let Some(what) = what.as_str() {
        return check_inhibitor(what);
    }
    if let serde_json::Value::Array(items) = what {
        let first = items
            .first()
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow::anyhow!("invalid logind inhibitor"))?;
        inhibitors = check_inhibitor(first)?;
        for item in items.iter().skip(1) {
            let item = item
                .as_str()
                .ok_or_else(|| anyhow::anyhow!("invalid logind inhibitor"))?;
            inhibitors.push(':');
            inhibitors.push_str(&check_inhibitor(item)?);
        }
        return Ok(inhibitors);
    }
    Ok(inhibitors)
}

pub(crate) fn dbus() -> Option<gio::DBusConnection> {
    let address =
        match gio::dbus_address_get_for_bus_sync(gio::BusType::System, None::<&gio::Cancellable>) {
            Ok(address) => address,
            Err(err) => {
                log::error!("g_dbus_address_get_for_bus_sync() failed: {err}");
                return None;
            }
        };
    let flags = gio::DBusConnectionFlags::AUTHENTICATION_CLIENT
        | gio::DBusConnectionFlags::MESSAGE_BUS_CONNECTION;
    match gio::DBusConnection::for_address_sync(
        address.as_str(),
        flags,
        None,
        None::<&gio::Cancellable>,
    ) {
        Ok(connection) => Some(connection),
        Err(err) => {
            log::error!("g_dbus_connection_new_for_address_sync() failed: {err}");
            None
        }
    }
}

pub(crate) fn get_locks(bus: &gio::DBusConnection, inhibitors: &str) -> i32 {
    let params = glib::Variant::tuple_from_iter([
        inhibitors.to_variant(),
        "waybar".to_variant(),
        "Asked by user".to_variant(),
        "block".to_variant(),
    ]);
    let result = bus.call_with_unix_fd_list_sync(
        Some("org.freedesktop.login1"),
        "/org/freedesktop/login1",
        "org.freedesktop.login1.Manager",
        "Inhibit",
        Some(&params),
        None,
        gio::DBusCallFlags::NONE,
        -1,
        None::<&gio::UnixFDList>,
        None::<&gio::Cancellable>,
    );
    match result {
        Ok((reply, fd_list)) => {
            let index = reply
                .child_value(0)
                .get::<glib::variant::Handle>()
                .map(i32::from)
                .unwrap_or(-1);
            let Some(fd_list) = fd_list else { return -1 };
            fd_list.get(index).unwrap_or(-1)
        }
        Err(err) => {
            log::error!("g_dbus_connection_call_with_unix_fd_list_sync() failed: {err}");
            -1
        }
    }
}

pub struct Inhibitor {
    pub label_base: ALabel,
    dbus_: Option<gio::DBusConnection>,
    inhibitors_: String,
    handle_: RawFd,
    old_handle_for_close: Option<RawFd>,
}

impl Inhibitor {
    pub fn new(id: &str, config: &serde_json::Value) -> anyhow::Result<Self> {
        let inhibitors_ = get_inhibitors(config)?;
        Ok(Self {
            label_base: ALabel::new(config, "inhibitor", id, "{status}", 1, false, true, false),
            dbus_: dbus(),
            inhibitors_,
            handle_: -1,
            old_handle_for_close: None,
        })
    }

    pub fn activated(&self) -> bool {
        self.handle_ != -1
    }

    pub fn handle_toggle(&mut self, e: ModuleEvent) -> bool {
        let mut handled = false;
        if e.button == 1 {
            if self.activated() {
                close_fd(self.handle_);
                self.handle_ = -1;
            } else {
                if self.dbus_.as_ref().is_none_or(|bus| bus.is_closed()) {
                    self.dbus_ = dbus();
                }
                self.handle_ = match &self.dbus_ {
                    Some(bus) if !bus.is_closed() => get_locks(bus, &self.inhibitors_),
                    _ => -1,
                };
                if self.handle_ == -1 {
                    log::error!("cannot get inhibitor locks");
                }
            }
            handled = true;
        }
        self.label_base.handle_toggle(e) || handled
    }

    pub fn update_inner(&mut self) {
        let status_text = if self.activated() {
            "activated"
        } else {
            "deactivated"
        };
        let remove_class = if self.activated() {
            "deactivated"
        } else {
            "activated"
        };
        self.label_base.label.remove_css_class(remove_class);
        let mut args = ArgStore::new();
        args.add("status", status_text);
        args.add("icon", self.label_base.get_icon(0, status_text, 0));
        let rendered = format_args(&self.label_base.format, &args);
        self.label_base.label.set_markup(&rendered);
        self.label_base.label.add_css_class(status_text);
        if self.label_base.base.tooltip_enabled() {
            self.label_base.set_tooltip_markup(status_text);
        }
        self.label_base.base.update();
    }
}

fn close_fd(fd: RawFd) {
    if fd != -1 {
        // SAFETY: `fd` is an owned descriptor returned by `UnixFDList::get`,
        // which duplicates it; closing it here mirrors upstream `close()`.
        let result = unsafe { libc::close(fd) };
        let _ = result;
    }
}

impl IModule for Inhibitor {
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
    fn handle_toggle(&mut self, e: ModuleEvent) -> bool {
        Inhibitor::handle_toggle(self, e)
    }
}

impl Drop for Inhibitor {
    fn drop(&mut self) {
        if self.handle_ != -1 {
            close_fd(self.handle_);
        }
        let _ = self.old_handle_for_close;
        if let Some(bus) = &self.dbus_ {
            if !bus.is_closed() {
                if let Err(err) = bus.close_sync(None::<&gio::Cancellable>) {
                    log::error!("g_dbus_connection_close_sync failed(): {err}");
                }
            }
        }
    }
}
