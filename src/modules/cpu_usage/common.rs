// cpu_usage/*.cpp + common.cpp — per-core + total CPU usage.

use crate::a_label::ALabel;
use crate::a_module::{AModuleBase, IModule, ModuleEvent};
use crate::modules::start_periodic;
use crate::util::format::{format as format_args, ArgStore};
use crate::util::sleeper_thread::SleeperThread;

pub struct CpuUsage {
    pub label_base: ALabel,
    prev_times_: Vec<(u64, u64)>,
    thread_: SleeperThread,
}

impl CpuUsage {
    /// Stop the periodic worker.
    pub fn stop_thread(&mut self) {
        self.thread_.stop();
    }

    pub fn new(id: &str, config: &serde_json::Value) -> Self {
        let label_base = ALabel::new(config, "cpu_usage", id, "{usage}%", 10, false, false, false);
        let thread_ = start_periodic(&label_base);
        Self {
            label_base,
            prev_times_: Vec::new(),
            thread_,
        }
    }

    pub fn parse_cpuinfo() -> Vec<(u64, u64)> {
        // `/sys/devices/system/cpu/present` last index.
        let mut cpu_present_last = 0u64;
        if let Ok(mut text) = std::fs::read_to_string("/sys/devices/system/cpu/present") {
            text.truncate(text.find('\n').unwrap_or(text.len()));
            if let Some(last_separator) = text.rfind(['-', ',']) {
                if last_separator + 1 < text.len() {
                    cpu_present_last = text[last_separator + 1..]
                        .trim()
                        .parse::<u64>()
                        .unwrap_or(0);
                }
            }
        }

        let data_dir_ = "/proc/stat";
        let Ok(contents) = std::fs::read_to_string(data_dir_) else {
            log::error!("Can't open {data_dir_}");
            return Vec::new();
        };
        Self::parse_cpu_stat(&contents, cpu_present_last)
    }

    fn parse_cpu_stat(contents: &str, cpu_present_last: u64) -> Vec<(u64, u64)> {
        let mut cpuinfo: Vec<(u64, u64)> = Vec::new();
        let mut current_cpu_number: i64 = -1; // first line total, second cpu0
        for line in contents.lines() {
            if !line.starts_with("cpu") {
                break;
            }

            // Strip the "cpu" / "cpuN" prefix without skipping a report field.
            // The aggregate line uses "cpu  user nice ...", while per-core
            // lines use "cpuN user nice ...". Upstream's fixed `substr(5)`
            // works for both because the two leading spaces / space after the
            // index are trimmed by the string stream.
            let after_label = &line[3..];
            let digits_end = after_label
                .find(|c: char| !c.is_ascii_digit())
                .unwrap_or(after_label.len());
            let (line_cpu_number, rest) = if line.starts_with("cpu ") {
                (None, after_label.trim_start())
            } else {
                let number = after_label[..digits_end].parse::<u64>().unwrap_or(0);
                (Some(number), after_label[digits_end..].trim_start())
            };

            if let Some(line_cpu_number) = line_cpu_number {
                while line_cpu_number > current_cpu_number.max(0) as u64 {
                    cpuinfo.push((0, 0)); // offline CPUs
                    current_cpu_number += 1;
                }
            }

            let times: Vec<u64> = rest
                .split_whitespace()
                .take_while(|t| t.chars().all(|c| c.is_ascii_digit()))
                .filter_map(|t| t.parse::<u64>().ok())
                .collect();

            let mut idle_time = 0u64;
            let mut total_time = 0u64;
            if times.len() >= 5 {
                idle_time = times[3] + times[4]; // idle + iowait
                total_time = times.iter().sum();
            }
            cpuinfo.push((idle_time, total_time));
            current_cpu_number += 1;
        }

        let mut current = current_cpu_number.max(0) as u64;
        while cpu_present_last >= current {
            cpuinfo.push((0, 0));
            current += 1;
        }
        cpuinfo
    }

