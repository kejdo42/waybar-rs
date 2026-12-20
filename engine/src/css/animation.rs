//! CSS transitions and `@keyframes` animations.
//!
//! Waybar themes animate hover states (`transition: background-color .2s`)
//! and blink warnings (`animation: blink 1s steps(2, start) infinite`).
//! The cascade stores transition/animation specs on [`ComputedStyle`];
//! [`NodeAnimationState`] turns them into per-frame values.

use std::collections::HashMap;

use crate::css::color::Rgba;
use crate::css::gradient::split_top_level;
use crate::css::style::ComputedStyle;

/// CSS timing functions.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TimingFunction {
    Linear,
    Ease,
    EaseIn,
    EaseOut,
    EaseInOut,
    CubicBezier(f32, f32, f32, f32),
    Steps { count: u32, position: StepPosition },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StepPosition {
    Start,
    End,
    JumpNone,
    JumpBoth,
}

impl TimingFunction {
    pub fn parse(value: &str) -> Option<Self> {
        let value = value.trim();
        if let Some(inner) = function_body(value, "cubic-bezier") {
            let values: Vec<f32> = split_top_level(inner, ',')
                .iter()
                .filter_map(|part| part.trim().parse::<f32>().ok())
                .collect();
            return match values.as_slice() {
                [a, b, c, d] => Some(Self::CubicBezier(*a, *b, *c, *d)),
                _ => None,
            };
        }
        if let Some(inner) = function_body(value, "steps") {
            let parts = split_top_level(inner, ',');
            let count = parts.first()?.trim().parse::<u32>().ok()?;
            let position = match parts.get(1).map(|part| part.trim()) {
                Some("start" | "jump-start") => StepPosition::Start,
                Some("jump-none") => StepPosition::JumpNone,
                Some("jump-both") => StepPosition::JumpBoth,
                _ => StepPosition::End,
            };
            return Some(Self::Steps {
                count: count.max(1),
                position,
            });
        }
        Some(match value.to_ascii_lowercase().as_str() {
            "linear" => Self::Linear,
            "ease" => Self::Ease,
            "ease-in" => Self::EaseIn,
            "ease-out" => Self::EaseOut,
            "ease-in-out" => Self::EaseInOut,
            "step-start" => Self::Steps {
                count: 1,
                position: StepPosition::Start,
            },
            "step-end" => Self::Steps {
                count: 1,
                position: StepPosition::End,
            },
            _ => return None,
        })
    }

    /// Maps linear progress `0..=1` to eased progress.
    pub fn sample(self, progress: f32) -> f32 {
        let progress = progress.clamp(0.0, 1.0);
        match self {
            Self::Linear => progress,
            Self::Ease => cubic_bezier(0.25, 0.1, 0.25, 1.0, progress),
            Self::EaseIn => cubic_bezier(0.42, 0.0, 1.0, 1.0, progress),
            Self::EaseOut => cubic_bezier(0.0, 0.0, 0.58, 1.0, progress),
            Self::EaseInOut => cubic_bezier(0.42, 0.0, 0.58, 1.0, progress),
            Self::CubicBezier(a, b, c, d) => cubic_bezier(a, b, c, d, progress),
            Self::Steps { count, position } => {
                let steps = count.max(1) as f32;
                let current = (progress * steps).floor();
                let value = match position {
                    StepPosition::Start => (current + 1.0) / steps,
                    StepPosition::End => current / steps,
                    StepPosition::JumpNone => (current / (steps - 1.0).max(1.0)).min(1.0),
                    StepPosition::JumpBoth => (current + 1.0) / (steps + 1.0),
                };
                value.clamp(0.0, 1.0)
            }
        }
    }
}

fn function_body<'a>(value: &'a str, name: &str) -> Option<&'a str> {
    let rest = value.strip_prefix(name)?;
    let rest = rest.trim_start();
    rest.strip_prefix('(')?.strip_suffix(')')
}

/// Solves the cubic Bézier timing curve for `x`.
fn cubic_bezier(x1: f32, y1: f32, x2: f32, y2: f32, x: f32) -> f32 {
    if x <= 0.0 {
        return 0.0;
    }
    if x >= 1.0 {
        return 1.0;
    }
    let bezier = |t: f32, p1: f32, p2: f32| {
        let inverse = 1.0 - t;
        3.0 * inverse * inverse * t * p1 + 3.0 * inverse * t * t * p2 + t * t * t
    };
    let derivative = |t: f32, p1: f32, p2: f32| {
        let inverse = 1.0 - t;
        3.0 * inverse * inverse * p1 + 6.0 * inverse * t * (p2 - p1) + 3.0 * t * t * (1.0 - p2)
    };
    let mut t = x;
    for _ in 0..8 {
        let error = bezier(t, x1, x2) - x;
        if error.abs() < 1e-5 {
            break;
        }
        let slope = derivative(t, x1, x2);
        if slope.abs() < 1e-6 {
            break;
        }
        t -= error / slope;
        t = t.clamp(0.0, 1.0);
    }
    // A few bisection steps keep degenerate control points honest.
    let (mut low, mut high) = (0.0f32, 1.0f32);
    for _ in 0..16 {
        let value = bezier(t, x1, x2);
        if (value - x).abs() < 1e-5 {
            break;
        }
        if value < x {
            low = t;
        } else {
            high = t;
        }
        t = (low + high) / 2.0;
    }
    bezier(t, y1, y2)
}

