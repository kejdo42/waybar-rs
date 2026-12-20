// disk.cpp — statvfs usage per path.

use std::ffi::CString;

use crate::a_label::ALabel;
use crate::a_module::{AModuleBase, IModule, ModuleEvent};
use crate::modules::start_periodic;
use crate::util::format::{format as format_args, ArgStore, PowFormat};
use crate::util::sleeper_thread::SleeperThread;

pub struct Disk {
    pub label_base: ALabel,
    thread_: SleeperThread,
    header_: String,
    paths_: Vec<String>,
    separator_: String,
    unit_: String,
}

fn calc_specific_divisor(divisor: &str) -> f32 {
    match divisor {
        "kB" => 1000.0,
        "kiB" => 1024.0,
        "MB" => 1_000_000.0,
        "MiB" => 1024.0 * 1024.0,
        "GB" => 1_000_000_000.0,
        "GiB" => 1024.0 * 1024.0 * 1024.0,
        "TB" => 1_000_000_000_000.0,
        "TiB" => 1024.0 * 1024.0 * 1024.0 * 1024.0,
        _ => 1.0,
    }
}

impl Disk {
    /// Stop the periodic worker.
    pub fn stop_thread(&mut self) {
        self.thread_.stop();
    }

    pub fn new(id: &str, config: &serde_json::Value) -> Self {
        let label_base = ALabel::new(config, "disk", id, "{}%", 30, false, false, false);

        let mut header_ = String::new();
        if let Some(header) = config.get("header").and_then(|v| v.as_str()) {
            header_ = header.to_string();
        }

        let mut paths_ = Vec::new();
        let has_paths_array = config.get("paths").map(|v| v.is_array()).unwrap_or(false);
        let has_path_string = config.get("path").map(|v| v.is_string()).unwrap_or(false);

        if has_path_string && !has_paths_array {
            log::warn!("Disk: path is deprecated use paths instead!");
            if let Some(path) = config.get("path").and_then(|v| v.as_str()) {
                paths_.push(path.to_string());
            }
        }
        if let Some(paths) = config.get("paths").and_then(|v| v.as_array()) {
            for path in paths {
                if let Some(p) = path.as_str() {
                    paths_.push(p.to_string());
                }
            }
        }
        if !has_path_string && !has_paths_array {
            paths_.push("/".to_string());
        }

        let separator_ = config
            .get("separator")
            .and_then(|v| v.as_str())
            .unwrap_or(" ")
            .to_string();

        let unit_ = config
            .get("unit")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();

        let thread_ = start_periodic(&label_base);
        Self {
            label_base,
            thread_,
            header_,
            paths_,
            separator_,
            unit_,
        }
    }

    pub fn calc_specific_divisor(divisor: &str) -> f32 {
        calc_specific_divisor(divisor)
    }

    pub fn update_inner(&mut self) {
        let mut tooltip_label = String::new();
        let mut label = self.header_.clone();
        let mut had_valid_disk = false;

        for (i, path) in self.paths_.iter().enumerate() {
            // SAFETY: `statvfs` is a plain-old-data C struct.
            let mut stats: libc::statvfs = unsafe { std::mem::zeroed() };
            let c_path = match CString::new(path.as_str()) {
                Ok(c) => c,
                Err(_) => continue,
            };
            // SAFETY: `c_path` is NUL-terminated; `stats` points at valid
            // memory; `statvfs` is a libc call.
            let err = unsafe { libc::statvfs(c_path.as_ptr(), &mut stats) };

            if err != 0 || stats.f_blocks == 0 {
                log::warn!("Disk: statvfs failed for path '{path}' (errno={err})");
                continue;
            }

            let f_bavail = u128::from(stats.f_bavail);
            let f_blocks = u128::from(stats.f_blocks);
            let f_bfree = u128::from(stats.f_bfree);
            let f_frsize = u128::from(stats.f_frsize);

            let specific_free = (f_bavail * f_frsize) as f32 / calc_specific_divisor(&self.unit_);
            let specific_used =
                ((f_blocks - f_bfree) * f_frsize) as f32 / calc_specific_divisor(&self.unit_);
            let specific_total = (f_blocks * f_frsize) as f32 / calc_specific_divisor(&self.unit_);

            let free = PowFormat::new((f_bavail * f_frsize) as i64, "B").binary(true);
            let used = PowFormat::new(((f_blocks - f_bfree) * f_frsize) as i64, "B").binary(true);
            let total = PowFormat::new((f_blocks * f_frsize) as i64, "B").binary(true);
            let percentage_used = (f_blocks - f_bfree) * 100 / f_blocks;
            let percentage_free = f_bavail * 100 / f_blocks;

            let mut disk_format = self.label_base.format.clone();
            let state = self
                .label_base
                .get_state(percentage_used.min(255) as u8, false);
            if !state.is_empty() {
                let key = format!("format-{state}");
                if let Some(s) = self
                    .label_base
                    .base
                    .config
                    .get(&key)
                    .and_then(|v| v.as_str())
                {
                    disk_format = s.to_string();
                }
            }

            if !disk_format.is_empty() {
                let mut args = ArgStore::new();
                args.push(percentage_free as i64); // `{}` first
                args.add("free", free.clone());
                args.add("percentage_free", percentage_free as i64);
                args.add("used", used.clone());
                args.add("percentage_used", percentage_used as i64);
                args.add("total", total.clone());
                args.add("path", path.clone());
                args.add("specific_free", specific_free);
                args.add("specific_used", specific_used);
                args.add("specific_total", specific_total);

                match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    format_args(&disk_format, &args)
                })) {
                    Ok(rendered) => {
                        if had_valid_disk {
                            label.push_str(&self.separator_);
                        }
                        label.push_str(&rendered);
                        had_valid_disk = true;
                    }
                    Err(_) => log::warn!("Disk: format error ({path})"),
                }
            }

            let mut tooltip_format =
                "{used} used out of {total} on {path} ({percentage_used}%)".to_string();
            if let Some(s) = self
                .label_base
                .base
                .config
                .get("tooltip-format")
                .and_then(|v| v.as_str())
            {
                tooltip_format = s.to_string();
            }

            if !tooltip_format.is_empty() {
                let mut args = ArgStore::new();
                args.push(percentage_free as i64);
                args.add("free", free);
                args.add("percentage_free", percentage_free as i64);
                args.add("used", used);
                args.add("percentage_used", percentage_used as i64);
                args.add("total", total);
                args.add("path", path.clone());
                args.add("specific_free", specific_free);
                args.add("specific_used", specific_used);
                args.add("specific_total", specific_total);

                match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    format_args(&tooltip_format, &args)
                })) {
                    Ok(rendered) => {
                        if had_valid_disk && i > 0 {
                            tooltip_label.push('\n');
                        }
                        tooltip_label.push_str(&rendered);
                        had_valid_disk = true;
                    }
                    Err(_) => log::warn!("Disk tooltip: format error ({path})"),
                }
            }
        }

        {
            if had_valid_disk {
                self.label_base.base.event_box.set_visible(true);
            } else {
                self.label_base.base.event_box.set_visible(false);
            }
        }

        self.label_base.set_label_markup(&label);
        if self.label_base.base.tooltip_enabled() && !tooltip_label.is_empty() {
            self.label_base.set_tooltip_markup(&tooltip_label);
        }
        self.label_base.base.update();
    }
}

impl IModule for Disk {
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