    fn usage_percent(prev: (u64, u64), curr: (u64, u64)) -> u16 {
        let (prev_idle, prev_total) = prev;
        let (curr_idle, curr_total) = curr;
        let delta_idle = curr_idle.saturating_sub(prev_idle) as f32;
        let delta_total = curr_total.saturating_sub(prev_total) as f32;
        if delta_total > 0.0 {
            (100.0 * (1.0 - delta_idle / delta_total)) as u16
        } else {
            0
        }
    }

    pub fn get_cpu_usage(prev_times: &mut Vec<(u64, u64)>) -> (Vec<u16>, String) {
        if prev_times.is_empty() {
            *prev_times = Self::parse_cpuinfo();
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        let curr_times = Self::parse_cpuinfo();
        let mut tooltip = String::new();
        let mut usage = Vec::new();

        if curr_times.len() != prev_times.len() {
            if !curr_times.is_empty() && !prev_times.is_empty() {
                let tmp = Self::usage_percent(prev_times[0], curr_times[0]);
                tooltip = format!("Total: {tmp}%\nCores: (pending)");
                usage.push(tmp);
            } else {
                tooltip = "(pending)".to_string();
                usage.push(0);
            }
            *prev_times = curr_times;
            return (usage, tooltip);
        }

        for i in 0..curr_times.len() {
            let (curr_idle, curr_total) = curr_times[i];
            let (prev_idle, prev_total) = prev_times[i];
            if i > 0 && (curr_total == 0 || prev_total == 0) {
                tooltip = format!("{tooltip}\nCore{}: offline", i - 1);
                usage.push(0);
                continue;
            }
            let tmp = Self::usage_percent((prev_idle, prev_total), (curr_idle, curr_total));
            if i == 0 {
                tooltip = format!("Total: {tmp}%");
            } else {
                tooltip = format!("{tooltip}\nCore{}: {tmp}%", i - 1);
            }
            usage.push(tmp);
        }
        *prev_times = curr_times;
        (usage, tooltip)
    }

    pub fn update_inner(&mut self) {
        let (cpu_usage, tooltip) = Self::get_cpu_usage(&mut self.prev_times_);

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
            args.add("usage", total_usage);
            args.add(
                "icon",
                self.label_base.get_icon_with_alts(total_usage, &icons, 0),
            );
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

impl IModule for CpuUsage {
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

#[cfg(test)]
mod tests {
    use super::CpuUsage;

    #[test]
    fn parse_cpu_stat_keeps_user_field_and_offline_cores() {
        let stat = "cpu  100 10 20 1000 50 5 5 0 0 0\n\
cpu0 40 5 10 400 20 2 2 0 0 0\n\
cpu2 60 5 10 600 30 3 3 0 0 0\n\
intr 0\n";
        let rows = CpuUsage::parse_cpu_stat(stat, 2);
        assert_eq!(rows, vec![(1050, 1190), (420, 479), (0, 0), (630, 711),]);
    }

    #[test]
    fn parse_cpu_stat_handles_two_digit_cpu_numbers() {
        let stat = "cpu  0 0 0 100 0 0 0 0 0 0\n\
cpu9 0 0 0 10 0 0 0 0 0 0\n\
cpu10 5 0 5 20 0 0 0 0 0 0\n";
        let rows = CpuUsage::parse_cpu_stat(stat, 10);
        assert_eq!(rows[0], (100, 100));
        assert_eq!(rows[10], (10, 10));
        assert_eq!(rows[11], (20, 30));
        assert_eq!(rows.len(), 12);
    }

    #[test]
    fn usage_percent_matches_idle_and_busy_deltas() {
        assert_eq!(CpuUsage::usage_percent((100, 200), (200, 300)), 0);
        assert_eq!(CpuUsage::usage_percent((100, 200), (100, 300)), 100);
        assert_eq!(CpuUsage::usage_percent((100, 200), (150, 300)), 50);
        assert_eq!(CpuUsage::usage_percent((100, 200), (100, 200)), 0);
    }
}
