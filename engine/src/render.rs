//! CPU rasterizer (tiny-skia) + text drawing.
//!
//! Output is a premultiplied RGBA8 [`Pixmap`]; the X11 surface converts it to
//! the server's ZPixmap byte order.

use tiny_skia::{
    Color, FillRule, GradientStop, LineJoin, LinearGradient, Mask, Paint, Path, PathBuilder,
    Pixmap, PixmapPaint, Point, RadialGradient, Shader, SpreadMode, Stroke, Transform,
};

pub use tiny_skia::Pixmap as FramePixmap;

use crate::css::color::Rgba;
use crate::css::gradient::{BoxClip, Gradient};
use crate::css::style::{
    BackgroundDimension, BackgroundPositionValue, BackgroundSize, BorderStyle, BoxShadow,
    ComputedStyle, Corners, Display, Edges, IconEffect, Radii, TextAlign, TextShadow,
};
use crate::dom::{Dom, GraphType, Justify as DomJustify, LayoutRect, Node};
use crate::image::{ImageCache, ImageFit, ImageSource};
use crate::text::{FontSpec, TextEngine};

/// Renders the DOM into a new pixmap of `width` × `height`.
///
/// Convenience wrapper with a one-shot image cache; long-lived bar loops
/// should call [`render_with_images`] with their persistent [`ImageCache`].
pub fn render(dom: &Dom, width: u32, height: u32, text: &mut TextEngine) -> Option<Pixmap> {
    let mut images = ImageCache::new();
    render_with_images(dom, width, height, text, &mut images)
}

/// Renders the DOM, reusing rasterized icon/image buffers across frames.
pub fn render_with_images(
    dom: &Dom,
    width: u32,
    height: u32,
    text: &mut TextEngine,
    images: &mut ImageCache,
) -> Option<Pixmap> {
    let mut pixmap = Pixmap::new(width, height)?;
    if let Some(root) = dom.root() {
        draw_node(dom, root, &mut pixmap, text, images, 1.0);
    }
    Some(pixmap)
}

/// Renders into a persistent frame pixmap, reallocating only when the bar
/// surface size changes. Long-lived bars would otherwise allocate and free a
/// several-hundred-KiB buffer on every (often 1 Hz) redraw.
pub fn render_with_images_reuse(
    dom: &Dom,
    width: u32,
    height: u32,
    text: &mut TextEngine,
    images: &mut ImageCache,
    pixmap: &mut Option<Pixmap>,
) -> bool {
    let needs_new = pixmap
        .as_ref()
        .is_none_or(|p| p.width() != width || p.height() != height);
    if needs_new {
        *pixmap = Pixmap::new(width, height);
    }
    let Some(frame) = pixmap.as_mut() else {
        return false;
    };
    // Premultiplied transparent is all-zero bytes; memset is faster than
    // tiny-skia's per-pixel Color fill.
    frame.data_mut().fill(0);
    if let Some(root) = dom.root() {
        draw_node(dom, root, frame, text, images, 1.0);
    }
    true
}

fn draw_node(
    dom: &Dom,
    id: crate::dom::NodeId,
    pixmap: &mut Pixmap,
    text: &mut TextEngine,
    images: &mut ImageCache,
    inherited_opacity: f32,
) {
    let Some(node) = dom.node(id) else {
        return;
    };
    if !node.visible || node.style.display == Display::None {
        return;
    }
    let opacity = inherited_opacity * node.style.opacity.clamp(0.0, 1.0);
    if let Some(rect) = node.layout {
        draw_box(node, rect, pixmap, images, opacity);
        draw_image(node, rect, pixmap, images, opacity);
        draw_text(node, rect, pixmap, text, opacity);
        draw_graph(node, rect, pixmap, opacity);
    }
    for child in &node.children {
        draw_node(dom, *child, pixmap, text, images, opacity);
    }
    if let Some(rect) = node.layout {
        // Slider highlight/knob paint over the trough child.
        draw_slider(dom, node, rect, pixmap, images, opacity);
    }
}

fn draw_box(
    node: &Node,
    rect: LayoutRect,
    pixmap: &mut Pixmap,
    images: &mut ImageCache,
    opacity: f32,
) {
    draw_styled_box(&node.style, rect, pixmap, images, opacity);
}

fn draw_styled_box(
    style: &ComputedStyle,
    rect: LayoutRect,
    pixmap: &mut Pixmap,
    images: &mut ImageCache,
    opacity: f32,
) {
    if rect.width <= 0.0 || rect.height <= 0.0 {
        return;
    }

    let radii = style.resolved_radii(rect);
    // Outer shadows paint behind the background.
    for shadow in style.box_shadows.iter().filter(|shadow| !shadow.inset) {
        paint_outer_shadow(pixmap, rect, radii, shadow, opacity);
    }

    let borders = style.border_widths();
    let clip_for = |clip: BoxClip| box_clip_path(rect, radii, borders, style.padding, clip);
    if style.background_color.a > 0.0
        && let Some(path) = clip_for(style.background_clip.unwrap_or(BoxClip::BorderBox))
    {
        let [r, g, b, a] = style.background_color.to_rgba8();
        let mut paint = Paint::default();
        paint.set_color_rgba8(r, g, b, (f32::from(a) * opacity).round() as u8);
        paint.anti_alias = true;
        pixmap.fill_path(
            &path,
            &paint,
            FillRule::Winding,
            Transform::identity(),
            None,
        );
    }

    // The first background layer is the topmost one; paint bottom-up so the
    // declared order is preserved. Gradients are positioned within the
    // padding box (background-origin default) and clipped per layer.
    if !style.background_images.is_empty() {
        let origin = inset_rect(rect, borders).unwrap_or(LayoutRect {
            x: rect.x,
            y: rect.y,
            width: 0.0,
            height: 0.0,
        });
        let gradient_rect = gradient_paint_rect(style, origin);
        for gradient in style.background_images.iter().rev() {
            let clip = gradient
                .clip()
                .or(style.background_clip)
                .unwrap_or(BoxClip::BorderBox);
            let Some(path) = clip_for(clip) else {
                continue;
            };
            if let Some(shader) = gradient_shader(gradient, gradient_rect, opacity) {
                let mut paint = Paint::default();
                paint.shader = shader;
                paint.anti_alias = true;
                pixmap.fill_path(
                    &path,
                    &paint,
                    FillRule::Winding,
                    Transform::identity(),
                    None,
                );
            }
        }
    }

    if !style.background_urls.is_empty() {
        draw_background_urls(style, rect, radii, pixmap, images, opacity);
    }

    // Inset shadows paint above the background, clipped to the border box.
    for shadow in style.box_shadows.iter().filter(|shadow| shadow.inset) {
        paint_inset_shadow(pixmap, rect, radii, shadow, opacity);
    }

    draw_borders(style, rect, radii, pixmap, opacity);
}

/// Builds the clip path for a CSS background box (`border-box`,
/// `padding-box`, `content-box`), subtracting the corresponding insets from
/// the border-box radii.
fn box_clip_path(
    rect: LayoutRect,
    radii: Radii,
    borders: Edges,
    padding: Edges,
    clip: BoxClip,
) -> Option<Path> {
    let insets = match clip {
        BoxClip::BorderBox => return rounded_rect_radii(rect, radii),
        BoxClip::PaddingBox => borders,
        BoxClip::ContentBox => Edges {
            top: borders.top + padding.top,
            right: borders.right + padding.right,
            bottom: borders.bottom + padding.bottom,
            left: borders.left + padding.left,
        },
    };
    let clipped = LayoutRect {
        x: rect.x + insets.left,
        y: rect.y + insets.top,
        width: (rect.width - insets.left - insets.right).max(0.0),
        height: (rect.height - insets.top - insets.bottom).max(0.0),
    };
    if clipped.width <= 0.0 || clipped.height <= 0.0 {
        return None;
    }
    let reduce = |corners: Corners| Corners {
        top_left: (corners.top_left - insets.left.max(insets.top)).max(0.0),
        top_right: (corners.top_right - insets.right.max(insets.top)).max(0.0),
        bottom_right: (corners.bottom_right - insets.right.max(insets.bottom)).max(0.0),
        bottom_left: (corners.bottom_left - insets.left.max(insets.bottom)).max(0.0),
    };
    rounded_rect_radii(
        clipped,
        Radii {
            x: reduce(radii.x),
            y: reduce(radii.y),
        },
    )
}

/// Computes the positioned background image area for gradients, honoring
/// `background-size` and `background-position` within `origin`.
fn gradient_paint_rect(style: &ComputedStyle, origin: LayoutRect) -> LayoutRect {
    let size = style.background_size;
    let (width, height) = if size.cover || size.contain {
        (origin.width, origin.height)
    } else {
        let resolve = |dimension: BackgroundDimension, base: f32| match dimension {
            BackgroundDimension::Auto => base,
            BackgroundDimension::Px(px) => px,
            BackgroundDimension::Percent(percent) => percent * base,
        };
        (
            resolve(size.width, origin.width),
            resolve(size.height, origin.height),
        )
    };
    let width = width.max(0.0);
    let height = height.max(0.0);
    let offset_x = resolve_background_position(style.background_position.x, origin.width - width);
    let offset_y = resolve_background_position(style.background_position.y, origin.height - height);
    LayoutRect {
        x: origin.x + offset_x,
        y: origin.y + offset_y,
        width,
        height,
    }
}

/// Resolves CSS `background-size` to the image's rendered pixel dimensions.
/// `auto` uses intrinsic dimensions; one explicit value preserves the
/// intrinsic aspect ratio; two values stretch to the requested box; `cover`
/// and `contain` scale uniformly.
fn background_size_dimensions(
    size: BackgroundSize,
    area: LayoutRect,
    intrinsic: (f32, f32),
) -> (f32, f32) {
    let (iw, ih) = (intrinsic.0.max(1.0), intrinsic.1.max(1.0));
    if size.cover {
        let scale = (area.width / iw).max(area.height / ih);
        (iw * scale, ih * scale)
    } else if size.contain {
        let scale = (area.width / iw).min(area.height / ih);
        (iw * scale, ih * scale)
    } else {
        let resolve = |dimension: BackgroundDimension, base: f32| match dimension {
            BackgroundDimension::Auto => None,
            BackgroundDimension::Px(px) => Some(px),
            BackgroundDimension::Percent(percent) => Some(percent * base),
        };
        let width = resolve(size.width, area.width);
        let height = resolve(size.height, area.height);
        match (width, height) {
            (Some(width), Some(height)) => (width, height),
            (Some(width), None) => (width, width * ih / iw),
            (None, Some(height)) => (height * iw / ih, height),
            (None, None) => (iw, ih),
        }
    }
}

