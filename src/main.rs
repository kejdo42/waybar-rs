// main.cpp — CLI, POSIX signals, full reload. X11 GTK4.

use std::io::Read;
use std::os::fd::FromRawFd;
use std::os::unix::net::UnixDatagram;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::Arc;

use clap::Parser;

use waybar::client::Client;
use waybar::util::child_reaper;
use waybar::util::kill_signal::{parse_action, KillSignalAction};
use waybar::util::safe_signal::SafeSignal;

#[derive(Parser, Debug)]
#[command(
    name = "waybar-rs",
    version,
    about = "Waybar-compatible status bar for X11, written in Rust",
    disable_version_flag = true
)]
struct Cli {
    /// Show version.
    #[arg(short = 'v', long = "version")]
    show_version: bool,
    /// Config path.
    #[arg(short = 'c', long = "config", value_name = "config")]
    config: Option<String>,
    /// Style path.
    #[arg(short = 's', long = "style", value_name = "style")]
    style: Option<String>,
    /// `trace|debug|info|warning|error|critical|off`.
    #[arg(
        short = 'l',
        long = "log-level",
        value_name = "trace|debug|info|warning|error|critical|off"
    )]
    log_level: Option<String>,
    /// Bar id.
    #[arg(short = 'b', long = "bar", value_name = "id")]
    bar_id: Option<String>,
}

/// `SIGNALACTION_DEFAULT_SIGUSR1`.
pub const SIGNALACTION_DEFAULT_SIGUSR1: KillSignalAction = KillSignalAction::Toggle;
/// `SIGNALACTION_DEFAULT_SIGUSR2`.
pub const SIGNALACTION_DEFAULT_SIGUSR2: KillSignalAction = KillSignalAction::Reload;

/// Signal pipe write end. The handler only writes an `i32`, so it stays
/// async-signal-safe (upstream `writeSignalToPipe`).
static SIGNAL_PIPE_WRITE: AtomicI32 = AtomicI32::new(-1);

/// One malloc arena avoids per-worker-thread heap fragmentation that glibc
/// otherwise retains after startup lookups (measured ~0.8 MB RSS).
fn limit_allocator_arenas() {
    // glibc `malloc.h`: M_ARENA_MAX = -8.
    const M_ARENA_MAX: libc::c_int = -8;
    // SAFETY: `mallopt` only adjusts allocator tuning before any threads or
    // allocations of size; called as the very first statement of `main`.
    unsafe {
        let _ = libc::mallopt(M_ARENA_MAX, 1);
    }
}

fn errno_pointer() -> *mut libc::c_int {
    // SAFETY: `__errno_location` returns a valid pointer to the calling
    // thread's errno.
    unsafe { libc::__errno_location() }
}

extern "C" fn write_signal_to_pipe(signum: i32) {
    // SAFETY: `errno_pointer` returns a valid pointer to the thread's errno;
    // saving and restoring it keeps the interrupted code's errno intact.
    let saved_errno = unsafe { *errno_pointer() };
    let fd = SIGNAL_PIPE_WRITE.load(Ordering::Relaxed);
    if fd >= 0 {
        let bytes = signum.to_ne_bytes();
        // SAFETY: `fd` is the non-blocking pipe write end created in
        // `catch_signals`; the stack buffer has exactly `size_of::<i32>()`
        // valid bytes. `write` is async-signal-safe.
        unsafe {
            libc::write(fd, bytes.as_ptr().cast(), std::mem::size_of::<i32>());
        }
    }
    // SAFETY: `errno_pointer` returns a valid pointer; restoring errno cannot
    // fail.
    unsafe {
        *errno_pointer() = saved_errno;
    }
}

