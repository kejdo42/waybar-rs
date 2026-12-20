// backlight.cpp — backlight brightness label + scroll.

use crate::a_label::ALabel;
use crate::a_module::{AModuleBase, IModule, ModuleEvent, ScrollDir};
use crate::util::backend_common::ChangeType;
use crate::util::backlight_backend::{best_device, BacklightBackend};
use crate::util::format::{format as format_args, ArgStore};

pub struct Backlight {
    pub label_base: ALabel,
    preferred_device_: String,
    backend: Option<BacklightBackend>,
    previous_format_: String,
}

impl Backlight {
    pub fn new(id: &str, config: &serde_json::Value) -> anyhow::Result<Self> {
        let label_base = ALabel::new(config, "backlight", id, "{percent}%", 2, false, false, true);
        let preferred_device_ = config
            .get("device")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();

        let interval = label_base.interval.max(std::time::Duration::from_millis(1));
        let dp = label_base.base.dp.clone();
        let backend = match BacklightBackend::new(interval, move || dp.emit()) {
            Ok(backend) => Some(backend),
            Err(e) => {
                log::error!("Backlight: {e}");
                None
            }
        };

        Ok(Self {
            label_base,
            preferred_device_,
            backend,
            previous_format_: String::new(),
        })
    }

    fn get_best(&self) -> Option<crate::util::backlight_backend::BacklightDevice> {
        let backend = self.backend.as_ref()?;
        let devices = backend.snapshot_devices();
        best_device(&devices, &self.preferred_device_)
    }

    pub fn update_inner(&mut self) {
        let best = self.get_best();
        let previous_best_device = self
            .backend
            .as_ref()
            .and_then(|b| b.get_previous_best_device());
        let mut clear_label = false;

        if let Some(best) = &best {
            if previous_best_device.as_ref() == Some(best)
                && !self.previous_format_.is_empty()
                && self.previous_format_ == self.label_base.format
            {
                return;
            }

            if best.get_powered() {
                self.label_base.base.event_box.set_visible(true);

                let percent = if best.get_max() == 0 {
                    100u8
                } else {
                    ((f64::from(best.get_actual()) * 100.0) / f64::from(best.get_max())).round()
                        as u8
                };
                let percent_exp = if best.get_max() == 0 {
                    100u8
                } else {
                    ((f64::from(best.get_actual()) / f64::from(best.get_max()))
                        .powf(1.0 / std::f64::consts::E)
                        * 100.0)
                        .round() as u8
                };

                let state = self.label_base.get_state(percent, false);
                let mut current_format = self.label_base.format.clone();
                if !state.is_empty() {
                    let key = format!("format-{state}");
                    if let Some(s) = self
                        .label_base
                        .base
                        .config
                        .get(&key)
                        .and_then(|v| v.as_str())
                    {
                        current_format = s.to_string();
                    }
                }

                let mut args = ArgStore::new();
                args.add("percent", percent);
                args.add("percent_exp", percent_exp);
                args.add(
                    "icon",
                    self.label_base.get_icon_with_alt(percent.into(), "", 0),
                );
                args.add(
                    "icon_exp",
                    self.label_base.get_icon_with_alt(percent_exp.into(), "", 0),
                );

                let rendered = format_args(&current_format, &args);
                self.label_base.set_label_markup(&rendered);
                if self.label_base.base.tooltip_enabled() {
                    let tooltip_format = self
                        .label_base
                        .base
                        .config
                        .get("tooltip-format")
                        .and_then(|v| v.as_str())
                        .unwrap_or(&current_format);
                    let rendered_tooltip = format_args(tooltip_format, &args);
                    self.label_base.set_tooltip_markup(&rendered_tooltip);
                }
            } else {
                self.label_base.base.event_box.set_visible(false);
            }
        } else {
            if previous_best_device.is_none() {
                return;
            }
            clear_label = true;
        }

        if clear_label {
            self.label_base.label.set_markup("");
        }
        if let Some(backend) = &mut self.backend {
            backend.set_previous_best_device(best.as_ref());
        }
        self.previous_format_ = self.label_base.format.clone();
        self.label_base.base.update();
    }

    pub fn handle_scroll(&mut self, dx: f64, dy: f64, smooth: bool) -> bool {
        let config = self.label_base.base.config.clone();

        let custom_up = config
            .get("on-scroll-up")
            .map(|v| v.is_string())
            .unwrap_or(false);
        let custom_down = config
            .get("on-scroll-down")
            .map(|v| v.is_string())
            .unwrap_or(false);
        if custom_up || custom_down {
            return self.dispatch_base_scroll(dx, dy, smooth);
        }

        let Some(backend_ready) = &self.backend else {
            return true;
        };
        if !backend_ready.is_login_proxy_initialized() {
            return true;
        }

        let dir = self.label_base.base.get_scroll_dir(dx, dy, smooth);
        let ct = match dir {
            ScrollDir::Up | ScrollDir::Right => ChangeType::Increase,
            ScrollDir::Down | ScrollDir::Left => ChangeType::Decrease,
            ScrollDir::None => return true,
        };

        let mut step = 1.0;
        if let Some(s) = config.get("scroll-step").and_then(|v| v.as_f64()) {
            step = s;
        }
        let mut min_brightness = 0.0;
        if let Some(m) = config.get("min-brightness").and_then(|v| v.as_f64()) {
            min_brightness = m;
        }

        if let Some(backend) = &mut self.backend {
            backend.set_brightness(&self.preferred_device_, ct, step, min_brightness);
        }
        true
    }
}

impl IModule for Backlight {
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
    fn do_action(&mut self, _name: &str) {}
    fn handle_scroll(&mut self, dx: f64, dy: f64, smooth: bool) -> bool {
        Backlight::handle_scroll(self, dx, dy, smooth)
    }
}
