// gps.cpp — gpsd JSON over TCP.

use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::time::Duration;

use crate::a_label::ALabel;
use crate::a_module::{AModuleBase, IModule, ModuleEvent};
use crate::modules::start_periodic;
use crate::util::format::{format as format_args, ArgStore};

const DEFAULT_FORMAT: &str = "{mode}";

pub struct Gps {
    pub label_base: ALabel,
    state_: String,
    _thread: crate::util::sleeper_thread::SleeperThread,
}

fn fix_mode_name(mode: i64) -> &'static str {
    match mode {
        1 => "fix-none",
        2 => "fix-2d",
        3 => "fix-3d",
        _ => "disconnected",
    }
}

fn fix_mode_string(mode: i64) -> &'static str {
    match mode {
        1 => "No fix",
        2 => "2D Fix",
        3 => "3D Fix",
        _ => "Disconnected",
    }
}

fn fix_status_string(status: i64) -> &'static str {
    match status {
        1 => "GPS",
        2 => "DGPS",
        3 => "RTK Fixed",
        4 => "RTK Float",
        5 => "Dead Reckoning",
        6 => "GNSS + Dead Reckoning",
        7 => "Time Only",
        8 => "PPS Fix",
        _ => "Unknown",
    }
}

fn tpv_f64(tpv: &serde_json::Value, key: &str, legacy_key: Option<&str>) -> f64 {
    tpv.get(key)
        .or_else(|| legacy_key.and_then(|legacy| tpv.get(legacy)))
        .and_then(|value| value.as_f64())
        .unwrap_or(0.0)
}

fn tpv_i64(tpv: &serde_json::Value, key: &str, legacy_key: Option<&str>) -> i64 {
    tpv.get(key)
        .or_else(|| legacy_key.and_then(|legacy| tpv.get(legacy)))
        .and_then(|value| value.as_i64())
        .unwrap_or(0)
}

impl Gps {
    pub fn new(id: &str, config: &serde_json::Value) -> Self {
        let label_base = ALabel::new(config, "gps", id, DEFAULT_FORMAT, 5, false, false, false);
        let _thread = start_periodic(&label_base);
        Self {
            label_base,
            state_: String::new(),
            _thread,
        }
    }

    fn location() -> Option<serde_json::Value> {
        let stream = TcpStream::connect("127.0.0.1:2947").ok()?;
        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
        let mut reader = BufReader::new(stream);
        writeln!(reader.get_mut(), "?WATCH={{\"enable\":true,\"json\":true}}").ok()?;
        reader.get_mut().flush().ok()?;
        for _ in 0..8 {
            let mut line = String::new();
            if reader.read_line(&mut line).ok()? == 0 {
                break;
            }
            if let Ok(value) = serde_json::from_str::<serde_json::Value>(&line) {
                if value.get("class").and_then(|v| v.as_str()) == Some("TPV") {
                    return Some(value);
                }
            }
        }
        None
    }

    pub fn update_inner(&mut self) {
        let config = self.label_base.base.config.clone();
        let tpv = Self::location().unwrap_or(serde_json::Value::Null);
        let mode = tpv.get("mode").and_then(|v| v.as_i64()).unwrap_or(0);
        let status = tpv.get("status").and_then(|v| v.as_i64()).unwrap_or(0);
        let hide_disconnected = config
            .get("hide-disconnected")
            .and_then(|v| v.as_bool())
            .unwrap_or(true);
        let hide_no_fix = config
            .get("hide-no-fix")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        if (mode == 0 && hide_disconnected) || (mode == 1 && hide_no_fix) {
            self.label_base.base.event_box.set_visible(false);
            return;
        }
        self.label_base.base.event_box.set_visible(true);

        let state = fix_mode_name(mode);
        let mut tooltip_state = String::new();
        if !self.label_base.alt {
            if !self.state_.is_empty() {
                self.label_base.label.remove_css_class(&self.state_);
            }
            let format_key = format!("format-{state}");
            self.label_base.default_format = config
                .get(&format_key)
                .and_then(|v| v.as_str())
                .or_else(|| config.get("format").and_then(|v| v.as_str()))
                .unwrap_or(DEFAULT_FORMAT)
                .to_string();
            self.label_base.label.add_css_class(state);
            self.label_base.format = self.label_base.default_format.clone();
            self.state_ = state.to_string();
            tooltip_state = state.to_string();
        }
        let format = self.label_base.format.clone();

        let mut args = ArgStore::new();
        args.add("mode", fix_mode_string(mode));
        args.add("status", fix_status_string(status));
        args.add("latitude", tpv_f64(&tpv, "lat", None));
        args.add("latitude_error", tpv_f64(&tpv, "epy", None));
        args.add("longitude", tpv_f64(&tpv, "lon", None));
        args.add("longitude_error", tpv_f64(&tpv, "epx", None));
        args.add("altitude_hae", tpv_f64(&tpv, "altHAE", Some("alt")));
        args.add("altitude_msl", tpv_f64(&tpv, "altMSL", Some("alt")));
        args.add("altitude_error", tpv_f64(&tpv, "epv", None));
        args.add("speed", tpv_f64(&tpv, "speed", None));
        args.add("speed_error", tpv_f64(&tpv, "eps", None));
        args.add("climb", tpv_f64(&tpv, "climb", None));
        args.add("climb_error", tpv_f64(&tpv, "epc", None));
        let satellites = tpv_i64(&tpv, "satellites", Some("satellites_used"));
        args.add("satellites_used", satellites);
        args.add(
            "satellites_visible",
            tpv_i64(&tpv, "satellites_visible", Some("satellites")),
        );
        // Backwards-compatible aliases from earlier releases.
        args.add("altitude", tpv_f64(&tpv, "alt", Some("altHAE")));
        args.add("satellites", satellites);

        let rendered = format_args(&format, &args);
        self.label_base.label.set_markup(&rendered);
        if self.label_base.base.tooltip_enabled() {
            let state_tooltip_key = format!("tooltip-format-{tooltip_state}");
            let tooltip_template = if !tooltip_state.is_empty() {
                config
                    .get(&state_tooltip_key)
                    .and_then(|v| v.as_str())
                    .or_else(|| config.get("tooltip-format").and_then(|v| v.as_str()))
                    .unwrap_or(&format)
            } else {
                config
                    .get("tooltip-format")
                    .and_then(|v| v.as_str())
                    .unwrap_or(&format)
            };
            let tooltip = format_args(tooltip_template, &args);
            self.label_base.set_tooltip_markup(&tooltip);
        }
        self.label_base.base.update();
    }
}

impl IModule for Gps {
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
    use super::*;

    #[test]
    fn gpsd_mode_and_status_strings_match_upstream() {
        assert_eq!(fix_mode_name(0), "disconnected");
        assert_eq!(fix_mode_name(1), "fix-none");
        assert_eq!(fix_mode_name(3), "fix-3d");
        assert_eq!(fix_mode_string(1), "No fix");
        assert_eq!(fix_mode_string(2), "2D Fix");
        assert_eq!(fix_mode_string(3), "3D Fix");
        assert_eq!(fix_status_string(1), "GPS");
        assert_eq!(fix_status_string(7), "Time Only");
        assert_eq!(fix_status_string(99), "Unknown");
    }
}
