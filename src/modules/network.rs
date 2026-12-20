// network.cpp — interface state, addresses and wifi info.
//
// Linux sysfs + `getifaddrs` are used instead of the upstream libnl socket;
// the format keys, states and CSS classes match upstream.

use std::ffi::CStr;
use std::net::IpAddr;

use crate::a_label::ALabel;
use crate::a_module::{AModuleBase, IModule, ModuleEvent};
use crate::modules::start_periodic;
use crate::util::format::{format as format_args, ArgStore};
use crate::util::rfkill::Rfkill;

pub struct Network {
    pub label_base: ALabel,
    interface: Option<String>,
    rfkill: Option<Rfkill>,
    bandwidth_sample: Option<(std::time::Instant, u64, u64)>,
    bandwidth_prev: (u64, u64, f64),
    _thread: crate::util::sleeper_thread::SleeperThread,
}

impl Network {
    pub fn new(id: &str, config: &serde_json::Value) -> Self {
        let label_base = ALabel::new(config, "network", id, "{ifname}", 60, false, true, true);
        let interface = config
            .get("interface")
            .and_then(|v| v.as_str())
            .map(str::to_string);
        let display_rfkill = config
            .get("rfkill")
            .and_then(|v| v.as_bool())
            .unwrap_or(true);
        let rfkill = display_rfkill.then(|| Rfkill::new(crate::util::rfkill::RFKILL_TYPE_WLAN));
        if let Some(rfkill) = &rfkill {
            let dp = label_base.base.dp.clone();
            rfkill.connect(move |_| {
                dp.emit();
            });
        }
        let _thread = start_periodic(&label_base);
        Self {
            label_base,
            interface,
            rfkill,
            bandwidth_sample: None,
            bandwidth_prev: (0, 0, 1.0),
            _thread,
        }
    }

    fn default_interface() -> String {
        std::fs::read_to_string("/proc/net/route")
            .ok()
            .and_then(|routes| {
                routes.lines().skip(1).find_map(|line| {
                    let fields: Vec<&str> = line.split_whitespace().collect();
                    if fields.len() > 1 && fields[1] == "00000000" {
                        Some(fields[0].to_string())
                    } else {
                        None
                    }
                })
            })
            .unwrap_or_default()
    }

