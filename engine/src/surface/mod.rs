//! Display surfaces: native X11 and Wayland layer-shell backends.

pub mod wayland;
pub mod x11;

use std::time::Duration;

pub use wayland::WaylandLayerConfig;

/// Input / window events normalized by the surface backend.
#[derive(Clone, Debug, PartialEq)]
pub enum UiEvent {
    Expose,
    Resize(u32, u32),
    PointerMove {
        x: f64,
        y: f64,
    },
    PointerLeave,
    ButtonPress {
        button: u32,
        x: f64,
        y: f64,
    },
    ButtonRelease {
        button: u32,
        x: f64,
        y: f64,
    },
    Scroll {
        dx: f64,
        dy: f64,
        x: f64,
        y: f64,
    },
    /// Normalized keysym (X11 keysym numbering); Wayland backends translate
    /// their compositor keycode to the matching keysym when keyboard input is
    /// available.
    KeyPress {
        keysym: u32,
    },
    Close,
}

/// A drawn bar surface.
pub trait Surface {
    fn size(&self) -> (u32, u32);
    /// Uploads a premultiplied RGBA pixmap.
    fn present(&mut self, pixmap: &tiny_skia::Pixmap);
    /// Blocks for the next event.
    fn next_event(&mut self) -> Option<UiEvent>;
    fn request_redraw(&mut self);

    fn screen_size(&self) -> (u32, u32) {
        self.size()
    }
    fn raw_fd(&self) -> i32;
    fn poll_events(&mut self) -> Vec<UiEvent> {
        Vec::new()
    }
    fn next_event_timeout(&mut self, timeout: Duration) -> Option<UiEvent>;
    fn set_geometry(&mut self, x: i32, y: i32, width: u32, height: u32);
    fn set_position(&mut self, x: i32, y: i32);
    fn set_visible(&mut self, visible: bool);
    fn is_mapped(&self) -> bool;
    fn grab_pointer(&self) -> bool;
    fn ungrab_pointer(&mut self);
    fn grab_keyboard(&self) -> bool {
        false
    }
    fn ungrab_keyboard(&mut self) {}
    fn set_strut(&mut self, strut: [u32; 4], partial: [u32; 12]);
    fn set_input_passthrough(&mut self, passthrough: bool);
    fn set_stack_above(&mut self, above: bool);
    fn set_title(&mut self, title: &str);
    fn set_cursor(&mut self, name: &str);
    fn window_id(&self) -> u32;
    fn is_wayland(&self) -> bool {
        false
    }
    fn configure_layer(&mut self, _config: &WaylandLayerConfig) {}
}
