// wireplumber.cpp — PipeWire/WirePlumber volume via the PulseAudio-shim
// backend. On X11 this keeps the same format keys, states and CSS classes as
// upstream without depending on layer-shell.

use std::sync::Arc;

use crate::a_label::ALabel;
use crate::a_module::{AModuleBase, IModule, ModuleEvent, ScrollDir};
use crate::util::audio_backend::{AudioBackend, PulseaudioTarget};
use crate::util::format::{format as format_args, ArgStore};
use crate::util::string::to_single_line;

const WP_ICON_PORTS: [&str; 7] = [
    "headphone",
    "speaker",
    "headset",
    "hands-free",
    "portable",
    "car",
    "hifi",
];

fn format_name(bluetooth: bool, muted: bool, config: &serde_json::Value) -> String {
    let mut name = "format".to_string();
    if bluetooth {
        name.push_str("-bluetooth");
    }
    if muted {
        // Check muted bluetooth format exists, otherwise fall back to default
        // muted format.
        if name != "format"
            && config
                .get(format!("{name}-muted"))
                .and_then(|value| value.as_str())
                .is_none()
        {
            name = "format".to_string();
        }
        name.push_str("-muted");
    }
    name
}

fn select_format(
    config: &serde_json::Value,
    base_format: &str,
    format_name: &str,
    state: &str,
) -> String {
    if !state.is_empty() {
        if let Some(value) = config
            .get(format!("{format_name}-{state}"))
            .and_then(|value| value.as_str())
        {
            return value.to_string();
        }
    }
    config
        .get(format_name)
        .and_then(|value| value.as_str())
        .map(str::to_string)
        .unwrap_or_else(|| base_format.to_string())
}

/// `Wireplumber::getWPIcon` argument order: primary muted/node, secondary
/// source, form-factor port and generic fallback.
fn wp_icon_alts(node_name: &str, source_name: &str, form_factor: &str, muted: bool) -> Vec<String> {
    let mut res = Vec::new();
    if muted {
        res.push(format!("{node_name}-muted"));
    }
    res.push(node_name.to_string());
    res.push(source_name.to_string());
    let form_factor = form_factor.to_lowercase();
    for port in WP_ICON_PORTS {
        if form_factor.contains(port) {
            if muted {
                res.push(format!("{port}-muted"));
            }
            res.push(port.to_string());
            break;
        }
    }
    if muted {
        res.push("default-muted".to_string());
    }
    res
}

/// Upstream clamps scroll steps to the node's mixer step before clamping to
/// `[0, max_volume]`.
fn apply_min_step(dir: ScrollDir, volume: f64, new_volume: f64, min_step: f64) -> f64 {
    match dir {
        ScrollDir::Up => {
            if volume + min_step > new_volume {
                volume + min_step
            } else {
                new_volume
            }
        }
        ScrollDir::Down => {
            if volume - min_step < new_volume {
                volume - min_step
            } else {
                new_volume
            }
        }
        ScrollDir::None | ScrollDir::Left | ScrollDir::Right => new_volume,
    }
}

pub struct Wireplumber {
    pub label_base: ALabel,
    backend: Arc<AudioBackend>,
    target: PulseaudioTarget,
    supported: bool,
}

impl Wireplumber {
    pub fn new(id: &str, config: &serde_json::Value) -> anyhow::Result<Self> {
        let label_base = ALabel::new(
            config,
            "wireplumber",
            id,
            "{volume}%",
            0,
            false,
            false,
            true,
        );
        let dp = label_base.base.dp.clone();
        let backend = AudioBackend::new(move || dp.emit())?;
        backend.set_ignored_sinks(
            &config
                .get("ignored-sinks")
                .cloned()
                .unwrap_or(serde_json::Value::Null),
        );
        let node_type = config
            .get("node-type")
            .and_then(|value| value.as_str())
            .unwrap_or("Audio/Sink");
        let (target, supported) = match node_type {
            "Audio/Source" => (PulseaudioTarget::Source, true),
            "Audio/Sink" => (PulseaudioTarget::Sink, true),
            // The PulseAudio backend only represents sinks and sources.
            _ => (PulseaudioTarget::Sink, false),
        };
        let only_physical = config
            .get("only-physical")
            .and_then(|value| value.as_bool())
            .unwrap_or(false);
        backend.set_only_physical(only_physical && target == PulseaudioTarget::Sink);
        Ok(Self {
            label_base,
            backend,
            target,
            supported,
        })
    }

