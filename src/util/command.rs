// command.hpp — run shell commands, bounded output, child lifecycle.

use std::io::{BufRead, BufReader, Read};
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};

pub const K_EXEC_FAILURE_EXIT_CODE: i32 = 127;
pub const K_MAX_OUTPUT_SIZE: usize = 256 * 1024;

#[derive(Debug, Clone)]
pub struct Res {
    pub exit_code: i32,
    pub out: String,
}

pub fn truncate_output(output: &mut String) {
    if output.len() > K_MAX_OUTPUT_SIZE {
        log::warn!("Command output truncated to {} bytes", K_MAX_OUTPUT_SIZE);
        output.truncate(K_MAX_OUTPUT_SIZE);
    }
}

fn base_command(cmd: &str, output_name: &str) -> Command {
    let mut command = Command::new("/bin/sh");
    command.arg("-c").arg(cmd);
    if !output_name.is_empty() {
        command.env("WAYBAR_OUTPUT_NAME", output_name);
    }
    // SAFETY: the closure runs in the forked child before exec and only calls
    // async-signal-safe libc functions.
    unsafe {
        command.pre_exec(child_setup);
    }
    command
}

#[cfg(target_os = "linux")]
fn child_setup() -> std::io::Result<()> {
    // SAFETY: `prctl(PR_SET_PDEATHSIG)` is async-signal-safe and takes a
    // constant signal number.
    unsafe {
        let _ = libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
    }
    // SAFETY: `setpgid(0, 0)` is async-signal-safe and puts the child in its
    // own process group.
    unsafe {
        let _ = libc::setpgid(0, 0);
    }
    // SAFETY: `close_range` with these constants is async-signal-safe and only
    // marks descriptors >= 3 close-on-exec, not closing them here.
    unsafe {
        let _ = libc::syscall(
            libc::SYS_close_range,
            3u32,
            u32::MAX,
            libc::CLOSE_RANGE_CLOEXEC,
        );
    }
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn child_setup() -> std::io::Result<()> {
    Ok(())
}

/// Spawn with stdout piped; used by `exec` and the line stream.
pub(crate) fn spawn_piped(cmd: &str, output_name: &str) -> std::io::Result<Child> {
    base_command(cmd, output_name)
        .stdout(Stdio::piped())
        .spawn()
}

/// Child command used by `LineStream` (stdout is piped by the caller).
pub(crate) fn line_stream_command(cmd: &str, output_name: &str) -> Command {
    base_command(cmd, output_name)
}

fn read_bounded<R: Read>(reader: R) -> String {
    let mut buf = BufReader::new(reader);
    let mut output = String::new();
    let mut line = Vec::new();
    loop {
        line.clear();
        match buf.read_until(b'\n', &mut line) {
            Ok(0) => break,
            Ok(_) => {
                if output.len() <= K_MAX_OUTPUT_SIZE {
                    output.push_str(&String::from_utf8_lossy(&line));
                }
            }
            Err(e) => {
                log::error!("Error reading command output: {e}");
                break;
            }
        }
    }
    if output.ends_with('\n') {
        output.pop();
    }
    truncate_output(&mut output);
    output
}

pub fn exec(cmd: &str, output_name: &str) -> Res {
    if cmd.is_empty() {
        return Res {
            exit_code: -1,
            out: String::new(),
        };
    }
    let mut child = match spawn_piped(cmd, output_name) {
        Ok(c) => c,
        Err(e) => {
            log::error!("Unable to exec cmd {cmd}, error {e}");
            return Res {
                exit_code: -1,
                out: String::new(),
            };
        }
    };
    let out = match child.stdout.take() {
        Some(stdout) => read_bounded(stdout),
        None => String::new(),
    };
    let status = child.wait();
    let exit_code = match status {
        Ok(s) => s.code().unwrap_or(K_EXEC_FAILURE_EXIT_CODE),
        Err(e) => {
            log::debug!("waitpid failed: {e}");
            -1
        }
    };
    log::debug!("Cmd exited with code {exit_code}");
    Res { exit_code, out }
}

pub fn exec_no_read(cmd: &str) -> Res {
    if cmd.is_empty() {
        return Res {
            exit_code: -1,
            out: String::new(),
        };
    }
    let mut command = base_command(cmd, "");
    command.stdout(Stdio::null());
    match command.spawn() {
        Ok(mut child) => {
            let code = child
                .wait()
                .ok()
                .and_then(|s| s.code())
                .unwrap_or(K_EXEC_FAILURE_EXIT_CODE);
            Res {
                exit_code: code,
                out: String::new(),
            }
        }
        Err(e) => {
            log::error!("Unable to exec cmd {cmd}, error {e}");
            Res {
                exit_code: -1,
                out: String::new(),
            }
        }
    }
}

/// Fire-and-forget child; returns the pid. A detached waiter reaps it so no
/// zombie is left behind (upstream keeps a SIGCHLD reap list).
pub fn fork_exec(cmd: &str, output_name: &str) -> i32 {
    if cmd.is_empty() {
        return -1;
    }
    let mut command = base_command(cmd, output_name);
    command.stdout(Stdio::null()).stderr(Stdio::null());
    match command.spawn() {
        Ok(child) => {
            let pid = child.id() as i32;
            std::thread::spawn(move || {
                let mut child = child;
                let _ = child.wait();
            });
            crate::util::child_reaper::add(pid);
            log::debug!("Added child to reap list: {pid}");
            pid
        }
        Err(e) => {
            log::error!("Unable to exec cmd {cmd}, error {e}");
            -1
        }
    }
}

pub fn fork_exec_named(cmd: &str) -> i32 {
    fork_exec(cmd, "")
}
