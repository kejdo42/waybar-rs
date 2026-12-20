//! hyprland/submap — active Hyprland submap label.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use crate::a_label::ALabel;
use crate::a_module::{AModuleBase, IModule, ModuleEvent};
use crate::modules::hyprland::backend::{Backend, EventCallback, EVENT_RECONNECT};
use crate::util::format::{format as format_args, ArgStore};

enum SubmapMessage {
    Name(String),
    Reconnect,
}

pub struct HyprlandSubmap {
    label_base: ALabel,
    submap: String,
    icon: String,
    prev_submap: String,
    always_on: bool,
    default_submap: String,
    icons: HashMap<String, String>,
    pending: Arc<Mutex<Vec<SubmapMessage>>>,
    registration_ids: Vec<usize>,
}

/// Mirrors upstream `Submap::setSubmap`: the icon is resolved from the
/// incoming submap name before an empty name is replaced by `default-submap`
/// when `always-on` is enabled.
fn resolve_submap(
    icons: &HashMap<String, String>,
    name: &str,
    always_on: bool,
    default_submap: &str,
) -> (String, String) {
    let icon = icons.get(name).cloned().unwrap_or_default();
    let submap = if name.is_empty() && always_on {
        default_submap.to_string()
    } else {
        name.to_string()
    };
    (submap, icon)
}

impl HyprlandSubmap {
    pub fn new(id: &str, config: &serde_json::Value) -> Self {
        let label_base = ALabel::new(config, "submap", id, "{}", 0, true, false, false);
        let always_on = config
            .get("always-on")
            .and_then(|value| value.as_bool())
            .unwrap_or(false);
        let default_submap = config
            .get("default-submap")
            .and_then(|value| value.as_str())
            .unwrap_or("Default")
            .to_string();
        let mut icons = HashMap::new();
        if let Some(object) = config.get("icons").and_then(|value| value.as_object()) {
            for (key, value) in object {
                if let Some(icon) = value.as_str() {
                    icons.insert(key.clone(), icon.to_string());
                }
            }
        }
        let mut module = Self {
            label_base,
            submap: String::new(),
            icon: String::new(),
            prev_submap: String::new(),
            always_on,
            default_submap,
            icons,
            pending: Arc::new(Mutex::new(Vec::new())),
            registration_ids: Vec::new(),
        };
        module.refresh_from_ipc();
        let ipc = Backend::instance();
        let dp = module.label_base.base.dp.clone();
        let pending = Arc::clone(&module.pending);
        let callback: EventCallback = Arc::new(move |event| {
            if event == EVENT_RECONNECT {
                pending.lock().unwrap().push(SubmapMessage::Reconnect);
                dp.emit();
                return;
            }
            if let Some((name, payload)) = event.split_once(">>") {
                if name == "submap" {
                    pending
                        .lock()
                        .unwrap()
                        .push(SubmapMessage::Name(payload.to_string()));
                    dp.emit();
                }
            }
        });
        module
            .registration_ids
            .push(ipc.register("submap", Arc::clone(&callback)));
        module
            .registration_ids
            .push(ipc.register(EVENT_RECONNECT, callback));
        module
    }

    pub fn refresh_from_ipc(&mut self) {
        let ipc = Backend::instance();
        let mut name = ipc
            .query("submap")
            .map(|value| value.trim().to_string())
            .unwrap_or_default();
        if name == "default" || name == "unknown request" {
            name.clear();
        }
        self.set_submap(&name);
    }

    pub fn set_submap(&mut self, name: &str) {
        let (submap, icon) =
            resolve_submap(&self.icons, name, self.always_on, &self.default_submap);
        self.submap = submap;
        self.icon = icon;
    }

    pub fn update_inner(&mut self) {
        if !self.prev_submap.is_empty() {
            self.label_base.label.remove_css_class(&self.prev_submap);
        }
        if !self.submap.is_empty() {
            self.label_base.label.add_css_class(&self.submap);
        }
        self.prev_submap = self.submap.clone();

        if self.submap.is_empty() {
            self.label_base.base.event_box.set_visible(false);
        } else {
            let mut args = ArgStore::new();
            args.add("submap", self.submap.clone());
            args.add("icon", self.icon.clone());
            let rendered = format_args(&self.label_base.format, &args);
            self.label_base.set_label_markup(&rendered);
            if self.label_base.base.tooltip_enabled() {
                self.label_base.set_tooltip_markup(&self.submap);
            }
            self.label_base.base.event_box.set_visible(true);
        }
        self.label_base.base.update();
    }
}

impl IModule for HyprlandSubmap {
    fn base(&self) -> &AModuleBase {
        &self.label_base.base
    }

    fn base_mut(&mut self) -> &mut AModuleBase {
        &mut self.label_base.base
    }

    fn update(&mut self) {
        let messages = std::mem::take(&mut *self.pending.lock().unwrap());
        for message in messages {
            match message {
                SubmapMessage::Name(name) => self.set_submap(&name),
                SubmapMessage::Reconnect => self.refresh_from_ipc(),
            }
        }
        self.update_inner();
    }

    fn widget(&self) -> &crate::ui::Widget {
        self.label_base.base.event_box.as_ref()
    }

    fn do_action(&mut self, _name: &str) {}

    fn handle_toggle(&mut self, event: ModuleEvent) -> bool {
        self.label_base.handle_toggle(event)
    }
}

impl Drop for HyprlandSubmap {
    fn drop(&mut self) {
        let ipc = Backend::instance();
        for id in self.registration_ids.drain(..) {
            ipc.unregister(id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn always_on_uses_default_submap_but_keeps_incoming_icon_lookup() {
        let icons: HashMap<String, String> = [
            ("Default".to_string(), "D".to_string()),
            ("special".to_string(), "S".to_string()),
        ]
        .into_iter()
        .collect();
        let (submap, icon) = resolve_submap(&icons, "", true, "Default");
        assert_eq!(submap, "Default");
        assert_eq!(icon, "");

        let (submap, icon) = resolve_submap(&icons, "special", true, "Default");
        assert_eq!(submap, "special");
        assert_eq!(icon, "S");
    }

    #[test]
    fn without_always_on_empty_submap_stays_empty() {
        let icons: HashMap<String, String> = [("Default".to_string(), "D".to_string())]
            .into_iter()
            .collect();
        let (submap, icon) = resolve_submap(&icons, "", false, "Default");
        assert_eq!(submap, "");
        assert_eq!(icon, "");
        let (submap, icon) = resolve_submap(&icons, "Default", false, "Default");
        assert_eq!(submap, "Default");
        assert_eq!(icon, "D");
    }
}
