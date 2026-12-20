// pulseaudio.cpp — sink/source volume, mute and descriptions.

use std::sync::Arc;

use crate::a_label::ALabel;
use crate::a_module::{AModuleBase, IModule, ModuleEvent};
use crate::util::audio_backend::{AudioBackend, PulseaudioTarget};
use crate::util::format::{format as format_args, ArgStore};

pub struct Pulseaudio {
    pub label_base: ALabel,
    backend: Arc<AudioBackend>,
    target: PulseaudioTarget,
}

impl Pulseaudio {
    pub fn new(id: &str, config: &serde_json::Value) -> anyhow::Result<Self> {
        let label_base = ALabel::new(config, "pulseaudio", id, "{volume}%", 1, false, true, true);
        let dp = label_base.base.dp.clone();
        let backend = AudioBackend::new(move || dp.emit())?;
        backend.set_ignored_sinks(
            &config
                .get("ignored-sinks")
                .cloned()
                .unwrap_or(serde_json::Value::Null),
        );
        backend.set_sink_mapping(
            config
                .get("sink-mapping")
                .unwrap_or(&serde_json::Value::Null),
        );
        let target = match config.get("target").and_then(|v| v.as_str()) {
            Some("source") => PulseaudioTarget::Source,
            _ => PulseaudioTarget::Sink,
        };
        Ok(Self {
            label_base,
            backend,
            target,
        })
    }

    pub fn update_inner(&mut self) {
        // Upstream renders the default sink regardless of `target`; `target`
        // only selects what scroll (and the legacy toggle action) controls.
        let volume = self.backend.get_sink_volume();
        let bluetooth = self.backend.is_bluetooth();
        let sink_muted = self.backend.get_sink_muted();
        let sink_desc = self.backend.get_sink_desc();
        let source_desc = self.backend.get_source_desc();
        let source_volume = self.backend.get_source_volume();
        let source_muted = self.backend.get_source_muted();
        let muted = sink_muted;
        let escape = |text: &str| -> String {
            glib::markup_escape_text(&crate::util::string::to_single_line(text)).to_string()
        };
        let desc = escape(&sink_desc);
        let source = escape(&source_desc);

        for class in ["bluetooth", "muted", "sink-muted", "source-muted"] {
            self.label_base.label.remove_css_class(class);
        }
        if bluetooth {
            self.label_base.label.add_css_class("bluetooth");
        }
        if muted {
            self.label_base.label.add_css_class("muted");
            self.label_base.label.add_css_class("sink-muted");
        }
        if source_muted {
            self.label_base.label.add_css_class("source-muted");
        }

        // `getState(volume, true)` maintains the configured state CSS classes
        // (`low`, `medium`, `high`, ...) and returns the state name.
        let state = self.label_base.get_state(volume.min(255) as u8, true);
        let format = format_template(
            &self.label_base.base.config,
            self.label_base.alt,
            &self.label_base.format,
            bluetooth,
            muted,
            &state,
        );

        // `{format_source}` is itself rendered from the source-level format
        // (default `{volume}%`) using the source volume.
        let format_source_template = if source_muted {
            self.label_base
                .base
                .config
                .get("format-source-muted")
                .and_then(|v| v.as_str())
        } else {
            self.label_base
                .base
                .config
                .get("format-source")
                .and_then(|v| v.as_str())
        }
        .unwrap_or("{volume}%");
        let mut source_args = ArgStore::new();
        source_args.add("volume", i64::from(source_volume));
        source_args.add("source_desc", source.clone());
        let format_source = format_args(format_source_template, &source_args);

        // Mirrors upstream `getPulseIcon()` alt lookup order.
        let mut icon_alts: Vec<String> = Vec::new();
        let sink_name = self.backend.get_current_sink_name();
        if sink_muted && !sink_name.is_empty() {
            icon_alts.push(format!("{sink_name}-muted"));
        }
        if !sink_name.is_empty() {
            icon_alts.push(sink_name);
        }
        let default_source = self.backend.get_default_source_name();
        if !default_source.is_empty() {
            icon_alts.push(default_source);
        }
        let port_form = format!(
            "{}{}",
            self.backend.get_sink_port_name(),
            self.backend.get_form_factor()
        )
        .to_lowercase();
        for port in [
            "headphone",
            "speaker",
            "hdmi",
            "headset",
            "hands-free",
            "portable",
            "car",
            "hifi",
            "phone",
        ] {
            if port_form.contains(port) {
                if sink_muted {
                    icon_alts.push(format!("{port}-muted"));
                }
                icon_alts.push(port.to_string());
                break;
            }
        }
        if sink_muted {
            icon_alts.push("default-muted".to_string());
        }

        let mut args = ArgStore::new();
        args.add("volume", i64::from(volume));
        args.add(
            "icon",
            self.label_base.get_icon_with_alts(volume, &icon_alts, 0),
        );
        args.add("desc", desc.clone());
        args.add("source", source.clone());
        args.add("source_desc", source);
        args.add("source_volume", i64::from(source_volume));
        args.add("format_source", format_source);
        args.add("sink", self.backend.get_current_sink_name());
        args.add("card", "");
        args.add("port", self.backend.get_sink_port_name());
        args.add("source-muted", source_muted);
        args.add("bluetooth", bluetooth);
        let rendered = format_args(&format, &args);
        let changed = self.label_base.set_label_markup(&rendered);
        if changed {
            self.label_base
                .base
                .event_box
                .set_visible(!rendered.is_empty());
        }

        if self.label_base.base.tooltip_enabled() {
            let tooltip = match self
                .label_base
                .base
                .config
                .get("tooltip-format")
                .and_then(|v| v.as_str())
                .filter(|value| !value.is_empty())
            {
                Some(tooltip_format) => format_args(tooltip_format, &args),
                None => desc.clone(),
            };
            self.label_base.set_tooltip_markup(&tooltip);
        }
        self.label_base.base.update();
    }

