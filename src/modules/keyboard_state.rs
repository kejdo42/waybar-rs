// keyboard_state.cpp / keyboard_state.hpp — X11 XKB lock indicators + formats.
// X11 port uses XKB `GetIndicatorState` instead of upstream libinput LED scans.

use std::time::Duration;

use crate::a_module::{AModuleBase, IModule};
use crate::util::format::{format as format_args, ArgStore};
use crate::util::sleeper_thread::SleeperThread;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct LockStates {
    numlock: bool,
    capslock: bool,
    scrolllock: bool,
}

fn is_common_format_icons(config: &serde_json::Value) -> bool {
    let icons = config.get("format-icons");
    icons.and_then(|v| v.as_object()).is_some_and(|obj| {
        obj.get("locked").map(|v| v.is_string()).unwrap_or(false)
            || obj.get("unlocked").map(|v| v.is_string()).unwrap_or(false)
    })
}

fn key_icon_states(config: &serde_json::Value) -> std::collections::HashMap<String, Vec<String>> {
    let mut key_icon_states = std::collections::HashMap::new();
    let icons_cfg = config
        .get("format-icons")
        .cloned()
        .unwrap_or(serde_json::Value::Null);
    if is_common_format_icons(config) {
        let icons = vec![
            icons_cfg
                .get("unlocked")
                .and_then(|v| v.as_str())
                .unwrap_or("unlocked")
                .to_string(),
            icons_cfg
                .get("locked")
                .and_then(|v| v.as_str())
                .unwrap_or("locked")
                .to_string(),
        ];
        key_icon_states.insert("Lock".to_string(), icons);
        return key_icon_states;
    }

    for key in ["numlock", "capslock", "scrolllock"] {
        let map_key = match key.strip_suffix("lock") {
            Some("num") => "Num",
            Some("caps") => "Caps",
            Some("scroll") => "Scroll",
            _ => key,
        }
        .to_string();
        // Upstream `substr(0, len - 4); map_key[0] = toupper(...)`.
        let map_key = match key {
            "numlock" => "Num".to_string(),
            "capslock" => "Caps".to_string(),
            "scrolllock" => "Scroll".to_string(),
            _ => map_key,
        };
        let mut unlocked = "unlocked".to_string();
        let mut locked = "locked".to_string();
        if let Some(obj) = icons_cfg.get(key).and_then(|v| v.as_object()) {
            if let Some(value) = obj.get("unlocked").and_then(|v| v.as_str()) {
                unlocked = value.to_string();
            }
            if let Some(value) = obj.get("locked").and_then(|v| v.as_str()) {
                locked = value.to_string();
            }
        }
        key_icon_states.insert(map_key, vec![unlocked, locked]);
    }
    key_icon_states
}

fn format_for(config: &serde_json::Value, key: &str) -> String {
    if let Some(format) = config.get("format").and_then(|v| v.as_str()) {
        return format.to_string();
    }
    if let Some(format) = config
        .get("format")
        .and_then(|v| v.get(key))
        .and_then(|v| v.as_str())
    {
        return format.to_string();
    }
    "{name} {icon}".to_string()
}

fn named_indicator_on(conn: &x11rb::rust_connection::RustConnection, name: &str) -> Option<bool> {
    use x11rb::protocol::{xkb, xproto};

    let atom = xproto::intern_atom(conn, true, name.as_bytes())
        .ok()?
        .reply()
        .ok()?
        .atom;
    if atom == 0 {
        return None;
    }
    let reply = xkb::get_named_indicator(conn, 0x0100, xkb::LedClass::DFLT_XI_CLASS, 0u16, atom)
        .ok()?
        .reply()
        .ok()?;
    if reply.found {
        Some(reply.on)
    } else {
        None
    }
}

fn read_locks() -> Option<LockStates> {
    use x11rb::protocol::xkb;

    let (conn, _screen_num) = x11rb::connect(None).ok()?;
    let extension = xkb::use_extension(&conn, 1, 0).ok()?.reply().ok()?;
    if !extension.supported {
        return None;
    }

    let named_caps = named_indicator_on(&conn, "Caps Lock");
    let named_num = named_indicator_on(&conn, "Num Lock");
    let named_scroll = named_indicator_on(&conn, "Scroll Lock");
    if let (Some(capslock), Some(numlock), Some(scrolllock)) = (named_caps, named_num, named_scroll)
    {
        return Some(LockStates {
            numlock,
            capslock,
            scrolllock,
        });
    }

    // `XKB_USE_CORE_KBD`; fall back to common indicator order.
    let state = xkb::get_indicator_state(&conn, 0x0100)
        .ok()?
        .reply()
        .ok()?
        .state;
    Some(LockStates {
        capslock: named_caps.unwrap_or((state & (1 << 1)) != 0),
        numlock: named_num.unwrap_or((state & (1 << 2)) != 0),
        scrolllock: named_scroll.unwrap_or((state & (1 << 3)) != 0),
    })
}

pub struct KeyboardState {
    pub base: AModuleBase,
    pub box_: crate::ui::Box,
    pub numlock_label_: crate::ui::Label,
    pub capslock_label_: crate::ui::Label,
    pub scrolllock_label_: crate::ui::Label,
    numlock_format_: String,
    capslock_format_: String,
    scrolllock_format_: String,
    key_icon_states_: std::collections::HashMap<String, Vec<String>>,
    _thread_: SleeperThread,
}

