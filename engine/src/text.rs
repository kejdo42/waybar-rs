//! Text shaping and rasterization (cosmic-text + swash).
//!
//! Glyph images are blended into a premultiplied RGBA pixmap. The font
//! database handles Waybar's Nerd Font / emoji fallback chain.

use std::cell::RefCell;
use std::collections::HashMap;
use std::process::Command;
use std::sync::Arc;

use cosmic_text::{
    Attrs, Buffer, Family, FontSystem, Metrics, Shaping, Style, SwashCache, SwashContent,
    SwashImage, UnderlineStyle, Weight,
};
use tiny_skia::Pixmap;

use crate::css::color::Rgba;
use crate::css::style::{FontStyle, TextAlign};
use crate::markup::{self, Run};

/// Font properties inherited from the CSS cascade.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct FontSpec {
    pub families: Arc<[String]>,
    pub weight: u16,
    pub italic: bool,
    /// `letter-spacing` in px, stored as bits so `FontSpec` stays `Hash`.
    pub letter_spacing_bits: u32,
}

impl Default for FontSpec {
    fn default() -> Self {
        Self {
            families: Vec::new().into(),
            weight: 400,
            italic: false,
            letter_spacing_bits: 0,
        }
    }
}

impl FontSpec {
    pub fn from_style(style: &crate::css::style::ComputedStyle) -> Self {
        Self {
            families: style.font_family.clone(),
            weight: style.font_weight,
            italic: style.font_style == FontStyle::Italic,
            letter_spacing_bits: style.letter_spacing.unwrap_or(0.0).to_bits(),
        }
    }
}

/// Owned family choice so `Attrs` can borrow a stable string while shaping.
#[derive(Clone, Debug)]
enum FamilyChoice {
    Name(String),
    Serif,
    SansSerif,
    Monospace,
    Cursive,
    Fantasy,
    Default,
}

