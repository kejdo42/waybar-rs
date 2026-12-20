// audio_backend.cpp — PulseAudio sink/source volume + mute, with reconnect.

use std::borrow::BorrowMut;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use libpulse_binding as pulse;
use pulse::callbacks::ListResult;
use pulse::context::introspect::{SinkInfo, SourceInfo};
use pulse::context::subscribe::{Facility, InterestMaskSet, Operation};
use pulse::context::{Context, FlagSet as ContextFlagSet, State as ContextState};
use pulse::def::SinkState;
use pulse::mainloop::threaded::Mainloop;
use pulse::proplist::Proplist;
use pulse::volume::{ChannelVolumes, Volume};

use crate::util::backend_common::ChangeType;

/// `PA_VOLUME_UI_MAX` raw value clamped to `u16`, matching upstream's
/// `std::min(max_volume, static_cast<uint16_t>(PA_VOLUME_UI_MAX))`.
fn pa_volume_ui_max_u16() -> u16 {
    u16::try_from(Volume::ui_max().0).unwrap_or(u16::MAX)
}

/// `PA_ERR_CONNECTIONREFUSED` from `pulse/def.h`.
const PA_ERR_CONNECTIONREFUSED: i32 = 6;

/// `PA_PROP_DEVICE_FORM_FACTOR`.
const PA_PROP_DEVICE_FORM_FACTOR: &str = "device.form_factor";

/// Retrying at once turns a persistent failure into a connect/fail busy loop
/// on the PulseAudio thread.
const K_RECONNECT_DELAY: Duration = Duration::from_secs(1); // kReconnectDelay

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PulseaudioTarget {
    Sink,
    Source,
}

/// `Send` wrapper for PulseAudio's `Mainloop`, which libpulse-binding keeps
/// single-threaded internally. The C library is explicitly threadsafe
/// (`pa_threaded_mainloop_lock` is the synchronization), so moving the handle
/// between threads under our `Mutex` is sound.
struct SendMainloop(Mainloop);

// SAFETY: libpulse's threaded mainloop is built for cross-thread use; we only
// access it under `Mutex`, and `pa_threaded_mainloop_lock` synchronizes access
// to server state. `Rc` inside the binding is not `Send`, hence this impl.
unsafe impl Send for SendMainloop {}

#[derive(Clone)]
struct SinkMeta {
    name: String,
    device_class: Option<String>,
    device_api: Option<String>,
    node_virtual: bool,
    running: bool,
}

impl SinkMeta {
    /// Physical sinks expose a device API/class; PipeWire virtual sinks
    /// (null-sink, loopback, filter-chain) are tagged `node.virtual` or lack
    /// both properties.
    fn is_physical(&self) -> bool {
        if self.node_virtual {
            return false;
        }
        self.device_class.as_deref() == Some("sound")
            || self
                .device_api
                .as_deref()
                .is_some_and(|api| !api.is_empty())
    }
}

struct AudioState {
    pa_volume: ChannelVolumes,
    pa_source_volume: ChannelVolumes,

    // SINK
    sink_idx: u32,
    sink_valid: bool,
    volume: u16,
    muted: bool,
    port_name: String,
    form_factor: String,
    desc: String,
    monitor: String,
    current_sink_name: String,
    default_sink_name: String,
    default_sink_running: bool,
    current_sink_running: bool,
    sinks: HashMap<String, SinkMeta>,
    only_physical: bool,
    // SOURCE
    source_idx: u32,
    source_valid: bool,
    source_volume: u16,
    source_muted: bool,
    source_port_name: String,
    source_desc: String,
    source_form_factor: String,
    default_source_name: String,

    ignored_sinks: Vec<String>,
    sink_mapping: HashMap<String, String>,

    on_updated_cb: Arc<dyn Fn() + Send + Sync>,
}

impl AudioState {
    fn new(on_updated_cb: Arc<dyn Fn() + Send + Sync>) -> Self {
        let mut pa_volume = ChannelVolumes::default();
        pa_volume.init();
        let mut pa_source_volume = ChannelVolumes::default();
        pa_source_volume.init();
        Self {
            pa_volume,
            pa_source_volume,
            sink_idx: 0,
            sink_valid: false,
            volume: 0,
            muted: false,
            port_name: String::new(),
            form_factor: String::new(),
            desc: String::new(),
            monitor: String::new(),
            current_sink_name: String::new(),
            default_sink_name: String::new(),
            default_sink_running: false,
            current_sink_running: false,
            sinks: HashMap::new(),
            only_physical: false,
            source_idx: 0,
            source_valid: false,
            source_volume: 0,
            source_muted: false,
            source_port_name: String::new(),
            source_desc: String::new(),
            source_form_factor: String::new(),
            default_source_name: String::new(),
            ignored_sinks: Vec::new(),
            sink_mapping: HashMap::new(),
            on_updated_cb,
        }
    }
}

