//! Native Wayland layer-shell status-bar surface.
//!
//! Uses `zwlr_layer_shell_v1` for panel placement, `wl_shm` double-buffered
//! ARGB8888 buffers for software presentation, and `wl_seat`/`wl_pointer` for
//! input. The renderer stays identical to the X11 backend: tiny-skia produces
//! premultiplied RGBA, which is swizzled to Wayland's little-endian BGRA.

use std::collections::HashMap;
use std::fs::File;
use std::os::fd::{AsFd as _, FromRawFd as _};
use std::time::{Duration, Instant};

use anyhow::Context as _;
use memmap2::MmapMut;
use wayland_client::backend::WaylandError;
use wayland_client::globals::{GlobalList, GlobalListContents, registry_queue_init};
use wayland_client::protocol::{
    wl_buffer, wl_compositor, wl_keyboard, wl_output, wl_pointer, wl_region, wl_registry, wl_seat,
    wl_shm, wl_shm_pool, wl_surface,
};
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle, WEnum, delegate_noop};
use wayland_protocols::xdg::xdg_output::zv1::client::zxdg_output_manager_v1::ZxdgOutputManagerV1;
use wayland_protocols::xdg::xdg_output::zv1::client::zxdg_output_v1::{self, ZxdgOutputV1};
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_shell_v1::{
    Layer, ZwlrLayerShellV1,
};
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_surface_v1::{
    self, Anchor, KeyboardInteractivity, ZwlrLayerSurfaceV1,
};

use super::{Surface, UiEvent};

/// Layer-shell stacking layer for a bar mode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WaylandLayer {
    #[default]
    Bottom,
    Top,
    Overlay,
}

impl WaylandLayer {
    fn protocol_layer(self) -> Layer {
        match self {
            Self::Bottom => Layer::Bottom,
            Self::Top => Layer::Top,
            Self::Overlay => Layer::Overlay,
        }
    }
}

/// Bar edge on the output.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WaylandPosition {
    #[default]
    Top,
    Bottom,
    Left,
    Right,
}

impl WaylandPosition {
    fn is_vertical(self) -> bool {
        matches!(self, Self::Left | Self::Right)
    }
}

/// Placement settings mirrored from the bar configuration.
///
/// `width`/`height` are the explicitly configured dimensions (`0` = auto),
/// while the surface keeps the live desired size from layout separately.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WaylandLayerConfig {
    pub position: WaylandPosition,
    /// top, right, bottom, left.
    pub margins: [i32; 4],
    pub width: u32,
    pub height: u32,
    pub exclusive: bool,
    pub layer: WaylandLayer,
    /// Popup surfaces are anchored to the top-left corner and positioned by
    /// margins instead of being attached to a bar edge.
    pub popup: bool,
}

impl Default for WaylandLayerConfig {
    fn default() -> Self {
        Self {
            position: WaylandPosition::Top,
            margins: [0; 4],
            width: 0,
            height: 0,
            exclusive: true,
            layer: WaylandLayer::Bottom,
            popup: false,
        }
    }
}

/// Creation options for a Wayland layer surface.
#[derive(Clone, Debug)]
pub struct WaylandSurfaceOptions {
    pub width: u32,
    pub height: u32,
    pub layer_config: WaylandLayerConfig,
    pub output_name: Option<String>,
    pub namespace: String,
    pub input_passthrough: bool,
    /// Request exclusive layer-shell keyboard interactivity while the surface
    /// is mapped (used by popup menus so Escape can dismiss them).
    pub keyboard_interactivity: bool,
}

impl WaylandSurfaceOptions {
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            width: width.max(1),
            height: height.max(1),
            layer_config: WaylandLayerConfig::default(),
            output_name: None,
            namespace: "waybar".to_string(),
            input_passthrough: false,
            keyboard_interactivity: false,
        }
    }
}

/// Discovered output properties, in compositor logical coordinates.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WaylandOutputInfo {
    pub name: String,
    pub identifier: String,
    pub description: String,
    pub width: i32,
    pub height: i32,
    pub x: i32,
    pub y: i32,
    pub scale: i32,
}

/// Returns `true` when a Wayland compositor socket is reachable.
pub fn available() -> bool {
    Connection::connect_to_env().is_ok()
}

/// Enumerates outputs from the active Wayland compositor.
pub fn enumerate_outputs() -> anyhow::Result<Vec<WaylandOutputInfo>> {
    let conn = Connection::connect_to_env().context("cannot connect to Wayland display")?;
    let (globals, mut queue) =
        registry_queue_init::<WaylandState>(&conn).context("Wayland registry init failed")?;
    let qh = queue.handle();
    let mut state = WaylandState::default();
    bind_outputs(&globals, &qh, &mut state)?;
    queue
        .roundtrip(&mut state)
        .context("Wayland output roundtrip failed")?;
    Ok(state
        .outputs
        .iter()
        .map(OutputEntry::info)
        .collect::<Vec<_>>())
}

