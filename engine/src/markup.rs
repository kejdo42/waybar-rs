//! Pango-style label markup, the subset Waybar configs actually use.
//!
//! Waybar labels call `set_markup`, so formats contain `<span>` attributes,
//! `<b>`/`<i>`/`<u>` shorthands and XML entities. This module turns that
//! string into a flat list of styled runs; [`crate::text`] shapes and draws
//! them with cosmic-text.

use crate::css::color::{Rgba, parse_color};

/// Font size as written in the markup; resolved against the label's base
/// font size when the run is laid out.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SizeSpec {
    /// Pango absolute size in 1/1024 pt (bare numbers in Pango markup).
    PangoUnits(f32),
    Points(f32),
    Pixels(f32),
    Percent(f32),
    /// `big`/`small` relative multiplier.
    Scale(f32),
}

impl SizeSpec {
    pub fn resolve(self, base_px: f32) -> f32 {
        match self {
            Self::PangoUnits(units) => units / 1024.0 * 4.0 / 3.0,
            Self::Points(points) => points * 4.0 / 3.0,
            Self::Pixels(pixels) => pixels,
            Self::Percent(percent) => base_px * percent / 100.0,
            Self::Scale(scale) => base_px * scale,
        }
    }

    /// Parses a Pango `font_size`/`size` value.
    pub fn parse(value: &str) -> Option<Self> {
        let value = value.trim();
        if let Some(percent) = value.strip_suffix('%') {
            return percent.trim().parse::<f32>().ok().map(Self::Percent);
        }
        if let Some(points) = value.strip_suffix("pt") {
            return points.trim().parse::<f32>().ok().map(Self::Points);
        }
        if let Some(pixels) = value.strip_suffix("px") {
            return pixels.trim().parse::<f32>().ok().map(Self::Pixels);
        }
        let keyword = match value.to_ascii_lowercase().as_str() {
            "xx-small" => 0.5787,
            "x-small" => 0.6944,
            "small" => 0.8333,
            "medium" => 1.0,
            "large" => 1.2,
            "x-large" => 1.44,
            "xx-large" => 1.728,
            _ => {
                return value.parse::<f32>().ok().map(Self::PangoUnits);
            }
        };
        Some(Self::Scale(keyword))
    }
}

/// Pango baseline shift (`rise="2000"` or `<sup>`/`<sub>`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Rise {
    /// Relative to the run's font size (positive raises text).
    Em(f32),
    /// Absolute pixels (positive raises text).
    Px(f32),
}

impl Rise {
    pub fn resolve(self, font_size: f32) -> f32 {
        match self {
            Self::Em(factor) => factor * font_size,
            Self::Px(px) => px,
        }
    }
}

/// Style deltas carried by one run.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SpanStyle {
    pub color: Option<Rgba>,
    pub background: Option<Rgba>,
    pub family: Option<String>,
    pub size: Option<SizeSpec>,
    pub weight: Option<u16>,
    pub italic: bool,
    pub underline: bool,
    pub underline_color: Option<Rgba>,
    pub strikethrough: bool,
    pub alpha: Option<f32>,
    pub letter_spacing: Option<f32>,
    pub rise: Option<Rise>,
    pub text_transform: Option<String>,
}

/// One contiguous piece of text with a fully resolved style.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Run {
    pub text: String,
    pub style: SpanStyle,
}

impl Run {
    /// Effective color given the label's inherited color.
    pub fn color(&self, base: Rgba) -> Rgba {
        let mut color = self.style.color.unwrap_or(base);
        if let Some(alpha) = self.style.alpha {
            color.a *= alpha;
        }
        color
    }

    /// Effective font size in px given the label's inherited size.
    pub fn font_size(&self, base_px: f32) -> f32 {
        self.style
            .size
            .map_or(base_px, |size| size.resolve(base_px))
            .max(1.0)
    }
}