impl FamilyChoice {
    fn as_family(&self) -> Option<Family<'_>> {
        match self {
            Self::Name(name) => Some(Family::Name(name)),
            Self::Serif => Some(Family::Serif),
            Self::SansSerif => Some(Family::SansSerif),
            Self::Monospace => Some(Family::Monospace),
            Self::Cursive => Some(Family::Cursive),
            Self::Fantasy => Some(Family::Fantasy),
            Self::Default => None,
        }
    }
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct MeasureKey {
    text: String,
    markup: bool,
    font_size: u32,
    max_width: u32,
    families: Arc<[String]>,
    weight: u16,
    italic: bool,
    letter_spacing: u32,
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct ShapeKey {
    text: String,
    markup: bool,
    font_size: u32,
    max_width: u32,
    families: Arc<[String]>,
    weight: u16,
    italic: bool,
    letter_spacing: u32,
    color: [u8; 4],
    align: u8,
}

const MAX_MEASURE_CACHE_ENTRIES: usize = 256;
/// Static bar labels stay hot; changing labels (CPU %, clock) are evicted
/// least-recently-used instead of growing unbounded over a long uptime.
const MAX_SHAPE_CACHE_ENTRIES: usize = 32;
const MAX_SWASH_CACHE_ENTRIES: usize = 512;

#[derive(Clone, Debug, Default)]
struct RunMeta {
    background: Option<Rgba>,
    rise: f32,
}

struct ShapeEntry {
    buffer: Buffer,
    meta: Vec<RunMeta>,
    last_used: u64,
}

#[derive(Default)]
struct FamilyWeightInfo {
    weights: Vec<u16>,
    variable_ranges: Vec<(f32, f32)>,
}

pub struct TextEngine {
    font_system: FontSystem,
    swash_cache: SwashCache,
    /// Lowercased installed family names, built once so CSS font-family
    /// resolution does not walk every system face on each shaped label.
    available_families: HashMap<String, String>,
    /// Installed static weights / variable `wght` ranges per family.
    family_weights: HashMap<String, FamilyWeightInfo>,
    /// Lazily resolved fontconfig substitutions for CSS family names that
    /// are not installed under their exact spelling (e.g. Nerd Font aliases).
    fontconfig_cache: RefCell<HashMap<String, Option<String>>>,
    /// Layout measurement cache: bars re-measure all labels on every redraw,
    /// while only one or two actually changed.
    measure_cache: HashMap<MeasureKey, (f32, f32)>,
    /// Shaped cosmic-text buffers keyed by all shaping inputs. Header bars
    /// have many static labels; re-shaping them every frame dominates paint
    /// time. Buffers are cloned only on insert and kept bounded.
    shape_cache: HashMap<ShapeKey, ShapeEntry>,
    shape_clock: u64,
    shape_cache_limit: usize,
}

impl Default for TextEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl TextEngine {
    pub fn new() -> Self {
        let font_system = FontSystem::new();
        let mut available_families: HashMap<String, String> = HashMap::new();
        let mut family_weights: HashMap<String, FamilyWeightInfo> = HashMap::new();
        for face in font_system.db().faces() {
            let variable = face_weight_axis(font_system.db(), face.id);
            for (family, _) in &face.families {
                let lower = family.to_lowercase();
                available_families
                    .entry(lower.clone())
                    .or_insert_with(|| family.clone());
                let info = family_weights.entry(lower).or_default();
                if !info.weights.contains(&face.weight.0) {
                    info.weights.push(face.weight.0);
                }
                if let Some(range) = variable {
                    info.variable_ranges.push(range);
                }
            }
        }
        Self {
            font_system,
            swash_cache: SwashCache::new(),
            available_families,
            family_weights,
            fontconfig_cache: RefCell::new(HashMap::new()),
            measure_cache: HashMap::new(),
            shape_cache: HashMap::new(),
            shape_clock: 0,
            shape_cache_limit: std::env::var("WAYBAR_TEXT_SHAPE_CACHE")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(MAX_SHAPE_CACHE_ENTRIES),
        }
    }

    /// Natural text size for the given font size and available width.
    pub fn measure(&mut self, text: &str, font_size: f32, max_width: f32) -> (f32, f32) {
        self.measure_styled(text, font_size, max_width, &FontSpec::default())
    }

    /// Natural text size using inherited CSS font properties.
    pub fn measure_styled(
        &mut self,
        text: &str,
        font_size: f32,
        max_width: f32,
        spec: &FontSpec,
    ) -> (f32, f32) {
        if text.is_empty() || !font_size.is_finite() || font_size <= 0.0 {
            return (0.0, 0.0);
        }
        let key = MeasureKey {
            text: text.to_string(),
            markup: false,
            font_size: font_size.to_bits(),
            max_width: max_width.to_bits(),
            families: Arc::clone(&spec.families),
            weight: spec.weight,
            italic: spec.italic,
            letter_spacing: spec.letter_spacing_bits,
        };
        if let Some(size) = self.measure_cache.get(&key) {
            return *size;
        }
        let family = self.resolve_family(&spec.families);
        let weight = self.snapped_weight(&family, spec.weight);
        let metrics = Metrics::new(font_size, font_size * 1.2);
        let mut buffer = Buffer::new(&mut self.font_system, metrics);
        buffer.set_size(Some(max_width.max(1.0)), None);
        let attrs = base_attrs(&family, spec, weight, Rgba::BLACK);
        buffer.set_text(text, &attrs, Shaping::Advanced, None);
        buffer.shape_until_scroll(&mut self.font_system, false);
        let size = measure_buffer(&buffer);
        if self.measure_cache.len() >= MAX_MEASURE_CACHE_ENTRIES {
            self.measure_cache.clear();
        }
        self.measure_cache.insert(key, size);
        size
    }

    /// Natural size of Pango markup at `font_size` (px).
    pub fn measure_markup(&mut self, markup: &str, font_size: f32, max_width: f32) -> (f32, f32) {
        self.measure_markup_styled(markup, font_size, max_width, &FontSpec::default())
    }

    /// Natural size of Pango markup with inherited CSS font properties.
    pub fn measure_markup_styled(
        &mut self,
        markup: &str,
        font_size: f32,
        max_width: f32,
        spec: &FontSpec,
    ) -> (f32, f32) {
        if markup.is_empty() || !font_size.is_finite() || font_size <= 0.0 {
            return (0.0, 0.0);
        }
        let key = MeasureKey {
            text: markup.to_string(),
            markup: true,
            font_size: font_size.to_bits(),
            max_width: max_width.to_bits(),
            families: Arc::clone(&spec.families),
            weight: spec.weight,
            italic: spec.italic,
            letter_spacing: spec.letter_spacing_bits,
        };
        if let Some(size) = self.measure_cache.get(&key) {
            return *size;
        }
        let runs = markup::parse(markup);
        let size = if runs.is_empty() {
            (0.0, 0.0)
        } else {
            let buffer = self.shape_runs(&runs, font_size, Rgba::BLACK, max_width, spec, None);
            measure_buffer(&buffer)
        };
        if self.measure_cache.len() >= MAX_MEASURE_CACHE_ENTRIES {
            self.measure_cache.clear();
        }
        self.measure_cache.insert(key, size);
        size
    }

    /// Draws `text` at `(x, y)` (top-left) into `pixmap` in `color` (straight
    /// RGBA8), clipping to `max_width`.
    #[allow(clippy::too_many_arguments)]
    pub fn draw(
        &mut self,
        pixmap: &mut Pixmap,
        text: &str,
        x: f32,
        y: f32,
        font_size: f32,
        max_width: f32,
        color: [u8; 4],
    ) {
        self.draw_styled(
            pixmap,
            text,
            x,
            y,
            font_size,
            max_width,
            color,
            &FontSpec::default(),
            TextAlign::Start,
        );
    }

    /// Draws plain text honoring CSS font properties and text alignment.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_styled(
        &mut self,
        pixmap: &mut Pixmap,
        text: &str,
        x: f32,
        y: f32,
        font_size: f32,
        max_width: f32,
        color: [u8; 4],
        spec: &FontSpec,
        align: TextAlign,
    ) {
        if text.is_empty() {
            return;
        }
        if self.shape_cache_limit == 0 {
            let family = self.resolve_family(&spec.families);
            let weight = self.snapped_weight(&family, spec.weight);
            let metrics = Metrics::new(font_size, font_size * 1.2);
            let mut buffer = Buffer::new(&mut self.font_system, metrics);
            buffer.set_size(Some(max_width.max(1.0)), None);
            let base = Rgba::from_rgba8(color[0], color[1], color[2], color[3]);
            let attrs = base_attrs(&family, spec, weight, base);
            buffer.set_text(text, &attrs, Shaping::Advanced, cosmic_align(align));
            buffer.shape_until_scroll(&mut self.font_system, false);
            draw_buffer(
                &mut self.swash_cache,
                &mut self.font_system,
                &buffer,
                pixmap,
                x,
                y,
                color,
                &[],
            );
            return;
        }
        let key = ShapeKey {
            text: text.to_string(),
            markup: false,
            font_size: font_size.to_bits(),
            max_width: max_width.to_bits(),
            families: Arc::clone(&spec.families),
            weight: spec.weight,
            italic: spec.italic,
            letter_spacing: spec.letter_spacing_bits,
            color,
            align: align_code(align),
        };
        if !self.shape_cache.contains_key(&key) {
            let family = self.resolve_family(&spec.families);
            let weight = self.snapped_weight(&family, spec.weight);
            let metrics = Metrics::new(font_size, font_size * 1.2);
            let mut buffer = Buffer::new(&mut self.font_system, metrics);
            buffer.set_size(Some(max_width.max(1.0)), None);
            let base = Rgba::from_rgba8(color[0], color[1], color[2], color[3]);
            let attrs = base_attrs(&family, spec, weight, base);
            buffer.set_text(text, &attrs, Shaping::Advanced, cosmic_align(align));
            buffer.shape_until_scroll(&mut self.font_system, false);
            if self.shape_cache_limit > 0 {
                if self.shape_cache.len() >= self.shape_cache_limit
                    && let Some(oldest) = self
                        .shape_cache
                        .iter()
                        .min_by_key(|(_, entry)| entry.last_used)
                        .map(|(key, _)| key.clone())
                {
                    self.shape_cache.remove(&oldest);
                }
                self.shape_clock = self.shape_clock.wrapping_add(1);
                self.shape_cache.insert(
                    key.clone(),
                    ShapeEntry {
                        buffer,
                        meta: Vec::new(),
                        last_used: self.shape_clock,
                    },
                );
            }
        } else {
            self.shape_clock = self.shape_clock.wrapping_add(1);
            if let Some(entry) = self.shape_cache.get_mut(&key) {
                entry.last_used = self.shape_clock;
            }
        }
        if self.swash_cache.image_cache.len() > MAX_SWASH_CACHE_ENTRIES {
            self.swash_cache.image_cache.clear();
            self.swash_cache.outline_command_cache.clear();
        }
        let entry = self.shape_cache.get(&key).expect("inserted above");
        draw_buffer(
            &mut self.swash_cache,
            &mut self.font_system,
            &entry.buffer,
            pixmap,
            x,
            y,
            color,
            &entry.meta,
        );
    }

    /// Draws Pango markup at `(x, y)` with the inherited color/size.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_markup(
        &mut self,
        pixmap: &mut Pixmap,
        markup: &str,
        x: f32,
        y: f32,
        font_size: f32,
        max_width: f32,
        color: [u8; 4],
    ) {
        self.draw_markup_styled(
            pixmap,
            markup,
            x,
            y,
            font_size,
            max_width,
            color,
            &FontSpec::default(),
            TextAlign::Start,
        );
    }

    /// Draws Pango markup honoring CSS font properties and alignment.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_markup_styled(
        &mut self,
        pixmap: &mut Pixmap,
        markup: &str,
        x: f32,
        y: f32,
        font_size: f32,
        max_width: f32,
        color: [u8; 4],
        spec: &FontSpec,
        align: TextAlign,
    ) {
        if markup.is_empty() {
            return;
        }
        if self.shape_cache_limit == 0 {
            let runs = markup::parse(markup);
            if runs.is_empty() {
                return;
            }
            let base = Rgba::from_rgba8(color[0], color[1], color[2], color[3]);
            let meta = run_meta(&runs, font_size);
            let buffer =
                self.shape_runs(&runs, font_size, base, max_width, spec, cosmic_align(align));
            draw_buffer(
                &mut self.swash_cache,
                &mut self.font_system,
                &buffer,
                pixmap,
                x,
                y,
                color,
                &meta,
            );
            return;
        }
        let key = ShapeKey {
            text: markup.to_string(),
            markup: true,
            font_size: font_size.to_bits(),
            max_width: max_width.to_bits(),
            families: Arc::clone(&spec.families),
            weight: spec.weight,
            italic: spec.italic,
            letter_spacing: spec.letter_spacing_bits,
            color,
            align: align_code(align),
        };
        if !self.shape_cache.contains_key(&key) {
            let runs = markup::parse(markup);
            if runs.is_empty() {
                return;
            }
            let base = Rgba::from_rgba8(color[0], color[1], color[2], color[3]);
            let meta = run_meta(&runs, font_size);
            let buffer =
                self.shape_runs(&runs, font_size, base, max_width, spec, cosmic_align(align));
            if self.shape_cache_limit > 0 {
                if self.shape_cache.len() >= self.shape_cache_limit
                    && let Some(oldest) = self
                        .shape_cache
                        .iter()
                        .min_by_key(|(_, entry)| entry.last_used)
                        .map(|(key, _)| key.clone())
                {
                    self.shape_cache.remove(&oldest);
                }
                self.shape_clock = self.shape_clock.wrapping_add(1);
                self.shape_cache.insert(
                    key.clone(),
                    ShapeEntry {
                        buffer,
                        meta,
                        last_used: self.shape_clock,
                    },
                );
            }
        } else {
            self.shape_clock = self.shape_clock.wrapping_add(1);
            if let Some(entry) = self.shape_cache.get_mut(&key) {
                entry.last_used = self.shape_clock;
            }
        }
        if self.swash_cache.image_cache.len() > MAX_SWASH_CACHE_ENTRIES {
            self.swash_cache.image_cache.clear();
            self.swash_cache.outline_command_cache.clear();
        }
        let entry = self.shape_cache.get(&key).expect("inserted above");
        draw_buffer(
            &mut self.swash_cache,
            &mut self.font_system,
            &entry.buffer,
            pixmap,
            x,
            y,
            color,
            &entry.meta,
        );
    }

    /// cosmic-text 0.19 only selects a named family when the requested
    /// weight matches a static face exactly (or falls inside a variable
    /// `wght` axis). CSS `font-weight: 600` against a family with Regular 400
    /// and Bold 700 otherwise falls back to an unrelated proportional font
    /// for Latin glyphs while keeping the Nerd Font only for PUA icons —
    /// causing mismatched advances/overlaps. Snap to the nearest face.
    fn snapped_weight(&self, family: &FamilyChoice, requested: u16) -> u16 {
        let FamilyChoice::Name(name) = family else {
            return requested;
        };
        let Some(info) = self.family_weights.get(&name.to_lowercase()) else {
            return requested;
        };
        snap_weight(&info.weights, &info.variable_ranges, requested)
    }

    /// Picks the first installed font family from a CSS `font-family` list,
    /// mapping CSS generic families to cosmic-text's generic families.
    fn resolve_family(&self, families: &[String]) -> FamilyChoice {
        for family in families {
            let trimmed = family.trim().trim_matches('"').trim_matches('\'');
            if trimmed.is_empty() {
                continue;
            }
            match trimmed.to_ascii_lowercase().as_str() {
                "sans-serif" | "sans" => return FamilyChoice::SansSerif,
                "serif" => return FamilyChoice::Serif,
                "monospace" => return FamilyChoice::Monospace,
                "cursive" => return FamilyChoice::Cursive,
                "fantasy" => return FamilyChoice::Fantasy,
                _ => {
                    let lower = trimmed.to_lowercase();
                    if let Some(canonical) = self.available_families.get(&lower) {
                        return FamilyChoice::Name(canonical.clone());
                    }
                    // CSS often names a style variant of an installed family
                    // (e.g. "JetBrainsMono Nerd Font Propo"); prefer the
                    // longest installed word-prefix before involving fontconfig
                    // (whose fallback may be a non-Nerd font).
                    if let Some(canonical) = self.prefix_family(&lower) {
                        return FamilyChoice::Name(canonical);
                    }
                    if let Some(resolved) = self.resolve_fontconfig_family(&lower, trimmed) {
                        return FamilyChoice::Name(resolved);
                    }
                }
            }
        }
        FamilyChoice::Default
    }

    /// Resolves an inline/span `font='<family>'`: if the requested family is
    /// missing and fontconfig merely returns a generic unrelated default
    /// (e.g. Noto Sans for a custom icon font name), prefer the element's
    /// resolved CSS base family (often a Nerd Font that covers the glyph).
    fn resolve_span_family(&self, family: &str, base: &FamilyChoice) -> FamilyChoice {
        let trimmed = family.trim().trim_matches('"').trim_matches('\'');
        if trimmed.is_empty() {
            return base.clone();
        }
        let lower = trimmed.to_lowercase();
        if self.available_families.contains_key(&lower) {
            return self.resolve_family(std::slice::from_ref(&family.to_string()));
        }
        if let Some(canonical) = self.prefix_family(&lower) {
            return FamilyChoice::Name(canonical);
        }
        if let Some(resolved) = self.resolve_fontconfig_family(&lower, trimmed) {
            return FamilyChoice::Name(resolved);
        }
        base.clone()
    }

    fn prefix_family(&self, requested_lower: &str) -> Option<String> {
        let mut best: Option<(&str, &str)> = None;
        for (lower, canonical) in &self.available_families {
            let Some(rest) = requested_lower.strip_prefix(lower.as_str()) else {
                continue;
            };
            if !rest.is_empty() && !rest.starts_with(' ') {
                continue;
            }
            if best.is_none_or(|(best_lower, _)| lower.len() > best_lower.len()) {
                best = Some((lower.as_str(), canonical.as_str()));
            }
        }
        best.map(|(_, canonical)| canonical.to_string())
    }

    /// Asks fontconfig for the best installed family when CSS requests a
    /// missing or aliased family name (for example `JetBrainsMono NFP`).
    /// The lookup is cached and silently skipped when `fc-match` is absent.
    fn resolve_fontconfig_family(&self, cache_key: &str, requested: &str) -> Option<String> {
        if let Some(cached) = self.fontconfig_cache.borrow().get(cache_key) {
            return cached.clone();
        }
        let resolved = Command::new("fc-match")
            .arg("-f")
            .arg("%{family}")
            .arg(requested)
            .output()
            .ok()
            .filter(|output| output.status.success())
            .and_then(|output| String::from_utf8(output.stdout).ok())
            .and_then(|stdout| {
                stdout
                    .split(',')
                    .next()
                    .map(str::trim)
                    .filter(|name| !name.is_empty())
                    .map(str::to_string)
            })
            .and_then(|name| {
                // fontconfig happily substitutes an unrelated default (e.g.
                // DejaVu Sans) for a missing CSS family. Only accept a match
                // that shares a family-name token with the request so the CSS
                // list falls through to the next installed family (often the
                // Nerd Font carrying the icons).
                let resolved_lower = name.to_lowercase();
                let shares_token = cache_key
                    .split(|c: char| !c.is_alphanumeric())
                    .filter(|token| !token.is_empty())
                    .any(|token| resolved_lower.contains(token));
                if !shares_token {
                    return None;
                }
                self.available_families.get(&resolved_lower).cloned()
            });
        self.fontconfig_cache
            .borrow_mut()
            .insert(cache_key.to_string(), resolved.clone());
        resolved
    }

    fn shape_runs(
        &mut self,
        runs: &[Run],
        base_size: f32,
        base_color: Rgba,
        max_width: f32,
        spec: &FontSpec,
        alignment: Option<cosmic_text::Align>,
    ) -> Buffer {
        let line_size = runs
            .iter()
            .map(|run| run.font_size(base_size))
            .fold(base_size, f32::max);
        let line_height = line_size * 1.2;
        let base_family = self.resolve_family(&spec.families);
        let families: Vec<FamilyChoice> = runs
            .iter()
            .map(|run| match run.style.family.as_deref() {
                Some(family) if !family.is_empty() => {
                    self.resolve_span_family(family, &base_family)
                }
                _ => base_family.clone(),
            })
            .collect();
        let mut buffer = Buffer::new(&mut self.font_system, Metrics::new(base_size, line_height));
        buffer.set_size(Some(max_width.max(1.0)), None);
        let base_spacing = if spec.letter_spacing_bits != 0 {
            Some(f32::from_bits(spec.letter_spacing_bits))
        } else {
            None
        };
        let transformed: Vec<String> = runs
            .iter()
            .map(|run| match run.style.text_transform.as_deref() {
                Some("uppercase") => run.text.to_uppercase(),
                Some("lowercase") => run.text.to_lowercase(),
                _ => run.text.clone(),
            })
            .collect();
        let spans: Vec<(&str, Attrs<'_>)> = runs
            .iter()
            .zip(families.iter())
            .enumerate()
            .map(|(index, (run, family))| {
                let color = run.color(base_color);
                let requested_weight = run.style.weight.unwrap_or(spec.weight);
                let weight = self.snapped_weight(family, requested_weight);
                let mut attrs = Attrs::new()
                    .color(cosmic_color(color))
                    .weight(Weight(weight))
                    .style(if run.style.italic || spec.italic {
                        Style::Italic
                    } else {
                        Style::Normal
                    })
                    .metrics(Metrics::new(run.font_size(base_size), line_height))
                    .metadata(index);
                if let Some(selected) = family.as_family() {
                    attrs = attrs.family(selected);
                }
                if let Some(spacing) = run.style.letter_spacing.or(base_spacing) {
                    attrs = attrs.letter_spacing(spacing);
                }
                if run.style.underline {
                    attrs = attrs.underline(UnderlineStyle::Single);
                    if let Some(underline_color) = run.style.underline_color {
                        attrs = attrs.underline_color(cosmic_color(underline_color));
                    }
                }
                if run.style.strikethrough {
                    attrs = attrs.strikethrough();
                }
                (transformed[index].as_str(), attrs)
            })
            .collect();
        buffer.set_rich_text(spans, &Attrs::new(), Shaping::Advanced, alignment);
        buffer.shape_until_scroll(&mut self.font_system, false);
        buffer
    }
}

