// prepare_for_sleep.cpp — emit `true` on suspend, `false` on resume.
//
// Upstream subscribes to logind's `PrepareForSleep` signal on the system bus
// and returns a process-wide `SafeSignal<bool>&`.

use std::sync::OnceLock;

use crate::util::safe_signal::SafeSignal;

struct PrepareForSleep {
    signal: SafeSignal<bool>,
    _connection: Option<gio::DBusConnection>,
    _subscription: Option<gio::SignalSubscriptionId>,
}

static INSTANCE: OnceLock<PrepareForSleep> = OnceLock::new();

fn connect() -> PrepareForSleep {
    let signal: SafeSignal<bool> = SafeSignal::new();

    let connection = match gio::bus_get_sync(gio::BusType::System, gio::Cancellable::NONE) {
        Ok(c) => c,
        Err(e) => {
            log::warn!("Unable to connect to the SYSTEM Bus!... {e}");
            return PrepareForSleep {
                signal,
                _connection: None,
                _subscription: None,
            };
        }
    };

    let emit = signal.clone();
    let subscription = connection.signal_subscribe(
        Some("org.freedesktop.login1"),
        Some("org.freedesktop.login1.Manager"),
        Some("PrepareForSleep"),
        Some("/org/freedesktop/login1"),
        None,
        gio::DBusSignalFlags::NONE,
        move |_conn, _sender, _path, _iface, _signal, parameters| {
            if let Some((sleeping,)) = parameters.get::<(bool,)>() {
                emit.emit(sleeping);
            }
        },
    );

    PrepareForSleep {
        signal,
        _connection: Some(connection),
        _subscription: Some(subscription),
    }
}

/// Get a signal emitted with `true` when entering sleep and `false` when
/// exiting.
pub fn prepare_for_sleep() -> &'static SafeSignal<bool> {
    &INSTANCE.get_or_init(connect).signal
}
