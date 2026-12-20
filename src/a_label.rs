// ALabel.cpp / ALabel.hpp — base label module.

use std::collections::HashMap;
use std::time::Duration;

use crate::a_module::{AModuleBase, IModule, ModuleEvent, MODULE_CLASS};
use crate::util::command;
use crate::util::format::format as format_args;
use crate::util::format::ArgStore;
use crate::util::tooltip::limit_tooltip_markup;

pub struct ALabel {
    pub base: AModuleBase,
    pub label: crate::util::fit_label::FitLabel,
    pub format: String,
    pub interval: Duration,
    pub alt: bool,
    pub default_format: String,

    last_label_markup: Option<String>,
    last_tooltip_markup: Option<String>,

    pub submenus_: HashMap<String, glib::Object>,
    pub menu_actions_map_: HashMap<String, String>,
}

fn get_module_name(config: &serde_json::Value, name: &str) -> String {
    let _ = config;
    name.to_string()
}

impl ALabel {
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
        let mut base = AModuleBase::new(
            config,
            name,
            id,
            config
                .get("format-alt")
                .map(|v| v.is_string())
                .unwrap_or(false)
                || config.get("menu").map(|v| v.is_string()).unwrap_or(false)
                || enable_click,
            enable_scroll,
        );

        let format_ = if let Some(f) = config.get("format").and_then(|v| v.as_str()) {
            f.to_string()
        } else {
            format.to_string()
        };

        // Leave the default option outside of the clamp, because the zero value
        // (default) is used in modules/custom.cpp. Fixes #4521.
        let interval_ = if config.get("interval").and_then(|v| v.as_str()) == Some("once") {
            Duration::MAX
        } else if let Some(value) = config.get("interval").and_then(|v| v.as_f64()) {
            let value = value;
            let ms = if value > 0.0 {
                (value.clamp(0.001, 1e9) * 1000.0) as i64
            } else if interval == 0 {
                0
            } else {
                i64::from(interval) * 1000
            };
            Duration::from_millis(ms.unsigned_abs())
        } else if let Some(value) = config.get("interval").and_then(|v| v.as_str()) {
            let _ = value;
            if interval == 0 {
                Duration::ZERO
            } else {
                Duration::from_secs(u64::from(interval))
            }
        } else if interval == 0 {
            Duration::ZERO
        } else {
            Duration::from_secs(u64::from(interval))
        };

        let label = crate::util::fit_label::FitLabel::new();
        label.set_widget_name(name);
        if !id.is_empty() {
            label.add_css_class(id);
        }
        label.add_css_class(MODULE_CLASS);
        // `event_box_.add(label_);`
        base.event_box.append(label.widget());

        if base.tooltip_enabled() {
            // Dynamic tooltip contents are stored on the label node by
            // `set_tooltip_markup`; the UI runtime resolves the hovered node's
            // tooltip and paints the popup surface.
            label.set_has_tooltip(true);
        }

        // max-length / min-length / ellipsize
        if let Some(max_length) = config.get("max-length").and_then(|v| v.as_u64()) {
            label.set_max_width_chars(max_length as i32);
            label.set_ellipsize(crate::ui::pango::EllipsizeMode::End);
            label.set_single_line_mode(true);
        } else if ellipsize && label.max_width_chars() == -1 {
            label.set_ellipsize(crate::ui::pango::EllipsizeMode::End);
            label.set_single_line_mode(true);
        }

        if let Some(min_length) = config.get("min-length").and_then(|v| v.as_u64()) {
            label.set_width_chars(min_length as i32);
        }

        if let Some(fit_height) = config.get("fit-height").and_then(|v| v.as_bool()) {
            label.set_fit_height(fit_height);
        }

        let mut rotate = 0u32;
        if let Some(r) = config.get("rotate").and_then(|v| v.as_u64()) {
            rotate = (r % 360) as u32;
            if !(rotate == 0 || rotate == 90 || rotate == 180 || rotate == 270) {
                log::warn!(
                    "'rotate' is only supported in 90 degree increments {rotate} is not valid."
                );
                rotate = 0;
            }
            set_label_angle(label.widget(), rotate);
        }

        if let Some(align) = config.get("align").and_then(|v| v.as_f64()) {
            let align = align as f32;
            if rotate == 90 || rotate == 270 {
                label.set_yalign(align);
            } else {
                label.set_xalign(align);
            }
        }

        // `menu` + `menu-file` + `menu-actions` → UI menu model.
        let mut menu_obj = None;
        if config.get("menu").and_then(|v| v.as_str()).is_some()
            && config.get("menu-file").is_some()
        {
            menu_obj = crate::a_module::build_menu(config);
        }

