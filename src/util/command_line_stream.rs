// command_line_stream.cpp — long-running command, line by line.

use std::io::{BufRead, BufReader};
use std::process::{Child, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;

use crate::util::command::truncate_output;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

pub struct LineStream {
    child: Arc<Mutex<Option<Child>>>,
    running: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl LineStream {
    pub fn new() -> Self {
        Self {
            child: Arc::new(Mutex::new(None)),
            running: Arc::new(AtomicBool::new(false)),
            thread: None,
        }
    }

    /// Start `cmd`, delivering complete lines (without `\n`/trailing `\r`) and
    /// the exit code. Previous process, if any, is stopped first.
    ///
    /// Returns `false` when the process could not be spawned, matching the
    /// `Glib::SpawnError` path in upstream `LineStream::start`.
    pub fn start<F, G>(&mut self, cmd: &str, output_name: &str, on_output: F, on_exit: G) -> bool
    where
        F: Fn(String) + Send + 'static,
        G: FnOnce(i32) + Send + 'static,
    {
        self.stop();

        let mut command = crate::util::command::line_stream_command(cmd, output_name);
        command.stdout(Stdio::piped()).stderr(Stdio::inherit());
        let mut child = match command.spawn() {
            Ok(c) => c,
            Err(e) => {
                log::error!("Unable to exec cmd {cmd}, error {e}");
                return false;
            }
        };

        let stdout = match child.stdout.take() {
            Some(s) => s,
            None => {
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
        };
        let child_slot = Arc::new(Mutex::new(Some(child)));
        self.child = Arc::clone(&child_slot);
        self.running.store(true, Ordering::SeqCst);

        let running = Arc::clone(&self.running);
        self.thread = Some(std::thread::spawn(move || {
            let reader = BufReader::new(stdout);
            for line in reader.lines() {
                let active = running.load(Ordering::SeqCst);
                match line {
                    Ok(mut line) => {
                        if !active {
                            continue;
                        }
                        if line.ends_with('\r') {
                            line.pop();
                        }
                        truncate_output(&mut line);
                        on_output(line);
                    }
                    Err(e) => {
                        log::error!("Error reading command output: {e}");
                        break;
                    }
                }
            }
            let was_running = running.swap(false, Ordering::SeqCst);
            // Always reap the child here so `stop()` can rely on this thread
            // finishing only after the process is gone.
            let child = lock(&child_slot).take();
            let exit_code = match child {
                Some(mut child) => child
                    .wait()
                    .ok()
                    .and_then(|status| status.code())
                    .unwrap_or(-1),
                None => 0,
            };
            if was_running {
                on_exit(exit_code);
            }
        }));
        true
    }

    pub fn stop(&mut self) {
        self.running.store(false, Ordering::SeqCst);
        let pid = {
            let guard = lock(&self.child);
            guard
                .as_ref()
                .map(|child| child.id() as libc::pid_t)
                .unwrap_or(0)
        };
        if pid > 0 {
            // The child runs in its own process group (see `child_setup`).
            // Close-grained group termination matches upstream LineStream:
            // SIGTERM first, then SIGKILL after a short grace period.
            // SAFETY: `-pid` addresses the process group created for our own
            // child by `setpgid(0, 0)` in `child_setup`.
            let _ = unsafe { libc::kill(-pid, libc::SIGTERM) };
            let deadline = std::time::Instant::now() + std::time::Duration::from_millis(1000);
            let mut exited = false;
            while std::time::Instant::now() < deadline {
                if self
                    .thread
                    .as_ref()
                    .is_some_and(std::thread::JoinHandle::is_finished)
                {
                    exited = true;
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            if !exited {
                log::warn!("Cmd {pid} is still running after SIGTERM, killing it");
                // SAFETY: same process group handle as above; SIGKILL ensures
                // the reader thread cannot stay blocked on stdout forever.
                let _ = unsafe { libc::kill(-pid, libc::SIGKILL) };
            }
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        if let Some(mut child) = lock(&self.child).take() {
            let _ = child.wait();
        }
    }

    pub fn running(&self) -> bool {
        self.running.load(Ordering::SeqCst)
    }

    /// True when no reader thread is active or the last reader has finished
    /// (including its exit callback and child reap).
    pub fn worker_finished(&self) -> bool {
        self.thread
            .as_ref()
            .is_none_or(std::thread::JoinHandle::is_finished)
    }
}

impl Default for LineStream {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for LineStream {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    #[test]
    fn line_stream_streams_lines_and_exit_code() {
        let mut stream = LineStream::new();
        let (tx, rx) = mpsc::channel();
        let (exit_tx, exit_rx) = mpsc::channel();
        assert!(stream.start(
            "printf 'first\\nsecond\\n'",
            "test",
            move |line| {
                let _ = tx.send(line);
            },
            move |code| {
                let _ = exit_tx.send(code);
            },
        ));
        assert_eq!(rx.recv_timeout(Duration::from_secs(3)).unwrap(), "first");
        assert_eq!(rx.recv_timeout(Duration::from_secs(3)).unwrap(), "second");
        assert_eq!(exit_rx.recv_timeout(Duration::from_secs(3)).unwrap(), 0);
        stream.stop();
    }

    #[test]
    fn line_stream_stop_terminates_process_group_quickly() {
        let mut stream = LineStream::new();
        let (tx, rx) = mpsc::channel();
        assert!(stream.start(
            "printf 'line\\n'; sleep 30",
            "test",
            move |line| {
                let _ = tx.send(line);
            },
            |_| {},
        ));
        assert_eq!(rx.recv_timeout(Duration::from_secs(3)).unwrap(), "line");
        let started = std::time::Instant::now();
        stream.stop();
        assert!(started.elapsed() < Duration::from_millis(1500));
        assert!(!stream.running());
    }
}