struct Inner {
    mainloop: Mutex<SendMainloop>,
    context: Mutex<Option<Context>>,
    /// Guards against FAILED -> connect -> FAILED recursion / busy loop.
    reconnecting: AtomicBool,
    /// Pending reconnect, or `None`. Only touched with the mainloop lock held
    /// (here, the `reconnect_timer` mutex + PA lock discipline).
    reconnect_timer: Mutex<Option<glib::SourceId>>,
    /// Guards the sink/source state between PulseAudio callbacks and getters.
    /// Not the mainloop lock: callbacks hold that while `on_updated_cb` runs.
    audio_state: Mutex<AudioState>,
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn pa_lock(inner: &Inner) {
    locked(&inner.mainloop).0.lock();
}

fn pa_unlock(inner: &Inner) {
    locked(&inner.mainloop).0.unlock();
}

fn s(v: &Option<std::borrow::Cow<'_, str>>) -> String {
    v.as_deref().unwrap_or("").to_string()
}

fn schedule_reconnect(inner: &Arc<Inner>) {
    // Called with the mainloop lock held.
    let mut timer = locked(&inner.reconnect_timer);
    if timer.is_some() {
        return;
    }
    let inner_for_timer = Arc::clone(inner);
    let id = glib::timeout_add_once(K_RECONNECT_DELAY, move || {
        reconnect_timer_cb(inner_for_timer)
    });
    *timer = Some(id);
}

fn reconnect_timer_cb(inner: Arc<Inner>) {
    // e was one-shot; it is now freed.
    locked(&inner.reconnect_timer).take();
    inner.reconnecting.store(true, Ordering::SeqCst);

    pa_lock(&inner);
    let reconnected = reconnect_context(&inner);
    if !reconnected {
        log::warn!("PulseAudio context reconnect failed; retrying");
        disconnect_context(&inner);
        schedule_reconnect(&inner);
    }
    inner.reconnecting.store(false, Ordering::SeqCst);
    pa_unlock(&inner);
}

/// Reconnect the context without ever panicking; safe to call from PulseAudio
/// callbacks. Returns success.
fn reconnect_context(inner: &Arc<Inner>) -> bool {
    match connect_context(inner) {
        Ok(()) => true,
        Err(e) => {
            log::error!("PulseAudio reconnect failed: {e}");
            false
        }
    }
}

fn disconnect_context(inner: &Inner) {
    if let Some(mut ctx) = locked(&inner.context).take() {
        ctx.disconnect();
    }
    let mut state = locked(&inner.audio_state);
    state.sink_valid = false;
    state.source_valid = false;
}

fn connect_context(inner: &Arc<Inner>) -> Result<(), String> {
    // Create a fresh context with state + subscription callbacks.
    let mut context = {
        let ml_guard = locked(&inner.mainloop);
        Context::new(&ml_guard.0, "waybar").ok_or_else(|| "pa_context_new() failed.".to_string())?
    };

    {
        let inner_for_cb = Arc::clone(inner);
        context.set_state_callback(Some(Box::new(move || {
            context_state_cb(&inner_for_cb);
        })));
    }

    context
        .connect(None, ContextFlagSet::NOFAIL, None)
        .map_err(|e| {
            let errno = context
                .errno()
                .to_string()
                .unwrap_or_else(|| format!("{e}"));
            format!("pa_context_connect() failed: {errno}")
        })?;

    *locked(&inner.context) = Some(context);
    Ok(())
}

fn request_server_info(inner: &Arc<Inner>) {
    let inner_for_cb = Arc::clone(inner);
    let context_lock = locked(&inner.context);
    if let Some(context) = context_lock.as_ref() {
        let introspect = context.introspect();
        let _op = introspect.get_server_info(move |i| server_info_cb(&inner_for_cb, i));
    }
}

fn context_state_cb(inner: &Arc<Inner>) {
    let state = locked(&inner.context).as_ref().map(Context::get_state);
    match state {
        Some(ContextState::Terminated) => {
            // Only quit if this is still the active context; libpulse-binding
            // hides which context fired, so we rely on `context_` ordering.
        }
        Some(ContextState::Ready) => {
            request_server_info(inner);

            let inner_for_cb = Arc::clone(inner);
            let mut context_lock = locked(&inner.context);
            if let Some(context) = context_lock.as_mut() {
                let inner_for_events = Arc::clone(inner);
                context.set_subscribe_callback(Some(Box::new(move |facility, operation, idx| {
                    subscribe_cb(&inner_for_events, facility, operation, idx);
                })));
                let mask = InterestMaskSet::SERVER
                    | InterestMaskSet::SINK
                    | InterestMaskSet::SINK_INPUT
                    | InterestMaskSet::SOURCE
                    | InterestMaskSet::SOURCE_OUTPUT;
                let _op = context.subscribe(mask, Box::new(|_success| {}));
                let _ = inner_for_cb;
            }
        }
        Some(ContextState::Failed) => {
            let errno_is_conn_refused = locked(&inner.context)
                .as_ref()
                .is_some_and(|c| c.errno().0 == PA_ERR_CONNECTIONREFUSED);
            if !errno_is_conn_refused {
                if inner.reconnecting.load(Ordering::SeqCst) {
                    return;
                }
                let errno = locked(&inner.context)
                    .as_ref()
                    .and_then(|c| c.errno().to_string())
                    .unwrap_or_else(|| "unknown".to_string());
                log::debug!(
                    "PulseAudio context failed: {errno}; reconnecting in {} s",
                    K_RECONNECT_DELAY.as_secs()
                );
                disconnect_context(inner);
                schedule_reconnect(inner);
            }
        }
        _ => {}
    }
}

/// Called when an event we subscribed to occurs.
fn subscribe_cb(
    inner: &Arc<Inner>,
    facility: Option<Facility>,
    operation: Option<Operation>,
    idx: u32,
) {
    let Some(facility) = facility else { return };
    let Some(operation) = operation else { return };
    if operation != Operation::Changed {
        return;
    }

    match facility {
        Facility::Server => request_server_info(inner),
        Facility::Sink => {
            let inner_for_cb = Arc::clone(inner);
            let context_lock = locked(&inner.context);
            if let Some(context) = context_lock.as_ref() {
                let introspect = context.introspect();
                let _op = introspect
                    .get_sink_info_by_index(idx, move |result| sink_info_cb(&inner_for_cb, result));
            }
        }
        Facility::SinkInput => {
            let inner_for_cb = Arc::clone(inner);
            let context_lock = locked(&inner.context);
            if let Some(context) = context_lock.as_ref() {
                let introspect = context.introspect();
                let _op = introspect
                    .get_sink_info_list(move |result| sink_info_cb(&inner_for_cb, result));
            }
        }
        Facility::Source => {
            let inner_for_cb = Arc::clone(inner);
            let context_lock = locked(&inner.context);
            if let Some(context) = context_lock.as_ref() {
                let introspect = context.introspect();
                let _op = introspect.get_source_info_by_index(idx, move |result| {
                    source_info_cb(&inner_for_cb, result);
                });
            }
        }
        Facility::SourceOutput => {
            let inner_for_cb = Arc::clone(inner);
            let context_lock = locked(&inner.context);
            if let Some(context) = context_lock.as_ref() {
                let introspect = context.introspect();
                let _op = introspect
                    .get_source_info_list(move |result| source_info_cb(&inner_for_cb, result));
            }
        }
        _ => {}
    }
}

/// Called in response to a volume change request.
fn volume_modify_cb(inner: &Arc<Inner>, success: bool) {
    if success {
        let context_ready = locked(&inner.context)
            .as_ref()
            .is_some_and(|c| c.get_state() == ContextState::Ready);
        if context_ready {
            let sink_idx = locked(&inner.audio_state).sink_idx;
            let inner_for_cb = Arc::clone(inner);
            let context_lock = locked(&inner.context);
            if let Some(context) = context_lock.as_ref() {
                let introspect = context.introspect();
                let _op = introspect.get_sink_info_by_index(sink_idx, move |result| {
                    sink_info_cb(&inner_for_cb, result);
                });
            }
        }
    } else {
        log::debug!("Volume modification failed");
    }
}

fn source_volume_modify_cb(inner: &Arc<Inner>, success: bool) {
    if success {
        let context_ready = locked(&inner.context)
            .as_ref()
            .is_some_and(|c| c.get_state() == ContextState::Ready);
        if context_ready {
            let source_idx = locked(&inner.audio_state).source_idx;
            let inner_for_cb = Arc::clone(inner);
            let context_lock = locked(&inner.context);
            if let Some(context) = context_lock.as_ref() {
                let introspect = context.introspect();
                let _op = introspect.get_source_info_by_index(source_idx, move |result| {
                    source_info_cb(&inner_for_cb, result);
                });
            }
        }
    } else {
        log::debug!("Source volume modification failed");
    }
}

fn resolve_physical_sink(state: &AudioState) -> Option<String> {
    if let Some(default) = state.sinks.get(&state.default_sink_name) {
        if default.is_physical() {
            return Some(default.name.clone());
        }
    }
    let mut physical: Vec<&SinkMeta> = state
        .sinks
        .values()
        .filter(|meta| meta.is_physical())
        .collect();
    // Prefer a running physical sink; sort by name for stable selection.
    physical.sort_by(|a, b| b.running.cmp(&a.running).then_with(|| a.name.cmp(&b.name)));
    physical.first().map(|meta| meta.name.clone())
}

fn store_sink_fields(state: &mut AudioState, i: &SinkInfo<'_>, i_name: &str) -> bool {
    if state.current_sink_name != i_name {
        return false;
    }
    // Safely copy the volume structure.
    if i.volume.is_valid() {
        state.pa_volume = i.volume;
        let volume = i.volume.avg().0 as f32 / Volume::NORMAL.0 as f32;
        state.sink_idx = i.index;
        state.volume = (volume * 100.0).round() as u16;
    } else {
        log::error!("Invalid volume structure received from PulseAudio");
        state.pa_volume.init();
        state.volume = 0;
    }

    state.muted = i.mute;
    state.desc = s(&i.description);
    state.monitor = s(&i.monitor_source_name);
    state.port_name = i
        .active_port
        .as_ref()
        .and_then(|p| p.name.as_deref())
        .unwrap_or("Unknown")
        .to_string();
    state.form_factor = i
        .proplist
        .get_str(PA_PROP_DEVICE_FORM_FACTOR)
        .unwrap_or_default()
        .to_string();
    state.sink_valid = true;
    true
}

/// Called when the requested sink information is ready.
fn sink_info_cb(inner: &Arc<Inner>, result: ListResult<&SinkInfo<'_>>) {
    let i = match result {
        ListResult::Item(i) => i,
        _ => return,
    };

    let running = i.state == SinkState::Running;
    let idle = i.state == SinkState::Idle;
    log::trace!(
        "Sink name {} Running:[{running}] Idle:[{idle}]",
        i.name.as_deref().unwrap_or("")
    );

    let name = i.name.as_deref().unwrap_or("").to_string();
    let i_name = name.clone();
    let meta = SinkMeta {
        name: name.clone(),
        device_class: i
            .proplist
            .get_str("device.class")
            .map(|value| value.to_string()),
        device_api: i
            .proplist
            .get_str("device.api")
            .map(|value| value.to_string()),
        node_virtual: i
            .proplist
            .get_str("node.virtual")
            .is_some_and(|value| value == "true"),
        running,
    };
    let mut state = locked(&inner.audio_state);
    state.sinks.insert(name.clone(), meta);

    if !state.ignored_sinks.is_empty() {
        let description = s(&i.description);
        for ignored_sink in &state.ignored_sinks {
            if *ignored_sink == description {
                if name == state.current_sink_name {
                    // If the current sink happens to be ignored it is never
                    // considered running so it will be replaced.
                    state.current_sink_running = false;
                }
                return;
            }
        }
    }

    if state.only_physical {
        let Some(target) = resolve_physical_sink(&state) else {
            return;
        };
        if i_name != target {
            return;
        }
        if state.current_sink_name != target {
            log::info!(
                "only-physical enabled: using sink {target} instead of default {}",
                state.default_sink_name
            );
            state.current_sink_name = target;
        }
        state.current_sink_running = i.state == SinkState::Running || i.state == SinkState::Idle;
        if store_sink_fields(&mut state, i, &i_name) {
            let on_updated_cb = Arc::clone(&state.on_updated_cb);
            drop(state);
            on_updated_cb();
        }
        return;
    }

    // Resolve which sink to report deterministically, independent of the order
    // in which PulseAudio enumerates sinks during a sink_info_list sweep.
    let mapping = state.sink_mapping.get(&state.default_sink_name).cloned();
    if let Some(mapping_target) = mapping {
        // Only the mapped target sink may write reported volume/mute state.
        if i_name != mapping_target {
            return;
        }
        state.current_sink_name = i_name.clone();
        state.current_sink_running = i.state == SinkState::Running || i.state == SinkState::Idle;
    } else {
        let sink_active = i.state == SinkState::Running || i.state == SinkState::Idle;
        state.default_sink_running = state.default_sink_name == i_name && sink_active;

        if i_name != state.default_sink_name
            && i_name != state.current_sink_name
            && !state.default_sink_running
        {
            return;
        }

        if state.current_sink_name == i_name {
            state.current_sink_running = sink_active;
        }

        if !state.current_sink_running && sink_active {
            state.current_sink_name = i_name.clone();
            state.current_sink_running = true;
        }
    }

    if store_sink_fields(&mut state, i, &i_name) {
        let on_updated_cb = Arc::clone(&state.on_updated_cb);
        drop(state); // release before calling out (unlock).
        on_updated_cb();
    }
}

/// Called when the requested source information is ready.
fn source_info_cb(inner: &Arc<Inner>, result: ListResult<&SourceInfo<'_>>) {
    let i = match result {
        ListResult::Item(i) => i,
        _ => return,
    };

    let i_name = i.name.as_deref().unwrap_or("").to_string();
    let mut state = locked(&inner.audio_state);
    if i_name == state.default_source_name {
        if i.volume.is_valid() {
            state.pa_source_volume = i.volume;
        } else {
            state.pa_source_volume.init();
        }
        let source_volume = i.volume.avg().0 as f32 / Volume::NORMAL.0 as f32;
        state.source_volume = (source_volume * 100.0).round() as u16;
        state.source_idx = i.index;
        state.source_muted = i.mute;
        state.source_desc = s(&i.description);
        state.source_form_factor = i
            .proplist
            .get_str(PA_PROP_DEVICE_FORM_FACTOR)
            .unwrap_or_default()
            .to_string();
        state.source_port_name = i
            .active_port
            .as_ref()
            .and_then(|p| p.name.as_deref())
            .unwrap_or("Unknown")
            .to_string();
        state.source_valid = true;
        let on_updated_cb = Arc::clone(&state.on_updated_cb);
        drop(state);
        on_updated_cb();
    }
}

/// Called when the requested information on the server is ready. Finds the
/// default PulseAudio sink.
fn server_info_cb(inner: &Arc<Inner>, i: &pulse::context::introspect::ServerInfo<'_>) {
    {
        let mut state = locked(&inner.audio_state);
        state.current_sink_name = i.default_sink_name.as_deref().unwrap_or("").to_string();
        state.default_sink_name = i.default_sink_name.as_deref().unwrap_or("").to_string();
        state.default_source_name = i.default_source_name.as_deref().unwrap_or("").to_string();
    }

    let inner_for_sinks = Arc::clone(inner);
    let inner_for_sources = Arc::clone(inner);
    let context_lock = locked(&inner.context);
    if let Some(context) = context_lock.as_ref() {
        let introspect = context.introspect();
        let _sinks =
            introspect.get_sink_info_list(move |result| sink_info_cb(&inner_for_sinks, result));
        let _sources = introspect
            .get_source_info_list(move |result| source_info_cb(&inner_for_sources, result));
    }
}

/// `getInstance()` + `AudioBackend` constructor.
pub struct AudioBackend {
    inner: Arc<Inner>,
}

impl AudioBackend {
    pub fn get_instance(
        on_updated_cb: impl Fn() + Send + Sync + 'static,
    ) -> anyhow::Result<Arc<Self>> {
        Self::new(on_updated_cb)
    }

