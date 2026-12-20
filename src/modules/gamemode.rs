// gamemode.cpp / gamemode.hpp — Feral GameMode D-Bus `ClientCount`, `format`, `format-alt`, `glyph`, icons.

use std::sync::{Arc, Mutex, MutexGuard};

use gio::prelude::*;

use crate::a_module::{AModuleBase, IModule, ModuleEvent};
use crate::util::format::{format as format_args, ArgStore};
use crate::util::gtk_icon::DefaultGtkIconThemeWrapper;

const DEFAULT_ICON_NAME: &str = "input-gaming-symbolic";
const DEFAULT_FORMAT: &str = "{glyph}";
const DEFAULT_FORMAT_ALT: &str = "{glyph} {count}";
const DEFAULT_TOOLTIP_FORMAT: &str = "Games running: {count}";
const DEFAULT_GLYPH: &str = "󰊴";
const DBUS_NAME: &str = "com.feralinteractive.GameMode";
const DBUS_OBJ_PATH: &str = "/com/feralinteractive/GameMode";
const DBUS_INTERFACE: &str = "org.freedesktop.DBus.Properties";
const DBUS_GET_INTERFACE: &str = "com.feralinteractive.GameMode";

fn locked<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

#[derive(Default)]
struct GamemodeShared {
    game_count: i32,
    gamemode_running: bool,
    get_data_running: bool,
    get_data_again: bool,
}

pub struct Gamemode {
    pub base: AModuleBase,
    format_: String,
    format_alt: String,
    tooltip_format: String,
    glyph: String,
    tooltip: bool,
    hide_not_running: bool,
    use_icon: bool,
    icon_size: u32,
    icon_spacing: u32,
    icon_name: String,
    box_: crate::ui::Box,
    icon_: crate::ui::Image,
    label_: crate::ui::Label,
    shared: Arc<Mutex<GamemodeShared>>,
    show_alt_text: bool,
    last_status: String,
    gamemode_proxy: gio::DBusProxy,
    system_connection: gio::DBusConnection,
    login1_id: Option<gio::SignalSubscriptionId>,
    unwatch_on_drop: Option<Box<dyn FnOnce()>>,
    signal_handler: Option<glib::SignalHandlerId>,
}

