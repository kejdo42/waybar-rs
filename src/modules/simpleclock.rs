// simpleclock.cpp / simpleclock.hpp — minute-precision `clock` fallback.

use std::sync::{Arc, Mutex};

use crate::a_label::ALabel;
use crate::a_module::{AModuleBase, IModule, ModuleEvent};
use crate::modules::tz::local_abbreviation;
use crate::util::coalescing_dispatcher::CoalescingDispatcher;
use crate::util::format::{format as format_args, Arg, ArgStore};
use crate::util::sleeper_thread::SleeperThread;

unsafe extern "C" {
    fn tzset();
}

fn tzset_call() {
    // SAFETY: `tzset` has no preconditions.
    unsafe { tzset() }
}

pub struct SimpleClock {
    pub label_base: ALabel,
    thread_: SleeperThread,
}

impl SimpleClock {
    pub fn new(id: &str, config: &serde_json::Value) -> Self {
        let label_base = ALabel::new(config, "clock", id, "{:%H:%M}", 60, false, false, false);
        Self {
            label_base,
            thread_: SleeperThread::new(),
        }
    }

    /// `Clock(...)`. Upstream starts `thread_` in the constructor; we need
    /// shared ownership for the `SleeperThread` callback, so `new_shared`
    /// constructs + starts + returns shared.
    pub fn new_shared(id: &str, config: &serde_json::Value) -> Arc<Mutex<Self>> {
        let shared = Arc::new(Mutex::new(Self::new(id, config)));

        let (dp, interval) = {
            let shared_guard = shared.lock().unwrap_or_else(|e| e.into_inner());
            (
                shared_guard.label_base.base.dp.clone(),
                shared_guard.label_base.interval,
            )
        };

        let interval = interval.max(std::time::Duration::from_millis(1));
        let mut thread = SleeperThread::new();
        let handle = thread.handle();

        thread.set(move || {
            // `dp.emit();`
            dp.emit();
            // `now`; `diff = now.time_since_epoch() % interval_`;
            // `thread_.sleep_for(interval_ - diff);`
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default();
            let diff_ms = (now.as_millis() as u64) % interval.as_millis().max(1) as u64;
            let sleep_for = interval - std::time::Duration::from_millis(diff_ms);
            handle.sleep_for(sleep_for);
        });

        {
            let mut shared_guard = shared.lock().unwrap_or_else(|e| e.into_inner());
            shared_guard.thread_ = thread;
        }
        shared
    }

    pub fn update_inner(&mut self) {
        // `tzset`. Update timezone information.
        // SAFETY: `tzset` has no preconditions; POSIX recommends calling it
        // before local time conversion after timezone changes.
        tzset_call();

        let now_utc = chrono::Utc::now();
        let now = now_utc.with_timezone(&chrono::Local).fixed_offset();
        let abbreviation = local_abbreviation(now_utc.timestamp());
        let mut args = ArgStore::new();
        args.push(Arg::chrono_with_abbreviation(now, abbreviation)); // `updateLabelAndTooltip(format_, format_, localtime);`

        let format = self.label_base.format.clone();
        let rendered = render(&format, &args);

        self.label_base.set_label_markup(&rendered);
        if self.label_base.base.tooltip_enabled() {
            let tooltip_format = self.label_base.base.resolve_tooltip_format(&format, "");
            let rendered_tooltip = render(&tooltip_format, &args);
            self.label_base.set_tooltip_markup(&rendered_tooltip);
        }
        self.label_base.base.update();
    }
}

fn render(template: &str, args: &ArgStore) -> String {
    format_args(template, args)
}

impl IModule for SimpleClock {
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

    fn do_action(&mut self, name: &str) {
        let _ = name;
    }
}

/// `SleeperThread` worker body, matching upstream `thread_ = [this] {...}`.
pub fn sleeper_body(
    dp: CoalescingDispatcher,
    interval: std::time::Duration,
    handle: crate::util::sleeper_thread::SleeperHandle,
) {
    let interval = interval.max(std::time::Duration::from_millis(1));
    loop {
        dp.emit();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default();
        let diff = (now.as_millis() as u64) % interval.as_millis().max(1) as u64;
        let sleep_for = interval - std::time::Duration::from_millis(diff);
        let _ = handle.sleep_for(sleep_for);
        if !handle.is_running() {
            break;
        }
    }
}
