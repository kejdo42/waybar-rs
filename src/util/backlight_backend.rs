// backlight_backend.cpp — backlight discovery, udev monitoring, logind SetBrightness.

use std::ffi::{CStr, CString};
use std::os::raw::c_char;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use anyhow::{bail, Context};
use gio::prelude::*;
use libudev_sys as udev;

use crate::util::backend_common::ChangeType;
use crate::util::backlight_brightness::scroll_brightness;
use crate::util::sleeper_thread::SleeperThread;
use crate::util::udev_deleter::{Udev, UdevDevice, UdevEnumerate, UdevMonitor};

const EPOLL_MAX_EVENTS: usize = 16;

/// Backlight device. Mirrors upstream member defaults (actual/max = 1,
/// powered, subsystem = backlight); `name` is empty until set.
#[derive(Clone, Debug)]
pub struct BacklightDevice {
    name_: String,
    actual_: i32,
    max_: i32,
    powered_: bool,
    subsystem_: String,
}

impl Default for BacklightDevice {
    fn default() -> Self {
        Self {
            name_: String::new(),
            actual_: 1,
            max_: 1,
            powered_: true,
            subsystem_: BacklightDevice::default_subsystem(),
        }
    }
}

impl BacklightDevice {
    pub fn new(name: String, actual: i32, max: i32, powered: bool, subsystem: String) -> Self {
        Self {
            name_: name,
            actual_: actual,
            max_: max,
            powered_: powered,
            subsystem_: subsystem,
        }
    }

    pub fn name(&self) -> &str {
        &self.name_
    }

    pub fn subsystem(&self) -> &str {
        &self.subsystem_
    }

    pub fn get_actual(&self) -> i32 {
        self.actual_
    }

    pub fn set_actual(&mut self, actual: i32) {
        self.actual_ = actual;
    }

    pub fn get_max(&self) -> i32 {
        self.max_
    }

    pub fn set_max(&mut self, max: i32) {
        self.max_ = max;
    }

    pub fn get_powered(&self) -> bool {
        self.powered_
    }

    pub fn set_powered(&mut self, powered: bool) {
        self.powered_ = powered;
    }
}

impl PartialEq for BacklightDevice {
    fn eq(&self, other: &Self) -> bool {
        self.name_ == other.name_ && self.actual_ == other.actual_ && self.max_ == other.max_
    }
}

impl BacklightDevice {
    fn default_subsystem() -> String {
        "backlight".to_string()
    }
}

pub struct BacklightBackend {
    /// Discovered devices. Guard is `udev_thread_mutex_`.
    pub devices: Arc<Mutex<Vec<BacklightDevice>>>,
    #[allow(
        dead_code,
        reason = "stored for parity; the worker thread holds a clone"
    )]
    on_updated_cb: Arc<dyn Fn() + Send + Sync>,
    #[allow(
        dead_code,
        reason = "stored for parity; the worker thread holds a copy"
    )]
    polling_interval: Duration,
    previous_best: Option<BacklightDevice>,
    // thread must destruct before shared data
    udev_thread: SleeperThread,
    login_proxy: Option<gio::DBusProxy>,
}

impl Drop for BacklightBackend {
    fn drop(&mut self) {
        self.udev_thread.stop();
    }
}

/// `GET_BEST_DEVICE` snapshot-then-pick, as one call.
pub fn best_device(devices: &[BacklightDevice], preferred_device: &str) -> Option<BacklightDevice> {
    if let Some(found) = devices.iter().find(|dev| dev.name() == preferred_device) {
        return Some(found.clone());
    }

    // No device was explicitly configured (or the configured name did not
    // match). Automatic selection must keep preferring a screen backlight (the
    // "backlight" subsystem) so that a keyboard-backlight LED is never
    // accidentally picked as the default. Only fall back to other subsystems
    // when no "backlight" device exists at all.
    let mut best: Option<&BacklightDevice> = None;
    for candidate in devices {
        let picked = match best {
            None => true,
            Some(current) => better_than(candidate, current),
        };
        if picked {
            best = Some(candidate);
        }
    }
    best.cloned()
}

/// Whether `l` should be preferred over `r`.
fn better_than(l: &BacklightDevice, r: &BacklightDevice) -> bool {
    let l_backlight = l.subsystem() == "backlight";
    let r_backlight = r.subsystem() == "backlight";
    if l_backlight != r_backlight {
        // Rank any non-backlight device below every backlight device.
        return l_backlight;
    }
    l.get_max() > r.get_max()
}

