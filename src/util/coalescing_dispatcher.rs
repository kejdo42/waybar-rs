// coalescing_dispatcher.hpp — at most one notification in flight.

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

type Slot = Arc<dyn Fn() + Send + Sync>;

#[derive(Clone)]
pub struct CoalescingDispatcher {
    pending: Arc<AtomicBool>,
    slots: Arc<Mutex<Vec<Slot>>>,
}

impl CoalescingDispatcher {
    /// A dispatcher created pending ignores `emit()` until `dispatch_pending()`.
    pub fn new(pending: bool) -> Self {
        Self {
            pending: Arc::new(AtomicBool::new(pending)),
            slots: Arc::new(Mutex::new(Vec::new())),
        }
    }

    pub fn emit(&self) {
        if !self.pending.swap(true, Ordering::SeqCst) {
            self.schedule();
        }
    }

    /// Runs the slots on the calling (main) thread if an emit is pending.
    pub fn dispatch_pending(&self) {
        if self.pending.swap(false, Ordering::SeqCst) {
            let slots = self.slots.lock().unwrap().clone();
            for slot in slots {
                run_slot(&slot);
            }
        }
    }

    fn schedule(&self) {
        let pending = Arc::clone(&self.pending);
        let slots = Arc::clone(&self.slots);
        // Always defer to the main loop (like Glib::Dispatcher's pipe): calling
        // `MainContext::invoke` from the main thread runs the slot synchronously,
        // which re-enters a module's `RefCell` while its update/event handler is
        // still borrowed.
        glib::idle_add_once(move || {
            // Reset before running, so an emit() from a slot schedules another run.
            if pending.swap(false, Ordering::SeqCst) {
                let list = slots.lock().unwrap().clone();
                for slot in list {
                    run_slot(&slot);
                }
            }
        });
    }

    pub fn connect<F>(&self, slot: F)
    where
        F: Fn() + Send + Sync + 'static,
    {
        self.slots.lock().unwrap().push(Arc::new(slot));
    }
}

impl Default for CoalescingDispatcher {
    fn default() -> Self {
        Self::new(false)
    }
}

/// Runs a module callback without letting a panic escape into the C/GLib main
/// loop (which cannot unwind) and abort the whole bar. A failing module logs an
/// error and the remaining modules/timers keep working.
fn run_slot(slot: &Slot) {
    let result = catch_unwind(AssertUnwindSafe(|| slot()));
    if let Err(payload) = result {
        let message = if let Some(text) = payload.downcast_ref::<&str>() {
            (*text).to_string()
        } else if let Some(text) = payload.downcast_ref::<String>() {
            text.clone()
        } else {
            "unknown panic".to_string()
        };
        log::error!("module update panicked: {message}");
    }
}