impl Gamemode {
    pub fn new(id: &str, config: &serde_json::Value) -> anyhow::Result<Self> {
        let base = AModuleBase::new(config, "gamemode", id, true, false);
        let box_ = crate::ui::Box::new(crate::ui::Orientation::Horizontal, 0);
        let icon_ = crate::ui::Image::new();
        let label_ = crate::ui::Label::new(None);
        box_.append(&icon_);
        box_.append(&label_);
        box_.set_widget_name("gamemode");
        base.event_box.append(&box_);

        let tooltip = config
            .get("tooltip")
            .and_then(|v| v.as_bool())
            .unwrap_or(true);
        box_.set_has_tooltip(tooltip);
        let tooltip_format = config
            .get("tooltip-format")
            .and_then(|v| v.as_str())
            .unwrap_or(DEFAULT_TOOLTIP_FORMAT)
            .to_string();
        let hide_not_running = config
            .get("hide-not-running")
            .and_then(|v| v.as_bool())
            .unwrap_or(true);
        let icon_name = config
            .get("icon-name")
            .and_then(|v| v.as_str())
            .unwrap_or(DEFAULT_ICON_NAME)
            .to_string();
        let icon_spacing = config
            .get("icon-spacing")
            .and_then(|v| v.as_u64())
            .and_then(|v| u32::try_from(v).ok())
            .unwrap_or(4);
        let use_icon = config
            .get("use-icon")
            .and_then(|v| v.as_bool())
            .unwrap_or(true);
        let icon_size = config
            .get("icon-size")
            .and_then(|v| v.as_u64())
            .and_then(|v| u32::try_from(v).ok())
            .unwrap_or(20);
        let format_ = config
            .get("format")
            .and_then(|v| v.as_str())
            .unwrap_or(DEFAULT_FORMAT)
            .to_string();
        let format_alt = config
            .get("format-alt")
            .and_then(|v| v.as_str())
            .unwrap_or(DEFAULT_FORMAT_ALT)
            .to_string();
        let glyph = config
            .get("glyph")
            .and_then(|v| v.as_str())
            .unwrap_or(DEFAULT_GLYPH)
            .to_string();

        let gamemode_proxy = gio::DBusProxy::for_bus_sync(
            gio::BusType::Session,
            gio::DBusProxyFlags::DO_NOT_LOAD_PROPERTIES,
            None,
            DBUS_NAME,
            DBUS_OBJ_PATH,
            DBUS_INTERFACE,
            None::<&gio::Cancellable>,
        )
        .map_err(|e| anyhow::anyhow!("Unable to connect to gamemode DBus!...: {e}"))?;

        let system_connection = gio::bus_get_sync(gio::BusType::System, None::<&gio::Cancellable>)
            .map_err(|e| anyhow::anyhow!("Unable to connect to the SYSTEM Bus!...: {e}"))?;

        let shared = Arc::new(Mutex::new(GamemodeShared::default()));
        let dp = base.dp.clone();

        let signal_proxy = gamemode_proxy.clone();
        let signal_shared = Arc::clone(&shared);
        let signal_dp = dp.clone();
        let signal_handler =
            gamemode_proxy.connect_g_signal(move |_proxy, _sender, signal_name, _arguments| {
                if signal_name == "PropertiesChanged" {
                    get_data_with_proxy(
                        signal_proxy.clone(),
                        Arc::clone(&signal_shared),
                        signal_dp.clone(),
                    );
                    signal_dp.emit();
                }
            });

        let sleep_shared = Arc::clone(&shared);
        let sleep_dp = dp.clone();
        let sleep_proxy = gamemode_proxy.clone();
        let login1_id = system_connection.signal_subscribe(
            Some("org.freedesktop.login1"),
            Some("org.freedesktop.login1.Manager"),
            Some("PrepareForSleep"),
            Some("/org/freedesktop/login1"),
            None,
            gio::DBusSignalFlags::NONE,
            move |_connection, _sender, _path, _interface, _signal, parameters| {
                if parameters.child_value(0).get::<bool>() == Some(false) {
                    get_data_with_proxy(
                        sleep_proxy.clone(),
                        Arc::clone(&sleep_shared),
                        sleep_dp.clone(),
                    );
                    sleep_dp.emit();
                }
            },
        );

        let appear_shared = Arc::clone(&shared);
        let appear_dp = dp.clone();
        let appear_proxy = gamemode_proxy.clone();
        let vanished_shared = Arc::clone(&shared);
        let vanished_dp = dp.clone();
        let gamemode_watcher_id = gio::bus_watch_name(
            gio::BusType::Session,
            DBUS_NAME,
            gio::BusNameWatcherFlags::AUTO_START,
            move |_connection, _name, _owner| {
                locked(&appear_shared).gamemode_running = true;
                get_data_with_proxy(
                    appear_proxy.clone(),
                    Arc::clone(&appear_shared),
                    appear_dp.clone(),
                );
                appear_dp.emit();
            },
            move |_connection, _name| {
                let mut shared = locked(&vanished_shared);
                shared.gamemode_running = false;
                shared.game_count = 0;
                vanished_dp.emit();
            },
        );

        Ok(Self {
            base,
            format_,
            format_alt,
            tooltip_format,
            glyph,
            tooltip,
            hide_not_running,
            use_icon,
            icon_size,
            icon_spacing,
            icon_name,
            box_,
            icon_,
            label_,
            shared,
            show_alt_text: false,
            last_status: String::new(),
            gamemode_proxy,
            system_connection,
            login1_id: Some(login1_id),
            unwatch_on_drop: Some(Box::new(move || gio::bus_unwatch_name(gamemode_watcher_id))),
            signal_handler: Some(signal_handler),
        })
    }

    pub fn handle_toggle(&mut self, _e: ModuleEvent) -> bool {
        self.show_alt_text = !self.show_alt_text;
        self.base.dp.emit();
        true
    }