#[derive(Debug)]
struct OutputEntry {
    output: wl_output::WlOutput,
    _xdg: Option<ZxdgOutputV1>,
    index: usize,
    wl_name: String,
    wl_description: String,
    name: String,
    description: String,
    make: String,
    model: String,
    x: i32,
    y: i32,
    has_position: bool,
    width: i32,
    height: i32,
    mode_width: i32,
    mode_height: i32,
    scale: i32,
    transform: u32,
}

impl OutputEntry {
    fn new(output: wl_output::WlOutput, xdg: Option<ZxdgOutputV1>, index: usize) -> Self {
        Self {
            output,
            _xdg: xdg,
            index,
            wl_name: String::new(),
            wl_description: String::new(),
            name: String::new(),
            description: String::new(),
            make: String::new(),
            model: String::new(),
            x: 0,
            y: 0,
            has_position: false,
            width: 0,
            height: 0,
            mode_width: 0,
            mode_height: 0,
            scale: 1,
            transform: 0,
        }
    }

    fn info(&self) -> WaylandOutputInfo {
        let mut name = if self.name.is_empty() {
            self.wl_name.clone()
        } else {
            self.name.clone()
        };
        if name.is_empty() {
            let base = if self.make.is_empty() && self.model.is_empty() {
                "wayland-output".to_string()
            } else {
                format!("{} {}", self.make, self.model).trim().to_string()
            };
            name = format!("{base}-{}", self.index);
        }
        let description = if self.description.is_empty() {
            self.wl_description.clone()
        } else {
            self.description.clone()
        };
        let identifier = description
            .split_once(" (")
            .map(|(identifier, _)| identifier.to_string())
            .unwrap_or_else(|| description.clone());
        let scale = self.scale.max(1);
        let swap = matches!(self.transform, 1 | 3 | 5 | 7);
        let mut width = self.width;
        let mut height = self.height;
        if width <= 0 || height <= 0 {
            let (mw, mh) = if swap {
                (self.mode_height, self.mode_width)
            } else {
                (self.mode_width, self.mode_height)
            };
            width = if mw > 0 { (mw / scale).max(1) } else { 1920 };
            height = if mh > 0 { (mh / scale).max(1) } else { 1080 };
        }
        WaylandOutputInfo {
            name,
            identifier,
            description,
            width,
            height,
            x: self.x,
            y: self.y,
            scale,
        }
    }
}

#[derive(Default)]
struct WaylandState {
    outputs: Vec<OutputEntry>,
    pointer: Option<wl_pointer::WlPointer>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    pointer_pos: (f64, f64),
    axis_source: Option<wl_pointer::AxisSource>,
    events: Vec<UiEvent>,
    pending_configure: Option<(u32, u32, u32)>,
    closed: bool,
    released_slots: Vec<usize>,
}

fn bind_outputs(
    globals: &GlobalList,
    qh: &QueueHandle<WaylandState>,
    state: &mut WaylandState,
) -> anyhow::Result<()> {
    let manager = globals
        .bind::<ZxdgOutputManagerV1, WaylandState, _>(qh, 1..=3, ())
        .ok();
    let list = globals.contents().clone_list();
    for global in list {
        if global.interface != "wl_output" {
            continue;
        }
        let index = state.outputs.len();
        let version = global.version.min(4);
        let output =
            globals
                .registry()
                .bind::<wl_output::WlOutput, _, _>(global.name, version, qh, index);
        let xdg = manager
            .as_ref()
            .map(|manager| manager.get_xdg_output(&output, qh, index));
        state.outputs.push(OutputEntry::new(output, xdg, index));
    }
    Ok(())
}

fn output_index(data: &usize) -> usize {
    *data
}

fn keycode_to_button(button: u32) -> u32 {
    match button {
        0x110 => 1, // BTN_LEFT
        0x111 => 3, // BTN_RIGHT
        0x112 => 2, // BTN_MIDDLE
        0x113 => 8, // BTN_SIDE / back
        0x114 => 9, // BTN_EXTRA / forward
        0x115 => 9, // BTN_FORWARD
        0x116 => 8, // BTN_BACK
        other => other,
    }
}