    fn resolve_interface(&self) -> String {
        match &self.interface {
            None => Self::default_interface(),
            Some(pattern) => {
                if std::path::Path::new(&format!("/sys/class/net/{pattern}")).exists() {
                    return pattern.clone();
                }
                let mut names: Vec<String> = std::fs::read_dir("/sys/class/net")
                    .ok()
                    .into_iter()
                    .flatten()
                    .filter_map(|entry| entry.ok())
                    .map(|entry| entry.file_name().to_string_lossy().into_owned())
                    .collect();
                names.sort();
                names
                    .into_iter()
                    .find(|name| wildcard_match(pattern, name))
                    .unwrap_or_default()
            }
        }
    }

    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "one bounded walk of the getifaddrs list with pointer validation"
    )]
    fn addresses(interface: &str) -> Vec<(IpAddr, u8)> {
        let mut result = Vec::new();
        // SAFETY: `getifaddrs` returns a valid owned linked list in `ptr` on
        // success and NULL on failure; we walk it with the provided `ifa_next`
        // pointers, convert `ifa_name` from a NUL-terminated C string, and
        // read `ifa_addr` only when it is non-null. `freeifaddrs` releases it.
        unsafe {
            let mut ptr: *mut libc::ifaddrs = std::ptr::null_mut();
            if libc::getifaddrs(&mut ptr) != 0 {
                return result;
            }
            let mut current = ptr;
            while !current.is_null() {
                let entry = &*current;
                if !entry.ifa_name.is_null() && !entry.ifa_addr.is_null() {
                    let name = CStr::from_ptr(entry.ifa_name).to_string_lossy();
                    if name == interface {
                        let family = (*entry.ifa_addr).sa_family;
                        if family == libc::AF_INET as u16 {
                            let addr = &*(entry.ifa_addr as *const libc::sockaddr_in);
                            let prefix = if entry.ifa_netmask.is_null() {
                                32
                            } else {
                                let mask = &*(entry.ifa_netmask as *const libc::sockaddr_in);
                                u32::from_be(mask.sin_addr.s_addr).count_ones() as u8
                            };
                            result.push((
                                IpAddr::V4(std::net::Ipv4Addr::from(u32::from_be(
                                    addr.sin_addr.s_addr,
                                ))),
                                prefix,
                            ));
                        } else if family == libc::AF_INET6 as u16 {
                            let addr = &*(entry.ifa_addr as *const libc::sockaddr_in6);
                            let prefix = if entry.ifa_netmask.is_null() {
                                128
                            } else {
                                let mask = &*(entry.ifa_netmask as *const libc::sockaddr_in6);
                                mask.sin6_addr
                                    .s6_addr
                                    .iter()
                                    .map(|byte| byte.count_ones() as u8)
                                    .sum()
                            };
                            result.push((
                                IpAddr::V6(std::net::Ipv6Addr::from(addr.sin6_addr.s6_addr)),
                                prefix,
                            ));
                        }
                    }
                }
                current = entry.ifa_next;
            }
            libc::freeifaddrs(ptr);
        }
        result
    }

    fn sample_bandwidth(&mut self, interface: &str) -> (u64, u64, f64) {
        let now = std::time::Instant::now();
        let current = read_netdev_bytes(interface);
        let interval = self.label_base.interval.as_secs_f64().max(0.001);
        if let Some((at, down, up)) = self.bandwidth_sample {
            let elapsed = now.duration_since(at).as_secs_f64();
            if elapsed >= interval * 0.5 {
                if let Some((cur_down, cur_up)) = current {
                    let dd = cur_down.saturating_sub(down);
                    let du = cur_up.saturating_sub(up);
                    self.bandwidth_prev = (dd, du, elapsed.max(0.001));
                    self.bandwidth_sample = Some((now, cur_down, cur_up));
                }
                return self.bandwidth_prev;
            }
            return self.bandwidth_prev;
        }
        if let Some((cur_down, cur_up)) = current {
            self.bandwidth_sample = Some((now, cur_down, cur_up));
        }
        (0, 0, 1.0)
    }

    pub fn update_inner(&mut self) {
        let interface = self.resolve_interface();
        let base = format!("/sys/class/net/{interface}");
        let exists = !interface.is_empty() && std::path::Path::new(&base).exists();
        let operstate = if exists {
            std::fs::read_to_string(format!("{base}/operstate"))
                .unwrap_or_else(|_| "down".to_string())
                .trim()
                .to_string()
        } else {
            "down".to_string()
        };
        let is_wifi = exists
            && (std::path::Path::new(&format!("{base}/wireless")).exists()
                || std::path::Path::new(&format!("{base}/phy80211")).exists()
                || std::fs::read_to_string(format!("{base}/uevent"))
                    .map(|uevent| uevent.contains("WIRELESS") || uevent.contains("DEVTYPE=wlan"))
                    .unwrap_or(false));
        let carrier = exists
            && match std::fs::read_to_string(format!("{base}/carrier")) {
                Ok(value) => value.trim() == "1",
                Err(_) => matches!(operstate.as_str(), "up" | "unknown"),
            };
        let disabled = self
            .rfkill
            .as_ref()
            .map(|rfkill| rfkill.get_state() && (interface.is_empty() || is_wifi))
            .unwrap_or(false);

        let addresses = if exists {
            Self::addresses(&interface)
        } else {
            Vec::new()
        };
        let family = self
            .label_base
            .base
            .config
            .get("family")
            .and_then(|v| v.as_str())
            .unwrap_or("ipv4");
        let v4 = addresses.iter().find(|(addr, _)| addr.is_ipv4()).copied();
        let v6 = addresses.iter().find(|(addr, _)| addr.is_ipv6()).copied();
        let include_v4 = family != "ipv6";
        let include_v6 = family != "ipv4";
        let ipaddr = match family {
            "ipv6" => v6.map(|(addr, _)| addr.to_string()).unwrap_or_default(),
            "ipv4_6" => format!(
                "{}\n{}",
                v4.map(|(addr, _)| addr.to_string()).unwrap_or_default(),
                v6.map(|(addr, _)| addr.to_string()).unwrap_or_default()
            ),
            _ => v4.map(|(addr, _)| addr.to_string()).unwrap_or_default(),
        };
        let ipaddr6 = if include_v6 {
            v6.map(|(addr, _)| addr.to_string()).unwrap_or_default()
        } else {
            String::new()
        };
        let prefix = if include_v4 {
            v4.map(|(_, prefix)| prefix).unwrap_or(0)
        } else {
            0
        };
        let prefix6 = if include_v6 {
            v6.map(|(_, prefix)| prefix).unwrap_or(0)
        } else {
            0
        };
        let netmask = v4
            .map(|(_, p)| prefix_to_netmask(p, false))
            .unwrap_or_default();
        let netmask6 = v6
            .map(|(_, p)| prefix_to_netmask(p, true))
            .unwrap_or_default();
        let gwaddr = if exists {
            gateway_address(&interface)
        } else {
            String::new()
        };
        let iw_output = if is_wifi {
            std::process::Command::new("iw")
                .args(["dev", &interface, "link"])
                .output()
                .ok()
                .map(|output| String::from_utf8_lossy(&output.stdout).into_owned())
                .unwrap_or_default()
        } else {
            String::new()
        };
        let essid = iw_output
            .lines()
            .find_map(|line| line.trim().strip_prefix("SSID: ").map(str::to_string))
            .map(|ssid| glib::markup_escape_text(&ssid).to_string())
            .unwrap_or_default();
        // Upstream exposes nl80211's frequency in GHz formatted with `{:.1}`.
        // `iw` prints MHz.
        let frequency_mhz = iw_output
            .lines()
            .find_map(|line| {
                line.split_whitespace()
                    .position(|part| part == "freq:")
                    .and_then(|index| line.split_whitespace().nth(index + 1))
            })
            .and_then(|value| value.parse::<f64>().ok())
            .unwrap_or(0.0);
        let frequency = format!("{:.1}", frequency_mhz / 1000.0);
        let bitrate = iw_output
            .lines()
            .find_map(|line| {
                let trimmed = line.trim();
                trimmed
                    .strip_prefix("tx bitrate:")
                    .map(|rest| rest.split_whitespace().next().unwrap_or("0").to_string())
            })
            .unwrap_or_else(|| "0".to_string());
        let bssid = iw_output
            .lines()
            .find_map(|line| {
                let trimmed = line.trim();
                trimmed
                    .strip_prefix("Connected to ")
                    .map(|rest| rest.split_whitespace().next().unwrap_or("").to_string())
            })
            .unwrap_or_default();
        let (signal_strength_dbm, signal_strength, signal_strength_app) =
            if is_wifi && !essid.is_empty() {
                match read_wireless_dbm(&interface) {
                    Some(raw_dbm) => {
                        let (dbm, strength) = signal_from_dbm(raw_dbm);
                        (dbm, strength, signal_app(dbm).to_string())
                    }
                    None => (0, 0, String::new()),
                }
            } else {
                (0, 0, String::new())
            };

        let has_ip = match family {
            "ipv6" => v6.is_some(),
            "ipv4_6" => v4.is_some() || v6.is_some(),
            _ => v4.is_some(),
        };
        let state = if disabled {
            "disabled"
        } else if !exists || !carrier {
            "disconnected"
        } else if !has_ip {
            "linked"
        } else if essid.is_empty() {
            "ethernet"
        } else {
            "wifi"
        };

        for old in ["ethernet", "wifi", "linked", "disconnected", "disabled"] {
            self.label_base.label.remove_css_class(old);
        }
        self.label_base.label.add_css_class(state);

        // `getState(signal_strength_)` runs on every update (it maintains the
        // threshold state CSS classes), but state-specific formats only apply
        // while the latched `format-alt` is not active.
        let threshold_state = self
            .label_base
            .get_state(signal_strength.clamp(0, 255) as u8, false);
        let (format, tooltip_template) = {
            let config = &self.label_base.base.config;
            let state_format = |prefix: &str| -> Option<String> {
                if !threshold_state.is_empty() {
                    let key = format!("{prefix}-{state}-{threshold_state}");
                    if let Some(value) = config.get(&key).and_then(|v| v.as_str()) {
                        return Some(value.to_string());
                    }
                }
                let key = format!("{prefix}-{state}");
                config
                    .get(&key)
                    .and_then(|v| v.as_str())
                    .map(str::to_string)
            };
            let generic_tooltip = || {
                config
                    .get("tooltip-format")
                    .and_then(|v| v.as_str())
                    .map(str::to_string)
            };
            if self.label_base.alt {
                (self.label_base.format.clone(), generic_tooltip())
            } else {
                (
                    state_format("format").unwrap_or_else(|| self.label_base.format.clone()),
                    state_format("tooltip-format").or_else(generic_tooltip),
                )
            }
        };

        let bandwidth = self.sample_bandwidth(&interface);
        let (down_rate, up_rate) = if bandwidth.2 > 0.0 {
            (
                bandwidth.0 as f64 / bandwidth.2,
                bandwidth.1 as f64 / bandwidth.2,
            )
        } else {
            (0.0, 0.0)
        };
        let bitrate_bps = bitrate
            .split_whitespace()
            .next()
            .and_then(|v| v.parse::<f64>().ok())
            .map(|v| v * 1_000_000.0)
            .unwrap_or(0.0);
        let rx_bitrate_bps = bitrate_bps;
        let tx_bitrate_bps = bitrate_bps;
        let link_speed_mbps = if exists {
            std::fs::read_to_string(format!("{base}/speed"))
                .ok()
                .and_then(|v| v.trim().parse::<f64>().ok())
                .unwrap_or(0.0)
                .max(0.0)
        } else {
            0.0
        };
        let total_rate = down_rate + up_rate;

        let mut args = ArgStore::new();
        args.add("ifname", interface);
        args.add("ipaddr", ipaddr);
        args.add("netmask", netmask);
        // Upstream stores the prefix length as an integer (`int cidr_`), so
        // `{ipaddr}/{cidr}` expands to `192.0.2.1/24`, not a duplicated IP.
        args.add("cidr", i32::from(prefix));
        args.add("netmask6", netmask6);
        args.add("ipaddr6", ipaddr6);
        args.add("cidr6", i32::from(prefix6));
        args.add("gwaddr", gwaddr);
        args.add("bssid", bssid);
        args.add("essid", essid.clone());
        args.add("ssid", essid);
        args.add("signalStrength", signal_strength);
        args.add("signaldBm", signal_strength_dbm);
        args.add("signalStrengthApp", signal_strength_app);
        args.add(
            "bandwidthDownBits",
            pow_format(down_rate * 8.0, "b/s", false, false, 0),
        );
        args.add(
            "bandwidthUpBits",
            pow_format(up_rate * 8.0, "b/s", false, false, 0),
        );
        args.add(
            "bandwidthTotalBits",
            pow_format(total_rate * 8.0, "b/s", false, false, 0),
        );
        args.add(
            "bandwidthDownOctets",
            pow_format(down_rate, "o/s", false, false, 0),
        );
        args.add(
            "bandwidthUpOctets",
            pow_format(up_rate, "o/s", false, false, 0),
        );
        args.add(
            "bandwidthTotalOctets",
            pow_format(total_rate, "o/s", false, false, 0),
        );
        args.add(
            "bandwidthDownBytes",
            pow_format(down_rate, "B/s", false, false, 0),
        );
        args.add(
            "bandwidthUpBytes",
            pow_format(up_rate, "B/s", false, false, 0),
        );
        args.add(
            "bandwidthDownBytesCompact",
            pow_format(down_rate, "B", false, false, 2),
        );
        args.add(
            "bandwidthUpBytesCompact",
            pow_format(up_rate, "B", false, false, 2),
        );
        args.add(
            "bandwidthTotalBytes",
            pow_format(total_rate, "B/s", false, false, 0),
        );
        args.add(
            "rxBitrate",
            pow_format(rx_bitrate_bps, "b/s", false, false, 0),
        );
        args.add(
            "txBitrate",
            pow_format(tx_bitrate_bps, "b/s", false, false, 0),
        );
        args.add(
            "linkSpeed",
            pow_format(link_speed_mbps * 1_000_000.0, "b/s", false, true, 0),
        );
        args.add("frequency", frequency);
        args.add("bitrate", bitrate);
        args.add("up", carrier);
        args.add("down", !carrier);
        args.add(
            "icon",
            self.label_base
                .get_icon(signal_strength.clamp(0, 255) as u16, state, 100),
        );
        let rendered = format_args(&format, &args);
        let changed = self.label_base.set_label_markup(&rendered);
        if changed {
            self.label_base
                .base
                .event_box
                .set_visible(!rendered.is_empty());
        }

        if self.label_base.base.tooltip_enabled() {
            let tooltip = tooltip_template
                .as_deref()
                .map(|template| format_args(template, &args))
                .unwrap_or_else(|| rendered.clone());
            self.label_base.set_tooltip_markup(&tooltip);
        }
        self.label_base.base.update();
    }
}

