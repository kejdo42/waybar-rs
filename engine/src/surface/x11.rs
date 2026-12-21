//! X11 status-bar surface: EWMH dock window + ZPixmap upload.
//!
//! The buffer is drawn by tiny-skia (premultiplied RGBA8) and converted to
//! the server's 32-bit ZPixmap byte order. MIT-SHM acceleration is added on
//! top of the same `present` boundary.

use std::collections::HashMap;
use std::os::fd::AsRawFd as _;
use std::time::{Duration, Instant};

use anyhow::Context as _;
use x11rb::connection::Connection as _;
use x11rb::protocol::shm::{self, ConnectionExt as _};
use x11rb::protocol::xproto::{
    AtomEnum, ChangeWindowAttributesAux, ClientMessageEvent, ColormapAlloc, ConfigureWindowAux,
    ConnectionExt as _, CreateGCAux, CreateWindowAux, EventMask, ImageFormat, PropMode,
    VisualClass, WindowClass,
};
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

use super::{Surface, UiEvent};

/// Creation options for an X11 surface.
///
/// `X11SurfaceOptions::new` gives the dock-window defaults used by the
/// standalone demo; the bar fills the geometry/strut fields from its config,
/// and popups set `override_redirect` and clear `dock`.
#[derive(Clone, Debug)]
pub struct X11SurfaceOptions {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    /// Create an EWMH dock window (window type/state/desktop/motif hints).
    pub dock: bool,
    /// Override-redirect window (tooltips, menus), bypassing the WM.
    pub override_redirect: bool,
    pub visible: bool,
    pub title: String,
    pub class_instance: String,
    pub class_class: String,
    pub strut: [u32; 4],
    pub strut_partial: [u32; 12],
    pub input_passthrough: bool,
    pub stack_above: bool,
    /// Compute a full-width top strut partial from `strut` and the screen
    /// width (used by `X11Surface::new`).
    pub auto_strut_partial: bool,
}

impl X11SurfaceOptions {
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            x: 0,
            y: 0,
            width,
            height,
            dock: true,
            override_redirect: false,
            visible: true,
            title: "waybar-engine".to_string(),
            class_instance: "waybar".to_string(),
            class_class: "Waybar".to_string(),
            strut: [0, 0, height, 0],
            strut_partial: [0; 12],
            input_passthrough: false,
            stack_above: false,
            auto_strut_partial: true,
        }
    }
}

pub struct X11Surface {
    conn: RustConnection,
    window: u32,
    gc: u32,
    width: u32,
    height: u32,
    depth: u8,
    colormap: Option<u32>,
    wm_delete: u32,
    shm: Option<ShmBuffer>,
    dock: bool,
    override_redirect: bool,
    mapped: bool,
    screen_width: u32,
    screen_height: u32,
    cursors: HashMap<String, u32>,
    cursor_font: Option<u32>,
    current_cursor: Option<u32>,
    input_passthrough: bool,
}

/// SysV shared-memory buffer mirrored into an X11 pixmap.
struct ShmBuffer {
    seg: shm::Seg,
    shmid: i32,
    addr: *mut u8,
    len: usize,
    pixmap: u32,
}

impl X11Surface {
    pub fn new(width: u32, height: u32) -> anyhow::Result<Self> {
        let mut options = X11SurfaceOptions::new(width, height);
        options.title = "waybar-engine".to_string();
        Self::new_with_options(options)
    }

