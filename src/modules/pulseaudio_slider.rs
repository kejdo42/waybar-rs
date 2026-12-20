// pulseaudio_slider.cpp / pulseaudio_slider.hpp — ASlider bound to PulseAudio.
//
// Ported from upstream b4f03e63. The GTK4 `Scale` is owned by `ASlider`;
// `IModule::post_attach` wires `value-changed` once `Bar` has wrapped the
// module in an `Rc`, so no self-pointer or unsafe code is required.

use std::cell::RefCell;
use std::rc::Weak;
use std::sync::Arc;

use crate::a_module::{AModuleBase, IModule};
use crate::a_slider::ASlider;
use crate::util::audio_backend::{AudioBackend, PulseaudioTarget};

pub struct PulseaudioSlider {
    pub slider: ASlider,
    backend: Arc<AudioBackend>,
    target: PulseaudioTarget,
    zero_on_mute: bool,
    unmute_on_volume_change: bool,
    previously_muted: bool,
}

impl PulseaudioSlider {
    pub fn new(id: &str, config: &serde_json::Value) -> anyhow::Result<Self> {
        let slider = ASlider::new_owned(config, "pulseaudio-slider", id);
        let dp = slider.base.dp.clone();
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
        // Upstream header defaults both flags to true when the config key is
        // missing or not a bool (to preserve historic behaviour).
        let zero_on_mute = bool_config_or_true(config, "zero-on-mute");
        let unmute_on_volume_change = bool_config_or_true(config, "unmute-on-volume-change");

        Ok(Self {
            slider,
            backend,
            target,
            zero_on_mute,
            unmute_on_volume_change,
            previously_muted: false,
        })
    }

    pub fn update_inner(&mut self) {
        let mut display_value = i32::from(self.backend.get_volume(self.target));
        let is_muted = self.backend.get_muted(self.target);

        if is_muted {
            if self.zero_on_mute {
                display_value = self.slider.min;
            }
            if !self.previously_muted {
                self.slider.scale.add_css_class("muted");
            }
        } else if self.previously_muted {
            self.slider.scale.remove_css_class("muted");
        }

        self.slider.scale.set_value(f64::from(display_value));
        self.previously_muted = is_muted;
        self.slider.base.update();
    }

    pub fn on_value_changed(&mut self) {
        let value = self.slider.scale.value() as u16;
        // Do not set volume 0 if the sink was muted elsewhere.
        if !self.backend.get_muted(self.target) || value != 0 {
            if self.unmute_on_volume_change {
                self.backend.unmute(self.target);
            }
            self.backend.change_volume(
                value,
                self.slider.min as u16,
                self.slider.max as u16,
                self.target,
            );
        }
    }
}

fn bool_config_or_true(config: &serde_json::Value, key: &str) -> bool {
    config.get(key).and_then(|v| v.as_bool()).unwrap_or(true)
}

fn notify_value_changed(weak: &Weak<RefCell<Box<dyn IModule>>>) {
    if let Some(module) = weak.upgrade() {
        // Programmatic `update_inner` / `handle_scroll` updates run while the
        // module is already mutably borrowed; upstream C++ re-enters safely,
        // Rust's RefCell must skip the duplicate notification (scroll
        // explicitly applies the change).
        if let Ok(mut module) = module.try_borrow_mut() {
            module.on_value_changed();
        }
    }
}

impl IModule for PulseaudioSlider {
    fn base(&self) -> &AModuleBase {
        &self.slider.base
    }
    fn base_mut(&mut self) -> &mut AModuleBase {
        &mut self.slider.base
    }

    fn post_attach(&mut self, weak: Weak<RefCell<Box<dyn IModule>>>) {
        let scale = self.slider.scale.clone();
        scale.connect_value_changed(move |_scale| {
            notify_value_changed(&weak);
        });
    }

    fn update(&mut self) {
        self.update_inner();
    }