/// `catchSignals`: self-pipe + `sigaction(SA_RESTART)` for SIGUSR1/2, SIGINT,
/// SIGCHLD and `SIGRTMIN+1..SIGRTMAX`.
fn catch_signals(handler: SafeSignal<i32>) {
    let mut fds = [0i32; 2];
    // SAFETY: `fds` is a valid two-element i32 buffer; `pipe2` writes exactly
    // two file descriptors into it and returns 0 on success.
    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
        log::error!("Failed to create signal pipe");
        return;
    }
    // SAFETY: `fds[1]` is a valid open file descriptor; F_GETFL takes a valid
    // fd.
    let flags = unsafe { libc::fcntl(fds[1], libc::F_GETFL) };
    if flags >= 0 {
        // SAFETY: `fds[1]` is open and `flags | O_NONBLOCK` keeps the existing
        // status flags while making the pipe write end non-blocking.
        unsafe {
            libc::fcntl(fds[1], libc::F_SETFL, flags | libc::O_NONBLOCK);
        }
    }
    SIGNAL_PIPE_WRITE.store(fds[1], Ordering::SeqCst);

    // SAFETY: `std::mem::zeroed` is a valid all-zero `sigaction`.
    let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
    action.sa_sigaction = write_signal_to_pipe as *const () as usize;
    action.sa_flags = libc::SA_RESTART;
    // SAFETY: `action.sa_mask` is a valid, initialized `sigset_t`.
    unsafe {
        libc::sigemptyset(&mut action.sa_mask);
    }

    let install = |signum: libc::c_int| {
        // SAFETY: `action` is fully initialized and `null_mut()` asks not to
        // store the previous disposition.
        unsafe {
            libc::sigaction(signum, &action, std::ptr::null_mut());
        }
    };
    for signum in [libc::SIGUSR1, libc::SIGUSR2, libc::SIGINT, libc::SIGCHLD] {
        install(signum);
    }
    for signum in (libc::SIGRTMIN() + 1)..=libc::SIGRTMAX() {
        install(signum);
    }

    let read_fd = fds[0];
    let handler = handler.clone();
    if let Err(e) = std::thread::Builder::new()
        .name("signal-reader".to_string())
        .spawn(move || {
            // SAFETY: `read_fd` is a valid pipe read end kept open for the
            // lifetime of the process; the buffer is correctly sized.
            let mut file = unsafe { std::fs::File::from_raw_fd(read_fd) };
            loop {
                let mut raw = [0u8; std::mem::size_of::<i32>()];
                match file.read_exact(&mut raw) {
                    Ok(()) => handler.emit(i32::from_ne_bytes(raw)),
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(e) => {
                        log::error!("Signal pipe read failed: {e}");
                        break;
                    }
                }
            }
        })
    {
        log::error!("Failed to start signal reader thread: {e}");
    }
}

/// `handleUserSignal`. `SHOW` / `HIDE` / `TOGGLE` / `RELOAD` / `NOOP`.
pub fn handle_user_signal(action: KillSignalAction, reload: &AtomicBool) -> bool {
    let client = Client::inst();
    let mut client = client.borrow_mut();
    for bar in &mut client.bars {
        match action {
            KillSignalAction::Hide => {
                log::debug!("Hiding bar {}", bar.bar_id);
                bar.hide();
            }
            KillSignalAction::Show => {
                log::debug!("Showing bar {}", bar.bar_id);
                bar.show();
            }
            KillSignalAction::Toggle => {
                log::debug!("Toggling bar {}", bar.bar_id);
                bar.toggle();
            }
            KillSignalAction::Reload => {
                log::info!("Reloading...");
                reload.store(true, Ordering::SeqCst);
                client.reset();
                return true;
            }
            KillSignalAction::Noop => break,
        }
    }
    true
}

/// `killSignalActionFromConfig`. `on-sigusr1` / `on-sigusr2`.
pub fn kill_signal_action_from_config(
    config_value: &serde_json::Value,
    default: KillSignalAction,
) -> KillSignalAction {
    parse_action(config_value, default)
}

/// `handleSignalMainThread`.
fn handle_signal_main_thread(signum: i32, reload: &Arc<AtomicBool>) {
    if signum > libc::SIGRTMIN() && signum <= libc::SIGRTMAX() {
        let client = Client::inst();
        for bar in client.borrow_mut().bars.iter_mut() {
            bar.handle_signal(signum);
        }
        return;
    }

    match signum {
        libc::SIGUSR1 => {
            let client = Client::inst();
            let actions: Vec<KillSignalAction> = client
                .borrow()
                .bars
                .iter()
                .map(|bar| bar.on_sigusr1_action())
                .collect();
            for action in actions {
                if !handle_user_signal(action, reload) {
                    break;
                }
            }
        }
        libc::SIGUSR2 => {
            let client = Client::inst();
            let actions: Vec<KillSignalAction> = client
                .borrow()
                .bars
                .iter()
                .map(|bar| bar.on_sigusr2_action())
                .collect();
            for action in actions {
                if !handle_user_signal(action, reload) {
                    break;
                }
            }
        }
        libc::SIGINT => {
            log::info!("Quitting.");
            reload.store(false, Ordering::SeqCst);
            Client::inst().borrow_mut().reset();
        }
        libc::SIGCHLD => {
            child_reaper::reap_all();
            let client = Client::inst();
            for bar in client.borrow_mut().bars.iter_mut() {
                for module in bar.modules_all.borrow().iter() {
                    waybar::a_module::forget_reaped_children(
                        &mut module.borrow_mut().base_mut().pid_children,
                    );
                }
            }
        }
        _ => log::debug!("not handling signal {signum}"),
    }
}

