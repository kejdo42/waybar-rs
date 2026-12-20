//! Display surfaces. X11 is the primary backend; Wayland stays deferred.

pub mod x11;

/// Input / window events normalized by the surface backend.
#[derive(Clone, Debug, PartialEq)]
pub enum UiEvent {
    Expose,
    Resize(u32, u32),
    PointerMove { x: f64, y: f64 },
    PointerLeave,
    ButtonPress { button: u32, x: f64, y: f64 },
    ButtonRelease { button: u32, x: f64, y: f64 },
    Scroll { dx: f64, dy: f64, x: f64, y: f64 },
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
}