fn axis_scale(source: Option<wl_pointer::AxisSource>, value: f64) -> f64 {
    match source {
        Some(wl_pointer::AxisSource::Wheel) | Some(wl_pointer::AxisSource::WheelTilt) | None => {
            value.signum()
        }
        _ => value,
    }
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for WaylandState {
    fn event(
        _state: &mut Self,
        _proxy: &wl_registry::WlRegistry,
        _event: wl_registry::Event,
        _data: &GlobalListContents,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<wl_output::WlOutput, usize> for WaylandState {
    fn event(
        state: &mut Self,
        _proxy: &wl_output::WlOutput,
        event: wl_output::Event,
        data: &usize,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        let Some(entry) = state.outputs.get_mut(output_index(data)) else {
            return;
        };
        match event {
            wl_output::Event::Geometry {
                x,
                y,
                make,
                model,
                transform,
                ..
            } => {
                if !entry.has_position {
                    entry.x = x;
                    entry.y = y;
                    entry.has_position = true;
                }
                entry.make = make;
                entry.model = model;
                entry.transform = match transform {
                    WEnum::Value(value) => value as u32,
                    WEnum::Unknown(other) => other,
                };
            }
            wl_output::Event::Mode {
                flags,
                width,
                height,
                ..
            } => {
                if width > 0
                    && height > 0
                    && matches!(flags, WEnum::Value(wl_output::Mode::Current))
                {
                    entry.mode_width = width;
                    entry.mode_height = height;
                }
            }
            wl_output::Event::Scale { factor } => {
                if factor > 0 {
                    entry.scale = factor;
                }
            }
            wl_output::Event::Name { name } => entry.wl_name = name,
            wl_output::Event::Description { description } => {
                entry.wl_description = description;
            }
            _ => {}
        }
    }
}

impl Dispatch<ZxdgOutputV1, usize> for WaylandState {
    fn event(
        state: &mut Self,
        _proxy: &ZxdgOutputV1,
        event: zxdg_output_v1::Event,
        data: &usize,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        let Some(entry) = state.outputs.get_mut(output_index(data)) else {
            return;
        };
        match event {
            zxdg_output_v1::Event::LogicalPosition { x, y } => {
                entry.x = x;
                entry.y = y;
                entry.has_position = true;
            }
            zxdg_output_v1::Event::LogicalSize { width, height } => {
                entry.width = width;
                entry.height = height;
            }
            zxdg_output_v1::Event::Name { name } => entry.name = name,
            zxdg_output_v1::Event::Description { description } => {
                entry.description = description;
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_seat::WlSeat, ()> for WaylandState {
    fn event(
        state: &mut Self,
        seat: &wl_seat::WlSeat,
        event: wl_seat::Event,
        _data: &(),
        _conn: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(capabilities),
        } = event
        {
            if capabilities.contains(wl_seat::Capability::Pointer) && state.pointer.is_none() {
                state.pointer = Some(seat.get_pointer(qh, ()));
            }
            if capabilities.contains(wl_seat::Capability::Keyboard) && state.keyboard.is_none() {
                state.keyboard = Some(seat.get_keyboard(qh, ()));
            }
        }
    }
}

impl Dispatch<wl_keyboard::WlKeyboard, ()> for WaylandState {
    fn event(
        state: &mut Self,
        _proxy: &wl_keyboard::WlKeyboard,
        event: wl_keyboard::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        if let wl_keyboard::Event::Key {
            key,
            state: WEnum::Value(key_state),
            ..
        } = event
            && matches!(key_state, wl_keyboard::KeyState::Pressed)
            && key == 1
        {
            // Linux evdev KEY_ESC -> XKB keysym Escape.
            state.events.push(UiEvent::KeyPress { keysym: 0xff1b });
        }
    }
}

impl Dispatch<wl_pointer::WlPointer, ()> for WaylandState {
    fn event(
        state: &mut Self,
        _proxy: &wl_pointer::WlPointer,
        event: wl_pointer::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        match event {
            wl_pointer::Event::Enter {
                surface_x,
                surface_y,
                ..
            } => {
                state.pointer_pos = (surface_x, surface_y);
                state.events.push(UiEvent::PointerMove {
                    x: surface_x,
                    y: surface_y,
                });
            }
            wl_pointer::Event::Leave { .. } => {
                state.events.push(UiEvent::PointerLeave);
            }
            wl_pointer::Event::Motion {
                surface_x,
                surface_y,
                ..
            } => {
                state.pointer_pos = (surface_x, surface_y);
                state.events.push(UiEvent::PointerMove {
                    x: surface_x,
                    y: surface_y,
                });
            }
            wl_pointer::Event::Button {
                button,
                state: button_state,
                ..
            } => {
                let button = keycode_to_button(button);
                let (x, y) = state.pointer_pos;
                match button_state {
                    WEnum::Value(wl_pointer::ButtonState::Pressed) => {
                        state.events.push(UiEvent::ButtonPress { button, x, y });
                    }
                    WEnum::Value(wl_pointer::ButtonState::Released) => {
                        state.events.push(UiEvent::ButtonRelease { button, x, y });
                    }
                    _ => {}
                }
            }
            wl_pointer::Event::Axis { axis, value, .. } => {
                let (x, y) = state.pointer_pos;
                let value = axis_scale(state.axis_source, value);
                match axis {
                    WEnum::Value(wl_pointer::Axis::VerticalScroll) => {
                        state.events.push(UiEvent::Scroll {
                            dx: 0.0,
                            dy: value,
                            x,
                            y,
                        });
                    }
                    WEnum::Value(wl_pointer::Axis::HorizontalScroll) => {
                        state.events.push(UiEvent::Scroll {
                            dx: value,
                            dy: 0.0,
                            x,
                            y,
                        });
                    }
                    _ => {}
                }
            }
            wl_pointer::Event::AxisSource {
                axis_source: WEnum::Value(source),
            } => {
                state.axis_source = Some(source);
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_buffer::WlBuffer, usize> for WaylandState {
    fn event(
        state: &mut Self,
        _proxy: &wl_buffer::WlBuffer,
        event: wl_buffer::Event,
        data: &usize,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        if let wl_buffer::Event::Release = event {
            state.released_slots.push(output_index(data));
        }
    }
}

impl Dispatch<ZwlrLayerSurfaceV1, ()> for WaylandState {
    fn event(
        state: &mut Self,
        _proxy: &ZwlrLayerSurfaceV1,
        event: zwlr_layer_surface_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        match event {
            zwlr_layer_surface_v1::Event::Configure {
                serial,
                width,
                height,
            } => {
                state.pending_configure = Some((serial, width, height));
            }
            zwlr_layer_surface_v1::Event::Closed => {
                state.closed = true;
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_surface::WlSurface, ()> for WaylandState {
    fn event(
        _state: &mut Self,
        _proxy: &wl_surface::WlSurface,
        _event: wl_surface::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}

delegate_noop!(WaylandState: ignore wl_compositor::WlCompositor);
delegate_noop!(WaylandState: ignore wl_shm::WlShm);
delegate_noop!(WaylandState: ignore wl_shm_pool::WlShmPool);
delegate_noop!(WaylandState: ignore wl_region::WlRegion);
delegate_noop!(WaylandState: ignore ZxdgOutputManagerV1);
delegate_noop!(WaylandState: ignore ZwlrLayerShellV1);

struct ShmSlot {
    _pool: wl_shm_pool::WlShmPool,
    buffer: wl_buffer::WlBuffer,
    map: MmapMut,
    width: u32,
    height: u32,
    busy: bool,
}

pub struct WaylandSurface {
    conn: Connection,
    queue: EventQueue<WaylandState>,
    qh: QueueHandle<WaylandState>,
    state: WaylandState,
    compositor: wl_compositor::WlCompositor,
    shm: wl_shm::WlShm,
    surface: wl_surface::WlSurface,
    layer_surface: ZwlrLayerSurfaceV1,
    empty_region: wl_region::WlRegion,
    width: u32,
    height: u32,
    desired_width: u32,
    desired_height: u32,
    screen_size: (u32, u32),
    output_origin: (i32, i32),
    layer_config: WaylandLayerConfig,
    configured: bool,
    awaiting_configure: bool,
    mapped: bool,
    closed: bool,
    input_passthrough: bool,
    visible: bool,
    keyboard_interactivity: bool,
    requested_size: (u32, u32),
    slots: Vec<ShmSlot>,
    output_infos: HashMap<String, WaylandOutputInfo>,
}

impl WaylandSurface {
    pub fn new_with_options(options: WaylandSurfaceOptions) -> anyhow::Result<Self> {
        let conn = Connection::connect_to_env().context("cannot connect to Wayland display")?;
        let (globals, mut queue) =
            registry_queue_init::<WaylandState>(&conn).context("Wayland registry init failed")?;
        let qh = queue.handle();

        let compositor = globals
            .bind::<wl_compositor::WlCompositor, _, _>(&qh, 4..=4, ())
            .context("compositor does not support wl_compositor v4")?;
        let shm = globals
            .bind::<wl_shm::WlShm, _, _>(&qh, 1..=1, ())
            .context("compositor does not expose wl_shm")?;
        let layer_shell = globals
            .bind::<ZwlrLayerShellV1, _, _>(&qh, 2..=4, ())
            .context("compositor does not support zwlr_layer_shell_v1")?;

        let mut state = WaylandState::default();
        bind_outputs(&globals, &qh, &mut state)?;
        let _ = globals.bind::<wl_seat::WlSeat, _, _>(&qh, 1..=5, ());

        queue
            .roundtrip(&mut state)
            .context("Wayland initial roundtrip failed")?;

        let outputs: Vec<WaylandOutputInfo> = state.outputs.iter().map(OutputEntry::info).collect();
        let selected_index = match options
            .output_name
            .as_deref()
            .filter(|name| !name.is_empty())
        {
            Some(wanted) => select_output(&outputs, Some(wanted))
                .with_context(|| format!("Wayland output '{wanted}' was not found"))?,
            None => (!state.outputs.is_empty())
                .then_some(0)
                .context("Wayland compositor reports no outputs")?,
        };
        let selected_output = state
            .outputs
            .get(selected_index)
            .map(|entry| entry.output.clone());
        let screen_size = outputs
            .get(selected_index)
            .map(|o| (o.width.max(1) as u32, o.height.max(1) as u32))
            .unwrap_or((1920, 1080));
        let output_origin = outputs
            .get(selected_index)
            .map(|o| (o.x, o.y))
            .unwrap_or((0, 0));
        let output_infos = outputs
            .into_iter()
            .map(|info| (info.name.clone(), info))
            .collect();

        let surface = compositor.create_surface(&qh, ());
        let layer_surface = layer_shell.get_layer_surface(
            &surface,
            selected_output.as_ref(),
            options.layer_config.layer.protocol_layer(),
            options.namespace.clone(),
            &qh,
            (),
        );
        let empty_region = compositor.create_region(&qh, ());

        let desired_width = options.width.max(1);
        let desired_height = options.height.max(1);
        let layer_config = options.layer_config;
        let requested = layer_request_size(&layer_config, desired_width, desired_height);
        apply_layer_properties(&layer_surface, &layer_config, desired_width, desired_height);
        // Pre-created popup surfaces map off-screen once during setup; keep
        // keyboard interactivity off until the surface is actually shown.
        layer_surface.set_keyboard_interactivity(KeyboardInteractivity::None);
        layer_surface.set_size(requested.0, requested.1);
        if options.input_passthrough {
            surface.set_input_region(Some(&empty_region));
        }
        // The initial commit must not carry a buffer; the compositor answers
        // with a configure event.
        surface.commit();
        let _ = conn.flush();

        let mut result = Self {
            conn,
            queue,
            qh,
            state,
            compositor,
            shm,
            surface,
            layer_surface,
            empty_region,
            width: desired_width,
            height: desired_height,
            desired_width,
            desired_height,
            screen_size,
            output_origin,
            layer_config,
            configured: false,
            awaiting_configure: true,
            mapped: false,
            closed: false,
            input_passthrough: options.input_passthrough,
            visible: true,
            keyboard_interactivity: options.keyboard_interactivity,
            requested_size: requested,
            slots: Vec::new(),
            output_infos,
        };
        // Wait for the initial configure so callers can render immediately
        // without a protocol error from attaching a buffer too early.
        if let Err(error) = result.queue.roundtrip(&mut result.state) {
            return Err(anyhow::anyhow!("Wayland initial configure failed: {error}"));
        }
        let closed_initially = result.state.closed;
        result.process_state();
        result.state.events.clear();
        if closed_initially && !result.configured {
            return Err(anyhow::anyhow!(
                "Wayland layer surface closed before initial configure"
            ));
        }
        Ok(result)
    }

    fn flush(&self) {
        let _ = self.conn.flush();
    }

    fn apply_input_region(&self) {
        if self.input_passthrough {
            self.surface.set_input_region(Some(&self.empty_region));
        } else {
            self.surface.set_input_region(None);
        }
        self.surface.commit();
        self.flush();
    }

    fn process_state(&mut self) {
        while let Some((serial, width, height)) = self.state.pending_configure.take() {
            self.layer_surface.ack_configure(serial);
            let next_width = if width > 0 { width } else { self.width }.max(1);
            let next_height = if height > 0 { height } else { self.height }.max(1);
            self.configured = true;
            self.awaiting_configure = false;
            self.desired_width = next_width;
            self.desired_height = next_height;
            if (next_width, next_height) != (self.width, self.height) {
                self.width = next_width;
                self.height = next_height;
                self.state
                    .events
                    .push(UiEvent::Resize(next_width, next_height));
            } else {
                self.state.events.push(UiEvent::Expose);
            }
        }
        if self.state.closed {
            self.state.closed = false;
            self.closed = true;
            self.mapped = false;
            self.state.events.push(UiEvent::Close);
        }
    }

    fn drain_events(&mut self) {
        loop {
            match self.queue.dispatch_pending(&mut self.state) {
                Ok(0) => break,
                Ok(_) => {}
                Err(_) => break,
            }
        }
    }

    fn poll_socket_readable(&self) -> bool {
        use std::os::fd::AsRawFd as _;
        let mut pollfd = libc::pollfd {
            fd: self.conn.as_fd().as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: `pollfd` points to one initialized value and the Wayland
        // socket fd stays valid for the lifetime of `self.conn`.
        let ready = unsafe { libc::poll(&mut pollfd, 1, 0) };
        ready > 0
    }

    fn read_available(&mut self) {
        loop {
            if !self.poll_socket_readable() {
                break;
            }
            match self.queue.prepare_read() {
                Some(guard) => match guard.read() {
                    Ok(_) => {}
                    Err(WaylandError::Io(error))
                        if error.kind() == std::io::ErrorKind::WouldBlock =>
                    {
                        break;
                    }
                    Err(WaylandError::Io(error))
                        if error.kind() == std::io::ErrorKind::Interrupted =>
                    {
                        continue;
                    }
                    Err(_) => break,
                },
                None => break,
            }
        }
        self.drain_events();
    }

    fn make_slot(&self, index: usize, width: u32, height: u32) -> anyhow::Result<ShmSlot> {
        let width = width.max(1);
        let height = height.max(1);
        let stride = width
            .checked_mul(4)
            .context("Wayland buffer width overflow")?;
        let len = stride
            .checked_mul(height)
            .context("Wayland buffer height overflow")?;
        let len_i32 = i32::try_from(len).context("Wayland buffer too large")?;
        let fd = create_memfd(usize::try_from(len).context("Wayland buffer size overflow")?)?;
        // SAFETY: the memfd was just created and sized to `len`; `MmapMut`
        // maps it writable and backs the wl_shm pool for this slot.
        let map =
            unsafe { MmapMut::map_mut(&fd) }.context("mmap Wayland shared-memory buffer failed")?;
        let pool = self.shm.create_pool(fd.as_fd(), len_i32, &self.qh, ());
        let buffer = pool.create_buffer(
            0,
            width as i32,
            height as i32,
            stride as i32,
            wl_shm::Format::Argb8888,
            &self.qh,
            index,
        );
        Ok(ShmSlot {
            _pool: pool,
            buffer,
            map,
            width,
            height,
            busy: false,
        })
    }

    fn append_slot(&mut self, width: u32, height: u32) -> anyhow::Result<usize> {
        let index = self.slots.len();
        let slot = self.make_slot(index, width, height)?;
        self.slots.push(slot);
        Ok(index)
    }

    fn replace_slot(&mut self, index: usize, width: u32, height: u32) -> anyhow::Result<()> {
        let slot = self.make_slot(index, width, height)?;
        if let Some(old) = self.slots.get_mut(index) {
            old.buffer.destroy();
            old._pool.destroy();
            *old = slot;
        }
        Ok(())
    }

    fn remap(&mut self) {
        let requested =
            layer_request_size(&self.layer_config, self.desired_width, self.desired_height);
        self.requested_size = requested;
        apply_layer_properties(
            &self.layer_surface,
            &self.layer_config,
            self.desired_width,
            self.desired_height,
        );
        self.layer_surface.set_size(requested.0, requested.1);
        let keyboard = if self.keyboard_interactivity {
            KeyboardInteractivity::Exclusive
        } else {
            KeyboardInteractivity::None
        };
        self.layer_surface.set_keyboard_interactivity(keyboard);
        if self.input_passthrough {
            self.surface.set_input_region(Some(&self.empty_region));
        } else {
            self.surface.set_input_region(None);
        }
        self.configured = false;
        self.awaiting_configure = true;
        self.mapped = false;
        // A null-buffer umap returns the layer surface to its just-created
        // state; remapping requires a fresh commit-without-buffer roundtrip.
        self.surface.commit();
        self.flush();
    }

    fn apply_layer_config(&mut self) {
        let requested =
            layer_request_size(&self.layer_config, self.desired_width, self.desired_height);
        apply_layer_properties(
            &self.layer_surface,
            &self.layer_config,
            self.desired_width,
            self.desired_height,
        );
        if requested != self.requested_size {
            self.requested_size = requested;
            self.layer_surface.set_size(requested.0, requested.1);
            if self.configured && self.mapped {
                self.awaiting_configure = true;
            }
        }
        self.surface.commit();
        self.flush();
    }
}

fn select_output(outputs: &[WaylandOutputInfo], wanted: Option<&str>) -> Option<usize> {
    let wanted = wanted.filter(|name| !name.is_empty())?;
    outputs
        .iter()
        .position(|output| output.name == wanted || output.identifier == wanted)
        .or_else(|| {
            outputs
                .iter()
                .position(|output| output.name.eq_ignore_ascii_case(wanted))
        })
}

fn layer_request_size(
    config: &WaylandLayerConfig,
    desired_width: u32,
    desired_height: u32,
) -> (u32, u32) {
    if config.popup {
        return (desired_width.max(1), desired_height.max(1));
    }
    let vertical = config.position.is_vertical();
    if vertical {
        let width = desired_width.max(config.width).max(1);
        let height = if config.height > 1 {
            desired_height.max(config.height)
        } else {
            0
        };
        (width, height)
    } else {
        let width = if config.width > 1 {
            desired_width.max(config.width)
        } else {
            0
        };
        let height = desired_height.max(config.height).max(1);
        (width, height)
    }
}

fn apply_layer_properties(
    layer_surface: &ZwlrLayerSurfaceV1,
    config: &WaylandLayerConfig,
    desired_width: u32,
    desired_height: u32,
) {
    let vertical = config.position.is_vertical();
    if config.popup {
        layer_surface.set_anchor(Anchor::Top | Anchor::Left);
        layer_surface.set_layer(config.layer.protocol_layer());
        layer_surface.set_margin(
            config.margins[0],
            config.margins[1],
            config.margins[2],
            config.margins[3],
        );
        // -1 tells the compositor to position the popup relative to the
        // output edges, ignoring the exclusive zones reserved by bar layers.
        layer_surface.set_exclusive_zone(-1);
        return;
    }
    let mut anchors = Anchor::Top | Anchor::Bottom | Anchor::Left | Anchor::Right;
    match config.position {
        WaylandPosition::Left => anchors.remove(Anchor::Right),
        WaylandPosition::Right => anchors.remove(Anchor::Left),
        WaylandPosition::Top => anchors.remove(Anchor::Bottom),
        WaylandPosition::Bottom => anchors.remove(Anchor::Top),
    }
    if vertical && config.height > 1 {
        anchors.remove(Anchor::Top);
        anchors.remove(Anchor::Bottom);
    }
    if !vertical && config.width > 1 {
        anchors.remove(Anchor::Left);
        anchors.remove(Anchor::Right);
    }
    layer_surface.set_anchor(anchors);
    layer_surface.set_layer(config.layer.protocol_layer());
    layer_surface.set_margin(
        config.margins[0],
        config.margins[1],
        config.margins[2],
        config.margins[3],
    );
    let exclusive_zone = if config.exclusive {
        let thickness = if vertical {
            desired_width
        } else {
            desired_height
        };
        thickness as i32
    } else {
        0
    };
    layer_surface.set_exclusive_zone(exclusive_zone);
}

impl Surface for WaylandSurface {
    fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    fn present(&mut self, pixmap: &tiny_skia::Pixmap) {
        if self.closed || !self.configured || self.awaiting_configure || !self.visible {
            return;
        }
        let width = self.width.max(1);
        let height = self.height.max(1);
        if pixmap.width() != width || pixmap.height() != height {
            return;
        }
        self.drain_events();
        let released = std::mem::take(&mut self.state.released_slots);
        for slot_id in released {
            if let Some(slot) = self.slots.get_mut(slot_id) {
                slot.busy = false;
            }
        }
        const MAX_SLOTS: usize = 4;
        let mut same_size = None;
        let mut stale = None;
        for (index, slot) in self.slots.iter().enumerate() {
            if slot.busy {
                continue;
            }
            if slot.width == width && slot.height == height {
                same_size = Some(index);
                break;
            }
            if stale.is_none() {
                stale = Some(index);
            }
        }
        let slot_index = if let Some(index) = same_size {
            index
        } else if let Some(index) = stale {
            if let Err(error) = self.replace_slot(index, width, height) {
                log::warn!("Wayland buffer resize failed: {error}");
                return;
            }
            index
        } else if self.slots.len() < MAX_SLOTS {
            match self.append_slot(width, height) {
                Ok(index) => index,
                Err(error) => {
                    log::warn!("Wayland buffer allocation failed: {error}");
                    return;
                }
            }
        } else {
            // Every buffer is still held by the compositor: drop this frame
            // instead of growing shared memory without bound.
            return;
        };
        {
            let slot = &mut self.slots[slot_index];
            let len = slot.map.len().min(pixmap.data().len());
            let dst_pixels = slot.map[..len].as_chunks_mut::<4>().0;
            let src_pixels = pixmap.data().as_chunks::<4>().0;
            for (dst, src) in dst_pixels.iter_mut().zip(src_pixels) {
                dst[0] = src[2];
                dst[1] = src[1];
                dst[2] = src[0];
                dst[3] = src[3];
            }
            slot.busy = true;
        }
        let buffer = self.slots[slot_index].buffer.clone();
        self.surface.attach(Some(&buffer), 0, 0);
        self.surface
            .damage_buffer(0, 0, width as i32, height as i32);
        self.surface.commit();
        self.mapped = true;
        self.flush();
    }

    fn next_event(&mut self) -> Option<UiEvent> {
        loop {
            self.read_available();
            self.process_state();
            if !self.state.events.is_empty() {
                return Some(self.state.events.remove(0));
            }
            match self.queue.blocking_dispatch(&mut self.state) {
                Ok(_) => {}
                Err(_) => return None,
            }
        }
    }

    fn request_redraw(&mut self) {
        self.surface.commit();
        self.flush();
    }

    fn screen_size(&self) -> (u32, u32) {
        self.screen_size
    }

    fn raw_fd(&self) -> i32 {
        use std::os::fd::AsRawFd as _;
        self.conn.as_fd().as_raw_fd()
    }

    fn poll_events(&mut self) -> Vec<UiEvent> {
        self.read_available();
        self.process_state();
        std::mem::take(&mut self.state.events)
    }

    fn next_event_timeout(&mut self, timeout: Duration) -> Option<UiEvent> {
        let deadline = Instant::now() + timeout;
        loop {
            self.read_available();
            self.process_state();
            if !self.state.events.is_empty() {
                return Some(self.state.events.remove(0));
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return None;
            }
            use std::os::fd::AsRawFd as _;
            let mut pollfd = libc::pollfd {
                fd: self.conn.as_fd().as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            let millis = remaining.as_millis().min(i32::MAX as u128) as i32;
            // SAFETY: `pollfd` points to one initialized pollfd and the
            // Wayland socket stays open for the lifetime of `self.conn`.
            let ready = unsafe { libc::poll(&mut pollfd, 1, millis) };
            if ready < 0 {
                if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                return None;
            }
            if ready == 0 {
                return None;
            }
            if pollfd.revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0 {
                return None;
            }
        }
    }

    fn set_geometry(&mut self, x: i32, y: i32, width: u32, height: u32) {
        let width = width.max(1);
        let height = height.max(1);
        if self.layer_config.popup {
            let margin_top = y.saturating_sub(self.output_origin.1);
            let margin_left = x.saturating_sub(self.output_origin.0);
            self.layer_config.margins[0] = margin_top;
            self.layer_config.margins[3] = margin_left;
            self.layer_surface.set_margin(margin_top, 0, 0, margin_left);
            let size_changed = width != self.desired_width || height != self.desired_height;
            self.desired_width = width;
            self.desired_height = height;
            self.width = width;
            self.height = height;
            if size_changed {
                self.requested_size = (width, height);
                self.layer_surface.set_size(width, height);
                if self.configured {
                    self.awaiting_configure = true;
                }
            }
            self.surface.commit();
            self.flush();
            return;
        }
        if width == self.desired_width && height == self.desired_height {
            return;
        }
        self.desired_width = width;
        self.desired_height = height;
        self.width = width;
        self.height = height;
        let requested = layer_request_size(&self.layer_config, width, height);
        apply_layer_properties(&self.layer_surface, &self.layer_config, width, height);
        if requested != self.requested_size {
            self.requested_size = requested;
            self.layer_surface.set_size(requested.0, requested.1);
            if self.configured {
                self.awaiting_configure = true;
            }
        }
        self.surface.commit();
        self.flush();
    }

    fn set_position(&mut self, x: i32, y: i32) {
        if !self.layer_config.popup {
            return;
        }
        let margin_top = y.saturating_sub(self.output_origin.1);
        let margin_left = x.saturating_sub(self.output_origin.0);
        self.layer_config.margins[0] = margin_top;
        self.layer_config.margins[3] = margin_left;
        self.layer_surface.set_margin(margin_top, 0, 0, margin_left);
        self.surface.commit();
        self.flush();
    }

    fn set_visible(&mut self, visible: bool) {
        if visible == self.visible {
            return;
        }
        if visible {
            self.visible = true;
            self.remap();
        } else {
            self.visible = false;
            if self.mapped {
                self.surface.attach(None, 0, 0);
                self.surface.commit();
                self.flush();
            }
            self.mapped = false;
            self.configured = false;
            self.awaiting_configure = false;
        }
    }

    fn is_mapped(&self) -> bool {
        self.mapped
    }

    fn grab_pointer(&self) -> bool {
        false
    }

    fn ungrab_pointer(&mut self) {}

    fn set_strut(&mut self, _strut: [u32; 4], _partial: [u32; 12]) {}

    fn set_input_passthrough(&mut self, passthrough: bool) {
        if self.input_passthrough == passthrough {
            return;
        }
        self.input_passthrough = passthrough;
        self.apply_input_region();
    }

    fn set_stack_above(&mut self, _above: bool) {}

    fn set_title(&mut self, _title: &str) {}

    fn set_cursor(&mut self, _name: &str) {}

    fn window_id(&self) -> u32 {
        0
    }

    fn is_wayland(&self) -> bool {
        true
    }

    fn configure_layer(&mut self, config: &WaylandLayerConfig) {
        if self.layer_config == *config {
            return;
        }
        self.layer_config = config.clone();
        self.apply_layer_config();
    }
}

impl Drop for WaylandSurface {
    fn drop(&mut self) {
        self.layer_surface.destroy();
        self.surface.destroy();
        self.empty_region.destroy();
        for slot in &self.slots {
            slot.buffer.destroy();
            slot._pool.destroy();
        }
        let _ = self.compositor;
        let _ = self.shm;
        let _ = self.qh;
        let _ = self.output_infos;
        self.flush();
    }
}

fn create_memfd(len: usize) -> anyhow::Result<File> {
    let name = c"waybar-wayland-shm";
    // SAFETY: `name` is a valid NUL-terminated C string and `memfd_create`
    // takes no borrowed memory.
    let fd =
        unsafe { libc::memfd_create(name.as_ptr(), libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING) };
    anyhow::ensure!(fd >= 0, "memfd_create failed");
    // SAFETY: `fd` is a freshly created, owned file descriptor just returned
    // by `memfd_create`; wrapping it in `File` takes sole ownership.
    let file = unsafe { File::from_raw_fd(fd) };
    file.set_len(len as u64)
        .context("ftruncate Wayland shm file failed")?;
    Ok(file)
}
