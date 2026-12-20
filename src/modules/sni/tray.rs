// sni/tray.rs — GTK4 rendering of StatusNotifierItems.

use std::cell::Cell;
use std::rc::Rc;

use crate::a_module::{AModuleBase, IModule};
use crate::util::sleeper_thread::SleeperThread;

use super::host::Host;
use super::icon_manager::{default_theme, icon_name};
use super::item::{Item, TrayClick};
use super::menu::MenuEntry;
use super::watcher::{session_bus, WATCHER_GROUP};

struct TraySubscriptions {
    connection: gio::DBusConnection,
    ids: Vec<gio::SignalSubscriptionId>,
}

impl Drop for TraySubscriptions {
    fn drop(&mut self) {
        for id in self.ids.drain(..) {
            self.connection.signal_unsubscribe(id);
        }
    }
}

pub struct Tray {
    pub base: AModuleBase,
    box_: crate::ui::Box,
    host: Host,
    icon_size: i32,
    theme: crate::ui::IconTheme,
    rendered: bool,
    _subscriptions: Option<TraySubscriptions>,
    _thread: SleeperThread,
}

impl Tray {
    pub fn new(id: &str, config: &serde_json::Value) -> Self {
        let base = AModuleBase::new(config, "tray", id, false, false);
        let box_ = crate::ui::Box::new(crate::ui::Orientation::Horizontal, 0);
        box_.set_widget_name("tray");
        box_.add_css_class(crate::a_module::MODULE_CLASS);
        if !id.is_empty() {
            box_.add_css_class(id);
        }
        box_.set_spacing(config.get("spacing").and_then(|v| v.as_i64()).unwrap_or(0) as i32);
        base.event_box.append(&box_);
        let configured_icon_size = config
            .get("icon-size")
            .and_then(|v| v.as_i64())
            .unwrap_or(16) as i32;
        let icon_size = if configured_icon_size > 0 {
            configured_icon_size
        } else {
            16
        };

        let mut thread = SleeperThread::new();
        let handle = thread.handle();
        let dp = base.dp.clone();
        // Slow fallback poll; normal updates arrive through D-Bus signals.
        thread.set(move || {
            dp.emit();
            handle.sleep_for(std::time::Duration::from_secs(10));
        });

        // SNI watchers/items announce changes on the session bus. Subscribe
        // so tray refreshes immediately instead of polling D-Bus 0.5 Hz.
        let subscriptions = session_bus().map(|connection| {
            let mut ids = Vec::new();
            let mut subscribe = |sender: Option<&str>,
                                 interface: Option<&str>,
                                 member: Option<&str>,
                                 path: Option<&str>,
                                 arg0: Option<&str>| {
                let dp = base.dp.clone();
                ids.push(connection.signal_subscribe(
                    sender,
                    interface,
                    member,
                    path,
                    arg0,
                    gio::DBusSignalFlags::NONE,
                    move |_conn, _sender, _path, _iface, _signal, _params| {
                        dp.emit();
                    },
                ));
            };
            subscribe(
                Some("org.freedesktop.DBus"),
                Some("org.freedesktop.DBus"),
                Some("NameOwnerChanged"),
                Some("/org/freedesktop/DBus"),
                Some(WATCHER_GROUP),
            );
            subscribe(None, Some(WATCHER_GROUP), None, None, None);
            subscribe(None, Some("org.kde.StatusNotifierItem"), None, None, None);
            subscribe(
                None,
                Some("org.freedesktop.DBus.Properties"),
                Some("PropertiesChanged"),
                None,
                Some("org.kde.StatusNotifierItem"),
            );
            TraySubscriptions { connection, ids }
        });

        Self {
            base,
            box_,
            host: Host::new(),
            icon_size,
            theme: default_theme(),
            rendered: false,
            _subscriptions: subscriptions,
            _thread: thread,
        }
    }

    pub fn update_inner(&mut self) {
        let changed = self.host.refresh();
        if self.rendered && !changed {
            return;
        }
        self.rendered = true;
        while let Some(child) = self.box_.first_child() {
            child.destroy();
        }
        let theme = &mut self.theme;
        let bus = session_bus();
        let config = self.base.config.clone();
        let ignore_list: Vec<String> = config
            .get("ignore-list")
            .and_then(|v| v.as_array())
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| item.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        let show_passive = config
            .get("show-passive-items")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let orders: Vec<String> = config
            .get("orders")
            .and_then(|v| v.as_array())
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| item.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        let icons = config
            .get("icons")
            .cloned()
            .unwrap_or(serde_json::Value::Null);
        let reverse = config
            .get("reverse-direction")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let scroll_threshold = config
            .get("smooth-scrolling-threshold")
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0);
        let show_tooltip = config
            .get("tooltip")
            .and_then(|v| v.as_bool())
            .unwrap_or(true);

