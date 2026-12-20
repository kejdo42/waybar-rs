// util/mod.rs — utilities (mirrors include/util).

pub mod audio_backend;
pub mod backend_common;
pub mod backlight_backend;
pub mod backlight_brightness;
pub mod cancel_safe_sink;
pub mod child_reaper;
pub mod clara;
pub mod coalescing_dispatcher;
pub mod command;
pub mod command_line_stream;
pub mod css_class;
pub mod css_reload_helper;
pub mod date;
pub mod enum_;
pub mod fit_label;
pub mod format;
pub mod geoclue_backend;
pub mod gtk_icon;
pub mod hex_checker;
pub mod hosts_check;
pub mod icon_loader;
pub mod json;
pub mod kill_signal;
pub mod module_registry;
pub mod netlink;
pub mod pipewire;
pub mod portal;
pub mod prepare_for_sleep;
pub mod regex_collection;
pub mod regex_input;
pub mod rewrite_string;
pub mod rfkill;
pub mod safe_signal;
pub mod sanitize_str;
pub mod scope_guard;
pub mod scoped_fd;
pub mod sleeper_thread;
pub mod string;
pub mod tooltip;
pub mod transform_8bit_to_rgba;
pub mod udev_deleter;
pub mod ustring_clen;
pub mod utf8_string;
pub mod window_registry;
pub mod x11_clipboard;

/// Removes a GLib source without panicking when it has already fired or been
/// removed. `glib::SourceId::remove` treats a missing id as a programmer error
/// and unwraps, which is fatal for one-shot timers whose id is kept for later
/// cleanup (for example tooltip timers and cursor retries).
pub fn remove_source(id: glib::SourceId) {
    // SAFETY: `g_source_remove` accepts any source id; it returns false for
    // an unknown/already-removed id, which we intentionally ignore.
    unsafe {
        let _ = glib::ffi::g_source_remove(id.as_raw());
    }
}