/// Read up to the first NUL; return `None` for null.
unsafe fn c_str<'a>(ptr: *const c_char) -> Option<&'a str> {
    if ptr.is_null() {
        return None;
    }
    // SAFETY: libudev returns NUL-terminated strings valid until the next call
    // on the device; the caller holds no overlapping mutable access.
    let c_str = unsafe { CStr::from_ptr(ptr) };
    c_str.to_str().ok()
}

fn parse_int(value: Option<&str>, fallback: i32) -> i32 {
    match value {
        None => fallback,
        Some(text) => parse_leading_int(text).unwrap_or(fallback),
    }
}

/// `std::stoi` semantic: leading whitespace + optional sign + leading digits.
fn parse_leading_int(text: &str) -> Option<i32> {
    let trimmed = text.trim_start();
    let mut end = 0usize;
    let mut saw_digit = false;
    for (i, c) in trimmed.char_indices() {
        if i == 0 && (c == '-' || c == '+') {
            end = c.len_utf8();
            continue;
        }
        if c.is_ascii_digit() {
            end = i + c.len_utf8();
            saw_digit = true;
        } else {
            break;
        }
    }
    if !saw_digit {
        return None;
    }
    trimmed[..end].parse::<i32>().ok()
}

#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "libudev calls are nested inside the checked CStr wrapper for one device snapshot"
)]
fn upsert_device(devices: &mut Vec<BacklightDevice>, dev: *mut udev::udev_device) {
    // SAFETY: `dev` is a live libudev device owned by the caller.
    let name = match unsafe { c_str(udev::udev_device_get_sysname(dev)) } {
        Some(name) => name.to_string(),
        None => {
            log::error!("udev device has no sysname");
            return;
        }
    };

    let actual_brightness_attr = if name.starts_with("amdgpu_bl") || name == "apple-panel-bl" {
        "brightness"
    } else {
        "actual_brightness"
    };

    let attr_name = CString::new(actual_brightness_attr).expect("static attribute name");
    let max_name = CString::new("max_brightness").expect("static attribute name");
    let power_name = CString::new("bl_power").expect("static attribute name");

    // SAFETY: all attribute names are NUL-terminated; libudev returns
    // NUL-terminated strings or null.
    let actual = unsafe { c_str(udev::udev_device_get_sysattr_value(dev, attr_name.as_ptr())) };
    // SAFETY: see above.
    let max = unsafe { c_str(udev::udev_device_get_sysattr_value(dev, max_name.as_ptr())) };
    // SAFETY: see above.
    let power = unsafe {
        c_str(udev::udev_device_get_sysattr_value(
            dev,
            power_name.as_ptr(),
        ))
    };
    // SAFETY: `dev` is a live libudev device.
    let subsystem = unsafe { c_str(udev::udev_device_get_subsystem(dev)) }
        .unwrap_or("backlight")
        .to_string();

    if let Some(found) = devices.iter_mut().find(|device| device.name() == name) {
        if let Some(actual) = actual {
            if let Some(value) = parse_leading_int(actual) {
                found.set_actual(value);
            }
        }
        if let Some(max) = max {
            if let Some(value) = parse_leading_int(max) {
                found.set_max(value);
            }
        }
        if let Some(power) = power {
            if let Some(value) = parse_leading_int(power) {
                found.set_powered(value == 0);
            }
        }
    } else {
        let actual_int = parse_int(actual, 0);
        let max_int = parse_int(max, 0);
        // Upstream starts `power_bool` at true; only a parseable numeric
        // `bl_power` overwrites it (inverted polarity: `bl_power == 0` means
        // powered).
        let mut power_bool = true;
        if let Some(power) = power {
            if let Some(value) = parse_leading_int(power) {
                power_bool = value == 0;
            }
        }
        devices.push(BacklightDevice::new(
            name, actual_int, max_int, power_bool, subsystem,
        ));
    }
}

