// child_reaper — upstream global `reap` list + `forgetReapedChildren`.
//
// `command::fork_exec` children are added here. SIGCHLD handling calls
// `reap_all` on the main thread; modules prune their own `pid_children` with
// `forget_reaped_children` before forking or acting on a child.

use std::sync::Mutex;

static REAP: Mutex<Vec<i32>> = Mutex::new(Vec::new());

/// Registers a child pid, mirroring upstream `command::abandon`.
pub fn add(pid: i32) {
    if pid > 0 {
        if let Ok(mut reap) = REAP.lock() {
            reap.push(pid);
        }
    }
}

/// Reaps all registered children without blocking. Returns pids that were
/// reaped (or that are already gone), which modules can forget.
pub fn reap_all() -> Vec<i32> {
    let mut done = Vec::new();
    let Ok(mut reap) = REAP.lock() else {
        return done;
    };
    reap.retain(|pid| {
        // SAFETY: `waitpid` with a positive pid and `WNOHANG` is safe; a
        // null status pointer is valid because we do not inspect the status.
        let result = unsafe { libc::waitpid(*pid, std::ptr::null_mut(), libc::WNOHANG) };
        if result == *pid {
            done.push(*pid);
            false
        } else if result == -1
            && std::io::Error::last_os_error().raw_os_error() == Some(libc::ECHILD)
        {
            done.push(*pid);
            false
        } else {
            true
        }
    });
    done
}

/// Drops module-owned pids that have already been reaped.
pub fn forget_reaped_children(pids: &mut Vec<i32>) {
    let Ok(reap) = REAP.lock() else {
        return;
    };
    pids.retain(|pid| reap.contains(pid));
}
