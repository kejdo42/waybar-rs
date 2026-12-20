//! RGBA color parsing and the GTK CSS color functions.
//!
//! GTK extends CSS with `alpha()`, `shade()`, `lighter()`, `darker()` and
//! `mix()`. `shade` operates in HSL and multiplies lightness; `alpha`
//! multiplies the alpha channel; `mix` interpolates RGBA linearly.

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rgba {
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
}

impl Rgba {
    pub const TRANSPARENT: Self = Self {
        r: 0.0,
        g: 0.0,
        b: 0.0,
        a: 0.0,
    };
    pub const BLACK: Self = Self {
        r: 0.0,
        g: 0.0,
        b: 0.0,
        a: 1.0,
    };
    pub const WHITE: Self = Self {
        r: 1.0,
        g: 1.0,
        b: 1.0,
        a: 1.0,
    };

    pub fn new(r: f32, g: f32, b: f32, a: f32) -> Self {
        Self {
            r: r.clamp(0.0, 1.0),
            g: g.clamp(0.0, 1.0),
            b: b.clamp(0.0, 1.0),
            a: a.clamp(0.0, 1.0),
        }
    }

    pub fn from_rgba8(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self::new(
            f32::from(r) / 255.0,
            f32::from(g) / 255.0,
            f32::from(b) / 255.0,
            f32::from(a) / 255.0,
        )
    }

    pub fn to_rgba8(self) -> [u8; 4] {
        [
            (self.r * 255.0).round() as u8,
            (self.g * 255.0).round() as u8,
            (self.b * 255.0).round() as u8,
            (self.a * 255.0).round() as u8,
        ]
    }

    /// `alpha(color, factor)`.
    pub fn alpha(self, factor: f32) -> Self {
        Self::new(self.r, self.g, self.b, (self.a * factor).clamp(0.0, 1.0))
    }

    /// `shade(color, factor)` via HSL lightness.
    pub fn shade(self, factor: f32) -> Self {
        let (h, s, l) = rgb_to_hsl(self.r, self.g, self.b);
        let (r, g, b) = hsl_to_rgb(h, s, (l * factor).clamp(0.0, 1.0));
        Self::new(r, g, b, self.a)
    }

    pub fn lighter(self) -> Self {
        self.shade(1.3)
    }

    pub fn darker(self) -> Self {
        self.shade(0.7)
    }

    /// `mix(color1, color2, factor)`: `factor` is the weight of `color2`.
    pub fn mix(self, other: Self, factor: f32) -> Self {
        let factor = factor.clamp(0.0, 1.0);
        let lerp = |a: f32, b: f32| a * (1.0 - factor) + b * factor;
        Self::new(
            lerp(self.r, other.r),
            lerp(self.g, other.g),
            lerp(self.b, other.b),
            lerp(self.a, other.a),
        )
    }

    pub fn to_css(self) -> String {
        let [r, g, b, a] = self.to_rgba8();
        if a == 255 {
            format!("#{r:02x}{g:02x}{b:02x}")
        } else {
            let alpha = (f64::from(a) / 255.0 * 1000.0).round() / 1000.0;
            format!("rgba({r}, {g}, {b}, {alpha})")
        }
    }
}

impl Default for Rgba {
    fn default() -> Self {
        Self::BLACK
    }
}

pub fn rgb_to_hsl(r: f32, g: f32, b: f32) -> (f32, f32, f32) {
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let l = (max + min) / 2.0;
    if (max - min).abs() < f32::EPSILON {
        return (0.0, 0.0, l);
    }
    let d = max - min;
    let s = if l > 0.5 {
        d / (2.0 - max - min)
    } else {
        d / (max + min)
    };
    let h = if (max - r).abs() < f32::EPSILON {
        ((g - b) / d).rem_euclid(6.0)
    } else if (max - g).abs() < f32::EPSILON {
        (b - r) / d + 2.0
    } else {
        (r - g) / d + 4.0
    };
    (h / 6.0 * 360.0, s, l)
}