fn level_filter(level: &str) -> log::LevelFilter {
    match level {
        "trace" => log::LevelFilter::Trace,
        "debug" => log::LevelFilter::Debug,
        "info" => log::LevelFilter::Info,
        "warning" | "warn" => log::LevelFilter::Warn,
        "error" | "critical" => log::LevelFilter::Error,
        "off" => log::LevelFilter::Off,
        _ => log::LevelFilter::Info,
    }
}

fn env_filter(level: &str) -> env_logger::Builder {
    let mut builder = env_logger::Builder::new();
    builder.filter_level(level_filter(level));
    builder
}

/// Parses `JOURNAL_STREAM="device:inode"` (decimal, as systemd exports it).
fn parse_journal_stream(value: &str) -> Option<(u64, u64)> {
    let (device, inode) = value.split_once(':')?;
    Some((device.trim().parse().ok()?, inode.trim().parse().ok()?))
}

/// `(st_dev, st_ino)` of the current stderr.
fn stderr_identity() -> Option<(u64, u64)> {
    // SAFETY: `fstat` only writes into the fully initialized `stat` buffer and
    // `STDERR_FILENO` is always a valid descriptor for the process.
    let mut stat: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: `STDERR_FILENO` is valid and `stat` is a valid writable buffer.
    if unsafe { libc::fstat(libc::STDERR_FILENO, &mut stat) } != 0 {
        return None;
    }
    Some((stat.st_dev as u64, stat.st_ino as u64))
}

const JOURNAL_SOCKET: &str = "/run/systemd/journal/socket";

/// Sends `log` records through the journald native protocol, the same
/// datagrams `sd_journal_send` writes (`MESSAGE`, `PRIORITY`,
/// `SYSLOG_IDENTIFIER`). Upstream swaps spdlog's console sink for
/// `systemd_logger_st("native_journal", "waybar", false)` here.
struct JournaldLogger {
    level: log::LevelFilter,
    socket: UnixDatagram,
}

impl log::Log for JournaldLogger {
    fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
        metadata.level() <= self.level
    }

    fn log(&self, record: &log::Record<'_>) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let priority = match record.level() {
            log::Level::Error => 3,
            log::Level::Warn => 4,
            log::Level::Info => 6,
            log::Level::Debug | log::Level::Trace => 7,
        };
        // Journal fields are newline separated, so newlines inside the message
        // must be escaped as the two characters `\n`.
        let message = record.args().to_string().replace('\n', "\\n");
        let payload =
            format!("PRIORITY={priority}\nSYSLOG_IDENTIFIER=waybar-rs\nMESSAGE={message}\n");
        let _ = self.socket.send_to(payload.as_bytes(), JOURNAL_SOCKET);
    }

    fn flush(&self) {}
}

fn install_journald(level: &str) -> std::io::Result<()> {
    let socket = UnixDatagram::unbound()?;
    let logger = JournaldLogger {
        level: level_filter(level),
        socket,
    };
    let filter = logger.level;
    log::set_boxed_logger(Box::new(logger))
        .map_err(|err| std::io::Error::other(format!("logger already set: {err}")))?;
    log::set_max_level(filter);
    Ok(())
}

/// `logToJournalIfRunAsService`: when systemd started us with
/// `JOURNAL_STREAM` pointing at our stderr, logs go to the journal instead of
/// the console.
fn init_logging(level: &str) {
    let Some(value) = std::env::var_os("JOURNAL_STREAM") else {
        env_filter(level).init();
        log::info!("no JOURNAL_STREAM, logging to console");
        return;
    };
    let value = value.to_string_lossy().into_owned();
    let Some(parsed) = parse_journal_stream(&value) else {
        env_filter(level).init();
        log::warn!("malformed JOURNAL_STREAM (\"{value}\"), logging to console");
        log::info!("JOURNAL_STREAM does not point to stderr, logging to console");
        return;
    };
    match stderr_identity() {
        None => {
            env_filter(level).init();
            log::warn!("unable to check stderr device and inode numbers, logging to console");
        }
        Some(identity) if identity != parsed => {
            env_filter(level).init();
            log::info!("JOURNAL_STREAM does not point to stderr, logging to console");
        }
        Some(_) => {
            if let Err(error) = install_journald(level) {
                env_filter(level).init();
                log::warn!("cannot use journald ({error}), logging to console");
            }
        }
    }
}

