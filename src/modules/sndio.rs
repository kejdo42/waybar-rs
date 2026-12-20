// sndio.cpp — volume via sndioctl (libsndio is optional on the X11 target).

use crate::a_label::ALabel;
use crate::a_module::{AModuleBase, IModule, ModuleEvent};
use crate::modules::start_periodic;
use crate::util::format::{format as format_args, ArgStore};

pub struct Sndio {
    pub label_base: ALabel,
    volume: i64,
    old_volume: i64,
    muted: bool,
    _thread: crate::util::sleeper_thread::SleeperThread,
}

impl Sndio {
    pub fn new(id: &str, config: &serde_json::Value) -> Self {
        let label_base = ALabel::new(config, "sndio", id, "{volume}%", 5, false, true, true);
        let _thread = start_periodic(&label_base);
        Self {
            label_base,
            volume: 0,
            old_volume: 0,
            muted: false,
            _thread,
        }
    }

    /// Returns `(percent, fraction)` from `sndioctl output.level`, whose value
    /// is normalized to `0.0..=1.0`.
    fn volume() -> (i64, f64) {
        let output = std::process::Command::new("sndioctl")
            .arg("output.level")
            .output()
            .ok()
            .filter(|output| output.status.success())
            .map(|output| String::from_utf8_lossy(&output.stdout).into_owned())
            .unwrap_or_default();
        let value = output
            .split('=')
            .nth(1)
            .and_then(|v| v.trim().parse::<f64>().ok())
            .unwrap_or(0.0)
            .clamp(0.0, 1.0);
        ((value * 100.0).round() as i64, value)
    }

    fn set_volume(percent: i64) {
        let fraction = percent.clamp(0, 100) as f64 / 100.0;
        let _ = std::process::Command::new("sndioctl")
            .arg(format!("output.level={fraction:.6}"))
            .status();
    }

    pub fn update_inner(&mut self) {
        let (volume, raw_value) = Self::volume();
        self.volume = volume;
        let muted = volume == 0;
        if muted {
            self.label_base.label.add_css_class("muted");
        } else {
            self.label_base.label.remove_css_class("muted");
        }
        let format = if muted {
            self.label_base
                .base
                .config
                .get("format-muted")
                .and_then(|v| v.as_str())
                .unwrap_or(&self.label_base.format)
                .to_string()
        } else {
            self.label_base.format.clone()
        };
        let mut args = ArgStore::new();
        args.add("volume", volume);
        args.add("raw_value", raw_value as f32);
        args.add(
            "icon",
            self.label_base.get_icon(volume as u16, "default", 100),
        );
        let rendered = format_args(&format, &args);
        self.label_base.label.set_markup(&rendered);
        self.label_base.base.update();
    }

    pub fn handle_toggle(&mut self, event: ModuleEvent) -> bool {
        // Toggle mute only when the user did not configure a click command.
        if self
            .label_base
            .base
            .config
            .get("on-click")
            .is_some_and(|value| value.is_string())
        {
            return self.label_base.handle_toggle(event);
        }
        self.volume = Self::volume().0;
        if self.muted {
            self.muted = false;
            Self::set_volume(self.old_volume);
        } else {
            self.muted = true;
            self.old_volume = self.volume;
            Self::set_volume(0);
        }
        true
    }
}

impl IModule for Sndio {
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
        let has_custom_scroll = {
            let config = &self.label_base.base.config;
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
            .label_base
            .base
            .config
            .get("scroll-step")
            .and_then(|v| v.as_i64())
            .unwrap_or(5);
        let dir = self.label_base.base.get_scroll_dir(dx, dy, smooth);
        if let Some(delta) = match dir {
            crate::a_module::ScrollDir::Up => Some(step),
            crate::a_module::ScrollDir::Down => Some(-step),
            _ => None,
        } {
            let volume = if self.muted {
                self.old_volume
            } else {
                Self::volume().0
            };
            self.muted = false;
            self.volume = (volume + delta).clamp(0, 100);
            Self::set_volume(self.volume);
        }
        true
    }

    fn handle_toggle(&mut self, event: ModuleEvent) -> bool {
        Sndio::handle_toggle(self, event)
    }
}