/// Mirrors upstream wildcard matcher: `*` matches any run of characters.
fn wildcard_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star, mut retry) = (None, 0usize);
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            pi += 1;
            retry = ti;
        } else if let Some(star_index) = star {
            pi = star_index + 1;
            retry += 1;
            ti = retry;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

fn signal_app(dbm: i64) -> &'static str {
    if dbm >= -50 {
        "Great Connectivity"
    } else if dbm >= -60 {
        "Good Connectivity"
    } else if dbm >= -67 {
        "Streaming"
    } else if dbm >= -70 {
        "Web Surfing"
    } else if dbm >= -80 {
        "Basic Connectivity"
    } else {
        "Poor Connectivity"
    }
}

/// Default IPv4 gateway from `/proc/net/route` for `interface` (empty when
/// there is no default route). The kernel stores the address little-endian.
fn gateway_address(interface: &str) -> String {
    let Ok(routes) = std::fs::read_to_string("/proc/net/route") else {
        return String::new();
    };
    for line in routes.lines().skip(1) {
        let mut fields = line.split_whitespace();
        let Some(dev) = fields.next() else {
            continue;
        };
        let Some(destination) = fields.next() else {
            continue;
        };
        let Some(gateway) = fields.next() else {
            continue;
        };
        if dev != interface || destination != "00000000" {
            continue;
        }
        if let Ok(raw) = u32::from_str_radix(gateway, 16) {
            let bytes = raw.to_ne_bytes();
            return std::net::Ipv4Addr::new(bytes[0], bytes[1], bytes[2], bytes[3]).to_string();
        }
    }
    String::new()
}

