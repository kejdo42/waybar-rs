// load.cpp — /proc/loadavg 1/5/15.

use crate::a_label::ALabel;
use crate::a_module::{AModuleBase, IModule, ModuleEvent};
use crate::modules::start_periodic;
use crate::util::format::{format as format_args, ArgStore};
use crate::util::sleeper_thread::SleeperThread;

pub struct Load {
    pub label_base: ALabel,
    thread_: SleeperThread,
}

impl Load {
    /// Stop the periodic worker.
    pub fn stop_thread(&mut self) {
        self.thread_.stop();
    }

    pub fn new(id: &str, config: &serde_json::Value) -> Self {
        let label_base = ALabel::new(config, "load", id, "{load1}", 10, false, false, false);
        let thread_ = start_periodic(&label_base);
        Self {
            label_base,
            thread_,
        }
    }

    pub fn get_load() -> anyhow::Result<(f64, f64, f64)> {
        let contents = std::fs::read_to_string("/proc/loadavg").unwrap_or_default();
        // Condition `getloadavg`. We read `/proc/loadavg`. We round UP to 2
        // decimals (`std::ceil(x * 100.0) / 100.0`), as upstream.
        let mut it = contents.split_whitespace();
        let load1 = it.next().and_then(|v| v.parse::<f64>().ok());
        let load5 = it.next().and_then(|v| v.parse::<f64>().ok());
        let load15 = it.next().and_then(|v| v.parse::<f64>().ok());
        match (load1, load5, load15) {
            (Some(a), Some(b), Some(c)) => {
                let ceil2 = |x: f64| (x * 100.0).ceil() / 100.0;
                Ok((ceil2(a), ceil2(b), ceil2(c)))
            }
            _ => anyhow::bail!("Can't get system load"),
        }
    }

    pub fn update_inner(&mut self) {
        let (load1, load5, load15) = match Self::get_load() {
            Ok(values) => values,
            Err(e) => {
                log::error!("{e}");
                self.hide();
                self.label_base.base.update();
                return;
            }
        };

        let default_tooltip = format!("Load 1: {load1}\nLoad 5: {load5}\nLoad 15: {load15}");
        let mut format = self.label_base.format.clone();
        let state = self
            .label_base
            .get_state(load1.clamp(0.0, 255.0) as u8, false);
        if !state.is_empty() {
            let key = format!("format-{state}");
            if let Some(s) = self
                .label_base
                .base
                .config
                .get(&key)
                .and_then(|v| v.as_str())
            {
                format = s.to_string();
            }
        }

        if format.is_empty() {
            self.hide();
        } else {
            self.show();
            let icons = vec![state.clone()];
            let mut args = ArgStore::new();
            args.add("load1", load1);
            args.add("load5", load5);
            args.add("load15", load15);
            args.add(
                "icon1",
                self.label_base
                    .get_icon_with_alts(load1.clamp(0.0, 100.0) as u16, &icons, 0),
            );
            args.add(
                "icon5",
                self.label_base
                    .get_icon_with_alts(load5.clamp(0.0, 100.0) as u16, &icons, 0),
            );
            args.add(
                "icon15",
                self.label_base
                    .get_icon_with_alts(load15.clamp(0.0, 100.0) as u16, &icons, 0),
            );

            let rendered = format_args(&format, &args);
            self.label_base.set_label_markup(&rendered);
            if self.label_base.base.tooltip_enabled() {
                let tooltip_format = self
                    .label_base
                    .base
                    .resolve_tooltip_format(&default_tooltip, &state);
                let rendered_tooltip = format_args(&tooltip_format, &args);
                self.label_base.set_tooltip_markup(&rendered_tooltip);
            }
        }
        self.label_base.base.update();
    }

    fn hide(&self) {
        self.label_base.base.event_box.set_visible(false);
    }
    fn show(&self) {
        self.label_base.base.event_box.set_visible(true);
    }
}

impl IModule for Load {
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
}