        let mut items: Vec<_> = self
            .host
            .items()
            .iter()
            .filter(|item| item.status != "Passive" || show_passive)
            .filter(|item| {
                !ignore_list
                    .iter()
                    .any(|ignored| item.title.contains(ignored) || item.service.contains(ignored))
            })
            .cloned()
            .collect();
        let order_of = |item: &super::item::Item| -> usize {
            orders
                .iter()
                .position(|order| {
                    order == &item.id || order == &item.title || order == &item.service
                })
                .unwrap_or(orders.len())
        };
        items.sort_by_key(order_of);
        if reverse {
            items.reverse();
        }

        let menu_anchor = self.base.event_box.0.clone();
        for item in items {
            let button = crate::ui::Button::new();
            let configured_icon = icons
                .get(&item.id)
                .or_else(|| icons.get(&item.title))
                .or_else(|| icons.get(&item.tooltip_title))
                .and_then(|v| v.as_str());
            let attention = item.status.eq_ignore_ascii_case("NeedsAttention");
            let requested_icon = configured_icon.unwrap_or_else(|| {
                if attention && !item.attention_icon_name.is_empty() {
                    &item.attention_icon_name
                } else {
                    &item.icon_name
                }
            });
            let fallback_pixmap = if attention {
                item.attention_icon_pixmap
                    .as_ref()
                    .or(item.icon_pixmap.as_ref())
            } else {
                item.icon_pixmap.as_ref()
            };
            let theme_path_file =
                find_icon_in_theme_path(&item.icon_theme_path, requested_icon, self.icon_size);
            let name = if theme_path_file.is_some() {
                String::new()
            } else {
                icon_name(Some(theme), requested_icon, "image-missing")
            };
            let image = if let Some(path) = theme_path_file {
                let image = crate::ui::Image::new();
                if self.icon_size > 0 {
                    image.set_pixel_size(self.icon_size);
                }
                image.set_from_file(Some(&path));
                image
            } else if name == "image-missing" {
                if let Some(pixmap) = fallback_pixmap {
                    let image = crate::ui::Image::new();
                    if self.icon_size > 0 {
                        image.set_pixel_size(self.icon_size);
                    }
                    image.set_pixels(
                        &pixmap.key,
                        pixmap.width,
                        pixmap.height,
                        std::sync::Arc::clone(&pixmap.pixels),
                    );
                    image
                } else {
                    let image = crate::ui::Image::from_icon_name(&name);
                    if self.icon_size > 0 {
                        image.set_pixel_size(self.icon_size);
                    }
                    image
                }
            } else if std::path::Path::new(&name).is_file() {
                let image = crate::ui::Image::new();
                if self.icon_size > 0 {
                    image.set_pixel_size(self.icon_size);
                }
                image.set_from_file(Some(std::path::Path::new(&name)));
                image
            } else {
                let image = crate::ui::Image::from_icon_name(&name);
                if self.icon_size > 0 {
                    image.set_pixel_size(self.icon_size);
                }
                image
            };
            button.set_child(Some(&image));
            if show_tooltip {
                let tooltip = if !item.tooltip_description.is_empty() {
                    let title = glib::markup_escape_text(&item.tooltip_title);
                    let description = glib::markup_escape_text(&item.tooltip_description);
                    format!("<b>{title}</b>\n{description}")
                } else if !item.tooltip_title.is_empty() {
                    glib::markup_escape_text(&item.tooltip_title).to_string()
                } else if !item.title.is_empty() {
                    glib::markup_escape_text(&item.title).to_string()
                } else {
                    String::new()
                };
                if tooltip.is_empty() {
                    button.set_tooltip_text(None);
                } else {
                    button.set_tooltip_markup(Some(&tooltip));
                }
            }
            button.set_widget_name("tray-item");
            button.add_css_class(match item.status.as_str() {
                "Passive" => "passive",
                "NeedsAttention" => "needs-attention",
                _ => "active",
            });
            if let Some(bus) = &bus {
                let item = item.clone();
                let scroll_item = item.clone();
                let click_bus = bus.clone();
                let click_anchor = menu_anchor.clone();
                button.0.on_press(move |widget, button, _n_press, x, y| {
                    let origin = widget.doc().window_origin();
                    let x = x.round() as i32 + origin.0;
                    let y = y.round() as i32 + origin.1;
                    match item.click_action(button) {
                        TrayClick::Menu => {
                            if !show_item_menu(&click_bus, &item, &click_anchor) {
                                item.context_menu(&click_bus, x, y);
                            }
                        }
                        TrayClick::Activate => {
                            if !item.activate(&click_bus, x, y)
                                && !show_item_menu(&click_bus, &item, &click_anchor)
                            {
                                item.context_menu(&click_bus, x, y);
                            }
                        }
                        TrayClick::SecondaryActivate => {
                            item.secondary_activate(&click_bus, x, y);
                        }
                        TrayClick::None => {}
                    }
                    true
                });

                let scroll_bus = bus.clone();
                let smooth_state = Rc::new(Cell::new((0.0f64, 0.0f64)));
                button.0.on_scroll(move |_widget, dx, dy, _x, _y| {
                    if dx.fract() != 0.0 || dy.fract() != 0.0 {
                        let (mut acc_x, mut acc_y) = smooth_state.get();
                        acc_x += dx;
                        acc_y += dy;
                        let mut out_x = 0i32;
                        let mut out_y = 0i32;
                        if acc_y > scroll_threshold {
                            out_y = acc_y.round().max(1.0) as i32;
                            acc_y = 0.0;
                        } else if acc_y < -scroll_threshold {
                            out_y = acc_y.round().min(-1.0) as i32;
                            acc_y = 0.0;
                        }
                        if acc_x > scroll_threshold {
                            out_x = acc_x.round().max(1.0) as i32;
                            acc_x = 0.0;
                        } else if acc_x < -scroll_threshold {
                            out_x = acc_x.round().min(-1.0) as i32;
                            acc_x = 0.0;
                        }
                        smooth_state.set((acc_x, acc_y));
                        if out_x != 0 {
                            scroll_item.scroll(&scroll_bus, out_x, "horizontal");
                        }
                        if out_y != 0 {
                            scroll_item.scroll(&scroll_bus, out_y, "vertical");
                        }
                    } else {
                        let out_x = dx.signum() as i32;
                        let out_y = dy.signum() as i32;
                        if out_x != 0 {
                            scroll_item.scroll(&scroll_bus, out_x, "horizontal");
                        }
                        if out_y != 0 {
                            scroll_item.scroll(&scroll_bus, out_y, "vertical");
                        }
                    }
                    true
                });
            }
            self.box_.append(&button);
        }
        self.base.update();
    }
}