pub fn hsl_to_rgb(h: f32, s: f32, l: f32) -> (f32, f32, f32) {
    if s <= 0.0 {
        return (l, l, l);
    }
    let h = h.rem_euclid(360.0) / 360.0;
    let q = if l < 0.5 {
        l * (1.0 + s)
    } else {
        l + s - l * s
    };
    let p = 2.0 * l - q;
    let hue = |mut t: f32| {
        t = t.rem_euclid(1.0);
        if t < 1.0 / 6.0 {
            p + (q - p) * 6.0 * t
        } else if t < 0.5 {
            q
        } else if t < 2.0 / 3.0 {
            p + (q - p) * (2.0 / 3.0 - t) * 6.0
        } else {
            p
        }
    };
    (hue(h + 1.0 / 3.0), hue(h), hue(h - 1.0 / 3.0))
}

/// Parses a CSS/GTK color. Supports hex, `rgb()/rgba()`, `hsl()/hsla()`,
/// `transparent` and the common CSS named colors.
pub fn parse_color(input: &str) -> Option<Rgba> {
    let input = input.trim();
    if input.is_empty() {
        return None;
    }
    if let Some(hex) = input.strip_prefix('#') {
        return parse_hex(hex);
    }
    let lower = input.to_ascii_lowercase();
    if lower == "transparent" {
        return Some(Rgba::TRANSPARENT);
    }
    if let Some(inner) = color_function_args(&lower, &["rgba", "rgb"]) {
        let parts: Vec<&str> = inner.split(',').map(str::trim).collect();
        if parts.len() < 3 {
            return None;
        }
        let channel = |part: &str| -> Option<f32> {
            if let Some(percent) = part.strip_suffix('%') {
                percent.trim().parse::<f32>().ok().map(|v| v / 100.0)
            } else {
                part.parse::<f32>().ok().map(|v| v / 255.0)
            }
        };
        let alpha = if parts.len() > 3 {
            let part = parts[3];
            if let Some(percent) = part.strip_suffix('%') {
                percent.trim().parse::<f32>().ok().map(|v| v / 100.0)
            } else {
                part.parse::<f32>().ok()
            }
        } else {
            Some(1.0)
        }?;
        return Some(Rgba::new(
            channel(parts[0])?,
            channel(parts[1])?,
            channel(parts[2])?,
            alpha,
        ));
    }
    if let Some(inner) = color_function_args(&lower, &["hsla", "hsl"]) {
        let parts: Vec<&str> = inner.split(',').map(str::trim).collect();
        if parts.len() < 3 {
            return None;
        }
        let hue = parts[0].parse::<f32>().ok()?;
        let sat = parts[1].strip_suffix('%')?.parse::<f32>().ok()? / 100.0;
        let light = parts[2].strip_suffix('%')?.parse::<f32>().ok()? / 100.0;
        let alpha = if parts.len() > 3 {
            parts[3].parse::<f32>().ok()?
        } else {
            1.0
        };
        let (r, g, b) = hsl_to_rgb(hue, sat, light);
        return Some(Rgba::new(r, g, b, alpha));
    }
    named_color(&lower)
}

/// Extracts the argument text of a CSS color function, allowing whitespace
/// between the function name and `(` (`alpha (@fg, .5)` / `rgba (0,0,0,.5)`).
fn color_function_args<'a>(lower: &'a str, names: &[&str]) -> Option<&'a str> {
    for name in names {
        if let Some(rest) = lower.strip_prefix(name) {
            let rest = rest.trim_start();
            if let Some(inner) = rest.strip_prefix('(') {
                return inner.strip_suffix(')');
            }
        }
    }
    None
}

fn parse_hex(hex: &str) -> Option<Rgba> {
    let digits: Vec<u8> = hex
        .chars()
        .map(|c| c.to_digit(16).map(|d| d as u8))
        .collect::<Option<_>>()?;
    let (r, g, b, a) = match digits.as_slice() {
        [r, g, b] => (r * 17, g * 17, b * 17, 255),
        [r, g, b, a] => (r * 17, g * 17, b * 17, a * 17),
        [r1, r2, g1, g2, b1, b2] => (r1 * 16 + r2, g1 * 16 + g2, b1 * 16 + b2, 255),
        [r1, r2, g1, g2, b1, b2, a1, a2] => {
            (r1 * 16 + r2, g1 * 16 + g2, b1 * 16 + b2, a1 * 16 + a2)
        }
        _ => return None,
    };
    Some(Rgba::from_rgba8(r, g, b, a))
}