    pub fn new(on_updated_cb: impl Fn() + Send + Sync + 'static) -> anyhow::Result<Arc<Self>> {
        let on_updated_cb: Arc<dyn Fn() + Send + Sync> = Arc::new(on_updated_cb);
        let mut mainloop =
            Mainloop::new().ok_or_else(|| anyhow::anyhow!("pa_mainloop_new() failed."))?;

        // Lock the mainloop so we can safely connect.
        mainloop.lock();

        let inner = Arc::new(Inner {
            mainloop: Mutex::new(SendMainloop(mainloop)),
            context: Mutex::new(None),
            reconnecting: AtomicBool::new(false),
            reconnect_timer: Mutex::new(None),
            audio_state: Mutex::new(AudioState::new(on_updated_cb)),
        });

        let result = (|| -> anyhow::Result<()> {
            connect_context(&inner).map_err(anyhow::Error::msg)?;
            // Start the mainloop thread.
            let mut ml = locked(&inner.mainloop);
            ml.0.start()
                .map_err(|err| anyhow::anyhow!("pa_mainloop_run() failed: {err:?}"))?;
            Ok(())
        })();

        if let Err(err) = result {
            // The destructor does not run for a throwing constructor; it may
            // have already dropped `context_` on synchronous failure.
            disconnect_context(&inner);
            pa_unlock(&inner);
            // `inner` `Drop` runs; free happens in `SendMainloop::drop`.
            return Err(err.context("AudioBackend constructor failed"));
        }

        pa_unlock(&inner);
        Ok(Arc::new(Self { inner }))
    }

