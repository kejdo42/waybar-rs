// geoclue_backend.cpp — GeoClue2 manager `InUse` watching.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use gio::prelude::*;

use crate::util::safe_signal::SafeSignal;

pub const GEOCLUE_BUS_NAME: &str = "org.freedesktop.GeoClue2";
pub const GEOCLUE_MANAGER_PATH: &str = "/org/freedesktop/GeoClue2/Manager";
pub const GEOCLUE_MANAGER_INTERFACE: &str = "org.freedesktop.GeoClue2.Manager";

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

pub struct GeoClueBackend {
    watcher_id: Mutex<Option<u32>>,
    proxy: Mutex<Option<gio::DBusProxy>>,
    signal_conn: Mutex<Option<glib::SignalHandlerId>>,
    connected: AtomicBool,

    pub in_use_changed_signal_event: SafeSignal<()>,
    /// GeoClue is being used.
    pub location_in_use: AtomicBool,
}

impl GeoClueBackend {
    pub fn get_instance() -> Arc<Self> {
        Self::new()
    }

    pub fn new() -> Arc<Self> {
        let this = Arc::new(Self {
            watcher_id: Mutex::new(None),
            proxy: Mutex::new(None),
            signal_conn: Mutex::new(None),
            connected: AtomicBool::new(false),
            in_use_changed_signal_event: SafeSignal::new(),
            location_in_use: AtomicBool::new(false),
        });

        let weak = Arc::downgrade(&this);
        let weak_for_vanished = weak.clone();
        let watcher_id = gio::bus_watch_name(
            gio::BusType::System,
            GEOCLUE_BUS_NAME,
            gio::BusNameWatcherFlags::AUTO_START,
            move |conn, name, name_owner| {
                if let Some(this) = weak.upgrade() {
                    on_appear(&this, conn, name, name_owner);
                }
            },
            move |conn, name| {
                if let Some(this) = weak_for_vanished.upgrade() {
                    on_vanished(&this, conn, name);
                }
            },
        );
        // SAFETY: gio-rs leaves `dbus::WatcherId` unnameable; it wraps a
        // `NonZeroU32` returned by `g_bus_watch_name`, so reading it as `u32`
        // is layout-preserving. `g_bus_unwatch_name` takes the raw id.
        let raw_watcher_id: u32 = unsafe { std::mem::transmute(watcher_id) };
        debug_assert_eq!(std::mem::size_of_val(&raw_watcher_id), 4);
        *locked(&this.watcher_id) = Some(raw_watcher_id);

        this
    }

    pub fn property_changed(
        &self,
        changed_properties: &[(String, glib::Variant)],
        invalidated_properties: &[String],
    ) {
        let _ = invalidated_properties;
        if !self.connected.load(Ordering::SeqCst) {
            return;
        }

        for (key, value) in changed_properties {
            if key != "InUse" {
                continue;
            }
            let in_use_variant = unwrap_variant(value);
            if in_use_variant.type_().as_str() != "b" {
                continue;
            }
            let in_use = in_use_variant.get::<bool>().unwrap_or(false);
            self.location_in_use.store(in_use, Ordering::SeqCst);
            self.in_use_changed_signal_event.emit(());
        }
    }

    pub fn on_appear(self: &Arc<Self>, conn: gio::DBusConnection, name: &str, name_owner: &str) {
        let _ = name;
        let _ = name_owner;
        on_appear(self, conn, name, name_owner);
    }

    pub fn on_vanished(self: &Arc<Self>, conn: gio::DBusConnection, name: &str) {
        on_vanished(self, conn, name);
    }
}

fn unwrap_variant(value: &glib::Variant) -> glib::Variant {
    if value.type_().as_str() == "v" {
        value.child_value(0)
    } else {
        value.clone()
    }
}

fn disconnect_signal(this: &GeoClueBackend) {
    if let Some(proxy) = locked(&this.proxy).as_ref() {
        if let Some(id) = locked(&this.signal_conn).take() {
            proxy.disconnect(id);
        }
    }
}

