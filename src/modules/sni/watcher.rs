// sni/watcher.rs — org.kde.StatusNotifierWatcher implementation + discovery.
//
// Like upstream Waybar this process owns `org.kde.StatusNotifierWatcher` when
// no replacement-incompatible watcher is already present, exports
// `/StatusNotifierWatcher`, tracks registered items/hosts and registers the
// tray host. If another watcher (e.g. a desktop shell) owns the name, the
// existing external watcher is queried instead.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use glib::prelude::ToVariant;

pub const WATCHER_GROUP: &str = "org.kde.StatusNotifierWatcher";

const WATCHER_PATH: &str = "/StatusNotifierWatcher";
const MAX_SERVICE_LENGTH: usize = 1024;

const WATCHER_XML: &str = r#"<node>
  <interface name="org.kde.StatusNotifierWatcher">
    <method name="RegisterStatusNotifierItem">
      <arg name="service" type="s" direction="in"/>
    </method>
    <method name="RegisterStatusNotifierHost">
      <arg name="service" type="s" direction="in"/>
    </method>
    <property name="RegisteredStatusNotifierItems" type="as" access="read"/>
    <property name="IsStatusNotifierHostRegistered" type="b" access="read"/>
    <property name="ProtocolVersion" type="i" access="read"/>
    <signal name="StatusNotifierItemRegistered">
      <arg type="s"/>
    </signal>
    <signal name="StatusNotifierItemUnregistered">
      <arg type="s"/>
    </signal>
    <signal name="StatusNotifierHostRegistered"/>
    <signal name="StatusNotifierHostUnregistered"/>
  </interface>
</node>"#;

struct ItemEntry {
    bus_name: String,
    object_path: String,
}

struct HostEntry {
    bus_name: String,
    object_path: String,
}

struct WatcherState {
    connection: gio::DBusConnection,
    items: Vec<ItemEntry>,
    hosts: Vec<HostEntry>,
    owns_name: bool,
}

struct WatcherService {
    state: Rc<RefCell<WatcherState>>,
    _node: gio::DBusNodeInfo,
    _iface: gio::DBusInterfaceInfo,
}

thread_local! {
    static WATCHER_SERVICE: RefCell<Option<WatcherService>> = const { RefCell::new(None) };
    static HOST_COUNTER: Cell<usize> = const { Cell::new(0) };
}

pub fn session_bus() -> Option<gio::DBusConnection> {
    gio::bus_get_sync(gio::BusType::Session, None::<&gio::Cancellable>).ok()
}