    // ---- volume ----

    pub fn change_volume(
        &self,
        volume: u16,
        min_volume: u16,
        max_volume: u16,
        target: PulseaudioTarget,
    ) {
        self.change_volume_full(volume, min_volume, max_volume, target);
    }

    fn change_volume_full(
        &self,
        mut volume: u16,
        min_volume: u16,
        max_volume: u16,
        target: PulseaudioTarget,
    ) {
        let inner = &self.inner;
        if !context_ready(inner) {
            log::error!("PulseAudio context not ready");
            return;
        }
        let is_source = target == PulseaudioTarget::Source;

        let ref_volume = {
            let state = locked(&inner.audio_state);
            if is_source {
                state.pa_source_volume
            } else {
                state.pa_volume
            }
        };

        let mut pa_volume = ChannelVolumes::default();
        pa_volume.init();

        if ref_volume.is_valid() {
            pa_volume = ref_volume;
        } else {
            pa_volume.set_len(if is_source { 1 } else { 2 });
            log::debug!(
                "Using default volume structure ({} channels)",
                pa_volume.len()
            );
        }

        volume = volume.clamp(min_volume, max_volume);
        let vol_raw = (f64::from(volume) * (f64::from(Volume::NORMAL.0) / 100.0)) as u32;

        let channels = pa_volume.len();
        let values: &mut [Volume] = pa_volume.borrow_mut();
        for slot in values.iter_mut().take(channels as usize) {
            *slot = Volume(vol_raw);
        }

        let sink_idx = locked(&inner.audio_state).sink_idx;
        let source_idx = locked(&inner.audio_state).source_idx;

        let inner_for_cb = Arc::clone(inner);
        pa_lock(inner);
        {
            let context_lock = locked(&inner.context);
            if let Some(context) = context_lock.as_ref() {
                let mut introspect = context.introspect();
                let cb_inner = inner_for_cb.clone();
                let callback = move |success: bool| {
                    if is_source {
                        source_volume_modify_cb(&cb_inner, success);
                    } else {
                        volume_modify_cb(&cb_inner, success);
                    }
                };
                let _op = if is_source {
                    introspect.set_source_volume_by_index(
                        source_idx,
                        &pa_volume,
                        Some(Box::new(callback)),
                    )
                } else {
                    introspect.set_sink_volume_by_index(
                        sink_idx,
                        &pa_volume,
                        Some(Box::new(callback)),
                    )
                };
            }
        }
        pa_unlock(inner);
    }

