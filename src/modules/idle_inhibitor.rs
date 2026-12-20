// idle_inhibitor.cpp / idle_inhibitor.hpp — idle inhibition.
//
// Upstream uses Wayland `zwp_idle_inhibit_manager_v1` / `ext_idle_notifier_v1`.
// On the X11 target we use logind's `Inhibit("idle")` lock (the same D-Bus
// path already used by `inhibitor`), which is the X11-compatible equivalent:
// it keeps the session awake and exposes the same `{status}` / classes /
// activation lifecycle. `timeout` (minutes), `timeout-step` (minutes,
// default 10), `dynamic-timeouts`/`dynamic-timeout` and `wait-for-activity`
// are driven by main-loop timers plus module activity, following
// `idle_inhibitor.cpp`.

use std::cell::RefCell;
use std::os::fd::RawFd;
use std::rc::Weak;
use std::time::{Duration, Instant};

use crate::a_label::ALabel;
use crate::a_module::{AModuleBase, IModule, ModuleEvent};
use crate::util::format::{format as format_args, ArgStore};

use super::inhibitor::{dbus, get_locks};

/// `timeout_step` default from `idle_inhibitor.cpp`.
const DEFAULT_TIMEOUT_STEP_MINUTES: f64 = 10.0;
/// Upstream re-checks the countdown once per minute.
const TIMEOUT_TICK: Duration = Duration::from_secs(60);

pub struct IdleInhibitor {
    pub label_base: ALabel,
    dbus_: Option<gio::DBusConnection>,
    handle_: RawFd,
    activated: bool,
    /// Documented in minutes.
    timeout: f64,
    initial_timeout: f64,
    /// Documented in minutes.
    timeout_step: f64,
    dynamic_timeouts: bool,
    wait_for_activity: bool,
    signal_number: Option<i32>,
    deactivation_at: Option<Instant>,
    timeout_source: Option<glib::SourceId>,
    weak_self: Option<Weak<RefCell<Box<dyn IModule>>>>,
}

/// Config subset that can be tested without GTK or D-Bus.
pub(crate) struct IdleConfig {
    pub timeout: f64,
    pub timeout_step: f64,
    pub dynamic_timeouts: bool,
    pub wait_for_activity: bool,
}

pub(crate) fn parse_config(config: &serde_json::Value) -> IdleConfig {
    let legacy = |key: &str| config.get(key).and_then(|v| v.as_bool()).unwrap_or(false);
    IdleConfig {
        timeout: config
            .get("timeout")
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0)
            .max(0.0),
        timeout_step: config
            .get("timeout-step")
            .and_then(|v| v.as_f64())
            .unwrap_or(DEFAULT_TIMEOUT_STEP_MINUTES),
        // Documented plural plus the legacy singular alias.
        dynamic_timeouts: legacy("dynamic-timeouts") || legacy("dynamic-timeout"),
        wait_for_activity: legacy("wait-for-activity"),
    }
}

impl IdleInhibitor {
    pub fn new(id: &str, config: &serde_json::Value) -> Self {
        let label_base = ALabel::new(
            config,
            "idle_inhibitor",
            id,
            "{status}",
            1,
            false,
            true,
            true,
        );

        let parsed = parse_config(config);
        let timeout = parsed.timeout;
        let timeout_step = parsed.timeout_step;
        let dynamic_timeouts = parsed.dynamic_timeouts;
        let wait_for_activity = parsed.wait_for_activity;
        let signal_number = config
            .get("signal")
            .and_then(|v| v.as_i64())
            .map(|n| n as i32);

        let mut module = Self {
            label_base,
            dbus_: dbus(),
            handle_: -1,
            activated: false,
            timeout,
            initial_timeout: timeout,
            timeout_step,
            dynamic_timeouts,
            wait_for_activity,
            signal_number,
            deactivation_at: None,
            timeout_source: None,
            weak_self: None,
        };

        if config
            .get("start-activated")
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
        {
            module.activate();
        }
        module
    }

    pub fn activated(&self) -> bool {
        self.activated
    }

    fn activate(&mut self) {
        if self.activated {
            return;
        }
        if self.dbus_.is_none() {
            self.dbus_ = dbus();
        }
        self.handle_ = match &self.dbus_ {
            Some(bus) if !bus.is_closed() => get_locks(bus, "idle"),
            _ => -1,
        };
        self.activated = self.handle_ != -1;
        if !self.activated {
            log::error!("cannot get idle inhibitor lock");
        } else {
            // `toggleStatus`: `deactivationTime = time(nullptr) + timeout * 60`.
            self.reset_deadline();
            self.install_timeout();
        }
        self.label_base.base.dp.emit();
    }