/// Parses a Pango markup string into styled runs.
///
/// Unknown tags are ignored (their text is kept), unterminated tags are
/// tolerated, and a stray closing tag is a no-op. Plain text without any
/// markup yields exactly one run.
pub fn parse(input: &str) -> Vec<Run> {
    let mut runs: Vec<Run> = Vec::new();
    let mut current = SpanStyle::default();
    let mut stack: Vec<SpanStyle> = Vec::new();
    let mut buffer = String::new();
    let mut rest = input;

    while let Some(open) = rest.find('<') {
        push_text(&mut runs, &mut buffer, &current, &rest[..open]);
        rest = &rest[open..];
        let Some(close) = find_tag_end(rest) else {
            // Not a tag after all: keep the literal text.
            push_text(&mut runs, &mut buffer, &current, rest);
            rest = "";
            break;
        };
        let tag = &rest[1..close];
        rest = &rest[close + 1..];
        handle_tag(tag, &mut runs, &mut buffer, &mut current, &mut stack);
    }
    push_text(&mut runs, &mut buffer, &current, rest);
    runs
}

fn find_tag_end(input: &str) -> Option<usize> {
    let mut quote: Option<char> = None;
    for (index, ch) in input.char_indices().skip(1) {
        match quote {
            Some(q) => {
                if ch == q {
                    quote = None;
                }
            }
            None => match ch {
                '"' | '\'' => quote = Some(ch),
                '>' => return Some(index),
                _ => {}
            },
        }
    }
    None
}

fn push_text(runs: &mut Vec<Run>, buffer: &mut String, style: &SpanStyle, text: &str) {
    if !text.is_empty() {
        buffer.push_str(&decode_entities(text));
    }
    if let Some(last) = runs.last_mut()
        && last.style == *style
    {
        last.text.push_str(buffer);
        buffer.clear();
        return;
    }
    let pending = std::mem::take(buffer);
    if pending.is_empty() {
        return;
    }
    runs.push(Run {
        text: pending,
        style: style.clone(),
    });
}

fn handle_tag(
    tag: &str,
    runs: &mut Vec<Run>,
    buffer: &mut String,
    current: &mut SpanStyle,
    stack: &mut Vec<SpanStyle>,
) {
    let tag = tag.trim();
    if tag.is_empty() || tag.starts_with('!') || tag.starts_with('?') {
        return;
    }
    if let Some(name) = tag.strip_prefix('/') {
        let name = name.trim();
        if !name.is_empty()
            && let Some(previous) = pop_until(stack, current, name)
        {
            *current = previous;
        }
        return;
    }

    // Self-closing tags (`<br/>`) contribute nothing.
    let tag = tag.strip_suffix('/').unwrap_or(tag).trim_end();
    let (name, attributes) = split_name(tag);
    let name = name.to_ascii_lowercase();

    // Flush text before the style changes.
    push_text(runs, buffer, current, "");

    let mut next = current.clone();
    match name.as_str() {
        "span" | "pango" => apply_attributes(&mut next, &attributes),
        "b" | "strong" => next.weight = Some(700),
        "i" | "em" => next.italic = true,
        "u" => next.underline = true,
        "s" | "strike" | "del" => next.strikethrough = true,
        "tt" | "code" => next.family = Some("monospace".to_string()),
        "big" => scale_current_size(&mut next, 1.2),
        "small" => scale_current_size(&mut next, 1.0 / 1.2),
        "sup" => {
            scale_current_size(&mut next, 0.8333);
            next.rise = Some(Rise::Em(0.35));
        }
        "sub" => {
            scale_current_size(&mut next, 0.8333);
            next.rise = Some(Rise::Em(-0.2));
        }
        // Unknown elements still push their style so nested state unwinds.
        _ => {}
    }
    stack.push(current.clone());
    *current = next;
}

/// Composes a relative size change with the enclosing run's size instead of
/// replacing it, so `<big><big>` compounds and `<span size="20pt"><big>`
/// scales 20pt rather than the label's base font size.
fn scale_current_size(style: &mut SpanStyle, factor: f32) {
    style.size = Some(match style.size {
        None => SizeSpec::Scale(factor),
        Some(SizeSpec::Scale(scale)) => SizeSpec::Scale(scale * factor),
        Some(SizeSpec::Percent(percent)) => SizeSpec::Percent(percent * factor),
        Some(SizeSpec::Points(points)) => SizeSpec::Points(points * factor),
        Some(SizeSpec::Pixels(pixels)) => SizeSpec::Pixels(pixels * factor),
        Some(SizeSpec::PangoUnits(units)) => SizeSpec::PangoUnits(units * factor),
    });
}

fn pop_until(stack: &mut Vec<SpanStyle>, current: &mut SpanStyle, name: &str) -> Option<SpanStyle> {
    // Markup is well nested in practice; unwind one level per closing tag and
    // accept the result even when the tag names do not match.
    let _ = name;
    let previous = stack.pop();
    if previous.is_none() {
        *current = SpanStyle::default();
    }
    previous
}