    pub fn new_with_options(options: X11SurfaceOptions) -> anyhow::Result<Self> {
        let width = options.width.max(1);
        let height = options.height.max(1);
        let (conn, screen_num) = x11rb::connect(None).context("cannot connect to X11")?;
        let screen = &conn.setup().roots[screen_num];
        let root = screen.root;
        // Prefer a 32-bit TrueColor visual so rounded corners and translucent
        // CSS colors composite against the desktop, as GTK does on Wayland
        // and on compositing X11 sessions.
        let (depth, visual) =
            find_argb_visual(&conn, screen_num).unwrap_or((screen.root_depth, screen.root_visual));
        let colormap = if visual != screen.root_visual {
            let colormap = conn.generate_id().context("no colormap id")?;
            conn.create_colormap(ColormapAlloc::NONE, colormap, root, visual)
                .context("create_colormap failed")?;
            Some(colormap)
        } else {
            None
        };

        let window = conn.generate_id().context("no window id")?;
        let mut aux = CreateWindowAux::new()
            .background_pixel(0)
            .border_pixel(0)
            .event_mask(
                EventMask::EXPOSURE
                    | EventMask::BUTTON_PRESS
                    | EventMask::BUTTON_RELEASE
                    | EventMask::KEY_PRESS
                    | EventMask::POINTER_MOTION
                    | EventMask::STRUCTURE_NOTIFY
                    | EventMask::ENTER_WINDOW
                    | EventMask::LEAVE_WINDOW,
            );
        if options.override_redirect {
            aux = aux.override_redirect(1u32);
        }
        if let Some(colormap) = colormap {
            aux = aux.colormap(colormap);
        }
        conn.create_window(
            depth,
            window,
            root,
            options.x.max(i32::from(i16::MIN)) as i16,
            options.y.max(i32::from(i16::MIN)) as i16,
            width.min(u32::from(u16::MAX)) as u16,
            height.min(u32::from(u16::MAX)) as u16,
            0,
            WindowClass::INPUT_OUTPUT,
            visual,
            &aux,
        )
        .context("create_window failed")?;

        let gc = conn.generate_id().context("no gc id")?;
        conn.create_gc(gc, window, &CreateGCAux::new())
            .context("create_gc failed")?;

        let wm_delete = intern(&conn, "WM_DELETE_WINDOW")?;
        if !options.override_redirect {
            conn.change_property32(
                PropMode::REPLACE,
                window,
                intern(&conn, "WM_PROTOCOLS")?,
                AtomEnum::ATOM,
                &[wm_delete],
            )
            .context("WM_PROTOCOLS failed")?;
        }

        if options.dock {
            let mut strut = options.strut;
            let mut partial = options.strut_partial;
            if options.auto_strut_partial {
                let screen_width = u32::from(conn.setup().roots[screen_num].width_in_pixels);
                partial = [
                    strut[0],
                    strut[1],
                    strut[2],
                    strut[3],
                    0,
                    0,
                    0,
                    0,
                    0,
                    screen_width.saturating_sub(1),
                    0,
                    0,
                ];
                let _ = &mut strut;
            }
            set_dock_properties(
                &conn,
                window,
                &options.title,
                &options.class_instance,
                &options.class_class,
                strut,
                partial,
            )?;
        } else {
            set_window_name(&conn, window, &options.title)?;
            set_wm_class(&conn, window, &options.class_instance, &options.class_class)?;
        }

        // Pixel-exact placement; KWin otherwise centres a small dock.
        conn.configure_window(
            window,
            &ConfigureWindowAux::new()
                .x(options.x)
                .y(options.y)
                .width(width)
                .height(height),
        )
        .context("configure_window failed")?;
        if options.dock {
            // Clear size hints so the WM never locks the bar to a fixed size;
            // `_NET_WM_STRUT` + ConfigureWindow control the dock geometry.
            let hints = x11rb::properties::WmSizeHints::new();
            let _ = hints.set_normal_hints(&conn, window);
        }

        let shm = if std::env::var_os("WAYBAR_ENGINE_NO_SHM").is_some() {
            None
        } else {
            ShmBuffer::new(&conn, window, width, height, depth).ok()
        };

        let screen_width = u32::from(conn.setup().roots[screen_num].width_in_pixels);
        let screen_height = u32::from(conn.setup().roots[screen_num].height_in_pixels);
        let mut surface = Self {
            conn,
            window,
            gc,
            width,
            height,
            depth,
            colormap,
            wm_delete,
            shm,
            dock: options.dock,
            override_redirect: options.override_redirect,
            mapped: false,
            screen_width,
            screen_height,
            cursors: HashMap::new(),
            cursor_font: None,
            current_cursor: None,
            input_passthrough: options.input_passthrough,
        };
        if options.input_passthrough {
            set_input_passthrough(&surface.conn, surface.window, true);
        }
        if options.stack_above {
            surface.raise_above();
        }
        if options.visible {
            surface.set_visible(true);
        } else {
            surface.conn.flush().context("flush failed")?;
        }

        Ok(surface)
    }

    pub fn window_id(&self) -> u32 {
        self.window
    }

    pub fn screen_size(&self) -> (u32, u32) {
        (self.screen_width, self.screen_height)
    }

    pub fn raw_fd(&self) -> i32 {
        self.conn.stream().as_raw_fd()
    }

    /// Drains all pending X11 events without blocking.
    pub fn poll_events(&mut self) -> Vec<UiEvent> {
        let mut events = Vec::new();
        loop {
            match self.conn.poll_for_event() {
                Ok(Some(event)) => {
                    if let Some(event) = self.translate_event(event) {
                        events.push(event);
                    }
                }
                Ok(None) => break,
                Err(_) => break,
            }
        }
        events
    }