#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "libudev enumeration helpers are nested inside the checked CStr wrapper"
)]
fn enumerate_devices(devices: &mut Vec<BacklightDevice>, udev_handle: &Udev) {
    let subsystem_backlight = CString::new("backlight").expect("static subsystem");
    let subsystem_leds = CString::new("leds").expect("static subsystem");

    // SAFETY: `udev_handle` holds a live udev context; the enumerate object is
    // wrapped for RAII.
    let enumerate =
        match unsafe { UdevEnumerate::from_raw(udev::udev_enumerate_new(udev_handle.as_ptr())) } {
            Some(enumerate) => enumerate,
            None => {
                log::error!("udev_enumerate_new failed");
                return;
            }
        };
    // SAFETY: `enumerate` holds a live enumerate object; strings are
    // NUL-terminated.
    unsafe {
        udev::udev_enumerate_add_match_subsystem(enumerate.as_ptr(), subsystem_backlight.as_ptr());
    }
    // SAFETY: see above.
    unsafe {
        udev::udev_enumerate_add_match_subsystem(enumerate.as_ptr(), subsystem_leds.as_ptr());
    }
    // SAFETY: `enumerate` holds a live enumerate object.
    unsafe {
        udev::udev_enumerate_scan_devices(enumerate.as_ptr());
    }

    // SAFETY: `enumerate` holds a live enumerate object.
    let mut entry = unsafe { udev::udev_enumerate_get_list_entry(enumerate.as_ptr()) };
    while !entry.is_null() {
        // SAFETY: `entry` is a live list entry returned by libudev.
        let path = unsafe { c_str(udev::udev_list_entry_get_name(entry)) };
        match path.and_then(|path| CString::new(path).ok()) {
            Some(path) => {
                // SAFETY: `path` is NUL-terminated; `udev_handle` is live.
                let dev = unsafe {
                    UdevDevice::from_raw(udev::udev_device_new_from_syspath(
                        udev_handle.as_ptr(),
                        path.as_ptr(),
                    ))
                };
                match dev {
                    Some(dev) => upsert_device(devices, dev.as_ptr()),
                    None => log::error!("dev new failed"),
                }
            }
            None => log::error!("invalid udev syspath"),
        }
        // SAFETY: `entry` is a live list entry.
        entry = unsafe { udev::udev_list_entry_get_next(entry) };
    }
}

/// `close(2)`-on-drop file descriptor.
struct FileDescriptor(i32);

impl FileDescriptor {
    fn get(&self) -> i32 {
        self.0
    }
}