    /// `changeVolume(ChangeType, step, max_volume, target)`.
    pub fn change_volume_step(
        &self,
        change_type: ChangeType,
        step: f64,
        max_volume: u16,
        target: PulseaudioTarget,
    ) {
        let inner = &self.inner;
        if !context_ready(inner) {
            log::error!("PulseAudio context not ready");
            return;
        }
        let is_source = target == PulseaudioTarget::Source;

        let ref_volume;
        let current_volume;
        {
            let state = locked(&inner.audio_state);
            if is_source {
                ref_volume = state.pa_source_volume;
                current_volume = state.source_volume;
            } else {
                ref_volume = state.pa_volume;
                current_volume = state.volume;
            }
        }

        let mut pa_volume = ChannelVolumes::default();
        pa_volume.init();

        let sink_idx = locked(&inner.audio_state).sink_idx;
        let source_idx = locked(&inner.audio_state).source_idx;
        let inner_for_cb = Arc::clone(inner);

        let volume_tick = f64::from(Volume::NORMAL.0) / 100.0;

        if ref_volume.is_valid() {
            pa_volume = ref_volume;
        } else {
            pa_volume.set_len(if is_source { 1 } else { 2 });
            log::debug!(
                "Using default volume structure ({} channels)",
                pa_volume.len()
            );

            let vol = (f64::from(current_volume) * volume_tick) as u32;
            let channels = pa_volume.len();
            let values: &mut [Volume] = pa_volume.borrow_mut();
            for slot in values.iter_mut().take(channels as usize) {
                *slot = Volume(vol);
            }

            pa_lock(inner);
            {
                let context_lock = locked(&inner.context);
                if let Some(context) = context_lock.as_ref() {
                    let mut introspect = context.introspect();
                    let cb_inner = inner_for_cb.clone();
                    let callback = move |success: bool| {
                        if is_source {
                            source_volume_modify_cb(&cb_inner, success);
                        } else {
                            volume_modify_cb(&cb_inner, success);
                        }
                    };
                    let _op = if is_source {
                        introspect.set_source_volume_by_index(
                            source_idx,
                            &pa_volume,
                            Some(Box::new(callback)),
                        )
                    } else {
                        introspect.set_sink_volume_by_index(
                            sink_idx,
                            &pa_volume,
                            Some(Box::new(callback)),
                        )
                    };
                }
            }
            pa_unlock(inner);
            return;
        }

        let max_volume = max_volume.min(pa_volume_ui_max_u16());

        let change: u32;
        let increase = change_type == ChangeType::Increase;
        if increase && current_volume < max_volume {
            if f64::from(current_volume) + step > f64::from(max_volume) {
                change = ((f64::from(max_volume - current_volume)) * volume_tick).round() as u32;
            } else {
                change = (step * volume_tick).round() as u32;
            }
            let channels = pa_volume.len();
            let values: &mut [Volume] = pa_volume.borrow_mut();
            for slot in values.iter_mut().take(channels as usize) {
                let raised = slot.0.saturating_add(change);
                slot.0 = raised.min(Volume::MAX.0);
            }
        } else if !increase && current_volume > 0 {
            if f64::from(current_volume) - step < 0.0 {
                change = (f64::from(current_volume) * volume_tick).round() as u32;
            } else {
                change = (step * volume_tick).round() as u32;
            }
            let channels = pa_volume.len();
            let values: &mut [Volume] = pa_volume.borrow_mut();
            for slot in values.iter_mut().take(channels as usize) {
                slot.0 = slot.0.saturating_sub(change);
            }
        } else {
            // No change needed.
            return;
        }

        pa_lock(inner);
        {
            let context_lock = locked(&inner.context);
            if let Some(context) = context_lock.as_ref() {
                let mut introspect = context.introspect();
                let cb_inner = inner_for_cb.clone();
                let callback = move |success: bool| {
                    if is_source {
                        source_volume_modify_cb(&cb_inner, success);
                    } else {
                        volume_modify_cb(&cb_inner, success);
                    }
                };
                let _op = if is_source {
                    introspect.set_source_volume_by_index(
                        source_idx,
                        &pa_volume,
                        Some(Box::new(callback)),
                    )
                } else {
                    introspect.set_sink_volume_by_index(
                        sink_idx,
                        &pa_volume,
                        Some(Box::new(callback)),
                    )
                };
            }
        }
        pa_unlock(inner);
    }

