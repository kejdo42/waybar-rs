// privacy/privacy_item.cpp — one privacy indicator (icon + tooltip + revealer).

use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use crate::util::pipewire::privacy_node_info::{PWPrivacyNodeInfo, PrivacyNodeType};

pub struct PrivacyItem {
    pub privacy_type: PrivacyNodeType,
    revealer: crate::ui::Revealer,
    tooltip_icon_size: u32,
    tooltip_window: crate::ui::Box,
    transition_duration: u32,
    init: bool,
    in_use: bool,
    /// Guards the delayed reveal/hide callback against a newer transition.
    generation: Rc<Cell<u64>>,
}

impl PrivacyItem {
    pub fn new(
        kind: &str,
        config: &serde_json::Value,
        orientation: crate::ui::Orientation,
        pos: &str,
        icon_size: u32,
        transition_duration: u32,
    ) -> Option<Self> {
        let (privacy_type, class_name, default_icon) = match kind {
            "audio-in" => (
                PrivacyNodeType::AudioInput,
                "audio-in",
                "waybar-privacy-audio-input-symbolic",
            ),
            "audio-out" => (
                PrivacyNodeType::AudioOutput,
                "audio-out",
                "waybar-privacy-audio-output-symbolic",
            ),
            "screenshare" => (
                PrivacyNodeType::VideoInput,
                "screenshare",
                "waybar-privacy-screen-share-symbolic",
            ),
            "location" => (
                PrivacyNodeType::Location,
                "location",
                "waybar-privacy-location-symbolic",
            ),
            _ => return None,
        };

        let icon_name = config
            .get("icon-name")
            .and_then(|value| value.as_str())
            .unwrap_or(default_icon)
            .to_string();

        let box_ = crate::ui::Box::new(crate::ui::Orientation::Horizontal, 0);
        box_.set_widget_name("privacy-item");
        box_.add_css_class(class_name);

        let icon = crate::ui::Image::from_icon_name(icon_name.as_str());
        icon.set_pixel_size(i32::try_from(icon_size).unwrap_or(i32::MAX));
        // GTK4 removed `GtkBox::set_center_widget`; centering the only child
        // reproduces it while keeping the icon centered in vertical bars.
        icon.set_halign(crate::ui::Align::Center);
        icon.set_valign(crate::ui::Align::Center);
        icon.set_hexpand(true);
        icon.set_vexpand(true);
        box_.append(&icon);

        let revealer = crate::ui::Revealer::new();
        if pos == "modules-left" {
            revealer.set_transition_type(if orientation == crate::ui::Orientation::Horizontal {
                crate::ui::RevealerTransitionType::SlideRight
            } else {
                crate::ui::RevealerTransitionType::SlideDown
            });
        } else if pos == "modules-center" {
            revealer.set_transition_type(crate::ui::RevealerTransitionType::Crossfade);
        } else if pos == "modules-right" {
            revealer.set_transition_type(if orientation == crate::ui::Orientation::Horizontal {
                crate::ui::RevealerTransitionType::SlideLeft
            } else {
                crate::ui::RevealerTransitionType::SlideUp
            });
        }
        revealer.set_transition_duration(transition_duration);

        let tooltip_enabled = config
            .get("tooltip")
            .and_then(|value| value.as_bool())
            .unwrap_or(true);
        let tooltip_icon_size = config
            .get("tooltip-icon-size")
            .and_then(|value| value.as_u64())
            .map(|size| u32::try_from(size).unwrap_or(u32::MAX))
            .unwrap_or(24);

        let tooltip_window = crate::ui::Box::new(crate::ui::Orientation::Vertical, 0);

        revealer.set_has_tooltip(tooltip_enabled);
        if tooltip_enabled {
            revealer.set_custom_tooltip(&tooltip_window);
        }

        revealer.set_child(Some(&box_));
        revealer.set_reveal_child(true);
        revealer.set_visible(false);

        Some(Self {
            privacy_type,
            revealer,
            tooltip_icon_size,
            tooltip_window,
            transition_duration,
            init: false,
            in_use: false,
            generation: Rc::new(Cell::new(0)),
        })
    }

    fn update_tooltip(&mut self, nodes: &[PWPrivacyNodeInfo]) {
        while let Some(child) = self.tooltip_window.first_child() {
            child.destroy();
        }
        if self.privacy_type == PrivacyNodeType::Location {
            let label = crate::ui::Label::new(Some("Location in use"));
            self.tooltip_window.append(&label);
        } else {
            for node in nodes {
                let row = crate::ui::Box::new(crate::ui::Orientation::Horizontal, 4);
                let node_icon = crate::ui::Image::new();
                node_icon.set_pixel_size(i32::try_from(self.tooltip_icon_size).unwrap_or(i32::MAX));
                node_icon.set_icon_name(Some(&node.get_icon_name()));
                let node_name = crate::ui::Label::new(Some(&node.get_name()));
                // The client picks the name; past 32767 px GDK cannot allocate
                // the tooltip and crashes.
                node_name.set_max_width_chars(50);
                node_name.set_ellipsize(crate::ui::pango::EllipsizeMode::End);
                node_name.set_single_line_mode(true);
                row.append(&node_icon);
                row.append(&node_name);
                self.tooltip_window.append(&row);
            }
        }
        self.tooltip_window.set_visible(true);
    }

    /// `PrivacyItem::set_in_use`, including the delayed reveal/hide after the
    /// transition duration.
    pub fn set_in_use(&mut self, in_use: bool, nodes: &[PWPrivacyNodeInfo]) {
        if in_use {
            self.update_tooltip(nodes);
        }

        if self.in_use == in_use && self.init {
            return;
        }

        if self.init {
            // Cancel any previous reveal/hide callback.
            let generation = self.generation.get().wrapping_add(1);
            self.generation.set(generation);
            let counter = Rc::clone(&self.generation);

            self.in_use = in_use;
            if self.in_use {
                self.revealer.set_visible(true);
                let revealer = self.revealer.clone();
                glib::timeout_add_local_once(Duration::ZERO, move || {
                    if counter.get() == generation {
                        revealer.set_reveal_child(true);
                    }
                });
            } else {
                self.revealer.set_reveal_child(false);
                let revealer = self.revealer.clone();
                let delay = Duration::from_millis(u64::from(self.transition_duration));
                glib::timeout_add_local_once(delay, move || {
                    if counter.get() == generation {
                        revealer.set_visible(false);
                    }
                });
            }
        } else {
            self.revealer.set_visible(false);
            self.revealer.set_reveal_child(false);
        }
        self.init = true;
    }

    pub fn widget(&self) -> &crate::ui::Widget {
        self.revealer.0.as_ref()
    }
}