        if let Some(justify) = config.get("justify").and_then(|v| v.as_str()) {
            match justify {
                "left" => label.set_justify(crate::ui::Justification::Left),
                "right" => label.set_justify(crate::ui::Justification::Right),
                "center" => label.set_justify(crate::ui::Justification::Center),
                _ => {}
            }
        }

        let _ = get_module_name(config, name);

        base.menu_ = menu_obj;

        Self {
            base,
            label,
            format: format_.clone(),
            interval: interval_,
            alt: false,
            default_format: format_,
            last_label_markup: None,
            last_tooltip_markup: None,
            submenus_: HashMap::new(),
            menu_actions_map_: HashMap::new(),
        }
    }

    pub fn set_label_markup(&mut self, markup: &str) -> bool {
        if self.last_label_markup.as_deref() == Some(markup) {
            return false;
        }
        // GTK rejects markup that is not valid UTF-8 and keeps showing the
        // previous text; a `&str` in Rust is already valid UTF-8.
        self.label.set_markup(markup);
        self.last_label_markup = Some(markup.to_string());
        true
    }

    pub fn set_tooltip_markup(&mut self, markup: &str) -> bool {
        if self.last_tooltip_markup.as_deref() == Some(markup) {
            return false;
        }

        // Stored valid and bounded.
        let mut tooltip = markup.to_string();
        limit_tooltip_markup(&mut tooltip);
        if self.last_tooltip_markup.as_deref() == Some(tooltip.as_str()) {
            return false;
        }
        self.last_tooltip_markup = Some(tooltip.clone());
        // `setTooltipMarkup` sets on the widget via GTK's tooltip query in
        // upstream; we use GTK4's tooltip-markup property on the label while
        // keeping `last_tooltip_markup` dedup, or the custom query registered
        // in construction. Use GTK's built-in for faithfulness here.
        self.label.set_tooltip_markup(Some(&tooltip));
        true
    }

    pub fn last_tooltip_markup(&self) -> Option<&str> {
        self.last_tooltip_markup.as_deref()
    }

    pub fn get_icon_with_alt(&self, percentage: u16, alt: &str, max: u16) -> String {
        get_icon_from_config(
            &self.base.config,
            percentage,
            Alt::One(alt.to_string()),
            max,
        )
    }

    pub fn get_icon(&self, percentage: u16, alt: &str, max: u16) -> String {
        self.get_icon_with_alt(percentage, alt, max)
    }

    pub fn get_icon_with_alts(&self, percentage: u16, alts: &[String], max: u16) -> String {
        get_icon_from_config(&self.base.config, percentage, Alt::Many(alts.to_vec()), max)
    }

    pub fn get_state(&self, value: u8, lesser: bool) -> String {
        let mut style_classes_to_add = Vec::new();
        let label = &*self.label;

        let mut states: Vec<(String, u8)> = Vec::new();
        if let Some(obj) = self.base.config.get("states").and_then(|v| v.as_object()) {
            for (key, val) in obj {
                if let Some(n) = val.as_u64() {
                    if let Ok(n) = u8::try_from(n) {
                        states.push((key.clone(), n));
                    }
                }
            }
        }
        // Sort states.
        if lesser {
            states.sort_by_key(|(_, b)| *b);
        } else {
            states.sort_by(|a, b| b.1.cmp(&a.1));
        }

        let mut valid_state = String::new();
        for (name, state) in &states {
            let matches = if lesser {
                value <= *state
            } else {
                value >= *state
            };
            if matches && valid_state.is_empty() {
                label.add_css_class(name);
                valid_state = name.clone();
                style_classes_to_add.push(name.clone());
            } else {
                label.remove_css_class(name);
            }
        }
        valid_state
    }

    pub fn copy_to_clipboard(&self, literal: &str) {
        crate::ui::clipboard_set_text(literal);
    }

    pub fn handle_gtk_menu_event(_menuitem: &glib::Object, data: &str) {
        command::fork_exec(data, "GtkMenu");
    }

    pub fn handle_toggle(&mut self, e: ModuleEvent) -> bool {
        let mut handled = false;

        let format_alt_click = self
            .base
            .config
            .get("format-alt-click")
            .and_then(|v| v.as_u64());
        if let Some(button) = format_alt_click {
            if u64::from(e.button) == button {
                self.alt = !self.alt;
                if self.alt
                    && self
                        .base
                        .config
                        .get("format-alt")
                        .and_then(|v| v.as_str())
                        .is_some()
                {
                    self.format = self
                        .base
                        .config
                        .get("format-alt")
                        .and_then(|v| v.as_str())
                        .unwrap_or_default()
                        .to_string();
                } else {
                    self.format = self.default_format.clone();
                }
                handled = true;
            }
        }

        let on_click_copy = self
            .base
            .config
            .get("on-click-copy")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        if on_click_copy {
            let text = self.label.label().to_string();
            self.copy_to_clipboard(&text);
            handled = true;
        }

        self.base.handle_toggle(e) || handled
    }
}

