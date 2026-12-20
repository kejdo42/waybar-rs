// sni/item.rs — a single StatusNotifierItem.

use std::sync::Arc;

use gio::prelude::*;

const ITEM_IFACE: &str = "org.kde.StatusNotifierItem";
const DEFAULT_ITEM_PATH: &str = "/StatusNotifierItem";
const CALL_TIMEOUT_MS: i32 = 1000;
const PROPERTY_TIMEOUT_MS: i32 = 300;
/// SNI apps may send huge pixmaps (ZCode sends 1024×1024); scale once so the
/// tray document and engine image cache never have to hold megabytes.
const PIXMAP_MAX_SIDE: u32 = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrayClick {
    Menu,
    Activate,
    SecondaryActivate,
    None,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IconPixmap {
    pub key: String,
    pub width: u32,
    pub height: u32,
    /// Straight RGBA8 pixels.
    pub pixels: Arc<[u8]>,
}

#[derive(Clone, Debug)]
pub struct Item {
    /// The watcher entry as published (`service/path`, or just `service`).
    pub service: String,
    /// D-Bus object path of the item (the part after the service name).
    pub path: String,
    pub id: String,
    pub title: String,
    pub icon_name: String,
    /// Optional per-item icon theme directory published by the application.
    pub icon_theme_path: String,
    /// `Passive`, `Active` or `NeedsAttention`.
    pub status: String,
    /// Object path of the item's `com.canonical.dbusmenu` menu, if any.
    pub menu: String,
    /// Upstream defaults to `true` when the property is absent: items built
    /// with libappindicator export a menu but do not implement Activate.
    pub item_is_menu: bool,
    /// Fallback for apps (e.g. Electron/ZCode) that publish IconPixmap only.
    pub icon_pixmap: Option<IconPixmap>,
    pub attention_icon_name: String,
    pub attention_icon_pixmap: Option<IconPixmap>,
    pub tooltip_title: String,
    pub tooltip_description: String,
}

impl Item {
    pub fn new(entry: String, bus: &gio::DBusConnection) -> Self {
        Self::new_with_previous(entry, bus, None)
    }

    pub fn new_with_previous(
        entry: String,
        bus: &gio::DBusConnection,
        previous: Option<&Item>,
    ) -> Self {
        // `org.kde.StatusNotifierWatcher` publishes entries as
        // `<bus-name><object-path>` (for example
        // `:1.38/org/ayatana/NotificationItem/FlClashX` or
        // `org.freedesktop.StatusNotifierItem-123-1/StatusNotifierItem`).
        // The D-Bus destination is the bus name before the first `/`.
        let (service, path) = match entry.split_once('/') {
            Some((service, rest)) => (service.to_string(), format!("/{rest}")),
            None => (entry, DEFAULT_ITEM_PATH.to_string()),
        };
        let previous = previous.filter(|item| item.service == service && item.path == path);
        let id = property(bus, &service, &path, "Id").unwrap_or_default();
        let title = property(bus, &service, &path, "Title").unwrap_or_default();
        let icon_name = property(bus, &service, &path, "IconName").unwrap_or_default();
        let icon_theme_path = property(bus, &service, &path, "IconThemePath").unwrap_or_default();
        let status =
            property(bus, &service, &path, "Status").unwrap_or_else(|| "Active".to_string());
        let menu = property(bus, &service, &path, "Menu").unwrap_or_default();
        let item_is_menu = property_bool(bus, &service, &path, "ItemIsMenu").unwrap_or(true);
        // Always retain IconPixmap as a fallback: many items publish a theme
        // name that is missing on the host but valid pixel data alongside it.
        let icon_pixmap = previous
            .filter(|item| item.status == status && item.icon_name == icon_name)
            .and_then(|item| item.icon_pixmap.clone())
            .or_else(|| {
                read_property(bus, &service, &path, "IconPixmap")
                    .and_then(|value| parse_icon_pixmaps(&value, &format!("sni:{service}:{path}")))
            });
        let (tooltip_title, tooltip_description) = read_property(bus, &service, &path, "ToolTip")
            .as_ref()
            .map(parse_tooltip)
            .unwrap_or_default();
        let attention_icon_name =
            property(bus, &service, &path, "AttentionIconName").unwrap_or_default();
        let needs_attention = status.eq_ignore_ascii_case("NeedsAttention");
        let attention_icon_pixmap = if needs_attention {
            previous
                .filter(|item| {
                    item.status.eq_ignore_ascii_case("NeedsAttention")
                        && item.attention_icon_name == attention_icon_name
                })
                .and_then(|item| item.attention_icon_pixmap.clone())
                .or_else(|| {
                    read_property(bus, &service, &path, "AttentionIconPixmap").and_then(|value| {
                        parse_icon_pixmaps(&value, &format!("sni-attention:{service}:{path}"))
                    })
                })
        } else {
            None
        };
        Self {
            service,
            path,
            id,
            title,
            icon_name,
            icon_theme_path,
            status,
            menu,
            item_is_menu,
            icon_pixmap,
            attention_icon_name,
            attention_icon_pixmap,
            tooltip_title,
            tooltip_description,
        }
    }

    pub fn click_action(&self, button: u32) -> TrayClick {
        match button {
            1 if self.item_is_menu => TrayClick::Menu,
            1 => TrayClick::Activate,
            2 => TrayClick::SecondaryActivate,
            3 => TrayClick::Menu,
            _ => TrayClick::None,
        }
    }

    pub fn activate(&self, bus: &gio::DBusConnection, x: i32, y: i32) -> bool {
        let params = glib::Variant::tuple_from_iter([x.to_variant(), y.to_variant()]);
        self.call(bus, "Activate", &params)
    }

    pub fn secondary_activate(&self, bus: &gio::DBusConnection, x: i32, y: i32) -> bool {
        let params = glib::Variant::tuple_from_iter([x.to_variant(), y.to_variant()]);
        self.call(bus, "SecondaryActivate", &params)
    }

    pub fn context_menu(&self, bus: &gio::DBusConnection, x: i32, y: i32) -> bool {
        let params = glib::Variant::tuple_from_iter([x.to_variant(), y.to_variant()]);
        self.call(bus, "ContextMenu", &params)
    }

    pub fn scroll(&self, bus: &gio::DBusConnection, delta: i32, orientation: &str) -> bool {
        let params = glib::Variant::tuple_from_iter([delta.to_variant(), orientation.to_variant()]);
        self.call(bus, "Scroll", &params)
    }

    fn call(&self, bus: &gio::DBusConnection, method: &str, params: &glib::Variant) -> bool {
        match bus.call_sync(
            Some(&self.service),
            &self.path,
            ITEM_IFACE,
            method,
            Some(params),
            None,
            gio::DBusCallFlags::NONE,
            CALL_TIMEOUT_MS,
            None::<&gio::Cancellable>,
        ) {
            Ok(_) => true,
            Err(error) => {
                log::warn!(
                    "Tray item '{}' {} failed: {error}",
                    if self.id.is_empty() {
                        &self.service
                    } else {
                        &self.id
                    },
                    method
                );
                false
            }
        }
    }
}

fn read_property(
    bus: &gio::DBusConnection,
    service: &str,
    path: &str,
    key: &str,
) -> Option<glib::Variant> {
    let params = glib::Variant::tuple_from_iter([ITEM_IFACE.to_variant(), key.to_variant()]);
    bus.call_sync(
        Some(service),
        path,
        "org.freedesktop.DBus.Properties",
        "Get",
        Some(&params),
        None,
        gio::DBusCallFlags::NONE,
        PROPERTY_TIMEOUT_MS,
        None::<&gio::Cancellable>,
    )
    .ok()
    .and_then(|reply| reply.child_value(0).get::<glib::Variant>())
}

/// Parses the SNI `ToolTip` tuple `(icon_name, icon_pixmap, title, description)`.
fn parse_tooltip(value: &glib::Variant) -> (String, String) {
    if value.n_children() < 4 {
        return (String::new(), String::new());
    }
    (
        value.child_value(2).get::<String>().unwrap_or_default(),
        value.child_value(3).get::<String>().unwrap_or_default(),
    )
}

pub fn property(bus: &gio::DBusConnection, service: &str, path: &str, key: &str) -> Option<String> {
    read_property(bus, service, path, key).and_then(|value| value.get::<String>())
}

fn property_bool(bus: &gio::DBusConnection, service: &str, path: &str, key: &str) -> Option<bool> {
    read_property(bus, service, path, key).and_then(|value| value.get::<bool>())
}

fn parse_icon_pixmaps(variant: &glib::Variant, key_prefix: &str) -> Option<IconPixmap> {
    let mut best: Option<(u32, IconPixmap)> = None;
    for index in 0..variant.n_children() {
        let entry = variant.child_value(index);
        let width = entry.child_value(0).try_get::<i32>().ok()?;
        let height = entry.child_value(1).try_get::<i32>().ok()?;
        if width <= 0 || height <= 0 {
            continue;
        }
        let (width, height) = (width as u32, height as u32);
        let data = entry.child_value(2);
        if data.type_().as_str() != "ay" {
            continue;
        }
        let raw = data.data();
        if raw.len() < width as usize * height as usize * 4 {
            continue;
        }
        let Some((out_width, out_height, pixels)) =
            convert_argb_pixmap(raw, width, height, PIXMAP_MAX_SIDE)
        else {
            continue;
        };
        let hash = fnv1a(&pixels);
        let pixmap = IconPixmap {
            key: format!("{key_prefix}:{out_width}x{out_height}:{hash:016x}"),
            width: out_width,
            height: out_height,
            pixels: pixels.into(),
        };
        // Prefer the smallest representation at least PIXMAP_MAX_SIDE wide;
        // if all are smaller, use the largest available one.
        let side = width.max(height);
        let score = if side >= PIXMAP_MAX_SIDE {
            side
        } else {
            100_000 + (10_000 - side.min(10_000))
        };
        if best
            .as_ref()
            .is_none_or(|(best_score, _)| score < *best_score)
        {
            best = Some((score, pixmap));
        }
    }
    best.map(|(_, pixmap)| pixmap)
}

/// Converts SNI ARGB32 (big-endian A,R,G,B) pixels to straight RGBA8 and
/// area-averages them down to `max_side`.
fn convert_argb_pixmap(
    raw: &[u8],
    width: u32,
    height: u32,
    max_side: u32,
) -> Option<(u32, u32, Vec<u8>)> {
    if width == 0 || height == 0 || max_side == 0 {
        return None;
    }
    let side = width.max(height);
    let (out_width, out_height) = if side <= max_side {
        (width, height)
    } else {
        let width_scale = width * max_side / side;
        let height_scale = height * max_side / side;
        (width_scale.max(1), height_scale.max(1))
    };
    let mut out = vec![0u8; out_width as usize * out_height as usize * 4];
    for out_y in 0..out_height {
        let y0 = (out_y as u64 * u64::from(height) / u64::from(out_height)) as usize;
        let mut y1 = ((out_y as u64 + 1) * u64::from(height) / u64::from(out_height)) as usize;
        if y1 <= y0 {
            y1 = (y0 + 1).min(height as usize);
        }
        for out_x in 0..out_width {
            let x0 = (out_x as u64 * u64::from(width) / u64::from(out_width)) as usize;
            let mut x1 = ((out_x as u64 + 1) * u64::from(width) / u64::from(out_width)) as usize;
            if x1 <= x0 {
                x1 = (x0 + 1).min(width as usize);
            }
            let mut alpha_sum = 0u64;
            let mut red_sum = 0u64;
            let mut green_sum = 0u64;
            let mut blue_sum = 0u64;
            let mut count = 0u64;
            for y in y0..y1 {
                let row = y * width as usize * 4;
                for x in x0..x1 {
                    let offset = row + x * 4;
                    let alpha = u64::from(raw[offset]);
                    alpha_sum += alpha;
                    red_sum += u64::from(raw[offset + 1]) * alpha;
                    green_sum += u64::from(raw[offset + 2]) * alpha;
                    blue_sum += u64::from(raw[offset + 3]) * alpha;
                    count += 1;
                }
            }
            if count == 0 || alpha_sum == 0 {
                continue;
            }
            let target = ((out_y * out_width + out_x) * 4) as usize;
            out[target] = (red_sum / alpha_sum) as u8;
            out[target + 1] = (green_sum / alpha_sum) as u8;
            out[target + 2] = (blue_sum / alpha_sum) as u8;
            out[target + 3] = (alpha_sum / count) as u8;
        }
    }
    Some((out_width, out_height, out))
}

fn fnv1a(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf29ce484222325u64;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(item_is_menu: bool) -> Item {
        Item {
            service: ":1.1".to_string(),
            path: "/StatusNotifierItem".to_string(),
            id: "test".to_string(),
            title: "Test".to_string(),
            icon_name: String::new(),
            icon_theme_path: String::new(),
            status: "Active".to_string(),
            menu: "/MenuBar".to_string(),
            item_is_menu,
            icon_pixmap: None,
            attention_icon_name: String::new(),
            attention_icon_pixmap: None,
            tooltip_title: String::new(),
            tooltip_description: String::new(),
        }
    }

    #[test]
    fn click_mapping_matches_waybar() {
        let menu_item = item(true);
        assert_eq!(menu_item.click_action(1), TrayClick::Menu);
        assert_eq!(menu_item.click_action(2), TrayClick::SecondaryActivate);
        assert_eq!(menu_item.click_action(3), TrayClick::Menu);
        assert_eq!(menu_item.click_action(4), TrayClick::None);

        let action_item = item(false);
        assert_eq!(action_item.click_action(1), TrayClick::Activate);
        assert_eq!(action_item.click_action(2), TrayClick::SecondaryActivate);
        assert_eq!(action_item.click_action(3), TrayClick::Menu);
    }

    #[test]
    fn argb_pixmap_converts_and_downscales() {
        // 2×2 opaque ARGB: A=255, R=10, G=20, B=30.
        let raw = [255u8, 10, 20, 30].repeat(4);
        let (width, height, pixels) =
            convert_argb_pixmap(&raw, 2, 2, 1).expect("downscaled pixmap");
        assert_eq!((width, height), (1, 1));
        assert_eq!(pixels, vec![10, 20, 30, 255]);

        // Transparent pixels average with alpha weighting and do not darken.
        let raw = [
            0u8, 255, 0, 0, // transparent red
            255, 0, 80, 160, // opaque blue-ish
            255, 0, 80, 160, 255, 0, 80, 160,
        ];
        let (_, _, pixels) = convert_argb_pixmap(&raw, 2, 2, 1).expect("pixmap");
        assert_eq!(pixels, vec![0, 80, 160, 191]);
    }
}