fn resolve_background_position(value: BackgroundPositionValue, available: f32) -> f32 {
    match value {
        BackgroundPositionValue::Percent(percent) => percent * available,
        BackgroundPositionValue::Px(px) => px,
    }
}

fn background_clip_mask(
    rect: LayoutRect,
    radii: Radii,
    borders: Edges,
    padding: Edges,
    clip: BoxClip,
    pixmap: &Pixmap,
) -> Option<Mask> {
    let path = box_clip_path(rect, radii, borders, padding, clip)?;
    let mut mask = Mask::new(pixmap.width(), pixmap.height())?;
    mask.fill_path(&path, FillRule::Winding, true, Transform::identity());
    Some(mask)
}

fn decode_base64(input: &str) -> Option<Vec<u8>> {
    let value = |byte: u8| -> Option<u8> {
        match byte {
            b'A'..=b'Z' => Some(byte - b'A'),
            b'a'..=b'z' => Some(byte - b'a' + 26),
            b'0'..=b'9' => Some(byte - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    };
    let mut out = Vec::with_capacity(input.len() * 3 / 4);
    let mut accumulator = 0u32;
    let mut bits = 0u32;
    for byte in input.bytes() {
        if byte.is_ascii_whitespace() {
            continue;
        }
        if byte == b'=' {
            break;
        }
        let digit = value(byte)?;
        accumulator = (accumulator << 6) | u32::from(digit);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((accumulator >> bits) as u8);
            accumulator &= (1 << bits) - 1;
        }
    }
    Some(out)
}

fn percent_decode(input: &str) -> Option<Vec<u8>> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return None;
            }
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).ok()?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    Some(out)
}

fn data_uri_source(url: &str) -> Option<ImageSource> {
    let trimmed = url.trim();
    let (scheme, rest) = trimmed.split_once(':')?;
    if !scheme.eq_ignore_ascii_case("data") {
        return None;
    }
    let (meta, payload) = rest.split_once(',')?;
    let bytes = if meta
        .split(';')
        .any(|part| part.trim().eq_ignore_ascii_case("base64"))
    {
        decode_base64(payload)?
    } else {
        percent_decode(payload)?
    };
    if bytes.is_empty() {
        return None;
    }
    Some(ImageSource::data(trimmed.to_string(), bytes))
}

fn draw_background_urls(
    style: &ComputedStyle,
    rect: LayoutRect,
    radii: Radii,
    pixmap: &mut Pixmap,
    images: &mut ImageCache,
    opacity: f32,
) {
    let borders = style.border_widths();
    let area = LayoutRect {
        x: rect.x + borders.left,
        y: rect.y + borders.top,
        width: (rect.width - borders.left - borders.right).max(0.0),
        height: (rect.height - borders.top - borders.bottom).max(0.0),
    };
    if area.width <= 0.0 || area.height <= 0.0 {
        return;
    }
    let clip = style.background_clip.unwrap_or(BoxClip::BorderBox);
    let Some(mask) = background_clip_mask(rect, radii, borders, style.padding, clip, pixmap) else {
        return;
    };
    let paint = PixmapPaint {
        opacity,
        ..PixmapPaint::default()
    };
    let area_left = area.x.floor() as i32;
    let area_top = area.y.floor() as i32;
    let area_right = (area.x + area.width).ceil() as i32;
    let area_bottom = (area.y + area.height).ceil() as i32;
    for url in style.background_urls.iter().rev() {
        let source = if url
            .trim_start()
            .split_once(':')
            .is_some_and(|(scheme, _)| scheme.eq_ignore_ascii_case("data"))
        {
            match data_uri_source(url) {
                Some(source) => source,
                None => continue,
            }
        } else {
            ImageSource::file(url)
        };
        let Some((intrinsic_w, intrinsic_h)) = images.intrinsic_size(&source) else {
            continue;
        };
        let (width, height) = background_size_dimensions(
            style.background_size,
            area,
            (intrinsic_w as f32, intrinsic_h as f32),
        );
        if width <= 0.01 || height <= 0.01 {
            continue;
        }
        let target_w = width.round().clamp(1.0, 8192.0) as u32;
        let target_h = height.round().clamp(1.0, 8192.0) as u32;
        let Some(image) = images.get_fit(&source, target_w, target_h, None, ImageFit::Stretch)
        else {
            continue;
        };
        let target_w_f = target_w as f32;
        let target_h_f = target_h as f32;
        let offset_x =
            resolve_background_position(style.background_position.x, area.width - target_w_f);
        let offset_y =
            resolve_background_position(style.background_position.y, area.height - target_h_f);
        let start_x = (area.x + offset_x).round() as i32;
        let start_y = (area.y + offset_y).round() as i32;
        let tile_w = target_w.max(1) as i32;
        let tile_h = target_h.max(1) as i32;

        // CSS tiles repeat in both directions from the positioned origin, so
        // align the first tile at or before the area's left/top edge.
        let xs: Vec<i32> = if style.background_repeat.x {
            let mut x = start_x;
            if x > area_left {
                let back = (x - area_left + tile_w - 1) / tile_w;
                x -= back * tile_w;
            }
            let mut xs = Vec::new();
            while x < area_right && xs.len() < 4096 {
                xs.push(x);
                x += tile_w;
            }
            xs
        } else {
            vec![start_x]
        };
        let ys: Vec<i32> = if style.background_repeat.y {
            let mut y = start_y;
            if y > area_top {
                let back = (y - area_top + tile_h - 1) / tile_h;
                y -= back * tile_h;
            }
            let mut ys = Vec::new();
            while y < area_bottom && ys.len() < 4096 {
                ys.push(y);
                y += tile_h;
            }
            ys
        } else {
            vec![start_y]
        };
        for &y in &ys {
            for &x in &xs {
                pixmap.draw_pixmap(
                    x,
                    y,
                    image.as_ref().as_ref(),
                    &paint,
                    Transform::identity(),
                    Some(&mask),
                );
            }
        }
    }
}

fn polygon_path(points: &[(f32, f32)]) -> Option<Path> {
    let mut builder = PathBuilder::new();
    let mut iter = points.iter();
    let first = *iter.next()?;
    builder.move_to(first.0, first.1);
    for &(x, y) in iter {
        builder.line_to(x, y);
    }
    builder.close();
    builder.finish()
}

fn draw_borders(
    style: &ComputedStyle,
    rect: LayoutRect,
    radii: Radii,
    pixmap: &mut Pixmap,
    opacity: f32,
) {
    let widths = style.border_widths();
    if widths == Edges::default() {
        return;
    }
    let colors: Vec<Rgba> = (0..4).map(|side| style.border_side_color(side)).collect();
    let styles = style.border_styles;
    let uniform = [widths.top, widths.right, widths.bottom, widths.left]
        .iter()
        .all(|width| *width > 0.0)
        && styles.iter().all(|style| *style == BorderStyle::Solid)
        && colors.windows(2).all(|pair| pair[0] == pair[1])
        && colors[0].a > 0.0;
    if uniform {
        if let Some(path) = border_ring(rect, widths, radii) {
            let [r, g, b, a] = colors[0].to_rgba8();
            let mut paint = Paint::default();
            paint.set_color_rgba8(r, g, b, (f32::from(a) * opacity).round() as u8);
            paint.anti_alias = true;
            pixmap.fill_path(
                &path,
                &paint,
                FillRule::EvenOdd,
                Transform::identity(),
                None,
            );
        }
        return;
    }

    let rounded = !radii.is_zero();
    let ring_mask = if rounded {
        border_ring(rect, widths, radii).and_then(|ring_path| {
            let mut mask = Mask::new(pixmap.width(), pixmap.height())?;
            mask.fill_path(&ring_path, FillRule::EvenOdd, true, Transform::identity());
            Some(mask)
        })
    } else {
        None
    };

    let x = rect.x;
    let y = rect.y;
    let w = rect.width;
    let h = rect.height;
    let inner = (
        x + widths.left,
        y + widths.top,
        x + w - widths.right,
        y + h - widths.bottom,
    );
    let outer = [(x, y), (x + w, y), (x + w, y + h), (x, y + h)];
    let inner_pts = [
        (inner.0, inner.1),
        (inner.2, inner.1),
        (inner.2, inner.3),
        (inner.0, inner.3),
    ];
    let side_widths = [widths.top, widths.right, widths.bottom, widths.left];
    let side_points: [[(f32, f32); 4]; 4] = [
        [outer[0], outer[1], inner_pts[1], inner_pts[0]],
        [outer[1], outer[2], inner_pts[2], inner_pts[1]],
        [outer[2], outer[3], inner_pts[3], inner_pts[2]],
        [outer[3], outer[0], inner_pts[0], inner_pts[3]],
    ];

    for side in 0..4 {
        let width = side_widths[side];
        if width <= 0.0 || !styles[side].is_visible() {
            continue;
        }
        let color = colors[side];
        if color.a <= 0.0 {
            continue;
        }
        let [r, g, b, a] = color.to_rgba8();
        let mut paint = Paint::default();
        paint.set_color_rgba8(r, g, b, (f32::from(a) * opacity).round() as u8);
        paint.anti_alias = true;

        // Dashed/dotted solid-side borders are drawn as segments when no
        // rounded clipping complicates the geometry.
        if !rounded && matches!(styles[side], BorderStyle::Dashed | BorderStyle::Dotted) {
            let (start, length, horizontal) = match side {
                0 => ((x, y), w, true),
                1 => ((x + w - width, y), h, false),
                2 => ((x, y + h - width), w, true),
                _ => ((x, y), h, false),
            };
            let (dash, gap) = if styles[side] == BorderStyle::Dotted {
                (width.max(1.0), width.max(1.0))
            } else {
                ((width * 3.0).max(2.0), width.max(1.0))
            };
            let step = (dash + gap).max(1.0);
            let mut position = 0.0;
            while position < length {
                let segment = dash.min(length - position);
                let segment_rect = if horizontal {
                    LayoutRect {
                        x: start.0 + position,
                        y: start.1,
                        width: segment,
                        height: width,
                    }
                } else {
                    LayoutRect {
                        x: start.0,
                        y: start.1 + position,
                        width,
                        height: segment,
                    }
                };
                fill_rect(pixmap, segment_rect, &paint);
                position += step;
            }
            continue;
        }

        if let Some(path) = polygon_path(&side_points[side]) {
            pixmap.fill_path(
                &path,
                &paint,
                FillRule::Winding,
                Transform::identity(),
                ring_mask.as_ref(),
            );
        }
    }
}

