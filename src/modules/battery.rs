// battery.cpp / battery.hpp — Linux `/sys/class/power_supply` battery.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

use crate::a_label::ALabel;
use crate::a_module::{AModuleBase, IModule, ModuleEvent};
use crate::util::command;
use crate::util::format::{format as format_args, ArgStore};
use crate::util::sleeper_thread::SleeperThread;

const DATA_DIR: &str = "/sys/class/power_supply/";

#[derive(Clone, Debug)]
struct BatteryInfo {
    capacity: u8,
    time_remaining: f32,
    status: String,
    power: f32,
    cycles: u16,
    health: f32,
}

impl Default for BatteryInfo {
    fn default() -> Self {
        Self {
            capacity: 0,
            time_remaining: 0.0,
            status: "Unknown".to_string(),
            power: 0.0,
            cycles: 0,
            health: 0.0,
        }
    }
}

pub struct Battery {
    pub label_base: ALabel,
    preferred_bat_: Option<String>,
    preferred_adapter_: Option<String>,
    bat_compatibility_: bool,
    adapter_: PathBuf,
    old_status_: String,
    last_event_: String,
    warn_first_time_: bool,
    weighted_average_: bool,
    smooth_power_enable_: bool,
    time_constant_s_: f64,
    smooth_power_: f64,
    last_t_: Instant,
    old_status_raw_: String,
    bar_window: crate::ui::Window,
    _thread_: SleeperThread,
}

impl Battery {
    pub fn new(id: &str, config: &serde_json::Value, bar_window: crate::ui::Window) -> Self {
        let label_base = ALabel::new(
            config,
            "battery",
            id,
            "{capacity}%",
            60,
            false,
            false,
            false,
        );
        let preferred_bat_ = config
            .get("bat")
            .and_then(|v| v.as_str())
            .map(str::to_string);
        let preferred_adapter_ = config
            .get("adapter")
            .and_then(|v| v.as_str())
            .map(str::to_string);
        let bat_compatibility_ = config
            .get("bat-compatibility")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);

        let mut smooth_power_enable_ = false;
        let mut time_constant_s_ = 260.0;
        if let Some(enabled) = config.get("smooth-power").and_then(|v| v.as_bool()) {
            smooth_power_enable_ = enabled;
            if enabled {
                if let Some(value) = config
                    .get("smooth-power-time-constant")
                    .and_then(|v| v.as_f64())
                {
                    time_constant_s_ = value.max(1.0);
                }
            }
        }
        let weighted_average_ = config
            .get("weighted-average")
            .and_then(|v| v.as_bool())
            .unwrap_or(true);

        let mut thread_ = SleeperThread::new();
        let dp = label_base.base.dp.clone();
        let interval = label_base.interval.max(std::time::Duration::from_millis(1));
        let handle = thread_.handle();
        let mut thread = std::mem::take(&mut thread_);
        thread.set(move || {
            dp.emit();
            handle.sleep_for(interval);
        });
        let thread_ = thread;

        log::debug!("battery: worker interval is {:?}", label_base.interval);