    fn raise_above(&self) {
        let _ = self.conn.configure_window(
            self.window,
            &ConfigureWindowAux::new().stack_mode(x11rb::protocol::xproto::StackMode::ABOVE),
        );
        let _ = self.conn.flush();
    }

    pub fn set_stack_above(&mut self, above: bool) {
        if above {
            self.raise_above();
        }
    }

    pub fn set_visible(&mut self, visible: bool) {
        if visible == self.mapped {
            return;
        }
        let result = if visible {
            self.conn.map_window(self.window)
        } else {
            self.conn.unmap_window(self.window)
        };
        if result.is_ok() {
            self.mapped = visible;
        }
        let _ = self.conn.flush();
    }

    pub fn is_mapped(&self) -> bool {
        self.mapped
    }

    /// Actively grabs the pointer on this surface so popup menus receive
    /// clicks outside their bounds (used to dismiss on outside click).
    /// Returns `true` only when the server granted the grab; a press that
    /// opened the popup still holds the X11 implicit button grab, so the
    /// first attempt returns `AlreadyGrabbed` and must be retried on release.
    pub fn grab_pointer(&self) -> bool {
        use x11rb::protocol::xproto::{GrabMode, GrabStatus};
        let granted = match self.conn.grab_pointer(
            false,
            self.window,
            EventMask::BUTTON_PRESS
                | EventMask::BUTTON_RELEASE
                | EventMask::POINTER_MOTION
                | EventMask::ENTER_WINDOW
                | EventMask::LEAVE_WINDOW,
            GrabMode::ASYNC,
            GrabMode::ASYNC,
            x11rb::NONE,
            x11rb::NONE,
            x11rb::CURRENT_TIME,
        ) {
            Ok(cookie) => matches!(
                cookie.reply(),
                Ok(reply) if reply.status == GrabStatus::SUCCESS
            ),
            Err(_) => false,
        };
        let _ = self.conn.flush();
        granted
    }

    pub fn ungrab_pointer(&self) {
        let _ = self.conn.ungrab_pointer(x11rb::CURRENT_TIME);
        let _ = self.conn.flush();
    }

    /// Grabs the keyboard while a popup menu is visible so Escape reaches the
    /// menu even though override-redirect popups never take input focus.
    pub fn grab_keyboard(&self) -> bool {
        use x11rb::protocol::xproto::{GrabMode, GrabStatus};
        let granted = match self.conn.grab_keyboard(
            false,
            self.window,
            x11rb::CURRENT_TIME,
            GrabMode::ASYNC,
            GrabMode::ASYNC,
        ) {
            Ok(cookie) => matches!(
                cookie.reply(),
                Ok(reply) if reply.status == GrabStatus::SUCCESS
            ),
            Err(_) => false,
        };
        let _ = self.conn.flush();
        granted
    }

    pub fn ungrab_keyboard(&self) {
        let _ = self.conn.ungrab_keyboard(x11rb::CURRENT_TIME);
        let _ = self.conn.flush();
    }

    pub fn set_geometry(&mut self, x: i32, y: i32, width: u32, height: u32) {
        let width = width.max(1);
        let height = height.max(1);
        let _ = self.conn.configure_window(
            self.window,
            &ConfigureWindowAux::new()
                .x(x)
                .y(y)
                .width(width)
                .height(height),
        );
        if width != self.width || height != self.height {
            self.width = width;
            self.height = height;
            self.rebuild_shm();
            // The input shape was copied from the pre-resize bounding shape
            // when passthrough was last toggled off; XShape does not follow
            // later window resizes, so a grown bar would only receive clicks
            // in its original rectangle. Reapply it against the new geometry.
            if !self.input_passthrough {
                set_input_passthrough(&self.conn, self.window, false);
            }
        }
        let _ = self.conn.flush();
    }

    pub fn set_position(&mut self, x: i32, y: i32) {
        let _ = self
            .conn
            .configure_window(self.window, &ConfigureWindowAux::new().x(x).y(y));
        let _ = self.conn.flush();
    }

    fn rebuild_shm(&mut self) {
        if let Some(mut shm) = self.shm.take() {
            let _ = self.conn.shm_detach(shm.seg);
            let _ = self.conn.free_pixmap(shm.pixmap);
            shm.seg = 0;
            drop(shm);
        }
        if std::env::var_os("WAYBAR_ENGINE_NO_SHM").is_none() {
            self.shm =
                ShmBuffer::new(&self.conn, self.window, self.width, self.height, self.depth).ok();
        }
    }

