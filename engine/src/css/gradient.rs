//! CSS gradients for the engine: `linear-gradient()` and `radial-gradient()`.
//!
//! Waybar themes use gradients in `background`/`background-image`; the
//! cascade keeps them as data and the rasterizer converts them into
//! tiny-skia shaders at paint time, when the border box is known.

use crate::css::color::{Rgba, parse_color};
use crate::dom::LayoutRect;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum StopLength {
    Fraction(f32),
    Px(f32),
}

impl StopLength {
    fn resolve(self, line: f32) -> f32 {
        match self {
            Self::Fraction(fraction) => fraction,
            Self::Px(px) => {
                if line > 0.0 {
                    px / line
                } else {
                    0.0
                }
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Stop {
    pub color: Rgba,
    pub position: Option<StopLength>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Gradient {
    Linear {
        angle_deg: f32,
        stops: Vec<Stop>,
        clip: Option<BoxClip>,
        repeat: bool,
    },
    Radial {
        center: (Pos, Pos),
        shape: RadialShape,
        size: RadialSize,
        /// Explicit radii (`radial-gradient(ellipse 40px 20px at center, …)`).
        radii: Option<(StopLength, StopLength)>,
        stops: Vec<Stop>,
        clip: Option<BoxClip>,
        repeat: bool,
    },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Pos {
    Fraction(f32),
    Px(f32),
}

impl Pos {
    fn resolve(self, extent: f32) -> f32 {
        match self {
            Self::Fraction(fraction) => fraction * extent,
            Self::Px(px) => px,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RadialShape {
    Circle,
    #[default]
    Ellipse,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RadialSize {
    ClosestSide,
    ClosestCorner,
    FarthestSide,
    #[default]
    FarthestCorner,
}

/// CSS `background-clip` box for a gradient layer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BoxClip {
    BorderBox,
    PaddingBox,
    ContentBox,
}

impl Gradient {
    pub fn clip(&self) -> Option<BoxClip> {
        match self {
            Self::Linear { clip, .. } | Self::Radial { clip, .. } => *clip,
        }
    }

    pub fn is_repeating(&self) -> bool {
        match self {
            Self::Linear { repeat, .. } | Self::Radial { repeat, .. } => *repeat,
        }
    }

    /// Final stops with positions resolved to the 0..1 range.
    pub fn resolved_stops(&self, line: f32) -> Vec<(f32, Rgba)> {
        let stops = match self {
            Self::Linear { stops, .. } | Self::Radial { stops, .. } => stops,
        };
        resolve_stop_positions(stops, line)
    }

    /// Gradient line endpoints for a linear gradient inside `rect`.
    pub fn line(&self, rect: LayoutRect) -> Option<((f32, f32), (f32, f32))> {
        let Self::Linear { angle_deg, .. } = self else {
            return None;
        };
        let radians = angle_deg.to_radians();
        let (sin, cos) = (radians.sin(), radians.cos());
        // CSS: 0deg points up, angles grow clockwise (screen y grows down).
        let dir = (sin, -cos);
        let length = rect.width * sin.abs() + rect.height * cos.abs();
        let center = (rect.x + rect.width / 2.0, rect.y + rect.height / 2.0);
        let half = length / 2.0;
        Some((
            (center.0 - dir.0 * half, center.1 - dir.1 * half),
            (center.0 + dir.0 * half, center.1 + dir.1 * half),
        ))
    }

    /// Radial geometry: center in surface coordinates plus ellipse radii.
    /// Implements CSS Images 3 sizing for circles and ellipses, including
    /// corner keywords (ellipse corners keep the corresponding side aspect
    /// ratio and are scaled to pass through the corner).
    pub fn radial_geometry(&self, rect: LayoutRect) -> Option<((f32, f32), f32, f32)> {
        let Self::Radial {
            center,
            shape,
            size,
            radii,
            ..
        } = self
        else {
            return None;
        };
        let cx = rect.x + center.0.resolve(rect.width);
        let cy = rect.y + center.1.resolve(rect.height);
        let left = (cx - rect.x).abs();
        let right = (rect.x + rect.width - cx).abs();
        let top = (cy - rect.y).abs();
        let bottom = (rect.y + rect.height - cy).abs();
        let (rx, ry) = if let Some((rx, ry)) = radii {
            let rx = rx.resolve(rect.width).abs();
            let ry = ry.resolve(rect.height).abs();
            match shape {
                RadialShape::Circle => {
                    let r = rx.max(ry);
                    (r, r)
                }
                RadialShape::Ellipse => (rx, ry),
            }
        } else {
            match shape {
                RadialShape::Circle => {
                    let r = match size {
                        RadialSize::ClosestSide => left.min(right).min(top).min(bottom),
                        RadialSize::FarthestSide => left.max(right).max(top).max(bottom),
                        RadialSize::ClosestCorner => {
                            let dx = left.min(right);
                            let dy = top.min(bottom);
                            (dx * dx + dy * dy).sqrt()
                        }
                        RadialSize::FarthestCorner => {
                            let dx = left.max(right);
                            let dy = top.max(bottom);
                            (dx * dx + dy * dy).sqrt()
                        }
                    };
                    (r, r)
                }
                RadialShape::Ellipse => match size {
                    RadialSize::ClosestSide => (left.min(right), top.min(bottom)),
                    RadialSize::FarthestSide => (left.max(right), top.max(bottom)),
                    RadialSize::ClosestCorner => {
                        let sx = left.min(right);
                        let sy = top.min(bottom);
                        (sx * std::f32::consts::SQRT_2, sy * std::f32::consts::SQRT_2)
                    }
                    RadialSize::FarthestCorner => {
                        let sx = left.max(right);
                        let sy = top.max(bottom);
                        (sx * std::f32::consts::SQRT_2, sy * std::f32::consts::SQRT_2)
                    }
                },
            }
        };
        Some(((cx, cy), rx.max(1.0), ry.max(1.0)))
    }
}

fn resolve_stop_positions(stops: &[Stop], line: f32) -> Vec<(f32, Rgba)> {
    let count = stops.len();
    if count == 0 {
        return Vec::new();
    }
    let mut positions: Vec<Option<f32>> = stops
        .iter()
        .map(|stop| stop.position.map(|position| position.resolve(line)))
        .collect();
    if positions[0].is_none() {
        positions[0] = Some(0.0);
    }
    let last = count - 1;
    if positions[last].is_none() {
        positions[last] = Some(1.0);
    }

    let mut index = 0;
    while index < count {
        if positions[index].is_some() {
            index += 1;
            continue;
        }
        let start = index - 1;
        let mut end = index;
        while end < count && positions[end].is_none() {
            end += 1;
        }
        let from = positions[start].unwrap_or(0.0);
        let to = positions[end].unwrap_or(1.0);
        let steps = (end - start) as f32;
        for offset in 1..(end - start) {
            positions[start + offset] = Some(from + (to - from) * offset as f32 / steps);
        }
        index = end;
    }

    let mut resolved: Vec<(f32, Rgba)> = stops
        .iter()
        .zip(positions)
        .map(|(stop, position)| (position.unwrap_or(0.0), stop.color))
        .collect();
    // CSS requires monotonically non-decreasing stops.
    for index in 1..resolved.len() {
        if resolved[index].0 < resolved[index - 1].0 {
            resolved[index].0 = resolved[index - 1].0;
        }
    }
    resolved
}

/// Parses a `linear-gradient()`/`radial-gradient()` value.
pub fn parse(input: &str) -> Option<Gradient> {
    let input = input.trim();
    let (name, inner, trailing) = split_function(input)?;
    let clip = parse_clip_metadata(trailing);
    let parts = split_top_level(inner, ',');
    match name.trim().to_ascii_lowercase().as_str() {
        "linear-gradient" => parse_linear(&parts, clip, false),
        "repeating-linear-gradient" => parse_linear(&parts, clip, true),
        "radial-gradient" => parse_radial(&parts, clip, false),
        "repeating-radial-gradient" => parse_radial(&parts, clip, true),
        _ => None,
    }
}

fn parse_clip_metadata(trailing: &str) -> Option<BoxClip> {
    let mut clip = None;
    for token in trailing.split_whitespace() {
        clip = match token.to_ascii_lowercase().as_str() {
            "padding-box" => Some(BoxClip::PaddingBox),
            "border-box" => Some(BoxClip::BorderBox),
            "content-box" => Some(BoxClip::ContentBox),
            _ => clip,
        };
    }
    clip
}

/// Splits `name(...)`. Trailing background keywords (`padding-box`,
/// `border-box`, `no-repeat`, positions, sizes, `/`) are ignored so a
/// gradient layer in a `background` shorthand still parses.
fn split_function(input: &str) -> Option<(&str, &str, &str)> {
    let open = input.find('(')?;
    let mut depth = 0i32;
    let mut close = None;
    for (index, ch) in input[open..].char_indices() {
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
    let close = close?;
    let trailing = input[close + 1..].trim();
    if !trailing.is_empty() && !trailing_is_background_metadata(trailing) {
        return None;
    }
    Some((&input[..open], &input[open + 1..close], trailing))
}

fn trailing_is_background_metadata(trailing: &str) -> bool {
    trailing.split_whitespace().all(|token| {
        let lower = token.to_ascii_lowercase();
        matches!(
            lower.as_str(),
            "padding-box"
                | "border-box"
                | "content-box"
                | "no-repeat"
                | "repeat"
                | "repeat-x"
                | "repeat-y"
                | "space"
                | "round"
                | "center"
                | "top"
                | "bottom"
                | "left"
                | "right"
                | "cover"
                | "contain"
                | "fixed"
                | "scroll"
                | "local"
                | "/"
                | "auto"
        ) || lower
            .strip_suffix('%')
            .or_else(|| lower.strip_suffix("px"))
            .is_some_and(|number| number.parse::<f32>().is_ok())
    })
}

/// Splits on commas that are not nested inside parentheses.
pub fn split_top_level(input: &str, separator: char) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut depth = 0i32;
    let mut start = 0usize;
    for (index, ch) in input.char_indices() {
        match ch {
            '(' => depth += 1,
            ')' => depth -= 1,
            ch if ch == separator && depth == 0 => {
                parts.push(input[start..index].trim());
                start = index + ch.len_utf8();
            }
            _ => {}
        }
    }
    let tail = input[start..].trim();
    if !tail.is_empty() {
        parts.push(tail);
    }
    parts
}

fn parse_linear(parts: &[&str], clip: Option<BoxClip>, repeat: bool) -> Option<Gradient> {
    let Some(first) = parts.first() else {
        return None;
    };
    let (angle_deg, stop_start) = match parse_direction(first) {
        Some(angle) => (angle, 1),
        None => (180.0, 0),
    };
    let stops = parse_stops(&parts[stop_start..])?;
    Some(Gradient::Linear {
        angle_deg,
        stops,
        clip,
        repeat,
    })
}

fn parse_direction(value: &str) -> Option<f32> {
    let value = value.trim();
    if let Some(angle) = parse_angle(value) {
        return Some(angle);
    }
    let rest = value.strip_prefix("to ")?;
    let mut horizontal = false;
    let mut vertical = false;
    for word in rest.split_whitespace() {
        match word {
            "left" => horizontal = true,
            "right" => horizontal = true,
            "top" => vertical = true,
            "bottom" => vertical = true,
            _ => return None,
        }
    }
    let (left, right, top, bottom) = (
        rest.contains("left"),
        rest.contains("right"),
        rest.contains("top"),
        rest.contains("bottom"),
    );
    Some(match (horizontal, vertical, left, right, top, bottom) {
        (true, true, true, _, true, _) => 315.0,
        (true, true, false, _, true, _) => 45.0,
        (true, true, true, _, _, true) => 225.0,
        (true, true, false, _, _, true) => 135.0,
        (false, true, _, _, true, _) => 0.0,
        (false, true, _, _, _, true) => 180.0,
        (true, false, true, _, _, _) => 270.0,
        (true, false, false, _, _, _) => 90.0,
        _ => return None,
    })
}

fn parse_angle(value: &str) -> Option<f32> {
    let value = value.trim();
    if let Some(deg) = value.strip_suffix("deg") {
        return deg.trim().parse::<f32>().ok();
    }
    if let Some(turn) = value.strip_suffix("turn") {
        return turn.trim().parse::<f32>().ok().map(|turn| turn * 360.0);
    }
    if let Some(rad) = value.strip_suffix("rad") {
        return rad.trim().parse::<f32>().ok().map(f32::to_degrees);
    }
    if let Some(grad) = value.strip_suffix("grad") {
        return grad.trim().parse::<f32>().ok().map(|grad| grad * 0.9);
    }
    None
}

fn parse_stops(parts: &[&str]) -> Option<Vec<Stop>> {
    let mut stops = Vec::new();
    for part in parts {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let (color_text, position) = split_position(part);
        let color = parse_color(&color_text)?;
        stops.push(Stop { color, position });
    }
    if stops.len() == 1 {
        let color = stops[0].color;
        stops.push(Stop {
            color,
            position: Some(StopLength::Fraction(1.0)),
        });
    }
    (stops.len() >= 2).then_some(stops)
}

/// Splits a trailing position from the color. Handles `%`, `px`, bare zero
/// (`red 0`) and adjacent `rgba(0, 0, 0, 1)20%` forms. Returns the original
/// text unchanged when no valid position suffix is present.
fn split_position(part: &str) -> (String, Option<StopLength>) {
    let trimmed = part.trim();
    if parse_color(trimmed).is_some() {
        return (trimmed.to_string(), None);
    }
    let with_percent = trimmed.ends_with('%');
    let with_px = trimmed.ends_with("px");
    if with_percent || with_px {
        let unit_len = if with_percent { 1 } else { 2 };
        let body = &trimmed[..trimmed.len() - unit_len];
        let number_start = body
            .rfind(|ch: char| !(ch.is_ascii_digit() || ch == '.' || ch == '+' || ch == '-'))
            .map(|index| index + 1)
            .unwrap_or(0);
        if number_start < body.len()
            && let Ok(number) = body[number_start..].parse::<f32>()
        {
            let color_text = body[..number_start].trim();
            if !color_text.is_empty() && parse_color(color_text).is_some() {
                let position = if with_percent {
                    StopLength::Fraction(number / 100.0)
                } else {
                    StopLength::Px(number)
                };
                return (color_text.to_string(), Some(position));
            }
        }
        return (trimmed.to_string(), None);
    }
    // Unitless zero is a valid <length> (but any other unitless number is not).
    let number_start = trimmed
        .rfind(|ch: char| !(ch.is_ascii_digit() || ch == '.' || ch == '+' || ch == '-'))
        .map(|index| index + 1)
        .unwrap_or(0);
    if number_start < trimmed.len()
        && !trimmed[number_start..].starts_with(['%', 'p'])
        && let Ok(number) = trimmed[number_start..].parse::<f32>()
        && number == 0.0
    {
        let color_text = trimmed[..number_start].trim();
        if !color_text.is_empty() && parse_color(color_text).is_some() {
            return (color_text.to_string(), Some(StopLength::Px(0.0)));
        }
    }
    (trimmed.to_string(), None)
}

fn parse_radial(parts: &[&str], clip: Option<BoxClip>, repeat: bool) -> Option<Gradient> {
    if parts.is_empty() {
        return None;
    }
    let mut center = (Pos::Fraction(0.5), Pos::Fraction(0.5));
    let mut shape = RadialShape::Ellipse;
    let mut size = RadialSize::FarthestCorner;
    let mut radii = None;
    let mut stop_start = 0;

    if let Some(descriptor) = parts.first()
        && !descriptor.contains("gradient(")
        && !looks_like_stop(descriptor)
    {
        let (parsed_center, parsed_shape, parsed_size, parsed_radii) =
            parse_radial_descriptor(descriptor)?;
        center = parsed_center;
        shape = parsed_shape;
        size = parsed_size;
        radii = parsed_radii;
        stop_start = 1;
    }

    let stops = parse_stops(&parts[stop_start..])?;
    Some(Gradient::Radial {
        center,
        shape,
        size,
        radii,
        stops,
        clip,
        repeat,
    })
}

fn looks_like_stop(value: &str) -> bool {
    let (color, _) = split_position(value);
    parse_color(&color).is_some()
}

#[allow(clippy::type_complexity)]
fn parse_radial_descriptor(
    descriptor: &str,
) -> Option<(
    (Pos, Pos),
    RadialShape,
    RadialSize,
    Option<(StopLength, StopLength)>,
)> {
    let mut words: Vec<&str> = descriptor.split_whitespace().collect();
    let mut center = (Pos::Fraction(0.5), Pos::Fraction(0.5));
    if let Some(index) = words.iter().position(|word| *word == "at") {
        let rest = &words[index + 1..];
        let (x, y) = parse_position(rest)?;
        center = (x, y);
        words.truncate(index);
    }

    let mut shape = RadialShape::Ellipse;
    let mut size = RadialSize::FarthestCorner;
    let mut lengths = Vec::new();
    for word in &words {
        match *word {
            "circle" => shape = RadialShape::Circle,
            "ellipse" => shape = RadialShape::Ellipse,
            "closest-side" => size = RadialSize::ClosestSide,
            "closest-corner" => size = RadialSize::ClosestCorner,
            "farthest-side" => size = RadialSize::FarthestSide,
            "farthest-corner" => size = RadialSize::FarthestCorner,
            "at" => {}
            other => {
                if let Some(length) = parse_stop_length(other) {
                    lengths.push(length);
                }
            }
        }
    }
    let radii = match lengths.as_slice() {
        [one] => Some((*one, *one)),
        [x, y, ..] => Some((*x, *y)),
        [] => None,
    };
    Some((center, shape, size, radii))
}

fn parse_stop_length(value: &str) -> Option<StopLength> {
    if let Some(percent) = value.strip_suffix('%') {
        return percent
            .trim()
            .parse::<f32>()
            .ok()
            .map(|value| StopLength::Fraction(value / 100.0));
    }
    if let Some(px) = value.strip_suffix("px") {
        return px.trim().parse::<f32>().ok().map(StopLength::Px);
    }
    None
}

fn parse_position(words: &[&str]) -> Option<(Pos, Pos)> {
    enum Token {
        X(Pos),
        Y(Pos),
        Center,
        Any(Pos),
    }
    let parse_token = |word: &str| -> Option<Token> {
        Some(match word {
            "center" => Token::Center,
            "left" => Token::X(Pos::Fraction(0.0)),
            "right" => Token::X(Pos::Fraction(1.0)),
            "top" => Token::Y(Pos::Fraction(0.0)),
            "bottom" => Token::Y(Pos::Fraction(1.0)),
            other => match parse_stop_length(other)? {
                StopLength::Fraction(value) => Token::Any(Pos::Fraction(value)),
                StopLength::Px(value) => Token::Any(Pos::Px(value)),
            },
        })
    };
    let center = Pos::Fraction(0.5);
    let tokens: Option<Vec<Token>> = words.iter().map(|word| parse_token(word)).collect();
    let tokens = tokens?;
    match tokens.as_slice() {
        [] => None,
        [Token::Y(y)] | [Token::Center, Token::Y(y)] | [Token::Y(y), Token::Center] => {
            Some((center, *y))
        }
        [Token::X(x)] | [Token::Center, Token::X(x)] | [Token::X(x), Token::Center] => {
            Some((*x, center))
        }
        [Token::Center] | [Token::Center, Token::Center] => Some((center, center)),
        [Token::Any(x)] => Some((*x, center)),
        [Token::X(x), Token::Y(y)] | [Token::Y(y), Token::X(x)] => Some((*x, *y)),
        [Token::X(x), Token::Any(y)] => Some((*x, *y)),
        [Token::Y(y), Token::Any(x)] | [Token::Any(x), Token::Y(y)] => Some((*x, *y)),
        [Token::Center, Token::Any(y)] | [Token::Any(y), Token::Center] => Some((center, *y)),
        [Token::Any(x), Token::Any(y)] => Some((*x, *y)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linear_default_direction_and_stops() {
        let gradient = parse("linear-gradient(#ff0000, #0000ff)").unwrap();
        let Gradient::Linear {
            angle_deg, stops, ..
        } = &gradient
        else {
            panic!("expected linear");
        };
        assert_eq!(*angle_deg, 180.0);
        assert_eq!(stops.len(), 2);
        let rect = LayoutRect {
            x: 0.0,
            y: 0.0,
            width: 100.0,
            height: 20.0,
        };
        let (start, end) = gradient.line(rect).unwrap();
        // 180deg points down: start at the top edge.
        assert!((start.1 - 0.0).abs() < 0.01);
        assert!((end.1 - 20.0).abs() < 0.01);
        assert!((start.0 - 50.0).abs() < 0.01);
    }

    #[test]
    fn directions() {
        let cases = [
            ("to right", 90.0),
            ("to bottom right", 135.0),
            ("to top", 0.0),
            ("to left", 270.0),
            ("90deg", 90.0),
            ("0.5turn", 180.0),
        ];
        for (input, expected) in cases {
            assert_eq!(parse_direction(input), Some(expected), "{input}");
        }
    }

    #[test]
    fn repeating_flag_radial_position_and_zero_stops() {
        assert!(
            parse("repeating-linear-gradient(red 0, blue 100%)")
                .unwrap()
                .is_repeating()
        );
        assert!(
            parse("repeating-radial-gradient(red 0, blue 20px)")
                .unwrap()
                .is_repeating()
        );
        assert!(
            !parse("linear-gradient(red 0, blue 100%)")
                .unwrap()
                .is_repeating()
        );
        let gradient = parse("radial-gradient(at top, red, blue)").unwrap();
        let Gradient::Radial { center, .. } = gradient else {
            panic!("expected radial");
        };
        assert_eq!(center, (Pos::Fraction(0.5), Pos::Fraction(0.0)));
        let gradient = parse("radial-gradient(at top center, red, blue)").unwrap();
        let Gradient::Radial { center, .. } = gradient else {
            panic!("expected radial");
        };
        assert_eq!(center, (Pos::Fraction(0.5), Pos::Fraction(0.0)));
        assert!(parse("linear-gradient(red 50, blue)").is_none());
    }

    #[test]
    fn positioned_stops_are_interpolated() {
        let gradient = parse("linear-gradient(to right, red 0%, lime 20%, blue)").unwrap();
        let stops = gradient.resolved_stops(100.0);
        assert_eq!(stops.len(), 3);
        assert_eq!(stops[0].0, 0.0);
        assert_eq!(stops[1].0, 0.2);
        assert_eq!(stops[2].0, 1.0);
    }

    #[test]
    fn px_stops_resolve_against_line() {
        let gradient = parse("linear-gradient(to right, red 10px, blue 50px)").unwrap();
        let stops = gradient.resolved_stops(100.0);
        assert!((stops[0].0 - 0.1).abs() < 1e-6);
        assert!((stops[1].0 - 0.5).abs() < 1e-6);
    }

    #[test]
    fn radial_descriptor() {
        let gradient =
            parse("radial-gradient(circle closest-side at 25% 75%, #fff, #000)").unwrap();
        let Gradient::Radial {
            center,
            shape,
            size,
            ..
        } = gradient
        else {
            panic!("expected radial");
        };
        assert_eq!(shape, RadialShape::Circle);
        assert_eq!(size, RadialSize::ClosestSide);
        assert_eq!(center, (Pos::Fraction(0.25), Pos::Fraction(0.75)));
    }

    #[test]
    fn radial_geometry_farthest_corner() {
        let gradient = parse("radial-gradient(#fff, #000)").unwrap();
        let rect = LayoutRect {
            x: 10.0,
            y: 5.0,
            width: 100.0,
            height: 50.0,
        };
        let ((cx, cy), rx, ry) = gradient.radial_geometry(rect).unwrap();
        assert!((cx - 60.0).abs() < 1e-3);
        assert!((cy - 30.0).abs() < 1e-3);
        // Ellipse farthest-corner: farthest-side radii scaled by sqrt(2).
        let sqrt2 = std::f32::consts::SQRT_2;
        assert!((rx - 50.0 * sqrt2).abs() < 1e-3, "rx {rx}");
        assert!((ry - 25.0 * sqrt2).abs() < 1e-3, "ry {ry}");
    }

    #[test]
    fn radial_geometry_circle_and_corner_sizes() {
        let rect = LayoutRect {
            x: 0.0,
            y: 0.0,
            width: 200.0,
            height: 100.0,
        };
        let circle = parse("radial-gradient(circle, #fff, #000)").unwrap();
        let (_, rx, ry) = circle.radial_geometry(rect).unwrap();
        assert!((rx - ry).abs() < 1e-3);
        assert!((rx - (100.0f32.powi(2) + 50.0f32.powi(2)).sqrt()).abs() < 1e-3);

        let closest = parse("radial-gradient(circle closest-corner, #fff, #000)").unwrap();
        let (_, rx, _) = closest.radial_geometry(rect).unwrap();
        assert!((rx - (100.0f32.powi(2) + 50.0f32.powi(2)).sqrt()).abs() < 1e-3);

        let side = parse("radial-gradient(ellipse closest-side, #fff, #000)").unwrap();
        let (_, rx, ry) = side.radial_geometry(rect).unwrap();
        assert!((rx - 100.0).abs() < 1e-3);
        assert!((ry - 50.0).abs() < 1e-3);

        // Off-center: ellipse corner aspect follows the side keyword.
        let off = parse("radial-gradient(ellipse farthest-corner at 25% 50%, #fff, #000)").unwrap();
        let (_, rx, ry) = off.radial_geometry(rect).unwrap();
        let sqrt2 = std::f32::consts::SQRT_2;
        assert!((rx - 150.0 * sqrt2).abs() < 1e-3, "rx {rx}");
        assert!((ry - 50.0 * sqrt2).abs() < 1e-3, "ry {ry}");
    }

    #[test]
    fn non_gradient_values_are_rejected() {
        assert!(parse("#ffffff").is_none());
        assert!(parse("url(background.png)").is_none());
    }

    #[test]
    fn adjacent_stops_and_clip_tokens_parse() {
        let gradient = parse("linear-gradient(to right, rgba(255,0,0,1)0%, #0000ff100%)")
            .expect("adjacent stops parse");
        let stops = gradient.resolved_stops(100.0);
        assert_eq!(stops.len(), 2);
        assert_eq!(stops[0].0, 0.0);
        assert_eq!(stops[1].0, 1.0);
        let clipped = parse("radial-gradient(circle at 50% 250%, #111, #222) padding-box")
            .expect("clip token tolerated");
        assert!(matches!(clipped, Gradient::Radial { .. }));
        assert_eq!(clipped.clip(), Some(BoxClip::PaddingBox));
        let border = parse("linear-gradient(red, blue) border-box").expect("border-box");
        assert_eq!(border.clip(), Some(BoxClip::BorderBox));
        let plain = parse("linear-gradient(red, blue)").expect("plain");
        assert_eq!(plain.clip(), None);
    }
}