        Self {
            label_base,
            preferred_bat_,
            preferred_adapter_,
            bat_compatibility_,
            adapter_: PathBuf::new(),
            old_status_: String::new(),
            last_event_: String::new(),
            warn_first_time_: true,
            weighted_average_,
            smooth_power_enable_,
            time_constant_s_,
            smooth_power_: 0.0,
            last_t_: Instant::now(),
            old_status_raw_: String::new(),
            bar_window,
            _thread_: thread_,
        }
    }

    fn read_string(path: &Path) -> Option<String> {
        fs::read_to_string(path).ok().and_then(|mut s| {
            let line = s.lines().next().unwrap_or("").trim().to_string();
            if line.is_empty() && s.trim().is_empty() {
                s.clear();
                None
            } else {
                Some(line)
            }
        })
    }

    fn read_u64(path: &Path) -> Option<u64> {
        Self::read_string(path)?.trim().parse::<u64>().ok()
    }

    fn read_i64(path: &Path) -> Option<i64> {
        Self::read_string(path)?.trim().parse::<i64>().ok()
    }

    fn read_u32(path: &Path) -> Option<u32> {
        Self::read_string(path)?.trim().parse::<u32>().ok()
    }

    fn read_abs_i32(path: &Path, alternate: Option<&Path>) -> Option<i32> {
        let mut value = Self::read_i64(path);
        if value.is_none() {
            if let Some(alternate) = alternate {
                value = Self::read_i64(alternate);
            }
        }
        value.map(|v| v.saturating_abs().min(i64::from(i32::MAX)) as i32)
    }

    fn read_bool(path: &Path) -> bool {
        match Self::read_string(path).as_deref() {
            Some("1") | Some("true") | Some("TRUE") | Some("True") | Some("yes") => true,
            _ => false,
        }
    }

    fn rounded_capacity(numerator: u64, denominator: u64, scale: u64) -> Option<u32> {
        if denominator == 0 {
            return None;
        }
        let numerator = numerator as f64;
        let denominator = denominator as f64;
        Some((numerator * f64::from(scale as u32) / denominator).round() as u32)
    }

    fn status_gt(a: &str, b: &str) -> bool {
        if a == b {
            false
        } else if a == "Unknown" {
            true
        } else if a == "Full" && b != "Unknown" {
            true
        } else if a == "Not charging" && b != "Unknown" && b != "Full" {
            true
        } else {
            a == "Discharging" && b != "Unknown" && b != "Full" && b != "Not charging"
        }
    }

    fn discover(&self) -> (Vec<PathBuf>, PathBuf) {
        let mut batteries = Vec::new();
        let mut adapter = PathBuf::new();
        let bat_defined = self.preferred_bat_.is_some();
        let root = Path::new(DATA_DIR);
        let Ok(entries) = fs::read_dir(root) else {
            return (batteries, adapter);
        };

        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let dir_name = entry.file_name().to_string_lossy().to_string();

            let bat_name_match = match &self.preferred_bat_ {
                Some(name) => &dir_name == name,
                None => true,
            };
            if bat_name_match
                && (path.join("capacity").exists() || path.join("charge_now").exists())
                && path.join("uevent").exists()
                && (path.join("status").exists() || self.bat_compatibility_)
            {
                let kind = Self::read_string(&path.join("type")).unwrap_or_default();
                if kind == "Battery" {
                    let mut include = true;
                    if !bat_defined {
                        let scope = Self::read_string(&path.join("scope")).unwrap_or_default();
                        if scope.eq_ignore_ascii_case("device") {
                            include = false;
                        }
                    }
                    if include {
                        batteries.push(path.clone());
                    }
                }
            }

            let adap_name_match = match &self.preferred_adapter_ {
                Some(name) => &dir_name == name,
                None => true,
            };
            if adap_name_match && (path.join("online").exists() || path.join("status").exists()) {
                adapter = path.clone();
            }
        }

        if batteries.is_empty() && self.warn_first_time_ {
            if let Some(name) = &self.preferred_bat_ {
                log::warn!("No battery named {name}");
            } else {
                log::warn!("No batteries.");
            }
        }
        (batteries, adapter)
    }

    fn get_infos(&mut self) -> BatteryInfo {
        let (batteries, discovered_adapter) = self.discover();
        if !discovered_adapter.as_os_str().is_empty() {
            self.adapter_ = discovered_adapter;
        }
        if batteries.is_empty() {
            return BatteryInfo::default();
        }

        let mut total_power = 0u32;
        let mut total_power_exists = false;
        let mut total_energy = 0u32;
        let mut total_energy_exists = false;
        let mut total_energy_full = 0u32;
        let mut total_energy_full_exists = false;
        let mut total_energy_full_design = 0u32;
        let mut total_energy_full_design_exists = false;
        let mut total_capacity = 0u32;
        let mut total_capacity_exists = false;
        let mut time_to_empty_now = 0u32;
        let mut time_to_empty_now_exists = false;
        let mut time_to_full_now = 0u32;
        let mut time_to_full_now_exists = false;
        let mut largest_design_capacity = 0u32;
        let mut main_bat_cycle_count = 0u16;
        let mut main_bat_health_percent = 0.0f32;
        let mut status = "Unknown".to_string();

        for bat in &batteries {
            let _status = Self::read_string(&bat.join("status")).unwrap_or_else(|| {
                Self::read_string(&self.adapter_.join("status")).unwrap_or_default()
            });

            let current_now =
                Self::read_abs_i32(&bat.join("current_now"), Some(&bat.join("current_avg")))
                    .unwrap_or(0);
            let current_now_exists =
                bat.join("current_now").exists() || bat.join("current_avg").exists();
            if let Some(value) = Self::read_u32(&bat.join("time_to_empty_now")) {
                time_to_empty_now = value;
                time_to_empty_now_exists = true;
            }
            if let Some(value) = Self::read_u32(&bat.join("time_to_full_now")) {
                time_to_full_now = value;
                time_to_full_now_exists = true;
            }

            let mut voltage_now = Self::read_u32(&bat.join("voltage_now"))
                .or_else(|| Self::read_u32(&bat.join("voltage_avg")))
                .unwrap_or(0);
            let mut voltage_now_exists =
                bat.join("voltage_now").exists() || bat.join("voltage_avg").exists();
            let voltage_read_ok = voltage_now != 0 || voltage_now_exists;
            let _ = voltage_read_ok;

            let mut charge_full = Self::read_u32(&bat.join("charge_full")).unwrap_or(0);
            let mut charge_full_exists = bat.join("charge_full").exists();
            let charge_full_design = Self::read_u32(&bat.join("charge_full_design")).unwrap_or(0);
            let charge_full_design_exists = bat.join("charge_full_design").exists();
            let mut charge_now = Self::read_u32(&bat.join("charge_now")).unwrap_or(0);
            let mut charge_now_exists = bat.join("charge_now").exists();
            let power_now_read = Self::read_abs_i32(&bat.join("power_now"), None).unwrap_or(0);
            let mut power_now = power_now_read as u32;
            let mut power_now_exists = bat.join("power_now").exists();
            let energy_now = Self::read_u32(&bat.join("energy_now")).unwrap_or(0);
            let mut energy_now_exists = bat.join("energy_now").exists();
            let energy_full = Self::read_u32(&bat.join("energy_full")).unwrap_or(0);
            let mut energy_full_exists = bat.join("energy_full").exists();
            let mut energy_full_design =
                Self::read_u32(&bat.join("energy_full_design")).unwrap_or(0);
            let mut energy_full_design_exists = bat.join("energy_full_design").exists();
            let cycle_count = Self::read_u64(&bat.join("cycle_count"))
                .unwrap_or(0)
                .min(u64::from(u16::MAX)) as u16;

            if charge_full_design >= largest_design_capacity {
                largest_design_capacity = charge_full_design;
                if cycle_count > main_bat_cycle_count {
                    main_bat_cycle_count = cycle_count;
                }
                if charge_full_exists && charge_full_design_exists && charge_full_design != 0 {
                    let health = (charge_full as f32 / charge_full_design as f32) * 100.0;
                    if main_bat_health_percent == 0.0 || health < main_bat_health_percent {
                        main_bat_health_percent = health;
                    }
                } else if energy_full_exists && energy_full_design_exists && energy_full_design != 0
                {
                    let health = (energy_full as f32 / energy_full_design as f32) * 100.0;
                    if main_bat_health_percent == 0.0 || health < main_bat_health_percent {
                        main_bat_health_percent = health;
                    }
                }
            }

            let mut capacity = 0u32;
            let mut capacity_exists = false;
            if charge_now_exists && charge_full_exists && charge_full != 0 {
                capacity =
                    Self::rounded_capacity(u64::from(charge_now), u64::from(charge_full), 100)
                        .unwrap_or(0);
                capacity_exists = true;
            } else if energy_now_exists && energy_full_exists && energy_full != 0 {
                capacity =
                    Self::rounded_capacity(u64::from(energy_now), u64::from(energy_full), 100)
                        .unwrap_or(0);
                capacity_exists = true;
            } else if let Some(value) = Self::read_u32(&bat.join("capacity")) {
                capacity = value;
                capacity_exists = true;
            }

            if !voltage_now_exists {
                if power_now_exists && current_now_exists && current_now != 0 {
                    voltage_now_exists = true;
                    voltage_now = 1_000_000u32.saturating_mul(power_now)
                        / u32::try_from(current_now.saturating_abs()).unwrap_or(1);
                } else if energy_full_design_exists
                    && charge_full_design_exists
                    && charge_full_design != 0
                {
                    voltage_now_exists = true;
                    voltage_now =
                        1_000_000u32.saturating_mul(energy_full_design) / charge_full_design;
                } else if energy_now_exists {
                    if charge_now_exists && charge_now != 0 {
                        voltage_now_exists = true;
                        voltage_now = 1_000_000u32.saturating_mul(energy_now) / charge_now;
                    } else if capacity_exists && charge_full_exists {
                        charge_now_exists = true;
                        charge_now = charge_full.saturating_mul(capacity) / 100;
                        if charge_full != 0 && capacity != 0 {
                            voltage_now_exists = true;
                            voltage_now =
                                1_000_000u32.saturating_mul(energy_now) / charge_full / capacity
                                    * 100;
                        }
                    }
                } else if energy_full_exists {
                    if charge_full_exists && charge_full != 0 {
                        voltage_now_exists = true;
                        voltage_now = 1_000_000u32.saturating_mul(energy_full) / charge_full;
                    } else if charge_now_exists && capacity_exists {
                        if capacity != 0 {
                            charge_full_exists = true;
                            charge_full = 100u32.saturating_mul(charge_now) / capacity;
                        }
                        if charge_now != 0 {
                            voltage_now_exists = true;
                            voltage_now =
                                10_000u32.saturating_mul(energy_full) * capacity / charge_now;
                        }
                    }
                }
            }

            let mut energy_now_value = energy_now;
            let mut energy_full_value = energy_full;
            if !capacity_exists {
                if charge_now_exists && energy_full_exists && voltage_now_exists {
                    if !charge_full_exists && voltage_now != 0 {
                        charge_full_exists = true;
                        charge_full = 1_000_000u32.saturating_mul(energy_full) / voltage_now;
                    }
                    if energy_full != 0 {
                        capacity_exists = true;
                        capacity = charge_now.saturating_mul(voltage_now) / 10_000 / energy_full;
                    }
                } else if charge_full_exists && energy_now_exists && voltage_now_exists {
                    if !charge_now_exists && voltage_now != 0 {
                        charge_now_exists = true;
                        charge_now = 1_000_000u32.saturating_mul(energy_now) / voltage_now;
                    }
                    if voltage_now != 0 && charge_full != 0 {
                        capacity_exists = true;
                        capacity = 100 * 1_000_000u32.saturating_mul(energy_now)
                            / voltage_now
                            / charge_full;
                    }
                }
            }

            if !energy_now_exists && voltage_now_exists {
                if charge_now_exists {
                    energy_now_exists = true;
                    let value = charge_now.saturating_mul(voltage_now) / 1_000_000;
                    energy_now_value = value;
                } else if capacity_exists && charge_full_exists {
                    charge_now_exists = true;
                    let cn = capacity.saturating_mul(charge_full) / 100;
                    energy_now_value = voltage_now
                        .saturating_mul(capacity)
                        .saturating_mul(charge_full)
                        / 1_000_000
                        / 100;
                    let _ = cn;
                    energy_now_exists = true;
                } else if capacity_exists && energy_full != 0 {
                    if voltage_now != 0 {
                        charge_full_exists = true;
                        charge_full = 1_000_000u32.saturating_mul(energy_full) / voltage_now;
                        charge_now_exists = true;
                        charge_now = capacity * 10_000u32.saturating_mul(energy_full) / voltage_now;
                    }
                    energy_now_exists = true;
                    let value = capacity.saturating_mul(energy_full) / 100;
                    energy_now_value = value;
                }
            }

            if !energy_full_exists && voltage_now_exists {
                if charge_full_exists {
                    energy_full_exists = true;
                    let value = charge_full.saturating_mul(voltage_now) / 1_000_000;
                    energy_full_value = value;
                } else if charge_now_exists && capacity_exists && capacity != 0 {
                    charge_full_exists = true;
                    charge_full = 100u32.saturating_mul(charge_now) / capacity;
                    energy_full_exists = true;
                    let value = charge_now.saturating_mul(voltage_now) / capacity / 10_000;
                    energy_full_value = value;
                } else if capacity_exists && energy_now != 0 {
                    if voltage_now != 0 {
                        charge_now_exists = true;
                        charge_now = 1_000_000u32.saturating_mul(energy_now) / voltage_now;
                    }
                    if capacity != 0 {
                        energy_full_exists = true;
                        let value = 100u32.saturating_mul(energy_now) / capacity;
                        energy_full_value = value;
                        if voltage_now != 0 {
                            charge_full_exists = true;
                            charge_full = 100 * 1_000_000u32.saturating_mul(energy_now)
                                / voltage_now
                                / capacity;
                        }
                    }
                }
            }

            if !power_now_exists && voltage_now_exists && current_now_exists && current_now != 0 {
                power_now_exists = true;
                power_now = voltage_now.saturating_mul(current_now.unsigned_abs()) / 1_000_000;
            }
            if !energy_full_design_exists && voltage_now_exists && charge_full_design_exists {
                energy_full_design_exists = true;
                energy_full_design = voltage_now.saturating_mul(charge_full_design) / 1_000_000;
            }

            if Self::status_gt(&status, &_status) {
                status = _status.clone();
            }
            if power_now_exists {
                total_power_exists = true;
                total_power = total_power.saturating_add(power_now);
            }
            if energy_now_exists {
                total_energy_exists = true;
                total_energy = total_energy.saturating_add(if energy_now_value == 0 {
                    energy_now
                } else {
                    energy_now_value
                });
            }
            if energy_full_exists {
                total_energy_full_exists = true;
                total_energy_full = total_energy_full.saturating_add(if energy_full_value == 0 {
                    energy_full
                } else {
                    energy_full_value
                });
            }
            if energy_full_design_exists {
                total_energy_full_design_exists = true;
                total_energy_full_design =
                    total_energy_full_design.saturating_add(energy_full_design);
            }
            if capacity_exists {
                total_capacity_exists = true;
                total_capacity = total_capacity.saturating_add(capacity);
            }
        }

        if !self.adapter_.as_os_str().is_empty()
            && (status == "Discharging" || status == "Not charging")
        {
            let online = Self::read_bool(&self.adapter_.join("online"));
            let current_status =
                Self::read_string(&self.adapter_.join("status")).unwrap_or_default();
            if online && current_status != "Discharging" {
                status = "Plugged".to_string();
            }
        }

        if total_energy_exists && total_power_exists && total_power != 0 {
            let total_power_f64 = f64::from(total_power);
            if !self.smooth_power_enable_ {
                self.smooth_power_ = total_power_f64;
            } else if status != self.old_status_raw_ {
                self.smooth_power_ = total_power_f64;
                self.last_t_ = Instant::now();
            } else {
                let dt_s = self.last_t_.elapsed().as_secs_f64();
                self.smooth_power_ += (1.0 - (-dt_s / self.time_constant_s_).exp())
                    * (total_power_f64 - self.smooth_power_);
                self.last_t_ = Instant::now();
            }
            self.old_status_raw_ = status.clone();
        }

        let mut time_remaining = 0.0f32;
        if status == "Discharging" && time_to_empty_now_exists {
            if time_to_empty_now != 0 {
                time_remaining = time_to_empty_now as f32 / 3600.0;
            }
        } else if status == "Discharging" && total_power_exists && total_energy_exists {
            if total_power != 0 && self.smooth_power_ != 0.0 {
                time_remaining = total_energy as f32 / self.smooth_power_ as f32;
            }
        } else if status == "Charging" && time_to_full_now_exists {
            if time_to_full_now != 0 {
                time_remaining = -(time_to_full_now as f32) / 3600.0;
            }
            if time_remaining > 0.0 {
                time_remaining = 0.0;
            }
        } else if status == "Charging"
            && total_energy_exists
            && total_energy_full_exists
            && total_power_exists
        {
            if total_power != 0 {
                time_remaining =
                    -((total_energy_full.wrapping_sub(total_energy)) as f32) / total_power as f32;
            }
            if time_remaining > 0.0 {
                time_remaining = 0.0;
            }
        }

        let mut calculated_capacity = 0.0f32;
        if total_capacity_exists {
            if total_capacity > 0 {
                let count = batteries.len().max(1) as f32;
                calculated_capacity = total_capacity as f32 / count;
            } else if total_energy_full_exists && total_energy_exists && total_energy_full > 0 {
                calculated_capacity = total_energy as f32 * 100.0 / total_energy_full as f32;
            }
        }
        if self.weighted_average_
            && total_energy_exists
            && total_energy_full_exists
            && total_energy_full > 0
        {
            calculated_capacity = total_energy as f32 * 100.0 / total_energy_full as f32;
        }
        if self
            .label_base
            .base
            .config
            .get("design-capacity")
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
            && total_energy_exists
            && total_energy_full_design_exists
            && total_energy_full_design > 0
        {
            calculated_capacity = total_energy as f32 * 100.0 / total_energy_full_design as f32;
        }
        if let Some(full_at) = self
            .label_base
            .base
            .config
            .get("full-at")
            .and_then(|v| v.as_u64())
        {
            if full_at < 100 {
                calculated_capacity = 100.0 * calculated_capacity / full_at as f32;
            }
        }
        if calculated_capacity > 100.0 {
            calculated_capacity = 100.0;
        }

        let cap = calculated_capacity.round().clamp(0.0, 100.0) as u8;
        let mut status_out = status;
        if cap == 100 && status_out == "Charging" {
            status_out = "Full".to_string();
        }

        BatteryInfo {
            capacity: cap,
            time_remaining,
            status: status_out,
            power: total_power as f32 / 1_000_000.0,
            cycles: main_bat_cycle_count,
            health: main_bat_health_percent,
        }
    }

    fn format_time_remaining(&self, hours_remaining: f32) -> String {
        let hours_remaining = hours_remaining.abs();
        let full_hours = hours_remaining as u16;
        let minutes = (60.0 * (hours_remaining - f32::from(full_hours))) as u16;
        if full_hours == 0 && minutes == 0 {
            return String::new();
        }
        let mut format = "{H} h {M} min".to_string();
        if let Some(custom) = self
            .label_base
            .base
            .config
            .get("format-time")
            .and_then(|v| v.as_str())
        {
            format = custom.to_string();
        }
        let mut args = ArgStore::new();
        args.add("H", i32::from(full_hours));
        args.add("M", i32::from(minutes));
        args.add("m", format!("{minutes:02}"));
        format_args(&format, &args)
    }

    fn format_eta(&self, hours_remaining: f32) -> String {
        let hours_remaining = hours_remaining.abs();
        if 60.0 * hours_remaining < 1.0 {
            return String::new();
        }
        let format = self
            .label_base
            .base
            .config
            .get("format-eta")
            .and_then(|v| v.as_str())
            .unwrap_or("{:%H:%M}");
        let eta = chrono::Local::now()
            + chrono::Duration::milliseconds((hours_remaining * 3_600_000.0) as i64);

        // Convert fmt-style `{:%X}` placeholders to chrono `%X` placeholders.
        let mut chrono_format = String::new();
        let mut chars = format.chars().peekable();
        let mut saw_chrono = false;
        while let Some(c) = chars.next() {
            if c == '{' && chars.peek() == Some(&':') {
                let _ = chars.next();
                let mut inside = String::new();
                for c in chars.by_ref() {
                    if c == '}' {
                        break;
                    }
                    inside.push(c);
                }
                if let Some(chrono_part) = inside.strip_prefix('%') {
                    chrono_format.push('%');
                    chrono_format.push_str(chrono_part);
                    saw_chrono = true;
                } else if inside == ":" {
                    chrono_format.push_str("%H:%M");
                    saw_chrono = true;
                } else {
                    chrono_format.push('{');
                    chrono_format.push(':');
                    chrono_format.push_str(&inside);
                    chrono_format.push('}');
                }
            } else if c == '{' && chars.peek() == Some(&'}') {
                let _ = chars.next();
                chrono_format.push_str("%H:%M");
                saw_chrono = true;
            } else {
                chrono_format.push(c);
            }
        }
        if saw_chrono {
            eta.format(&chrono_format).to_string()
        } else {
            format.to_string()
        }
    }

    fn process_events(&mut self, state: &str, status: &str, capacity: u8) {
        let events = self
            .label_base
            .base
            .config
            .get("events")
            .cloned()
            .unwrap_or(serde_json::Value::Null);
        let serde_json::Value::Object(events) = events else {
            return;
        };
        if events.is_empty() {
            return;
        }

        let run_event = |key: &str| {
            if let Some(command_text) = events.get(key).and_then(|v| v.as_str()) {
                if !command_text.is_empty() {
                    let _ = command::exec(command_text, "");
                }
            }
        };

        let status_name = if status == "discharging" {
            "on-discharging"
        } else {
            "on-charging"
        };
        let event_name = format!(
            "{status_name}-{}",
            if state.is_empty() {
                capacity.to_string()
            } else {
                state.to_string()
            }
        );
        if self.last_event_ != event_name {
            log::debug!("battery: triggering event {event_name}");
            run_event(&event_name);
            let changed_prefix = self
                .last_event_
                .as_bytes()
                .get(3)
                .copied()
                .zip(event_name.as_bytes().get(3).copied())
                .map(|(a, b)| a != b)
                .unwrap_or(false);
            if !self.last_event_.is_empty() && changed_prefix {
                run_event(status_name);
            }
            self.last_event_ = event_name;
        }
    }

    fn set_bar_class(&mut self, state: &str) {
        let prefix = "battery-";
        let classes = self.bar_window.css_classes();
        let old_class = classes
            .iter()
            .find(|name| name.as_str().starts_with(prefix))
            .map(|name| name.to_string());
        let new_class = format!("{prefix}{state}");

        match old_class {
            None => {
                if !state.is_empty() {
                    self.bar_window.add_css_class(&new_class);
                }
            }
            Some(old_class) => {
                if state.is_empty() {
                    self.bar_window.remove_css_class(&old_class);
                } else if old_class != new_class {
                    self.bar_window.remove_css_class(&old_class);
                    self.bar_window.add_css_class(&new_class);
                }
            }
        }
    }

    pub fn update_inner(&mut self) {
        let discovered_any = !self.discover().0.is_empty();
        if !discovered_any {
            self.label_base.base.event_box.set_visible(false);
            return;
        }

        let mut info = self.get_infos();
        if info.status == "Unknown" {
            info.status = self.get_adapter_status(info.capacity);
        }
        let state = self.label_base.get_state(info.capacity, true);
        let adapter_online =
            !self.adapter_.as_os_str().is_empty() && Self::read_bool(&self.adapter_.join("online"));
        if self
            .label_base
            .base
            .config
            .get("full-at-plugged")
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
            && info.status == "Full"
            && adapter_online
        {
            info.status = "Plugged".to_string();
        }
        let status_pretty = info.status.clone();

        let mut status = info.status.clone();
        status = status
            .chars()
            .map(|ch| {
                if ch == ' ' {
                    '-'
                } else {
                    ch.to_ascii_lowercase()
                }
            })
            .collect();
        let mut format = self.label_base.format.clone();
        self.process_events(&state, &status, info.capacity);
        self.set_bar_class(&state);
        let time_remaining_formatted = self.format_time_remaining(info.time_remaining);
        let eta_formatted = self.format_eta(info.time_remaining);
        let config = self.label_base.base.config.clone();

        if self.label_base.base.tooltip_enabled() {
            let tooltip_text_default: String;
            let mut tooltip_format = "{timeTo}".to_string();
            if info.time_remaining != 0.0 {
                if info.time_remaining > 0.0 {
                    tooltip_text_default = format!("Empty in {time_remaining_formatted}");
                } else {
                    tooltip_text_default = format!("Full in {time_remaining_formatted}");
                }
            } else {
                tooltip_text_default = status_pretty.clone();
            }
            let status_state_key = format!("tooltip-format-{status}-{state}");
            let status_key = format!("tooltip-format-{status}");
            let state_key = format!("tooltip-format-{state}");
            if !state.is_empty()
                && config
                    .get(&status_state_key)
                    .and_then(|v| v.as_str())
                    .is_some()
            {
                tooltip_format = config
                    .get(&status_state_key)
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_string();
            } else if config.get(&status_key).and_then(|v| v.as_str()).is_some() {
                tooltip_format = config
                    .get(&status_key)
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_string();
            } else if !state.is_empty() && config.get(&state_key).and_then(|v| v.as_str()).is_some()
            {
                tooltip_format = config
                    .get(&state_key)
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_string();
            } else if let Some(custom) = config.get("tooltip-format").and_then(|v| v.as_str()) {
                tooltip_format = custom.to_string();
            }

            let mut args = ArgStore::new();
            args.add("timeTo", tooltip_text_default);
            args.add("power", f64::from(info.power));
            args.add("capacity", i32::from(info.capacity));
            args.add("time", time_remaining_formatted.clone());
            args.add("cycles", i32::from(info.cycles));
            args.add("eta", eta_formatted.clone());
            args.add("health", format_significant3(info.health));
            let rendered = format_args(&tooltip_format, &args);
            self.label_base.set_tooltip_markup(&rendered);
        }

        if !self.old_status_.is_empty() {
            self.label_base.label.remove_css_class(&self.old_status_);
        }
        self.label_base.label.add_css_class(&status);
        self.old_status_ = status.clone();

        let status_state_key = format!("format-{status}-{state}");
        let status_key = format!("format-{status}");
        let state_key = format!("format-{state}");
        if !state.is_empty()
            && config
                .get(&status_state_key)
                .and_then(|v| v.as_str())
                .is_some()
        {
            format = config
                .get(&status_state_key)
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string();
        } else if config.get(&status_key).and_then(|v| v.as_str()).is_some() {
            format = config
                .get(&status_key)
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string();
        } else if !state.is_empty() && config.get(&state_key).and_then(|v| v.as_str()).is_some() {
            format = config
                .get(&state_key)
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string();
        }

        if format.is_empty() {
            self.label_base.base.event_box.set_visible(false);
        } else {
            self.label_base.base.event_box.set_visible(true);
            let icons = vec![format!("{status}-{state}"), status.clone(), state.clone()];
            let mut args = ArgStore::new();
            args.add("capacity", i32::from(info.capacity));
            args.add("power", f64::from(info.power));
            args.add(
                "icon",
                self.label_base
                    .get_icon_with_alts(info.capacity.into(), &icons, 0),
            );
            args.add("time", time_remaining_formatted);
            args.add("eta", eta_formatted);
            args.add("cycles", i32::from(info.cycles));
            args.add("health", format_significant3(info.health));
            let rendered = format_args(&format, &args);
            self.label_base.set_label_markup(&rendered);
        }
        self.label_base.base.update();
    }

    fn get_adapter_status(&self, capacity: u8) -> String {
        if !self.adapter_.as_os_str().is_empty() {
            if capacity == 100 {
                return "Full".to_string();
            }
            let online = Self::read_bool(&self.adapter_.join("online"));
            let status = Self::read_string(&self.adapter_.join("status")).unwrap_or_default();
            if online && status != "Discharging" {
                return "Plugged".to_string();
            }
            return "Discharging".to_string();
        }
        "Unknown".to_string()
    }
}

impl IModule for Battery {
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

fn format_significant3(value: f32) -> String {
    if value == 0.0 {
        return "0".to_string();
    }
    if !value.is_finite() {
        return value.to_string();
    }
    let exponent = value.abs().log10().floor() as i32;
    let decimals = (3 - 1 - exponent).max(0) as usize;
    let rendered = format!("{value:.decimals$}");
    rendered
}