/// Animated property names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransitionProperty {
    All,
    Opacity,
    Color,
    BackgroundColor,
    BorderColor,
    BorderTopColor,
    BorderRightColor,
    BorderBottomColor,
    BorderLeftColor,
}

impl TransitionProperty {
    pub fn parse(value: &str) -> Option<Self> {
        Some(match value.trim().to_ascii_lowercase().as_str() {
            "all" => Self::All,
            "opacity" => Self::Opacity,
            "color" | "-gtk-color" => Self::Color,
            "background" | "background-color" | "background-image" => Self::BackgroundColor,
            "border-color" | "border" => Self::BorderColor,
            "border-top-color" => Self::BorderTopColor,
            "border-right-color" => Self::BorderRightColor,
            "border-bottom-color" => Self::BorderBottomColor,
            "border-left-color" => Self::BorderLeftColor,
            _ => return None,
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Transition {
    pub property: TransitionProperty,
    pub duration: f32,
    pub delay: f32,
    pub timing: TimingFunction,
}

impl Default for Transition {
    fn default() -> Self {
        Self {
            property: TransitionProperty::All,
            duration: 0.0,
            delay: 0.0,
            timing: TimingFunction::Ease,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Normal,
    Reverse,
    Alternate,
    AlternateReverse,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FillMode {
    None,
    Forwards,
    Backwards,
    Both,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlayState {
    Running,
    Paused,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AnimationSpec {
    pub name: String,
    pub duration: f32,
    pub delay: f32,
    pub iterations: f32,
    pub direction: Direction,
    pub fill: FillMode,
    pub play_state: PlayState,
    pub timing: TimingFunction,
}

impl Default for AnimationSpec {
    fn default() -> Self {
        Self {
            name: String::new(),
            duration: 0.0,
            delay: 0.0,
            iterations: 1.0,
            direction: Direction::Normal,
            fill: FillMode::None,
            play_state: PlayState::Running,
            timing: TimingFunction::Ease,
        }
    }
}

/// The subset of properties transitions and keyframes interpolate.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct AnimatableValues {
    pub opacity: Option<f32>,
    pub color: Option<Rgba>,
    pub background_color: Option<Rgba>,
    /// Per-side border colors in top/right/bottom/left order.
    pub border_colors: [Option<Rgba>; 4],
}

impl AnimatableValues {
    pub fn from_style(style: &ComputedStyle) -> Self {
        Self {
            opacity: Some(style.opacity),
            color: Some(style.color),
            background_color: Some(style.background_color),
            border_colors: [
                Some(style.border_side_color(0)),
                Some(style.border_side_color(1)),
                Some(style.border_side_color(2)),
                Some(style.border_side_color(3)),
            ],
        }
    }

    pub fn of(style: &ComputedStyle, property: TransitionProperty) -> Self {
        let side_values = |side: usize| {
            let mut colors = [None; 4];
            colors[side] = Some(style.border_side_color(side));
            colors
        };
        match property {
            TransitionProperty::All => Self::from_style(style),
            TransitionProperty::Opacity => Self {
                opacity: Some(style.opacity),
                ..Default::default()
            },
            TransitionProperty::Color => Self {
                color: Some(style.color),
                ..Default::default()
            },
            TransitionProperty::BackgroundColor => Self {
                background_color: Some(style.background_color),
                ..Default::default()
            },
            TransitionProperty::BorderColor => Self {
                border_colors: [
                    Some(style.border_side_color(0)),
                    Some(style.border_side_color(1)),
                    Some(style.border_side_color(2)),
                    Some(style.border_side_color(3)),
                ],
                ..Default::default()
            },
            TransitionProperty::BorderTopColor => Self {
                border_colors: side_values(0),
                ..Default::default()
            },
            TransitionProperty::BorderRightColor => Self {
                border_colors: side_values(1),
                ..Default::default()
            },
            TransitionProperty::BorderBottomColor => Self {
                border_colors: side_values(2),
                ..Default::default()
            },
            TransitionProperty::BorderLeftColor => Self {
                border_colors: side_values(3),
                ..Default::default()
            },
        }
    }

    /// Applies every value that is present.
    pub fn apply_to(self, style: &mut ComputedStyle) {
        if let Some(opacity) = self.opacity {
            style.opacity = opacity.clamp(0.0, 1.0);
        }
        if let Some(color) = self.color {
            style.color = color;
        }
        if let Some(color) = self.background_color {
            style.background_color = color;
        }
        for (side, color) in self.border_colors.into_iter().enumerate() {
            if let Some(color) = color {
                style.border_colors[side] = color;
                style.border_current[side] = false;
                style.border_color = color;
            }
        }
    }

    fn mix(from: Self, to: Self, factor: f32) -> Self {
        let lerp = |a: f32, b: f32| a * (1.0 - factor) + b * factor;
        let mix_side = |side: usize| {
            mix_option(from.border_colors[side], to.border_colors[side], |a, b| {
                a.mix(b, factor)
            })
        };
        Self {
            opacity: mix_option(from.opacity, to.opacity, lerp),
            color: mix_option(from.color, to.color, |a, b| a.mix(b, factor)),
            background_color: mix_option(from.background_color, to.background_color, |a, b| {
                a.mix(b, factor)
            }),
            border_colors: [mix_side(0), mix_side(1), mix_side(2), mix_side(3)],
        }
    }

    fn fill_missing(&mut self, base: Self) {
        self.opacity = self.opacity.or(base.opacity);
        self.color = self.color.or(base.color);
        self.background_color = self.background_color.or(base.background_color);
        for side in 0..4 {
            self.border_colors[side] = self.border_colors[side].or(base.border_colors[side]);
        }
    }

    fn union(from: Self, to: Self) -> Self {
        Self {
            opacity: from.opacity.or(to.opacity),
            color: from.color.or(to.color),
            background_color: from.background_color.or(to.background_color),
            border_colors: [
                from.border_colors[0].or(to.border_colors[0]),
                from.border_colors[1].or(to.border_colors[1]),
                from.border_colors[2].or(to.border_colors[2]),
                from.border_colors[3].or(to.border_colors[3]),
            ],
        }
    }
}

fn mix_option<T>(a: Option<T>, b: Option<T>, mix: impl Fn(T, T) -> T) -> Option<T> {
    match (a, b) {
        (Some(a), Some(b)) => Some(mix(a, b)),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    }
}

/// One keyframe block (`from`, `to` or a percentage offset).
#[derive(Clone, Debug, PartialEq)]
pub struct KeyframeBlock {
    pub offset: f32,
    pub values: AnimatableValues,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Keyframes {
    pub name: String,
    pub blocks: Vec<KeyframeBlock>,
}

impl Keyframes {
    pub fn insert(&mut self, offset: f32, values: AnimatableValues) {
        self.blocks.push(KeyframeBlock { offset, values });
        self.blocks.sort_by(|a, b| a.offset.total_cmp(&b.offset));
    }

    pub fn sample(&self, offset: f32) -> AnimatableValues {
        sample_blocks(&self.blocks, offset)
    }

    /// Samples with CSS's implicit keyframe behavior: a missing 0% or 100%
    /// block (or a property omitted from those blocks) uses the element's
    /// underlying computed value instead of collapsing to one endpoint.
    pub fn sample_from(&self, offset: f32, base: AnimatableValues) -> AnimatableValues {
        // Only properties mentioned by at least one keyframe block belong to
        // this animation. Implicit edge blocks must not inject the base values
        // for unrelated properties, otherwise sampling one animation would
        // clobber transitions and other animations on the same element.
        let defines_opacity = self.blocks.iter().any(|b| b.values.opacity.is_some());
        let defines_color = self.blocks.iter().any(|b| b.values.color.is_some());
        let defines_background = self
            .blocks
            .iter()
            .any(|b| b.values.background_color.is_some());
        let defines_border = [0usize, 1, 2, 3].map(|side| {
            self.blocks
                .iter()
                .any(|b| b.values.border_colors[side].is_some())
        });
        let filtered_base = AnimatableValues {
            opacity: defines_opacity.then_some(base.opacity).flatten(),
            color: defines_color.then_some(base.color).flatten(),
            background_color: defines_background
                .then_some(base.background_color)
                .flatten(),
            border_colors: [
                defines_border[0].then_some(base.border_colors[0]).flatten(),
                defines_border[1].then_some(base.border_colors[1]).flatten(),
                defines_border[2].then_some(base.border_colors[2]).flatten(),
                defines_border[3].then_some(base.border_colors[3]).flatten(),
            ],
        };
        let mut blocks = self.blocks.clone();
        for edge in [0.0f32, 1.0] {
            if let Some(block) = blocks.iter_mut().find(|block| block.offset == edge) {
                block.values.fill_missing(filtered_base);
            } else {
                blocks.push(KeyframeBlock {
                    offset: edge,
                    values: filtered_base,
                });
            }
        }
        blocks.sort_by(|a, b| a.offset.total_cmp(&b.offset));
        sample_blocks(&blocks, offset)
    }
}

fn sample_blocks(blocks: &[KeyframeBlock], offset: f32) -> AnimatableValues {
    if blocks.is_empty() {
        return AnimatableValues::default();
    }
    AnimatableValues {
        opacity: sample_scalar(blocks, offset, |values| values.opacity),
        color: sample_color(blocks, offset, |values| values.color),
        background_color: sample_color(blocks, offset, |values| values.background_color),
        border_colors: [
            sample_color(blocks, offset, |values| values.border_colors[0]),
            sample_color(blocks, offset, |values| values.border_colors[1]),
            sample_color(blocks, offset, |values| values.border_colors[2]),
            sample_color(blocks, offset, |values| values.border_colors[3]),
        ],
    }
}

fn sample_scalar(
    blocks: &[KeyframeBlock],
    offset: f32,
    get: impl Fn(&AnimatableValues) -> Option<f32>,
) -> Option<f32> {
    let (previous, next) = surrounding(blocks, offset, &get)?;
    match (previous, next) {
        (Some((a_offset, a)), Some((b_offset, b))) if b_offset > a_offset => {
            let factor = (offset - a_offset) / (b_offset - a_offset);
            Some(a * (1.0 - factor) + b * factor)
        }
        (Some((_, a)), _) => Some(a),
        (_, Some((_, b))) => Some(b),
        _ => None,
    }
}

fn sample_color(
    blocks: &[KeyframeBlock],
    offset: f32,
    get: impl Fn(&AnimatableValues) -> Option<Rgba>,
) -> Option<Rgba> {
    let (previous, next) = surrounding(blocks, offset, &get)?;
    match (previous, next) {
        (Some((a_offset, a)), Some((b_offset, b))) if b_offset > a_offset => {
            let factor = (offset - a_offset) / (b_offset - a_offset);
            Some(a.mix(b, factor))
        }
        (Some((_, a)), _) => Some(a),
        (_, Some((_, b))) => Some(b),
        _ => None,
    }
}

/// Nearest blocks at or before/after `offset` that define the property.
fn surrounding<T>(
    blocks: &[KeyframeBlock],
    offset: f32,
    get: &impl Fn(&AnimatableValues) -> Option<T>,
) -> Option<(Option<(f32, T)>, Option<(f32, T)>)> {
    let mut previous = None;
    let mut next = None;
    for block in blocks {
        if let Some(value) = get(&block.values) {
            if block.offset <= offset {
                previous = Some((block.offset, value));
            } else if next.is_none() {
                next = Some((block.offset, value));
            }
        }
    }
    if previous.is_none() && next.is_none() {
        None
    } else {
        Some((previous, next))
    }
}

/// Parsed `@keyframes` rules keyed by animation name.
#[derive(Clone, Debug, Default)]
pub struct KeyframesSet {
    map: HashMap<String, Keyframes>,
}

impl KeyframesSet {
    pub fn insert(&mut self, keyframes: Keyframes) {
        self.map.insert(keyframes.name.clone(), keyframes);
    }

    pub fn get(&self, name: &str) -> Option<&Keyframes> {
        self.map.get(name)
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    /// Parses the body of one `@keyframes name { … }` rule.
    pub fn parse_body(name: &str, body: &str) -> Option<Keyframes> {
        let mut keyframes = Keyframes {
            name: name.to_string(),
            blocks: Vec::new(),
        };
        let mut rest = body;
        while let Some(open) = rest.find('{') {
            let selector = rest[..open].trim();
            let Some(close) = rest[open..].find('}').map(|index| index + open) else {
                break;
            };
            let declarations = &rest[open + 1..close];
            let values = parse_animatable(declarations);
            for part in selector.split(',') {
                if let Some(offset) = parse_offset(part.trim()) {
                    keyframes.insert(offset, values);
                }
            }
            rest = &rest[close + 1..];
        }
        (!keyframes.blocks.is_empty()).then_some(keyframes)
    }
}

fn parse_offset(value: &str) -> Option<f32> {
    match value.to_ascii_lowercase().as_str() {
        "from" => Some(0.0),
        "to" => Some(1.0),
        other => other
            .strip_suffix('%')
            .and_then(|percent| percent.trim().parse::<f32>().ok())
            .map(|percent| (percent / 100.0).clamp(0.0, 1.0)),
    }
}

fn parse_animatable(declarations: &str) -> AnimatableValues {
    let mut values = AnimatableValues::default();
    for declaration in crate::css::style::parse_declarations(declarations) {
        let name = declaration.name;
        let value = declaration.value;
        let side_index = match name.as_str() {
            "border-top-color" => Some(0),
            "border-right-color" => Some(1),
            "border-bottom-color" => Some(2),
            "border-left-color" => Some(3),
            _ => None,
        };
        if let Some(side) = side_index {
            if let Some(color) = crate::css::color::parse_color(&value) {
                values.border_colors[side] = Some(color);
            }
            continue;
        }
        match name.as_str() {
            "opacity" => {
                let parsed = value
                    .trim()
                    .strip_suffix('%')
                    .and_then(|p| p.trim().parse::<f32>().ok())
                    .map(|p| p / 100.0)
                    .or_else(|| value.trim().parse::<f32>().ok());
                if let Some(opacity) = parsed {
                    values.opacity = Some(opacity.clamp(0.0, 1.0));
                }
            }
            "color" => {
                if let Some(color) = crate::css::color::parse_color(&value) {
                    values.color = Some(color);
                }
            }
            "background-color" | "background" => {
                if let Some(color) = crate::css::color::parse_color(&value) {
                    values.background_color = Some(color);
                }
            }
            "border-color" | "border" => {
                if let Some(color) = crate::css::color::parse_color(&value) {
                    values.border_colors = [Some(color); 4];
                }
            }
            _ => {}
        }
    }
    values
}

/// Parses a `transition` shorthand value.
pub fn parse_transitions(value: &str) -> Vec<Transition> {
    if value.trim().eq_ignore_ascii_case("none") {
        return Vec::new();
    }
    split_top_level(value, ',')
        .into_iter()
        .filter_map(|part| {
            let tokens = split_tokens(part);
            if tokens.is_empty() {
                return None;
            }
            let mut transition = Transition::default();
            let mut times = 0;
            for token in tokens {
                if let Some(time) = parse_time(token) {
                    if times == 0 {
                        transition.duration = time;
                    } else if times == 1 {
                        transition.delay = time;
                    }
                    times += 1;
                } else if let Some(timing) = TimingFunction::parse(token) {
                    transition.timing = timing;
                } else if let Some(property) = TransitionProperty::parse(token) {
                    transition.property = property;
                }
            }
            Some(transition)
        })
        .collect()
}

/// Parses an `animation` shorthand value.
pub fn parse_animations(value: &str) -> Vec<AnimationSpec> {
    if value.trim().eq_ignore_ascii_case("none") {
        return Vec::new();
    }
    split_top_level(value, ',')
        .into_iter()
        .filter_map(|part| {
            let tokens = split_tokens(part);
            if tokens.is_empty() {
                return None;
            }
            let mut spec = AnimationSpec::default();
            let mut times = 0;
            for token in tokens {
                if let Some(time) = parse_time(token) {
                    if times == 0 {
                        spec.duration = time;
                    } else if times == 1 {
                        spec.delay = time;
                    }
                    times += 1;
                    continue;
                }
                if let Some(timing) = TimingFunction::parse(token) {
                    spec.timing = timing;
                    continue;
                }
                let lower = token.to_ascii_lowercase();
                match lower.as_str() {
                    "infinite" => spec.iterations = f32::INFINITY,
                    "normal" => spec.direction = Direction::Normal,
                    "reverse" => spec.direction = Direction::Reverse,
                    "alternate" => spec.direction = Direction::Alternate,
                    "alternate-reverse" => spec.direction = Direction::AlternateReverse,
                    "none" => spec.fill = FillMode::None,
                    "forwards" => spec.fill = FillMode::Forwards,
                    "backwards" => spec.fill = FillMode::Backwards,
                    "both" => spec.fill = FillMode::Both,
                    "running" => spec.play_state = PlayState::Running,
                    "paused" => spec.play_state = PlayState::Paused,
                    other => {
                        if let Ok(iterations) = other.parse::<f32>() {
                            spec.iterations = iterations;
                        } else {
                            spec.name = token.to_string();
                        }
                    }
                }
            }
            (!spec.name.is_empty()).then_some(spec)
        })
        .collect()
}

fn split_tokens(value: &str) -> Vec<&str> {
    let mut tokens = Vec::new();
    let mut depth = 0i32;
    let mut start = 0usize;
    for (index, ch) in value.char_indices() {
        match ch {
            '(' => depth += 1,
            ')' => depth -= 1,
            ch if ch.is_whitespace() && depth == 0 => {
                if start < index {
                    tokens.push(value[start..index].trim());
                }
                start = index + ch.len_utf8();
            }
            _ => {}
        }
    }
    if start < value.len() {
        tokens.push(value[start..].trim());
    }
    tokens.retain(|token| !token.is_empty());
    tokens
}

pub fn parse_time(value: &str) -> Option<f32> {
    let value = value.trim();
    if let Some(ms) = value.strip_suffix("ms") {
        return ms.trim().parse::<f32>().ok().map(|ms| ms / 1000.0);
    }
    if let Some(seconds) = value.strip_suffix('s') {
        return seconds.trim().parse::<f32>().ok();
    }
    None
}

/// Applies a `transition-*` longhand to an existing list, padding with
/// defaults as CSS does for the comma-separated forms.
pub fn apply_transition_longhand(transitions: &mut Vec<Transition>, name: &str, value: &str) {
    let parts = split_top_level(value, ',');
    match name {
        "transition-property" => {
            for (index, part) in parts.iter().enumerate() {
                let Some(property) = TransitionProperty::parse(part) else {
                    continue;
                };
                if index >= transitions.len() {
                    transitions.push(Transition {
                        property,
                        ..Transition::default()
                    });
                } else {
                    transitions[index].property = property;
                }
            }
        }
        "transition-duration" | "transition-delay" => {
            if transitions.is_empty() {
                transitions.push(Transition::default());
            }
            for (index, part) in parts.iter().enumerate() {
                if index >= transitions.len() {
                    transitions.push(Transition::default());
                }
                if let Some(time) = parse_time(part) {
                    if name == "transition-duration" {
                        transitions[index].duration = time;
                    } else {
                        transitions[index].delay = time;
                    }
                }
            }
        }
        "transition-timing-function" => {
            if transitions.is_empty() {
                transitions.push(Transition::default());
            }
            for (index, part) in parts.iter().enumerate() {
                if index >= transitions.len() {
                    transitions.push(Transition::default());
                }
                if let Some(timing) = TimingFunction::parse(part) {
                    transitions[index].timing = timing;
                }
            }
        }
        _ => {}
    }
}

/// Applies an `animation-*` longhand to an existing list.
pub fn apply_animation_longhand(animations: &mut Vec<AnimationSpec>, name: &str, value: &str) {
    let parts = split_top_level(value, ',');
    if name == "animation-name" {
        for (index, part) in parts.iter().enumerate() {
            let name = part.trim().to_string();
            if index >= animations.len() {
                animations.push(AnimationSpec {
                    name,
                    ..AnimationSpec::default()
                });
            } else {
                animations[index].name = name;
            }
        }
        return;
    }
    if animations.is_empty() {
        animations.push(AnimationSpec::default());
    }
    for (index, part) in parts.iter().enumerate() {
        if index >= animations.len() {
            animations.push(AnimationSpec::default());
        }
        let spec = &mut animations[index];
        let part = part.trim();
        match name {
            "animation-duration" | "animation-delay" => {
                if let Some(time) = parse_time(part) {
                    if name == "animation-duration" {
                        spec.duration = time;
                    } else {
                        spec.delay = time;
                    }
                }
            }
            "animation-iteration-count" => {
                spec.iterations = if part.eq_ignore_ascii_case("infinite") {
                    f32::INFINITY
                } else {
                    part.parse::<f32>().unwrap_or(1.0)
                };
            }
            "animation-timing-function" => {
                if let Some(timing) = TimingFunction::parse(part) {
                    spec.timing = timing;
                }
            }
            "animation-direction" => {
                spec.direction = match part.to_ascii_lowercase().as_str() {
                    "reverse" => Direction::Reverse,
                    "alternate" => Direction::Alternate,
                    "alternate-reverse" => Direction::AlternateReverse,
                    _ => Direction::Normal,
                };
            }
            "animation-fill-mode" => {
                spec.fill = match part.to_ascii_lowercase().as_str() {
                    "forwards" => FillMode::Forwards,
                    "backwards" => FillMode::Backwards,
                    "both" => FillMode::Both,
                    _ => FillMode::None,
                };
            }
            "animation-play-state" => {
                spec.play_state = if part.eq_ignore_ascii_case("paused") {
                    PlayState::Paused
                } else {
                    PlayState::Running
                };
            }
            _ => {}
        }
    }
}

#[derive(Clone, Debug)]
struct ActiveTransition {
    property: TransitionProperty,
    from: AnimatableValues,
    to: AnimatableValues,
    start: f64,
    duration: f32,
    delay: f32,
    timing: TimingFunction,
}

/// Per-node animation and transition runtime.
#[derive(Clone, Debug, Default)]
pub struct NodeAnimationState {
    initialized: bool,
    base: ComputedStyle,
    animated: ComputedStyle,
    transitions: Vec<ActiveTransition>,
    animation_starts: HashMap<String, f64>,
}

impl NodeAnimationState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn animated(&self) -> &ComputedStyle {
        &self.animated
    }

    /// Recomputes the animated style for `now` (seconds, monotonic).
    pub fn update(&mut self, computed: &ComputedStyle, keyframes: &KeyframesSet, now: f64) {
        if !self.initialized {
            self.initialized = true;
            self.base = computed.clone();
            self.animated = computed.clone();
            for spec in &computed.animations {
                self.animation_starts
                    .entry(spec.name.clone())
                    .or_insert(now);
            }
            return;
        }

        // Start transitions for properties whose cascade target changed.
        for rule in &computed.transitions {
            let target = AnimatableValues::of(computed, rule.property);
            let previous = AnimatableValues::of(&self.base, rule.property);
            if target == previous {
                continue;
            }
            let from = AnimatableValues::of(&self.animated, rule.property);
            if let Some(active) = self
                .transitions
                .iter_mut()
                .find(|active| active.property == rule.property)
            {
                active.from = from;
                active.to = target;
                active.start = now;
                active.duration = rule.duration;
                active.delay = rule.delay;
                active.timing = rule.timing;
            } else {
                self.transitions.push(ActiveTransition {
                    property: rule.property,
                    from,
                    to: target,
                    start: now,
                    duration: rule.duration,
                    delay: rule.delay,
                    timing: rule.timing,
                });
            }
        }

        self.base = computed.clone();
        let mut animated = computed.clone();

        // Transitions override the cascade target while they run.
        let mut finished = Vec::new();
        for (index, active) in self.transitions.iter().enumerate() {
            let elapsed = now - active.start - f64::from(active.delay);
            if elapsed < 0.0 {
                AnimatableValues::union(active.from, active.to).apply_to(&mut animated);
                continue;
            }
            let progress = if active.duration > 0.0 {
                (elapsed / f64::from(active.duration)) as f32
            } else {
                1.0
            };
            if progress >= 1.0 {
                active.to.apply_to(&mut animated);
                finished.push(index);
            } else {
                let eased = active.timing.sample(progress);
                AnimatableValues::mix(active.from, active.to, eased).apply_to(&mut animated);
            }
        }
        for index in finished.into_iter().rev() {
            self.transitions.remove(index);
        }

        // Animations have higher priority than transitions.
        for spec in &computed.animations {
            let start = *self
                .animation_starts
                .entry(spec.name.clone())
                .or_insert(now);
            if spec.play_state == PlayState::Paused {
                continue;
            }
            let Some(keyframes) = keyframes.get(&spec.name) else {
                continue;
            };
            let elapsed = now - start - f64::from(spec.delay);
            if elapsed < 0.0 {
                if matches!(spec.fill, FillMode::Backwards | FillMode::Both) {
                    keyframes
                        .sample_from(0.0, AnimatableValues::from_style(computed))
                        .apply_to(&mut animated);
                }
                continue;
            }
            let duration = f64::from(spec.duration.max(0.0));
            let iteration = if duration > 0.0 {
                elapsed / duration
            } else {
                f64::from(spec.iterations)
            };
            if iteration >= f64::from(spec.iterations) {
                if matches!(spec.fill, FillMode::Forwards | FillMode::Both) {
                    let end = end_progress(spec);
                    keyframes
                        .sample_from(end, AnimatableValues::from_style(computed))
                        .apply_to(&mut animated);
                }
                continue;
            }
            let count = if duration > 0.0 {
                iteration.floor() as u32
            } else {
                0
            };
            let mut progress = if duration > 0.0 {
                (iteration - f64::from(count)) as f32
            } else {
                1.0
            };
            progress = apply_direction(spec.direction, progress, count);
            let eased = spec.timing.sample(progress);
            keyframes
                .sample_from(eased, AnimatableValues::from_style(computed))
                .apply_to(&mut animated);
        }

        self.animated = animated;
    }

    /// Whether the next frame can change: running transitions or animations.
    pub fn needs_frame(&self, keyframes: &KeyframesSet, now: f64) -> bool {
        if !self.transitions.is_empty() {
            return true;
        }
        self.animated.animations.iter().any(|spec| {
            if spec.play_state == PlayState::Paused {
                return false;
            }
            let Some(keyframes) = keyframes.get(&spec.name) else {
                return false;
            };
            if keyframes.blocks.is_empty() {
                return false;
            }
            if spec.iterations.is_infinite() {
                return true;
            }
            let start = self
                .animation_starts
                .get(&spec.name)
                .copied()
                .unwrap_or(now);
            now - start - f64::from(spec.delay)
                < f64::from(spec.duration.max(0.0)) * f64::from(spec.iterations)
        })
    }
}

fn end_progress(spec: &AnimationSpec) -> f32 {
    let iterations = spec.iterations.max(1.0);
    let full = iterations.floor();
    let fractional = iterations - full;
    if fractional > 0.0 {
        return apply_direction(spec.direction, fractional, full as u32);
    }
    let last_iteration = (full as u32).saturating_sub(1);
    apply_direction(spec.direction, 1.0, last_iteration)
}

fn apply_direction(direction: Direction, progress: f32, iteration: u32) -> f32 {
    match direction {
        Direction::Normal => progress,
        Direction::Reverse => 1.0 - progress,
        Direction::Alternate => {
            if iteration.is_multiple_of(2) {
                progress
            } else {
                1.0 - progress
            }
        }
        Direction::AlternateReverse => {
            if iteration.is_multiple_of(2) {
                1.0 - progress
            } else {
                progress
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::css::color::Rgba;

    #[test]
    fn timing_ease_is_monotonic() {
        let timing = TimingFunction::parse("ease").unwrap();
        let mut previous = -1.0;
        for step in 0..=10 {
            let value = timing.sample(step as f32 / 10.0);
            assert!(value >= previous - 1e-6);
            previous = value;
        }
        assert!((timing.sample(0.0)).abs() < 1e-6);
        assert!((timing.sample(1.0) - 1.0).abs() < 1e-6);
    }

    #[test]
    fn steps_timing() {
        let timing = TimingFunction::parse("steps(4, end)").unwrap();
        assert_eq!(timing.sample(0.0), 0.0);
        assert_eq!(timing.sample(0.3), 0.25);
        assert_eq!(timing.sample(0.99), 0.75);
        let jump = TimingFunction::parse("steps(2, start)").unwrap();
        assert_eq!(jump.sample(0.1), 0.5);
    }

    #[test]
    fn transitions_shorthand() {
        let transitions = parse_transitions("background-color 200ms ease-in 50ms, opacity 0.15s");
        assert_eq!(transitions.len(), 2);
        assert_eq!(transitions[0].property, TransitionProperty::BackgroundColor);
        assert!((transitions[0].duration - 0.2).abs() < 1e-6);
        assert!((transitions[0].delay - 0.05).abs() < 1e-6);
        assert_eq!(transitions[0].timing, TimingFunction::EaseIn);
        assert_eq!(transitions[1].property, TransitionProperty::Opacity);
        assert!((transitions[1].duration - 0.15).abs() < 1e-6);
    }

    #[test]
    fn longhand_order_does_not_wipe_other_fields() {
        let mut transitions = vec![];
        apply_transition_longhand(&mut transitions, "transition-duration", "0.2s");
        apply_transition_longhand(
            &mut transitions,
            "transition-property",
            "opacity, background-color",
        );
        assert_eq!(transitions.len(), 2);
        assert_eq!(transitions[0].duration, 0.2);
        assert_eq!(transitions[0].property, TransitionProperty::Opacity);
        let mut animations = vec![];
        apply_animation_longhand(&mut animations, "animation-duration", "2s");
        apply_animation_longhand(&mut animations, "animation-name", "blink");
        assert_eq!(animations[0].name, "blink");
        assert_eq!(animations[0].duration, 2.0);
    }

    #[test]
    fn alternate_reverse_end_progress_and_filtered_sampling() {
        let mut spec = AnimationSpec::default();
        spec.direction = Direction::AlternateReverse;
        spec.iterations = 1.0;
        assert_eq!(end_progress(&spec), 0.0);
        spec.iterations = 2.0;
        assert_eq!(end_progress(&spec), 1.0);
        spec.direction = Direction::Alternate;
        spec.iterations = 1.0;
        assert_eq!(end_progress(&spec), 1.0);
        spec.iterations = 2.0;
        assert_eq!(end_progress(&spec), 0.0);

        let mut keyframes = Keyframes {
            name: "fade".into(),
            blocks: vec![],
        };
        let mut values = AnimatableValues::default();
        values.opacity = Some(0.0);
        keyframes.insert(0.0, values);
        let mut values = AnimatableValues::default();
        values.opacity = Some(1.0);
        keyframes.insert(1.0, values);
        let mut style = ComputedStyle::default();
        style.color = Rgba::from_rgba8(1, 2, 3, 255);
        let sampled = keyframes.sample_from(0.5, AnimatableValues::from_style(&style));
        assert_eq!(sampled.opacity, Some(0.5));
        assert!(sampled.color.is_none());
        assert!(sampled.background_color.is_none());
        assert!(sampled.border_colors.iter().all(Option::is_none));
    }

    #[test]
    fn animation_shorthand() {
        let animations = parse_animations("blink 1s steps(2, start) infinite alternate both");
        assert_eq!(animations.len(), 1);
        let spec = &animations[0];
        assert_eq!(spec.name, "blink");
        assert_eq!(spec.duration, 1.0);
        assert!(spec.iterations.is_infinite());
        assert_eq!(spec.direction, Direction::Alternate);
        assert_eq!(spec.fill, FillMode::Both);
        assert_eq!(
            spec.timing,
            TimingFunction::Steps {
                count: 2,
                position: StepPosition::Start
            }
        );
    }

    #[test]
    fn keyframes_parse_and_sample() {
        let keyframes = KeyframesSet::parse_body(
            "blink",
            "from { background-color: #ff0000; } 50% { background-color: #000000; } to { background-color: #ff0000; }",
        )
        .unwrap();
        assert_eq!(keyframes.blocks.len(), 3);
        let at_start = keyframes.sample(0.0).background_color.unwrap();
        assert_eq!(at_start.to_rgba8(), [255, 0, 0, 255]);
        let middle = keyframes.sample(0.25).background_color.unwrap();
        assert_eq!(middle.to_rgba8(), [128, 0, 0, 255]);
        let at_half = keyframes.sample(0.5).background_color.unwrap();
        assert_eq!(at_half.to_rgba8(), [0, 0, 0, 255]);
    }

    #[test]
    fn interpolate_missing_properties() {
        let mut keyframes = Keyframes::default();
        keyframes.insert(
            0.0,
            AnimatableValues {
                opacity: Some(0.0),
                ..Default::default()
            },
        );
        keyframes.insert(
            1.0,
            AnimatableValues {
                opacity: Some(1.0),
                ..Default::default()
            },
        );
        assert_eq!(keyframes.sample(0.5).opacity, Some(0.5));
        assert!(keyframes.sample(0.5).color.is_none());
    }

    #[test]
    fn transition_runs_from_old_to_new_value() {
        let keyframes = KeyframesSet::default();
        let mut state = NodeAnimationState::new();
        let mut style = ComputedStyle::default();
        style.background_color = Rgba::from_rgba8(0, 0, 0, 255);
        style.transitions = parse_transitions("background-color 1s linear");
        state.update(&style, &keyframes, 0.0);
        assert_eq!(state.animated().background_color.to_rgba8(), [0, 0, 0, 255]);

        style.background_color = Rgba::from_rgba8(255, 255, 255, 255);
        state.update(&style, &keyframes, 0.0);
        state.update(&style, &keyframes, 0.5);
        let half = state.animated().background_color.to_rgba8();
        assert_eq!(half, [128, 128, 128, 255]);
        state.update(&style, &keyframes, 1.0);
        assert_eq!(
            state.animated().background_color.to_rgba8(),
            [255, 255, 255, 255]
        );
        assert!(!state.needs_frame(&keyframes, 1.0));
    }

    #[test]
    fn keyframe_animation_blinks() {
        let mut keyframes = KeyframesSet::default();
        keyframes.insert(Keyframes {
            name: "blink".to_string(),
            blocks: vec![
                KeyframeBlock {
                    offset: 0.0,
                    values: AnimatableValues {
                        background_color: Some(Rgba::from_rgba8(255, 0, 0, 255)),
                        ..Default::default()
                    },
                },
                KeyframeBlock {
                    offset: 1.0,
                    values: AnimatableValues {
                        background_color: Some(Rgba::from_rgba8(0, 0, 0, 255)),
                        ..Default::default()
                    },
                },
            ],
        });
        let mut style = ComputedStyle::default();
        style.animations = parse_animations("blink 1s linear infinite");
        let mut state = NodeAnimationState::new();
        state.update(&style, &keyframes, 0.0);
        state.update(&style, &keyframes, 0.5);
        assert_eq!(
            state.animated().background_color.to_rgba8(),
            [128, 0, 0, 255]
        );
        assert!(state.needs_frame(&keyframes, 0.5));
    }

    #[test]
    fn partial_keyframes_use_underlying_base_value() {
        let mut keyframes = Keyframes {
            name: "fade".to_string(),
            blocks: Vec::new(),
        };
        let mut to = AnimatableValues::default();
        to.opacity = Some(0.0);
        keyframes.insert(1.0, to);
        let mut base = AnimatableValues::default();
        base.opacity = Some(1.0);
        let start = keyframes.sample_from(0.0, base);
        assert_eq!(start.opacity, Some(1.0));
        let mid = keyframes.sample_from(0.5, base);
        assert!((mid.opacity.unwrap() - 0.5).abs() < 1e-4);
        assert_eq!(keyframes.sample_from(1.0, base).opacity, Some(0.0));
    }

    #[test]
    fn bottom_border_color_transition_property_parses() {
        let transitions = parse_transitions("border-bottom-color 0.3s ease-out");
        assert_eq!(transitions.len(), 1);
        assert_eq!(
            transitions[0].property,
            TransitionProperty::BorderBottomColor
        );
        let mut style = ComputedStyle::default();
        style.border_colors[2] = Rgba::from_rgba8(10, 20, 30, 255);
        let values = AnimatableValues::of(&style, TransitionProperty::BorderBottomColor);
        assert!(values.border_colors[2].is_some());
        assert!(values.border_colors[0].is_none());
    }
}