fn base_attrs<'a>(
    family: &'a FamilyChoice,
    spec: &FontSpec,
    weight: u16,
    color: Rgba,
) -> Attrs<'a> {
    let mut attrs = Attrs::new()
        .color(cosmic_color(color))
        .weight(Weight(weight))
        .style(if spec.italic {
            Style::Italic
        } else {
            Style::Normal
        });
    if let Some(selected) = family.as_family() {
        attrs = attrs.family(selected);
    }
    if spec.letter_spacing_bits != 0 {
        attrs = attrs.letter_spacing(f32::from_bits(spec.letter_spacing_bits));
    }
    attrs
}

fn align_code(align: TextAlign) -> u8 {
    match align {
        TextAlign::Start => 0,
        TextAlign::Center => 1,
        TextAlign::End => 2,
    }
}

fn cosmic_align(align: TextAlign) -> Option<cosmic_text::Align> {
    match align {
        TextAlign::Start => None,
        TextAlign::Center => Some(cosmic_text::Align::Center),
        TextAlign::End => Some(cosmic_text::Align::Right),
    }
}

fn snap_weight(weights: &[u16], variable_ranges: &[(f32, f32)], requested: u16) -> u16 {
    let requested_f = f32::from(requested);
    if variable_ranges
        .iter()
        .any(|(min, max)| requested_f >= *min && requested_f <= *max)
    {
        return requested;
    }
    if weights.contains(&requested) {
        return requested;
    }
    weights
        .iter()
        .copied()
        .min_by_key(|weight| weight.abs_diff(requested))
        .unwrap_or(requested)
}

