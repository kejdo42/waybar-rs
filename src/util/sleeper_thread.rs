// sleeper_thread.hpp — restartable worker thread with interruptible sleeps.
//
// Upstream stops workers with pthread_cancel(). Rust has no safe thread
// cancellation, so `stop()` sets both flags and wakes the condition variable;
// callbacks must periodically call `sleep*` (as all Waybar modules do) and
// return. `Drop` joins the worker.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Kept for parity with the C++ cancellation guard. Rust never cancels threads,
/// so this is a zero-sized no-op.
pub struct CancellationGuard;

impl CancellationGuard {
    pub fn new() -> Self {
        Self
    }
}

impl Default for CancellationGuard {
    fn default() -> Self {
        Self::new()
    }
}

struct Inner {
    paused: bool,
}

pub struct SleeperState {
    inner: Mutex<Inner>,
    condvar: Condvar,
    do_run: AtomicBool,
    signal: AtomicBool,
}

impl SleeperState {
    fn new() -> Self {
        Self {
            inner: Mutex::new(Inner { paused: false }),
            condvar: Condvar::new(),
            do_run: AtomicBool::new(true),
            signal: AtomicBool::new(false),
        }
    }
}

#[derive(Clone)]
pub struct SleeperHandle {
    state: Arc<SleeperState>,
}

impl SleeperHandle {
    pub fn is_running(&self) -> bool {
        self.state.do_run.load(Ordering::Relaxed)
    }

    /// Wait until signalled or stopped.
    pub fn sleep(&self) {
        let mut inner = self.state.inner.lock().unwrap();
        while self.state.do_run.load(Ordering::Relaxed)
            && !self.state.signal.load(Ordering::Relaxed)
        {
            inner = self.state.condvar.wait(inner).unwrap();
        }
    }

    /// Wait for `dur`, but return early when signalled, stopped, or paused.
    pub fn sleep_for(&self, dur: Duration) -> bool {
        let mut inner = self.state.inner.lock().unwrap();

        while inner.paused
            && !self.state.signal.load(Ordering::Relaxed)
            && self.state.do_run.load(Ordering::Relaxed)
        {
            inner = self.state.condvar.wait(inner).unwrap();
        }

        // Upstream caps `wait_end` at `steady_clock::time_point::max()`;
        // `interval: "once"` maps to `Duration::MAX` and must not overflow
        // `Instant::now() + dur`.
        let deadline = Instant::now().checked_add(dur);
        loop {
            if self.state.signal.load(Ordering::Relaxed)
                || !self.state.do_run.load(Ordering::Relaxed)
            {
                return true;
            }
            let Some(deadline) = deadline else {
                // Effectively infinite wait; wake on signal, stop, or pause
                // (pause only matters when a long sleep is interrupted).
                inner = self.state.condvar.wait(inner).unwrap();
                continue;
            };
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            let (guard, timeout) = self
                .state
                .condvar
                .wait_timeout(inner, deadline - now)
                .unwrap();
            inner = guard;
            if timeout.timed_out() {
                return self.state.signal.load(Ordering::Relaxed)
                    || !self.state.do_run.load(Ordering::Relaxed);
            }
        }
    }

    pub fn wake_up(&self) {
        {
            let _inner = self.state.inner.lock().unwrap();
            self.state.signal.store(true, Ordering::Relaxed);
        }
        self.state.condvar.notify_all();
    }
}

pub struct SleeperThread {
    state: Arc<SleeperState>,
    thread: Option<JoinHandle<()>>,
}

impl SleeperThread {
    pub fn new() -> Self {
        Self {
            state: Arc::new(SleeperState::new()),
            thread: None,
        }
    }

    pub fn handle(&self) -> SleeperHandle {
        SleeperHandle {
            state: Arc::clone(&self.state),
        }
    }

    pub fn is_running(&self) -> bool {
        self.state.do_run.load(Ordering::Relaxed)
    }

    /// Start (or restart) the worker. The callback is called in a loop until
    /// `stop()`; it is responsible for calling `handle.sleep*`.
    pub fn set<F>(&mut self, mut func: F)
    where
        F: FnMut() + Send + 'static,
    {
        if let Some(handle) = self.thread.take() {
            self.stop_state();
            let _ = handle.join();
        }

        {
            let _inner = self.state.inner.lock().unwrap();
            self.state.do_run.store(true, Ordering::Relaxed);
            self.state.signal.store(false, Ordering::Relaxed);
        }

        let state = Arc::clone(&self.state);
        self.thread = Some(std::thread::spawn(move || {
            while state.do_run.load(Ordering::Relaxed) {
                state.signal.store(false, Ordering::Relaxed);
                func();
            }
        }));
    }

    fn stop_state(&self) {
        {
            let _inner = self.state.inner.lock().unwrap();
            self.state.signal.store(true, Ordering::Relaxed);
            self.state.do_run.store(false, Ordering::Relaxed);
        }
        self.state.condvar.notify_all();
    }

    pub fn join(&mut self) {
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }

    pub fn stop(&mut self) {
        self.stop_state();
    }

    pub fn pause(&mut self) {
        let mut inner = self.state.inner.lock().unwrap();
        inner.paused = true;
    }

    pub fn resume(&mut self) {
        {
            let mut inner = self.state.inner.lock().unwrap();
            inner.paused = false;
        }
        self.state.condvar.notify_all();
    }
}

impl Default for SleeperThread {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for SleeperThread {
    fn drop(&mut self) {
        self.stop_state();
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    #[test]
    fn sleep_for_duration_max_wakes_without_overflow() {
        let thread = SleeperThread::new();
        let handle = thread.handle();
        let worker = handle.clone();
        let (tx, rx) = mpsc::channel();
        let join = std::thread::spawn(move || {
            tx.send(worker.sleep_for(Duration::MAX)).unwrap();
        });
        std::thread::sleep(Duration::from_millis(20));
        assert!(
            rx.try_recv().is_err(),
            "Duration::MAX sleep must still be waiting"
        );
        handle.wake_up();
        let woken = rx
            .recv_timeout(Duration::from_millis(500))
            .expect("wake_up must interrupt a Duration::MAX sleep");
        assert!(woken, "wake_up returns true for an interrupted wait");
        join.join().unwrap();
    }

    #[test]
    fn sleep_for_duration_max_stops() {
        let mut thread = SleeperThread::new();
        let worker = thread.handle();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            tx.send(worker.sleep_for(Duration::MAX)).unwrap();
        });
        std::thread::sleep(Duration::from_millis(20));
        thread.stop();
        let stopped = rx
            .recv_timeout(Duration::from_millis(500))
            .expect("stop must interrupt a Duration::MAX sleep");
        assert!(stopped);
    }
}
