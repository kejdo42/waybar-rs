// portal.hpp / portal.cpp — xdg-desktop-portal appearance watching.

use std::cell::RefCell;
use std::fmt;
use std::rc::Rc;
use std::time::Duration;

use gio::prelude::*;
use glib::Variant;

use crate::util::safe_signal::SafeSignal;

pub const PORTAL_BUS_NAME: &str = "org.freedesktop.portal.Desktop";
pub const PORTAL_OBJ_PATH: &str = "/org/freedesktop/portal/desktop";
pub const PORTAL_INTERFACE: &str = "org.freedesktop.portal.Settings";
pub const PORTAL_NAMESPACE: &str = "org.freedesktop.appearance";
pub const PORTAL_KEY: &str = "color-scheme";
pub const APPEARANCE_HOLD_OFF_MS: u32 = 200;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Appearance {
    #[default]
    Unknown = 0,
    Dark = 1,
    Light = 2,
}

impl Appearance {
    fn from_u32(value: u32) -> Self {
        match value {
            1 => Appearance::Dark,
            2 => Appearance::Light,
            _ => Appearance::Unknown,
        }
    }
}

impl fmt::Display for Appearance {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self {
            Appearance::Light => "light",
            Appearance::Dark => "dark",
            _ => "unknown",
        };
        f.write_str(name)
    }
}

struct PortalShared {
    current_mode: Appearance,
    pending_mode: Appearance,
    hold_off_timer: Option<glib::SourceId>,
    signal_appearance_changed: SafeSignal<Appearance>,
}

pub struct Portal {
    proxy: gio::DBusProxy,
    shared: Rc<RefCell<PortalShared>>,
}

impl Portal {
    pub fn new() -> anyhow::Result<Self> {
        let connection = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE)?;
        let proxy = gio::DBusProxy::for_bus_sync(
            gio::BusType::Session,
            gio::DBusProxyFlags::DO_NOT_AUTO_START,
            None::<&gio::DBusInterfaceInfo>,
            PORTAL_BUS_NAME,
            PORTAL_OBJ_PATH,
            PORTAL_INTERFACE,
            gio::Cancellable::NONE,
        )?;
        let _ = connection;

        let shared = Rc::new(RefCell::new(PortalShared {
            current_mode: Appearance::Unknown,
            pending_mode: Appearance::Unknown,
            hold_off_timer: None,
            signal_appearance_changed: SafeSignal::new(),
        }));

        // Without DO_NOT_AUTO_START the proxy asks the bus to spawn the portal
        // and waits for it, so a slow portal delays the whole bar. Watch for
        // the name instead, which also covers a portal that only shows up
        // later.
        {
            let shared = Rc::clone(&shared);
            let proxy_for_refresh = proxy.clone();
            proxy.connect_notify_local(Some("g-name-owner"), move |_proxy, _pspec| {
                refresh_appearance(&proxy_for_refresh, &shared);
            });
        }

        {
            let shared = Rc::clone(&shared);
            proxy.connect_local("g-signal", false, move |args| {
                let sender_name = args
                    .get(1)
                    .and_then(|v| v.get::<String>().ok())
                    .unwrap_or_default();
                let signal_name = args
                    .get(2)
                    .and_then(|v| v.get::<String>().ok())
                    .unwrap_or_default();
                let parameters = args
                    .get(3)
                    .and_then(|v| v.get::<Variant>().ok())
                    .unwrap_or_else(|| Variant::tuple_from_iter(Vec::<Variant>::new()));
                on_signal(&shared, &sender_name, &signal_name, &parameters);
                None
            });
        }

        let portal = Self { proxy, shared };
        portal.refresh_appearance();
        Ok(portal)
    }

    pub fn refresh_appearance(&self) {
        refresh_appearance(&self.proxy, &self.shared);
    }

    pub fn get_appearance(&self) -> Appearance {
        self.shared.borrow().current_mode
    }

    pub fn signal_appearance_changed(&self) -> SafeSignal<Appearance> {
        self.shared.borrow().signal_appearance_changed.clone()
    }
}

fn read_params() -> Variant {
    // `org.freedesktop.portal.Settings.Read` takes `(ss)`: namespace, key.
    // `(Variant, Variant).to_variant()` would produce `(vv)` and the portal
    // rejects it with InvalidArgs.
    Variant::tuple_from_iter([PORTAL_NAMESPACE.to_variant(), PORTAL_KEY.to_variant()])
}

fn refresh_appearance(proxy: &gio::DBusProxy, shared: &Rc<RefCell<PortalShared>>) {
    let name_owner = proxy
        .name_owner()
        .map(|o| o.to_string())
        .unwrap_or_default();
    if name_owner.is_empty() {
        // Nothing is serving the portal yet; the `g-name-owner` handler will
        // call us back if something does.
        return;
    }

    let params = read_params();
    let method = format!("{PORTAL_INTERFACE}.Read");
    let shared = Rc::clone(shared);
    proxy.call(
        &method,
        Some(&params),
        gio::DBusCallFlags::NONE,
        -1,
        gio::Cancellable::NONE,
        move |result| on_appearance_received(&shared, result),
    );
}