    pub fn handle_toggle(&mut self, event: ModuleEvent) -> bool {
        // Upstream pulseaudio has no built-in click action; configured
        // `on-click*` commands, `format-alt` toggling and `on-click-copy` are
        // handled by ALabel.
        self.label_base.handle_toggle(event)
    }
}

impl IModule for Pulseaudio {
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
        if name == "toggle_mute" {
            match self.target {
                PulseaudioTarget::Sink => self.backend.toggle_sink_mute(),
                PulseaudioTarget::Source => self.backend.toggle_source_mute(),
            }
        }
    }

    fn handle_scroll(&mut self, dx: f64, dy: f64, smooth: bool) -> bool {
        let has_custom_scroll = {
            let config = &self.label_base.base.config;
            config
                .get("on-scroll-up")
                .is_some_and(|value| value.is_string())
                || config
                    .get("on-scroll-down")
                    .is_some_and(|value| value.is_string())
        };
        // User scroll actions take over completely; when configured, do not
        // also change the volume (upstream returns `AModule::handleScroll`).
        if has_custom_scroll {
            return self.dispatch_base_scroll(dx, dy, smooth);
        }
        let config = &self.label_base.base.config;
        let step = config
            .get("scroll-step")
            .and_then(|v| v.as_f64())
            .unwrap_or(1.0);
        let max = config
            .get("max-volume")
            .and_then(|v| v.as_u64())
            .unwrap_or(100) as u16;
        let dir = self.label_base.base.get_scroll_dir(dx, dy, smooth);
        let change = match dir {
            crate::a_module::ScrollDir::Up | crate::a_module::ScrollDir::Right => {
                crate::util::backend_common::ChangeType::Increase
            }
            crate::a_module::ScrollDir::Down | crate::a_module::ScrollDir::Left => {
                crate::util::backend_common::ChangeType::Decrease
            }
            crate::a_module::ScrollDir::None => return true,
        };
        self.backend
            .change_volume_step(change, step, max, self.target);
        true
    }

    fn handle_toggle(&mut self, event: ModuleEvent) -> bool {
        Pulseaudio::handle_toggle(self, event)
    }
}

/// Selects the pulseaudio format key chain following upstream
/// `Pulseaudio::update`: bluetooth/source → muted (falling back from
/// `format-bluetooth-muted` to `format-muted`) → `<name>-<state>` → `<name>`.
fn format_template(
    config: &serde_json::Value,
    alt: bool,
    current_format: &str,
    bluetooth: bool,
    muted: bool,
    state: &str,
) -> String {
    if alt {
        return current_format.to_string();
    }
    let mut format_name = "format".to_string();
    if bluetooth {
        format_name.push_str("-bluetooth");
    }
    if muted {
        if format_name != "format"
            && config
                .get(format!("{format_name}-muted"))
                .and_then(|v| v.as_str())
                .is_none()
        {
            format_name = "format".to_string();
        }
        format_name.push_str("-muted");
    }
    if !state.is_empty() {
        let state_key = format!("{format_name}-{state}");
        if let Some(value) = config.get(&state_key).and_then(|v| v.as_str()) {
            return value.to_string();
        }
    }
    config
        .get(&format_name)
        .and_then(|v| v.as_str())
        .map(str::to_string)
        .unwrap_or_else(|| current_format.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn bluetooth_muted_falls_back_to_generic_muted_format() {
        let config = json!({
            "format": "{icon} {volume}%",
            "format-bluetooth": "BT {volume}%",
            "format-muted": "MUTED {volume}%"
        });
        assert_eq!(
            format_template(&config, false, "{icon} {volume}%", true, true, ""),
            "MUTED {volume}%"
        );
        let config = json!({
            "format": "N {volume}%",
            "format-bluetooth-muted": "BTM {volume}%"
        });
        assert_eq!(
            format_template(&config, false, "N {volume}%", true, true, ""),
            "BTM {volume}%"
        );
    }

    #[test]
    fn state_suffix_overrides_base_format_and_alt_wins() {
        let config = json!({
            "format": "V {volume}%",
            "format-low": "LOW {volume}%",
            "format-high": "HIGH {volume}%",
            "format-bluetooth-low": "BTL {volume}%"
        });
        assert_eq!(
            format_template(&config, false, "V {volume}%", false, false, "high"),
            "HIGH {volume}%"
        );
        assert_eq!(
            format_template(&config, false, "V {volume}%", true, false, "low"),
            "BTL {volume}%"
        );
        assert_eq!(
            format_template(&config, true, "ALT {volume}%", false, false, "high"),
            "ALT {volume}%"
        );
    }
}