/// Set the kernel process name so tools such as `btop`/`top` display
/// `waybar-rs` even when the binary is launched through the compatibility
/// `waybar` wrapper/symlink.
#[cfg(target_os = "linux")]
fn set_process_name() {
    // SAFETY: `PR_SET_NAME` copies at most 16 bytes from a valid static
    // NUL-terminated C string; it has no other preconditions.
    unsafe {
        libc::prctl(
            libc::PR_SET_NAME,
            c"waybar-rs".as_ptr().cast::<libc::c_char>() as libc::c_ulong,
        );
    }
}

#[cfg(not(target_os = "linux"))]
fn set_process_name() {}

fn main() {
    set_process_name();
    limit_allocator_arenas();
    let cli = Cli::parse();

    if cli.show_version {
        println!("waybar-rs v{}", env!("CARGO_PKG_VERSION"));
        return;
    }

    let log_level = cli.log_level.clone().unwrap_or_else(|| "info".to_string());
    init_logging(&log_level);

    let config_opt = cli.config.clone().unwrap_or_default();
    let style_opt = cli.style.clone().unwrap_or_default();
    let bar_id = cli.bar_id.clone().unwrap_or_default();

    let reload = Arc::new(AtomicBool::new(false));
    let signal_handler = SafeSignal::new();
    {
        let reload = Arc::clone(&reload);
        signal_handler.connect(move |signum| handle_signal_main_thread(signum, &reload));
    }
    catch_signals(signal_handler.clone());

    reload.store(false, Ordering::SeqCst);
    // `run_app` uses the process-global singleton itself; calling it on a
    // separate local instance avoids holding a RefCell borrow across the
    // main loop (which would panic in `connect_activate`).
    let mut client = Client::new();
    let result = client.run_app(&config_opt, &style_opt, &log_level, &bar_id);
    if result != 1 && reload.load(Ordering::SeqCst) {
        // Re-exec (same pid) gives the reload a pristine application state,
        // matching upstream's observable behaviour: config, CSS and bars are
        // rebuilt from scratch.
        use std::os::unix::process::CommandExt as _;
        let args: Vec<std::ffi::OsString> = std::env::args_os().collect();
        let error = std::process::Command::new(&args[0]).args(&args[1..]).exec();
        log::error!("reload re-exec failed: {error}");
    }

    // SAFETY: `std::mem::zeroed` is a valid all-zero `sigaction`; SIG_IGN is a
    // valid handler constant.
    let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
    action.sa_sigaction = libc::SIG_IGN;
    for signum in [libc::SIGUSR1, libc::SIGUSR2, libc::SIGINT] {
        // SAFETY: `action` is fully initialized and valid for `sigaction`.
        unsafe {
            libc::sigaction(signum, &action, std::ptr::null_mut());
        }
    }
    if result != 0 {
        std::process::exit(result);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn journal_stream_parses_device_and_inode() {
        assert_eq!(parse_journal_stream("123:456"), Some((123, 456)));
        assert_eq!(parse_journal_stream(" 7 : 9 "), Some((7, 9)));
    }

    #[test]
    fn journal_stream_rejects_malformed_values() {
        assert_eq!(parse_journal_stream(""), None);
        assert_eq!(parse_journal_stream("123"), None);
        assert_eq!(parse_journal_stream("abc:456"), None);
        assert_eq!(parse_journal_stream("123:xyz"), None);
        assert_eq!(parse_journal_stream("1:2:3"), None);
    }

    #[test]
    fn stderr_identity_is_available() {
        assert!(stderr_identity().is_some());
    }

    #[test]
    fn log_levels_match_upstream_names() {
        assert_eq!(level_filter("trace"), log::LevelFilter::Trace);
        assert_eq!(level_filter("warning"), log::LevelFilter::Warn);
        assert_eq!(level_filter("critical"), log::LevelFilter::Error);
        assert_eq!(level_filter("off"), log::LevelFilter::Off);
        assert_eq!(level_filter("nonsense"), log::LevelFilter::Info);
    }
}
