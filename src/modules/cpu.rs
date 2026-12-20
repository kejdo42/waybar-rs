// cpu.cpp — aggregate + per-core usage, load, frequency.

use crate::a_label::ALabel;
use crate::a_module::{AModuleBase, IModule, ModuleEvent};
use crate::modules::cpu_frequency::CpuFrequency;
use crate::modules::cpu_usage::CpuUsage;
use crate::modules::load::Load;
use crate::modules::start_periodic;
use crate::util::format::{format as format_args, ArgStore};
use crate::util::sleeper_thread::SleeperThread;

pub struct Cpu {
    pub label_base: ALabel,
    prev_times_: Vec<(u64, u64)>,
    thread_: SleeperThread,
}

impl Cpu {
    /// Stop the periodic worker.
    pub fn stop_thread(&mut self) {
        self.thread_.stop();
    }

    pub fn new(id: &str, config: &serde_json::Value) -> Self {
        let label_base = ALabel::new(config, "cpu", id, "{usage}%", 10, false, false, false);
        let thread_ = start_periodic(&label_base);
        Self {
            label_base,
            prev_times_: Vec::new(),
            thread_,
        }
    }

    pub fn update_inner(&mut self) {
        let (load1, load5, load15) = Load::get_load().unwrap_or((0.0, 0.0, 0.0));
        let (cpu_usage, tooltip) = CpuUsage::get_cpu_usage(&mut self.prev_times_);
        let (max_frequency, min_frequency, avg_frequency) = CpuFrequency::get_cpu_frequency();

        let mut format = self.label_base.format.clone();
        let total_usage = if cpu_usage.is_empty() {
            0
        } else {
            cpu_usage[0]
        };
        let state = self
            .label_base
            .get_state(total_usage.clamp(0, 255) as u8, false);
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
            hide(&self.label_base);
        } else {
            show(&self.label_base);
            let icons = vec![state.clone()];
            let mut args = ArgStore::new();
            args.add("load", load1);
            args.add("load1", load1);
            args.add("load5", load5);
            args.add("load15", load15);
            args.add("usage", total_usage);
            args.add(
                "icon",
                self.label_base.get_icon_with_alts(total_usage, &icons, 0),
            );
            args.add("max_frequency", max_frequency);
            args.add("min_frequency", min_frequency);
            args.add("avg_frequency", avg_frequency);

            let mut arg_names = Vec::new();
            let mut all_icons = String::new();
            for (i, _) in cpu_usage.iter().enumerate().skip(1) {
                let core_i = i - 1;
                let usage_key = format!("usage{core_i}");
                args.add(usage_key.clone(), cpu_usage[i]);
                arg_names.push(usage_key);
                let core_icon = self.label_base.get_icon_with_alts(cpu_usage[i], &icons, 0);
                all_icons.push_str(&core_icon);
                let icon_key = format!("icon{core_i}");
                args.add(icon_key.clone(), core_icon);
                arg_names.push(icon_key);
            }
            args.add("icons", all_icons);
            // Compatibility alias used by some community configs for the
            // number of logical cores; upstream's fmt store has no such key
            // (it warns there too), but supplying it is harmless.
            args.add("cores", cpu_usage.len().saturating_sub(1) as i64);

            let rendered = format_args(&format, &args);
            self.label_base.set_label_markup(&rendered);
            if self.label_base.base.tooltip_enabled() {
                let tooltip_format = self
                    .label_base
                    .base
                    .resolve_tooltip_format(&tooltip, &state);
                let rendered_tooltip = format_args(&tooltip_format, &args);
                self.label_base.set_tooltip_markup(&rendered_tooltip);
            }
        }
        self.label_base.base.update();
    }
}

fn hide(label: &ALabel) {
    label.base.event_box.set_visible(false);
}
fn show(label: &ALabel) {
    label.base.event_box.set_visible(true);
}

impl IModule for Cpu {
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