    pub fn set_strut(&mut self, strut: [u32; 4], partial: [u32; 12]) {
        if !self.dock {
            return;
        }
        let set = || -> anyhow::Result<()> {
            let atom_strut = intern(&self.conn, "_NET_WM_STRUT")?;
            let atom_partial = intern(&self.conn, "_NET_WM_STRUT_PARTIAL")?;
            self.conn.change_property32(
                PropMode::REPLACE,
                self.window,
                atom_strut,
                AtomEnum::CARDINAL,
                &strut,
            )?;
            self.conn.change_property32(
                PropMode::REPLACE,
                self.window,
                atom_partial,
                AtomEnum::CARDINAL,
                &partial,
            )?;
            self.conn.flush()?;
            Ok(())
        };
        if let Err(error) = set() {
            log::debug!("set_strut failed: {error}");
        }
    }

    pub fn set_input_passthrough(&mut self, passthrough: bool) {
        self.input_passthrough = passthrough;
        set_input_passthrough(&self.conn, self.window, passthrough);
    }

    pub fn set_title(&mut self, title: &str) {
        let _ = set_window_name(&self.conn, self.window, title);
        let _ = self.conn.flush();
    }

    /// Applies an X11 cursor shape (`default`, `pointer`, `text`, `wait`) to
    /// the dock window, caching glyph cursors created from the cursor font.
    pub fn set_cursor(&mut self, name: &str) {
        let (key, glyph) = match name {
            "pointer" | "hand" | "hand2" | "grab" | "grabbing" => ("pointer", 60u16),
            "text" | "xterm" | "ibeam" => ("text", 152u16),
            "wait" | "watch" | "busy" | "progress" => ("wait", 150u16),
            _ => ("default", 68u16),
        };
        let cursor = if let Some(cursor) = self.cursors.get(key).copied() {
            cursor
        } else {
            // `XCreateFontCursor` opens the built-in "cursor" font resource
            // and creates a glyph cursor from it; passing the atom directly
            // as a font id results in BadFont/BadCursor errors.
            let font = if let Some(font) = self.cursor_font {
                font
            } else {
                let Ok(font) = self.conn.generate_id() else {
                    return;
                };
                let Ok(cookie) = self.conn.open_font(font, b"cursor") else {
                    return;
                };
                if cookie.check().is_err() {
                    return;
                }
                self.cursor_font = Some(font);
                font
            };
            let Ok(cursor) = self.conn.generate_id() else {
                return;
            };
            let Ok(cookie) = self.conn.create_glyph_cursor(
                cursor,
                font,
                font,
                glyph,
                glyph.saturating_add(1),
                0,
                0,
                0,
                0xffff,
                0xffff,
                0xffff,
            ) else {
                return;
            };
            if cookie.check().is_err() {
                return;
            }
            self.cursors.insert(key.to_string(), cursor);
            cursor
        };
        if self.current_cursor == Some(cursor) {
            return;
        }
        let _ = self.conn.change_window_attributes(
            self.window,
            &ChangeWindowAttributesAux::new().cursor(cursor),
        );
        let _ = self.conn.flush();
        self.current_cursor = Some(cursor);
    }
}

impl ShmBuffer {
    fn new(
        conn: &RustConnection,
        window: u32,
        width: u32,
        height: u32,
        depth: u8,
    ) -> anyhow::Result<Self> {
        conn.shm_query_version()
            .context("MIT-SHM unavailable")?
            .reply()
            .context("MIT-SHM query failed")?;

        let len = width as usize * height as usize * 4;
        // SAFETY: `shmget` creates a fresh private segment of `len` bytes.
        let shmid = unsafe { libc::shmget(libc::IPC_PRIVATE, len, libc::IPC_CREAT | 0o600) };
        anyhow::ensure!(shmid >= 0, "shmget failed");
        // SAFETY: `shmid` is a valid segment and a null address asks the
        // kernel to choose a page-aligned mapping.
        let addr = unsafe { libc::shmat(shmid, std::ptr::null(), 0) };
        anyhow::ensure!(addr as isize != -1, "shmat failed");
        let addr = addr.cast::<u8>();

        let seg = conn.generate_id().context("no shm seg id")?;
        conn.shm_attach(seg, shmid as u32, false)
            .context("shm_attach failed")?
            .check()
            .context("shm_attach check failed")?;

        let pixmap = conn.generate_id().context("no shm pixmap id")?;
        conn.shm_create_pixmap(pixmap, window, width as u16, height as u16, depth, seg, 0)
            .context("shm_create_pixmap failed")?
            .check()
            .context("shm_create_pixmap check failed")?;

        Ok(Self {
            seg,
            shmid,
            addr,
            len,
            pixmap,
        })
    }

