// AIconLabel.cpp / AIconLabel.hpp — icon + text.

use std::path::Path;

use crate::a_label::ALabel;
use crate::a_module::{AModuleBase, IModule, ModuleEvent, MODULE_CLASS};

pub struct AIconLabel {
    pub label_base: ALabel,
    pub image: crate::ui::Image,
    pub box_: crate::ui::Box,
    pub app_icon_size: u32,
    pub label_contains_icon: bool,
    /// Only a label written by the user may embed an icon directive; foreign
    /// text such as a window title must not pick a file for the bar to open.
    pub embedded_icon_enabled: bool,
}

const ICON_PREFIX: &[u8] = br"\0icon\1f";
const ICON_SUFFIX: &[u8] = br"\n";

impl AIconLabel {
    pub fn new(
        config: &serde_json::Value,
        name: &str,
        id: &str,
        format: &str,
        interval: u16,
        ellipsize: bool,
        enable_click: bool,
        enable_scroll: bool,
    ) -> Self {
        let label_base = ALabel::new(
            config,
            name,
            id,
            format,
            interval,
            ellipsize,
            enable_click,
            enable_scroll,
        );

        let mut app_icon_size: u32 = 24;
        if let Some(size) = config.get("icon-size").and_then(|v| v.as_u64()) {
            app_icon_size = size as u32;
        }

        let image = crate::ui::Image::new();
        image.set_pixel_size(app_icon_size as i32);

        // `event_box_.remove();`
        let event_box = &label_base.base.event_box;
        while let Some(child) = event_box.first_child() {
            event_box.remove(&child);
        }

        let label_widget = label_base.label.widget().clone();
        label_widget.set_widget_name("");
        label_widget.remove_css_class(MODULE_CLASS);
        if !id.is_empty() {
            label_widget.remove_css_class(id);
        }

        let box_ = crate::ui::Box::new(crate::ui::Orientation::Horizontal, 0);
        box_.add_css_class(MODULE_CLASS);
        if !id.is_empty() {
            box_.add_css_class(id);
        }
        box_.set_widget_name(name);

        // `rotate`.
        let mut rot = 0u32;
        if let Some(r) = config.get("rotate").and_then(|v| v.as_u64()) {
            let rotated = (r % 360) as u32;
            rot = if rotated.is_multiple_of(90) {
                rotated / 90
            } else {
                0
            };
        }

        if rot.is_multiple_of(2) {
            box_.set_orientation(crate::ui::Orientation::Horizontal);
        } else {
            box_.set_orientation(crate::ui::Orientation::Vertical);
        }

        let spacing = config
            .get("icon-spacing")
            .and_then(|v| v.as_i64())
            .map(|n| n as i32)
            .unwrap_or(8);
        box_.set_spacing(spacing);

        let mut swap_icon_label = false;
        match config.get("swap-icon-label") {
            None | Some(serde_json::Value::Null) => {}
            Some(serde_json::Value::Bool(b)) => swap_icon_label = *b,
            Some(other) => {
                log::warn!(
                    "'swap-icon-label' must be a bool, found '{other}'. Using default value (false)."
                );
            }
        }

        if (rot == 0 || rot == 3) ^ swap_icon_label {
            box_.append(&image);
            box_.append(&label_widget);
        } else {
            box_.append(&label_widget);
            box_.append(&image);
        }

        event_box.append(&box_);

        Self {
            label_base,
            image,
            box_,
            app_icon_size,
            label_contains_icon: false,
            embedded_icon_enabled: false,
        }
    }