fn inset_rect(rect: LayoutRect, edges: Edges) -> Option<LayoutRect> {
    let width = rect.width - edges.left - edges.right;
    let height = rect.height - edges.top - edges.bottom;
    if width <= 0.0 || height <= 0.0 {
        return None;
    }
    Some(LayoutRect {
        x: rect.x + edges.left,
        y: rect.y + edges.top,
        width,
        height,
    })
}

fn expand_rect(rect: LayoutRect, amount: f32) -> LayoutRect {
    LayoutRect {
        x: rect.x - amount,
        y: rect.y - amount,
        width: (rect.width + amount * 2.0).max(0.0),
        height: (rect.height + amount * 2.0).max(0.0),
    }
}

fn adjust_corners(corners: Corners, delta: f32) -> Corners {
    Corners {
        top_left: (corners.top_left + delta).max(0.0),
        top_right: (corners.top_right + delta).max(0.0),
        bottom_right: (corners.bottom_right + delta).max(0.0),
        bottom_left: (corners.bottom_left + delta).max(0.0),
    }
}

fn adjust_radii(radii: Radii, delta: f32) -> Radii {
    Radii {
        x: adjust_corners(radii.x, delta),
        y: adjust_corners(radii.y, delta),
    }
}

fn paint_outer_shadow(
    pixmap: &mut Pixmap,
    rect: LayoutRect,
    radii: Radii,
    shadow: &BoxShadow,
    opacity: f32,
) {
    let spread_rect = expand_rect(rect, shadow.spread);
    if spread_rect.width <= 0.0 || spread_rect.height <= 0.0 {
        return;
    }
    let shadow_rect = LayoutRect {
        x: spread_rect.x + shadow.offset_x,
        y: spread_rect.y + shadow.offset_y,
        ..spread_rect
    };
    let shadow_radii = adjust_radii(radii, shadow.spread);
    let Some(path) = rounded_rect_radii(shadow_rect, shadow_radii) else {
        return;
    };
    let mut mask = match Mask::new(pixmap.width(), pixmap.height()) {
        Some(mask) => mask,
        None => return,
    };
    mask.fill_path(&path, FillRule::Winding, true, Transform::identity());
    if shadow.blur > 0.0 {
        blur_mask(&mut mask, shadow.blur * 0.5);
    }
    blend_mask(pixmap, &mask, shadow.color, opacity);
}

fn paint_inset_shadow(
    pixmap: &mut Pixmap,
    rect: LayoutRect,
    radii: Radii,
    shadow: &BoxShadow,
    opacity: f32,
) {
    let Some(node_path) = rounded_rect_radii(rect, radii) else {
        return;
    };
    let mut node_mask = match Mask::new(pixmap.width(), pixmap.height()) {
        Some(mask) => mask,
        None => return,
    };
    node_mask.fill_path(&node_path, FillRule::Winding, true, Transform::identity());

    // Inset shadows are the part of the box outside a cutout translated by
    // the offset and shrunk by the spread.
    let shrunk = inset_rect(rect, Edges::all(shadow.spread));
    let mut cutout_mask = match Mask::new(pixmap.width(), pixmap.height()) {
        Some(mask) => mask,
        None => return,
    };
    if let Some(mut cutout_rect) = shrunk {
        cutout_rect.x += shadow.offset_x;
        cutout_rect.y += shadow.offset_y;
        let cutout_radii = adjust_radii(radii, -shadow.spread);
        if let Some(cutout_path) = rounded_rect_radii(cutout_rect, cutout_radii) {
            cutout_mask.fill_path(&cutout_path, FillRule::Winding, true, Transform::identity());
        }
    }
    if shadow.blur > 0.0 {
        blur_mask(&mut cutout_mask, shadow.blur * 0.5);
    }

    let data = node_mask.data_mut();
    for (pixel, cutout) in data.iter_mut().zip(cutout_mask.data()) {
        *pixel = (u16::from(*pixel) * (255 - u16::from(*cutout)) / 255) as u8;
    }
    blend_mask(pixmap, &node_mask, shadow.color, opacity);
}

/// CSS box-shadow blur uses a Gaussian with standard deviation `blur / 2`.
fn blur_mask(mask: &mut Mask, sigma: f32) {
    let radius = (sigma * 3.0).ceil().max(1.0) as i32;
    if radius <= 0 {
        return;
    }
    let mut kernel = Vec::with_capacity((radius * 2 + 1) as usize);
    let mut sum = 0.0f32;
    for offset in -radius..=radius {
        let value = (-(offset * offset) as f32 / (2.0 * sigma * sigma)).exp();
        kernel.push(value);
        sum += value;
    }
    for value in &mut kernel {
        *value /= sum;
    }

    let width = mask.width() as i32;
    let height = mask.height() as i32;
    let data = mask.data();
    let mut horizontal = vec![0u8; data.len()];
    for y in 0..height {
        for x in 0..width {
            let mut total = 0.0f32;
            for (index, weight) in kernel.iter().enumerate() {
                let sx = (x + index as i32 - radius).clamp(0, width - 1);
                total += f32::from(data[(y * width + sx) as usize]) * weight;
            }
            horizontal[(y * width + x) as usize] = total.round().clamp(0.0, 255.0) as u8;
        }
    }
    let vertical = mask.data_mut();
    for y in 0..height {
        for x in 0..width {
            let mut total = 0.0f32;
            for (index, weight) in kernel.iter().enumerate() {
                let sy = (y + index as i32 - radius).clamp(0, height - 1);
                total += f32::from(horizontal[(sy * width + x) as usize]) * weight;
            }
            vertical[(y * width + x) as usize] = total.round().clamp(0.0, 255.0) as u8;
        }
    }
}

/// Source-over blends a straight RGBA shadow colour through an alpha mask
/// into a premultiplied RGBA pixmap.
fn blend_mask(pixmap: &mut Pixmap, mask: &Mask, color: Rgba, opacity: f32) {
    let [r, g, b, _] = color.to_rgba8();
    let src_rgb = [f32::from(r), f32::from(g), f32::from(b)];
    let src_alpha = color.a.clamp(0.0, 1.0) * opacity.clamp(0.0, 1.0);
    let data = pixmap.data_mut();
    for (pixel, coverage) in data.as_chunks_mut::<4>().0.iter_mut().zip(mask.data()) {
        let alpha = f32::from(*coverage) / 255.0 * src_alpha;
        if alpha <= 0.0 {
            continue;
        }
        let inverse = 1.0 - alpha;
        for channel in 0..3 {
            let dst = f32::from(pixel[channel]);
            pixel[channel] = (src_rgb[channel] * alpha + dst * inverse)
                .round()
                .clamp(0.0, 255.0) as u8;
        }
        let dst_alpha = f32::from(pixel[3]);
        pixel[3] = (alpha * 255.0 + dst_alpha * inverse)
            .round()
            .clamp(0.0, 255.0) as u8;
    }
}

/// Builds a tiny-skia shader for a parsed gradient and border box.
fn gradient_shader(gradient: &Gradient, rect: LayoutRect, opacity: f32) -> Option<Shader<'static>> {
    match gradient {
        Gradient::Linear { .. } => {
            let (start, end) = gradient.line(rect)?;
            let line = ((end.0 - start.0).powi(2) + (end.1 - start.1).powi(2)).sqrt();
            let stops = gradient_stops(gradient, line.max(1.0), opacity);
            let spread = if gradient.is_repeating() {
                SpreadMode::Repeat
            } else {
                SpreadMode::Pad
            };
            LinearGradient::new(
                Point::from_xy(start.0, start.1),
                Point::from_xy(end.0, end.1),
                stops,
                spread,
                Transform::identity(),
            )
        }
        Gradient::Radial { .. } => {
            let ((cx, cy), rx, ry) = gradient.radial_geometry(rect)?;
            let stops = gradient_stops(gradient, rx.max(ry).max(1.0), opacity);
            let transform = Transform::from_translate(cx, cy).pre_scale(rx, ry);
            let spread = if gradient.is_repeating() {
                SpreadMode::Repeat
            } else {
                SpreadMode::Pad
            };
            RadialGradient::new(
                Point::zero(),
                0.0,
                Point::zero(),
                1.0,
                stops,
                spread,
                transform,
            )
        }
    }
}

fn gradient_stops(gradient: &Gradient, line: f32, opacity: f32) -> Vec<GradientStop> {
    gradient
        .resolved_stops(line)
        .into_iter()
        .map(|(position, color)| {
            let [r, g, b, a] = color.to_rgba8();
            let alpha = (f32::from(a) * opacity.clamp(0.0, 1.0)).round() as u8;
            GradientStop::new(position, Color::from_rgba8(r, g, b, alpha))
        })
        .collect()
}

fn draw_image(
    node: &Node,
    rect: LayoutRect,
    pixmap: &mut Pixmap,
    images: &mut ImageCache,
    opacity: f32,
) {
    let Some(source) = &node.image else {
        return;
    };
    if rect.width <= 0.0 || rect.height <= 0.0 {
        return;
    }
    let borders = node.style.border_widths();
    let inset_x_left = borders.left + node.style.padding.left;
    let inset_x_right = borders.right + node.style.padding.right;
    let inset_y_top = borders.top + node.style.padding.top;
    let inset_y_bottom = borders.bottom + node.style.padding.bottom;
    let content = LayoutRect {
        x: rect.x + inset_x_left,
        y: rect.y + inset_y_top,
        width: rect.width - inset_x_left - inset_x_right,
        height: rect.height - inset_y_top - inset_y_bottom,
    };
    if content.width <= 0.0 || content.height <= 0.0 {
        return;
    }
    let pixel_width = content.width.round().max(1.0) as u32;
    let pixel_height = content.height.round().max(1.0) as u32;
    let tint = node.image_recolor.then_some(node.style.color);
    let Some(image) = images.get(source, pixel_width, pixel_height, tint) else {
        return;
    };
    let effect_opacity = match node.style.icon_effect {
        IconEffect::Dim => 0.5,
        IconEffect::Highlight | IconEffect::None => 1.0,
    };
    let paint = PixmapPaint {
        opacity: opacity * effect_opacity,
        ..PixmapPaint::default()
    };
    pixmap.draw_pixmap(
        content.x.round() as i32,
        content.y.round() as i32,
        image.as_ref().as_ref(),
        &paint,
        Transform::identity(),
        None,
    );
}