    // ---- mute ----

    pub fn get_muted(&self, target: PulseaudioTarget) -> bool {
        let state = locked(&self.inner.audio_state);
        match target {
            PulseaudioTarget::Source => state.source_muted,
            PulseaudioTarget::Sink => state.muted,
        }
    }

    pub fn toggle_sink_mute(&self) {
        self.toggle_sink_mute_value(!locked(&self.inner.audio_state).muted);
    }

    pub fn toggle_sink_mute_value(&self, mute: bool) {
        let inner = &self.inner;
        if !context_ready(inner) {
            return;
        }
        locked(&inner.audio_state).muted = mute;
        let idx = locked(&inner.audio_state).sink_idx;
        let muted = locked(&inner.audio_state).muted;
        pa_lock(inner);
        if let Some(context) = locked(&inner.context).as_ref() {
            let mut introspect = context.introspect();
            let _op = introspect.set_sink_mute_by_index(idx, muted, None);
        }
        pa_unlock(inner);
    }

    pub fn toggle_source_mute(&self) {
        self.toggle_source_mute_value(!locked(&self.inner.audio_state).source_muted);
    }

    pub fn toggle_source_mute_value(&self, mute: bool) {
        let inner = &self.inner;
        if !context_ready(inner) {
            return;
        }
        locked(&inner.audio_state).source_muted = mute;
        let idx = locked(&inner.audio_state).source_idx;
        let muted = locked(&inner.audio_state).source_muted;
        pa_lock(inner);
        if let Some(context) = locked(&inner.context).as_ref() {
            let mut introspect = context.introspect();
            let _op = introspect.set_source_mute_by_index(idx, muted, None);
        }
        pa_unlock(inner);
    }

