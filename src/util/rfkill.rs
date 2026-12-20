// rfkill.cpp — monitor /dev/rfkill for a given radio type.
//
// Upstream is a `sigc::trackable` with a `Glib::signal_io` watch. The Rust
// port keeps the same shape: an fd watch on the default main context and a
// `SafeSignal` for updates.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use glib::ControlFlow;

use crate::util::safe_signal::SafeSignal;

// linux/rfkill.h
pub const RFKILL_OP_ADD: u8 = 0;
pub const RFKILL_OP_DEL: u8 = 1;
pub const RFKILL_OP_CHANGE: u8 = 2;
pub const RFKILL_OP_CHANGE_ALL: u8 = 3;

pub const RFKILL_TYPE_ALL: u8 = 0;
pub const RFKILL_TYPE_WLAN: u8 = 1;
pub const RFKILL_TYPE_BLUETOOTH: u8 = 2;
pub const RFKILL_TYPE_UWB: u8 = 3;
pub const RFKILL_TYPE_WIMAX: u8 = 4;
pub const RFKILL_TYPE_WWAN: u8 = 5;
pub const RFKILL_TYPE_GPS: u8 = 6;
pub const RFKILL_TYPE_FM: u8 = 7;
pub const RFKILL_TYPE_NFC: u8 = 8;

/// `RFKILL_EVENT_SIZE_V1`.
pub const RFKILL_EVENT_SIZE_V1: usize = 8;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct RfkillEvent {
    pub idx: u32,
    pub type_: u8,
    pub op: u8,
    pub soft: u8,
    pub hard: u8,
}

struct RfkillInner {
    rfkill_type: u8,
    state: AtomicBool,
    on_update: SafeSignal<RfkillEvent>,
}

impl RfkillInner {
    fn on_event(&self, fd: i32, cond: glib::IOCondition) -> ControlFlow {
        if cond.contains(glib::IOCondition::IN) {
            let mut event = RfkillEvent::default();
            // SAFETY: `event` is a valid writable buffer.
            let len = unsafe {
                libc::read(
                    fd,
                    &mut event as *mut RfkillEvent as *mut libc::c_void,
                    std::mem::size_of::<RfkillEvent>(),
                )
            };
            if len < 0 {
                let err = std::io::Error::last_os_error();
                if err.raw_os_error() == Some(libc::EAGAIN) {
                    return ControlFlow::Continue;
                }
                log::error!(
                    "Reading of RFKILL events failed: {}",
                    err.raw_os_error().unwrap_or(0)
                );
                return ControlFlow::Break;
            }

            if (len as usize) < RFKILL_EVENT_SIZE_V1 {
                log::error!(
                    "Wrong size of RFKILL event: {} < {}",
                    len,
                    RFKILL_EVENT_SIZE_V1
                );
                return ControlFlow::Continue;
            }

            if event.type_ == self.rfkill_type
                && (event.op == RFKILL_OP_ADD || event.op == RFKILL_OP_CHANGE)
            {
                self.state
                    .store(event.soft != 0 || event.hard != 0, Ordering::SeqCst);
                self.on_update.emit(event);
            }
            ControlFlow::Continue
        } else {
            log::error!("Failed to poll RFKILL control device");
            ControlFlow::Break
        }
    }
}

pub struct Rfkill {
    inner: Arc<RfkillInner>,
    fd: i32,
    source: Option<glib::SourceId>,
}

impl Rfkill {
    /// Reads the current sysfs state so the initial `disabled` state is
    /// available before `/dev/rfkill` delivers its ADD events.
    fn initial_state(rfkill_type: u8) -> bool {
        let type_name = match rfkill_type {
            RFKILL_TYPE_WLAN => "wlan",
            RFKILL_TYPE_BLUETOOTH => "bluetooth",
            RFKILL_TYPE_UWB => "uwb",
            RFKILL_TYPE_WIMAX => "wimax",
            RFKILL_TYPE_WWAN => "wwan",
            RFKILL_TYPE_GPS => "gps",
            RFKILL_TYPE_FM => "fm",
            RFKILL_TYPE_NFC => "nfc",
            _ => return false,
        };
        let Ok(entries) = std::fs::read_dir("/sys/class/rfkill") else {
            return false;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let kind = std::fs::read_to_string(path.join("type")).unwrap_or_default();
            if kind.trim() != type_name {
                continue;
            }
            let soft = std::fs::read_to_string(path.join("soft")).unwrap_or_default();
            let hard = std::fs::read_to_string(path.join("hard")).unwrap_or_default();
            if soft.trim() == "1" || hard.trim() == "1" {
                return true;
            }
        }
        false
    }

    pub fn new(rfkill_type: u8) -> Self {
        let inner = Arc::new(RfkillInner {
            rfkill_type,
            state: AtomicBool::new(Self::initial_state(rfkill_type)),
            on_update: SafeSignal::new(),
        });

        // SAFETY: opening a well-known character device path.
        let fd = unsafe {
            libc::open(
                b"/dev/rfkill\0".as_ptr() as *const libc::c_char,
                libc::O_RDONLY | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            log::error!("Can't open RFKILL control device");
            return Self {
                inner,
                fd: -1,
                source: None,
            };
        }

        // SAFETY: `fd` is a valid descriptor opened above.
        let rc = unsafe { libc::fcntl(fd, libc::F_SETFL, libc::O_NONBLOCK) };
        if rc < 0 {
            log::error!(
                "Can't set RFKILL control device to non-blocking: {}",
                std::io::Error::last_os_error()
            );
            // SAFETY: `fd` is owned by this function.
            unsafe { libc::close(fd) };
            return Self {
                inner,
                fd: -1,
                source: None,
            };
        }

        let cb_inner = Arc::clone(&inner);
        let source = glib::source::unix_fd_add_local(
            fd,
            glib::IOCondition::IN | glib::IOCondition::ERR | glib::IOCondition::HUP,
            move |fd, cond| cb_inner.on_event(fd, cond),
        );

        Self {
            inner,
            fd,
            source: Some(source),
        }
    }

    pub fn get_state(&self) -> bool {
        self.inner.state.load(Ordering::SeqCst)
    }

    pub fn connect<F>(&self, slot: F)
    where
        F: Fn(RfkillEvent) + Send + Sync + 'static,
    {
        self.inner.on_update.connect(slot);
    }

    /// Subscribe directly on the underlying signal (parity with `on_update`).
    pub fn on_update(&self) -> &SafeSignal<RfkillEvent> {
        &self.inner.on_update
    }
}

impl Drop for Rfkill {
    fn drop(&mut self) {
        if let Some(source) = self.source.take() {
            crate::util::remove_source(source);
        }
        if self.fd >= 0 {
            // SAFETY: `fd` is owned by this struct.
            unsafe { libc::close(self.fd) };
        }
    }
}
