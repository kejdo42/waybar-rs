//! Computed style and declaration parsing.
//!
//! Only properties Waybar themes actually use are modeled; unknown
//! properties (including most `-gtk-*`) are ignored with a debug log so a
//! GTK stylesheet never fails to parse as a whole.

use std::sync::Arc;

use super::animation::{AnimationSpec, Transition, parse_animations, parse_transitions};
use super::color::{Rgba, parse_color};
use super::gradient::{BoxClip, Gradient, parse as parse_gradient, split_top_level};
use crate::dom::LayoutRect;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Declaration {
    pub name: String,
    pub value: String,
    pub important: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Edges {
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
    pub left: f32,
}

impl Edges {
    pub fn all(value: f32) -> Self {
        Self {
            top: value,
            right: value,
            bottom: value,
            left: value,
        }
    }

    /// CSS 1–4 value shorthand.
    pub fn from_values(values: &[f32]) -> Self {
        match values {
            [] => Self::default(),
            [a] => Self::all(*a),
            [v, h] => Self {
                top: *v,
                right: *h,
                bottom: *v,
                left: *h,
            },
            [t, h, b] => Self {
                top: *t,
                right: *h,
                bottom: *b,
                left: *h,
            },
            [t, r, b, l, ..] => Self {
                top: *t,
                right: *r,
                bottom: *b,
                left: *l,
            },
        }
    }

    pub fn horizontal(&self) -> f32 {
        self.left + self.right
    }

    pub fn vertical(&self) -> f32 {
        self.top + self.bottom
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Corners {
    pub top_left: f32,
    pub top_right: f32,
    pub bottom_right: f32,
    pub bottom_left: f32,
}

impl Corners {
    pub fn all(value: f32) -> Self {
        Self {
            top_left: value,
            top_right: value,
            bottom_right: value,
            bottom_left: value,
        }
    }

    pub fn from_values(values: &[f32]) -> Self {
        match values {
            [] => Self::default(),
            [a] => Self::all(*a),
            [tl_br, tr_bl] => Self {
                top_left: *tl_br,
                top_right: *tr_bl,
                bottom_right: *tl_br,
                bottom_left: *tr_bl,
            },
            [tl, tr_bl, br] => Self {
                top_left: *tl,
                top_right: *tr_bl,
                bottom_right: *br,
                bottom_left: *tr_bl,
            },
            [tl, tr, br, bl, ..] => Self {
                top_left: *tl,
                top_right: *tr,
                bottom_right: *br,
                bottom_left: *bl,
            },
        }
    }

    pub fn is_zero(&self) -> bool {
        *self == Self::default()
    }
}

/// Resolved elliptical corner radii: horizontal (`x`) and vertical (`y`)
/// radii for each corner. Circular corners have `x == y`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Radii {
    pub x: Corners,
    pub y: Corners,
}

impl Radii {
    pub fn all(rx: f32, ry: f32) -> Self {
        Self {
            x: Corners::all(rx),
            y: Corners::all(ry),
        }
    }

    pub fn is_zero(&self) -> bool {
        self.x.is_zero() && self.y.is_zero()
    }

    pub fn scaled(self, factor: f32) -> Self {
        let scale = |corners: Corners| Corners {
            top_left: corners.top_left * factor,
            top_right: corners.top_right * factor,
            bottom_right: corners.bottom_right * factor,
            bottom_left: corners.bottom_left * factor,
        };
        Self {
            x: scale(self.x),
            y: scale(self.y),
        }
    }
}

impl From<Corners> for Radii {
    fn from(corners: Corners) -> Self {
        Self {
            x: corners,
            y: corners,
        }
    }
}

/// CSS `border-style` keywords. `None` hides the side (and yields a zero
/// used border width, matching GTK's computed style).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BorderStyle {
    #[default]
    Solid,
    None,
    Dashed,
    Dotted,
    Double,
    Groove,
    Ridge,
    Inset,
    Outset,
}

impl BorderStyle {
    pub fn parse(value: &str) -> Option<Self> {
        Some(match value.trim().to_ascii_lowercase().as_str() {
            "solid" => Self::Solid,
            "none" | "hidden" => Self::None,
            "dashed" => Self::Dashed,
            "dotted" => Self::Dotted,
            "double" => Self::Double,
            "groove" => Self::Groove,
            "ridge" => Self::Ridge,
            "inset" => Self::Inset,
            "outset" => Self::Outset,
            _ => return None,
        })
    }

    pub fn is_visible(self) -> bool {
        !matches!(self, Self::None)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum IconEffect {
    #[default]
    None,
    Dim,
    Highlight,
}

/// One `text-shadow` layer. Pixel lengths are in surface pixels.
#[derive(Clone, Debug, PartialEq)]
pub struct TextShadow {
    pub offset_x: f32,
    pub offset_y: f32,
    pub blur: f32,
    pub color: Rgba,
}

/// One `box-shadow` layer. Pixel lengths are in surface pixels.
#[derive(Clone, Debug, PartialEq)]
pub struct BoxShadow {
    pub offset_x: f32,
    pub offset_y: f32,
    pub blur: f32,
    pub spread: f32,
    pub color: Rgba,
    pub inset: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Display {
    #[default]
    Block,
    Flex,
    Inline,
    None,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FontStyle {
    #[default]
    Normal,
    Italic,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Align {
    #[default]
    Start,
    Center,
    End,
    Stretch,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Justify {
    #[default]
    Start,
    Center,
    End,
    SpaceBetween,
    SpaceAround,
    SpaceEvenly,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TextAlign {
    #[default]
    Start,
    Center,
    End,
}

/// CSS `background-size` value. Auto/percent dimensions resolve against the
/// background positioning area at paint time.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum BackgroundDimension {
    #[default]
    Auto,
    Px(f32),
    Percent(f32),
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct BackgroundSize {
    pub width: BackgroundDimension,
    pub height: BackgroundDimension,
    pub cover: bool,
    pub contain: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum BackgroundPositionValue {
    Percent(f32),
    Px(f32),
}

impl Default for BackgroundPositionValue {
    fn default() -> Self {
        Self::Percent(0.0)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct BackgroundPosition {
    pub x: BackgroundPositionValue,
    pub y: BackgroundPositionValue,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BackgroundRepeat {
    pub x: bool,
    pub y: bool,
}

impl Default for BackgroundRepeat {
    fn default() -> Self {
        // CSS initial value is `repeat` in both axes.
        Self { x: true, y: true }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ComputedStyle {
    pub display: Display,
    pub opacity: f32,
    pub color: Rgba,
    pub background_color: Rgba,
    /// Whether `background_color` came from `currentColor` and must track
    /// the final computed `color`.
    pub background_color_current: bool,
    /// `background-image: linear-gradient(…)`, topmost layer first.
    pub background_images: Vec<Gradient>,
    /// `background-image: url(...)` layers (already resolved by preprocessing).
    pub background_urls: Vec<String>,
    pub background_size: BackgroundSize,
    pub background_position: BackgroundPosition,
    pub background_repeat: BackgroundRepeat,
    /// CSS `background-clip` longhand (default border-box when `None`).
    pub background_clip: Option<BoxClip>,

    pub transitions: Vec<Transition>,
    pub animations: Vec<AnimationSpec>,

    pub font_family: Arc<[String]>,
    pub font_size: f32,
    /// Root element's computed font size, used to resolve `rem` units.
    pub root_font_size: f32,
    pub font_weight: u16,
    pub font_style: FontStyle,

    pub padding: Edges,
    pub margin: Edges,
    pub border_width: Edges,
    /// Last explicitly parsed border color (kept for callers/tests); the
    /// renderer uses the per-side `border_colors`/`border_current` pair.
    pub border_color: Rgba,
    /// Per-side colors in CSS order: top, right, bottom, left.
    pub border_colors: [Rgba; 4],
    /// Whether a side's color is `currentColor` (resolved against `color`
    /// at paint time, including implicit shorthand colors).
    pub border_current: [bool; 4],
    pub border_styles: [BorderStyle; 4],
    /// Horizontal corner radii in pixels.
    pub border_radius: Corners,
    /// Vertical corner radii in pixels (`border-radius: a / b`); equal to
    /// `border_radius` unless the slash syntax or two-value corner syntax
    /// specified a different vertical radius.
    pub border_radius_y: Corners,
    /// Horizontal percentage radii (e.g. `border-radius: 50%`), resolved
    /// against the box width at paint time. Zero means the pixel value is used.
    pub border_radius_pct: Corners,
    /// Vertical percentage radii, resolved against the box height.
    pub border_radius_pct_y: Corners,
    pub box_shadows: Vec<BoxShadow>,
    pub text_shadows: Vec<TextShadow>,
    pub letter_spacing: Option<f32>,
    pub icon_effect: IconEffect,

    pub max_width: Option<f32>,
    pub max_height: Option<f32>,

    pub width: Option<f32>,
    pub height: Option<f32>,
    pub min_width: Option<f32>,
    pub min_height: Option<f32>,

    pub flex_grow: f32,
    pub align_items: Align,
    pub justify_content: Justify,
    pub text_align: TextAlign,
}

impl Default for ComputedStyle {
    fn default() -> Self {
        Self {
            display: Display::Block,
            opacity: 1.0,
            // GTK's dark theme default foreground; themes override this with
            // an explicit `color`, while unstyled labels/symbolic icons (e.g.
            // tray attention icons) stay legible on a dark panel.
            color: Rgba::WHITE,
            background_color: Rgba::TRANSPARENT,
            background_color_current: false,
            background_images: Vec::new(),
            background_urls: Vec::new(),
            background_size: BackgroundSize::default(),
            background_position: BackgroundPosition::default(),
            background_repeat: BackgroundRepeat::default(),
            background_clip: None,
            transitions: Vec::new(),
            animations: Vec::new(),
            font_family: vec!["sans".to_string()].into(),
            font_size: 12.0,
            root_font_size: 12.0,
            font_weight: 400,
            font_style: FontStyle::Normal,
            padding: Edges::default(),
            margin: Edges::default(),
            border_width: Edges::default(),
            border_color: Rgba::TRANSPARENT,
            border_colors: [Rgba::TRANSPARENT; 4],
            border_current: [true; 4],
            border_styles: [BorderStyle::Solid; 4],
            border_radius: Corners::default(),
            border_radius_y: Corners::default(),
            border_radius_pct: Corners::default(),
            border_radius_pct_y: Corners::default(),
            box_shadows: Vec::new(),
            text_shadows: Vec::new(),
            letter_spacing: None,
            icon_effect: IconEffect::None,
            max_width: None,
            max_height: None,
            width: None,
            height: None,
            min_width: None,
            min_height: None,
            flex_grow: 0.0,
            align_items: Align::Stretch,
            justify_content: Justify::Start,
            text_align: TextAlign::Start,
        }
    }
}

impl ComputedStyle {
    /// Resolves deferred `currentColor` properties once the cascade has
    /// produced the final `color`.
    pub fn resolve_current_color(&mut self) {
        if self.background_color_current {
            self.background_color = self.color;
        }
    }

    /// Properties GTK inherits from parent to child.
    pub fn inherit_from(&mut self, parent: &Self) {
        self.color = parent.color;
        self.font_family = Arc::clone(&parent.font_family);
        self.font_size = parent.font_size;
        self.root_font_size = parent.root_font_size;
        self.font_weight = parent.font_weight;
        self.font_style = parent.font_style;
        self.text_align = parent.text_align;
        self.text_shadows = parent.text_shadows.clone();
        self.letter_spacing = parent.letter_spacing;
    }

    /// Effective border widths: a side whose `border-style` is `none` has a
    /// used width of zero and reserves no layout space.
    pub fn border_widths(&self) -> Edges {
        let side = |index: usize, width: f32| {
            if self.border_styles[index].is_visible() {
                width
            } else {
                0.0
            }
        };
        Edges {
            top: side(0, self.border_width.top),
            right: side(1, self.border_width.right),
            bottom: side(2, self.border_width.bottom),
            left: side(3, self.border_width.left),
        }
    }

    /// Resolved color for one side (top=0, right=1, bottom=2, left=3).
    pub fn border_side_color(&self, side: usize) -> Rgba {
        if self.border_current[side] {
            self.color
        } else {
            self.border_colors[side]
        }
    }

    /// Resolves horizontal/vertical pixel and percentage corner radii
    /// against `rect`'s border box and applies CSS corner-overlap clamping.
    pub fn resolved_radii(&self, rect: LayoutRect) -> Radii {
        let width = rect.width.max(0.0);
        let height = rect.height.max(0.0);
        let resolve = |px: f32, pct: f32, base: f32| {
            if pct > 0.0 {
                pct / 100.0 * base
            } else {
                px.max(0.0)
            }
        };
        let side = |px: Corners, pct: Corners, base: f32| Corners {
            top_left: resolve(px.top_left, pct.top_left, base),
            top_right: resolve(px.top_right, pct.top_right, base),
            bottom_right: resolve(px.bottom_right, pct.bottom_right, base),
            bottom_left: resolve(px.bottom_left, pct.bottom_left, base),
        };
        let mut radii = Radii {
            x: side(self.border_radius, self.border_radius_pct, width),
            y: side(self.border_radius_y, self.border_radius_pct_y, height),
        };
        // CSS Backgrounds 3: if the sum of radii on any side exceeds the side
        // length, scale all radii uniformly by the smallest ratio.
        let mut factor = 1.0f32;
        let mut tighten = |sum: f32, side: f32| {
            if sum > side && sum > 0.0 {
                factor = factor.min(side / sum);
            }
        };
        tighten(radii.x.top_left + radii.x.top_right, width);
        tighten(radii.x.bottom_left + radii.x.bottom_right, width);
        tighten(radii.y.top_left + radii.y.bottom_left, height);
        tighten(radii.y.top_right + radii.y.bottom_right, height);
        if factor < 1.0 {
            radii = radii.scaled(factor);
        }
        radii
    }

    /// Circular horizontal corner radii helper (tests and callers that do not
    /// need elliptical corners).
    pub fn resolved_corners(&self, rect: LayoutRect) -> Corners {
        self.resolved_radii(rect).x
    }
}

/// Parses a CSS length. Waybar themes use px and pt, occasionally em/rem/%.
pub fn parse_length(value: &str, font_size: f32, percent_base: f32) -> Option<f32> {
    parse_length_with_root(value, font_size, font_size, percent_base)
}

fn parse_length_with_root(
    value: &str,
    font_size: f32,
    root_font_size: f32,
    percent_base: f32,
) -> Option<f32> {
    let value = value.trim();
    if value == "0" {
        return Some(0.0);
    }
    if let Some(calc) = value
        .strip_prefix("calc(")
        .and_then(|v| v.strip_suffix(')'))
    {
        return eval_calc(calc, font_size, root_font_size, percent_base);
    }
    let split = value
        .find(|c: char| !(c.is_ascii_digit() || c == '.' || c == '-' || c == '+'))
        .unwrap_or(value.len());
    let number: f32 = value[..split].parse().ok()?;
    let unit = value[split..].trim();
    match unit {
        "" | "px" => Some(number),
        "pt" => Some(number * 4.0 / 3.0),
        "pc" => Some(number * 16.0),
        "in" => Some(number * 96.0),
        "cm" => Some(number * 96.0 / 2.54),
        "mm" => Some(number * 96.0 / 25.4),
        "q" => Some(number * 96.0 / 101.6),
        "em" => Some(number * font_size),
        "rem" => Some(number * root_font_size),
        "ch" | "ex" => Some(number * font_size * 0.5),
        "%" => Some(number / 100.0 * percent_base),
        _ => None,
    }
}

fn eval_calc(expr: &str, font_size: f32, root_font_size: f32, percent_base: f32) -> Option<f32> {
    // Left-to-right `a + b - c` over lengths; enough for `calc(100% - 10px)`.
    let mut total = 0.0;
    let mut rest = expr.trim();
    let mut sign = 1.0;
    while !rest.is_empty() {
        let split = rest
            .find(['+', '-'])
            .filter(|index| *index > 0)
            .unwrap_or(rest.len());
        let term = rest[..split].trim();
        total += sign * parse_length_with_root(term, font_size, root_font_size, percent_base)?;
        if split == rest.len() {
            break;
        }
        sign = if rest.as_bytes()[split] == b'+' {
            1.0
        } else {
            -1.0
        };
        rest = rest[split + 1..].trim();
    }
    Some(total)
}

fn split_values(value: &str) -> Vec<&str> {
    value.split_whitespace().collect()
}

/// Splits a CSS value on top-level whitespace, keeping function arguments
/// (`rgba(1, 2, 3, 0.5)`, `calc(...)`) together.
fn split_css_tokens(value: &str) -> Vec<&str> {
    let mut tokens = Vec::new();
    let bytes = value.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        while index < bytes.len() && bytes[index].is_ascii_whitespace() {
            index += 1;
        }
        if index >= bytes.len() {
            break;
        }
        let start = index;
        let mut depth = 0i32;
        while index < bytes.len() {
            match bytes[index] {
                b'(' => depth += 1,
                b')' => depth = (depth - 1).max(0),
                b if b.is_ascii_whitespace() && depth == 0 => break,
                _ => {}
            }
            index += 1;
        }
        tokens.push(&value[start..index]);
    }
    tokens
}

fn parse_box_shadow(value: &str, font_size: f32, root_font_size: f32) -> Option<BoxShadow> {
    let mut inset = false;
    let mut lengths = Vec::new();
    let mut color = None;
    for token in split_css_tokens(value) {
        if token.eq_ignore_ascii_case("inset") {
            inset = true;
        } else if let Some(length) = parse_length_with_root(token, font_size, root_font_size, 0.0) {
            lengths.push(length);
        } else if let Some(parsed) = parse_color(token) {
            color = Some(parsed);
        }
    }
    if lengths.is_empty() && color.is_none() {
        return None;
    }
    Some(BoxShadow {
        offset_x: lengths.first().copied().unwrap_or(0.0),
        offset_y: lengths.get(1).copied().unwrap_or(0.0),
        blur: lengths.get(2).copied().unwrap_or(0.0).max(0.0),
        spread: lengths.get(3).copied().unwrap_or(0.0),
        color: color.unwrap_or(Rgba::BLACK),
        inset,
    })
}

fn expand_edges<T: Copy>(values: &[T], fallback: T) -> [T; 4] {
    match values {
        [] => [fallback; 4],
        [a] => [*a; 4],
        [a, b] => [*a, *b, *a, *b],
        [a, b, c] => [*a, *b, *c, *b],
        [a, b, c, d, ..] => [*a, *b, *c, *d],
    }
}

fn parse_color_ext(value: &str, current: Rgba) -> Option<Rgba> {
    let trimmed = value.trim();
    if trimmed.eq_ignore_ascii_case("currentcolor") {
        Some(current)
    } else {
        parse_color(trimmed)
    }
}

fn parse_text_shadow(
    value: &str,
    font_size: f32,
    root_font_size: f32,
    current: Rgba,
) -> Option<TextShadow> {
    let mut lengths = Vec::new();
    let mut color = None;
    for token in split_css_tokens(value) {
        if let Some(length) = parse_length_with_root(token, font_size, root_font_size, 0.0) {
            lengths.push(length);
        } else if token.eq_ignore_ascii_case("currentcolor") {
            color = Some(current);
        } else if let Some(parsed) = parse_color(token) {
            color = Some(parsed);
        }
    }
    if lengths.len() < 2 {
        return None;
    }
    Some(TextShadow {
        offset_x: lengths[0],
        offset_y: lengths[1],
        blur: lengths.get(2).copied().unwrap_or(0.0).max(0.0),
        color: color.unwrap_or(current),
    })
}

/// Extracts the URL target from `url("...")`, `url('...')` or bare `url(...)`.
pub fn parse_background_url(value: &str) -> Option<String> {
    let trimmed = value.trim();
    let lower = trimmed.to_ascii_lowercase();
    let start = lower.find("url(")?;
    let rest = trimmed[start + 4..].trim_start();
    let url = if let Some(quote) = rest.chars().next().filter(|ch| *ch == '"' || *ch == '\'') {
        let body = &rest[1..];
        let end = body.find(quote)?;
        &body[..end]
    } else {
        // Unquoted URLs may contain nested parentheses in legacy CSS; use the
        // matching close parenthesis. Data URIs are normally quoted, so quoted
        // payloads with ')' or ',' remain intact.
        let mut depth = 1i32;
        let mut end = None;
        for (index, ch) in rest.char_indices() {
            match ch {
                '(' => depth += 1,
                ')' => {
                    depth -= 1;
                    if depth == 0 {
                        end = Some(index);
                        break;
                    }
                }
                _ => {}
            }
        }
        &rest[..end?]
    };
    let url = url.trim();
    if url.is_empty() {
        None
    } else {
        Some(url.to_string())
    }
}

fn parse_background_dimension(value: &str) -> BackgroundDimension {
    let value = value.trim();
    if value.eq_ignore_ascii_case("auto") {
        BackgroundDimension::Auto
    } else if let Some(percent) = value.strip_suffix('%') {
        percent
            .trim()
            .parse::<f32>()
            .map(|v| BackgroundDimension::Percent(v / 100.0))
            .unwrap_or_default()
    } else if let Some(px) = value.strip_suffix("px") {
        px.trim()
            .parse::<f32>()
            .map(BackgroundDimension::Px)
            .unwrap_or_default()
    } else if let Ok(px) = value.parse::<f32>() {
        BackgroundDimension::Px(px)
    } else {
        BackgroundDimension::Auto
    }
}

fn parse_background_size(value: &str) -> Option<BackgroundSize> {
    let lower = value.trim().to_ascii_lowercase();
    if lower == "cover" {
        return Some(BackgroundSize {
            cover: true,
            ..BackgroundSize::default()
        });
    }
    if lower == "contain" {
        return Some(BackgroundSize {
            contain: true,
            ..BackgroundSize::default()
        });
    }
    let parts: Vec<&str> = value.split_whitespace().collect();
    if parts.is_empty() || parts.len() > 2 {
        return None;
    }
    let width = parse_background_dimension(parts[0]);
    let height = parts.get(1).map_or(BackgroundDimension::Auto, |part| {
        parse_background_dimension(part)
    });
    Some(BackgroundSize {
        width,
        height,
        ..BackgroundSize::default()
    })
}

fn background_keyword_percent(token: &str) -> Option<f32> {
    match token.to_ascii_lowercase().as_str() {
        "left" | "top" => Some(0.0),
        "center" => Some(0.5),
        "right" | "bottom" => Some(1.0),
        _ => None,
    }
}

fn parse_background_position_value(token: &str) -> Option<(BackgroundPositionValue, bool)> {
    let lower = token.trim().to_ascii_lowercase();
    if let Some(percent) = background_keyword_percent(&lower) {
        let is_vertical = matches!(lower.as_str(), "top" | "bottom");
        return Some((BackgroundPositionValue::Percent(percent), is_vertical));
    }
    if let Some(percent) = lower.strip_suffix('%') {
        return percent
            .trim()
            .parse::<f32>()
            .ok()
            .map(|v| (BackgroundPositionValue::Percent(v / 100.0), false));
    }
    if let Some(px) = lower.strip_suffix("px") {
        return px
            .trim()
            .parse::<f32>()
            .ok()
            .map(|v| (BackgroundPositionValue::Px(v), false));
    }
    None
}

fn parse_background_position(value: &str) -> Option<BackgroundPosition> {
    let tokens: Vec<&str> = value.split_whitespace().collect();
    if tokens.is_empty() {
        return None;
    }
    let first = parse_background_position_value(tokens[0])?;
    if tokens.len() == 1 {
        if first.1 {
            return Some(BackgroundPosition {
                x: BackgroundPositionValue::Percent(0.5),
                y: first.0,
            });
        }
        return Some(BackgroundPosition {
            x: first.0,
            y: BackgroundPositionValue::Percent(0.5),
        });
    }
    let second = parse_background_position_value(tokens[1])?;
    if first.1 && !second.1 {
        Some(BackgroundPosition {
            x: second.0,
            y: first.0,
        })
    } else {
        Some(BackgroundPosition {
            x: first.0,
            y: second.0,
        })
    }
}

fn parse_background_repeat(value: &str) -> Option<BackgroundRepeat> {
    let lower = value.trim().to_ascii_lowercase();
    Some(match lower.as_str() {
        "repeat" => BackgroundRepeat { x: true, y: true },
        "no-repeat" => BackgroundRepeat { x: false, y: false },
        "repeat-x" => BackgroundRepeat { x: true, y: false },
        "repeat-y" => BackgroundRepeat { x: false, y: true },
        _ => return None,
    })
}

/// Parses position/size/repeat pieces inside a `background: url(...) left
/// center / 12px 12px no-repeat` shorthand layer.
fn parse_background_layer_extras(style: &mut ComputedStyle, layer: &str) {
    let mut rest = layer.to_string();
    // Remove a leading image function (`url(...)`, `linear-gradient(...)`,
    // `radial-gradient(...)`) so tokens inside it (e.g. `at center`) are not
    // mistaken for background-position keywords.
    if let Some(open) = rest.find('(') {
        let lower = rest.to_ascii_lowercase();
        let name = lower[..open].trim();
        if name.ends_with("url") || name.ends_with("gradient") {
            let mut depth = 0i32;
            let mut close = None;
            for (index, ch) in rest[open..].char_indices() {
                match ch {
                    '(' => depth += 1,
                    ')' => {
                        depth -= 1;
                        if depth == 0 {
                            close = Some(open + index);
                            break;
                        }
                    }
                    _ => {}
                }
            }
            if let Some(close) = close {
                rest = format!("{} {}", &rest[..open], &rest[close + 1..]);
            }
        }
    }
    let spaced = rest.replace('/', " / ");
    let tokens: Vec<&str> = spaced.split_whitespace().collect();
    for token in &tokens {
        if let Some(repeat) = parse_background_repeat(token) {
            style.background_repeat = repeat;
        }
    }
    let slash = tokens.iter().position(|token| *token == "/");
    let is_dimension_token = |token: &str| {
        let lower = token.to_ascii_lowercase();
        lower == "auto"
            || lower == "cover"
            || lower == "contain"
            || lower.ends_with('%')
            || lower.ends_with("px")
            || lower.parse::<f32>().is_ok()
    };
    if let Some(slash) = slash {
        let size_tokens: Vec<&str> = tokens[slash + 1..]
            .iter()
            .copied()
            .take_while(|token| is_dimension_token(token))
            .take(2)
            .collect();
        if !size_tokens.is_empty()
            && let Some(size) = parse_background_size(&size_tokens.join(" "))
        {
            style.background_size = size;
        }
        let position_tokens: Vec<&str> = tokens[..slash]
            .iter()
            .copied()
            .filter(|token| parse_background_position_value(token).is_some())
            .collect();
        if !position_tokens.is_empty()
            && let Some(position) = parse_background_position(&position_tokens.join(" "))
        {
            style.background_position = position;
        }
    } else {
        let position_tokens: Vec<&str> = tokens
            .iter()
            .copied()
            .filter(|token| parse_background_position_value(token).is_some())
            .collect();
        if !position_tokens.is_empty()
            && let Some(position) = parse_background_position(&position_tokens.join(" "))
        {
            style.background_position = position;
        }
    }
}

fn parse_border_shorthand(style: &mut ComputedStyle, sides: [bool; 4], value: &str) {
    let trimmed = value.trim();
    if trimmed.eq_ignore_ascii_case("none") || trimmed.eq_ignore_ascii_case("hidden") {
        for (index, enabled) in sides.iter().enumerate() {
            if *enabled {
                style.border_styles[index] = BorderStyle::None;
                match index {
                    0 => style.border_width.top = 0.0,
                    1 => style.border_width.right = 0.0,
                    2 => style.border_width.bottom = 0.0,
                    _ => style.border_width.left = 0.0,
                }
            }
        }
        return;
    }
    let font_size = style.font_size;
    let root_font_size = style.root_font_size;
    let mut width = None;
    let mut border_style = None;
    // (explicit color, is currentColor)
    let mut color: Option<Option<Rgba>> = None;
    for token in split_css_tokens(value) {
        if let Some(parsed_style) = BorderStyle::parse(token) {
            border_style = Some(parsed_style);
        } else if let Some(length) = parse_length_with_root(token, font_size, root_font_size, 0.0) {
            width = Some(length);
        } else if token.eq_ignore_ascii_case("thin") {
            width = Some(1.0);
        } else if token.eq_ignore_ascii_case("medium") {
            width = Some(3.0);
        } else if token.eq_ignore_ascii_case("thick") {
            width = Some(5.0);
        } else if token.eq_ignore_ascii_case("currentcolor") {
            color = Some(None);
        } else if let Some(parsed) = parse_color(token) {
            color = Some(Some(parsed));
        }
    }
    for (index, enabled) in sides.iter().enumerate() {
        if !*enabled {
            continue;
        }
        if let Some(width) = width {
            match index {
                0 => style.border_width.top = width,
                1 => style.border_width.right = width,
                2 => style.border_width.bottom = width,
                _ => style.border_width.left = width,
            }
        }
        if let Some(border_style) = border_style {
            style.border_styles[index] = border_style;
        }
        match &color {
            Some(Some(parsed)) => {
                style.border_colors[index] = *parsed;
                style.border_current[index] = false;
                style.border_color = *parsed;
            }
            // Omitted or `currentColor` in a border shorthand resolves to the
            // element's text color (CSS initial border-color).
            _ => {
                style.border_colors[index] = Rgba::TRANSPARENT;
                style.border_current[index] = true;
            }
        }
    }
}

fn parse_radius_token(token: &str, font_size: f32, root_font_size: f32) -> Option<(f32, f32)> {
    let token = token.trim();
    if let Some(percent) = token.strip_suffix('%')
        && let Ok(percent) = percent.trim().parse::<f32>()
    {
        return Some((0.0, percent));
    }
    parse_length_with_root(token, font_size, root_font_size, 0.0).map(|length| (length, 0.0))
}

/// Parses the 1-4 value list on one side of `border-radius` slash syntax.
fn parse_radius_part(value: &str, font_size: f32, root_font_size: f32) -> (Corners, Corners) {
    let mut pixels = Vec::new();
    let mut percents = Vec::new();
    for token in split_values(value) {
        if let Some((px, pct)) = parse_radius_token(token, font_size, root_font_size) {
            pixels.push(px);
            percents.push(pct);
        }
    }
    (
        Corners::from_values(&pixels),
        Corners::from_values(&percents),
    )
}

fn lengths(values: &[&str], font_size: f32, root_font_size: f32, percent_base: f32) -> Vec<f32> {
    values
        .iter()
        .filter_map(|value| parse_length_with_root(value, font_size, root_font_size, percent_base))
        .collect()
}

fn parse_font_family(value: &str) -> Vec<String> {
    let mut families = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    for ch in value.chars() {
        match quote {
            Some(q) => {
                if ch == q {
                    quote = None;
                } else {
                    current.push(ch);
                }
            }
            None => match ch {
                '"' | '\'' => quote = Some(ch),
                ',' => {
                    let family = current.trim().to_string();
                    if !family.is_empty() {
                        families.push(family);
                    }
                    current.clear();
                }
                _ => current.push(ch),
            },
        }
    }
    let family = current.trim().to_string();
    if !family.is_empty() {
        families.push(family);
    }
    families
}

/// Splits a trailing CSS `!important` marker from a declaration value.
pub fn strip_important(value: &str) -> (&str, bool) {
    let trimmed = value.trim();
    if let Some(bang) = trimmed.rfind('!')
        && trimmed[bang + 1..].trim().eq_ignore_ascii_case("important")
    {
        return (trimmed[..bang].trim_end(), true);
    }
    (trimmed, false)
}

/// Handles CSS-wide keywords (`inherit`, `initial`, `unset`, `revert`) for
/// both inherited and non-inherited properties. Returns true when handled.
pub fn apply_css_wide(
    style: &mut ComputedStyle,
    name: &str,
    value: &str,
    parent: Option<&ComputedStyle>,
) -> bool {
    let keyword = value.trim().to_ascii_lowercase();
    if !matches!(keyword.as_str(), "inherit" | "initial" | "unset" | "revert") {
        return false;
    }
    let is_initial = keyword == "initial";
    let is_inherit = keyword == "inherit";
    let is_unset = keyword == "unset" || keyword == "revert";
    let parent_or_default = || parent.cloned().unwrap_or_default();

    // Inherited properties: `unset`/`revert` behave like `inherit`.
    let inherited = matches!(
        name,
        "color"
            | "font-family"
            | "font-size"
            | "font-weight"
            | "font-style"
            | "text-align"
            | "text-shadow"
            | "letter-spacing"
    );
    let take_parent = is_inherit || (is_unset && inherited);
    let take_initial = is_initial || (is_unset && !inherited);

    // `all` resets/copies every property at once.
    if name == "all" {
        if is_inherit {
            *style = parent_or_default();
        } else if is_initial {
            *style = ComputedStyle::default();
        } else {
            let parent = parent.cloned();
            *style = ComputedStyle::default();
            if let Some(parent) = parent {
                style.inherit_from(&parent);
            }
        }
        return true;
    }

    match name {
        "background" => {
            if take_parent {
                let p = parent_or_default();
                style.background_images = p.background_images;
                style.background_urls = p.background_urls;
                style.background_color = p.background_color;
                style.background_color_current = p.background_color_current;
                style.background_size = p.background_size;
                style.background_position = p.background_position;
                style.background_repeat = p.background_repeat;
                style.background_clip = p.background_clip;
            } else {
                style.background_images.clear();
                style.background_urls.clear();
                style.background_color = Rgba::TRANSPARENT;
                style.background_color_current = false;
                style.background_size = BackgroundSize::default();
                style.background_position = BackgroundPosition::default();
                style.background_repeat = BackgroundRepeat::default();
                style.background_clip = None;
            }
            true
        }
        "background-color" => {
            if take_parent {
                let p = parent_or_default();
                style.background_color = p.background_color;
                style.background_color_current = p.background_color_current;
            } else {
                style.background_color = Rgba::TRANSPARENT;
                style.background_color_current = false;
            }
            true
        }
        "background-image" => {
            if take_parent {
                let p = parent_or_default();
                style.background_images = p.background_images;
                style.background_urls = p.background_urls;
            } else if take_initial {
                style.background_images.clear();
                style.background_urls.clear();
            }
            true
        }
        "background-size" => {
            style.background_size = if take_parent {
                parent_or_default().background_size
            } else {
                BackgroundSize::default()
            };
            true
        }
        "background-position" => {
            style.background_position = if take_parent {
                parent_or_default().background_position
            } else {
                BackgroundPosition::default()
            };
            true
        }
        "background-repeat" => {
            style.background_repeat = if take_parent {
                parent_or_default().background_repeat
            } else {
                BackgroundRepeat::default()
            };
            true
        }
        "background-clip" => {
            style.background_clip = if take_parent {
                parent_or_default().background_clip
            } else {
                None
            };
            true
        }
        "box-shadow" => {
            style.box_shadows = if take_parent {
                parent.map_or_else(Vec::new, |p| p.box_shadows.clone())
            } else if take_initial {
                Vec::new()
            } else {
                style.box_shadows.clone()
            };
            true
        }
        "text-shadow" => {
            style.text_shadows = if take_parent {
                parent.map_or_else(Vec::new, |p| p.text_shadows.clone())
            } else if take_initial {
                ComputedStyle::default().text_shadows
            } else {
                style.text_shadows.clone()
            };
            true
        }
        "opacity" => {
            style.opacity = if take_parent {
                parent.map_or(1.0, |p| p.opacity)
            } else {
                1.0
            };
            true
        }
        "letter-spacing" => {
            style.letter_spacing = if take_parent {
                parent.and_then(|p| p.letter_spacing)
            } else if take_initial {
                None
            } else {
                style.letter_spacing
            };
            true
        }
        "padding" | "margin" => {
            let edges = if take_parent {
                let p = parent_or_default();
                if name == "padding" {
                    p.padding
                } else {
                    p.margin
                }
            } else {
                Edges::default()
            };
            if name == "padding" {
                style.padding = edges;
            } else {
                style.margin = edges;
            }
            true
        }
        "border-radius" => {
            if take_parent {
                let p = parent_or_default();
                style.border_radius = p.border_radius;
                style.border_radius_y = p.border_radius_y;
                style.border_radius_pct = p.border_radius_pct;
                style.border_radius_pct_y = p.border_radius_pct_y;
            } else {
                style.border_radius = Corners::default();
                style.border_radius_y = Corners::default();
                style.border_radius_pct = Corners::default();
                style.border_radius_pct_y = Corners::default();
            }
            true
        }
        "border" | "border-width" | "border-color" | "border-style" => {
            if take_parent {
                let p = parent_or_default();
                match name {
                    "border" => {
                        style.border_width = p.border_width;
                        style.border_colors = p.border_colors;
                        style.border_current = p.border_current;
                        style.border_styles = p.border_styles;
                        style.border_color = p.border_color;
                    }
                    "border-width" => style.border_width = p.border_width,
                    "border-color" => {
                        style.border_colors = p.border_colors;
                        style.border_current = p.border_current;
                        style.border_color = p.border_color;
                    }
                    _ => style.border_styles = p.border_styles,
                }
            } else {
                let default = ComputedStyle::default();
                match name {
                    "border" => {
                        style.border_width = default.border_width;
                        style.border_colors = default.border_colors;
                        style.border_current = default.border_current;
                        style.border_styles = default.border_styles;
                        style.border_color = default.border_color;
                    }
                    "border-width" => style.border_width = default.border_width,
                    "border-color" => {
                        style.border_colors = default.border_colors;
                        style.border_current = default.border_current;
                        style.border_color = default.border_color;
                    }
                    _ => style.border_styles = default.border_styles,
                }
            }
            true
        }
        "color" => {
            style.color = if take_parent {
                parent.map_or(Rgba::WHITE, |p| p.color)
            } else {
                ComputedStyle::default().color
            };
            true
        }
        "font-family" => {
            style.font_family = if take_parent {
                parent.map_or_else(
                    || ComputedStyle::default().font_family,
                    |p| Arc::clone(&p.font_family),
                )
            } else {
                ComputedStyle::default().font_family
            };
            true
        }
        "font-size" => {
            style.font_size = if take_parent {
                parent.map_or(ComputedStyle::default().font_size, |p| p.font_size)
            } else {
                ComputedStyle::default().font_size
            };
            true
        }
        "font-weight" => {
            style.font_weight = if take_parent {
                parent.map_or(ComputedStyle::default().font_weight, |p| p.font_weight)
            } else {
                ComputedStyle::default().font_weight
            };
            true
        }
        "font-style" => {
            style.font_style = if take_parent {
                parent.map_or(ComputedStyle::default().font_style, |p| p.font_style)
            } else {
                ComputedStyle::default().font_style
            };
            true
        }
        "text-align" => {
            style.text_align = if take_parent {
                parent.map_or(ComputedStyle::default().text_align, |p| p.text_align)
            } else {
                ComputedStyle::default().text_align
            };
            true
        }
        "display" => {
            style.display = if take_parent {
                parent.map_or(ComputedStyle::default().display, |p| p.display)
            } else {
                ComputedStyle::default().display
            };
            true
        }
        "width" => {
            style.width = if take_parent {
                parent.and_then(|p| p.width)
            } else if take_initial {
                None
            } else {
                style.width
            };
            true
        }
        "height" => {
            style.height = if take_parent {
                parent.and_then(|p| p.height)
            } else if take_initial {
                None
            } else {
                style.height
            };
            true
        }
        "min-width" => {
            style.min_width = if take_parent {
                parent.and_then(|p| p.min_width)
            } else if take_initial {
                None
            } else {
                style.min_width
            };
            true
        }
        "min-height" => {
            style.min_height = if take_parent {
                parent.and_then(|p| p.min_height)
            } else if take_initial {
                None
            } else {
                style.min_height
            };
            true
        }
        "max-width" => {
            style.max_width = if take_parent {
                parent.and_then(|p| p.max_width)
            } else if take_initial {
                None
            } else {
                style.max_width
            };
            true
        }
        "max-height" => {
            style.max_height = if take_parent {
                parent.and_then(|p| p.max_height)
            } else if take_initial {
                None
            } else {
                style.max_height
            };
            true
        }
        _ => false,
    }
}

/// Applies one declaration to `style`.
pub fn apply_declaration(style: &mut ComputedStyle, name: &str, value: &str) {
    let (value, _) = strip_important(value);
    let font_size = style.font_size;
    let root_font_size = style.root_font_size;
    match name {
        "all" => {
            if value.eq_ignore_ascii_case("unset") || value.eq_ignore_ascii_case("revert") {
                // Inherited properties keep the value inherited from the
                // parent; everything else resets to its initial value.
                let inherited = (
                    style.color,
                    Arc::clone(&style.font_family),
                    style.font_size,
                    style.font_weight,
                    style.font_style,
                    style.text_align,
                );
                *style = ComputedStyle::default();
                style.color = inherited.0;
                style.font_family = inherited.1;
                style.font_size = inherited.2;
                style.font_weight = inherited.3;
                style.font_style = inherited.4;
                style.text_align = inherited.5;
            } else if value.eq_ignore_ascii_case("initial") {
                *style = ComputedStyle::default();
            }
        }
        "display" => {
            style.display = match value {
                "flex" => Display::Flex,
                "inline" => Display::Inline,
                "none" => Display::None,
                _ => Display::Block,
            }
        }
        "opacity" => {
            let opacity = if let Some(percent) = value.strip_suffix('%') {
                percent.trim().parse::<f32>().ok().map(|p| p / 100.0)
            } else {
                value.parse::<f32>().ok()
            };
            if let Some(opacity) = opacity {
                style.opacity = opacity.clamp(0.0, 1.0);
            }
        }
        "color" => {
            if let Some(color) = parse_color(value) {
                style.color = color;
                if style.background_color_current {
                    style.background_color = color;
                }
            }
        }
        "background-color" => {
            let is_current = value.trim().eq_ignore_ascii_case("currentcolor");
            if let Some(color) = parse_color_ext(value, style.color) {
                style.background_color = color;
                style.background_color_current = is_current;
            }
        }
        "background" => {
            // CSS shorthand: parse first and only replace the existing layers
            // when at least one layer is understood, so an unsupported value
            // never wipes a valid background.
            if value.eq_ignore_ascii_case("none") {
                style.background_images.clear();
                style.background_urls.clear();
                style.background_color = Rgba::TRANSPARENT;
                style.background_color_current = false;
                style.background_size = BackgroundSize::default();
                style.background_position = BackgroundPosition::default();
                style.background_repeat = BackgroundRepeat::default();
                style.background_clip = None;
            } else {
                let old_size = style.background_size;
                let old_position = style.background_position;
                let old_repeat = style.background_repeat;
                let layers = split_top_level(value, ',');
                let mut images = Vec::new();
                let mut urls = Vec::new();
                let mut color = None;
                let mut color_current = false;
                let mut parsed = false;
                style.background_size = BackgroundSize::default();
                style.background_position = BackgroundPosition::default();
                style.background_repeat = BackgroundRepeat::default();
                for layer in &layers {
                    if let Some(gradient) = parse_gradient(layer) {
                        images.push(gradient);
                        parse_background_layer_extras(style, layer);
                        parsed = true;
                    } else if let Some(url) = parse_background_url(layer) {
                        urls.push(url);
                        parse_background_layer_extras(style, layer);
                        for token in split_css_tokens(layer) {
                            if token.eq_ignore_ascii_case("currentcolor") {
                                color = Some(style.color);
                                color_current = true;
                            } else if let Some(parsed_color) = parse_color(token) {
                                color = Some(parsed_color);
                                color_current = false;
                            }
                        }
                        parsed = true;
                    } else if layer.trim().eq_ignore_ascii_case("currentcolor") {
                        color = Some(style.color);
                        color_current = true;
                        parsed = true;
                    } else if let Some(parsed_color) = parse_color(layer.trim()) {
                        color = Some(parsed_color);
                        color_current = false;
                        parsed = true;
                    }
                }
                if parsed {
                    style.background_images = images;
                    style.background_urls = urls;
                    style.background_color = color.unwrap_or(Rgba::TRANSPARENT);
                    style.background_color_current = color_current;
                    style.background_clip = None;
                } else {
                    style.background_size = old_size;
                    style.background_position = old_position;
                    style.background_repeat = old_repeat;
                }
            }
        }
        "background-image" => {
            if value.eq_ignore_ascii_case("none") {
                style.background_images.clear();
                style.background_urls.clear();
            } else {
                let mut gradients = Vec::new();
                let mut urls = Vec::new();
                for layer in split_top_level(value, ',') {
                    if let Some(gradient) = parse_gradient(layer) {
                        gradients.push(gradient);
                    } else if let Some(url) = parse_background_url(layer) {
                        urls.push(url);
                    }
                }
                if !gradients.is_empty() || !urls.is_empty() {
                    style.background_images = gradients;
                    style.background_urls = urls;
                }
            }
        }
        "background-size" => {
            if let Some(size) = parse_background_size(value) {
                style.background_size = size;
            }
        }
        "background-position" => {
            if let Some(position) = parse_background_position(value) {
                style.background_position = position;
            }
        }
        "background-repeat" => {
            if let Some(repeat) = parse_background_repeat(value) {
                style.background_repeat = repeat;
            }
        }
        "background-clip" => {
            let token = value.split_whitespace().next().unwrap_or("");
            style.background_clip = match token.to_ascii_lowercase().as_str() {
                "padding-box" => Some(BoxClip::PaddingBox),
                "content-box" => Some(BoxClip::ContentBox),
                "border-box" => Some(BoxClip::BorderBox),
                _ => style.background_clip,
            };
        }
        "background-origin" | "background-attachment" | "outline" | "font-feature-settings" => {
            // Parsed/ignored without invalidating the rest of the declaration
            // block; these do not change Waybar module geometry.
        }
        "font-family" => {
            let families = parse_font_family(value);
            if !families.is_empty() {
                style.font_family = families.into();
            }
        }
        "font-size" => match value {
            "initial" => style.font_size = ComputedStyle::default().font_size,
            "inherit" | "unset" => {}
            "smaller" => style.font_size *= 0.8333,
            "larger" => style.font_size *= 1.2,
            _ => {
                if let Some(size) =
                    parse_length_with_root(value, font_size, root_font_size, font_size)
                {
                    style.font_size = size.max(0.0);
                }
            }
        },
        "font-weight" => {
            style.font_weight = match value {
                "normal" => 400,
                "bold" => 700,
                "lighter" => style.font_weight.saturating_sub(100).max(100),
                "bolder" => (style.font_weight + 100).min(900),
                other => other.parse::<u16>().unwrap_or(style.font_weight),
            };
        }
        "font-style" => {
            style.font_style = if value == "italic" || value == "oblique" {
                FontStyle::Italic
            } else {
                FontStyle::Normal
            };
        }
        "padding" => {
            style.padding = Edges::from_values(&lengths(
                &split_values(value),
                font_size,
                root_font_size,
                0.0,
            ));
        }
        "padding-top" | "padding-right" | "padding-bottom" | "padding-left" => {
            if let Some(length) = parse_length_with_root(value, font_size, root_font_size, 0.0) {
                match name {
                    "padding-top" => style.padding.top = length,
                    "padding-right" => style.padding.right = length,
                    "padding-bottom" => style.padding.bottom = length,
                    _ => style.padding.left = length,
                }
            }
        }
        "margin" => {
            style.margin = Edges::from_values(&lengths(
                &split_values(value),
                font_size,
                root_font_size,
                0.0,
            ));
        }
        "margin-top" | "margin-right" | "margin-bottom" | "margin-left" => {
            if let Some(length) = parse_length_with_root(value, font_size, root_font_size, 0.0) {
                match name {
                    "margin-top" => style.margin.top = length,
                    "margin-right" => style.margin.right = length,
                    "margin-bottom" => style.margin.bottom = length,
                    _ => style.margin.left = length,
                }
            }
        }
        "border" => parse_border_shorthand(style, [true; 4], value),
        "border-top" => parse_border_shorthand(style, [true, false, false, false], value),
        "border-right" => parse_border_shorthand(style, [false, true, false, false], value),
        "border-bottom" => parse_border_shorthand(style, [false, false, true, false], value),
        "border-left" => parse_border_shorthand(style, [false, false, false, true], value),
        "border-width" => {
            style.border_width = Edges::from_values(&lengths(
                &split_values(value),
                font_size,
                root_font_size,
                0.0,
            ));
        }
        "border-top-width" | "border-right-width" | "border-bottom-width" | "border-left-width" => {
            if let Some(length) = parse_length_with_root(value, font_size, root_font_size, 0.0) {
                match name {
                    "border-top-width" => style.border_width.top = length,
                    "border-right-width" => style.border_width.right = length,
                    "border-bottom-width" => style.border_width.bottom = length,
                    _ => style.border_width.left = length,
                }
            }
        }
        "border-style" => {
            let parsed: Vec<BorderStyle> = split_values(value)
                .into_iter()
                .filter_map(BorderStyle::parse)
                .collect();
            if !parsed.is_empty() {
                let sides = expand_edges(&parsed, BorderStyle::Solid);
                style.border_styles = sides;
            }
        }
        "border-top-style" | "border-right-style" | "border-bottom-style" | "border-left-style" => {
            if let Some(parsed) = BorderStyle::parse(value) {
                let index = match name {
                    "border-top-style" => 0,
                    "border-right-style" => 1,
                    "border-bottom-style" => 2,
                    _ => 3,
                };
                style.border_styles[index] = parsed;
            }
        }
        "border-color" => {
            let parsed: Vec<Option<(Rgba, bool)>> = split_css_tokens(value)
                .into_iter()
                .map(|token| {
                    let is_current = token.eq_ignore_ascii_case("currentcolor");
                    parse_color_ext(token, style.color).map(|color| (color, is_current))
                })
                .collect();
            if !parsed.is_empty() && parsed.iter().all(Option::is_some) {
                let entries: Vec<(Rgba, bool)> = parsed.into_iter().flatten().collect();
                let colors: Vec<Rgba> = entries.iter().map(|(color, _)| *color).collect();
                let flags: Vec<bool> = entries.iter().map(|(_, flag)| *flag).collect();
                let sides = expand_edges(&colors, Rgba::TRANSPARENT);
                style.border_colors = sides;
                style.border_current = expand_edges(&flags, false);
                style.border_color = sides[0];
            }
        }
        "border-top-color" | "border-right-color" | "border-bottom-color" | "border-left-color" => {
            if let Some(color) = parse_color_ext(value, style.color) {
                let index = match name {
                    "border-top-color" => 0,
                    "border-right-color" => 1,
                    "border-bottom-color" => 2,
                    _ => 3,
                };
                let is_current = value.trim().eq_ignore_ascii_case("currentcolor");
                style.border_colors[index] = color;
                style.border_current[index] = is_current;
                style.border_color = color;
            }
        }
        "border-radius" => {
            let (horizontal, vertical) = match value.split_once('/') {
                Some((horizontal, vertical)) => (horizontal, Some(vertical)),
                None => (value, None),
            };
            let (h_px, h_pct) = parse_radius_part(horizontal, font_size, root_font_size);
            let (v_px, v_pct) = match vertical {
                Some(vertical) => parse_radius_part(vertical, font_size, root_font_size),
                None => (h_px, h_pct),
            };
            style.border_radius = h_px;
            style.border_radius_pct = h_pct;
            style.border_radius_y = v_px;
            style.border_radius_pct_y = v_pct;
        }
        "border-top-left-radius"
        | "border-top-right-radius"
        | "border-bottom-right-radius"
        | "border-bottom-left-radius" => {
            // Corner syntax: `horizontal [vertical]` (space-separated).
            let tokens = split_values(value);
            let horizontal = tokens
                .first()
                .and_then(|token| parse_radius_token(token, font_size, root_font_size))
                .unwrap_or((0.0, 0.0));
            let vertical = tokens
                .get(1)
                .and_then(|token| parse_radius_token(token, font_size, root_font_size))
                .unwrap_or(horizontal);
            let set = |corners: &mut Corners, value: f32| match name {
                "border-top-left-radius" => corners.top_left = value,
                "border-top-right-radius" => corners.top_right = value,
                "border-bottom-right-radius" => corners.bottom_right = value,
                _ => corners.bottom_left = value,
            };
            set(&mut style.border_radius, horizontal.0);
            set(&mut style.border_radius_pct, horizontal.1);
            set(&mut style.border_radius_y, vertical.0);
            set(&mut style.border_radius_pct_y, vertical.1);
        }
        "text-shadow" => {
            if value.eq_ignore_ascii_case("none") {
                style.text_shadows.clear();
            } else {
                let shadows: Vec<TextShadow> = split_top_level(value, ',')
                    .into_iter()
                    .filter_map(|layer| {
                        parse_text_shadow(layer, font_size, root_font_size, style.color)
                    })
                    .collect();
                if !shadows.is_empty() {
                    style.text_shadows = shadows;
                }
            }
        }
        "letter-spacing" => {
            if value.eq_ignore_ascii_case("normal") {
                style.letter_spacing = None;
            } else if let Some(length) =
                parse_length_with_root(value, font_size, root_font_size, 0.0)
            {
                style.letter_spacing = Some(length);
            }
        }
        "box-shadow" => {
            if value.eq_ignore_ascii_case("none") {
                style.box_shadows.clear();
            } else {
                let shadows: Vec<BoxShadow> = split_top_level(value, ',')
                    .into_iter()
                    .filter_map(|layer| parse_box_shadow(layer, font_size, root_font_size))
                    .collect();
                style.box_shadows = shadows;
            }
        }
        "width" => style.width = parse_length_with_root(value, font_size, root_font_size, 0.0),
        "height" => style.height = parse_length_with_root(value, font_size, root_font_size, 0.0),
        "min-width" => {
            style.min_width = parse_length_with_root(value, font_size, root_font_size, 0.0)
        }
        "min-height" => {
            style.min_height = parse_length_with_root(value, font_size, root_font_size, 0.0)
        }
        "max-width" => {
            style.max_width = parse_length_with_root(value, font_size, root_font_size, 0.0)
        }
        "max-height" => {
            style.max_height = parse_length_with_root(value, font_size, root_font_size, 0.0)
        }
        "flex-grow" => {
            style.flex_grow = value.parse::<f32>().unwrap_or(style.flex_grow);
        }
        "align-items" => {
            style.align_items = match value {
                "center" => Align::Center,
                "flex-end" | "end" => Align::End,
                "stretch" => Align::Stretch,
                _ => Align::Start,
            };
        }
        "justify-content" => {
            style.justify_content = match value {
                "center" => Justify::Center,
                "flex-end" | "end" => Justify::End,
                "space-between" => Justify::SpaceBetween,
                "space-around" => Justify::SpaceAround,
                "space-evenly" => Justify::SpaceEvenly,
                _ => Justify::Start,
            };
        }
        "transition" => style.transitions = parse_transitions(value),
        "animation" => style.animations = parse_animations(value),
        "transition-property"
        | "transition-duration"
        | "transition-delay"
        | "transition-timing-function" => {
            super::animation::apply_transition_longhand(&mut style.transitions, name, value)
        }
        "animation-name"
        | "animation-duration"
        | "animation-delay"
        | "animation-iteration-count"
        | "animation-timing-function"
        | "animation-direction"
        | "animation-fill-mode"
        | "animation-play-state" => {
            super::animation::apply_animation_longhand(&mut style.animations, name, value)
        }
        "text-align" => {
            style.text_align = match value {
                "center" => TextAlign::Center,
                "right" | "end" => TextAlign::End,
                _ => TextAlign::Start,
            };
        }
        "-gtk-icon-effect" => {
            style.icon_effect = match value.trim().to_ascii_lowercase().as_str() {
                "dim" => IconEffect::Dim,
                "highlight" => IconEffect::Highlight,
                _ => IconEffect::None,
            };
        }
        other => {
            log::trace!("ignoring unsupported CSS property {other}");
        }
    }
}

/// Splits `name: value; name2: value2` declarations without a full parser.
/// CSS strings and parentheses are respected.
pub fn parse_declarations(input: &str) -> Vec<Declaration> {
    let mut declarations = Vec::new();
    let mut depth = 0i32;
    let mut quote: Option<char> = None;
    let mut current = String::new();
    for ch in input.chars() {
        match quote {
            Some(q) => {
                current.push(ch);
                if ch == q {
                    quote = None;
                }
            }
            None => match ch {
                '"' | '\'' => {
                    quote = Some(ch);
                    current.push(ch);
                }
                '(' => {
                    depth += 1;
                    current.push(ch);
                }
                ')' => {
                    depth -= 1;
                    current.push(ch);
                }
                ';' if depth == 0 => {
                    push_declaration(&mut declarations, &mut current);
                }
                _ => current.push(ch),
            },
        }
    }
    push_declaration(&mut declarations, &mut current);
    declarations
}

fn push_declaration(out: &mut Vec<Declaration>, current: &mut String) {
    let text = current.trim().to_string();
    current.clear();
    if text.is_empty() {
        return;
    }
    if let Some((name, value)) = text.split_once(':') {
        let (value, important) = strip_important(value);
        out.push(Declaration {
            name: name.trim().to_ascii_lowercase(),
            value: value.to_string(),
            important,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edge_shorthands() {
        assert_eq!(Edges::from_values(&[4.0]), Edges::all(4.0));
        assert_eq!(
            Edges::from_values(&[1.0, 2.0]),
            Edges {
                top: 1.0,
                right: 2.0,
                bottom: 1.0,
                left: 2.0
            }
        );
        assert_eq!(
            Edges::from_values(&[1.0, 2.0, 3.0, 4.0]),
            Edges {
                top: 1.0,
                right: 2.0,
                bottom: 3.0,
                left: 4.0
            }
        );
    }

    #[test]
    fn lengths_and_calc() {
        assert_eq!(parse_length("10px", 12.0, 100.0), Some(10.0));
        assert_eq!(parse_length("0", 12.0, 100.0), Some(0.0));
        assert_eq!(parse_length("2em", 10.0, 100.0), Some(20.0));
        assert_eq!(parse_length("50%", 10.0, 200.0), Some(100.0));
        assert_eq!(parse_length("calc(100% - 10px)", 10.0, 200.0), Some(190.0));
        assert!((parse_length("2.54cm", 12.0, 0.0).unwrap() - 96.0).abs() < 0.01);
        assert!((parse_length("25.4mm", 12.0, 0.0).unwrap() - 96.0).abs() < 0.01);
        assert_eq!(parse_length("1in", 12.0, 0.0), Some(96.0));
        assert_eq!(parse_length("1pc", 12.0, 0.0), Some(16.0));
    }

    #[test]
    fn declaration_parsing() {
        let decls = parse_declarations(
            "color: #fff; background: rgba(0, 0, 0, 0.5); font-family: \"A, B\", sans",
        );
        assert_eq!(decls.len(), 3);
        assert_eq!(decls[0].name, "color");
        assert_eq!(decls[0].value, "#fff");
        assert!(!decls[0].important);
        assert_eq!(decls[2].name, "font-family");
        assert_eq!(decls[2].value, "\"A, B\", sans");
    }

    #[test]
    fn style_inheritance() {
        let mut parent = ComputedStyle::default();
        parent.color = Rgba::WHITE;
        parent.font_size = 18.0;
        parent.background_color = Rgba::BLACK;
        let mut child = ComputedStyle::default();
        child.inherit_from(&parent);
        assert_eq!(child.color, Rgba::WHITE);
        assert_eq!(child.font_size, 18.0);
        assert_eq!(child.background_color, Rgba::TRANSPARENT);
    }

    #[test]
    fn border_side_and_box_shadow_shorthands() {
        let mut style = ComputedStyle::default();
        apply_declaration(
            &mut style,
            "border-bottom",
            "3px solid rgba(100, 114, 125, 0.5)",
        );
        assert_eq!(style.border_width.bottom, 3.0);
        assert_eq!(style.border_width.top, 0.0);
        assert_eq!(style.border_color.to_rgba8(), [100, 114, 125, 128]);

        apply_declaration(&mut style, "border", "none");
        assert_eq!(style.border_width.bottom, 0.0);

        apply_declaration(&mut style, "box-shadow", "inset 0 -3px #ffffff");
        assert_eq!(style.box_shadows.len(), 1);
        let shadow = &style.box_shadows[0];
        assert!(shadow.inset);
        assert_eq!(shadow.offset_x, 0.0);
        assert_eq!(shadow.offset_y, -3.0);
        assert_eq!(shadow.color.to_css(), "#ffffff");

        apply_declaration(&mut style, "box-shadow", "none");
        assert!(style.box_shadows.is_empty());
    }

    #[test]
    fn important_marker_is_parsed_and_stripped() {
        let decls = parse_declarations("color: #ff0000 !important; background: #000");
        assert_eq!(decls.len(), 2);
        assert!(decls[0].important);
        assert_eq!(decls[0].value, "#ff0000");
        assert!(!decls[1].important);
        let mut style = ComputedStyle::default();
        apply_declaration(&mut style, "color", "#00ff00 !important");
        assert_eq!(style.color.to_css(), "#00ff00");
    }

    #[test]
    fn per_side_border_colors_and_styles() {
        let mut style = ComputedStyle::default();
        apply_declaration(&mut style, "color", "#ffffff");
        apply_declaration(&mut style, "border-bottom", "3px solid transparent");
        assert_eq!(style.border_width.bottom, 3.0);
        assert_eq!(style.border_side_color(2).to_rgba8(), [0, 0, 0, 0]);
        apply_declaration(&mut style, "border-bottom-color", "#d65d0e");
        assert_eq!(
            style.border_side_color(2).to_rgba8(),
            [0xd6, 0x5d, 0x0e, 255]
        );
        // Top side keeps currentColor (the text color), not the bottom color.
        apply_declaration(&mut style, "border-top-style", "solid");
        apply_declaration(&mut style, "border-top-width", "2px");
        assert_eq!(style.border_side_color(0).to_rgba8(), [255, 255, 255, 255]);
        apply_declaration(&mut style, "border-style", "solid solid none");
        assert!(style.border_styles[0].is_visible());
        assert!(!style.border_styles[2].is_visible());
        assert_eq!(style.border_widths().bottom, 0.0);
        apply_declaration(&mut style, "border-left", "4px dashed currentColor");
        assert_eq!(style.border_styles[3], BorderStyle::Dashed);
        assert!(style.border_current[3]);
    }

    #[test]
    fn percentage_border_radius_and_text_shadow_parse() {
        let mut style = ComputedStyle::default();
        apply_declaration(&mut style, "border-radius", "50%");
        assert_eq!(style.border_radius_pct.top_left, 50.0);
        let rect = crate::dom::LayoutRect {
            x: 0.0,
            y: 0.0,
            width: 20.0,
            height: 12.0,
        };
        let radii = style.resolved_radii(rect);
        assert_eq!(radii.x.top_left, 10.0);
        assert_eq!(radii.y.top_left, 6.0);
        apply_declaration(&mut style, "border-radius", "10px / 20px");
        let radii = style.resolved_radii(rect);
        // Vertical 20+20 > 12 scales all radii by 12/40 = 0.3.
        assert_eq!(radii.x.top_left, 3.0);
        assert_eq!(radii.y.top_left, 6.0);
        apply_declaration(&mut style, "text-shadow", "0 1px 2px rgba(0,0,0,0.5)");
        assert_eq!(style.text_shadows.len(), 1);
        assert_eq!(style.text_shadows[0].offset_y, 1.0);
        assert_eq!(style.text_shadows[0].blur, 2.0);
        apply_declaration(&mut style, "-gtk-icon-effect", "dim");
        assert_eq!(style.icon_effect, IconEffect::Dim);
        apply_declaration(&mut style, "letter-spacing", "1px");
        assert_eq!(style.letter_spacing, Some(1.0));
        apply_declaration(&mut style, "background-clip", "padding-box");
        assert_eq!(style.background_clip, Some(BoxClip::PaddingBox));
    }

    #[test]
    fn apply_properties() {
        let mut style = ComputedStyle::default();
        apply_declaration(&mut style, "padding", "1px 2px");
        apply_declaration(&mut style, "border-radius", "4px");
        apply_declaration(&mut style, "font-weight", "bold");
        apply_declaration(&mut style, "display", "flex");
        assert_eq!(style.padding.top, 1.0);
        assert_eq!(style.padding.right, 2.0);
        assert_eq!(style.border_radius.top_left, 4.0);
        assert_eq!(style.font_weight, 700);
        assert_eq!(style.display, Display::Flex);
    }
}

#[cfg(test)]
mod gradient_shorthand_tests {
    use super::*;

    #[test]
    fn background_shorthand_keeps_gradient() {
        let mut style = ComputedStyle::default();
        apply_declaration(
            &mut style,
            "background",
            "linear-gradient(90deg, #1e1e2e 0%, #313244 45%, #1e1e2e 100%)",
        );
        assert_eq!(style.background_images.len(), 1);
    }
}

#[cfg(test)]
mod background_url_tests {
    use super::*;

    #[test]
    fn background_url_and_geometry_declarations_parse() {
        let mut style = ComputedStyle::default();
        apply_declaration(&mut style, "background-image", "url('../icons/cpu.svg')");
        apply_declaration(&mut style, "background-size", "12px 12px");
        apply_declaration(&mut style, "background-position", "left center");
        apply_declaration(&mut style, "background-repeat", "no-repeat");
        assert_eq!(style.background_urls, vec!["../icons/cpu.svg".to_string()]);
        assert_eq!(style.background_size.width, BackgroundDimension::Px(12.0));
        assert_eq!(style.background_size.height, BackgroundDimension::Px(12.0));
        assert_eq!(
            style.background_position.x,
            BackgroundPositionValue::Percent(0.0)
        );
        assert_eq!(
            style.background_position.y,
            BackgroundPositionValue::Percent(0.5)
        );
        assert!(!style.background_repeat.x && !style.background_repeat.y);
    }

    #[test]
    fn background_shorthand_url_parses_size_and_repeat() {
        let mut style = ComputedStyle::default();
        apply_declaration(
            &mut style,
            "background",
            "url(logo.png) center / contain no-repeat #112233",
        );
        assert_eq!(style.background_urls, vec!["logo.png".to_string()]);
        assert!(style.background_size.contain);
        assert!(!style.background_repeat.x && !style.background_repeat.y);
        assert_eq!(
            style.background_color,
            Rgba::from_rgba8(0x11, 0x22, 0x33, 255)
        );
    }

    #[test]
    fn background_url_parser_handles_quotes_parens_and_data_uris() {
        assert_eq!(
            parse_background_url("url(\"data:image/svg+xml;utf8,<svg>(x)</svg>\")"),
            Some("data:image/svg+xml;utf8,<svg>(x)</svg>".to_string())
        );
        assert_eq!(
            parse_background_url("url('data:image/png;base64,AAAA)==')"),
            Some("data:image/png;base64,AAAA)==".to_string())
        );
        assert_eq!(
            parse_background_url("URL( nested(1).png )"),
            Some("nested(1).png".to_string())
        );
        assert_eq!(parse_background_url("url('')"), None);
        assert_eq!(parse_background_url("none"), None);
    }
}
