// memory/* — /proc/meminfo RAM + swap usage.

use std::collections::HashMap;

use crate::a_label::ALabel;
use crate::a_module::{AModuleBase, IModule, ModuleEvent};
use crate::modules::start_periodic;
use crate::util::format::{format as format_args, Arg, ArgStore};
use crate::util::sleeper_thread::SleeperThread;

fn k_units(unit: &str) -> Option<f32> {
    match unit {
        "B" => Some(1.0 / 1024.0),
        "kB" => Some(1000.0 / 1024.0),
        "kiB" => Some(1.0),
        "MB" => Some(1_000_000.0 / 1024.0),
        "MiB" => Some(1024.0),
        "GB" => Some(1_000_000_000.0 / 1024.0),
        "GiB" => Some(1024.0 * 1024.0),
        "TB" => Some(1e12 / 1024.0),
        "TiB" => Some(1024.0 * 1024.0 * 1024.0),
        _ => None,
    }
}

pub struct Memory {
    pub label_base: ALabel,
    meminfo_: HashMap<String, u64>,
    thread_: SleeperThread,
    unit_: String,
}

impl Memory {
    /// Stop the periodic worker.
    pub fn stop_thread(&mut self) {
        self.thread_.stop();
    }

    pub fn new(id: &str, config: &serde_json::Value) -> Self {
        let label_base = ALabel::new(config, "memory", id, "{}%", 30, false, false, false);
        let mut unit_ = "GiB".to_string();
        if let Some(unit) = config.get("unit").and_then(|v| v.as_str()) {
            if k_units(unit).is_some() {
                unit_ = unit.to_string();
            } else {
                unit_ = "GiB".to_string();
            }
        }
        let thread_ = start_periodic(&label_base);
        Self {
            label_base,
            meminfo_: HashMap::new(),
            thread_,
            unit_,
        }
    }

    fn parse_meminfo(&mut self) -> anyhow::Result<()> {
        let data_dir_ = "/proc/meminfo";
        let contents = match std::fs::read_to_string(data_dir_) {
            Ok(c) => c,
            Err(_) => anyhow::bail!("Can't open {data_dir_}"),
        };
        for line in contents.lines() {
            let Some(pos_delim) = line.find(':') else {
                continue;
            };
            let name = &line[..pos_delim];
            let rest = &line[pos_delim + 1..];
            let value_str = rest.split_whitespace().next().unwrap_or("0");
            let value = value_str.parse::<u64>().unwrap_or(0);
            self.meminfo_.insert(name.to_string(), value);
        }
        self.meminfo_.insert("zfs_size".to_string(), zfs_arc_size());
        Ok(())
    }

    pub fn update_inner(&mut self) {
        if self.parse_meminfo().is_err() {
            self.hide();
            self.label_base.base.update();
            return;
        }

        let meminfo_ = &self.meminfo_;
        let get = |key: &str| meminfo_.get(key).copied().unwrap_or(0);
        let memtotal = get("MemTotal");
        let swaptotal = get("SwapTotal");
        let swapfree = get("SwapFree");

        let memfree = if meminfo_.contains_key("MemAvailable") {
            get("MemAvailable") + get("zfs_size")
        } else {
            (get("MemFree")
                + get("Buffers")
                + get("Cached")
                + get("SReclaimable")
                + get("zfs_size"))
            .saturating_sub(get("Shmem"))
        };

        if memtotal > 0 {
            let used_ram_percentage = (100 * (memtotal.saturating_sub(memfree)) / memtotal) as i32;
            let mut used_swap_percentage = 0i32;
            if swaptotal > 0 {
                used_swap_percentage =
                    (100 * (swaptotal.saturating_sub(swapfree)) / swaptotal) as i32;
            }

            let divisor = k_units(&self.unit_).unwrap_or(1024.0 * 1024.0);
            let round2 = |x: f32| (x * 100.0).round() * 0.01;
            let to_f32 = |x: u64| x as f32;
            let total_ram = round2(to_f32(memtotal) / divisor);
            let total_swap = round2(to_f32(swaptotal) / divisor);
            let used_ram = round2(to_f32(memtotal.saturating_sub(memfree)) / divisor);
            let used_swap = round2(to_f32(swaptotal.saturating_sub(swapfree)) / divisor);
            let available_ram = round2(to_f32(memfree) / divisor);
            let available_swap = round2(to_f32(swapfree) / divisor);

            let mut format = self.label_base.format.clone();
            let state = self
                .label_base
                .get_state(used_ram_percentage.clamp(0, 255) as u8, false);
            let format_key = format!("format-{state}");
            if !state.is_empty() {
                if let Some(s) = self
                    .label_base
                    .base
                    .config
                    .get(&format_key)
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
                let icon = self.label_base.get_icon_with_alts(
                    used_ram_percentage.clamp(0, 100) as u16,
                    &icons,
                    0,
                );
                let mut args = ArgStore::new();
                args.push(used_ram_percentage);
                args.add("icon", icon);
                args.add("total", total_ram);
                args.add("swapTotal", total_swap);
                args.add("percentage", used_ram_percentage);
                args.add("swapState", if swaptotal == 0 { "Off" } else { "On" });
                args.add("swapPercentage", used_swap_percentage);
                args.add("used", used_ram);
                args.add("swapUsed", used_swap);
                args.add("avail", available_ram);
                args.add("swapAvail", available_swap);

                let rendered = format_args(&format, &args);
                self.label_base.set_label_markup(&rendered);

                if self.label_base.base.tooltip_enabled() {
                    let default_tooltip = format!("{used_ram:.1}{unit} used", unit = self.unit_);
                    let _ = default_tooltip;
                    let tooltip_format = self.label_base.base.resolve_tooltip_format(
                        &format!("{used_ram:.1}{unit} used", unit = self.unit_),
                        &state,
                    );
                    let rendered_tooltip = format_args(&tooltip_format, &args);
                    self.label_base.set_tooltip_markup(&rendered_tooltip);
                }
            }
        } else {
            self.hide();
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

fn zfs_arc_size() -> u64 {
    let Ok(contents) = std::fs::read_to_string("/proc/spl/kstat/zfs/arcstats") else {
        return 0;
    };
    for line in contents.lines() {
        let mut parts = line.split_whitespace();
        let name = parts.next().unwrap_or("");
        let _type = parts.next().unwrap_or("");
        let data = parts.next().unwrap_or("0");
        if name == "size" {
            return data.parse::<u64>().unwrap_or(0) / 1024; // kB
        }
    }
    0
}

impl IModule for Memory {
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

// `Arg::Int` re-export parity.
#[allow(dead_code, reason = "retained type alias")]
type _ArgInt = Arg;