impl KeyboardState {
    pub fn new(
        id: &str,
        _bar_orientation_vertical: bool,
        config: &serde_json::Value,
    ) -> anyhow::Result<Self> {
        let orientation = if _bar_orientation_vertical {
            crate::ui::Orientation::Vertical
        } else {
            crate::ui::Orientation::Horizontal
        };
        // X11 XKB does not filter by libinput `device-path`; `binding-keys`
        // mirrors upstream but is unused on the X11 backend.
        let _device_path = config.get("device-path").and_then(|v| v.as_str());
        let _binding_keys = config.get("binding-keys").cloned();
        let base = AModuleBase::new(
            config,
            "keyboard-state",
            id,
            false,
            !config
                .get("disable-scroll")
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
        );
        let box_ = crate::ui::Box::new(orientation, 0);
        let numlock_label_ = crate::ui::Label::new(None);
        let capslock_label_ = crate::ui::Label::new(None);
        let scrolllock_label_ = crate::ui::Label::new(None);
        box_.set_widget_name("keyboard-state");
        if config
            .get("numlock")
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
        {
            numlock_label_.add_css_class("numlock");
            // Upstream uses GtkBox::pack_end in numlock/capslock/scrolllock
            // order, which visually places later children before earlier
            // end-packed ones (scroll, caps, num).
            box_.prepend(&numlock_label_);
        }
        if config
            .get("capslock")
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
        {
            capslock_label_.add_css_class("capslock");
            box_.prepend(&capslock_label_);
        }
        if config
            .get("scrolllock")
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
        {
            scrolllock_label_.add_css_class("scrolllock");
            box_.prepend(&scrolllock_label_);
        }
        if !id.is_empty() {
            box_.add_css_class(id);
        }
        box_.add_css_class(crate::a_module::MODULE_CLASS);
        base.event_box.append(&box_);

        let interval_ = if config
            .get("interval")
            .map(serde_json::Value::is_u64)
            .unwrap_or(false)
        {
            if let Some(interval) = config.get("interval").and_then(|v| v.as_u64()) {
                log::warn!("keyboard-state: interval is deprecated");
                Duration::from_secs(interval)
            } else {
                Duration::from_secs(1)
            }
        } else {
            Duration::from_secs(1)
        };
        let _ = interval_;

        let mut thread_ = SleeperThread::new();
        let dp = base.dp.clone();
        let handle = thread_.handle();
        let mut thread = std::mem::take(&mut thread_);
        thread.set(move || {
            dp.emit();
            handle.sleep_for(Duration::from_secs(1));
        });
        let thread_ = thread;

        if read_locks().is_none() {
            anyhow::bail!("Failed to find keyboard device");
        }

        Ok(Self {
            base,
            box_,
            numlock_label_,
            capslock_label_,
            scrolllock_label_,
            numlock_format_: format_for(config, "numlock"),
            capslock_format_: format_for(config, "capslock"),
            scrolllock_format_: format_for(config, "scrolllock"),
            key_icon_states_: key_icon_states(config),
            _thread_: thread_,
        })
    }

    fn render_label(
        label: &crate::ui::Label,
        enabled_config: bool,
        name: &str,
        map_key: &str,
        state: bool,
        format: &str,
        key_icon_states_: &std::collections::HashMap<String, Vec<String>>,
    ) {
        if !enabled_config {
            return;
        }
        let Some(icons) = key_icon_states_.get(map_key) else {
            log::warn!("keyboard-state: Missing icon configuration for '{map_key}'");
            return;
        };
        if icons.len() < 2 {
            log::warn!("keyboard-state: Invalid icon vector size for '{map_key}'");
            return;
        }
        let mut args = ArgStore::new();
        args.add(
            "icon",
            if state {
                icons[1].as_str()
            } else {
                icons[0].as_str()
            },
        );
        args.add("name", name);
        let text = format_args(format, &args);
        label.set_markup(&text);
        if state {
            label.add_css_class("locked");
        } else {
            label.remove_css_class("locked");
        }
    }

    pub fn update_inner(&mut self) {
        let locks = read_locks().unwrap_or_default();
        let common_icons = is_common_format_icons(&self.base.config);
        let numlock_map = if common_icons { "Lock" } else { "Num" };
        let capslock_map = if common_icons { "Lock" } else { "Caps" };
        let scrolllock_map = if common_icons { "Lock" } else { "Scroll" };

        let numlock_enabled = self
            .base
            .config
            .get("numlock")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let capslock_enabled = self
            .base
            .config
            .get("capslock")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let scrolllock_enabled = self
            .base
            .config
            .get("scrolllock")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);

        Self::render_label(
            &self.numlock_label_,
            numlock_enabled,
            "Num",
            numlock_map,
            locks.numlock,
            &self.numlock_format_,
            &self.key_icon_states_,
        );
        Self::render_label(
            &self.capslock_label_,
            capslock_enabled,
            "Caps",
            capslock_map,
            locks.capslock,
            &self.capslock_format_,
            &self.key_icon_states_,
        );
        Self::render_label(
            &self.scrolllock_label_,
            scrolllock_enabled,
            "Scroll",
            scrolllock_map,
            locks.scrolllock,
            &self.scrolllock_format_,
            &self.key_icon_states_,
        );
        self.base.update();
    }
}

impl IModule for KeyboardState {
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