fn on_appear(this: &Arc<GeoClueBackend>, conn: gio::DBusConnection, name: &str, name_owner: &str) {
    let _ = name;
    let _ = name_owner;
    this.location_in_use.store(false, Ordering::SeqCst);
    disconnect_signal(this);
    this.connected.store(true, Ordering::SeqCst);

    let proxy = match gio::DBusProxy::new_sync(
        &conn,
        gio::DBusProxyFlags::NONE,
        None::<&gio::DBusInterfaceInfo>,
        Some(GEOCLUE_BUS_NAME),
        GEOCLUE_MANAGER_PATH,
        GEOCLUE_MANAGER_INTERFACE,
        gio::Cancellable::NONE,
    ) {
        Ok(proxy) => proxy,
        Err(e) => {
            log::error!("Failed to create GeoClue2 proxy: {e}");
            return;
        }
    };

    // Subscribe DBus events.
    let weak = Arc::downgrade(this);
    let conn_id = proxy.connect_local("g-properties-changed", false, move |args| {
        if let Some(this) = weak.upgrade() {
            let changed_variant = args.get(1).and_then(|v| v.get::<glib::Variant>().ok());
            let invalidated_variant = args.get(2).and_then(|v| v.get::<Vec<String>>().ok());
            let changed = extract_changed_properties(changed_variant.as_ref());
            let invalidated = invalidated_variant.unwrap_or_default();
            // `propertyChanged` takes ownership-free views; rebuild the pairs.
            let changed_pairs: Vec<(String, glib::Variant)> = changed;
            this.property_changed(&changed_pairs, &invalidated);
        }
        None
    });
    *locked(&this.signal_conn) = Some(conn_id);
    *locked(&this.proxy) = Some(proxy.clone());

    // Get the initial value.
    // `Properties.Get` takes `(ss)`; a `(Variant, Variant)` tuple would be
    // encoded as `(vv)` and rejected.
    let call_args = glib::Variant::tuple_from_iter([
        GEOCLUE_MANAGER_INTERFACE.to_variant(),
        "InUse".to_variant(),
    ]);
    let response = proxy.call_sync(
        "org.freedesktop.DBus.Properties.Get",
        Some(&call_args),
        gio::DBusCallFlags::NONE,
        -1,
        gio::Cancellable::NONE,
    );

    if let Ok(response) = response {
        if response.type_().as_str() == "(v)" {
            if let Some(value) = extract_nested_bool(response.child_value(0), 1) {
                if this.location_in_use.load(Ordering::SeqCst) != value {
                    this.location_in_use.store(value, Ordering::SeqCst);
                }
            }
        }
    }

    this.in_use_changed_signal_event.emit(());
}

fn extract_nested_bool(mut value: glib::Variant, unwraps: usize) -> Option<bool> {
    for _ in 0..unwraps {
        if value.type_().as_str() != "v" {
            return None;
        }
        value = value.child_value(0);
    }
    if value.type_().as_str() != "b" {
        return None;
    }
    value.get::<bool>()
}

fn extract_changed_properties(value: Option<&glib::Variant>) -> Vec<(String, glib::Variant)> {
    let Some(value) = value else {
        return Vec::new();
    };
    if value.type_().as_str() != "a{sv}" {
        return Vec::new();
    }
    let mut out = Vec::new();
    for entry in value.iter() {
        if entry.n_children() < 2 {
            continue;
        }
        let key = entry.child_value(0).get::<String>().unwrap_or_default();
        let val = entry.child_value(1);
        out.push((key, val));
    }
    out
}

fn on_vanished(this: &Arc<GeoClueBackend>, _conn: gio::DBusConnection, _name: &str) {
    disconnect_signal(this);
    this.connected.store(false, Ordering::SeqCst);
    this.location_in_use.store(false, Ordering::SeqCst);
    this.in_use_changed_signal_event.emit(());
}

impl Drop for GeoClueBackend {
    fn drop(&mut self) {
        if let Some(watcher_id) = locked(&self.watcher_id).take() {
            // SAFETY: `watcher_id` is a raw id from `g_bus_watch_name`;
            // unwatching an already-removed id is harmless.
            unsafe {
                gio::ffi::g_bus_unwatch_name(watcher_id);
            }
        }
        disconnect_signal(self);
    }
}