/// Parses the OpenType `fvar` table looking for a `wght` variation axis.
/// Returns `(min, max)` in CSS font-weight units.
fn weight_axis_range(data: &[u8], face_index: u32) -> Option<(f32, f32)> {
    fn u16_at(data: &[u8], offset: usize) -> Option<u16> {
        Some(u16::from_be_bytes(
            data.get(offset..offset + 2)?.try_into().ok()?,
        ))
    }
    fn u32_at(data: &[u8], offset: usize) -> Option<u32> {
        Some(u32::from_be_bytes(
            data.get(offset..offset + 4)?.try_into().ok()?,
        ))
    }
    let face_offset = if data.get(0..4) == Some(b"ttcf") {
        let font_count = u32_at(data, 8)? as usize;
        let index = face_index as usize;
        if index >= font_count {
            return None;
        }
        u32_at(data, 12 + index * 4)? as usize
    } else {
        if face_index != 0 {
            return None;
        }
        0
    };
    let table_count = u16_at(data, face_offset + 4)? as usize;
    let mut fvar_offset = None;
    for table in 0..table_count {
        let record = face_offset + 12 + table * 16;
        if data.get(record..record + 4)? == b"fvar" {
            fvar_offset = Some(u32_at(data, record + 8)? as usize);
            break;
        }
    }
    let fvar = fvar_offset?;
    let axes_offset = u16_at(data, fvar + 4)? as usize;
    let axis_count = u16_at(data, fvar + 8)? as usize;
    let axis_size = u16_at(data, fvar + 10)? as usize;
    if axis_size < 20 {
        return None;
    }
    for axis in 0..axis_count {
        let start = fvar + axes_offset + axis * axis_size;
        if data.get(start..start + 4)? == b"wght" {
            let min = f64::from(u32_at(data, start + 4)? as i32) / 65536.0;
            let max = f64::from(u32_at(data, start + 12)? as i32) / 65536.0;
            if min > 0.0 && max >= min {
                return Some((min as f32, max as f32));
            }
        }
    }
    None
}