    pub fn unmute(&self, target: PulseaudioTarget) {
        match target {
            PulseaudioTarget::Source => self.toggle_source_mute_value(false),
            PulseaudioTarget::Sink => self.toggle_sink_mute_value(false),
        }
    }

    // ---- getters ----

    pub fn get_sink_port_name(&self) -> String {
        locked(&self.inner.audio_state).port_name.clone()
    }
    pub fn get_form_factor(&self) -> String {
        locked(&self.inner.audio_state).form_factor.clone()
    }
    pub fn get_source_form_factor(&self) -> String {
        locked(&self.inner.audio_state).source_form_factor.clone()
    }
    pub fn get_sink_desc(&self) -> String {
        locked(&self.inner.audio_state).desc.clone()
    }
    pub fn get_monitor(&self) -> String {
        locked(&self.inner.audio_state).monitor.clone()
    }
    pub fn get_current_sink_name(&self) -> String {
        locked(&self.inner.audio_state).current_sink_name.clone()
    }
    pub fn get_current_sink_running(&self) -> bool {
        locked(&self.inner.audio_state).current_sink_running
    }
    pub fn get_sink_volume(&self) -> u16 {
        locked(&self.inner.audio_state).volume
    }
    pub fn get_sink_muted(&self) -> bool {
        locked(&self.inner.audio_state).muted
    }
    pub fn get_source_volume(&self) -> u16 {
        locked(&self.inner.audio_state).source_volume
    }
    pub fn get_source_muted(&self) -> bool {
        locked(&self.inner.audio_state).source_muted
    }
    pub fn get_source_port_name(&self) -> String {
        locked(&self.inner.audio_state).source_port_name.clone()
    }
    pub fn get_source_desc(&self) -> String {
        locked(&self.inner.audio_state).source_desc.clone()
    }
    pub fn get_default_source_name(&self) -> String {
        locked(&self.inner.audio_state).default_source_name.clone()
    }