/// Reads the current signal level (dBm) for `interface` from
/// `/proc/net/wireless` (field 3, e.g. `-65.`).
fn read_wireless_dbm(interface: &str) -> Option<i64> {
    std::fs::read_to_string("/proc/net/wireless")
        .ok()?
        .lines()
        .find(|line| {
            line.split_whitespace()
                .next()
                .is_some_and(|name| name == interface)
        })
        .and_then(|line| line.split_whitespace().nth(3))
        .and_then(|level| level.trim_end_matches('.').parse::<f64>().ok())
        .map(|value| value.round() as i64)
}

/// Mirrors upstream `Network::parseSignal`: clamp dBm to `[-90, -20]` and map
/// it to the NetworkManager 0-100 scale (`100 - 70 * ((-20 - dbm) / 70)`).
fn signal_from_dbm(raw_dbm: i64) -> (i64, i64) {
    let dbm = raw_dbm.clamp(-90, -20);
    let strength = (100.0f32 - 70.0f32 * ((-20 - dbm) as f32 / 70.0f32)) as i64;
    (dbm, strength.clamp(0, 100))
}

fn prefix_to_netmask(prefix: u8, ipv6: bool) -> String {
    if ipv6 {
        let bits = u128::MAX << (128 - u32::from(prefix.min(128)));
        std::net::Ipv6Addr::from(bits).to_string()
    } else {
        let bits = u32::MAX << (32 - u32::from(prefix.min(32)));
        std::net::Ipv4Addr::from(bits).to_string()
    }
}