fn face_weight_axis(
    db: &cosmic_text::fontdb::Database,
    id: cosmic_text::fontdb::ID,
) -> Option<(f32, f32)> {
    db.with_face_data(id, weight_axis_range).flatten()
}

fn measure_buffer(buffer: &Buffer) -> (f32, f32) {
    let mut width = 0.0f32;
    let mut height = 0.0f32;
    for run in buffer.layout_runs() {
        width = width.max(run.line_w);
        height = height.max(run.line_top + run.line_height);
    }
    (width.ceil(), height.ceil())
}

fn run_meta(runs: &[Run], base_size: f32) -> Vec<RunMeta> {
    runs.iter()
        .map(|run| RunMeta {
            background: run.style.background,
            rise: run
                .style
                .rise
                .map(|rise| rise.resolve(run.font_size(base_size)))
                .unwrap_or(0.0),
        })
        .collect()
}

fn cosmic_color(color: Rgba) -> cosmic_text::Color {
    cosmic_text::Color::rgba(
        (color.r * 255.0).round() as u8,
        (color.g * 255.0).round() as u8,
        (color.b * 255.0).round() as u8,
        (color.a * 255.0).round() as u8,
    )
}

/// Uploads shaped glyphs to the pixmap.
fn draw_buffer(
    swash_cache: &mut SwashCache,
    font_system: &mut FontSystem,
    buffer: &Buffer,
    pixmap: &mut Pixmap,
    x: f32,
    y: f32,
    color: [u8; 4],
    meta: &[RunMeta],
) {
    let origin_x = x.round() as i32;
    let origin_y = y.round() as i32;
    for run in buffer.layout_runs() {
        // Span backgrounds paint behind the glyphs of the run.
        if !meta.is_empty() {
            for glyph in run.glyphs {
                let Some(info) = meta.get(glyph.metadata) else {
                    continue;
                };
                if let Some(background) = info.background {
                    let [r, g, b, a] = background.to_rgba8();
                    let alpha = (f32::from(a) * f32::from(color[3]) / 255.0).round() as u8;
                    let baseline_y = origin_y as f32 + run.line_y + glyph.y - info.rise;
                    let top = (baseline_y - glyph.font_size * 0.95).round() as i32;
                    let height = (glyph.font_size * 1.2).round().max(1.0) as i32;
                    blend_rect(
                        pixmap,
                        origin_x + glyph.x.round() as i32,
                        top,
                        glyph.w.round().max(1.0) as i32,
                        height,
                        [r, g, b, alpha],
                    );
                }
            }
        }
        for (glyph_index, glyph) in run.glyphs.iter().enumerate() {
            let _ = glyph_index;
            let physics = glyph.physical((origin_x as f32, origin_y as f32 + run.line_y), 1.0);
            let rise = meta.get(glyph.metadata).map_or(0.0, |info| info.rise);
            let glyph_color = glyph.color_opt.map_or(color, |c| {
                let [r, g, b, a] = c.as_rgba();
                [r, g, b, a]
            });
            if let Some(image) = swash_cache.get_image(font_system, physics.cache_key) {
                draw_glyph(
                    pixmap,
                    image,
                    physics.x,
                    physics.y - rise.round() as i32,
                    glyph_color,
                );
            }
        }
        // Underline / strikethrough from cosmic-text layout spans.
        for span in run.decorations {
            let glyphs = &run.glyphs[span.glyph_range.clone()];
            if glyphs.is_empty() {
                continue;
            }
            let mut x_min = f32::INFINITY;
            let mut x_max = f32::NEG_INFINITY;
            for glyph in glyphs {
                x_min = x_min.min(glyph.x);
                x_max = x_max.max(glyph.x + glyph.w);
            }
            let width = x_max - x_min;
            if width <= 0.0 {
                continue;
            }
            let deco = &span.data;
            let td = &deco.text_decoration;
            let font_size = span.font_size;
            let rise = glyphs
                .first()
                .and_then(|glyph| meta.get(glyph.metadata))
                .map_or(0.0, |info| info.rise);
            let default_span_color = glyphs
                .first()
                .and_then(|glyph| glyph.color_opt)
                .map_or(color, |c| c.as_rgba());
            let baseline_y = origin_y as f32 + run.line_y - rise;
            let x_start = origin_x as f32 + x_min;
            let paint_line = |pixmap: &mut Pixmap, y: f32, height: f32, rgba: [u8; 4]| {
                blend_rect(
                    pixmap,
                    x_start.round() as i32,
                    y.round() as i32,
                    width.round().max(1.0) as i32,
                    height.round().max(1.0) as i32,
                    rgba,
                );
            };
            if !matches!(td.underline, UnderlineStyle::None) {
                let rgba = td
                    .underline_color_opt
                    .map(|c| c.as_rgba())
                    .unwrap_or(default_span_color);
                let thickness = (deco.underline_metrics.thickness * font_size)
                    .max(1.0)
                    .ceil();
                let y = baseline_y - deco.underline_metrics.offset * font_size;
                paint_line(pixmap, y, thickness, rgba);
                if matches!(td.underline, UnderlineStyle::Double) {
                    paint_line(pixmap, y + thickness * 2.0, thickness, rgba);
                }
            }
            if td.strikethrough {
                let rgba = td
                    .strikethrough_color_opt
                    .map(|c| c.as_rgba())
                    .unwrap_or(default_span_color);
                let thickness = (deco.strikethrough_metrics.thickness * font_size)
                    .max(1.0)
                    .ceil();
                let y = baseline_y - deco.strikethrough_metrics.offset * font_size;
                paint_line(pixmap, y, thickness, rgba);
            }
        }
    }
}