    fn write(&mut self, pixmap: &tiny_skia::Pixmap) {
        let len = self.len.min(pixmap.data().len());
        // SAFETY: `addr` points at a live mapping of at least `self.len`
        // bytes; `len` is bounded by both the mapping and the source slice,
        // and the mapping is not aliased by any Rust reference.
        let destination = unsafe { std::slice::from_raw_parts_mut(self.addr, len) };
        for (out, pixel) in destination
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(pixmap.data().as_chunks::<4>().0)
        {
            // tiny-skia: premultiplied R,G,B,A. X11 little-endian ZPixmap
            // stores BGRA; ARGB32 visuals keep the alpha byte.
            out[0] = pixel[2];
            out[1] = pixel[1];
            out[2] = pixel[0];
            out[3] = pixel[3];
        }
    }
}

impl Drop for ShmBuffer {
    fn drop(&mut self) {
        // SAFETY: `addr` is the mapping returned by `shmat` and is detached
        // exactly once here; `shmid` is the segment created in `new`.
        // SAFETY: `self.addr` is the address returned by `shmat` for this
        // mapping and has not been detached yet.
        unsafe {
            libc::shmdt(self.addr.cast());
        }
        // SAFETY: `self.shmid` identifies the System V segment owned by this
        // mapping; removing it after detaching avoids leaks or double-removal.
        unsafe {
            libc::shmctl(self.shmid, libc::IPC_RMID, std::ptr::null_mut());
        }
    }
}

/// Finds a 32-bit TrueColor visual, if the server exposes one.
fn find_argb_visual(conn: &RustConnection, screen_num: usize) -> Option<(u8, u32)> {
    let screen = &conn.setup().roots[screen_num];
    for depth in &screen.allowed_depths {
        if depth.depth != 32 {
            continue;
        }
        for visual in &depth.visuals {
            if visual.class == VisualClass::TRUE_COLOR {
                return Some((32, visual.visual_id));
            }
        }
    }
    None
}

fn intern(conn: &RustConnection, name: &str) -> anyhow::Result<u32> {
    Ok(conn
        .intern_atom(false, name.as_bytes())
        .context("intern_atom failed")?
        .reply()
        .context("intern_atom reply failed")?
        .atom)
}

fn set_window_name(conn: &RustConnection, window: u32, title: &str) -> anyhow::Result<()> {
    conn.change_property8(
        PropMode::REPLACE,
        window,
        AtomEnum::WM_NAME,
        AtomEnum::STRING,
        title.as_bytes(),
    )
    .context("WM_NAME failed")?;
    conn.change_property8(
        PropMode::REPLACE,
        window,
        intern(conn, "_NET_WM_NAME")?,
        intern(conn, "UTF8_STRING")?,
        title.as_bytes(),
    )
    .context("_NET_WM_NAME failed")?;
    Ok(())
}

fn set_wm_class(
    conn: &RustConnection,
    window: u32,
    instance: &str,
    class: &str,
) -> anyhow::Result<()> {
    let mut bytes = Vec::with_capacity(instance.len() + class.len() + 2);
    bytes.extend_from_slice(instance.as_bytes());
    bytes.push(0);
    bytes.extend_from_slice(class.as_bytes());
    bytes.push(0);
    conn.change_property8(
        PropMode::REPLACE,
        window,
        AtomEnum::WM_CLASS,
        AtomEnum::STRING,
        &bytes,
    )
    .context("WM_CLASS failed")?;
    Ok(())
}

fn set_dock_properties(
    conn: &RustConnection,
    window: u32,
    title: &str,
    class_instance: &str,
    class_class: &str,
    strut: [u32; 4],
    partial: [u32; 12],
) -> anyhow::Result<()> {
    let atom = |name: &str| intern(conn, name);
    let atom_type = atom("_NET_WM_WINDOW_TYPE")?;
    let atom_dock = atom("_NET_WM_WINDOW_TYPE_DOCK")?;
    conn.change_property32(
        PropMode::REPLACE,
        window,
        atom_type,
        AtomEnum::ATOM,
        &[atom_dock],
    )
    .context("_NET_WM_WINDOW_TYPE failed")?;

    let state = atom("_NET_WM_STATE")?;
    let states = [
        atom("_NET_WM_STATE_STICKY")?,
        atom("_NET_WM_STATE_ABOVE")?,
        atom("_NET_WM_STATE_SKIP_TASKBAR")?,
        atom("_NET_WM_STATE_SKIP_PAGER")?,
    ];
    conn.change_property32(PropMode::REPLACE, window, state, AtomEnum::ATOM, &states)
        .context("_NET_WM_STATE failed")?;

    conn.change_property32(
        PropMode::REPLACE,
        window,
        atom("_NET_WM_DESKTOP")?,
        AtomEnum::CARDINAL,
        &[0xFFFF_FFFF],
    )
    .context("_NET_WM_DESKTOP failed")?;

    conn.change_property32(
        PropMode::REPLACE,
        window,
        atom("_NET_WM_STRUT")?,
        AtomEnum::CARDINAL,
        &strut,
    )
    .context("_NET_WM_STRUT failed")?;
    conn.change_property32(
        PropMode::REPLACE,
        window,
        atom("_NET_WM_STRUT_PARTIAL")?,
        AtomEnum::CARDINAL,
        &partial,
    )
    .context("_NET_WM_STRUT_PARTIAL failed")?;

    set_window_name(conn, window, title)?;
    set_wm_class(conn, window, class_instance, class_class)?;

    conn.change_property32(
        PropMode::REPLACE,
        window,
        atom("_MOTIF_WM_HINTS")?,
        AtomEnum::CARDINAL,
        &[2, 0, 0, 0, 0],
    )
    .context("_MOTIF_WM_HINTS failed")?;

    Ok(())
}

