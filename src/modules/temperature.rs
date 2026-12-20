// temperature.cpp — hwmon / thermal zone temperature.

use crate::a_label::ALabel;
use crate::a_module::{AModuleBase, IModule, ModuleEvent};
use crate::modules::start_periodic;
use crate::util::format::{format as format_args, ArgStore};
use crate::util::sleeper_thread::SleeperThread;

pub struct Temperature {
    pub label_base: ALabel,
    file_path_: String,
    thread_: SleeperThread,
}

fn traverse_as_array<F>(value: Option<&serde_json::Value>, mut check_set_path: F)
where
    F: FnMut(&str) -> bool,
{
    match value {
        Some(serde_json::Value::String(s)) => {
            let _ = check_set_path(s);
        }
        Some(serde_json::Value::Array(items)) => {
            for item in items {
                if let Some(s) = item.as_str() {
                    if check_set_path(s) {
                        break;
                    }
                }
            }
        }
        _ => {}
    }
}

fn find_hwmon_by_name(name: &str) -> Option<std::path::PathBuf> {
    let entries = std::fs::read_dir("/sys/class/hwmon").ok()?;
    for entry in entries.flatten() {
        if let Ok(mut f) = std::fs::File::open(entry.path().join("name")) {
            use std::io::Read;
            let mut hwname = String::new();
            let _ = f.read_to_string(&mut hwname);
            let hwname = hwname.split_whitespace().next().unwrap_or("").to_string();
            if hwname == name {
                return Some(entry.path());
            }
        }
    }
    None
}

impl Temperature {
    pub fn new(id: &str, config: &serde_json::Value) -> Self {
        let label_base = ALabel::new(
            config,
            "temperature",
            id,
            "{temperatureC}°C",
            10,
            false,
            false,
            false,
        );

        let mut file_path_ = String::new();
        let input_filename = config
            .get("input-filename")
            .and_then(|v| v.as_str())
            .unwrap_or("");

        // `hwmon-by-name` + `input-filename`.
        if let (Some(name), true) = (
            config.get("hwmon-by-name").and_then(|v| v.as_str()),
            !input_filename.is_empty(),
        ) {
            if let Ok(entries) = std::fs::read_dir("/sys/class/hwmon") {
                for entry in entries.flatten() {
                    if file_path_.is_empty() {
                        let name_filepath = entry.path().join("name");
                        let input_filepath = entry.path().join(input_filename);
                        if name_filepath.exists() && input_filepath.exists() {
                            if let Ok(contents) = std::fs::read_to_string(&name_filepath) {
                                for line in contents.lines() {
                                    if line.contains(name) {
                                        file_path_ = input_filepath.display().to_string();
                                        break;
                                    }
                                }
                            }
                        }
                    }
                }
            }
            if file_path_.is_empty() {
                log::error!("Could not find hwmon by name {name}");
            }
        }

        // `hwmon-name` conflicts with `hwmon-path` / `hwmon-path-abs`.
        if config.get("hwmon-name").and_then(|v| v.as_str()).is_some()
            && (config
                .get("hwmon-path")
                .map(|v| !v.is_null())
                .unwrap_or(false)
                || config
                    .get("hwmon-path-abs")
                    .map(|v| !v.is_null())
                    .unwrap_or(false))
        {
            log::error!("hwmon-name cannot be used together with hwmon-path or hwmon-path-abs");
        }

        if file_path_.is_empty() {
            traverse_as_array(config.get("hwmon-path"), |path| {
                if std::path::Path::new(path).exists() {
                    file_path_.push_str(path);
                    true
                } else {
                    false
                }
            });
        }

        if file_path_.is_empty() && !input_filename.is_empty() {
            traverse_as_array(config.get("hwmon-path-abs"), |path| {
                let path_obj = std::path::Path::new(path);
                if !path_obj.is_dir() {
                    return false;
                }
                if let Ok(entries) = std::fs::read_dir(path_obj) {
                    for hwmon in entries.flatten() {
                        if !hwmon.file_name().to_string_lossy().starts_with("hwmon") {
                            continue;
                        }
                        let candidate = hwmon.path().join(input_filename);
                        file_path_ = candidate.display().to_string();
                        return true;
                    }
                }
                false
            });
        }

        if file_path_.is_empty() {
            if let Some(hwmon_name) = config.get("hwmon-name").and_then(|v| v.as_str()) {
                if !config
                    .get("input-filename")
                    .map(|v| v.is_string())
                    .unwrap_or(false)
                {
                    log::error!("hwmon-name requires input-filename to be set");
                } else if let Some(hwmon) = find_hwmon_by_name(hwmon_name) {
                    file_path_ = hwmon.join(input_filename).display().to_string();
                } else {
                    log::error!("hwmon-name '{hwmon_name}' not found");
                }
            }
        }

        if file_path_.is_empty() {
            let zone = config
                .get("thermal-zone")
                .and_then(|v| v.as_i64())
                .unwrap_or(0);
            file_path_ = format!("/sys/class/thermal/thermal_zone{zone}/temp");
        }

        // Check `file_path_` can be used to retrieve the temperature.
        if std::fs::File::open(&file_path_).is_err() {
            log::error!("Can't open {file_path_}");
        }

        let thread_ = start_periodic(&label_base);
        Self {
            label_base,
            file_path_,
            thread_,
        }
    }