    pub fn get_volume(&self, target: PulseaudioTarget) -> u16 {
        let state = locked(&self.inner.audio_state);
        match target {
            PulseaudioTarget::Source => state.source_volume,
            PulseaudioTarget::Sink => state.volume,
        }
    }

    /// Linear-gain resolution of this backend's volume API: `change_volume`
    /// takes percentages of `PA_VOLUME_NORM`, i.e. multiples of `0.01`.
    pub const MIN_VOLUME_STEP_LINEAR: f64 = 1.0 / 100.0;

    /// Whether the PulseAudio context is `Ready`.
    pub fn is_connected(&self) -> bool {
        context_ready(&self.inner)
    }

    /// Whether a default sink/source node has been resolved from PulseAudio.
    /// Mirrors WirePlumber's `isValidNodeId(node_id_)`: the module is hidden
    /// until a usable node exists and after the connection is lost.
    pub fn is_valid_node(&self, target: PulseaudioTarget) -> bool {
        if !context_ready(&self.inner) {
            return false;
        }
        let state = locked(&self.inner.audio_state);
        match target {
            PulseaudioTarget::Source => state.source_valid,
            PulseaudioTarget::Sink => state.sink_valid,
        }
    }

    pub fn is_bluetooth(&self) -> bool {
        let monitor = locked(&self.inner.audio_state).monitor.clone();
        monitor.contains("a2dp_sink") || monitor.contains("a2dp-sink") || monitor.contains("bluez")
    }

    pub fn set_ignored_sinks(&self, config: &serde_json::Value) {
        let mut state = locked(&self.inner.audio_state);
        if let Some(array) = config.as_array() {
            for ignored_sink in array {
                if let Some(name) = ignored_sink.as_str() {
                    state.ignored_sinks.push(name.to_string());
                }
            }
        }
    }

    pub fn set_only_physical(&self, enabled: bool) {
        let changed = {
            let mut state = locked(&self.inner.audio_state);
            let changed = state.only_physical != enabled;
            state.only_physical = enabled;
            if changed && !enabled {
                state.current_sink_name = state.default_sink_name.clone();
            }
            changed
        };
        if changed {
            pa_lock(&self.inner);
            request_server_info(&self.inner);
            pa_unlock(&self.inner);
        }
    }

    pub fn set_sink_mapping(&self, config: &serde_json::Value) {
        let mut state = locked(&self.inner.audio_state);
        if let Some(object) = config.as_object() {
            for (key, value) in object {
                if let Some(mapping) = value.as_str() {
                    // `emplace` does not overwrite existing keys.
                    state
                        .sink_mapping
                        .entry(key.clone())
                        .or_insert_with(|| mapping.to_string());
                }
            }
        }
    }
}

fn context_ready(inner: &Inner) -> bool {
    locked(&inner.context)
        .as_ref()
        .is_some_and(|c| c.get_state() == ContextState::Ready)
}

impl Drop for AudioBackend {
    fn drop(&mut self) {
        let inner = &self.inner;
        pa_lock(inner);
        if let Some(id) = locked(&inner.reconnect_timer).take() {
            crate::util::remove_source(id);
        }
        disconnect_context(inner);
        pa_unlock(inner);
        let mut ml = locked(&inner.mainloop);
        ml.0.stop();
    }
}

// Keep `Proplist` referenced for parity; libpulse exposes it for introspection.
#[allow(
    dead_code,
    reason = "kept for parity; proplist is read via Proplist::get_str"
)]
fn _proplist(_p: &Proplist) {}
