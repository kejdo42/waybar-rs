// X11 EWMH placement for `Bar`. Replaces gtk-layer-shell + Wayland.
//
// The engine surface owns the dock window; this module computes geometry
// and strut reservations from the bar configuration and forwards them.

use crate::bar::{BarLayer, BarMargins, Position, WaybarOutput};

/// Computed X11 dock geometry and reserved struts.
#[derive(Clone, Copy, Debug)]
pub struct DockGeometry {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub strut: [u32; 4],
    pub strut_partial: [u32; 12],
}

pub fn dock_geometry(
    position: Position,
    width_: i32,
    height_: i32,
    margins: BarMargins,
    exclusive: bool,
    output: &WaybarOutput,
) -> DockGeometry {
    let output_width = output.width.max(1);
    let output_height = output.height.max(1);

    let horizontal = matches!(position, Position::Top | Position::Bottom);
    // A missing `height`/`width` falls back to a one-line bar thickness,
    // matching the 30px size request `Bar::new` uses for layout.
    const DEFAULT_THICKNESS: i32 = 30;
    let bar_thickness = if horizontal {
        if height_ > 0 {
            height_
        } else {
            DEFAULT_THICKNESS
        }
    } else if width_ > 0 {
        width_
    } else {
        DEFAULT_THICKNESS
    };

    let (w, h) = if horizontal {
        let w = if width_ > 0 {
            width_
        } else {
            (output_width - margins.left - margins.right).max(1)
        };
        (w, bar_thickness)
    } else {
        let h = if height_ > 0 {
            height_
        } else {
            (output_height - margins.top - margins.bottom).max(1)
        };
        (bar_thickness, h)
    };
    // Layer-shell centering with explicit width/height, matching
    // `Bar::configureGlobalOffset`: a bar spanning the output sits at its
    // start margin; a smaller one is centered on the output.
    let centered_x = if w + margins.left + margins.right >= output_width {
        margins.left
    } else {
        (output_width - w) / 2
    };
    let centered_y = if h + margins.top + margins.bottom >= output_height {
        margins.top
    } else {
        (output_height - h) / 2
    };
    let (local_x, local_y) = match position {
        Position::Top => (centered_x, margins.top),
        Position::Bottom => (centered_x, output_height - margins.bottom - h),
        Position::Left => (margins.left, centered_y),
        Position::Right => (output_width - margins.right - w, centered_y),
    };
    let x = output.x + local_x;
    let y = output.y + local_y;

    // `_NET_WM_STRUT*` is relative to the root screen edges, not the output.
    let root_w = if output.root_width > 0 {
        output.root_width
    } else {
        output.x + output.width
    }
    .max(1);
    let root_h = if output.root_height > 0 {
        output.root_height
    } else {
        output.y + output.height
    }
    .max(1);

    let mut strut = [0u32; 4]; // left,right,top,bottom
    let mut partial = [0u32; 12];
    if exclusive {
        match position {
            Position::Left => {
                let reserve = (x + w).max(0) as u32;
                strut[0] = reserve;
                partial[0] = reserve;
                partial[4] = y.max(0) as u32;
                partial[5] = (y + h - 1).max(0) as u32;
            }
            Position::Right => {
                let reserve = (root_w - x).max(0) as u32;
                strut[1] = reserve;
                partial[1] = reserve;
                partial[6] = y.max(0) as u32;
                partial[7] = (y + h - 1).max(0) as u32;
            }
            Position::Top => {
                let reserve = (y + h).max(0) as u32;
                strut[2] = reserve;
                partial[2] = reserve;
                partial[8] = x.max(0) as u32;
                partial[9] = (x + w - 1).max(0) as u32;
            }
            Position::Bottom => {
                let reserve = (root_h - y).max(0) as u32;
                strut[3] = reserve;
                partial[3] = reserve;
                partial[10] = x.max(0) as u32;
                partial[11] = (x + w - 1).max(0) as u32;
            }
        }
    }

    DockGeometry {
        x,
        y,
        width: w.max(1) as u32,
        height: h.max(1) as u32,
        strut,
        strut_partial: partial,
    }
}

/// Applies `_NET_WM_STRUT*`, geometry and stacking for a dock bar.
pub fn apply_dock_hints(
    window: &crate::ui::Window,
    position: Position,
    width_: i32,
    height_: i32,
    margins: BarMargins,
    exclusive: bool,
    layer: BarLayer,
    output: &WaybarOutput,
) {
    let geometry = dock_geometry(position, width_, height_, margins, exclusive, output);
    window.set_geometry(geometry.x, geometry.y, geometry.width, geometry.height);
    window.set_strut(geometry.strut, geometry.strut_partial);
    window.set_stack_above(!matches!(layer, BarLayer::Bottom));
}

/// X11 `XShape` input region: an empty input shape makes the window fully
/// transparent to pointer events; restoring from `BOUNDING` gives it back.
pub fn set_input_passthrough(window: &crate::ui::Window, passthrough: bool) {
    window.set_input_passthrough(passthrough);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn output(x: i32, y: i32, width: i32, height: i32) -> WaybarOutput {
        WaybarOutput {
            name: "out".into(),
            identifier: String::new(),
            width,
            height,
            x,
            y,
            root_width: width,
            root_height: height,
        }
    }

    #[test]
    fn explicit_width_and_height_are_centered() {
        let margins = BarMargins::default();
        let top = dock_geometry(
            Position::Top,
            1000,
            40,
            margins,
            true,
            &output(0, 0, 1920, 1080),
        );
        assert_eq!((top.x, top.y, top.width, top.height), (460, 0, 1000, 40));
        let left = dock_geometry(
            Position::Left,
            30,
            400,
            margins,
            true,
            &output(0, 0, 1920, 1080),
        );
        assert_eq!((left.x, left.y, left.width, left.height), (0, 340, 30, 400));
    }

    #[test]
    fn struts_are_root_relative_for_offset_outputs() {
        let margins = BarMargins::default();
        let mut out = output(1920, 0, 1920, 1080);
        out.root_width = 3840;
        let left = dock_geometry(Position::Left, 30, 0, margins, true, &out);
        assert_eq!((left.x, left.y, left.width), (1920, 0, 30));
        assert_eq!(left.strut[0], 1950);
        assert_eq!(left.strut_partial[0], 1950);
        assert_eq!((left.strut_partial[4], left.strut_partial[5]), (0, 1079));

        let mut bottom_out = output(0, 1080, 1920, 1080);
        bottom_out.root_width = 1920;
        bottom_out.root_height = 2160;
        let bottom = dock_geometry(Position::Bottom, 0, 40, margins, true, &bottom_out);
        assert_eq!((bottom.x, bottom.y, bottom.height), (0, 2120, 40));
        assert_eq!(bottom.strut[3], 40);
        assert_eq!(
            (bottom.strut_partial[10], bottom.strut_partial[11]),
            (0, 1919)
        );
    }
}