fn label_text_align(node: &Node) -> TextAlign {
    match node.justify {
        DomJustify::Left => node.style.text_align,
        DomJustify::Center => TextAlign::Center,
        DomJustify::Right => TextAlign::End,
    }
}

fn measure_label(
    text: &mut TextEngine,
    string: &str,
    markup: bool,
    font_size: f32,
    max_width: f32,
    font: &FontSpec,
) -> (f32, f32) {
    if markup {
        text.measure_markup_styled(string, font_size, max_width, font)
    } else {
        text.measure_styled(string, font_size, max_width, font)
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_label_string(
    text: &mut TextEngine,
    pixmap: &mut Pixmap,
    string: &str,
    markup: bool,
    x: f32,
    y: f32,
    font_size: f32,
    max_width: f32,
    color: [u8; 4],
    font: &FontSpec,
    align: TextAlign,
) {
    if markup {
        text.draw_markup_styled(
            pixmap, string, x, y, font_size, max_width, color, font, align,
        );
    } else {
        text.draw_styled(
            pixmap, string, x, y, font_size, max_width, color, font, align,
        );
    }
}

fn rotate_pixmap(src: &Pixmap, degrees: u16) -> Option<Pixmap> {
    let (width, height) = (src.width(), src.height());
    let (new_width, new_height) = match degrees {
        90 | 270 => (height, width),
        180 => (width, height),
        _ => return None,
    };
    let mut dst = Pixmap::new(new_width.max(1), new_height.max(1))?;
    let src_data = src.data();
    let dst_data = dst.data_mut();
    let w = width as usize;
    let h = height as usize;
    for y in 0..h {
        for x in 0..w {
            let (dx, dy) = match degrees {
                90 => (h - 1 - y, x),
                180 => (w - 1 - x, h - 1 - y),
                270 => (y, w - 1 - x),
                _ => (x, y),
            };
            let src_index = (y * w + x) * 4;
            let dst_index = (dy * new_width as usize + dx) * 4;
            dst_data[dst_index..dst_index + 4].copy_from_slice(&src_data[src_index..src_index + 4]);
        }
    }
    Some(dst)
}

fn draw_text(
    node: &Node,
    rect: LayoutRect,
    pixmap: &mut Pixmap,
    text: &mut TextEngine,
    opacity: f32,
) {
    if node.text.is_empty() {
        return;
    }
    let content = content_rect(node, rect);
    if content.width <= 0.0
        || content.height <= 0.0
        || !node.style.font_size.is_finite()
        || node.style.font_size <= 0.0
    {
        return;
    }
    let [r, g, b, alpha] = node.style.color.to_rgba8();
    let a = (f32::from(alpha) * opacity).round() as u8;
    let color = [r, g, b, a];
    let font = FontSpec::from_style(&node.style);
    let align = label_text_align(node);
    let rotated = matches!(node.rotate, 90 | 180 | 270);
    let mut font_size = node.style.font_size;
    let mut markup = node.markup;
    let mut string = node.text.clone();

    let measure_width = 100_000.0;
    let (mut natural_width, mut natural_height) =
        measure_label(text, &string, markup, font_size, measure_width, &font);

    // FitHeight: shrink the font until every line fits the allocated height.
    if node.fit_height && natural_height > 0.0 {
        let scale = (content.height / natural_height).min(1.0);
        if scale < 0.999 {
            font_size *= scale;
            let measured = measure_label(text, &string, markup, font_size, measure_width, &font);
            natural_width = measured.0;
            natural_height = measured.1;
        }
    }

    let available_main = if matches!(node.rotate, 90 | 270) {
        content.height
    } else {
        content.width
    };

    // Ellipsize overflowing single-line text with an ellipsis character.
    if node.ellipsize && natural_width > available_main {
        let plain: String = if markup {
            crate::markup::parse(&string)
                .into_iter()
                .map(|run| run.text)
                .collect()
        } else {
            string.clone()
        };
        let chars: Vec<char> = plain.chars().collect();
        let mut low = 0usize;
        let mut high = chars.len();
        while low < high {
            let mid = (low + high).div_ceil(2);
            let mut candidate: String = chars[..mid].iter().collect();
            candidate.push('…');
            let (width, _) = measure_label(text, &candidate, false, font_size, 100_000.0, &font);
            if width <= available_main {
                low = mid;
            } else {
                high = mid - 1;
            }
        }
        let mut candidate: String = chars[..low].iter().collect();
        candidate.push('…');
        string = candidate;
        markup = false;
        let measured = measure_label(text, &string, false, font_size, 100_000.0, &font);
        natural_width = measured.0;
        natural_height = measured.1;
    }

    let xalign = node.xalign.unwrap_or(0.5).clamp(0.0, 1.0);
    let yalign = node.yalign.unwrap_or(0.5).clamp(0.0, 1.0);

    if rotated {
        let temp_width = natural_width.ceil().max(1.0) as u32;
        let temp_height = natural_height.ceil().max(1.0) as u32;
        if temp_width > 8192 || temp_height > 8192 {
            return;
        }
        let Some(mut temp) = Pixmap::new(temp_width, temp_height) else {
            return;
        };
        if !node.style.text_shadows.is_empty() {
            let opacity = f32::from(color[3]) / 255.0;
            draw_text_shadows(
                text,
                &mut temp,
                &string,
                markup,
                0.0,
                0.0,
                font_size,
                temp_width as f32,
                natural_width,
                natural_height,
                &font,
                TextAlign::Start,
                &node.style.text_shadows,
                opacity,
            );
        }
        draw_label_string(
            text,
            &mut temp,
            &string,
            markup,
            0.0,
            0.0,
            font_size,
            temp_width as f32,
            color,
            &font,
            TextAlign::Start,
        );
        let Some(rotated_pixmap) = rotate_pixmap(&temp, node.rotate) else {
            return;
        };
        let (draw_width, draw_height) = if matches!(node.rotate, 90 | 270) {
            (natural_height, natural_width)
        } else {
            (natural_width, natural_height)
        };
        let offset_x = (content.width - draw_width) * xalign;
        let offset_y = (content.height - draw_height) * yalign;
        pixmap.draw_pixmap(
            (content.x + offset_x).round() as i32,
            (content.y + offset_y).round() as i32,
            rotated_pixmap.as_ref(),
            &PixmapPaint::default(),
            Transform::identity(),
            None,
        );
        return;
    }

    let draw_width = natural_width.min(content.width);
    let offset_x = (content.width - draw_width) * xalign;
    let offset_y = (content.height - natural_height) * yalign;
    let limit_width = if node.single_line || node.ellipsize {
        draw_width.max(1.0)
    } else {
        natural_width.max(content.width).max(1.0)
    };
    let draw_x = content.x + offset_x;
    let draw_y = content.y + offset_y;
    if !node.style.text_shadows.is_empty() {
        let opacity = f32::from(color[3]) / 255.0;
        draw_text_shadows(
            text,
            pixmap,
            &string,
            markup,
            draw_x,
            draw_y,
            font_size,
            limit_width,
            natural_width,
            natural_height,
            &font,
            align,
            &node.style.text_shadows,
            opacity,
        );
    }
    draw_label_string(
        text,
        pixmap,
        &string,
        markup,
        draw_x,
        draw_y,
        font_size,
        limit_width,
        color,
        &font,
        align,
    );
}

#[allow(clippy::too_many_arguments)]
fn draw_text_shadows(
    text: &mut TextEngine,
    pixmap: &mut Pixmap,
    string: &str,
    markup: bool,
    x: f32,
    y: f32,
    font_size: f32,
    limit_width: f32,
    natural_width: f32,
    natural_height: f32,
    font: &FontSpec,
    align: TextAlign,
    shadows: &[TextShadow],
    opacity: f32,
) {
    for shadow in shadows {
        let [r, g, b, a] = shadow.color.to_rgba8();
        let alpha = (f32::from(a) * opacity).round().clamp(0.0, 255.0) as u8;
        if alpha == 0 {
            continue;
        }
        let shadow_x = x + shadow.offset_x;
        let shadow_y = y + shadow.offset_y;
        if shadow.blur <= 0.0 {
            draw_label_string(
                text,
                pixmap,
                string,
                markup,
                shadow_x,
                shadow_y,
                font_size,
                limit_width,
                [r, g, b, alpha],
                font,
                align,
            );
            continue;
        }
        let pad = (shadow.blur * 1.5).ceil() as i32 + 2;
        let temp_width = (natural_width.ceil() as i32 + pad * 2).clamp(1, 8192) as u32;
        let temp_height = (natural_height.ceil() as i32 + pad * 2).clamp(1, 8192) as u32;
        let Some(mut temp) = Pixmap::new(temp_width, temp_height) else {
            continue;
        };
        draw_label_string(
            text,
            &mut temp,
            string,
            markup,
            pad as f32,
            pad as f32,
            font_size,
            temp_width as f32,
            [255, 255, 255, 255],
            font,
            align,
        );
        let Some(mut mask) = Mask::new(temp_width, temp_height) else {
            continue;
        };
        for (pixel, target) in temp
            .data()
            .as_chunks::<4>()
            .0
            .iter()
            .zip(mask.data_mut().iter_mut())
        {
            *target = pixel[3];
        }
        blur_mask(&mut mask, shadow.blur * 0.5);
        blend_mask_at(
            pixmap,
            &mask,
            shadow.color,
            opacity,
            shadow_x.round() as i32 - pad,
            shadow_y.round() as i32 - pad,
        );
    }
}

fn blend_mask_at(
    pixmap: &mut Pixmap,
    mask: &Mask,
    color: Rgba,
    opacity: f32,
    offset_x: i32,
    offset_y: i32,
) {
    let [r, g, b, _] = color.to_rgba8();
    let src_rgb = [f32::from(r), f32::from(g), f32::from(b)];
    let src_alpha = color.a.clamp(0.0, 1.0) * opacity.clamp(0.0, 1.0);
    let pm_width = pixmap.width() as i32;
    let pm_height = pixmap.height() as i32;
    let mask_width = mask.width() as i32;
    let mask_height = mask.height() as i32;
    let mask_data = mask.data();
    let data = pixmap.data_mut();
    for my in 0..mask_height {
        let py = my + offset_y;
        if py < 0 || py >= pm_height {
            continue;
        }
        for mx in 0..mask_width {
            let px = mx + offset_x;
            if px < 0 || px >= pm_width {
                continue;
            }
            let coverage = mask_data[(my * mask_width + mx) as usize];
            let alpha = f32::from(coverage) / 255.0 * src_alpha;
            if alpha <= 0.0 {
                continue;
            }
            let index = ((py * pm_width + px) * 4) as usize;
            let inverse = 1.0 - alpha;
            for channel in 0..3 {
                let dst = f32::from(data[index + channel]);
                data[index + channel] = (src_rgb[channel] * alpha + dst * inverse)
                    .round()
                    .clamp(0.0, 255.0) as u8;
            }
            let dst_alpha = f32::from(data[index + 3]);
            data[index + 3] = (alpha * 255.0 + dst_alpha * inverse)
                .round()
                .clamp(0.0, 255.0) as u8;
        }
    }
}

fn content_rect(node: &Node, rect: LayoutRect) -> LayoutRect {
    let borders = node.style.border_widths();
    let left = borders.left + node.style.padding.left;
    let right = borders.right + node.style.padding.right;
    let top = borders.top + node.style.padding.top;
    let bottom = borders.bottom + node.style.padding.bottom;
    LayoutRect {
        x: rect.x + left,
        y: rect.y + top,
        width: (rect.width - left - right).max(0.0),
        height: (rect.height - top - bottom).max(0.0),
    }
}

fn colored_paint(color: Rgba, alpha_factor: f32, opacity: f32) -> Paint<'static> {
    let [r, g, b, _] = color.to_rgba8();
    let mut paint = Paint::default();
    let alpha = (color.a.clamp(0.0, 1.0) * alpha_factor * opacity.clamp(0.0, 1.0)).clamp(0.0, 1.0);
    paint.set_color_rgba8(r, g, b, (alpha * 255.0).round() as u8);
    paint.anti_alias = true;
    paint
}

fn segment_path(points: &[(f32, f32)]) -> Option<Path> {
    let mut builder = PathBuilder::new();
    let mut iter = points.iter();
    let first = *iter.next()?;
    builder.move_to(first.0, first.1);
    for &(x, y) in iter {
        builder.line_to(x, y);
    }
    builder.finish()
}

fn fill_rect(pixmap: &mut Pixmap, rect: LayoutRect, paint: &Paint<'_>) {
    if rect.width <= 0.0 || rect.height <= 0.0 {
        return;
    }
    if let Some(path) = rounded_rect(rect, Corners::default()) {
        pixmap.fill_path(&path, paint, FillRule::Winding, Transform::identity(), None);
    }
}

fn draw_graph(node: &Node, rect: LayoutRect, pixmap: &mut Pixmap, opacity: f32) {
    let Some(graph) = &node.graph else {
        return;
    };
    let content = content_rect(node, rect);
    let width = content.width;
    let height = content.height - 1.0;
    if width <= 0.0 || height <= 1.0 || graph.values.is_empty() {
        return;
    }
    let fg = node.style.color;
    let datapoints = usize::from(graph.datapoints.max(1));
    let values_count = graph.values.len().min(datapoints);
    let empty_space = datapoints - values_count;
    let step_width = width / datapoints as f32;

    let points: Vec<(f32, f32)> = (empty_space..datapoints)
        .map(|index| {
            let value_index = index - empty_space;
            let value = graph.values[value_index] as f32;
            let x = content.x + index as f32 * step_width;
            let y = content.y + height - (value / 100.0 * height);
            (x, y)
        })
        .collect();
    if points.is_empty() {
        return;
    }

    match graph.graph_type {
        GraphType::Line => {
            // Filled area below the line (foreground at 30 % alpha). A
            // single sample forms a zero-width polygon, which tiny-skia
            // rejects as a degenerate fill; wait for a second sample.
            if points.len() >= 2 {
                let mut area = points.clone();
                let first_x = points[0].0;
                let last_x = points[points.len() - 1].0;
                area.push((last_x, content.y + height));
                area.push((first_x, content.y + height));
                let mut closed = PathBuilder::new();
                let mut iter = area.iter();
                if let Some(&(first_x, first_y)) = iter.next() {
                    closed.move_to(first_x, first_y);
                    for &(x, y) in iter {
                        closed.line_to(x, y);
                    }
                    closed.close();
                    if let Some(closed_path) = closed.finish() {
                        pixmap.fill_path(
                            &closed_path,
                            &colored_paint(fg, 0.3, opacity),
                            FillRule::Winding,
                            Transform::identity(),
                            None,
                        );
                    }
                }
            }
            if let Some(path) = segment_path(&points) {
                let stroke = Stroke {
                    width: 1.0,
                    line_join: LineJoin::Miter,
                    ..Stroke::default()
                };
                pixmap.stroke_path(
                    &path,
                    &colored_paint(fg, 1.0, opacity),
                    &stroke,
                    Transform::identity(),
                    None,
                );
            }
        }
        GraphType::Bar => {
            let current = graph.values.last().copied().unwrap_or(0).clamp(0, 100) as f32;
            let bottom = content.y + height;
            // Green 0..40 %, yellow 40..75 %, orange 75..85 %, red 85..100 %.
            let sections = [
                (0.0f32, current.min(40.0), 0.5f32),
                (40.0, current.min(75.0), 0.7f32),
                (75.0, current.min(85.0), 0.85f32),
                (85.0, current.min(100.0), 1.0f32),
            ];
            for (low, high, alpha) in sections {
                if high > low {
                    let y_low = bottom - high / 100.0 * height;
                    let h = (high - low) / 100.0 * height;
                    fill_rect(
                        pixmap,
                        LayoutRect {
                            x: content.x,
                            y: y_low,
                            width,
                            height: h,
                        },
                        &colored_paint(fg, alpha, opacity),
                    );
                }
            }
            let value_height = current / 100.0 * height;
            fill_rect(
                pixmap,
                LayoutRect {
                    x: content.x,
                    y: bottom - value_height,
                    width,
                    height: 2.0,
                },
                &colored_paint(Rgba::new(0.2, 0.2, 0.2, 0.8), 1.0, opacity),
            );
        }
        GraphType::Gauge => {
            let center_x = content.x + width / 2.0;
            let center_y = content.y + height;
            let radius = height / 2.0;
            let stroke = Stroke {
                width: 10.0,
                line_join: LineJoin::Miter,
                ..Stroke::default()
            };
            let mut arc_path = |from: f32, to: f32, alpha: f32| {
                let steps = 24;
                let mut builder = PathBuilder::new();
                for step in 0..=steps {
                    let t = step as f32 / steps as f32;
                    let angle = from + (to - from) * t;
                    let x = center_x + radius * angle.cos();
                    let y = center_y + radius * angle.sin();
                    if step == 0 {
                        builder.move_to(x, y);
                    } else {
                        builder.line_to(x, y);
                    }
                }
                if let Some(path) = builder.finish() {
                    pixmap.stroke_path(
                        &path,
                        &colored_paint(fg, alpha, opacity),
                        &stroke,
                        Transform::identity(),
                        None,
                    );
                }
            };
            let pi = std::f32::consts::PI;
            let angle1 = pi;
            let angle2 = angle1 + 0.3 * angle1;
            let angle3 = angle2 + 0.3 * angle2;
            arc_path(angle1, angle2, 0.5);
            arc_path(angle2, angle3, 0.75);
            arc_path(angle3, 2.0 * pi, 1.0);

            let current = graph.values.last().copied().unwrap_or(0).clamp(0, 100) as f32;
            let percentage = current / 100.0;
            let needle_angle = pi * percentage;
            let needle_x = center_x - radius * needle_angle.cos();
            let needle_y = center_y - radius * needle_angle.sin();
            if let Some(path) = segment_path(&[(center_x, center_y), (needle_x, needle_y)]) {
                let needle_stroke = Stroke {
                    width: 2.0,
                    line_join: LineJoin::Miter,
                    ..Stroke::default()
                };
                pixmap.stroke_path(
                    &path,
                    &colored_paint(Rgba::WHITE, 1.0, opacity),
                    &needle_stroke,
                    Transform::identity(),
                    None,
                );
            }
        }
    }
}

fn slider_style_paints(style: &ComputedStyle) -> bool {
    style.background_color.a > 0.0
        || !style.background_images.is_empty()
        || !style.background_urls.is_empty()
        || !style.box_shadows.is_empty()
        || style.border_widths() != Edges::default()
}

/// Resolves one dimension of a slider subnode. Zero `min-width`/`min-height`
/// (commonly used by themes to reset GTK defaults) does not collapse the
/// default size; explicit width/height and non-zero min/max bounds apply.
fn slider_dimension(exact: Option<f32>, min: Option<f32>, max: Option<f32>, default: f32) -> f32 {
    let mut value = exact
        .or_else(|| min.filter(|v| *v > 0.0))
        .unwrap_or(default);
    if let Some(max) = max {
        value = value.min(max.max(0.0));
    }
    if let Some(min) = min {
        value = value.max(min.max(0.0));
    }
    value.max(0.0)
}

fn draw_slider(
    dom: &Dom,
    node: &Node,
    rect: LayoutRect,
    pixmap: &mut Pixmap,
    images: &mut ImageCache,
    opacity: f32,
) {
    let Some(slider) = &node.slider else {
        return;
    };
    let content = content_rect(node, rect);
    if content.width <= 0.0 || content.height <= 0.0 {
        return;
    }
    // The visible `trough` child participates in layout, so CSS min-width /
    // min-height / margins on `many` slider themes size it correctly.
    let trough_rect = node
        .children
        .iter()
        .copied()
        .find_map(|child| {
            dom.node(child)
                .filter(|child| child.tag == "trough")
                .and_then(|child| child.layout)
        })
        .filter(|r| r.width > 0.0 && r.height > 0.0)
        .unwrap_or(content);
    let fg = node.style.color;
    let span = (slider.max - slider.min).max(f32::EPSILON);
    let fraction = ((slider.value - slider.min) / span).clamp(0.0, 1.0);

    let trough_painted = slider
        .trough_style
        .as_ref()
        .is_some_and(|part| part.matched && slider_style_paints(&part.style));
    if !trough_painted {
        // Adwaita-style fallback track when the theme did not style `trough`.
        let track_color = colored_paint(fg, 0.3, opacity);
        let track = if slider.vertical {
            let track_w = 4.0f32.min(trough_rect.width);
            LayoutRect {
                x: trough_rect.x + (trough_rect.width - track_w) / 2.0,
                y: trough_rect.y,
                width: track_w,
                height: trough_rect.height,
            }
        } else {
            let track_h = 4.0f32.min(trough_rect.height);
            LayoutRect {
                x: trough_rect.x,
                y: trough_rect.y + (trough_rect.height - track_h) / 2.0,
                width: trough_rect.width,
                height: track_h,
            }
        };
        fill_rect(pixmap, track, &track_color);
    }

    let cross = if slider.vertical {
        trough_rect.width
    } else {
        trough_rect.height
    };
    let default_r = (4.0f32 * 1.5).max(4.0).min((cross / 2.0).max(1.0));
    let default_d = default_r * 2.0;

    let highlight_style = slider.highlight_style.as_ref();
    let matched_highlight = highlight_style.filter(|part| part.matched);
    let highlight_painted = matched_highlight.is_some_and(|part| slider_style_paints(&part.style));
    let highlight_cross = match matched_highlight {
        Some(part) => {
            let style = &part.style;
            if slider.vertical {
                slider_dimension(
                    style.width,
                    style.min_width,
                    style.max_width,
                    trough_rect.width,
                )
            } else {
                slider_dimension(
                    style.height,
                    style.min_height,
                    style.max_height,
                    trough_rect.height,
                )
            }
        }
        None => cross,
    };
    let highlight_length = |raw: f32| -> f32 {
        let mut value = raw;
        if let Some(part) = matched_highlight {
            let style = &part.style;
            let (min, max) = if slider.vertical {
                (style.min_height, style.max_height)
            } else {
                (style.min_width, style.max_width)
            };
            if value > 0.0
                && let Some(min) = min
            {
                value = value.max(min.max(0.0));
            }
            if let Some(max) = max {
                value = value.min(max.max(0.0));
            }
        }
        value.max(0.0)
    };

    let (highlight_rect, knob_center_x, knob_center_y) = if slider.vertical {
        let raw_h = trough_rect.height * fraction;
        let fill_h = highlight_length(raw_h).min(trough_rect.height);
        let fill_y = if slider.inverted {
            trough_rect.y + trough_rect.height - fill_h
        } else {
            trough_rect.y
        };
        let highlight_rect = LayoutRect {
            x: trough_rect.x + (trough_rect.width - highlight_cross) / 2.0,
            y: fill_y,
            width: highlight_cross,
            height: fill_h,
        };
        let knob_y = if slider.inverted {
            trough_rect.y + trough_rect.height - raw_h
        } else {
            trough_rect.y + raw_h
        };
        (
            highlight_rect,
            trough_rect.x + trough_rect.width / 2.0,
            knob_y,
        )
    } else {
        let raw_w = trough_rect.width * fraction;
        let fill_w = highlight_length(raw_w).min(trough_rect.width);
        let fill_x = if slider.inverted {
            trough_rect.x + trough_rect.width - fill_w
        } else {
            trough_rect.x
        };
        let highlight_rect = LayoutRect {
            x: fill_x,
            y: trough_rect.y + (trough_rect.height - highlight_cross) / 2.0,
            width: fill_w,
            height: highlight_cross,
        };
        let knob_x = if slider.inverted {
            trough_rect.x + trough_rect.width - raw_w
        } else {
            trough_rect.x + raw_w
        };
        (
            highlight_rect,
            knob_x,
            trough_rect.y + trough_rect.height / 2.0,
        )
    };

    // Highlight: explicit `highlight` paint styling wins; geometry still
    // honors min-height/min-width/height/width; otherwise use currentColor.
    match matched_highlight {
        Some(part) if part.style.opacity > 0.001 => {
            let layer_opacity = opacity * part.style.opacity.clamp(0.0, 1.0);
            if highlight_painted {
                draw_styled_box(&part.style, highlight_rect, pixmap, images, layer_opacity);
            } else {
                let mut fallback = part.style.clone();
                fallback.background_color = fg;
                fallback.background_images.clear();
                fallback.background_urls.clear();
                fallback.box_shadows.clear();
                draw_styled_box(&fallback, highlight_rect, pixmap, images, layer_opacity);
            }
        }
        None => {
            let mut fallback = ComputedStyle::default();
            fallback.background_color = fg;
            draw_styled_box(&fallback, highlight_rect, pixmap, images, opacity);
        }
        _ => {}
    }

    // Knob: GTK's `slider` subnode. A matching rule can hide it via opacity or
    // paint it; an empty/min-size-only rule still gets the default knob.
    let (knob_w, knob_h) = match &slider.knob_style {
        Some(part) if part.matched => {
            let style = &part.style;
            (
                slider_dimension(style.width, style.min_width, style.max_width, default_d),
                slider_dimension(style.height, style.min_height, style.max_height, default_d),
            )
        }
        _ => (default_d, default_d),
    };
    let knob_rect = if slider.vertical {
        let cross_center = trough_rect.x + trough_rect.width / 2.0;
        let y = if trough_rect.height > knob_h {
            (knob_center_y - knob_h / 2.0)
                .clamp(trough_rect.y, trough_rect.y + trough_rect.height - knob_h)
        } else {
            trough_rect.y + (trough_rect.height - knob_h) / 2.0
        };
        LayoutRect {
            x: cross_center - knob_w / 2.0,
            y,
            width: knob_w,
            height: knob_h,
        }
    } else {
        let cross_center = trough_rect.y + trough_rect.height / 2.0;
        let x = if trough_rect.width > knob_w {
            (knob_center_x - knob_w / 2.0)
                .clamp(trough_rect.x, trough_rect.x + trough_rect.width - knob_w)
        } else {
            trough_rect.x + (trough_rect.width - knob_w) / 2.0
        };
        LayoutRect {
            x,
            y: cross_center - knob_h / 2.0,
            width: knob_w,
            height: knob_h,
        }
    };
    let knob_hidden = slider
        .knob_style
        .as_ref()
        .is_some_and(|part| part.matched && part.style.opacity <= 0.001);
    if !knob_hidden {
        let custom = slider
            .knob_style
            .as_ref()
            .filter(|part| part.matched && slider_style_paints(&part.style));
        if let Some(part) = custom {
            draw_styled_box(
                &part.style,
                knob_rect,
                pixmap,
                images,
                opacity * part.style.opacity.clamp(0.0, 1.0),
            );
        } else {
            let mut fallback = ComputedStyle::default();
            fallback.background_color = fg;
            fallback.border_radius = Corners::all(knob_w.min(knob_h) / 2.0);
            draw_styled_box(&fallback, knob_rect, pixmap, images, opacity);
        }
    }
}

/// Rounded rectangle path with circular corners.
pub fn rounded_rect(rect: LayoutRect, corners: Corners) -> Option<Path> {
    rounded_rect_radii(rect, Radii::from(corners))
}

/// Rounded rectangle path with elliptical (horizontal/vertical) corner radii.
pub fn rounded_rect_radii(rect: LayoutRect, radii: Radii) -> Option<Path> {
    let mut builder = PathBuilder::new();
    push_rounded_rect_radii(&mut builder, rect, radii);
    builder.finish()
}

fn clamp_radii(rect: LayoutRect, radii: Radii) -> Radii {
    let w = rect.width.max(0.0);
    let h = rect.height.max(0.0);
    // Clamp negative values, then apply the CSS corner-overlap constraint.
    let clean = |c: Corners| Corners {
        top_left: c.top_left.max(0.0),
        top_right: c.top_right.max(0.0),
        bottom_right: c.bottom_right.max(0.0),
        bottom_left: c.bottom_left.max(0.0),
    };
    let mut radii = Radii {
        x: clean(radii.x),
        y: clean(radii.y),
    };
    let mut factor = 1.0f32;
    let mut tighten = |sum: f32, side: f32| {
        if sum > side && sum > 0.0 {
            factor = factor.min(side / sum);
        }
    };
    tighten(radii.x.top_left + radii.x.top_right, w);
    tighten(radii.x.bottom_left + radii.x.bottom_right, w);
    tighten(radii.y.top_left + radii.y.bottom_left, h);
    tighten(radii.y.top_right + radii.y.bottom_right, h);
    if factor < 1.0 {
        radii = radii.scaled(factor);
    }
    radii
}

fn push_rounded_rect_radii(builder: &mut PathBuilder, rect: LayoutRect, radii: Radii) {
    let x = rect.x;
    let y = rect.y;
    let w = rect.width;
    let h = rect.height;
    if w <= 0.0 || h <= 0.0 {
        return;
    }
    let radii = clamp_radii(rect, radii);
    let tl_x = radii.x.top_left;
    let tl_y = radii.y.top_left;
    let tr_x = radii.x.top_right;
    let tr_y = radii.y.top_right;
    let br_x = radii.x.bottom_right;
    let br_y = radii.y.bottom_right;
    let bl_x = radii.x.bottom_left;
    let bl_y = radii.y.bottom_left;

    builder.move_to(x + tl_x, y);
    builder.line_to(x + w - tr_x, y);
    if tr_x > 0.0 || tr_y > 0.0 {
        builder.quad_to(x + w, y, x + w, y + tr_y);
    }
    builder.line_to(x + w, y + h - br_y);
    if br_x > 0.0 || br_y > 0.0 {
        builder.quad_to(x + w, y + h, x + w - br_x, y + h);
    }
    builder.line_to(x + bl_x, y + h);
    if bl_x > 0.0 || bl_y > 0.0 {
        builder.quad_to(x, y + h, x, y + h - bl_y);
    }
    builder.line_to(x, y + tl_y);
    if tl_x > 0.0 || tl_y > 0.0 {
        builder.quad_to(x, y, x + tl_x, y);
    }
    builder.close();
}

fn border_ring(rect: LayoutRect, widths: Edges, radii: Radii) -> Option<Path> {
    let inner_rect = LayoutRect {
        x: rect.x + widths.left,
        y: rect.y + widths.top,
        width: (rect.width - widths.left - widths.right).max(0.0),
        height: (rect.height - widths.top - widths.bottom).max(0.0),
    };
    let inner_corners = |corners: Corners| Corners {
        top_left: (corners.top_left - widths.left.max(widths.top)).max(0.0),
        top_right: (corners.top_right - widths.right.max(widths.top)).max(0.0),
        bottom_right: (corners.bottom_right - widths.right.max(widths.bottom)).max(0.0),
        bottom_left: (corners.bottom_left - widths.left.max(widths.bottom)).max(0.0),
    };
    let inner_radii = Radii {
        x: inner_corners(radii.x),
        y: inner_corners(radii.y),
    };
    let mut builder = PathBuilder::new();
    push_rounded_rect_radii(&mut builder, rect, radii);
    push_rounded_rect_radii(&mut builder, inner_rect, inner_radii);
    builder.finish()
}

/// Convenience stroke used by sliders and separators.
pub fn stroke_rect(pixmap: &mut Pixmap, rect: LayoutRect, width: f32, color: Color) {
    let Some(path) = rounded_rect(rect, Corners::default()) else {
        return;
    };
    let mut paint = Paint::default();
    paint.set_color(color);
    paint.anti_alias = true;
    let stroke = Stroke {
        width,
        line_join: LineJoin::Miter,
        ..Stroke::default()
    };
    pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::css::style::ComputedStyle;
    use crate::dom::Axis;

    #[test]
    fn data_uri_source_decodes_base64_and_percent_payloads() {
        assert_eq!(decode_base64("SGVsbG8="), Some(b"Hello".to_vec()));
        assert_eq!(percent_decode("a%20b%2F"), Some(b"a b/".to_vec()));
        let base64 = data_uri_source("DATA:image/png;base64,SGVsbG8=");
        assert!(base64.is_some());
        let percent = data_uri_source("data:image/svg+xml,%3Csvg%2F%3E");
        assert!(percent.is_some());
        assert!(data_uri_source("data:image/png;base64,").is_none());
        assert!(data_uri_source("data:image/png,%ZZ").is_none());
        assert!(data_uri_source("file:///tmp/a.png").is_none());
    }

    fn build() -> Dom {
        let mut dom = Dom::new();
        let root = dom.create_node("window");
        dom.set_root(root);
        dom.node_mut(root).unwrap().style = ComputedStyle {
            background_color: crate::css::color::Rgba::from_rgba8(255, 0, 0, 255),
            ..Default::default()
        };
        let label = dom.create_node("label");
        dom.set_text(label, "12:34");
        dom.node_mut(label).unwrap().style = ComputedStyle {
            color: crate::css::color::Rgba::WHITE,
            font_size: 14.0,
            ..Default::default()
        };
        dom.set_axis(root, Axis::Horizontal);
        dom.append_child(root, label);
        dom
    }

    #[test]
    fn url_background_is_rendered_with_size_and_position() {
        let dir = std::env::temp_dir().join(format!("waybar-render-bg-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let icon = dir.join("red.svg");
        std::fs::write(
            &icon,
            "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"16\" height=\"16\"><rect width=\"16\" height=\"16\" fill=\"#ff0000\"/></svg>",
        )
        .unwrap();
        let mut dom = Dom::new();
        let root = dom.create_node("window");
        dom.set_root(root);
        let mut style = ComputedStyle::default();
        style.background_urls = vec![icon.to_string_lossy().into_owned()];
        style.background_size.width = BackgroundDimension::Px(8.0);
        style.background_size.height = BackgroundDimension::Px(8.0);
        style.background_position.x = BackgroundPositionValue::Px(4.0);
        style.background_position.y = BackgroundPositionValue::Px(6.0);
        style.background_repeat.x = false;
        style.background_repeat.y = false;
        dom.node_mut(root).unwrap().style = style;
        let mut text = TextEngine::new();
        crate::layout::compute(&mut dom, (32.0, 32.0), &mut text).unwrap();
        let pixmap = render(&dom, 32, 32, &mut text).unwrap();
        let pixel = pixmap.pixel(7, 9).unwrap();
        assert_eq!((pixel.red(), pixel.green(), pixel.blue()), (255, 0, 0));
        let outside = pixmap.pixel(2, 2).unwrap();
        assert_eq!(outside.alpha(), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn slider_dom(
        value: f32,
        highlight: Option<crate::dom::SliderPartStyle>,
        knob: Option<crate::dom::SliderPartStyle>,
    ) -> Dom {
        use crate::css::color::Rgba;
        use crate::dom::{SliderData, SliderPartStyle};
        let mut dom = Dom::new();
        let root = dom.create_node("window");
        dom.set_root(root);
        dom.node_mut(root).unwrap().layout = Some(LayoutRect {
            x: 0.0,
            y: 0.0,
            width: 40.0,
            height: 20.0,
        });
        let scale = dom.create_node("scale");
        dom.append_child(root, scale);
        {
            let node = dom.node_mut(scale).unwrap();
            node.layout = Some(LayoutRect {
                x: 0.0,
                y: 0.0,
                width: 40.0,
                height: 20.0,
            });
            node.style.color = Rgba::WHITE;
            node.slider = Some(SliderData {
                value,
                min: 0.0,
                max: 100.0,
                vertical: false,
                inverted: false,
                trough_style: Some(SliderPartStyle {
                    style: ComputedStyle {
                        background_color: Rgba::from_rgba8(0, 0, 255, 255),
                        ..Default::default()
                    },
                    matched: true,
                }),
                highlight_style: highlight,
                knob_style: knob,
            });
        }
        let trough = dom.create_node("trough");
        dom.append_child(scale, trough);
        {
            let node = dom.node_mut(trough).unwrap();
            node.layout = Some(LayoutRect {
                x: 0.0,
                y: 0.0,
                width: 40.0,
                height: 20.0,
            });
            node.style.background_color = Rgba::from_rgba8(0, 0, 255, 255);
        }
        dom
    }

    fn render_slider(dom: &Dom) -> Pixmap {
        let mut text = TextEngine::new();
        render(dom, 40, 20, &mut text).expect("render")
    }

    fn rgb(pixmap: &Pixmap, x: u32, y: u32) -> (u8, u8, u8) {
        let pixel = pixmap.pixel(x, y).unwrap();
        (pixel.red(), pixel.green(), pixel.blue())
    }

    #[test]
    fn slider_highlight_min_height_falls_back_to_current_color() {
        use crate::dom::SliderPartStyle;
        let highlight = SliderPartStyle {
            style: ComputedStyle {
                min_height: Some(10.0),
                ..Default::default()
            },
            matched: true,
        };
        let dom = slider_dom(100.0, Some(highlight), None);
        let pixmap = render_slider(&dom);
        // Trough is 20px tall; a 10px highlight centered vertically spans 5..15.
        assert_eq!(rgb(&pixmap, 20, 4), (0, 0, 255));
        assert_eq!(rgb(&pixmap, 20, 6), (255, 255, 255));
        assert_eq!(rgb(&pixmap, 20, 13), (255, 255, 255));
        assert_eq!(rgb(&pixmap, 20, 16), (0, 0, 255));
    }

    #[test]
    fn slider_highlight_min_width_applies_to_painted_highlight() {
        use crate::css::color::Rgba;
        use crate::dom::SliderPartStyle;
        let highlight = SliderPartStyle {
            style: ComputedStyle {
                background_color: Rgba::from_rgba8(255, 0, 0, 255),
                min_width: Some(10.0),
                ..Default::default()
            },
            matched: true,
        };
        let dom = slider_dom(10.0, Some(highlight), None);
        let pixmap = render_slider(&dom);
        // Sample above the knob (default knob spans vertically 4..16).
        assert_eq!(rgb(&pixmap, 5, 2), (255, 0, 0));
        assert_eq!(rgb(&pixmap, 15, 2), (0, 0, 255));
    }

    #[test]
    fn slider_empty_knob_rule_keeps_default_knob() {
        use crate::dom::SliderPartStyle;
        let knob = SliderPartStyle {
            style: ComputedStyle::default(),
            matched: true,
        };
        let dom = slider_dom(0.0, None, Some(knob));
        let pixmap = render_slider(&dom);
        assert_eq!(rgb(&pixmap, 6, 10), (255, 255, 255));
    }

    #[test]
    fn slider_zero_min_size_does_not_collapse_painted_knob() {
        use crate::css::color::Rgba;
        use crate::dom::SliderPartStyle;
        let knob = SliderPartStyle {
            style: ComputedStyle {
                min_width: Some(0.0),
                min_height: Some(0.0),
                background_color: Rgba::from_rgba8(255, 0, 0, 255),
                ..Default::default()
            },
            matched: true,
        };
        let dom = slider_dom(0.0, None, Some(knob));
        let pixmap = render_slider(&dom);
        assert_eq!(rgb(&pixmap, 6, 10), (255, 0, 0));
    }

    #[test]
    fn url_background_size_position_cover_and_clip_follow_css() {
        use crate::css::color::Rgba;
        use crate::css::style::{
            BackgroundDimension, BackgroundPosition, BackgroundPositionValue, BackgroundRepeat,
            BackgroundSize,
        };
        let dir = std::env::temp_dir().join(format!("waybar-render-bgcss-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let icon = dir.join("half.svg");
        std::fs::write(
            &icon,
            "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"20\" height=\"10\" viewBox=\"0 0 20 10\"><rect width=\"10\" height=\"10\" fill=\"#ff0000\"/><rect x=\"10\" width=\"10\" height=\"10\" fill=\"#00ff00\"/></svg>",
        )
        .unwrap();

        let render_style = |style: ComputedStyle| -> Pixmap {
            let mut dom = Dom::new();
            let root = dom.create_node("window");
            dom.set_root(root);
            dom.node_mut(root).unwrap().layout = Some(LayoutRect {
                x: 0.0,
                y: 0.0,
                width: 40.0,
                height: 40.0,
            });
            dom.node_mut(root).unwrap().style = style;
            let mut text = TextEngine::new();
            render(&dom, 40, 40, &mut text).expect("render")
        };
        let base = |size: BackgroundSize, position: BackgroundPosition| ComputedStyle {
            background_color: Rgba::from_rgba8(0, 0, 255, 255),
            background_urls: vec![icon.to_string_lossy().into_owned()],
            background_size: size,
            background_position: position,
            background_repeat: BackgroundRepeat { x: false, y: false },
            ..Default::default()
        };

        // Explicit 20x10 at (5,6): wide image is stretched to the given box.
        let size = BackgroundSize {
            width: BackgroundDimension::Px(20.0),
            height: BackgroundDimension::Px(10.0),
            ..Default::default()
        };
        let position = BackgroundPosition {
            x: BackgroundPositionValue::Px(5.0),
            y: BackgroundPositionValue::Px(6.0),
        };
        let pixmap = render_style(base(size, position));
        assert_eq!(rgb(&pixmap, 7, 8), (255, 0, 0));
        assert_eq!(rgb(&pixmap, 22, 8), (0, 255, 0));
        assert_eq!(rgb(&pixmap, 2, 2), (0, 0, 255));
        assert_eq!(rgb(&pixmap, 26, 18), (0, 0, 255));

        // Auto size uses intrinsic 20x10; centered at (10,15).
        let centered = BackgroundPosition {
            x: BackgroundPositionValue::Percent(0.5),
            y: BackgroundPositionValue::Percent(0.5),
        };
        let pixmap = render_style(base(BackgroundSize::default(), centered));
        assert_eq!(rgb(&pixmap, 12, 17), (255, 0, 0));
        assert_eq!(rgb(&pixmap, 28, 17), (0, 255, 0));
        assert_eq!(rgb(&pixmap, 12, 10), (0, 0, 255));

        // Cover: 20x10 scaled to 80x40, centered crop shows half boundary at x=20.
        let cover = BackgroundSize {
            cover: true,
            ..Default::default()
        };
        let pixmap = render_style(base(cover, centered));
        assert_eq!(rgb(&pixmap, 10, 20), (255, 0, 0));
        assert_eq!(rgb(&pixmap, 30, 20), (0, 255, 0));

        // Contain: 20x10 scaled to 40x20, vertically centered at y=10.
        let contain = BackgroundSize {
            contain: true,
            ..Default::default()
        };
        let pixmap = render_style(base(contain, centered));
        assert_eq!(rgb(&pixmap, 5, 12), (255, 0, 0));
        assert_eq!(rgb(&pixmap, 30, 12), (0, 255, 0));
        assert_eq!(rgb(&pixmap, 20, 5), (0, 0, 255));

        // Tiling repeats in both directions from a positioned origin.
        let tile = ComputedStyle {
            background_color: Rgba::from_rgba8(0, 0, 255, 255),
            background_urls: vec![icon.to_string_lossy().into_owned()],
            background_size: BackgroundSize {
                width: BackgroundDimension::Px(20.0),
                height: BackgroundDimension::Px(20.0),
                ..Default::default()
            },
            background_position: BackgroundPosition {
                x: BackgroundPositionValue::Px(10.0),
                y: BackgroundPositionValue::Px(0.0),
            },
            background_repeat: BackgroundRepeat { x: true, y: false },
            ..Default::default()
        };
        let pixmap = render_style(tile);
        assert_eq!(rgb(&pixmap, 15, 5), (255, 0, 0));
        assert_eq!(rgb(&pixmap, 25, 5), (0, 255, 0));
        // The tile grid wraps backwards from x=10 too (image starts at x=-10).
        assert_eq!(rgb(&pixmap, 5, 5), (0, 255, 0));
        assert_eq!(rgb(&pixmap, 15, 30), (0, 0, 255));

        // URL background is clipped to rounded corners.
        let clipped = ComputedStyle {
            background_color: Rgba::TRANSPARENT,
            background_urls: vec![icon.to_string_lossy().into_owned()],
            background_size: BackgroundSize {
                width: BackgroundDimension::Px(40.0),
                height: BackgroundDimension::Px(40.0),
                ..Default::default()
            },
            background_repeat: BackgroundRepeat { x: false, y: false },
            border_radius: Corners::all(20.0),
            border_radius_y: Corners::all(20.0),
            ..Default::default()
        };
        let pixmap = render_style(clipped);
        assert_eq!(pixmap.pixel(0, 0).unwrap().alpha(), 0);
        assert_eq!(pixmap.pixel(10, 10).unwrap().red(), 255);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn gradient_follows_background_size_position_and_clip() {
        use crate::css::color::Rgba;
        use crate::css::gradient::{BoxClip, parse as parse_gradient};
        use crate::css::style::{
            BackgroundDimension, BackgroundPosition, BackgroundPositionValue, BackgroundSize,
        };
        let render_style = |style: ComputedStyle| -> Pixmap {
            let mut dom = Dom::new();
            let root = dom.create_node("window");
            dom.set_root(root);
            dom.node_mut(root).unwrap().layout = Some(LayoutRect {
                x: 0.0,
                y: 0.0,
                width: 40.0,
                height: 40.0,
            });
            dom.node_mut(root).unwrap().style = style;
            let mut text = TextEngine::new();
            render(&dom, 40, 40, &mut text).expect("render")
        };
        let gradient = parse_gradient("linear-gradient(to right, #ff0000, #0000ff)").unwrap();

        // 200% wide gradient: the right edge of the 40px box is the midpoint.
        let pixmap = render_style(ComputedStyle {
            background_images: vec![gradient.clone()],
            background_size: BackgroundSize {
                width: BackgroundDimension::Percent(2.0),
                height: BackgroundDimension::Percent(1.0),
                ..Default::default()
            },
            ..Default::default()
        });
        let middle = pixmap.pixel(39, 20).unwrap();
        assert!(
            middle.red() > 100 && middle.blue() > 100,
            "expected midpoint at right edge, got {middle:?}"
        );
        let left = pixmap.pixel(1, 20).unwrap();
        assert!(left.red() > 240 && left.blue() < 20);

        // background-position: right shifts the 200% box left by 40px so the
        // box's right edge shows the gradient's end.
        let pixmap = render_style(ComputedStyle {
            background_images: vec![gradient.clone()],
            background_size: BackgroundSize {
                width: BackgroundDimension::Percent(2.0),
                height: BackgroundDimension::Percent(1.0),
                ..Default::default()
            },
            background_position: BackgroundPosition {
                x: BackgroundPositionValue::Percent(1.0),
                y: BackgroundPositionValue::Percent(0.5),
            },
            ..Default::default()
        });
        let right = pixmap.pixel(39, 20).unwrap();
        assert!(right.blue() > 240 && right.red() < 20, "got {right:?}");

        // padding-box clip leaves the 4px border ring unpainted.
        let solid = parse_gradient("linear-gradient(#ff0000, #ff0000)").unwrap();
        let mut padding_clipped = solid.clone();
        if let Gradient::Linear { clip, .. } = &mut padding_clipped {
            *clip = Some(BoxClip::PaddingBox);
        }
        let base = ComputedStyle {
            background_images: vec![padding_clipped],
            border_width: Edges::all(4.0),
            border_current: [false; 4],
            border_colors: [Rgba::TRANSPARENT; 4],
            ..Default::default()
        };
        let pixmap = render_style(base.clone());
        assert_eq!(pixmap.pixel(2, 20).unwrap().alpha(), 0);
        assert_eq!(pixmap.pixel(10, 20).unwrap().red(), 255);

        let pixmap = render_style(ComputedStyle {
            background_images: vec![solid],
            background_clip: Some(BoxClip::BorderBox),
            ..base
        });
        assert_eq!(pixmap.pixel(2, 20).unwrap().red(), 255);
    }

    #[test]
    fn renders_background_and_text() {
        let mut dom = build();
        let mut text = TextEngine::new();
        crate::layout::compute(&mut dom, (120.0, 30.0), &mut text).unwrap();
        let pixmap = render(&dom, 120, 30, &mut text).unwrap();
        assert_eq!(pixmap.pixel(60, 15).unwrap().red(), 255);
        assert_eq!(pixmap.pixel(60, 15).unwrap().green(), 0);
        // The label was laid out after the window's padding; find any pixel
        // that differs from the red background (text was drawn).
        let mut changed = 0;
        for y in 0..30 {
            for x in 0..120 {
                let pixel = pixmap.pixel(x, y).unwrap();
                if pixel.red() != 255 || pixel.green() != 0 || pixel.blue() != 0 {
                    changed += 1;
                }
            }
        }
        assert!(changed > 0, "expected rendered glyph pixels");
    }

    #[test]
    fn linear_gradient_is_rasterized() {
        let gradient = crate::css::gradient::parse("linear-gradient(to right, #ff0000, #0000ff)")
            .expect("gradient parses");
        let mut dom = Dom::new();
        let root = dom.create_node("window");
        dom.set_root(root);
        dom.node_mut(root).unwrap().style = ComputedStyle {
            background_images: vec![gradient],
            ..Default::default()
        };
        let mut text = TextEngine::new();
        crate::layout::compute(&mut dom, (100.0, 20.0), &mut text).unwrap();
        let pixmap = render(&dom, 100, 20, &mut text).unwrap();
        let left = pixmap.pixel(1, 10).unwrap();
        let right = pixmap.pixel(98, 10).unwrap();
        assert!(left.red() > 240 && left.blue() < 20, "left should be red");
        assert!(
            right.blue() > 240 && right.red() < 20,
            "right should be blue"
        );
        let middle = pixmap.pixel(50, 10).unwrap();
        assert!(middle.red() > 100 && middle.blue() > 100, "middle blends");
    }

    #[test]
    fn image_node_uses_intrinsic_size_and_symbolic_tint() {
        let mut dom = Dom::new();
        let root = dom.create_node("window");
        dom.set_root(root);
        dom.node_mut(root).unwrap().style = ComputedStyle {
            background_color: crate::css::color::Rgba::from_rgba8(0, 0, 0, 255),
            ..Default::default()
        };
        let image = dom.create_node("image");
        dom.set_image(
            image,
            crate::image::ImageSource::data(
                "box.svg",
                br##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16"><rect width="16" height="16" fill="#ff0000"/></svg>"##.to_vec(),
            ),
        );
        dom.set_image_size(image, 10.0, 10.0);
        dom.set_image_recolor(image, true);
        dom.node_mut(image).unwrap().style = ComputedStyle {
            color: crate::css::color::Rgba::from_rgba8(0, 255, 0, 255),
            ..Default::default()
        };
        dom.set_axis(root, Axis::Horizontal);
        dom.append_child(root, image);

        let mut text = TextEngine::new();
        crate::layout::compute(&mut dom, (40.0, 20.0), &mut text).unwrap();
        let rect = dom.node(image).unwrap().layout.unwrap();
        assert_eq!(rect.width, 10.0);
        assert_eq!(rect.height, 20.0);
        // Square source is letterboxed inside the stretched flex item.
        let mut images = crate::image::ImageCache::new();
        let pixmap = render_with_images(&dom, 40, 20, &mut text, &mut images).unwrap();
        let pixel = pixmap.pixel(5, 10).unwrap();
        assert_eq!((pixel.red(), pixel.green(), pixel.blue()), (0, 255, 0));
        assert_eq!(images.len(), 1);
        // A second frame reuses the cached raster.
        let _ = render_with_images(&dom, 40, 20, &mut text, &mut images).unwrap();
        assert_eq!(images.len(), 1);
    }

    #[test]
    fn rounded_corners_are_clipped() {
        let mut dom = Dom::new();
        let root = dom.create_node("window");
        dom.set_root(root);
        dom.node_mut(root).unwrap().style = ComputedStyle {
            background_color: crate::css::color::Rgba::WHITE,
            border_radius: Corners::all(8.0),
            border_radius_y: Corners::all(8.0),
            ..Default::default()
        };
        let mut text = TextEngine::new();
        crate::layout::compute(&mut dom, (40.0, 40.0), &mut text).unwrap();
        let pixmap = render(&dom, 40, 40, &mut text).unwrap();
        assert_eq!(pixmap.pixel(0, 0).unwrap().alpha(), 0);
        assert_eq!(pixmap.pixel(20, 20).unwrap().alpha(), 255);
    }
}
