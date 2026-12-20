//! waybar-engine — a specialized, X11-first rendering engine for Waybar.
//!
//! Layers:
//! 1. display surface (X11 now, Wayland behind a feature),
//! 2. DOM arena mirroring Waybar's GTK widget tree,
//! 3. GTK-CSS preprocessor + cascade ([`css`]),
//! 4. flexbox layout (taffy),
//! 5. rasterizer (tiny-skia) + text shaping (cosmic-text).

pub mod bar;
pub mod css;
pub mod dom;
pub mod icon;
pub mod image;
pub mod layout;
pub mod markup;
pub mod render;
pub mod surface;
pub mod text;
