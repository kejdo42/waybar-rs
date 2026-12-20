// sni/menu.rs — com.canonical.dbusmenu client used by tray context menus.

use std::time::{SystemTime, UNIX_EPOCH};

use gio::prelude::*;

const DBUSMENU_IFACE: &str = "com.canonical.dbusmenu";
const CALL_TIMEOUT_MS: i32 = 600;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MenuEntry {
    pub id: i32,
    pub label: String,
    pub enabled: bool,
    pub separator: bool,
    pub toggle_type: Option<String>,
    pub toggle_state: Option<i32>,
    pub children: Vec<MenuEntry>,
}

impl MenuEntry {
    pub fn is_checked(&self) -> Option<bool> {
        self.toggle_type
            .as_ref()
            .map(|_| self.toggle_state.unwrap_or(0) == 1)
    }
}

/// Fetches a dbusmenu layout from `service` at `menu_path`. Returns `None`
/// when the item does not serve a usable menu.
pub fn fetch_menu(
    bus: &gio::DBusConnection,
    service: &str,
    menu_path: &str,
) -> Option<Vec<MenuEntry>> {
    if menu_path.is_empty() {
        return None;
    }
    // Some clients populate their menu lazily in AboutToShow.
    let about = glib::Variant::tuple_from_iter([0i32.to_variant()]);
    let _ = bus.call_sync(
        Some(service),
        menu_path,
        DBUSMENU_IFACE,
        "AboutToShow",
        Some(&about),
        None,
        gio::DBusCallFlags::NONE,
        CALL_TIMEOUT_MS,
        None::<&gio::Cancellable>,
    );

    let params = glib::Variant::tuple_from_iter([
        0i32.to_variant(),
        (-1i32).to_variant(),
        Vec::<String>::new().to_variant(),
    ]);
    let reply = bus
        .call_sync(
            Some(service),
            menu_path,
            DBUSMENU_IFACE,
            "GetLayout",
            Some(&params),
            None,
            gio::DBusCallFlags::NONE,
            CALL_TIMEOUT_MS,
            None::<&gio::Cancellable>,
        )
        .map_err(|error| {
            log::debug!("Tray menu GetLayout failed for {service}{menu_path}: {error}")
        })
        .ok()?;
    // `(u revision, (i id, a{sv} properties, av children))`
    let root = parse_layout(&reply.child_value(1))?;
    Some(filter_visible(root.children))
}

fn filter_visible(entries: Vec<MenuEntry>) -> Vec<MenuEntry> {
    entries
        .into_iter()
        .filter(|entry| entry.separator || !entry.label.is_empty() || !entry.children.is_empty())
        .map(|mut entry| {
            entry.children = filter_visible(entry.children);
            entry
        })
        .collect()
}

fn parse_layout(node: &glib::Variant) -> Option<MenuEntry> {
    if node.n_children() < 3 {
        return None;
    }
    let id = node.child_value(0).try_get::<i32>().ok()?;
    let props = node.child_value(1);

    let mut label = String::new();
    let mut enabled = true;
    let mut visible = true;
    let mut separator = false;
    let mut toggle_type = None;
    let mut toggle_state = None;

    for i in 0..props.n_children() {
        let entry = props.child_value(i);
        if entry.n_children() < 2 {
            continue;
        }
        let key = entry.child_value(0).str().unwrap_or_default().to_string();
        let raw = entry.child_value(1);
        let value = raw.try_get::<glib::Variant>().unwrap_or(raw);
        match key.as_str() {
            "label" => {
                if let Some(text) = value.str() {
                    label = text.to_string();
                }
            }
            "enabled" => {
                if let Ok(value) = value.try_get::<bool>() {
                    enabled = value;
                }
            }
            "visible" => {
                if let Ok(value) = value.try_get::<bool>() {
                    visible = value;
                }
            }
            "type" => {
                separator = value.str() == Some("separator");
            }
            "toggle-type" => {
                toggle_type = value.str().map(str::to_string);
            }
            "toggle-state" => {
                toggle_state = value.try_get::<i32>().ok();
            }
            _ => {}
        }
    }

    if !visible {
        return None;
    }

    let children_variant = node.child_value(2);
    let mut children = Vec::new();
    for i in 0..children_variant.n_children() {
        let raw = children_variant.child_value(i);
        let child = raw.try_get::<glib::Variant>().unwrap_or(raw);
        if let Some(parsed) = parse_layout(&child) {
            children.push(parsed);
        }
    }

    Some(MenuEntry {
        id,
        label,
        enabled,
        separator,
        toggle_type,
        toggle_state,
        children,
    })
}

/// Sends a `clicked` event for a dbusmenu item.
pub fn activate_item(bus: &gio::DBusConnection, service: &str, menu_path: &str, id: i32) {
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as u32)
        .unwrap_or(0);
    let data = glib::Variant::from_variant(&0i32.to_variant());
    let params = glib::Variant::tuple_from_iter([
        id.to_variant(),
        "clicked".to_variant(),
        data,
        timestamp.to_variant(),
    ]);
    if let Err(error) = bus.call_sync(
        Some(service),
        menu_path,
        DBUSMENU_IFACE,
        "Event",
        Some(&params),
        None,
        gio::DBusCallFlags::NONE,
        CALL_TIMEOUT_MS,
        None::<&gio::Cancellable>,
    ) {
        log::warn!("Tray menu click failed for {service}{menu_path} (item {id}): {error}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn leaf(id: i32, label: &str) -> glib::Variant {
        let dict = glib::VariantDict::new(None);
        dict.insert_value("label", &label.to_variant());
        let props = dict.end();
        let children = Vec::<glib::Variant>::new().to_variant();
        glib::Variant::tuple_from_iter([id.to_variant(), props, children])
    }

    #[test]
    fn parses_labels_toggles_and_nested_children() {
        let leaf_a = leaf(1, "Open");
        let leaf_b = leaf(2, "Quit");

        let props = glib::VariantDict::new(None);
        props.insert_value("toggle-type", &"checkmark".to_variant());
        props.insert_value("toggle-state", &1i32.to_variant());
        props.insert_value("label", &"Rule".to_variant());
        let props = props.end();
        let children = vec![leaf_a, leaf_b].to_variant();
        let node = glib::Variant::tuple_from_iter([3i32.to_variant(), props, children]);

        let parsed = parse_layout(&node).expect("layout node");
        assert_eq!(parsed.id, 3);
        assert_eq!(parsed.label, "Rule");
        assert_eq!(parsed.is_checked(), Some(true));
        assert_eq!(parsed.children.len(), 2);
        assert_eq!(parsed.children[1].label, "Quit");
        assert_eq!(parsed.children[1].is_checked(), None);
    }

    #[test]
    fn parses_separator_and_disabled_state() {
        let props = glib::VariantDict::new(None);
        props.insert_value("type", &"separator".to_variant());
        props.insert_value("enabled", &false.to_variant());
        props.insert_value("visible", &true.to_variant());
        let props = props.end();
        let node = glib::Variant::tuple_from_iter([
            7i32.to_variant(),
            props,
            Vec::<glib::Variant>::new().to_variant(),
        ]);
        let parsed = parse_layout(&node).expect("separator");
        assert!(parsed.separator);
        assert!(!parsed.enabled);
    }
}