/// Source-over blends a solid rectangle into the premultiplied pixel buffer.
fn blend_rect(pixmap: &mut Pixmap, x: i32, y: i32, width: i32, height: i32, color: [u8; 4]) {
    if width <= 0 || height <= 0 || color[3] == 0 {
        return;
    }
    let pm_width = pixmap.width() as i32;
    let pm_height = pixmap.height() as i32;
    let x0 = x.max(0);
    let y0 = y.max(0);
    let x1 = (x + width).min(pm_width);
    let y1 = (y + height).min(pm_height);
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    let [red, green, blue, alpha] = color;
    let red = u16::from(red);
    let green = u16::from(green);
    let blue = u16::from(blue);
    let alpha = u16::from(alpha);
    let stride = pm_width as usize * 4;
    let data = pixmap.data_mut();
    for py in y0..y1 {
        let mut offset = py as usize * stride + x0 as usize * 4;
        for _ in x0..x1 {
            if alpha == 255 {
                data[offset] = red as u8;
                data[offset + 1] = green as u8;
                data[offset + 2] = blue as u8;
                data[offset + 3] = 255;
            } else {
                let inverse = 255 - alpha;
                data[offset] =
                    ((red * alpha / 255) + (u16::from(data[offset]) * inverse + 127) / 255) as u8;
                data[offset + 1] = ((green * alpha / 255)
                    + (u16::from(data[offset + 1]) * inverse + 127) / 255)
                    as u8;
                data[offset + 2] = ((blue * alpha / 255)
                    + (u16::from(data[offset + 2]) * inverse + 127) / 255)
                    as u8;
                data[offset + 3] =
                    (alpha + (u16::from(data[offset + 3]) * inverse + 127) / 255) as u8;
            }
            offset += 4;
        }
    }
}