impl Surface for X11Surface {
    fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    fn present(&mut self, pixmap: &tiny_skia::Pixmap) {
        let depth = self.depth;
        let size_matches = pixmap.width() == self.width && pixmap.height() == self.height;
        let mut presented = false;
        if size_matches && let Some(shm) = &mut self.shm {
            shm.write(pixmap);
            if self
                .conn
                .shm_put_image(
                    shm.pixmap,
                    self.gc,
                    pixmap.width() as u16,
                    pixmap.height() as u16,
                    0,
                    0,
                    pixmap.width() as u16,
                    pixmap.height() as u16,
                    0,
                    0,
                    depth,
                    u8::from(ImageFormat::Z_PIXMAP),
                    false,
                    shm.seg,
                    0,
                )
                .is_ok()
            {
                // Do not synchronize after every frame: requests on this
                // connection execute in order, so copy_area sees the
                // updated SHM pixmap without a blocking round-trip.
                let _ = self.conn.copy_area(
                    shm.pixmap,
                    self.window,
                    self.gc,
                    0,
                    0,
                    0,
                    0,
                    pixmap.width() as u16,
                    pixmap.height() as u16,
                );
                presented = true;
            }
        }
        if !presented {
            let mut data = Vec::with_capacity(pixmap.data().len());
            for pixel in pixmap.data().as_chunks::<4>().0 {
                data.extend_from_slice(&[pixel[2], pixel[1], pixel[0], pixel[3]]);
            }
            if let Ok(cookie) = self.conn.put_image(
                ImageFormat::Z_PIXMAP,
                self.window,
                self.gc,
                pixmap.width() as u16,
                pixmap.height() as u16,
                0,
                0,
                0,
                self.depth,
                &data,
            ) {
                let _ = cookie.check();
            }
        }
        let _ = self.conn.flush();
    }

    fn next_event(&mut self) -> Option<UiEvent> {
        loop {
            let event = self.conn.wait_for_event().ok()?;
            if let Some(event) = self.translate_event(event) {
                return Some(event);
            }
        }
    }

    fn request_redraw(&mut self) {
        let _ = self.conn.clear_area(true, self.window, 0, 0, 0, 0);
        let _ = self.conn.flush();
    }

    fn screen_size(&self) -> (u32, u32) {
        X11Surface::screen_size(self)
    }

    fn raw_fd(&self) -> i32 {
        X11Surface::raw_fd(self)
    }

    fn poll_events(&mut self) -> Vec<UiEvent> {
        X11Surface::poll_events(self)
    }

    fn next_event_timeout(&mut self, timeout: Duration) -> Option<UiEvent> {
        X11Surface::next_event_timeout(self, timeout)
    }

    fn set_geometry(&mut self, x: i32, y: i32, width: u32, height: u32) {
        X11Surface::set_geometry(self, x, y, width, height);
    }

    fn set_position(&mut self, x: i32, y: i32) {
        X11Surface::set_position(self, x, y);
    }

    fn set_visible(&mut self, visible: bool) {
        X11Surface::set_visible(self, visible);
    }

    fn is_mapped(&self) -> bool {
        X11Surface::is_mapped(self)
    }

    fn grab_pointer(&self) -> bool {
        X11Surface::grab_pointer(self)
    }

    fn ungrab_pointer(&mut self) {
        X11Surface::ungrab_pointer(self);
    }
    fn grab_keyboard(&self) -> bool {
        X11Surface::grab_keyboard(self)
    }
    fn ungrab_keyboard(&mut self) {
        X11Surface::ungrab_keyboard(self);
    }