impl Drop for FileDescriptor {
    fn drop(&mut self) {
        if self.0 != -1 {
            // SAFETY: `fd_` was returned by `epoll_create1` and not closed.
            if unsafe { libc::close(self.0) } != 0 {
                let errno = std::io::Error::last_os_error();
                eprintln!("Failed to close fd: {errno}");
            }
        }
    }
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl BacklightBackend {
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "the udev monitor setup and RAII wrappers pair raw libudev calls in one scope"
    )]
    pub fn new<F>(interval: Duration, on_updated_cb: F) -> anyhow::Result<Self>
    where
        F: Fn() + Send + Sync + 'static,
    {
        let mut initial_devices = Vec::new();
        {
            // SAFETY: `udev_new()` returns a live context; wrapped for RAII.
            let udev_check =
                unsafe { Udev::from_raw(udev::udev_new()) }.context("Udev check new failed")?;
            enumerate_devices(&mut initial_devices, &udev_check);
        }
        if initial_devices.is_empty() {
            bail!("No backlight found");
        }

        // Connect to the login interface (logind session).
        let login_proxy = Self::create_login_proxy();

        let devices = Arc::new(Mutex::new(initial_devices));
        let on_updated_cb: Arc<dyn Fn() + Send + Sync> = Arc::new(on_updated_cb);

        let mut udev_thread = SleeperThread::new();
        let handle = udev_thread.handle();
        let thread_devices = Arc::clone(&devices);
        let thread_on_updated = Arc::clone(&on_updated_cb);
        let polling_interval = interval;

        udev_thread.set(move || {
            // Cancellation in upstream relies on pthread_cancel inside
            // `epoll_wait`. Here the inner `epoll_wait` always has a timeout
            // bounded by `polling_interval`, and each wake-up re-checks
            // `is_running`. (See checkpoint notes.)
            // SAFETY: `udev_new()` returns a live context; wrapped for RAII.
            let udev_handle = match unsafe { Udev::from_raw(udev::udev_new()) } {
                Some(udev_handle) => udev_handle,
                None => {
                    log::error!("Udev new failed");
                    return;
                }
            };

            let mon_name = CString::new("udev").expect("static monitor name");
            let subsystem_backlight = CString::new("backlight").expect("static subsystem");
            let subsystem_leds = CString::new("leds").expect("static subsystem");

            // SAFETY: `mon_name` is NUL-terminated; `udev_handle` is live.
            let mon = match unsafe {
                UdevMonitor::from_raw(udev::udev_monitor_new_from_netlink(
                    udev_handle.as_ptr(),
                    mon_name.as_ptr(),
                ))
            } {
                Some(mon) => mon,
                None => {
                    log::error!("udev monitor new failed");
                    return;
                }
            };

            // SAFETY: `mon` is live; filter subsystem is NUL-terminated.
            if unsafe {
                udev::udev_monitor_filter_add_match_subsystem_devtype(
                    mon.as_ptr(),
                    subsystem_backlight.as_ptr(),
                    std::ptr::null(),
                )
            } < 0
            {
                log::error!("udev failed to add monitor filter");
            }
            // SAFETY: `mon` is live; filter subsystem is NUL-terminated.
            if unsafe {
                udev::udev_monitor_filter_add_match_subsystem_devtype(
                    mon.as_ptr(),
                    subsystem_leds.as_ptr(),
                    std::ptr::null(),
                )
            } < 0
            {
                log::error!("udev failed to add monitor filter");
            }
            // SAFETY: `mon` is live.
            unsafe {
                udev::udev_monitor_enable_receiving(mon.as_ptr());
            }

            // SAFETY: `mon` is live.
            let udev_fd = unsafe { udev::udev_monitor_get_fd(mon.as_ptr()) };

            // SAFETY: `epoll_create1` returns an fd or -1; checked.
            let epoll_fd = FileDescriptor(unsafe { libc::epoll_create1(libc::EPOLL_CLOEXEC) });
            if epoll_fd.get() == -1 {
                log::error!("epoll init failed");
                return;
            }

            // SAFETY: `epoll_event` is POD; `events` receives kernel output.
            let mut ctl_event: libc::epoll_event = unsafe { std::mem::zeroed() };
            ctl_event.events = libc::EPOLLIN as u32;
            ctl_event.u64 = udev_fd as u64;

            // SAFETY: `epoll_fd` is live; `ctl_event` points at valid memory;
            // `udev_fd` is a live fd.
            if unsafe {
                libc::epoll_ctl(epoll_fd.get(), libc::EPOLL_CTL_ADD, udev_fd, &mut ctl_event)
            } != 0
            {
                log::error!("epoll_ctl failed");
                return;
            }

            // SAFETY: `events` has `EPOLL_MAX_EVENTS` entries.
            let mut events: [libc::epoll_event; EPOLL_MAX_EVENTS] =
                [unsafe { std::mem::zeroed() }; EPOLL_MAX_EVENTS];

            let timeout_ms: i32 = i32::try_from(polling_interval.as_millis())
                .unwrap_or(i32::MAX)
                .max(1);

            while handle.is_running() {
                // SAFETY: `events` has `EPOLL_MAX_EVENTS` entries; `epoll_fd`
                // is live.
                let event_count_raw = unsafe {
                    libc::epoll_wait(
                        epoll_fd.get(),
                        events.as_mut_ptr(),
                        EPOLL_MAX_EVENTS as i32,
                        timeout_ms,
                    )
                };
                if !handle.is_running() {
                    break;
                }
                let event_count = event_count_raw.max(0);

                let mut devices_snapshot = { locked(&thread_devices).clone() };
                for event in events.iter().take(event_count as usize) {
                    let _ = event;
                    // SAFETY: `mon` is live; a received device is handed to
                    // `UdevDevice` for unref.
                    let dev = unsafe {
                        UdevDevice::from_raw(udev::udev_monitor_receive_device(mon.as_ptr()))
                    };
                    let Some(dev) = dev else { continue };
                    upsert_device(&mut devices_snapshot, dev.as_ptr());
                }

                // Refresh state if timed out. Only re-read the sysfs attributes
                // of tracked devices instead of re-enumerating the whole udev
                // tree. Device add/remove is delivered by the udev monitor.
                if event_count == 0 {
                    let tracked = devices_snapshot.clone();
                    for device in tracked {
                        let (Ok(subsystem), Ok(name)) = (
                            CString::new(device.subsystem()),
                            CString::new(device.name()),
                        ) else {
                            continue;
                        };
                        // SAFETY: `subsystem` and `name` are NUL-terminated;
                        // `udev_handle` is live.
                        let fresh = unsafe {
                            UdevDevice::from_raw(udev::udev_device_new_from_subsystem_sysname(
                                udev_handle.as_ptr(),
                                subsystem.as_ptr(),
                                name.as_ptr(),
                            ))
                        };
                        if let Some(fresh) = fresh {
                            upsert_device(&mut devices_snapshot, fresh.as_ptr());
                        }
                    }
                }

                {
                    *locked(&thread_devices) = devices_snapshot;
                }
                thread_on_updated();
            }
        });

        Ok(Self {
            devices,
            on_updated_cb,
            polling_interval,
            previous_best: None,
            udev_thread,
            login_proxy,
        })
    }

    fn create_login_proxy() -> Option<gio::DBusProxy> {
        let proxy = gio::DBusProxy::for_bus_sync(
            gio::BusType::System,
            gio::DBusProxyFlags::NONE,
            None::<&gio::DBusInterfaceInfo>,
            "org.freedesktop.login1",
            "/org/freedesktop/login1/session/auto",
            "org.freedesktop.login1.Session",
            gio::Cancellable::NONE,
        );
        if let Ok(proxy) = proxy {
            return Some(proxy);
        }

        let proxy = gio::DBusProxy::for_bus_sync(
            gio::BusType::System,
            gio::DBusProxyFlags::NONE,
            None::<&gio::DBusInterfaceInfo>,
            "org.freedesktop.login1",
            "/org/freedesktop/login1/session/self",
            "org.freedesktop.login1.Session",
            gio::Cancellable::NONE,
        );
        proxy.ok()
    }

    /// Snapshot under `udev_thread_mutex_`.
    pub fn snapshot_devices(&self) -> Vec<BacklightDevice> {
        locked(&self.devices).clone()
    }

    pub fn get_previous_best_device(&self) -> Option<BacklightDevice> {
        self.previous_best.clone()
    }

    pub fn set_previous_best_device(&mut self, device: Option<&BacklightDevice>) {
        self.previous_best = device.cloned();
    }

    /// `GET_BEST_DEVICE(varname, backend, preferred_device)`.
    pub fn get_best_device(&self, preferred_device: &str) -> Option<BacklightDevice> {
        let devices = self.snapshot_devices();
        best_device(&devices, preferred_device)
    }

    pub fn set_scaled_brightness(&self, preferred_device: &str, brightness: i32) {
        if let Some(best) = self.get_best_device(preferred_device) {
            let max = best.get_max();
            let abs_val = (f64::from(brightness) * f64::from(max) / 100.0).round() as i32;
            self.set_brightness_internal(best.name(), abs_val, max, best.subsystem());
        }
    }

    pub fn set_brightness(
        &self,
        preferred_device: &str,
        change_type: ChangeType,
        step: f64,
        minimum: f64,
    ) {
        if let Some(best) = self.get_best_device(preferred_device) {
            let name = best.name().to_string();
            let max = best.get_max();
            let subsystem = best.subsystem().to_string();
            let current = best.get_actual();
            scroll_brightness(
                current,
                max,
                change_type == ChangeType::Increase,
                step,
                minimum,
                |target| {
                    self.set_brightness_internal(&name, target, max, &subsystem);
                },
            );
        }
    }

    fn set_brightness_internal(
        &self,
        device_name: &str,
        brightness: i32,
        max_brightness: i32,
        subsystem: &str,
    ) {
        let Some(login_proxy) = &self.login_proxy else {
            log::error!("Login proxy not available, cannot set brightness");
            return;
        };

        let brightness = brightness.clamp(0, max_brightness);

        let call_args = glib::Variant::tuple_from_iter([
            subsystem.to_variant(),
            device_name.to_variant(),
            u32::try_from(brightness).unwrap_or(0).to_variant(),
        ]);

        if let Err(err) = login_proxy.call_sync(
            "SetBrightness",
            Some(&call_args),
            gio::DBusCallFlags::NONE,
            -1,
            gio::Cancellable::NONE,
        ) {
            log::error!("SetBrightness failed: {err}");
        }
    }

    pub fn get_scaled_brightness(&self, preferred_device: &str) -> i32 {
        if let Some(best) = self.get_best_device(preferred_device) {
            if best.get_max() == 0 {
                return 0;
            }
            return ((f64::from(best.get_actual()) * 100.0) / f64::from(best.get_max())).round()
                as i32;
        }
        0
    }

    pub fn is_login_proxy_initialized(&self) -> bool {
        self.login_proxy.is_some()
    }
}