fn named_color(name: &str) -> Option<Rgba> {
    let (r, g, b, a) = match name {
        "black" => (0, 0, 0, 255),
        "white" => (255, 255, 255, 255),
        "red" => (255, 0, 0, 255),
        "green" => (0, 128, 0, 255),
        "lime" => (0, 255, 0, 255),
        "blue" => (0, 0, 255, 255),
        "yellow" => (255, 255, 0, 255),
        "cyan" | "aqua" => (0, 255, 255, 255),
        "magenta" | "fuchsia" => (255, 0, 255, 255),
        "gray" | "grey" => (128, 128, 128, 255),
        "silver" => (192, 192, 192, 255),
        "maroon" => (128, 0, 0, 255),
        "olive" => (128, 128, 0, 255),
        "purple" => (128, 0, 128, 255),
        "teal" => (0, 128, 128, 255),
        "navy" => (0, 0, 128, 255),
        "orange" => (255, 165, 0, 255),
        "pink" => (255, 192, 203, 255),
        "brown" => (165, 42, 42, 255),
        "gold" => (255, 215, 0, 255),
        "violet" => (238, 130, 238, 255),
        "indigo" => (75, 0, 130, 255),
        "crimson" => (220, 20, 60, 255),
        "tomato" => (255, 99, 71, 255),
        "salmon" => (250, 128, 114, 255),
        "khaki" => (240, 230, 140, 255),
        "beige" => (245, 245, 220, 255),
        "ivory" => (255, 255, 240, 255),
        "lavender" => (230, 230, 250, 255),
        "skyblue" => (135, 206, 235, 255),
        "steelblue" => (70, 130, 180, 255),
        "royalblue" => (65, 105, 225, 255),
        "dodgerblue" => (30, 144, 255, 255),
        "forestgreen" => (34, 139, 34, 255),
        "seagreen" => (46, 139, 87, 255),
        "darkgray" | "darkgrey" => (169, 169, 169, 255),
        "lightgray" | "lightgrey" => (211, 211, 211, 255),
        "darkred" => (139, 0, 0, 255),
        "darkblue" => (0, 0, 139, 255),
        "darkgreen" => (0, 100, 0, 255),
        "lightblue" => (173, 216, 230, 255),
        "lightgreen" => (144, 238, 144, 255),
        "whitesmoke" => (245, 245, 245, 255),
        "gainsboro" => (220, 220, 220, 255),
        "wheat" => (245, 222, 179, 255),
        "yellowgreen" => (154, 205, 50, 255),
        "dimgrey" | "dimgray" => (105, 105, 105, 255),
        "aliceblue" => (240, 248, 255, 255),
        "lightcyan" => (224, 255, 255, 255),
        "lightyellow" => (255, 255, 224, 255),
        "mistyrose" => (255, 228, 225, 255),
        "honeydew" => (240, 255, 240, 255),
        "azure" => (240, 255, 255, 255),
        "bisque" => (255, 228, 196, 255),
        "cornsilk" => (255, 248, 220, 255),
        "lemonchiffon" => (255, 250, 205, 255),
        "oldlace" => (253, 245, 230, 255),
        "papayawhip" => (255, 239, 213, 255),
        "peachpuff" => (255, 218, 185, 255),
        "seashell" => (255, 245, 238, 255),
        "snow" => (255, 250, 250, 255),
        "slategray" | "slategrey" => (112, 128, 144, 255),
        "darkslategray" | "darkslategrey" => (47, 79, 79, 255),
        "midnightblue" => (25, 25, 112, 255),
        "darkorange" => (255, 140, 0, 255),
        "darkviolet" => (148, 0, 211, 255),
        "mediumpurple" => (147, 112, 219, 255),
        "cornflowerblue" => (100, 149, 237, 255),
        "turquoise" => (64, 224, 208, 255),
        "orchid" => (218, 112, 214, 255),
        "plum" => (221, 160, 221, 255),
        "tan" => (210, 180, 140, 255),
        "peru" => (205, 133, 63, 255),
        "chocolate" => (210, 105, 30, 255),
        "firebrick" => (178, 34, 34, 255),
        "limegreen" => (50, 205, 50, 255),
        "mediumseagreen" => (60, 179, 113, 255),
        "mediumspringgreen" => (0, 250, 154, 255),
        "aquamarine" => (127, 255, 212, 255),
        "paleturquoise" => (175, 238, 238, 255),
        "powderblue" => (176, 224, 230, 255),
        "lightsteelblue" => (176, 196, 222, 255),
        "thistle" => (216, 191, 216, 255),
        "palevioletred" => (219, 112, 147, 255),
        "hotpink" => (255, 105, 180, 255),
        "deeppink" => (255, 20, 147, 255),
        _ => return None,
    };
    Some(Rgba::from_rgba8(r, g, b, a))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn approx(a: Rgba, b: Rgba) {
        let close = |x: f32, y: f32| (x - y).abs() < 0.01;
        assert!(
            close(a.r, b.r) && close(a.g, b.g) && close(a.b, b.b) && close(a.a, b.a),
            "{a:?} != {b:?}"
        );
    }

    #[test]
    fn whitespace_before_parens_and_more_named_colors() {
        approx(
            parse_color("rgba (255, 0, 0, 0.5)").unwrap(),
            Rgba::new(1.0, 0.0, 0.0, 0.5),
        );
        assert_eq!(
            parse_color("wheat").unwrap().to_rgba8(),
            [245, 222, 179, 255]
        );
        assert_eq!(
            parse_color("yellowgreen").unwrap().to_rgba8(),
            [154, 205, 50, 255]
        );
        assert_eq!(
            parse_color("aliceblue").unwrap().to_rgba8(),
            [240, 248, 255, 255]
        );
    }

    #[test]
    fn parse_hex_forms() {
        approx(parse_color("#f00").unwrap(), Rgba::new(1.0, 0.0, 0.0, 1.0));
        approx(
            parse_color("#ff000080").unwrap(),
            Rgba::new(1.0, 0.0, 0.0, 128.0 / 255.0),
        );
        approx(
            parse_color("#00ff00").unwrap(),
            Rgba::new(0.0, 1.0, 0.0, 1.0),
        );
        assert!(parse_color("#12345").is_none());
    }

    #[test]
    fn parse_functions_and_names() {
        approx(
            parse_color("rgb(255, 0, 0)").unwrap(),
            Rgba::new(1.0, 0.0, 0.0, 1.0),
        );
        approx(
            parse_color("rgba(0, 0, 0, 0.5)").unwrap(),
            Rgba::new(0.0, 0.0, 0.0, 0.5),
        );
        approx(
            parse_color("hsl(0, 100%, 50%)").unwrap(),
            Rgba::new(1.0, 0.0, 0.0, 1.0),
        );
        approx(parse_color("red").unwrap(), Rgba::new(1.0, 0.0, 0.0, 1.0));
        assert_eq!(parse_color("transparent").unwrap(), Rgba::TRANSPARENT);
        assert!(parse_color("not-a-color").is_none());
    }

    #[test]
    fn gtk_color_functions() {
        let half = Rgba::new(1.0, 0.0, 0.0, 0.5);
        approx(half.alpha(0.5), Rgba::new(1.0, 0.0, 0.0, 0.25));
        approx(Rgba::WHITE.shade(0.5), Rgba::new(0.5, 0.5, 0.5, 1.0));
        approx(
            Rgba::new(0.5, 0.5, 0.5, 1.0).lighter(),
            Rgba::new(0.65, 0.65, 0.65, 1.0),
        );
        approx(
            Rgba::new(0.5, 0.5, 0.5, 1.0).darker(),
            Rgba::new(0.35, 0.35, 0.35, 1.0),
        );
        approx(
            Rgba::BLACK.mix(Rgba::WHITE, 0.5),
            Rgba::new(0.5, 0.5, 0.5, 1.0),
        );
    }

    #[test]
    fn css_roundtrip() {
        assert_eq!(parse_color("#ff0000").unwrap().to_css(), "#ff0000");
        assert_eq!(
            parse_color("rgba(255, 0, 0, 0.5)").unwrap().to_css(),
            "rgba(255, 0, 0, 0.502)"
        );
    }
}