enum Alt {
    One(String),
    Many(Vec<String>),
}

fn get_icon_from_config(config: &serde_json::Value, percentage: u16, alt: Alt, max: u16) -> String {
    let mut format_icons = config
        .get("format-icons")
        .cloned()
        .unwrap_or(serde_json::Value::Null);

    if let serde_json::Value::Object(map) = &format_icons {
        match alt {
            Alt::One(ref alt_str) => {
                if !alt_str.is_empty()
                    && (map
                        .get(alt_str)
                        .map(|v| v.is_string() || v.is_array())
                        .unwrap_or(false))
                {
                    format_icons = map.get(alt_str).cloned().unwrap_or(serde_json::Value::Null);
                } else {
                    format_icons = map
                        .get("default")
                        .cloned()
                        .unwrap_or(serde_json::Value::Null);
                }
            }
            Alt::Many(ref alts) => {
                let mut _alt = "default".to_string();
                for alt in alts {
                    if !alt.is_empty()
                        && (map
                            .get(alt)
                            .map(|v| v.is_string() || v.is_array())
                            .unwrap_or(false))
                    {
                        _alt = alt.clone();
                        break;
                    }
                }
                format_icons = map.get(&_alt).cloned().unwrap_or(serde_json::Value::Null);
            }
        }
    }

    if let serde_json::Value::Array(items) = &format_icons {
        let size = items.len();
        if size != 0 && items[0].is_object() {
            let mut last_icon = String::new();
            let mut warned = std::sync::atomic::AtomicBool::new(false);
            let _ = &mut warned;
            for threshold in items {
                let valid = threshold.is_object()
                    && threshold
                        .get("icon")
                        .map(|v| v.is_string())
                        .unwrap_or(false)
                    && threshold.get("max").map(|v| v.is_u64()).unwrap_or(false);
                if !valid {
                    // `warned` in upstream is a function-local static.
                    static WARNED: std::sync::atomic::AtomicBool =
                        std::sync::atomic::AtomicBool::new(false);
                    if !WARNED.swap(true, std::sync::atomic::Ordering::Relaxed) {
                        log::warn!(
                            "format-icons: skipping invalid threshold object, expected \
                             {{\"icon\": \"...\", \"max\": N}}"
                        );
                    }
                    continue;
                }
                last_icon = threshold
                    .get("icon")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let max_threshold = threshold.get("max").and_then(|v| v.as_u64()).unwrap_or(0);
                if u64::from(percentage) <= max_threshold {
                    return last_icon;
                }
            }
            if !last_icon.is_empty() {
                return last_icon;
            }
        } else if size != 0 {
            let max_v = if max == 0 { 100u32 } else { u32::from(max) };
            let divisor = std::cmp::max(1u32, max_v / size as u32);
            let idx = (u32::from(percentage) / divisor).min(size as u32 - 1) as usize;
            let picked = items[idx].clone();
            return string_if_string(picked);
        }
    }

    string_if_string(format_icons)
}

fn string_if_string(value: serde_json::Value) -> String {
    value.as_str().map(str::to_string).unwrap_or_default()
}

/// Rotation is rendered natively by the engine node (`GtkLabel::set_angle`).
fn set_label_angle(label: &crate::ui::Label, angle: u32) {
    label.set_angle(angle as f32);
}

impl IModule for ALabel {
    fn base(&self) -> &AModuleBase {
        &self.base
    }
    fn base_mut(&mut self) -> &mut AModuleBase {
        &mut self.base
    }
    fn update(&mut self) {
        self.base.update();
    }

    fn widget(&self) -> &crate::ui::Widget {
        self.base.event_box.as_ref()
    }

    fn do_action(&mut self, name: &str) {
        let _ = name;
    }

    fn expand_enabled(&self) -> bool {
        self.base.expand_enabled()
    }

    fn should_suspend(&self) -> bool {
        self.base.should_suspend()
    }

    fn suspend(&mut self) {
        self.base.suspend();
    }

    fn resume(&mut self) {
        self.base.resume();
    }

    fn refresh(&mut self, should_refresh: i32) {
        self.base.refresh(should_refresh);
    }
}

#[allow(dead_code, reason = "format helper for downstream modules")]
fn _format(template: &str, args: &ArgStore) -> String {
    format_args(template, args)
}
