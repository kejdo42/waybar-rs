//! Parity tests ported from upstream `test/config.cpp`, `test/utils/format.cpp`
//! and related Catch2 suites. Run with `cargo test`.

use waybar::config::Config;
use waybar::modules::hyprland::workspace_identity::WorkspaceIdentity;
use waybar::util::format::{format as render, ArgStore, PowFormat};

fn pow(value: i64, unit: &str, binary: bool) -> String {
    let mut args = ArgStore::new();
    args.add("v", PowFormat::new(value, unit).binary(binary));
    render("{v}", &args)
}

fn pow_spec(value: i64, unit: &str, binary: bool, spec: &str) -> String {
    let mut args = ArgStore::new();
    args.add("v", PowFormat::new(value, unit).binary(binary));
    render(&format!("{{v:{spec}}}"), &args)
}

#[test]
fn pow_format_default_auto_rendering() {
    assert_eq!(pow(1536, "B", true), "1.5kiB");
    assert_eq!(pow(1_500_000, "b/s", false), "1.5Mb/s");
    assert_eq!(pow(500, "B", false), "500.0B");
}

#[test]
fn pow_format_hide_show_unit() {
    assert_eq!(pow_spec(1536, "B", true, "u"), "1.5ki");
    assert_eq!(pow_spec(1536, "B", true, "U"), "1.5kiB");
    assert_eq!(pow_spec(1_500_000, "b/s", false, "u"), "1.5M");
    assert_eq!(pow_spec(1_500_000, "b/s", false, "U"), "1.5Mb/s");
}

#[test]
fn pow_format_force_integer() {
    assert_eq!(pow_spec(1536, "B", true, "i"), "2kiB");
    assert_eq!(pow_spec(1536, "B", true, "iu"), "2ki");
    assert_eq!(pow_spec(1_500_000, "b/s", false, "i"), "2Mb/s");
}

#[test]
fn pow_format_forced_scale_hides_prefix_and_unit() {
    assert_eq!(pow_spec(1536, "B", true, "#"), "1536.0");
    assert_eq!(pow_spec(1536, "B", true, "#U"), "1536.0B");
    assert_eq!(pow_spec(1536, "B", true, "#i"), "1536");
    assert_eq!(pow_spec(1_500_000, "b/s", false, "#"), "1500000.0");
    assert_eq!(pow_spec(1536, "B", true, "k"), "1.5");
    assert_eq!(pow_spec(1536, "B", true, "kU"), "1.5B");
    assert_eq!(pow_spec(1536, "B", true, "ki"), "2");
    assert_eq!(pow_spec(1_500_000, "b/s", false, "k"), "1500.0");
    assert_eq!(pow_spec(1_500_000, "b/s", false, "kU"), "1500.0b/s");
    assert_eq!(pow_spec(1536, "B", true, "M"), "0.0");
}

#[test]
fn pow_format_force_base() {
    assert_eq!(pow_spec(1536, "B", true, "b"), "1.5kB");
    assert_eq!(pow_spec(1536, "B", true, "bu"), "1.5k");
    assert_eq!(pow_spec(1536, "B", true, "b#"), "1536.0");
    assert_eq!(pow_spec(1_500_000, "b/s", false, "B"), "1.4Mib/s");
    assert_eq!(pow_spec(1_500_000, "b/s", false, "Bu"), "1.4Mi");
    assert_eq!(pow_spec(1_500_000, "b/s", false, "Bk"), "1464.8");
    assert_eq!(pow_spec(1_500_000, "b/s", false, "BkU"), "1464.8b/s");
}

#[test]
fn pow_format_width_overflow() {
    assert_eq!(pow_spec(1536, "B", true, "=3#"), "###");
    assert_eq!(pow_spec(1536, "B", true, "=6#"), "1536.0");
    assert_eq!(pow_spec(1536, "B", true, "=3#U"), "###B");
    assert_eq!(pow_spec(1536, "B", true, "=#3"), "###");
}

#[test]
fn pow_format_alignment() {
    assert_eq!(pow_spec(1536, "B", true, ">u"), "   1.5ki");
    assert_eq!(pow_spec(1_500_000, "b/s", false, ">ki"), "1500");
    assert_eq!(pow_spec(1536, "B", true, ">"), "   1.5kiB");
    assert_eq!(pow_spec(1536, "B", true, "<"), "1.5kiB   ");
}

