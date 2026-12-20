// modules — re-exports + module registry.

pub mod backlight;
pub mod backlight_slider;
pub mod battery;
pub mod bluetooth;
pub mod cava;
pub mod cffi;
pub mod clock;
pub mod cpu;
pub mod cpu_frequency;
pub mod cpu_graph;
pub mod cpu_usage;
pub mod custom;
pub mod custom_graph;
pub mod disk;
pub mod dwl;
pub mod ext;
pub mod gamemode;
pub mod gps;
pub mod hyprland;
pub mod idle_inhibitor;
pub mod image;
pub mod inhibitor;
pub mod jack;
pub mod keyboard_state;
pub mod load;
pub mod mango;
pub mod memory;
pub mod mpd;
pub mod mpris;
pub mod network;
pub mod niri;
pub mod power_profiles_daemon;
pub mod privacy;
pub mod pulseaudio;
pub mod pulseaudio_slider;
pub mod river;
pub mod simpleclock;
pub mod sndio;
pub mod sni;
pub mod sway;
pub mod systemd_failed_units;
pub mod temperature;
pub mod tz;
pub mod umbriel;
pub mod upower;
pub mod user;
pub mod wayfire;
pub mod wireplumber;
pub mod wlr;
pub mod wwan;

pub use crate::a_module::IModule;

/// `SleeperThread` periodic `dp.emit(); sleep_for(interval_);`, matching the
/// upstream construction-started `thread_`. We start it in `new`.
pub(crate) fn start_periodic(
    label_base: &crate::a_label::ALabel,
) -> crate::util::sleeper_thread::SleeperThread {
    let mut thread = crate::util::sleeper_thread::SleeperThread::new();
    let dp = label_base.base.dp.clone();
    let interval = label_base.interval.max(std::time::Duration::from_millis(1));
    let handle = thread.handle();
    thread.set(move || {
        dp.emit();
        handle.sleep_for(interval);
    });
    thread
}
