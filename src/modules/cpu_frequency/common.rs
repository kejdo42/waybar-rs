// cpu_frequency/* — CPU frequency GHz.

use crate::a_label::ALabel;
use crate::a_module::{AModuleBase, IModule, ModuleEvent};
use crate::modules::start_periodic;
use crate::util::format::{format as format_args, ArgStore};
use crate::util::sleeper_thread::SleeperThread;

pub struct CpuFrequency {
    pub label_base: ALabel,
    thread_: SleeperThread,
}

impl CpuFrequency {
    /// Stop the periodic worker.
    pub fn stop_thread(&mut self) {
        self.thread_.stop();
    }

    pub fn new(id: &str, config: &serde_json::Value) -> Self {
        let label_base = ALabel::new(
            config,
            "cpu_frequency",
            id,
            "{avg_frequency}",
            10,
            false,
            false,
            false,
        );
        let thread_ = start_periodic(&label_base);
        Self {
            label_base,
            thread_,
        }
    }

    pub fn parse_cpu_frequencies() -> anyhow::Result<Vec<f32>> {
        let file_path_ = "/proc/cpuinfo";
        let contents = match std::fs::read_to_string(file_path_) {
            Ok(c) => c,
            Err(_) => anyhow::bail!("Can't open {file_path_}"),
        };
        let mut frequencies = Vec::new();
        for line in contents.lines() {
            if !line.starts_with("cpu MHz") {
                continue;
            }
            let Some(colon) = line.find(':') else {
                continue;
            };
            let value_str = line[colon + 1..].trim_start();
            let digits: String = value_str
                .chars()
                .take_while(|c| c.is_ascii_digit())
                .collect();
            let frequency = digits.parse::<i64>().unwrap_or(0);
            frequencies.push(frequency as f32);
        }

        if frequencies.is_empty() {
            let cpufreq_dir = "/sys/devices/system/cpu/cpufreq";
            let frequency_files = ["/cpuinfo_min_freq", "/cpuinfo_max_freq"];
            if let Ok(entries) = std::fs::read_dir(cpufreq_dir) {
                for p in entries.flatten() {
                    for freq_file in frequency_files {
                        let freq_file_path = p.path().join(freq_file.trim_start_matches('/'));
                        // Condition uses `p.path().string() + freq_file`, e.g.
                        // `.../policy0/cpuinfo_min_freq`. We try that first.
                        let alt = format!("{}{}", p.path().display(), freq_file);
                        let read_path = if freq_file_path.exists() {
                            freq_file_path
                        } else {
                            std::path::PathBuf::from(alt)
                        };
                        if let Ok(freq_value) = std::fs::read_to_string(&read_path) {
                            let first = freq_value.lines().next().unwrap_or("0");
                            let digits: String =
                                first.chars().take_while(|c| c.is_ascii_digit()).collect();
                            let frequency = digits.parse::<i64>().unwrap_or(0);
                            frequencies.push(frequency as f32 / 1000.0);
                        }
                    }
                }
            }
        }
        Ok(frequencies)
    }

    pub fn get_cpu_frequency() -> (f32, f32, f32) {
        let frequencies = match Self::parse_cpu_frequencies() {
            Ok(f) => f,
            Err(_) => return (0.0, 0.0, 0.0),
        };
        if frequencies.is_empty() {
            return (0.0, 0.0, 0.0);
        }

        let min = frequencies.iter().copied().fold(f32::INFINITY, f32::min);
        let max = frequencies
            .iter()
            .copied()
            .fold(f32::NEG_INFINITY, f32::max);
        let sum: f32 = frequencies.iter().sum();
        let avg_frequency = sum / frequencies.len() as f32;

        let max_frequency = (max / 10.0).ceil() / 100.0;
        let min_frequency = (min / 10.0).ceil() / 100.0;
        let avg_frequency = (avg_frequency / 10.0).ceil() / 100.0;
        // Return `(max,min,avg)`.
        (max_frequency, min_frequency, avg_frequency)
    }

    pub fn update_inner(&mut self) {
        let (max_frequency, min_frequency, avg_frequency) = Self::get_cpu_frequency();

        let mut format = self.label_base.format.clone();
        let state = self
            .label_base
            .get_state(avg_frequency.clamp(0.0, 255.0) as u8, false);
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
            args.add(
                "icon",
                self.label_base.get_icon_with_alts(
                    avg_frequency.clamp(0.0, 100.0) as u16,
                    &icons,
                    0,
                ),
            );
            args.add("max_frequency", max_frequency);
            args.add("min_frequency", min_frequency);
            args.add("avg_frequency", avg_frequency);

            let rendered = format_args(&format, &args);
            self.label_base.set_label_markup(&rendered);
            if self.label_base.base.tooltip_enabled() {
                let default_tooltip =
                    "Minimum frequency: {min_frequency}\nAverage frequency: {avg_frequency}\nMaximum frequency: {max_frequency}\n";
                let tooltip_format = self
                    .label_base
                    .base
                    .resolve_tooltip_format(default_tooltip, &state);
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

impl IModule for CpuFrequency {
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