#[test]
fn config_load_simple() {
    let mut config = Config::new();
    config
        .load("tests/config/simple.json")
        .expect("simple.json");
    assert_eq!(config.config()["layer"].as_str(), Some("top"));
    assert_eq!(config.config()["height"].as_i64(), Some(30));
    assert_eq!(
        config
            .get_output_configs("HDMI-0", "Fake HDMI output #0", 0, 0)
            .len(),
        1
    );
    assert!(config
        .get_output_configs("HDMI-1", "Fake HDMI output #1", 0, 0)
        .is_empty());
}

#[test]
fn config_load_multiple_bars() {
    let mut config = Config::new();
    config.load("tests/config/multi.json").expect("multi.json");
    let dp = config.get_output_configs("DP-0", "Fake DisplayPort output #0", 0, 0);
    assert_eq!(dp.len(), 4);
    assert_eq!(dp[0]["layer"].as_str(), Some("bottom"));
    assert_eq!(dp[0]["height"].as_i64(), Some(20));
    assert_eq!(dp[1]["layer"].as_str(), Some("top"));
    assert_eq!(dp[1]["position"].as_str(), Some("bottom"));
    assert_eq!(dp[2]["layer"].as_str(), Some("overlay"));
    assert_eq!(dp[2]["position"].as_str(), Some("right"));

    let hdmi = config.get_output_configs("HDMI-0", "Fake HDMI output #0", 0, 0);
    assert_eq!(hdmi.len(), 2);
    assert_eq!(hdmi[0]["height"].as_i64(), Some(20));
    assert_eq!(hdmi[1]["position"].as_str(), Some("right"));

    let hdmi1 = config.get_output_configs("HDMI-1", "Fake HDMI output #1", 0, 0);
    assert_eq!(hdmi1.len(), 1);
    assert_eq!(hdmi1[0]["position"].as_str(), Some("left"));
    assert_eq!(hdmi1[0]["height"].as_i64(), Some(22));
}

#[test]
fn config_load_include_first_wins() {
    let mut config = Config::new();
    config
        .load("tests/config/include.json")
        .expect("include.json");
    let data = config.config();
    assert_eq!(data["layer"].as_str(), Some("top"));
    assert_eq!(data["height"].as_i64(), Some(30));
    assert_eq!(data["position"].as_str(), Some("top"));
    assert!(data["nullOption"].is_null());
}

#[test]
fn config_load_wildcard_include() {
    let mut config = Config::new();
    config
        .load("tests/config/include-wildcard.json")
        .expect("include-wildcard.json");
    assert_eq!(config.config()["cpu"]["format"].as_str(), Some("goo"));
    assert_eq!(config.config()["memory"]["format"].as_str(), Some("foo"));
}

#[test]
fn config_load_multiple_bar_include() {
    let mut config = Config::new();
    config
        .load("tests/config/include-multi.json")
        .expect("include-multi.json");
    assert_eq!(
        config.get_output_configs("OUT-0", "Fake output #0", 0, 0)[0]["height"].as_i64(),
        Some(20)
    );
    assert_eq!(
        config.get_output_configs("OUT-1", "Fake output #1", 0, 0)[0]["height"].as_i64(),
        Some(21)
    );
    assert_eq!(
        config.get_output_configs("OUT-2", "Fake output #2", 0, 0)[0]["height"].as_i64(),
        Some(22)
    );
    assert_eq!(
        config.get_output_configs("OUT-3", "Fake output #3", 0, 0)[0]["height"].as_i64(),
        Some(23)
    );
    assert!(config.config().is_array());
    assert_eq!(config.config().as_array().map(Vec::len), Some(4));
}

#[test]
fn config_load_hyprland_workspaces() {
    let mut config = Config::new();
    config
        .load("tests/config/hyprland-workspaces.json")
        .expect("hyprland-workspaces.json");
    let data = config.config();
    assert!(data.is_array());
    let workspaces = &data[0]["hyprland/workspaces"];
    assert_eq!(workspaces["active-only"].as_bool(), Some(true));
    assert_eq!(workspaces["all-outputs"].as_bool(), Some(false));
    assert_eq!(workspaces["format"].as_str(), Some("{icon} {windows}"));
}

#[test]
fn hyprland_workspace_identity() {
    let a = WorkspaceIdentity::new(1, "1");
    let b = WorkspaceIdentity::new(1, "1");
    let c = WorkspaceIdentity::new(2, "1");
    assert_eq!(a, b);
    assert_ne!(a, c);
}
