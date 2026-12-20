// x11/tray.rs — X11-compatible system tray via the StatusNotifier D-Bus
// protocol (the same protocol Waybar uses for `tray`; no layer-shell needed).

use crate::ui::prelude::*;

use crate::a_module::{AModuleBase, IModule};
use crate::util::sleeper_thread::SleeperThread;

const SNI_INTERFACE: &str = "org.kde.StatusNotifierItem";
const SNI_PATH: &str = "/StatusNotifierItem";

fn session_bus() -> Option<gio::DBusConnection> {
    match gio::bus_get_sync(gio::BusType::Session, None::<&gio::Cancellable>) {
        Ok(bus) => Some(bus),
        Err(err) => {
            log::debug!("session bus unavailable for tray: {err}");
            None
        }
    }
}

fn sni_items(bus: &gio::DBusConnection) -> Vec<String> {
    let names = bus
        .call_sync(
            Some("org.freedesktop.DBus"),
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
            "ListNames",
            None::<&glib::Variant>,
            None,
            gio::DBusCallFlags::NONE,
            -1,
            None::<&gio::Cancellable>,
        )
        .ok()
        .and_then(|reply| reply.child_value(0).get::<Vec<String>>())
        .unwrap_or_default();

    names
        .into_iter()
        .filter(|name| {
            name.starts_with("org.kde.StatusNotifierItem.")
                || name.starts_with("org.kde.StatusNotifierItem-")
        })
        .collect()
}

fn item_title(bus: &gio::DBusConnection, name: &str) -> String {
    let params = glib::Variant::tuple_from_iter([name.to_variant(), "Title".to_variant()]);
    bus.call_sync(
        Some(name),
        SNI_PATH,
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
    .and_then(|value| value.get::<String>())
    .unwrap_or_else(|| name.rsplit('.').next().unwrap_or(name).to_string())
}

fn activate(bus: &gio::DBusConnection, name: &str) {
    let params = glib::Variant::tuple_from_iter([0i32.to_variant(), 0i32.to_variant()]);
    let _ = bus.call_sync(
        Some(name),
        SNI_PATH,
        SNI_INTERFACE,
        "Activate",
        Some(&params),
        None,
        gio::DBusCallFlags::NONE,
        -1,
        None::<&gio::Cancellable>,
    );
}

pub struct Tray {
    pub base: AModuleBase,
    box_: crate::ui::Box,
    #[allow(dead_code, reason = "retained so the periodic worker lives until drop")]
    thread_: SleeperThread,
}

impl Tray {
    pub fn new(id: &str, config: &serde_json::Value) -> Self {
        let base = AModuleBase::new(config, "tray", id, false, false);
        let box_ = crate::ui::Box::new(crate::ui::Orientation::Horizontal, 0);
        box_.add_css_class("tray");
        base.event_box.append(&box_);

        let dp = base.dp.clone();
        let mut thread_ = SleeperThread::new();
        let handle = thread_.handle();
        thread_.set(move || {
            dp.emit();
            handle.sleep_for(std::time::Duration::from_secs(2));
        });

        Self {
            base,
            box_,
            thread_,
        }
    }

    pub fn update_inner(&mut self) {
        while let Some(child) = self.box_.first_child() {
            child.destroy();
        }
        let Some(bus) = session_bus() else {
            return;
        };
        for name in sni_items(&bus) {
            let button = crate::ui::Button::new();
            button.set_label(&item_title(&bus, &name));
            button.set_widget_name("tray-item");
            let bus_for_click = bus.clone();
            button.connect_clicked(move |_| activate(&bus_for_click, &name));
            self.box_.append(&button);
        }
        self.base.update();
    }
}

impl IModule for Tray {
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
}