    fn deactivate(&mut self) {
        if self.handle_ != -1 {
            // SAFETY: `handle_` is an owned duplicate from `UnixFDList::get`.
            unsafe {
                libc::close(self.handle_);
            }
            self.handle_ = -1;
        }
        self.activated = false;
        self.deactivation_at = None;
        if let Some(source) = self.timeout_source.take() {
            crate::util::remove_source(source);
        }
        self.label_base.base.dp.emit();
    }

    /// Sets `deactivation_at` from the current `timeout` when one is running.
    fn reset_deadline(&mut self) {
        self.deactivation_at = (self.timeout > 0.0)
            .then(|| Instant::now() + Duration::from_secs_f64(self.timeout * 60.0));
    }

    fn install_timeout(&mut self) {
        if let Some(source) = self.timeout_source.take() {
            crate::util::remove_source(source);
        }
        let Some(weak) = self.weak_self.clone() else {
            return;
        };
        if !self.activated || self.timeout <= 0.0 {
            return;
        }
        let deadline = self
            .deactivation_at
            .unwrap_or_else(|| Instant::now() + Duration::from_secs_f64(self.timeout * 60.0));
        self.deactivation_at = Some(deadline);
        let remaining = deadline.saturating_duration_since(Instant::now());
        let delay = remaining.min(TIMEOUT_TICK).max(Duration::from_millis(1));
        self.timeout_source = Some(glib::timeout_add_local_once(delay, move || {
            if let Some(module) = weak.upgrade() {
                module.borrow_mut().idle_timeout();
            }
        }));
    }

    fn timeout_tick(&mut self) {
        let Some(deadline) = self.deactivation_at else {
            return;
        };
        if Instant::now() >= deadline {
            log::debug!("deactivating idle_inhibitor by timeout");
            self.deactivate();
        } else {
            // Keep `{timeleft}` fresh once per minute, as upstream's timer does.
            self.label_base.base.dp.emit();
            self.install_timeout();
        }
    }

    fn time_left_minutes(&self) -> i64 {
        match self.deactivation_at {
            Some(deadline) => deadline
                .saturating_duration_since(Instant::now())
                .as_secs()
                .div_euclid(60) as i64,
            None => 0,
        }
    }

    /// Activity on the bar only resets the timer for `wait-for-activity`.
    fn activity(&mut self) {
        if self.wait_for_activity && self.activated {
            self.reset_deadline();
            self.install_timeout();
        }
    }

    pub fn handle_toggle(&mut self, event: ModuleEvent) -> bool {
        let mut handled = false;
        if self.dynamic_timeouts {
            match event.button {
                1 => {
                    // `toggleStatus(1)`: force activate.
                    self.activate();
                    handled = true;
                }
                3 => {
                    // `toggleStatus(0)`: force deactivate.
                    self.deactivate();
                    handled = true;
                }
                2 => {
                    // Reset the timeout to the configured value.
                    self.timeout = self.initial_timeout;
                    self.deactivate();
                    handled = true;
                }
                4 | 5 => {
                    let step = if event.button == 4 {
                        self.timeout_step
                    } else {
                        -self.timeout_step
                    };
                    self.timeout = (self.timeout + step).max(0.0);
                    self.deactivate();
                    handled = true;
                }
                _ => {}
            }
        } else if event.button == 1 {
            if self.activated {
                self.deactivate();
            } else {
                self.activate();
            }
            handled = true;
        }
        // Still run the configured `on-click-*` / `on-scroll-*` command.
        self.label_base.handle_toggle(event) || handled
    }

    pub fn update_inner(&mut self) {
        let status = if self.activated {
            "activated"
        } else {
            "deactivated"
        };
        let remove = if self.activated {
            "deactivated"
        } else {
            "activated"
        };
        self.label_base.label.remove_css_class(remove);
        self.label_base.label.add_css_class(status);

        let mut args = ArgStore::new();
        args.add("status", status);
        args.add("timeout", self.timeout as f32);
        args.add("timeleft", self.time_left_minutes());
        args.add("icon", self.label_base.get_icon(0, status, 0));
        let rendered = format_args(&self.label_base.format, &args);
        self.label_base.label.set_markup(&rendered);

        if self.label_base.base.tooltip_enabled() {
            let key = if self.activated {
                "tooltip-format-activated"
            } else {
                "tooltip-format-deactivated"
            };
            // `resolveTooltipFormat("{status}", state)`: per-state key, then
            // `tooltip-format`, then `{status}`.
            let template = self
                .label_base
                .base
                .config
                .get(key)
                .and_then(|v| v.as_str())
                .or_else(|| {
                    self.label_base
                        .base
                        .config
                        .get("tooltip-format")
                        .and_then(|v| v.as_str())
                })
                .unwrap_or("{status}");
            let tooltip = format_args(template, &args);
            self.label_base.set_tooltip_markup(&tooltip);
        }
        self.label_base.base.update();
    }