fn split_name(tag: &str) -> (String, Vec<(String, String)>) {
    let tag = tag.trim();
    let split = tag.find(char::is_whitespace).unwrap_or(tag.len());
    (tag[..split].to_string(), parse_attributes(&tag[split..]))
}

fn parse_attributes(mut input: &str) -> Vec<(String, String)> {
    let mut attributes = Vec::new();
    loop {
        input = input.trim_start();
        if input.is_empty() {
            break;
        }
        let Some(eq) = input.find('=') else {
            break;
        };
        let name = input[..eq].trim().to_ascii_lowercase();
        input = input[eq + 1..].trim_start();
        let Some(quote) = input.chars().next().filter(|ch| *ch == '"' || *ch == '\'') else {
            break;
        };
        input = &input[1..];
        let Some(end) = input.find(quote) else {
            break;
        };
        attributes.push((name, input[..end].to_string()));
        input = &input[end + 1..];
    }
    attributes
}

fn apply_attributes(style: &mut SpanStyle, attributes: &[(String, String)]) {
    for (name, value) in attributes {
        match name.as_str() {
            "foreground" | "fgcolor" | "color" => {
                if let Some(color) = parse_color(value) {
                    style.color = Some(color);
                }
            }
            "background" | "bgcolor" => {
                if let Some(color) = parse_color(value) {
                    style.background = Some(color);
                }
            }
            "alpha" => {
                let value = value.trim();
                let alpha = value
                    .strip_suffix('%')
                    .and_then(|percent| percent.trim().parse::<f32>().ok())
                    .map(|percent| percent / 100.0)
                    .or_else(|| value.parse::<f32>().ok());
                if let Some(alpha) = alpha {
                    style.alpha = Some(alpha.clamp(0.0, 1.0));
                }
            }
            "font_family" | "face" => style.family = Some(value.clone()),
            "font_size" | "size" => {
                if let Some(size) = SizeSpec::parse(value) {
                    style.size = Some(size);
                }
            }
            "font_weight" | "weight" => {
                if let Some(weight) = parse_weight(value) {
                    style.weight = Some(weight);
                }
            }
            "font_style" | "style" => {
                let value = value.to_ascii_lowercase();
                style.italic = value == "italic" || value == "oblique";
            }
            "underline" => {
                style.underline = !matches!(value.as_str(), "none" | "false" | "0");
            }
            "underline_color" => {
                if let Some(color) = parse_color(value) {
                    style.underline_color = Some(color);
                }
            }
            "strikethrough" => {
                style.strikethrough = !matches!(value.as_str(), "none" | "false" | "0");
            }
            "rise" => {
                if let Ok(units) = value.trim().parse::<f32>() {
                    // Pango units are 1/1024 pt; convert to px for layout.
                    style.rise = Some(Rise::Px(units / 1024.0 * 4.0 / 3.0));
                }
            }
            "text_transform" => {
                style.text_transform = Some(value.trim().to_ascii_lowercase());
            }
            "letter_spacing" => {
                if let Ok(spacing) = value.trim().parse::<f32>() {
                    // Pango units are 1/1024 of a point.
                    style.letter_spacing = Some(spacing / 1024.0);
                }
            }
            "font" | "font_desc" => apply_font_description(style, value),
            _ => {}
        }
    }
}

fn apply_font_description(style: &mut SpanStyle, value: &str) {
    let tokens: Vec<&str> = value.split_whitespace().collect();
    if tokens.is_empty() {
        return;
    }
    let mut end = tokens.len();

    // Pango font descriptions end with an optional size token
    // (`14`, `14.5`, `14px`, `14pt`); family names may contain digits
    // (`Font Awesome 5 Free`), so only the trailing token is a size.
    if let Some(size) = parse_font_description_size(tokens[end - 1]) {
        style.size = Some(size);
        end -= 1;
    }

    // Consume trailing style/weight/stretch keywords right-to-left. The
    // remaining prefix is the family list, preserved verbatim.
    while end > 0 {
        let normalized = tokens[end - 1].to_ascii_lowercase().replace(['-', '_'], "");
        match normalized.as_str() {
            "italic" | "oblique" => style.italic = true,
            "smallcaps" => {}
            "bold" => style.weight = Some(700),
            "heavy" | "black" | "ultrabold" | "extrabold" | "ultrablack" => {
                style.weight = Some(900)
            }
            "semibold" | "demibold" => style.weight = Some(600),
            "light" | "ultralight" | "extralight" => style.weight = Some(300),
            "thin" => style.weight = Some(100),
            "medium" => style.weight = Some(500),
            "book" | "regular" | "normal" => style.weight = Some(400),
            "condensed" | "semicondensed" | "ultracondensed" | "extracondensed" | "expanded"
            | "semiexpanded" | "ultraexpanded" | "extraexpanded" => {}
            _ => break,
        }
        end -= 1;
    }

    if end > 0 {
        style.family = Some(tokens[..end].join(" "));
    }
}