    fn on_value_changed(&mut self) {
        PulseaudioSlider::on_value_changed(self);
    }

    fn widget(&self) -> &crate::ui::Widget {
        self.slider.base.event_box.as_ref()
    }

    fn do_action(&mut self, _name: &str) {}

    fn handle_scroll(&mut self, dx: f64, dy: f64, smooth: bool) -> bool {
        let has_custom_scroll = {
            let config = &self.slider.base.config;
            config
                .get("on-scroll-up")
                .is_some_and(|value| value.is_string())
                || config
                    .get("on-scroll-down")
                    .is_some_and(|value| value.is_string())
        };
        if has_custom_scroll {
            return self.dispatch_base_scroll(dx, dy, smooth);
        }
        let step = self
            .slider
            .base
            .config
            .get("scroll-step")
            .and_then(|v| v.as_f64())
            .unwrap_or(1.0);
        let dir = self.slider.base.get_scroll_dir(dx, dy, smooth);
        let current = self.slider.scale.value();
        let delta = match dir {
            crate::a_module::ScrollDir::Up | crate::a_module::ScrollDir::Right => step,
            crate::a_module::ScrollDir::Down | crate::a_module::ScrollDir::Left => -step,
            _ => 0.0,
        };
        if delta != 0.0 {
            let max = f64::from(self.slider.max);
            self.slider
                .scale
                .set_value((current + delta).clamp(0.0, max));
            // The value-changed callback cannot re-borrow `self` during
            // `handle_scroll`; apply the new value here.
            self.on_value_changed();
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct CountingModule {
        base: AModuleBase,
        calls: std::rc::Rc<std::cell::Cell<usize>>,
    }

    impl CountingModule {
        fn new(calls: std::rc::Rc<std::cell::Cell<usize>>) -> Self {
            Self {
                base: AModuleBase::new(&serde_json::json!({}), "counting", "", false, false),
                calls,
            }
        }
    }

    impl IModule for CountingModule {
        fn base(&self) -> &AModuleBase {
            &self.base
        }
        fn base_mut(&mut self) -> &mut AModuleBase {
            &mut self.base
        }
        fn update(&mut self) {}
        fn widget(&self) -> &crate::ui::Widget {
            self.base.event_box.as_ref()
        }
        fn do_action(&mut self, _name: &str) {}
        fn on_value_changed(&mut self) {
            self.calls.set(self.calls.get() + 1);
        }
    }

    #[test]
    fn value_changed_callback_skips_reentrant_borrow() {
        let _window = crate::ui::Window::new();
        let calls = std::rc::Rc::new(std::cell::Cell::new(0usize));
        let rc: std::rc::Rc<RefCell<Box<dyn IModule>>> = std::rc::Rc::new(RefCell::new(Box::new(
            CountingModule::new(std::rc::Rc::clone(&calls)),
        )));
        let weak = std::rc::Rc::downgrade(&rc);
        {
            let _borrowed = rc.borrow_mut();
            // Must not panic while the module is already borrowed.
            notify_value_changed(&weak);
        }
        assert_eq!(calls.get(), 0);
        // After the borrow is released a real UI signal reaches the module.
        notify_value_changed(&weak);
        assert_eq!(calls.get(), 1);
    }

    #[test]
    fn defaults_match_upstream() {
        let config = serde_json::json!({});
        assert!(bool_config_or_true(&config, "zero-on-mute"));
        assert!(bool_config_or_true(&config, "unmute-on-volume-change"));
        let config = serde_json::json!({
            "zero-on-mute": false,
            "unmute-on-volume-change": false
        });
        assert!(!bool_config_or_true(&config, "zero-on-mute"));
        assert!(!bool_config_or_true(&config, "unmute-on-volume-change"));
        let config = serde_json::json!({"zero-on-mute": "yes"});
        assert!(bool_config_or_true(&config, "zero-on-mute"));
    }
}