    pub fn update_inner(&mut self) {
        let (gamemode_running, game_count) = {
            let shared = locked(&self.shared);
            (shared.gamemode_running, shared.game_count)
        };
        if !gamemode_running || (game_count <= 0 && self.hide_not_running) {
            self.base.event_box.set_visible(false);
            return;
        }
        self.base.event_box.set_visible(true);

        let status = if gamemode_running && game_count > 0 {
            "running"
        } else {
            ""
        };
        if !self.last_status.is_empty() && self.box_.has_css_class(&self.last_status) {
            self.box_.remove_css_class(&self.last_status);
        }
        if !status.is_empty() && !self.box_.has_css_class(status) {
            self.box_.add_css_class(status);
        }
        self.last_status = status.to_string();

        let mut tooltip_args = ArgStore::new();
        tooltip_args.add("count", i32::try_from(game_count).unwrap_or(0));
        if self.tooltip {
            self.box_
                .set_tooltip_markup(Some(&format_args(&self.tooltip_format, &tooltip_args)));
        }

        let count_text = if game_count > 0 {
            game_count.to_string()
        } else {
            String::new()
        };
        let mut args = ArgStore::new();
        args.add(
            "glyph",
            if self.use_icon {
                ""
            } else {
                self.glyph.as_str()
            },
        );
        args.add("count", count_text);
        let rendered = format_args(
            if self.show_alt_text {
                &self.format_alt
            } else {
                &self.format_
            },
            &args,
        );
        self.label_.set_markup(&rendered);

        if self.use_icon {
            let mut icon_name = self.icon_name.clone();
            if !DefaultGtkIconThemeWrapper::has_icon(&icon_name) {
                icon_name = DEFAULT_ICON_NAME.to_string();
            }
            self.icon_name = icon_name.clone();
            self.icon_.set_icon_name(Some(&icon_name));
            let spacing = i32::try_from(self.icon_spacing).unwrap_or(0);
            self.box_.set_spacing(spacing);
            let size = i32::try_from(self.icon_size).unwrap_or(0);
            self.icon_.set_pixel_size(size);
        } else {
            self.box_.set_spacing(0);
            self.icon_.set_pixel_size(0);
        }
        self.base.update();
    }
}

fn get_data_with_proxy(
    proxy: gio::DBusProxy,
    shared: Arc<Mutex<GamemodeShared>>,
    dp: crate::util::coalescing_dispatcher::CoalescingDispatcher,
) {
    let running = locked(&shared).gamemode_running;
    if !running {
        locked(&shared).game_count = 0;
        return;
    }
    if locked(&shared).get_data_running {
        locked(&shared).get_data_again = true;
        return;
    }
    locked(&shared).get_data_running = true;

    let params = glib::Variant::tuple_from_iter([
        DBUS_GET_INTERFACE.to_variant(),
        "ClientCount".to_variant(),
    ]);
    let callback_shared = Arc::clone(&shared);
    let callback_proxy = proxy.clone();
    let callback_dp = dp.clone();
    proxy.call(
        "Get",
        Some(&params),
        gio::DBusCallFlags::NONE,
        -1,
        None::<&gio::Cancellable>,
        move |result| {
            let mut count = 0i32;
            match result {
                Ok(data) => {
                    if let Some(variant) = data.child_value(0).get::<glib::Variant>() {
                        if let Some(value) = variant.get::<i32>() {
                            count = value;
                        }
                    }
                }
                Err(err) => log::error!("Gamemode Error {err}"),
            }
            let again = {
                let mut shared = locked(&callback_shared);
                shared.game_count = count;
                shared.get_data_running = false;
                let again = shared.get_data_again;
                shared.get_data_again = false;
                again
            };
            callback_dp.emit();
            if again {
                get_data_with_proxy(callback_proxy, callback_shared, callback_dp);
            }
        },
    );
}

impl IModule for Gamemode {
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
    fn handle_toggle(&mut self, e: ModuleEvent) -> bool {
        Gamemode::handle_toggle(self, e)
    }
}

impl Drop for Gamemode {
    fn drop(&mut self) {
        if let Some(handler) = self.signal_handler.take() {
            self.gamemode_proxy.disconnect(handler);
        }
        if let Some(unwatch) = self.unwatch_on_drop.take() {
            unwatch();
        }
        if let Some(login1_id) = self.login1_id.take() {
            self.system_connection.signal_unsubscribe(login1_id);
        }
    }
}