impl IModule for Tray {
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

/// Mirrors upstream `findIconInThemePath`: search
/// `<theme_path>/hicolor/<size>/<context>/<name>{.symbolic.png,.png,.svg}`
/// (closest size first), then `<theme_path>/<name>.*`.
fn find_icon_in_theme_path(
    theme_path: &str,
    name: &str,
    request_size: i32,
) -> Option<std::path::PathBuf> {
    if theme_path.is_empty() || name.is_empty() || name.contains('/') {
        return None;
    }
    let base = std::path::Path::new(theme_path);
    let suffix_order = [".symbolic.png", ".png", ".svg"];
    let find_in_dir = |dir: &std::path::Path| -> Option<std::path::PathBuf> {
        for suffix in suffix_order {
            let candidate = dir.join(format!("{name}{suffix}"));
            if candidate.is_file() {
                return Some(candidate);
            }
        }
        None
    };
    let request = request_size.max(1) as u32;
    let mut best: Option<(u32, std::path::PathBuf)> = None;
    if let Ok(size_dirs) = std::fs::read_dir(base.join("hicolor")) {
        for size_entry in size_dirs.flatten() {
            let file_name = size_entry.file_name();
            let file_name = file_name.to_string_lossy();
            let (base_part, scale) = match file_name.split_once('@') {
                Some((base_part, scale_part)) => {
                    let scale = scale_part
                        .chars()
                        .next()
                        .and_then(|c| c.to_digit(10))
                        .unwrap_or(1);
                    (base_part, scale)
                }
                None => (file_name.as_ref(), 1),
            };
            let difference = match base_part.split_once('x') {
                Some((w, _)) => w
                    .parse::<u32>()
                    .map(|w| w.saturating_mul(scale).abs_diff(request))
                    .unwrap_or(0),
                None => 0,
            };
            if best
                .as_ref()
                .is_some_and(|(best_difference, _)| difference >= *best_difference)
            {
                continue;
            }
            let Ok(context_dirs) = std::fs::read_dir(size_entry.path()) else {
                continue;
            };
            for context_entry in context_dirs.flatten() {
                if let Some(found) = find_in_dir(&context_entry.path()) {
                    best = Some((difference, found));
                    break;
                }
            }
        }
    }
    best.map(|(_, path)| path).or_else(|| find_in_dir(base))
}

fn convert_menu_entries(entries: &[MenuEntry]) -> Vec<crate::ui::PopupMenuItem> {
    entries
        .iter()
        .map(|entry| crate::ui::PopupMenuItem {
            id: entry.id,
            label: entry.label.clone(),
            enabled: entry.enabled,
            separator: entry.separator,
            checked: entry.is_checked(),
            children: convert_menu_entries(&entry.children),
        })
        .collect()
}

/// Shows the item's dbusmenu below `anchor` (the tray module wrapper, so the
/// menu starts below the bar instead of overlapping it); returns false when
/// the item does not serve a usable menu so callers can fall back to
/// ContextMenu.
fn show_item_menu(bus: &gio::DBusConnection, item: &Item, anchor: &crate::ui::Widget) -> bool {
    if item.menu.is_empty() {
        return false;
    }
    let Some(entries) = super::menu::fetch_menu(bus, &item.service, &item.menu) else {
        return false;
    };
    if entries.is_empty() {
        return false;
    }
    let ui_entries = convert_menu_entries(&entries);
    let bus = bus.clone();
    let service = item.service.clone();
    let menu_path = item.menu.clone();
    anchor.show_popup_menu(&ui_entries, move |id| {
        super::menu::activate_item(&bus, &service, &menu_path, id);
    });
    true
}
