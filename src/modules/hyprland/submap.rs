// hyprland/submap — active Hyprland submap label.
//
// There is no Hyprland IPC on the X11 target, so no submap events arrive.
// The module still honours `always-on` / `default-submap` and renders the
// configured default submap (or the configured icon for it) in that mode.

use std::collections::HashMap;

use crate::a_label::ALabel;
use crate::a_module::{AModuleBase, IModule, ModuleEvent};
use crate::util::format::{format as format_args, ArgStore};

pub struct HyprlandSubmap {
    label_base: ALabel,
    submap: String,
    icon: String,
    prev_submap: String,
    always_on: bool,
    default_submap: String,
    icons: HashMap<String, String>,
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
        };
        // `initSubmap` on a compositor with no active submap yields an empty
        // name, which `set_submap` replaces with `default-submap` when
        // `always-on` is enabled.
        module.set_submap("");
        module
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
        // Upstream looks up the icon for the empty incoming name, not the
        // substituted default submap.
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