fn draw_glyph(
    pixmap: &mut Pixmap,
    image: &SwashImage,
    origin_x: i32,
    baseline_y: i32,
    color: [u8; 4],
) {
    let [red, green, blue, alpha] = color;
    let left = origin_x + image.placement.left;
    let top = baseline_y - image.placement.top;
    let width = image.placement.width as i32;
    let height = image.placement.height as i32;
    if width <= 0 || height <= 0 {
        return;
    }
    let pm_width = pixmap.width() as i32;
    let pm_height = pixmap.height() as i32;
    let x0 = left.max(0);
    let y0 = top.max(0);
    let x1 = (left + width).min(pm_width);
    let y1 = (top + height).min(pm_height);
    if x0 >= x1 || y0 >= y1 {
        return;
    }

    match image.content {
        SwashContent::Mask => {
            let stride = pm_width as usize * 4;
            let data = pixmap.data_mut();
            let red = u16::from(red);
            let green = u16::from(green);
            let blue = u16::from(blue);
            let color_alpha = u16::from(alpha);
            for py in y0..y1 {
                let sy = (py - top) as usize;
                let source_row = sy * width as usize;
                let mut dst_index = py as usize * stride + x0 as usize * 4;
                for px in x0..x1 {
                    let sx = (px - left) as usize;
                    let coverage = u16::from(image.data[source_row + sx]);
                    if coverage != 0 {
                        let a = coverage * color_alpha / 255;
                        if a == 0 {
                            // Existing rounding leaves the destination intact.
                        } else if a == 255 {
                            data[dst_index] = red as u8;
                            data[dst_index + 1] = green as u8;
                            data[dst_index + 2] = blue as u8;
                            data[dst_index + 3] = 255;
                        } else {
                            let inverse = 255 - a;
                            let src_r = red * a / 255;
                            let src_g = green * a / 255;
                            let src_b = blue * a / 255;
                            data[dst_index] =
                                (src_r + (u16::from(data[dst_index]) * inverse + 127) / 255) as u8;
                            data[dst_index + 1] = (src_g
                                + (u16::from(data[dst_index + 1]) * inverse + 127) / 255)
                                as u8;
                            data[dst_index + 2] = (src_b
                                + (u16::from(data[dst_index + 2]) * inverse + 127) / 255)
                                as u8;
                            data[dst_index + 3] =
                                (a + (u16::from(data[dst_index + 3]) * inverse + 127) / 255) as u8;
                        }
                    }
                    dst_index += 4;
                }
            }
        }
        SwashContent::Color => {
            let stride = pm_width as usize * 4;
            let data = pixmap.data_mut();
            for py in y0..y1 {
                let sy = (py - top) as usize;
                let source_row = sy * width as usize;
                let mut dst_index = py as usize * stride + x0 as usize * 4;
                for px in x0..x1 {
                    let sx = (px - left) as usize;
                    let offset = (source_row + sx) * 4;
                    let src = [
                        image.data[offset],
                        image.data[offset + 1],
                        image.data[offset + 2],
                        image.data[offset + 3],
                    ];
                    if src[3] != 0 {
                        let inverse = 255 - u16::from(src[3]);
                        for channel in 0..4 {
                            data[dst_index + channel] = (u16::from(src[channel])
                                + (u16::from(data[dst_index + channel]) * inverse + 127) / 255)
                                as u8;
                        }
                    }
                    dst_index += 4;
                }
            }
        }
        SwashContent::SubpixelMask => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn static_weight_snaps_to_closest_installed_face() {
        let weights = [400, 700];
        assert_eq!(snap_weight(&weights, &[], 400), 400);
        assert_eq!(snap_weight(&weights, &[], 700), 700);
        assert_eq!(snap_weight(&weights, &[], 600), 700);
        assert_eq!(snap_weight(&weights, &[], 500), 400);
        assert_eq!(snap_weight(&weights, &[], 800), 700);
    }

    #[test]
    fn variable_weight_stays_within_axis_range() {
        let weights = [400];
        let ranges = [(100.0, 900.0)];
        assert_eq!(snap_weight(&weights, &ranges, 600), 600);
        assert_eq!(snap_weight(&weights, &ranges, 900), 900);
        assert_eq!(snap_weight(&weights, &ranges, 950), 400);
    }

    #[test]
    fn weight_axis_parser_reads_fvar_axis() {
        // Minimal SFNT wrapper containing one `fvar` table with a single
        // `wght` axis (100..900, default 400).
        let mut data = vec![0u8; 44 + 16 + 20];
        data[0..4].copy_from_slice(&[0x00, 0x01, 0x00, 0x00]);
        data[4..6].copy_from_slice(&1u16.to_be_bytes()); // numTables
        data[12..16].copy_from_slice(b"fvar");
        data[20..24].copy_from_slice(&44u32.to_be_bytes()); // table offset
        data[24..28].copy_from_slice(&36u32.to_be_bytes()); // table length
        let fvar = 44usize;
        data[fvar + 4..fvar + 6].copy_from_slice(&16u16.to_be_bytes()); // axes offset
        data[fvar + 8..fvar + 10].copy_from_slice(&1u16.to_be_bytes()); // axis count
        data[fvar + 10..fvar + 12].copy_from_slice(&20u16.to_be_bytes()); // axis size
        let axis = fvar + 16;
        data[axis..axis + 4].copy_from_slice(b"wght");
        data[axis + 4..axis + 8].copy_from_slice(&(100i32 * 65536).to_be_bytes());
        data[axis + 8..axis + 12].copy_from_slice(&(400i32 * 65536).to_be_bytes());
        data[axis + 12..axis + 16].copy_from_slice(&(900i32 * 65536).to_be_bytes());
        assert_eq!(weight_axis_range(&data, 0), Some((100.0, 900.0)));
    }
}