    /// `extractIcon`. Returns `(icon, label)`.
    pub fn extract_icon(input: &str) -> (String, String) {
        let bytes = input.as_bytes();
        if !find_subslice(bytes, ICON_PREFIX, 0).is_some() {
            return (String::new(), input.to_string());
        }

        let mut icon_result: Vec<u8> = Vec::new();
        let mut label_result: Vec<u8> = Vec::new();
        label_result.reserve(bytes.len());

        let mut pos = 0usize;
        let len = bytes.len();
        while pos < len {
            let eol = find_first_of(bytes, b"\r\n", pos).unwrap_or(len).min(len);
            // `line = input.substr(0, eol)`.
            let line = &bytes[0..eol];
            let mut start = find_subslice(line, ICON_PREFIX, pos);
            while let Some(start_idx) = start {
                let name = start_idx + ICON_PREFIX.len();
                // An empty name in the first directive means no icon and an
                // untouched label.
                if icon_result.is_empty() && line[name..].starts_with(ICON_SUFFIX) {
                    return (String::new(), input.to_string());
                }
                let end = match find_subslice(line, ICON_SUFFIX, name + 1) {
                    Some(end) => end,
                    None => break, // no terminator left on this line
                };
                if icon_result.is_empty() {
                    icon_result = line[name..end].to_vec();
                }
                if pos <= start_idx {
                    label_result.extend_from_slice(&bytes[pos..start_idx]);
                }
                pos = end + ICON_SUFFIX.len();
                start = find_subslice(line, ICON_PREFIX, pos);
            }
            let append_end = (eol + 1).min(len);
            if pos <= append_end {
                let append_from = pos;
                if append_from < append_end {
                    label_result.extend_from_slice(&bytes[append_from..append_end]);
                }
            }
            pos = eol + 1;
        }

        (bytes_to_string(icon_result), bytes_to_string(label_result))
    }

    pub fn update_inner(&mut self) {
        self.label_contains_icon = false;

        let mut icon_label = String::new();
        let mut clean_label = String::new();
        if self.embedded_icon_enabled {
            let current = self.label_base.label.label().to_string();
            let (i, c) = Self::extract_icon(&current);
            icon_label = i;
            clean_label = c;
        }
        self.label_contains_icon = !icon_label.is_empty();

        if self.label_contains_icon {
            self.label_base.label.set_markup(&clean_label);

            if icon_label.starts_with('/') {
                let path = Path::new(&icon_label);
                let is_regular = std::fs::metadata(path)
                    .map(|m| m.is_file())
                    .unwrap_or(false);
                if !is_regular {
                    log::warn!("Failed to load embedded icon {icon_label}: not a regular file");
                    self.image.set_visible(false);
                } else {
                    self.image.set_from_file(Some(path));
                    self.image.set_visible(true);
                }
            } else {
                self.image.set_icon_name(Some(&icon_label));
                self.image.set_visible(true);
            }
        }

        self.image
            .set_visible(self.image.is_visible() && self.icon_enabled());
        self.label_base.base.update();
    }

    pub fn icon_enabled(&self) -> bool {
        self.label_contains_icon
            || self
                .label_base
                .base
                .config
                .get("icon")
                .and_then(|v| v.as_bool())
                .unwrap_or(false)
    }
}

fn find_first_of(bytes: &[u8], needles: &[u8], from: usize) -> Option<usize> {
    let mut i = from;
    while i < bytes.len() {
        if needles.contains(&bytes[i]) {
            return Some(i);
        }
        i += 1;
    }
    None
}

fn find_subslice(haystack: &[u8], needle: &[u8], start: usize) -> Option<usize> {
    if start > haystack.len() || needle.is_empty() {
        return None;
    }
    let mut i = start;
    while i + needle.len() <= haystack.len() {
        if &haystack[i..i + needle.len()] == needle {
            return Some(i);
        }
        i += 1;
    }
    None
}

fn bytes_to_string(bytes: Vec<u8>) -> String {
    match String::from_utf8(bytes) {
        Ok(s) => s,
        Err(e) => String::from_utf8_lossy(e.as_bytes()).into_owned(),
    }
}

impl IModule for AIconLabel {
    fn handle_toggle(&mut self, e: ModuleEvent) -> bool {
        self.label_base.handle_toggle(e)
    }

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

    fn do_action(&mut self, name: &str) {
        let _ = name;
    }
}

// Re-export event type for callers mirroring upstream `handleToggle` overrides.
pub type IconModuleEvent = ModuleEvent;
