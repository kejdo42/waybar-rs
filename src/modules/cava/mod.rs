// Wayland-only / feature-gated module family.

pub mod cava_backend;
pub mod cava_glsl;
pub mod cava_raw;
pub mod frontend;

use crate::a_label::ALabel;
use crate::a_module::{AModuleBase, IModule};

/// `cava` module — feature-gated on libcava upstream. This build has no
/// libcava link dependency, so the module accepts the full configuration and
/// mirrors `CavaRaw`'s silence state machine while reporting no spectrum data.
pub struct Cava {
    pub label_base: ALabel,
    hide_on_silence: bool,
    format_silent: String,
}

impl Cava {
    pub fn new(id: &str, config: &serde_json::Value) -> Self {
        let label_base = ALabel::new(config, "cava", id, "{}", 60, false, false, false);
        let hide_on_silence = config
            .get("hide_on_silence")
            .and_then(|value| value.as_bool())
            .unwrap_or(false);
        let format_silent = config
            .get("format_silent")
            .and_then(|value| value.as_str())
            .unwrap_or("")
            .to_string();
        log::warn!(
            "module cava: libcava backend is not linked in this build; no audio spectrum will be displayed"
        );
        let mut module = Self {
            label_base,
            hide_on_silence,
            format_silent,
        };
        // The backend starts without audio samples, i.e. silent.
        module.set_silent(true);
        module
    }

    /// Apply the silent state exactly like `CavaRaw::onSilence` / `onUpdate`.
    pub fn set_silent(&mut self, silent: bool) {
        let label = &self.label_base.label;
        if silent {
            if label.has_css_class("updated") {
                label.remove_css_class("updated");
            }
            if self.hide_on_silence {
                // Clear the label markup before hiding to prevent GTK from
                // rendering a NULL Pango layout.
                label.set_markup("");
                label.set_visible(false);
            } else if !self.format_silent.is_empty() {
                label.set_markup(&self.format_silent);
            }
            label.add_css_class("silent");
        } else {
            label.remove_css_class("silent");
            if !label.has_css_class("updated") {
                label.add_css_class("updated");
            }
            label.set_visible(true);
        }
    }

    pub fn update_inner(&mut self) {
        self.label_base.base.update();
    }
}

impl IModule for Cava {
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
        if name == "mode" {
            log::warn!("Cava. The 'mode' action requires the libcava backend");
        } else {
            log::error!("Cava. Unsupported action \"{name}\"");
        }
    }

    fn handle_toggle(&mut self, event: crate::a_module::ModuleEvent) -> bool {
        self.label_base.handle_toggle(event)
    }
}