    fn set_strut(&mut self, strut: [u32; 4], partial: [u32; 12]) {
        X11Surface::set_strut(self, strut, partial);
    }

    fn set_input_passthrough(&mut self, passthrough: bool) {
        X11Surface::set_input_passthrough(self, passthrough);
    }

    fn set_stack_above(&mut self, above: bool) {
        X11Surface::set_stack_above(self, above);
    }

    fn set_title(&mut self, title: &str) {
        X11Surface::set_title(self, title);
    }

    fn set_cursor(&mut self, name: &str) {
        X11Surface::set_cursor(self, name);
    }

    fn window_id(&self) -> u32 {
        X11Surface::window_id(self)
    }
}

impl X11Surface {
    /// Waits up to `timeout` for an event; `None` means the timeout elapsed.
    /// Animation loops use this to request a frame at a fixed cadence.
    pub fn next_event_timeout(&mut self, timeout: Duration) -> Option<UiEvent> {
        let deadline = Instant::now() + timeout;
        loop {
            match self.conn.poll_for_event() {
                Ok(Some(event)) => {
                    if let Some(event) = self.translate_event(event) {
                        return Some(event);
                    }
                    continue;
                }
                Ok(None) => {}
                Err(_) => return None,
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            let millis = remaining.as_millis().min(i32::MAX as u128) as i32;
            let fd = self.conn.stream().as_raw_fd();
            let mut pollfd = libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: `pollfd` points to one initialized `libc::pollfd` and
            // `fd` stays open for the lifetime of the connection.
            let ready = unsafe { libc::poll(&mut pollfd, 1, millis) };
            if ready <= 0 {
                return None;
            }
        }
    }

    fn translate_event(&mut self, event: x11rb::protocol::Event) -> Option<UiEvent> {
        match event {
            x11rb::protocol::Event::Expose(event) => {
                if event.count == 0 {
                    return Some(UiEvent::Expose);
                }
            }
            // KWin reparents/remaps layered X11 windows asynchronously after
            // MapWindow. Re-present the cached frame when the client window is
            // actually mapped/reparented so the redirected pixmap cannot stay
            // empty on startup.
            x11rb::protocol::Event::MapNotify(event) => {
                if event.window == self.window {
                    return Some(UiEvent::Expose);
                }
            }
            x11rb::protocol::Event::ReparentNotify(event) => {
                if event.window == self.window {
                    return Some(UiEvent::Expose);
                }
            }
            x11rb::protocol::Event::ConfigureNotify(event) => {
                // Override-redirect popups are sized exclusively through
                // `set_geometry`; ignore their configure notifications so a
                // stale move/resize notice can never overwrite the current
                // dimensions.
                if self.override_redirect {
                    return None;
                }
                let width = u32::from(event.width);
                let height = u32::from(event.height);
                if width == self.width && height == self.height {
                    return None;
                }
                self.width = width;
                self.height = height;
                if !self.input_passthrough {
                    set_input_passthrough(&self.conn, self.window, false);
                }
                return Some(UiEvent::Resize(self.width, self.height));
            }
            x11rb::protocol::Event::MotionNotify(event) => {
                return Some(UiEvent::PointerMove {
                    x: f64::from(event.event_x),
                    y: f64::from(event.event_y),
                });
            }
            x11rb::protocol::Event::ButtonPress(event) => {
                let (button, x, y) = (
                    u32::from(event.detail),
                    f64::from(event.event_x),
                    f64::from(event.event_y),
                );
                match button {
                    4 => {
                        return Some(UiEvent::Scroll {
                            dx: 0.0,
                            dy: -1.0,
                            x,
                            y,
                        });
                    }
                    5 => {
                        return Some(UiEvent::Scroll {
                            dx: 0.0,
                            dy: 1.0,
                            x,
                            y,
                        });
                    }
                    6 => {
                        return Some(UiEvent::Scroll {
                            dx: -1.0,
                            dy: 0.0,
                            x,
                            y,
                        });
                    }
                    7 => {
                        return Some(UiEvent::Scroll {
                            dx: 1.0,
                            dy: 0.0,
                            x,
                            y,
                        });
                    }
                    _ => return Some(UiEvent::ButtonPress { button, x, y }),
                }
            }
            x11rb::protocol::Event::ButtonRelease(event) => {
                return Some(UiEvent::ButtonRelease {
                    button: u32::from(event.detail),
                    x: f64::from(event.event_x),
                    y: f64::from(event.event_y),
                });
            }
            x11rb::protocol::Event::EnterNotify(event) => {
                // EnterNotify also arrives when changing the window cursor
                // while the pointer is already inside; syncing the pointer
                // position here keeps hover state accurate even when the X
                // server coalesces the preceding motion event.
                return Some(UiEvent::PointerMove {
                    x: f64::from(event.event_x),
                    y: f64::from(event.event_y),
                });
            }
            x11rb::protocol::Event::LeaveNotify(event) => {
                // Changing the window cursor (via change_window_attributes)
                // makes the X server emit a LeaveNotify/EnterNotify pair while
                // the pointer is still inside the window. Only propagate a
                // leave when the event coordinates are actually outside the
                // surface bounds.
                if pointer_leave_is_real(
                    self.width,
                    self.height,
                    i32::from(event.event_x),
                    i32::from(event.event_y),
                ) {
                    return Some(UiEvent::PointerLeave);
                }
            }
            x11rb::protocol::Event::KeyPress(event) => {
                // The keyboard grab redirects key events to the popup window.
                let reply = self
                    .conn
                    .get_keyboard_mapping(event.detail, 1)
                    .ok()?
                    .reply()
                    .ok()?;
                let per = usize::from(reply.keysyms_per_keycode).max(1);
                let keysym = reply
                    .keysyms
                    .chunks(per)
                    .next()
                    .and_then(|row| row.iter().copied().find(|sym| *sym != 0))?;
                return Some(UiEvent::KeyPress { keysym });
            }
            x11rb::protocol::Event::ClientMessage(event) if event.type_ == self.wm_delete => {
                return Some(UiEvent::Close);
            }
            _ => {}
        }
        None
    }
}

impl Drop for X11Surface {
    fn drop(&mut self) {
        for (_, cursor) in self.cursors.drain() {
            let _ = self.conn.free_cursor(cursor);
        }
        if let Some(font) = self.cursor_font.take() {
            let _ = self.conn.close_font(font);
        }
        if let Some(colormap) = self.colormap.take() {
            let _ = self.conn.free_colormap(colormap);
        }
        if let Some(shm) = self.shm.take() {
            let _ = self.conn.shm_detach(shm.seg);
            let _ = self.conn.free_pixmap(shm.pixmap);
            drop(shm);
        }
        let _ = self.conn.destroy_window(self.window);
        let _ = self.conn.free_gc(self.gc);
        let _ = self.conn.flush();
    }
}

/// Helper kept public for tests: EWMH client message to the root window.
pub fn send_client_message(
    conn: &RustConnection,
    window: u32,
    message_type: u32,
    data: [u32; 5],
) -> anyhow::Result<()> {
    let event = ClientMessageEvent {
        response_type: x11rb::protocol::xproto::CLIENT_MESSAGE_EVENT,
        format: 32,
        sequence: 0,
        window,
        type_: message_type,
        data: x11rb::protocol::xproto::ClientMessageData::from(data),
    };
    conn.send_event(false, window, EventMask::NO_EVENT, event)
        .context("send_event failed")?;
    conn.flush().context("flush failed")?;
    Ok(())
}

/// Whether a `LeaveNotify` coordinates pair means the pointer actually left
/// the surface rather than being emitted for an in-place cursor change.
fn pointer_leave_is_real(width: u32, height: u32, x: i32, y: i32) -> bool {
    !(x >= 0 && y >= 0 && (x as u32) < width && (y as u32) < height)
}

/// Sets the input shape to empty (click-through) or restores the bounding
/// shape. Requires the XShape extension.
pub fn set_input_passthrough(conn: &RustConnection, window: u32, passthrough: bool) {
    use x11rb::protocol::shape::{ConnectionExt as _, SK, SO};
    if passthrough {
        let _ = conn.shape_rectangles(
            SO::SET,
            SK::INPUT,
            x11rb::protocol::xproto::ClipOrdering::UNSORTED,
            window,
            0,
            0,
            &[],
        );
    } else {
        let _ = conn.shape_combine(SO::SET, SK::INPUT, SK::BOUNDING, window, 0, 0, window);
    }
    let _ = conn.flush();
}

#[cfg(test)]
mod tests {
    use super::pointer_leave_is_real;

    #[test]
    fn cursor_change_leave_inside_is_ignored() {
        assert!(!pointer_leave_is_real(1920, 40, 25, 20));
        assert!(!pointer_leave_is_real(1920, 40, 0, 0));
        assert!(!pointer_leave_is_real(1920, 40, 1919, 39));
    }

    #[test]
    fn leave_outside_bounds_is_real() {
        assert!(pointer_leave_is_real(1920, 40, 0, 40));
        assert!(pointer_leave_is_real(1920, 40, 1920, 0));
        assert!(pointer_leave_is_real(1920, 40, -1, 20));
        assert!(pointer_leave_is_real(1920, 40, 25, -1));
    }
}