    pub fn update_inner(&mut self) {
        if !self.supported || !self.backend.is_valid_node(self.target) {
            self.label_base.base.event_box.set_visible(false);
            return;
        }
        self.label_base.base.event_box.set_visible(true);

        let primary_volume = self.backend.get_volume(self.target);
        let muted = self.backend.get_muted(self.target);
        let name = match self.target {
            PulseaudioTarget::Source => self.backend.get_default_source_name(),
            PulseaudioTarget::Sink => self.backend.get_current_sink_name(),
        };
        let bluetooth = name.contains("bluez") || name.contains("a2dp-sink");
        let node_desc = match self.target {
            PulseaudioTarget::Source => self.backend.get_source_desc(),
            PulseaudioTarget::Sink => self.backend.get_sink_desc(),
        };
        let node_desc = if node_desc.is_empty() {
            "Unknown node name".to_string()
        } else {
            node_desc
        };
        let source_desc = self.backend.get_source_desc();
        let source_desc = if source_desc.is_empty() {
            "Unknown source name".to_string()
        } else {
            source_desc
        };
        let source_volume = self.backend.get_source_volume();
        let source_muted = self.backend.get_source_muted();

        let node_name = glib::markup_escape_text(&to_single_line(&node_desc)).to_string();
        let source_desc_escaped =
            glib::markup_escape_text(&to_single_line(&source_desc)).to_string();

        let is_source_type = self.target == PulseaudioTarget::Source;

        for class in ["muted", "source-muted", "sink-muted", "bluetooth"] {
            self.label_base.label.remove_css_class(class);
        }
        if bluetooth {
            self.label_base.label.add_css_class("bluetooth");
        }
        if muted {
            self.label_base.label.add_css_class("muted");
            if is_source_type {
                self.label_base.label.add_css_class("source-muted");
            } else {
                self.label_base.label.add_css_class("sink-muted");
            }
        }
        if !is_source_type && source_muted {
            self.label_base.label.add_css_class("source-muted");
        }

        // Upstream reads the raw linear gain from the mixer and presents the
        // perceptual cubic-root percentage.
        let linear = f64::from(primary_volume) / 100.0;
        let source_linear = f64::from(source_volume) / 100.0;
        let cube = linear.cbrt();
        let source_cube = source_linear.cbrt();
        let vol = (cube * 100.0).round() as i64;
        let source_vol = (source_cube * 100.0).round() as i64;
        let vol_db = 20.0 * linear.log10();
        let source_vol_db = 20.0 * source_linear.log10();

        let config = &self.label_base.base.config;
        let format_name = format_name(bluetooth, muted, config);
        let state = self.label_base.get_state(vol as u8, false);
        let format = select_format(config, &self.label_base.format, &format_name, &state);

        let form_factor = match self.target {
            PulseaudioTarget::Source => self.backend.get_source_form_factor(),
            PulseaudioTarget::Sink => self.backend.get_form_factor(),
        };
        let alts = wp_icon_alts(&node_desc, &source_desc, &form_factor, muted);
        let icon = self.label_base.get_icon_with_alts(vol as u16, &alts, 0);

        let format_source = if source_muted {
            config
                .get("format-source-muted")
                .and_then(|value| value.as_str())
                .unwrap_or("{volume}%")
                .to_string()
        } else {
            config
                .get("format-source")
                .and_then(|value| value.as_str())
                .unwrap_or("{volume}%")
                .to_string()
        };
        let mut source_args = ArgStore::new();
        source_args.add("volume", source_vol);
        let formatted_source = format_args(&format_source, &source_args);

        // Argument insertion order mirrors upstream's dynamic_format_arg_store
        // so positional `{}` placeholders resolve identically.
        let mut args = ArgStore::new();
        args.add("node_name", node_name.clone());
        args.add("volume", vol);
        args.add("icon", icon);
        args.add("format_source", formatted_source);
        args.add("source_volume", source_vol);
        args.add("source_desc", source_desc_escaped);
        args.add("volume_linear", linear);
        args.add("volume_cubic", cube);
        args.add("volume_db", vol_db);
        args.add("source_volume_linear", source_linear);
        args.add("source_volume_cubic", source_cube);
        args.add("source_volume_db", source_vol_db);

        let rendered = format_args(&format, &args);
        self.label_base.label.set_markup(&rendered);

        if self.label_base.base.tooltip_enabled() {
            let tooltip_format = self.label_base.base.resolve_tooltip_format("", "");
            if tooltip_format.is_empty() {
                self.label_base.set_tooltip_markup(&node_name);
            } else {
                let tooltip = format_args(&tooltip_format, &args);
                self.label_base.set_tooltip_markup(&tooltip);
            }
        }
        self.label_base.base.update();
    }
}

impl IModule for Wireplumber {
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