/// Parses a Pango font-description size token: points by default, or an
/// explicit `px` suffix converted to points (96 dpi / 72 pt).
fn parse_font_description_size(token: &str) -> Option<SizeSpec> {
    let lower = token.to_ascii_lowercase();
    let (number, unit) = if let Some(number) = lower.strip_suffix("px") {
        (number, Some("px"))
    } else if let Some(number) = lower.strip_suffix("pt") {
        (number, Some("pt"))
    } else {
        (lower.as_str(), None)
    };
    if number.is_empty()
        || !number
            .chars()
            .all(|c| c.is_ascii_digit() || c == '.' || c == '-')
    {
        return None;
    }
    let value = number.parse::<f32>().ok()?;
    if value <= 0.0 || !value.is_finite() {
        return None;
    }
    Some(match unit {
        Some("px") => SizeSpec::Points(value * 0.75),
        _ => SizeSpec::Points(value),
    })
}

fn parse_weight(value: &str) -> Option<u16> {
    let lower = value.trim().to_ascii_lowercase();
    let weight = match lower.as_str() {
        "thin" => 100,
        "ultralight" | "extralight" => 200,
        "light" => 300,
        "semilight" | "demilight" => 350,
        "book" | "regular" | "normal" => 400,
        "medium" => 500,
        "semibold" | "demibold" => 600,
        "bold" => 700,
        "ultrabold" | "extrabold" => 800,
        "heavy" | "black" => 900,
        other => other.parse::<u16>().ok()?,
    };
    Some(weight)
}