fn on_appearance_received(
    shared: &Rc<RefCell<PortalShared>>,
    result: Result<Variant, glib::Error>,
) {
    let response = match result {
        Ok(response) => response,
        Err(e) => {
            log::info!("Unable to receive desktop appearance: {e}");
            return;
        }
    };

    // Unfortunately, the response is triple-nested, with type (v<v<uint32_t>>),
    // so we have to unwrap it three times. This is a variation from the
    // freedesktop standard (it should only be doubly nested) but all
    // implementations appear to do so.
    //
    // xdg-desktop-portal 1.17 adds `ReadOne`; switch when available.
    if response.type_().as_str() != "(v)" {
        log::error!(
            "Unexpected appearance reply type: {}",
            response.type_().as_str()
        );
        return;
    }
    match extract_nested_u32(response.child_value(0), 2) {
        Some(mode) => set_appearance(shared, Appearance::from_u32(mode)),
        None => log::error!("Unexpected appearance variant format"),
    }
}

/// Unwrap `unwraps` layers of `v`, then read `u32`.
fn extract_nested_u32(mut value: Variant, unwraps: usize) -> Option<u32> {
    for _ in 0..unwraps {
        if value.type_().as_str() != "v" {
            return None;
        }
        value = value.child_value(0);
    }
    if value.type_().as_str() != "u" {
        return None;
    }
    value.get::<u32>()
}

fn on_signal(
    shared: &Rc<RefCell<PortalShared>>,
    _sender_name: &str,
    signal_name: &str,
    parameters: &Variant,
) {
    log::debug!("Received signal {signal_name}");
    if signal_name != "SettingChanged" || parameters.type_().as_str() != "(ssv)" {
        return;
    }
    if parameters.n_children() < 3 {
        return;
    }
    let nspcv = parameters.child_value(0);
    let keyv = parameters.child_value(1);
    let valuev = parameters.child_value(2);

    let Some(nspc) = nspcv.get::<String>() else {
        return;
    };
    let Some(key) = keyv.get::<String>() else {
        return;
    };
    if nspc != PORTAL_NAMESPACE || key != PORTAL_KEY {
        return;
    }

    if valuev.type_().as_str() != "v" {
        return;
    }
    let inner = valuev.child_value(0);
    if inner.type_().as_str() != "u" {
        return;
    }
    let Some(mode) = inner.get::<u32>() else {
        return;
    };
    set_appearance(shared, Appearance::from_u32(mode));
}

/// Each change reloads the theme and style sheet, so the first one is announced
/// at once and the ones that follow are coalesced into one per hold-off
/// interval, for the latest value.
fn set_appearance(shared: &Rc<RefCell<PortalShared>>, new_mode: Appearance) {
    shared.borrow_mut().pending_mode = new_mode;
    if shared.borrow().hold_off_timer.is_some() {
        return;
    }
    if !announce_appearance(shared) {
        return;
    }

    let shared_for_timer = Rc::clone(shared);
    let id = glib::timeout_add_local(
        Duration::from_millis(APPEARANCE_HOLD_OFF_MS.into()),
        move || {
            if announce_appearance(&shared_for_timer) {
                glib::ControlFlow::Continue
            } else {
                shared_for_timer.borrow_mut().hold_off_timer = None;
                glib::ControlFlow::Break
            }
        },
    );
    shared.borrow_mut().hold_off_timer = Some(id);
}

/// Returns whether there was a change, which keeps the hold-off timer running.
fn announce_appearance(shared: &Rc<RefCell<PortalShared>>) -> bool {
    let pending = shared.borrow().pending_mode;
    if pending == shared.borrow().current_mode {
        return false;
    }
    log::info!("Received new appearance '{pending}'");
    let signal = {
        let mut shared = shared.borrow_mut();
        shared.current_mode = pending;
        shared.signal_appearance_changed.clone()
    };
    signal.emit(pending);
    true
}

impl Drop for Portal {
    fn drop(&mut self) {
        if let Some(id) = self.shared.borrow_mut().hold_off_timer.take() {
            crate::util::remove_source(id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn portal_read_arguments_are_two_strings() {
        let params = read_params();
        assert_eq!(params.type_().as_str(), "(ss)");
        assert_eq!(
            params.child_value(0).get::<String>().as_deref(),
            Some(PORTAL_NAMESPACE)
        );
        assert_eq!(
            params.child_value(1).get::<String>().as_deref(),
            Some(PORTAL_KEY)
        );
    }
}