impl IModule for Network {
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

    fn handle_toggle(&mut self, event: ModuleEvent) -> bool {
        self.label_base.handle_toggle(event)
    }
}

/// Reads cumulative rx/tx bytes for `interface` from `/proc/net/dev`.
fn read_netdev_bytes(interface: &str) -> Option<(u64, u64)> {
    let text = std::fs::read_to_string("/proc/net/dev").ok()?;
    for line in text.lines().skip(2) {
        let Some((name, rest)) = line.split_once(':') else {
            continue;
        };
        if name.trim() != interface {
            continue;
        }
        let mut fields = rest.split_whitespace();
        let rx = fields.next()?.parse::<u64>().ok()?;
        let _ = fields.next();
        let _ = fields.next();
        let _ = fields.next();
        let _ = fields.next();
        let _ = fields.next();
        let _ = fields.next();
        let _ = fields.next();
        let tx = fields.next()?.parse::<u64>().ok()?;
        return Some((rx, tx));
    }
    None
}

/// Mirrors upstream `pow_format` (decimal base, optional binary, default
/// precision 1 with optional skip when divisible, integer below min pow).
fn pow_format(value: f64, unit: &str, binary: bool, skip_decimal: bool, min_pow: i32) -> String {
    let units = ["", "k", "M", "G", "T", "P"];
    let base = if binary { 1024.0 } else { 1000.0 };
    let mut fraction = value.max(0.0);
    let mut div = 1.0;
    let mut pow = 0usize;
    while pow + 1 < units.len() && fraction / base >= 1.0 {
        fraction /= base;
        div *= base;
        pow += 1;
    }
    let precision = if skip_decimal && (value % div == 0.0) {
        0
    } else if (pow as i32) < min_pow {
        0
    } else {
        1
    };
    let prefix = if pow > 0 {
        if binary {
            format!("{}i", units[pow])
        } else {
            units[pow].to_string()
        }
    } else {
        String::new()
    };
    format!("{fraction:.precision$}{prefix}{unit}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signal_strength_uses_clamped_networkmanager_scale() {
        assert_eq!(signal_from_dbm(-65), (-65, 55));
        assert_eq!(signal_from_dbm(-90), (-90, 30));
        assert_eq!(signal_from_dbm(-20), (-20, 100));
        assert_eq!(signal_from_dbm(-120), (-90, 30));
        assert_eq!(signal_from_dbm(0), (-20, 100));
    }

    #[test]
    fn wildcard_matches_glob_patterns() {
        assert!(wildcard_match("wl*", "wlp2s0"));
        assert!(wildcard_match("en*", "eno1"));
        assert!(wildcard_match("eth?", "eth0"));
        assert!(!wildcard_match("eth?", "eth10"));
        assert!(!wildcard_match("wl*", "enp0s3"));
    }

    #[test]
    fn prefix_to_netmask_handles_v4_and_v6() {
        assert_eq!(prefix_to_netmask(24, false), "255.255.255.0");
        assert_eq!(prefix_to_netmask(64, true), "ffff:ffff:ffff:ffff::");
    }
}