    fn get_temperature(&self) -> f32 {
        // Linux: integer milli-degree C in `file_path_`.
        let Ok(contents) = std::fs::read_to_string(&self.file_path_) else {
            return 0.0;
        };
        let line = contents.lines().next().unwrap_or("0").trim();
        let digits: String = line
            .chars()
            .take_while(|c| c.is_ascii_digit() || *c == '-' || *c == '+')
            .collect();
        digits.parse::<i64>().unwrap_or(0) as f32 / 1000.0
    }

    fn is_warning(&self, temperature_c: u16) -> bool {
        self.label_base
            .base
            .config
            .get("warning-threshold")
            .and_then(|v| v.as_i64())
            .map(|t| i64::from(temperature_c) >= t)
            .unwrap_or(false)
    }

    fn is_critical(&self, temperature_c: u16) -> bool {
        self.label_base
            .base
            .config
            .get("critical-threshold")
            .and_then(|v| v.as_i64())
            .map(|t| i64::from(temperature_c) >= t)
            .unwrap_or(false)
    }

    pub fn update_inner(&mut self) {
        let temperature = self.get_temperature();
        let temperature_c = temperature.round() as u16;
        let temperature_f = (temperature * 1.8 + 32.0).round() as u16;
        let temperature_k = (temperature + 273.15).round() as u16;
        let critical = self.is_critical(temperature_c);
        let warning = self.is_warning(temperature_c);

        let label_widget = self.label_base.label.widget().clone();
        let mut format = self.label_base.format.clone();
        if critical {
            format = self
                .label_base
                .base
                .config
                .get("format-critical")
                .and_then(|v| v.as_str())
                .unwrap_or(&format)
                .to_string();
            label_widget.add_css_class("critical");
            label_widget.remove_css_class("warning");
        } else {
            label_widget.remove_css_class("critical");
            if warning {
                format = self
                    .label_base
                    .base
                    .config
                    .get("format-warning")
                    .and_then(|v| v.as_str())
                    .unwrap_or(&format)
                    .to_string();
                label_widget.add_css_class("warning");
            } else {
                label_widget.remove_css_class("warning");
            }
        }

        if format.is_empty() {
            self.label_base.base.event_box.set_visible(false);
            return;
        }
        self.label_base.base.event_box.set_visible(true);

        let max_temp = self
            .label_base
            .base
            .config
            .get("critical-threshold")
            .and_then(|v| v.as_i64())
            .unwrap_or(0) as u16;
        let mut args = ArgStore::new();
        args.add("temperatureC", temperature_c);
        args.add("temperatureF", temperature_f);
        args.add("temperatureK", temperature_k);
        args.add(
            "icon",
            self.label_base
                .get_icon_with_alt(temperature_c, "", max_temp),
        );

        let rendered = format_args(&format, &args);
        self.label_base.set_label_markup(&rendered);
        if self.label_base.base.tooltip_enabled() {
            let tooltip_format = self
                .label_base
                .base
                .resolve_tooltip_format("{temperatureC}°C", "");
            let rendered_tooltip = format_args(&tooltip_format, &args);
            self.label_base.set_tooltip_markup(&rendered_tooltip);
        }
        self.label_base.base.update();
    }
}

impl IModule for Temperature {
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
    fn suspend(&mut self) {
        self.thread_.pause();
    }
    fn resume(&mut self) {
        self.thread_.resume();
    }
}

// `SleeperThread::pause/resume`. Wire in `start_periodic`-attached handle.
#[allow(
    dead_code,
    reason = "filled once periodic sleeper exposes pause handle"
)]
fn _pause_placeholder(_: &mut SleeperThread) {}