    fn handle_scroll(&mut self, dx: f64, dy: f64, smooth: bool) -> bool {
        let has_scroll_actions = {
            let config = &self.label_base.base.config;
            config
                .get("on-scroll-up")
                .and_then(|value| value.as_str())
                .is_some()
                || config
                    .get("on-scroll-down")
                    .and_then(|value| value.as_str())
                    .is_some()
        };
        if has_scroll_actions {
            return self.dispatch_base_scroll(dx, dy, smooth);
        }
        let dir = self.label_base.base.get_scroll_dir(dx, dy, smooth);
        if dir == ScrollDir::None {
            return true;
        }
        if !self.backend.is_connected() {
            return true;
        }
        let config = &self.label_base.base.config;
        let step = config
            .get("scroll-step")
            .and_then(|value| value.as_f64())
            .unwrap_or(1.0);
        let mut max_volume = 1.0;
        if let Some(configured) = config.get("max-volume").and_then(|value| value.as_f64()) {
            max_volume = (configured / 100.0).powi(3);
        }
        let volume = f64::from(self.backend.get_volume(self.target)) / 100.0;
        let scale = config
            .get("scroll-scale")
            .and_then(|value| value.as_str())
            .unwrap_or("cubic_percent");
        let scaled = match scale {
            "cubic" => volume.cbrt(),
            "db" => volume.log10() * 20.0,
            "cubic_percent" => volume.cbrt() * 100.0,
            _ => volume,
        };
        let new_scaled = match dir {
            ScrollDir::Up => scaled + step,
            ScrollDir::Down => scaled - step,
            _ => scaled,
        };
        let new_volume = match scale {
            "cubic" => new_scaled.powi(3),
            "db" => 10f64.powf(new_scaled / 20.0),
            "cubic_percent" => (new_scaled / 100.0).powi(3),
            _ => new_scaled,
        };
        let new_volume = apply_min_step(
            dir,
            volume,
            new_volume,
            AudioBackend::MIN_VOLUME_STEP_LINEAR,
        )
        .clamp(0.0, max_volume);
        if (new_volume - volume).abs() > f64::EPSILON {
            let percent = (new_volume * 100.0).round().clamp(0.0, f64::from(u16::MAX)) as u16;
            self.backend
                .change_volume(percent, 0, u16::MAX, self.target);
        }
        true
    }

    fn handle_toggle(&mut self, event: ModuleEvent) -> bool {
        self.label_base.handle_toggle(event)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn format_name_follows_bluetooth_and_mute_fallback() {
        let empty = json!({});
        assert_eq!(format_name(false, false, &empty), "format");
        assert_eq!(format_name(true, false, &empty), "format-bluetooth");
        assert_eq!(format_name(false, true, &empty), "format-muted");
        // Without a bluetooth-muted override upstream falls back to format-muted.
        assert_eq!(format_name(true, true, &empty), "format-muted");

        let with_bt_muted = json!({"format-bluetooth-muted": "{volume}% BT"});
        assert_eq!(
            format_name(true, true, &with_bt_muted),
            "format-bluetooth-muted"
        );
        assert_eq!(format_name(false, true, &with_bt_muted), "format-muted");
    }

    #[test]
    fn format_selection_checks_state_then_base_then_label_format() {
        let config = json!({
            "format": "{volume}%",
            "format-bluetooth": "BT {volume}%",
            "format-bluetooth-high": "BT high {volume}%",
            "format-muted": "muted",
        });
        assert_eq!(
            select_format(&config, "{volume}%", "format-bluetooth", "high"),
            "BT high {volume}%"
        );
        assert_eq!(
            select_format(&config, "{volume}%", "format-bluetooth", "low"),
            "BT {volume}%"
        );
        assert_eq!(
            select_format(&config, "{volume}%", "format-muted", "high"),
            "muted"
        );
        // `label_base.format` may hold a toggled format-alt.
        assert_eq!(
            select_format(&config, "ALT", "format-warning", "high"),
            "ALT"
        );
    }

    #[test]
    fn icon_alts_match_upstream_order_and_form_factor() {
        assert_eq!(
            wp_icon_alts("Speaker", "Mic", "internal", false),
            vec!["Speaker", "Mic"]
        );
        assert_eq!(
            wp_icon_alts("Speaker", "Mic", "headphone", true),
            vec![
                "Speaker-muted",
                "Speaker",
                "Mic",
                "headphone-muted",
                "headphone",
                "default-muted"
            ]
        );
        assert_eq!(
            wp_icon_alts("Speaker", "Mic", "Speaker", false),
            vec!["Speaker", "Mic", "speaker"]
        );
    }

    #[test]
    fn scroll_min_step_prevents_stuck_low_volume() {
        assert_eq!(
            apply_min_step(ScrollDir::Up, 0.000001, 0.000002, 0.01),
            0.010001
        );
        assert_eq!(apply_min_step(ScrollDir::Down, 0.5, 0.49, 0.01), 0.49);
        assert_eq!(apply_min_step(ScrollDir::Down, 0.005, 0.0, 0.01), -0.005);
    }
}