/// Decodes the XML entities Pango accepts.
pub fn decode_entities(input: &str) -> String {
    if !input.contains('&') {
        return input.to_string();
    }
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        rest = &rest[amp..];
        let bytes = rest.as_bytes();
        let mut end = None;
        for (offset, byte) in bytes.iter().enumerate().skip(1).take(32) {
            if *byte == b';' {
                end = Some(offset);
                break;
            }
            if !(byte.is_ascii_alphanumeric() || *byte == b'#') {
                break;
            }
        }
        let Some(end) = end else {
            out.push('&');
            rest = &rest[1..];
            continue;
        };
        let entity = &rest[1..end];
        let decoded = match entity {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            "nbsp" => Some('\u{a0}'),
            _ => entity
                .strip_prefix("#x")
                .or_else(|| entity.strip_prefix("#X"))
                .and_then(|hex| u32::from_str_radix(hex, 16).ok())
                .or_else(|| entity.strip_prefix('#').and_then(|dec| dec.parse().ok()))
                .and_then(char::from_u32),
        };
        match decoded {
            Some(ch) => {
                out.push(ch);
                rest = &rest[end + 1..];
            }
            None => {
                // Keep the literal ampersand and rescan so a later valid
                // entity after a stray `&` still decodes.
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn font_attribute_keeps_digits_in_family_names() {
        let runs = parse("<span font='Font Awesome 5 Free 14'>x</span>");
        let family = runs[0].style.family.as_deref().expect("family");
        assert_eq!(family, "Font Awesome 5 Free");
        assert!(matches!(runs[0].style.size, Some(SizeSpec::Points(p)) if (p - 14.0).abs() < 1e-5));

        let runs = parse("<span font='Font Awesome 5 Free'>x</span>");
        let family = runs[0].style.family.as_deref().expect("family");
        assert_eq!(family, "Font Awesome 5 Free");
        assert!(runs[0].style.size.is_none());

        let runs = parse("<span font='DejaVu Sans Bold Italic 12px'>x</span>");
        assert_eq!(runs[0].style.family.as_deref(), Some("DejaVu Sans"));
        assert_eq!(runs[0].style.weight, Some(700));
        assert!(runs[0].style.italic);
        assert!(matches!(runs[0].style.size, Some(SizeSpec::Points(p)) if (p - 9.0).abs() < 1e-5));
    }

    #[test]
    fn plain_text_single_run() {
        let runs = parse("12:34");
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].text, "12:34");
        assert!(runs[0].style.color.is_none());
    }

    #[test]
    fn span_color_and_bold() {
        let runs = parse("A<span foreground='#ff0000' weight='bold'>B</span>C");
        assert_eq!(runs.len(), 3);
        assert_eq!(runs[1].text, "B");
        assert_eq!(runs[1].style.color.unwrap().to_css(), "#ff0000");
        assert_eq!(runs[1].style.weight, Some(700));
        assert_eq!(runs[2].text, "C");
        assert_eq!(runs[2].style.weight, None);
    }

    #[test]
    fn shorthand_tags_nest() {
        let runs = parse("<b>bold <i>both</i></b> plain");
        assert_eq!(runs.len(), 3);
        assert_eq!(runs[0].style.weight, Some(700));
        assert!(runs[1].style.italic);
        assert_eq!(runs[1].style.weight, Some(700));
        assert!(!runs[2].style.italic);
        assert_eq!(runs[2].style.weight, None);
    }

    #[test]
    fn entities_are_decoded() {
        assert_eq!(
            decode_entities("a &amp; b &lt;c&gt; &#65; &#x42;"),
            "a & b <c> A B"
        );
        let runs = parse("&lt;not a tag&gt;");
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].text, "<not a tag>");
    }

    #[test]
    fn relative_sizes_compose_with_enclosing_span() {
        let runs = parse("<big><big>x</big></big><span size='20pt'><big>y</big></span>");
        assert_eq!(runs.len(), 2);
        assert!((runs[0].font_size(12.0) - 12.0 * 1.44).abs() < 0.01);
        assert!((runs[1].font_size(12.0) - 32.0).abs() < 0.01);
    }

    #[test]
    fn stray_ampersand_does_not_swallow_later_entities() {
        assert_eq!(decode_entities("A & B &amp;"), "A & B &");
        assert_eq!(decode_entities("A &amp; B &amp;amp;"), "A & B &amp;");
    }

    #[test]
    fn font_sizes_resolve() {
        let runs = parse("<span font_size='12000'>x</span><span size='50%'>y</span><big>z</big>");
        let base = 12.0;
        // 12000 Pango units = 11.71875 pt = 15.625 px.
        assert!((runs[0].font_size(base) - 15.625).abs() < 0.01);
        assert_eq!(runs[1].font_size(base), 6.0);
        assert!((runs[2].font_size(base) - 14.4).abs() < 0.01);
    }

    #[test]
    fn font_description_parsing() {
        let runs = parse("<span font='JetBrainsMono Nerd Font Bold 14'>x</span>");
        assert_eq!(
            runs[0].style.family.as_deref(),
            Some("JetBrainsMono Nerd Font")
        );
        assert_eq!(runs[0].style.weight, Some(700));
        assert_eq!(runs[0].style.size, Some(SizeSpec::Points(14.0)));
    }

    #[test]
    fn alpha_multiplies_color() {
        let runs = parse("<span foreground='#ff0000' alpha='50%'>x</span>");
        let color = runs[0].color(Rgba::WHITE);
        assert_eq!(color.to_rgba8(), [255, 0, 0, 128]);
    }

    #[test]
    fn unclosed_tags_do_not_lose_text() {
        let runs = parse("<b>text");
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].text, "text");
    }

    #[test]
    fn sup_sub_rise_and_underline_color() {
        let runs = parse("<sup>x</sup><sub>y</sub><u>z</u>");
        assert!(matches!(runs[0].style.rise, Some(Rise::Em(value)) if value > 0.0));
        assert!(matches!(runs[1].style.rise, Some(Rise::Em(value)) if value < 0.0));
        assert!(runs[2].style.underline);
        let runs = parse("<span rise='2000' underline_color='#ff0000'>x</span>");
        assert!(matches!(runs[0].style.rise, Some(Rise::Px(px)) if (px - 2.604).abs() < 0.01));
        assert_eq!(
            runs[0].style.underline_color.unwrap().to_rgba8(),
            [255, 0, 0, 255]
        );
    }
}