pub fn watcher_name(bus: &gio::DBusConnection) -> Option<String> {
    if watcher_owned() {
        return Some(WATCHER_GROUP.to_string());
    }
    bus.call_sync(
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
    .and_then(|names| {
        names
            .into_iter()
            .find(|name| name.starts_with(WATCHER_GROUP))
    })
}

fn watcher_owned() -> bool {
    WATCHER_SERVICE.with(|slot| {
        slot.borrow().as_ref().is_some_and(|service| {
            let state = service.state.borrow();
            state.owns_name && !state.connection.is_closed()
        })
    })
}

fn local_registered_items() -> Option<Vec<String>> {
    WATCHER_SERVICE.with(|slot| {
        let borrow = slot.borrow();
        let service = borrow.as_ref()?;
        let state = service.state.borrow();
        if !state.owns_name || state.connection.is_closed() {
            return None;
        }
        Some(
            state
                .items
                .iter()
                .map(|entry| format!("{}{}", entry.bus_name, entry.object_path))
                .collect(),
        )
    })
}

pub fn registered_items(bus: &gio::DBusConnection) -> Vec<String> {
    use gio::prelude::*;
    if let Some(items) = local_registered_items() {
        return items;
    }
    let Some(name) = watcher_name(bus) else {
        return Vec::new();
    };
    // `RegisteredStatusNotifierItems` is a D-Bus property, not a method:
    // read it through org.freedesktop.DBus.Properties.Get.
    let interface = WATCHER_GROUP.to_variant();
    let property = "RegisteredStatusNotifierItems".to_variant();
    let params = glib::Variant::tuple_from_iter([interface, property]);
    bus.call_sync(
        Some(&name),
        WATCHER_PATH,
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
    .and_then(|value| value.get::<Vec<String>>())
    .unwrap_or_default()
}

fn emit_watcher_signal(bus: &gio::DBusConnection, signal: &str, string_arg: Option<&str>) {
    let params = string_arg.map(|value| glib::Variant::tuple_from_iter([value.to_variant()]));
    let _ = bus.emit_signal(None, WATCHER_PATH, WATCHER_GROUP, signal, params.as_ref());
}

fn parse_item_service(
    service: &str,
    sender: Option<&str>,
) -> Result<(String, String), (&'static str, String)> {
    if service.len() > MAX_SERVICE_LENGTH {
        return Err((
            "org.freedesktop.DBus.Error.LimitsExceeded",
            format!("Service is longer than {MAX_SERVICE_LENGTH} bytes"),
        ));
    }
    let mut bus_name = service.to_string();
    let mut object_path = "/StatusNotifierItem".to_string();
    if service.starts_with('/') {
        let Some(sender) = sender else {
            return Err((
                "org.freedesktop.DBus.Error.InvalidArgs",
                "Missing sender for object-path registration".to_string(),
            ));
        };
        bus_name = sender.to_string();
        object_path = service.to_string();
    } else if let Some((name, path)) = service.split_once('/') {
        // Electron >= 43.4.1 registers a combined "bus_name/object_path".
        bus_name = name.to_string();
        object_path = format!("/{path}");
    }
    if !gio::dbus_is_name(&bus_name) {
        return Err((
            "org.freedesktop.DBus.Error.InvalidArgs",
            format!("D-Bus bus name '{bus_name}' is not valid"),
        ));
    }
    if !glib::Variant::is_object_path(&object_path) {
        return Err((
            "org.freedesktop.DBus.Error.InvalidArgs",
            format!("D-Bus object path '{object_path}' is not valid"),
        ));
    }
    Ok((bus_name, object_path))
}

fn parse_host_service(
    service: &str,
    sender: Option<&str>,
) -> Result<(String, String), (&'static str, String)> {
    if service.len() > MAX_SERVICE_LENGTH {
        return Err((
            "org.freedesktop.DBus.Error.LimitsExceeded",
            format!("Service is longer than {MAX_SERVICE_LENGTH} bytes"),
        ));
    }
    let (bus_name, object_path) = if service.starts_with('/') {
        let Some(sender) = sender else {
            return Err((
                "org.freedesktop.DBus.Error.InvalidArgs",
                "Missing sender for host registration".to_string(),
            ));
        };
        (sender.to_string(), service.to_string())
    } else {
        (service.to_string(), "/StatusNotifierHost".to_string())
    };
    if !gio::dbus_is_name(&bus_name) {
        return Err((
            "org.freedesktop.DBus.Error.InvalidArgs",
            format!("D-Bus bus name '{bus_name}' is not valid"),
        ));
    }
    if !glib::Variant::is_object_path(&object_path) {
        return Err((
            "org.freedesktop.DBus.Error.InvalidArgs",
            format!("D-Bus object path '{object_path}' is not valid"),
        ));
    }
    Ok((bus_name, object_path))
}

fn handle_register_item(
    state: &Rc<RefCell<WatcherState>>,
    bus: &gio::DBusConnection,
    sender: Option<&str>,
    params: &glib::Variant,
    invocation: gio::DBusMethodInvocation,
) {
    if params.n_children() == 0 {
        invocation.return_dbus_error(
            "org.freedesktop.DBus.Error.InvalidArgs",
            "Missing service argument",
        );
        return;
    }
    let Some(service) = params.child_value(0).get::<String>() else {
        invocation.return_dbus_error(
            "org.freedesktop.DBus.Error.InvalidArgs",
            "Service argument must be a string",
        );
        return;
    };
    let (bus_name, object_path) = match parse_item_service(&service, sender) {
        Ok(parsed) => parsed,
        Err((name, message)) => {
            invocation.return_dbus_error(name, &message);
            return;
        }
    };
    let entry_string = format!("{bus_name}{object_path}");
    {
        let state = state.borrow();
        if state
            .items
            .iter()
            .any(|item| item.bus_name == bus_name && item.object_path == object_path)
        {
            drop(state);
            // Hosts drop an item that was not exported yet when first
            // announced, so announce duplicates again.
            emit_watcher_signal(bus, "StatusNotifierItemRegistered", Some(&entry_string));
            invocation.return_value(None);
            return;
        }
    }
    {
        let mut state = state.borrow_mut();
        state.items.push(ItemEntry {
            bus_name: bus_name.clone(),
            object_path: object_path.clone(),
        });
    }
    let vanished_state = Rc::clone(state);
    let vanished_bus = bus.clone();
    let vanished_name = bus_name.clone();
    let vanished_path = object_path.clone();
    let vanished_entry = entry_string.clone();
    let _watch_id = gio::bus_watch_name_on_connection(
        bus,
        &bus_name,
        gio::BusNameWatcherFlags::NONE,
        |_conn, _name, _owner| {},
        move |_conn, _name| {
            let removed = {
                let mut state = vanished_state.borrow_mut();
                let before = state.items.len();
                state.items.retain(|item| {
                    !(item.bus_name == vanished_name && item.object_path == vanished_path)
                });
                before != state.items.len()
            };
            if removed {
                emit_watcher_signal(
                    &vanished_bus,
                    "StatusNotifierItemUnregistered",
                    Some(&vanished_entry),
                );
            }
        },
    );
    emit_watcher_signal(bus, "StatusNotifierItemRegistered", Some(&entry_string));
    invocation.return_value(None);
}

fn add_host_entry(
    state: &Rc<RefCell<WatcherState>>,
    bus: &gio::DBusConnection,
    bus_name: &str,
    object_path: &str,
) {
    let first;
    {
        let mut state = state.borrow_mut();
        if state
            .hosts
            .iter()
            .any(|host| host.bus_name == bus_name && host.object_path == object_path)
        {
            return;
        }
        first = state.hosts.is_empty();
        state.hosts.push(HostEntry {
            bus_name: bus_name.to_string(),
            object_path: object_path.to_string(),
        });
    }
    let vanished_state = Rc::clone(state);
    let vanished_bus = bus.clone();
    let vanished_name = bus_name.to_string();
    let vanished_path = object_path.to_string();
    let _watch_id = gio::bus_watch_name_on_connection(
        bus,
        bus_name,
        gio::BusNameWatcherFlags::NONE,
        |_conn, _name, _owner| {},
        move |_conn, _name| {
            let became_empty = {
                let mut state = vanished_state.borrow_mut();
                let before = state.hosts.len();
                state.hosts.retain(|host| {
                    !(host.bus_name == vanished_name && host.object_path == vanished_path)
                });
                before != 0 && state.hosts.is_empty()
            };
            if became_empty {
                emit_watcher_signal(&vanished_bus, "StatusNotifierHostUnregistered", None);
            }
        },
    );
    if first {
        emit_watcher_signal(bus, "StatusNotifierHostRegistered", None);
    }
}

fn handle_register_host(
    state: &Rc<RefCell<WatcherState>>,
    bus: &gio::DBusConnection,
    sender: Option<&str>,
    params: &glib::Variant,
    invocation: gio::DBusMethodInvocation,
) {
    if params.n_children() == 0 {
        invocation.return_dbus_error(
            "org.freedesktop.DBus.Error.InvalidArgs",
            "Missing service argument",
        );
        return;
    }
    let Some(service) = params.child_value(0).get::<String>() else {
        invocation.return_dbus_error(
            "org.freedesktop.DBus.Error.InvalidArgs",
            "Service argument must be a string",
        );
        return;
    };
    let (bus_name, object_path) = match parse_host_service(&service, sender) {
        Ok(parsed) => parsed,
        Err((name, message)) => {
            invocation.return_dbus_error(name, &message);
            return;
        }
    };
    add_host_entry(state, bus, &bus_name, &object_path);
    invocation.return_value(None);
}

/// Ensures this process provides `org.kde.StatusNotifierWatcher` when
/// possible. Returns true when this process is the current watcher owner.
pub fn ensure_watcher() -> bool {
    let existing = WATCHER_SERVICE.with(|slot| {
        slot.borrow().as_ref().map(|service| {
            let state = service.state.borrow();
            state.owns_name && !state.connection.is_closed()
        })
    });
    if let Some(owns) = existing {
        return owns;
    }

    let Some(bus) = session_bus() else {
        return false;
    };
    let node = match gio::DBusNodeInfo::for_xml(WATCHER_XML) {
        Ok(node) => node,
        Err(error) => {
            log::warn!("StatusNotifierWatcher: invalid interface XML: {error}");
            return false;
        }
    };
    let Some(iface) = node.lookup_interface(WATCHER_GROUP) else {
        log::warn!("StatusNotifierWatcher: interface definition missing");
        return false;
    };
    let state = Rc::new(RefCell::new(WatcherState {
        connection: bus.clone(),
        items: Vec::new(),
        hosts: Vec::new(),
        owns_name: false,
    }));

    let method_state = Rc::clone(&state);
    let method_bus = bus.clone();
    let property_state = Rc::clone(&state);
    let registration = bus
        .register_object(WATCHER_PATH, &iface)
        .method_call(
            move |_conn, sender, _path, _iface, method, params, invocation| match method {
                "RegisterStatusNotifierItem" => {
                    handle_register_item(&method_state, &method_bus, sender, &params, invocation);
                }
                "RegisterStatusNotifierHost" => {
                    handle_register_host(&method_state, &method_bus, sender, &params, invocation);
                }
                _ => {
                    invocation.return_dbus_error(
                        "org.freedesktop.DBus.Error.UnknownMethod",
                        &format!("Unknown method {method}"),
                    );
                }
            },
        )
        .property(move |_conn, _sender, _path, _iface, property| {
            let state = property_state.borrow();
            match property {
                "RegisteredStatusNotifierItems" => state
                    .items
                    .iter()
                    .map(|entry| format!("{}{}", entry.bus_name, entry.object_path))
                    .collect::<Vec<String>>()
                    .to_variant(),
                "IsStatusNotifierHostRegistered" => (!state.hosts.is_empty()).to_variant(),
                "ProtocolVersion" => 0i32.to_variant(),
                _ => ().to_variant(),
            }
        })
        .build();
    if let Err(error) = registration {
        log::warn!("StatusNotifierWatcher: cannot export object: {error}");
        return false;
    }

    // ALLOW_REPLACEMENT | REPLACE, matching upstream `Watcher` ownership: if
    // no watcher exists we own the name now; if another watcher owns it without
    // allowing replacement we stay queued and take over when it disappears.
    let flags = 1u32 | 2u32;
    let reply = bus.call_sync(
        Some("org.freedesktop.DBus"),
        "/org/freedesktop/DBus",
        "org.freedesktop.DBus",
        "RequestName",
        Some(&glib::Variant::tuple_from_iter([
            WATCHER_GROUP.to_variant(),
            flags.to_variant(),
        ])),
        None,
        gio::DBusCallFlags::NONE,
        -1,
        None::<&gio::Cancellable>,
    );
    let owns_name = reply
        .ok()
        .and_then(|reply| reply.child_value(0).get::<u32>())
        .is_some_and(|code| code == 1 || code == 4);
    if owns_name {
        state.borrow_mut().owns_name = true;
        log::debug!("StatusNotifierWatcher: acquired {WATCHER_GROUP}");
    } else {
        log::debug!("StatusNotifierWatcher: external watcher already owns {WATCHER_GROUP}");
    }

    // Follow ownership changes so a queued watcher notices when it becomes
    // primary (e.g. the desktop watcher exited) and stops treating itself as
    // external when another replacement takes over.
    let signal_state = Rc::clone(&state);
    let unique_name = bus.unique_name().map(|name| name.to_string());
    let _ownership_subscription = bus.signal_subscribe(
        Some("org.freedesktop.DBus"),
        Some("org.freedesktop.DBus"),
        Some("NameOwnerChanged"),
        Some("/org/freedesktop/DBus"),
        Some(WATCHER_GROUP),
        gio::DBusSignalFlags::NONE,
        move |_conn, _sender, _path, _iface, _signal, params| {
            let name = params.child_value(0).get::<String>().unwrap_or_default();
            if name != WATCHER_GROUP {
                return;
            }
            let new_owner = params.child_value(2).get::<String>().unwrap_or_default();
            let acquired = unique_name
                .as_deref()
                .is_some_and(|unique| new_owner == unique);
            let mut state = signal_state.borrow_mut();
            let was_owned = state.owns_name;
            state.owns_name = acquired;
            if acquired && !was_owned {
                log::debug!("StatusNotifierWatcher: acquired {WATCHER_GROUP} from queue");
                if !state.hosts.is_empty() {
                    let bus = state.connection.clone();
                    drop(state);
                    emit_watcher_signal(&bus, "StatusNotifierHostRegistered", None);
                }
            } else if !acquired && was_owned {
                log::debug!("StatusNotifierWatcher: lost {WATCHER_GROUP}");
            }
        },
    );

    WATCHER_SERVICE.with(|slot| {
        *slot.borrow_mut() = Some(WatcherService {
            state: Rc::clone(&state),
            _node: node,
            _iface: iface,
        });
    });
    owns_name
}

/// Registers this process as a StatusNotifierHost with whichever watcher owns
/// the well-known name (ours directly, or the external one over D-Bus).
pub fn register_host() -> bool {
    let owns = ensure_watcher();
    let Some(bus) = session_bus() else {
        return false;
    };
    let host_id = HOST_COUNTER.with(|counter| {
        let value = counter.get();
        counter.set(value + 1);
        value
    });
    let object_path = format!("/StatusNotifierHost/{}-{host_id}", std::process::id());
    let local_state = WATCHER_SERVICE.with(|slot| {
        slot.borrow()
            .as_ref()
            .map(|service| Rc::clone(&service.state))
    });
    if let (Some(state), Some(unique_name)) = (local_state.as_ref(), bus.unique_name()) {
        // Record the host in our local watcher state even while queued behind
        // an external watcher so takeover keeps this bar registered.
        add_host_entry(state, &bus, &unique_name, &object_path);
    }
    if owns {
        local_state.is_some()
    } else {
        let params = glib::Variant::tuple_from_iter([object_path.to_variant()]);
        bus.call_sync(
            Some(WATCHER_GROUP),
            WATCHER_PATH,
            WATCHER_GROUP,
            "RegisterStatusNotifierHost",
            Some(&params),
            None,
            gio::DBusCallFlags::NONE,
            1000,
            None::<&gio::Cancellable>,
        )
        .is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn item_service_parsing_matches_sni_rules() {
        assert_eq!(
            parse_item_service(":1.42/org/ayatana/NotificationItem/app", None).unwrap(),
            (
                ":1.42".to_string(),
                "/org/ayatana/NotificationItem/app".to_string()
            )
        );
        assert_eq!(
            parse_item_service(
                "org.freedesktop.StatusNotifierItem-1-1/StatusNotifierItem",
                None
            )
            .unwrap(),
            (
                "org.freedesktop.StatusNotifierItem-1-1".to_string(),
                "/StatusNotifierItem".to_string()
            )
        );
        assert_eq!(
            parse_item_service("/StatusNotifierItem", Some(":1.9")).unwrap(),
            (":1.9".to_string(), "/StatusNotifierItem".to_string())
        );
        assert!(parse_item_service("bad name", None).is_err());
        assert!(parse_item_service("org.foo/no-path", None).is_err());
    }
}
