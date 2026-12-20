// sni/host.rs — owns the SNI item list and notifies the tray on changes.

use crate::util::safe_signal::SafeSignal;

use super::item::Item;
use super::watcher::{registered_items, session_bus};

#[derive(Default)]
pub struct Host {
    items: Vec<Item>,
    pub update_signal: SafeSignal<()>,
}

impl Host {
    pub fn new() -> Self {
        // Export/own the SNI watcher if needed and register this tray as a
        // StatusNotifierHost, like upstream Host::Host.
        let _ = super::watcher::register_host();
        Self::default()
    }

    pub fn items(&self) -> &[Item] {
        &self.items
    }

    /// Refreshes the item list from the watcher. Emits `update_signal` and
    /// returns `true` when the set of services or item metadata changed.
    pub fn refresh(&mut self) -> bool {
        let next: Vec<Item> = session_bus()
            .map(|bus| {
                registered_items(&bus)
                    .into_iter()
                    .map(|service| {
                        let previous = self.items.iter().find(|item| entry_matches(item, &service));
                        Item::new_with_previous(service, &bus, previous)
                    })
                    .collect()
            })
            .unwrap_or_default();

        let changed = next.len() != self.items.len()
            || next.iter().zip(&self.items).any(|(a, b)| {
                a.service != b.service
                    || a.path != b.path
                    || a.title != b.title
                    || a.icon_name != b.icon_name
                    || a.icon_theme_path != b.icon_theme_path
                    || a.status != b.status
                    || a.menu != b.menu
                    || a.item_is_menu != b.item_is_menu
                    || a.icon_pixmap != b.icon_pixmap
                    || a.attention_icon_name != b.attention_icon_name
                    || a.attention_icon_pixmap != b.attention_icon_pixmap
                    || a.tooltip_title != b.tooltip_title
                    || a.tooltip_description != b.tooltip_description
            });
        log::debug!("SNI host refresh: {} items", next.len());
        self.items = next;
        if changed {
            self.update_signal.emit(());
        }
        changed
    }
}

fn entry_matches(item: &Item, entry: &str) -> bool {
    match entry.split_once('/') {
        Some((service, rest)) => item.service == service && item.path == format!("/{rest}"),
        None => item.service == entry,
    }
}
