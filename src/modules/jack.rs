// jack.cpp — JACK client state and DSP load via libjack.
//
// All blocking libjack calls run on the module worker thread (never the main
// loop), mirroring upstream `JACK::JACKState`. Callback state is shared through
// a mutex and the worker keeps the `Arc` alive until the client is closed.

use std::sync::{Arc, Mutex, MutexGuard};

use crate::a_label::ALabel;
use crate::a_module::{AModuleBase, IModule, ModuleEvent};
use crate::util::format::{format as format_args, ArgStore};
use crate::util::sleeper_thread::SleeperThread;

const DEFAULT_FORMAT: &str = "{load}%";
const DEFAULT_TOOLTIP: &str = "{bufsize}/{samplerate} {latency}ms";
const JACK_NO_START_SERVER: libc::c_int = 0x01;

#[repr(C)]
struct JackClient {
    _private: [u8; 0],
}

type JackShutdownCallback = extern "C" fn(*mut libc::c_void);
type JackSampleRateCallback = extern "C" fn(u32, *mut libc::c_void) -> libc::c_int;
type JackBufferSizeCallback = extern "C" fn(u32, *mut libc::c_void) -> libc::c_int;
type JackXRunCallback = extern "C" fn(*mut libc::c_void) -> libc::c_int;

type JackClientOpenFn =
    unsafe extern "C" fn(*const libc::c_char, libc::c_int, *mut libc::c_int) -> *mut JackClient;
type JackClientCloseFn = unsafe extern "C" fn(*mut JackClient) -> libc::c_int;
type JackActivateFn = unsafe extern "C" fn(*mut JackClient) -> libc::c_int;
type JackCpuLoadFn = unsafe extern "C" fn(*mut JackClient) -> f32;
type JackGetBufferSizeFn = unsafe extern "C" fn(*mut JackClient) -> u32;
type JackGetSampleRateFn = unsafe extern "C" fn(*mut JackClient) -> u32;
type JackSetBufferSizeCallbackFn =
    unsafe extern "C" fn(*mut JackClient, JackBufferSizeCallback, *mut libc::c_void) -> libc::c_int;
type JackSetSampleRateCallbackFn =
    unsafe extern "C" fn(*mut JackClient, JackSampleRateCallback, *mut libc::c_void) -> libc::c_int;
type JackSetXRunCallbackFn =
    unsafe extern "C" fn(*mut JackClient, JackXRunCallback, *mut libc::c_void) -> libc::c_int;
type JackOnShutdownFn =
    unsafe extern "C" fn(*mut JackClient, JackShutdownCallback, *mut libc::c_void);
type JackClientThreadIdFn = unsafe extern "C" fn(*mut JackClient) -> libc::c_ulong;
type JackDropRealTimeSchedulingFn = unsafe extern "C" fn(libc::c_ulong) -> libc::c_int;

/// Function table loaded from `libjack.so` at runtime so the binary keeps
/// running (jack module reported disconnected) on systems without JACK.
struct JackApi {
    handle: usize,
    client_open: JackClientOpenFn,
    client_close: JackClientCloseFn,
    activate: JackActivateFn,
    cpu_load: JackCpuLoadFn,
    get_buffer_size: JackGetBufferSizeFn,
    get_sample_rate: JackGetSampleRateFn,
    set_buffer_size_callback: JackSetBufferSizeCallbackFn,
    set_sample_rate_callback: JackSetSampleRateCallbackFn,
    set_xrun_callback: JackSetXRunCallbackFn,
    on_shutdown: JackOnShutdownFn,
    client_thread_id: JackClientThreadIdFn,
    drop_real_time_scheduling: JackDropRealTimeSchedulingFn,
}

fn load_symbol<T: Copy>(handle: *mut libc::c_void, name: *const libc::c_char) -> Option<T> {
    if std::mem::size_of::<T>() != std::mem::size_of::<*mut libc::c_void>() {
        return None;
    }
    // SAFETY: `handle` was returned by `dlopen` and remains open for the
    // duration of this call; `name` is a valid NUL-terminated string.
    let symbol = unsafe { libc::dlsym(handle, name) };
    if symbol.is_null() {
        return None;
    }
    // SAFETY: the size check above guarantees representation compatibility,
    // and each caller provides the C signature declared in jack.h.
    Some(unsafe { std::mem::transmute_copy::<*mut libc::c_void, T>(&symbol) })
}