    pub fn refresh(&mut self, signum: i32) {
        if self
            .signal_number
            .is_some_and(|offset| signum == libc::SIGRTMIN() + offset)
        {
            // `refresh()` calls `toggleStatus()` without forcing a state.
            if self.activated {
                self.deactivate();
            } else {
                self.activate();
            }
        }
    }
}

impl IModule for IdleInhibitor {
    fn base(&self) -> &AModuleBase {
        &self.label_base.base
    }
    fn base_mut(&mut self) -> &mut AModuleBase {
        &mut self.label_base.base
    }

    fn post_attach(&mut self, weak: Weak<RefCell<Box<dyn IModule>>>) {
        self.weak_self = Some(weak);
        self.install_timeout();
    }

    fn idle_timeout(&mut self) {
        IdleInhibitor::timeout_tick(self);
    }

    fn update(&mut self) {
        self.update_inner();
    }

    fn widget(&self) -> &crate::ui::Widget {
        self.label_base.base.event_box.as_ref()
    }

    fn do_action(&mut self, name: &str) {
        match name {
            "activate" => self.activate(),
            "deactivate" => self.deactivate(),
            "toggle" => {
                if self.activated {
                    self.deactivate();
                } else {
                    self.activate();
                }
            }
            _ => {}
        }
    }

    fn handle_toggle(&mut self, event: ModuleEvent) -> bool {
        IdleInhibitor::handle_toggle(self, event)
    }

    fn handle_scroll(&mut self, dx: f64, dy: f64, smooth: bool) -> bool {
        if !self.dynamic_timeouts {
            return self.dispatch_base_scroll(dx, dy, smooth);
        }
        let dir = self.label_base.base.get_scroll_dir(dx, dy, smooth);
        if dir == crate::a_module::ScrollDir::None {
            return true;
        }
        self.deactivate();
        let step = if dir == crate::a_module::ScrollDir::Up {
            self.timeout_step
        } else {
            -self.timeout_step
        };
        self.timeout = (self.timeout + step).max(0.0);
        self.reset_deadline();
        self.dispatch_base_scroll(dx, dy, smooth)
    }

    fn handle_mouse_enter(&mut self) {
        self.activity();
        self.label_base.base.handle_mouse_enter();
    }

    fn refresh(&mut self, signum: i32) {
        IdleInhibitor::refresh(self, signum);
    }
}

impl Drop for IdleInhibitor {
    fn drop(&mut self) {
        if let Some(source) = self.timeout_source.take() {
            crate::util::remove_source(source);
        }
        if self.handle_ != -1 {
            // SAFETY: owned duplicate descriptor from `UnixFDList::get`.
            unsafe {
                libc::close(self.handle_);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timeout_is_minutes_and_step_defaults_to_ten() {
        let parsed = parse_config(&serde_json::json!({ "timeout": 30 }));
        assert_eq!(parsed.timeout, 30.0);
        assert_eq!(parsed.timeout_step, DEFAULT_TIMEOUT_STEP_MINUTES);
        assert!(!parsed.dynamic_timeouts);
    }

    #[test]
    fn dynamic_timeout_aliases_are_accepted() {
        let single = parse_config(&serde_json::json!({ "dynamic-timeout": true, "timeout": 5 }));
        assert!(single.dynamic_timeouts);
        let plural = parse_config(&serde_json::json!({ "dynamic-timeouts": true, "timeout": 5 }));
        assert!(plural.dynamic_timeouts);
    }

    #[test]
    fn fractional_timeout_and_custom_step() {
        let parsed = parse_config(&serde_json::json!({
            "timeout": 2.5,
            "timeout-step": 0.5
        }));
        assert!((parsed.timeout - 2.5).abs() < f64::EPSILON);
        assert!((parsed.timeout_step - 0.5).abs() < f64::EPSILON);
    }
}