impl JackApi {
    fn load() -> Option<Self> {
        // SAFETY: `dlopen` with a NUL-terminated soname and valid flags is
        // safe; a missing library returns null and is handled below.
        let mut handle =
            unsafe { libc::dlopen(c"libjack.so.0".as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
        if handle.is_null() {
            // SAFETY: same contract as the previous dlopen attempt.
            handle =
                unsafe { libc::dlopen(c"libjack.so".as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
        }
        if handle.is_null() {
            return None;
        }
        let api = (|| {
            Some(Self {
                handle: handle as usize,
                client_open: load_symbol(handle, c"jack_client_open".as_ptr())?,
                client_close: load_symbol(handle, c"jack_client_close".as_ptr())?,
                activate: load_symbol(handle, c"jack_activate".as_ptr())?,
                cpu_load: load_symbol(handle, c"jack_cpu_load".as_ptr())?,
                get_buffer_size: load_symbol(handle, c"jack_get_buffer_size".as_ptr())?,
                get_sample_rate: load_symbol(handle, c"jack_get_sample_rate".as_ptr())?,
                set_buffer_size_callback: load_symbol(
                    handle,
                    c"jack_set_buffer_size_callback".as_ptr(),
                )?,
                set_sample_rate_callback: load_symbol(
                    handle,
                    c"jack_set_sample_rate_callback".as_ptr(),
                )?,
                set_xrun_callback: load_symbol(handle, c"jack_set_xrun_callback".as_ptr())?,
                on_shutdown: load_symbol(handle, c"jack_on_shutdown".as_ptr())?,
                client_thread_id: load_symbol(handle, c"jack_client_thread_id".as_ptr())?,
                drop_real_time_scheduling: load_symbol(
                    handle,
                    c"jack_drop_real_time_scheduling".as_ptr(),
                )?,
            })
        })();
        if api.is_none() {
            // SAFETY: `handle` was returned by dlopen above and is no longer
            // used after a missing-symbol failure.
            unsafe {
                libc::dlclose(handle);
            }
        }
        api
    }
}

impl Drop for JackApi {
    fn drop(&mut self) {
        if self.handle != 0 {
            // SAFETY: `handle` came from `dlopen` in `JackApi::load` and is
            // closed exactly once when the last worker reference is dropped.
            unsafe {
                libc::dlclose(self.handle as *mut libc::c_void);
            }
            self.handle = 0;
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

struct JackShared {
    running_: bool,
    state_: String,
    bufsize_: u32,
    samplerate_: u32,
    xruns_: u32,
    load_: f32,
}

impl JackShared {
    fn new() -> Self {
        Self {
            running_: false,
            state_: "disconnected".to_string(),
            bufsize_: 0,
            samplerate_: 0,
            xruns_: 0,
            load_: 0.0,
        }
    }
}

/// Holds the raw pointer handed to libjack callbacks and releases the `Arc`
/// strong reference when the worker (and its client) is torn down.
struct CallbackState {
    ptr: usize,
}

impl CallbackState {
    fn new(shared: &Arc<Mutex<JackShared>>) -> Self {
        Self {
            ptr: Arc::into_raw(Arc::clone(shared)) as usize,
        }
    }

    fn as_ptr(&self) -> *mut libc::c_void {
        self.ptr as *mut libc::c_void
    }
}

impl Drop for CallbackState {
    fn drop(&mut self) {
        // SAFETY: `ptr` was created by `Arc::into_raw` in `CallbackState::new`
        // and is released exactly once here after all clients are closed.
        unsafe {
            let _ = Arc::from_raw(self.ptr as *const Mutex<JackShared>);
        }
    }
}

fn shared_from_callback(arg: *mut libc::c_void) -> &'static Mutex<JackShared> {
    let ptr = arg as *const Mutex<JackShared>;
    // SAFETY: `arg` is the live pointer produced by `CallbackState::as_ptr`;
    // libjack only calls callbacks while the client is open and the worker's
    // `CallbackState` keeps the allocation alive across the call.
    unsafe { &*ptr }
}

extern "C" fn on_sample_rate(rate: u32, arg: *mut libc::c_void) -> libc::c_int {
    let state = shared_from_callback(arg);
    lock(state).samplerate_ = rate;
    0
}

extern "C" fn on_buffer_size(size: u32, arg: *mut libc::c_void) -> libc::c_int {
    let state = shared_from_callback(arg);
    lock(state).bufsize_ = size;
    0
}

extern "C" fn on_xrun(arg: *mut libc::c_void) -> libc::c_int {
    let state = shared_from_callback(arg);
    let mut shared = lock(state);
    shared.xruns_ = shared.xruns_.saturating_add(1);
    shared.state_ = "xrun".to_string();
    0
}

extern "C" fn on_shutdown(arg: *mut libc::c_void) {
    let state = shared_from_callback(arg);
    let mut shared = lock(state);
    shared.running_ = false;
    shared.state_ = "disconnected".to_string();
}

struct JackWorker {
    client: usize,
    callbacks: CallbackState,
    api: Option<Arc<JackApi>>,
}

impl JackWorker {
    fn new(shared: &Arc<Mutex<JackShared>>) -> Self {
        Self {
            client: 0,
            callbacks: CallbackState::new(shared),
            api: JackApi::load().map(Arc::new),
        }
    }

    fn client_ptr(&self) -> *mut JackClient {
        self.client as *mut JackClient
    }

    fn close_client(&mut self) {
        if self.client != 0 {
            if let Some(api) = self.api.as_ref() {
                // SAFETY: `client` is non-zero and was returned by
                // `jack_client_open`; closing it here is the only close for
                // this handle and no other thread accesses it.
                unsafe {
                    let _ = (api.client_close)(self.client_ptr());
                }
            }
            self.client = 0;
        }
    }
}

impl Drop for JackWorker {
    fn drop(&mut self) {
        self.close_client();
    }
}

fn update_jack_state(shared: &Arc<Mutex<JackShared>>, worker: &mut JackWorker, realtime: bool) {
    let Some(api) = worker.api.clone() else {
        return;
    };
    let running = lock(shared).running_;
    if running && worker.client != 0 {
        // SAFETY: `client` is an open JACK client handle owned by `worker`,
        // and `cpu_load` has the jack.h `float jack_cpu_load(jack_client_t*)`
        // signature.
        let load = unsafe { (api.cpu_load)(worker.client_ptr()) };
        lock(shared).load_ = load;
        return;
    }

    {
        let mut state = lock(shared);
        state.xruns_ = 0;
        state.load_ = 0.0;
        state.bufsize_ = 0;
        state.samplerate_ = 0;
        state.state_ = "disconnected".to_string();
    }

    worker.close_client();

    let mut status: libc::c_int = 0;
    // SAFETY: the client name is a valid NUL-terminated string, `status` is a
    // valid out pointer, `JackNoStartServer` matches `jack_options_t`, and the
    // loaded symbol has the varargs `jack_client_open` signature.
    let client =
        unsafe { (api.client_open)(c"waybar".as_ptr(), JACK_NO_START_SERVER, &mut status) };
    if client.is_null() {
        return;
    }
    worker.client = client as usize;
    let client = worker.client_ptr();

    if !realtime {
        // SAFETY: `client` is an open JACK client and `client_thread_id`
        // returns the native thread id of its processing thread.
        let thread_id = unsafe { (api.client_thread_id)(client) };
        // SAFETY: `thread_id` came from the open client above and dropping RT
        // scheduling only changes scheduler policy.
        unsafe {
            let _ = (api.drop_real_time_scheduling)(thread_id);
        }
    }

    // SAFETY: `client` is an open JACK client handle.
    let bufsize = unsafe { (api.get_buffer_size)(client) };
    // SAFETY: `client` is an open JACK client handle.
    let samplerate = unsafe { (api.get_sample_rate)(client) };
    {
        let mut state = lock(shared);
        state.bufsize_ = bufsize;
        state.samplerate_ = samplerate;
        // Set before activating so a shutdown delivered immediately after is
        // not overwritten.
        state.running_ = true;
        state.state_ = "connected".to_string();
    }

    let callback_arg = worker.callbacks.as_ptr();
    // SAFETY: callbacks and arg stay valid until `jack_client_close` in
    // `JackWorker::drop`/`close_client`, after which no callbacks run; each
    // function pointer matches the jack.h callback signature.
    unsafe {
        let _ = (api.set_sample_rate_callback)(client, on_sample_rate, callback_arg);
    }
    // SAFETY: same validity guarantee as the other callback registrations.
    unsafe {
        let _ = (api.set_buffer_size_callback)(client, on_buffer_size, callback_arg);
    }
    // SAFETY: same validity guarantee as the other callback registrations.
    unsafe {
        let _ = (api.set_xrun_callback)(client, on_xrun, callback_arg);
    }
    // SAFETY: same validity guarantee as the other callback registrations.
    unsafe {
        (api.on_shutdown)(client, on_shutdown, callback_arg);
    }

    // SAFETY: `client` is an open JACK client handle with callbacks installed.
    if unsafe { (api.activate)(client) } != 0 {
        let mut state = lock(shared);
        state.running_ = false;
        state.state_ = "disconnected".to_string();
        drop(state);
        worker.close_client();
    }
}

pub struct Jack {
    pub label_base: ALabel,
    shared_: Arc<Mutex<JackShared>>,
    _thread: SleeperThread,
}

impl Jack {
    pub fn new(id: &str, config: &serde_json::Value) -> Self {
        let label_base = ALabel::new(config, "jack", id, DEFAULT_FORMAT, 1, false, false, false);
        let shared = Arc::new(Mutex::new(JackShared::new()));
        let realtime = config
            .get("realtime")
            .and_then(|v| v.as_bool())
            .unwrap_or(true);
        let interval = label_base.interval.max(std::time::Duration::from_millis(1));
        let dp = label_base.base.dp.clone();

        let mut thread = SleeperThread::new();
        let handle = thread.handle();
        let worker_shared = Arc::clone(&shared);
        let mut worker = JackWorker::new(&shared);
        thread.set(move || {
            if !handle.is_running() {
                return;
            }
            update_jack_state(&worker_shared, &mut worker, realtime);
            dp.emit();
            handle.sleep_for(interval);
        });

        Self {
            label_base,
            shared_: shared,
            _thread: thread,
        }
    }

    pub fn update_inner(&mut self) {
        let (state, bufsize, samplerate, xruns, load) = {
            let mut shared = lock(&self.shared_);
            let state = shared.state_.clone();
            // An xrun is shown for one update.
            if shared.state_ == "xrun" {
                shared.state_ = "connected".to_string();
            }
            (
                state,
                shared.bufsize_,
                shared.samplerate_,
                shared.xruns_,
                shared.load_,
            )
        };
        let latency = if samplerate > 0 {
            1000.0 * bufsize as f32 / samplerate as f32
        } else {
            0.0
        };

        for class in ["connected", "disconnected", "xrun"] {
            self.label_base.label.remove_css_class(class);
        }
        self.label_base.label.add_css_class(&state);

        let state_key = format!("format-{state}");
        let format = self
            .label_base
            .base
            .config
            .get(&state_key)
            .and_then(|v| v.as_str())
            .or_else(|| {
                self.label_base
                    .base
                    .config
                    .get("format")
                    .and_then(|v| v.as_str())
            })
            .unwrap_or(DEFAULT_FORMAT)
            .to_string();
        let mut args = ArgStore::new();
        args.add("load", load.round() as i64);
        args.add("bufsize", i64::from(bufsize));
        args.add("samplerate", i64::from(samplerate));
        args.add("latency", format!("{latency:.2}"));
        args.add("xruns", i64::from(xruns));
        let rendered = format_args(&format, &args);
        self.label_base.label.set_markup(&rendered);
        if self.label_base.base.tooltip_enabled() {
            let tooltip_format = self
                .label_base
                .base
                .config
                .get("tooltip-format")
                .and_then(|v| v.as_str())
                .unwrap_or(DEFAULT_TOOLTIP);
            let tooltip = format_args(tooltip_format, &args);
            self.label_base.set_tooltip_markup(&tooltip);
        }
        self.label_base.base.update();
    }
}

impl IModule for Jack {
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

    fn do_action(&mut self, _name: &str) {}
}
