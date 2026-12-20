// format.hpp — runtime format engine.
//
// C++ Waybar passes format strings that are only known at runtime to
// `fmt::format`. Rust's `format!` requires literals, so this module reproduces
// the subset used by Waybar: positional/named args, alignment/fill, sign,
// `#`, zero padding, width, precision, `d/x/X/o/b/f/e/g/s/%`, chrono
// `{:%H:%M}` specs, and the custom `pow_format` formatter.

use std::collections::BTreeMap;

use chrono::{DateTime, FixedOffset};

#[derive(Clone, Debug)]
pub struct PowFormat {
    pub val: i64,
    pub unit: String,
    pub binary: bool,
    pub skip_decimal: bool,
    pub min_pow_for_decimal: i32,
}

impl PowFormat {
    pub fn new(val: i64, unit: impl Into<String>) -> Self {
        Self {
            val,
            unit: unit.into(),
            binary: false,
            skip_decimal: false,
            min_pow_for_decimal: 0,
        }
    }

    pub fn binary(mut self, v: bool) -> Self {
        self.binary = v;
        self
    }

    pub fn skip_decimal(mut self, v: bool) -> Self {
        self.skip_decimal = v;
        self
    }

    pub fn min_pow_for_decimal(mut self, v: i32) -> Self {
        self.min_pow_for_decimal = v;
        self
    }
}

#[derive(Clone, Debug)]
pub enum Arg {
    Str(String),
    Int(i64),
    UInt(u64),
    Float(f64),
    Bool(bool),
    Chrono(DateTime<FixedOffset>, Option<String>),
    /// A duration in seconds, formatted with `%H:%M:%S`-style specs.
    Seconds(i64),
    Pow(PowFormat),
}

impl From<&str> for Arg {
    fn from(v: &str) -> Self {
        Arg::Str(v.to_string())
    }
}
impl From<String> for Arg {
    fn from(v: String) -> Self {
        Arg::Str(v)
    }
}
impl From<&String> for Arg {
    fn from(v: &String) -> Self {
        Arg::Str(v.clone())
    }
}
impl From<i32> for Arg {
    fn from(v: i32) -> Self {
        Arg::Int(v as i64)
    }
}
impl From<u16> for Arg {
    fn from(v: u16) -> Self {
        Arg::Int(i64::from(v))
    }
}
impl From<i16> for Arg {
    fn from(v: i16) -> Self {
        Arg::Int(i64::from(v))
    }
}
impl From<u8> for Arg {
    fn from(v: u8) -> Self {
        Arg::Int(i64::from(v))
    }
}
impl From<i64> for Arg {
    fn from(v: i64) -> Self {
        Arg::Int(v)
    }
}
impl From<u32> for Arg {
    fn from(v: u32) -> Self {
        Arg::UInt(v as u64)
    }
}
impl From<u64> for Arg {
    fn from(v: u64) -> Self {
        Arg::UInt(v)
    }
}
impl From<usize> for Arg {
    fn from(v: usize) -> Self {
        Arg::UInt(v as u64)
    }
}
impl From<f32> for Arg {
    fn from(v: f32) -> Self {
        // C++ `fmt` formats a `float` using its shortest round-trip decimal
        // representation. Widening to `f64` first would expose the binary
        // expansion (`3.14f32` -> `3.140000104904175`), so round-trip through
        // the shortest `f32` string before storing the value.
        let shortest = v.to_string();
        Arg::Float(shortest.parse::<f64>().unwrap_or(f64::from(v)))
    }
}
impl From<f64> for Arg {
    fn from(v: f64) -> Self {
        Arg::Float(v)
    }
}
impl From<bool> for Arg {
    fn from(v: bool) -> Self {
        Arg::Bool(v)
    }
}
impl From<DateTime<FixedOffset>> for Arg {
    fn from(v: DateTime<FixedOffset>) -> Self {
        Arg::Chrono(v, None)
    }
}

impl Arg {
    /// Chrono argument with an explicit `%Z` timezone abbreviation (the
    /// `FixedOffset` fallback would render a numeric offset like `+09:00`).
    pub fn chrono_with_abbreviation(
        dt: DateTime<FixedOffset>,
        abbreviation: Option<String>,
    ) -> Self {
        Arg::Chrono(dt, abbreviation)
    }
}
impl From<PowFormat> for Arg {
    fn from(v: PowFormat) -> Self {
        Arg::Pow(v)
    }
}

#[derive(Default, Clone)]
pub struct ArgStore {
    /// All arguments in call order. fmt's automatic and numeric indexing count
    /// every argument, named ones included.
    ordered: Vec<Arg>,
    named: BTreeMap<String, Arg>,
}

impl ArgStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add<K: Into<String>, V: Into<Arg>>(&mut self, key: K, value: V) -> &mut Self {
        let value = value.into();
        self.ordered.push(value.clone());
        self.named.insert(key.into(), value);
        self
    }

    pub fn push<V: Into<Arg>>(&mut self, value: V) -> &mut Self {
        self.ordered.push(value.into());
        self
    }

    fn resolve(&self, name: &str, auto: &mut usize) -> Option<&Arg> {
        if name.is_empty() {
            let idx = *auto;
            *auto += 1;
            return self.ordered.get(idx);
        }
        if name.chars().all(|c| c.is_ascii_digit()) {
            let idx: usize = name.parse().ok()?;
            return self.ordered.get(idx);
        }
        self.named.get(name)
    }
}

/// Render `template` with `args`. Missing arguments log a warning and render as
/// an empty string, matching Waybar's non-fatal formatting behaviour.
pub fn format(template: &str, args: &ArgStore) -> String {
    let chars: Vec<char> = template.chars().collect();
    let mut out = String::with_capacity(template.len() + 16);
    let mut i = 0usize;
    let mut auto = 0usize;

    while i < chars.len() {
        match chars[i] {
            '{' if i + 1 < chars.len() && chars[i + 1] == '{' => {
                out.push('{');
                i += 2;
            }
            '}' if i + 1 < chars.len() && chars[i + 1] == '}' => {
                out.push('}');
                i += 2;
            }
            '{' => {
                let mut end = i + 1;
                while end < chars.len() && chars[end] != '}' {
                    end += 1;
                }
                if end >= chars.len() {
                    out.push('{');
                    i += 1;
                    continue;
                }
                let content: String = chars[i + 1..end].iter().collect();
                let (name, spec) = match content.split_once(':') {
                    Some((n, s)) => (n, s),
                    None => (content.as_str(), ""),
                };
                let mut resolved = args.resolve(name, &mut auto);
                // Chrono specs (`{:%H:%M}`, `{:%Y-%m-%d}`) all format the
                // single current-time argument; configs often repeat several
                // placeholders in one format/tooltip string.
                if resolved.is_none() && name.is_empty() && !spec.is_empty() {
                    resolved = args
                        .ordered
                        .iter()
                        .find(|arg| matches!(arg, Arg::Chrono(..)));
                }
                match resolved {
                    Some(arg) => out.push_str(&format_arg(arg, spec)),
                    None => log::warn!("format: missing argument '{}'", name),
                }
                i = end + 1;
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    out
}

#[derive(Default)]
struct Spec {
    fill: char,
    align: Option<char>,
    sign: Option<char>,
    alternate: bool,
    zero: bool,
    width: Option<usize>,
    precision: Option<usize>,
    ty: Option<char>,
}

fn parse_spec(spec: &str) -> Spec {
    let chars: Vec<char> = spec.chars().collect();
    let mut out = Spec {
        fill: ' ',
        ..Default::default()
    };
    let mut i = 0usize;

    if chars.len() >= 2 && matches!(chars[1], '<' | '>' | '^') {
        out.fill = chars[0];
        out.align = Some(chars[1]);
        i = 2;
    } else if !chars.is_empty() && matches!(chars[0], '<' | '>' | '^') {
        out.align = Some(chars[0]);
        i = 1;
    }

    if i < chars.len() && matches!(chars[i], '+' | '-' | ' ') {
        out.sign = Some(chars[i]);
        i += 1;
    }
    if i < chars.len() && chars[i] == '#' {
        out.alternate = true;
        i += 1;
    }
    if i < chars.len() && chars[i] == '0' {
        out.zero = true;
        i += 1;
    }

    let mut width = String::new();
    while i < chars.len() && chars[i].is_ascii_digit() {
        width.push(chars[i]);
        i += 1;
    }
    if !width.is_empty() {
        out.width = width.parse().ok();
    }

    if i < chars.len() && chars[i] == '.' {
        i += 1;
        let mut prec = String::new();
        while i < chars.len() && chars[i].is_ascii_digit() {
            prec.push(chars[i]);
            i += 1;
        }
        out.precision = Some(prec.parse().unwrap_or(0));
    }

    if i < chars.len() {
        out.ty = Some(chars[i]);
    }
    out
}

fn format_arg(arg: &Arg, spec: &str) -> String {
    if let Arg::Pow(p) = arg {
        return format_pow(p, spec);
    }

    // Chrono specs contain '%'; `L` selects the locale in fmt.
    if spec.contains('%') {
        let locale = spec.starts_with('L');
        let fmt = if locale { &spec[1..] } else { spec };
        return match arg {
            Arg::Chrono(dt, abbreviation) => {
                // `unstable-locales` is enabled; locale selection is handled by
                // the clock module (it knows the configured locale).
                let _ = locale;
                match abbreviation.as_deref() {
                    Some(abbr) if !abbr.is_empty() => {
                        format_chrono_with_abbreviation(dt, fmt, abbr)
                    }
                    _ => crate::util::date::format_safe(dt, fmt),
                }
            }
            Arg::Seconds(secs) => format_seconds(*secs, fmt),
            _ => format_plain(arg, &parse_spec(spec)),
        };
    }

    format_plain(arg, &parse_spec(spec))
}

/// Formats a chrono spec, substituting `%Z` with the IANA abbreviation
/// instead of chrono's numeric `FixedOffset` representation.
fn format_chrono_with_abbreviation(dt: &DateTime<FixedOffset>, fmt: &str, abbr: &str) -> String {
    if !fmt.contains("%Z") {
        return crate::util::date::format_safe(dt, fmt);
    }
    let bytes = fmt.as_bytes();
    let mut out = String::new();
    let mut chunk_start = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 1 < bytes.len() {
                if bytes[i + 1] == b'Z' {
                    if chunk_start < i {
                        out.push_str(&crate::util::date::format_safe(dt, &fmt[chunk_start..i]));
                    }
                    out.push_str(abbr);
                    i += 2;
                    chunk_start = i;
                    continue;
                }
                i += 2;
                continue;
            }
            break;
        }
        i += 1;
    }
    if chunk_start < fmt.len() {
        out.push_str(&crate::util::date::format_safe(dt, &fmt[chunk_start..]));
    }
    out
}

fn format_seconds(total: i64, fmt: &str) -> String {
    let neg = total < 0;
    let t = total.abs();
    let h = t / 3600;
    let m = (t % 3600) / 60;
    let s = t % 60;
    let mut out = fmt
        .replace("%H", &format!("{h:02}"))
        .replace("%M", &format!("{m:02}"))
        .replace("%S", &format!("{s:02}"));
    if neg {
        out.insert(0, '-');
    }
    out
}

fn add_sign(value: String, negative: bool, spec: &Spec) -> String {
    match spec.sign {
        Some('+') if !negative => format!("+{value}"),
        Some(' ') if !negative => format!(" {value}"),
        _ => value,
    }
}

fn format_plain(arg: &Arg, spec: &Spec) -> String {
    match arg {
        Arg::Str(s) => {
            let mut value = s.clone();
            if let Some(p) = spec.precision {
                value = value.chars().take(p).collect();
            }
            pad(&value, spec, false)
        }
        Arg::Bool(b) => pad(if *b { "true" } else { "false" }, spec, false),
        Arg::Int(v) => format_signed(*v, spec),
        Arg::UInt(v) => format_unsigned(*v, spec),
        Arg::Float(v) => format_float(*v, spec),
        Arg::Seconds(s) => format!("{s}s"),
        Arg::Chrono(dt, _) => dt.format("%Y-%m-%d %H:%M:%S").to_string(),
        Arg::Pow(_) => String::new(),
    }
}

fn format_signed(v: i64, spec: &Spec) -> String {
    let negative = v < 0;
    let mag = v.unsigned_abs();
    let ty = spec.ty.unwrap_or('d');
    let body = match ty {
        'x' => {
            if spec.alternate {
                format!("0x{mag:x}")
            } else {
                format!("{mag:x}")
            }
        }
        'X' => {
            if spec.alternate {
                format!("0X{mag:X}")
            } else {
                format!("{mag:X}")
            }
        }
        'o' => {
            if spec.alternate {
                format!("0o{mag:o}")
            } else {
                format!("{mag:o}")
            }
        }
        'b' => {
            if spec.alternate {
                format!("0b{mag:b}")
            } else {
                format!("{mag:b}")
            }
        }
        _ => mag.to_string(),
    };
    let body = if negative {
        format!("-{body}")
    } else {
        add_sign(body, false, spec)
    };
    pad_numeric(body, spec)
}

fn format_unsigned(v: u64, spec: &Spec) -> String {
    let ty = spec.ty.unwrap_or('d');
    let body = match ty {
        'x' => {
            if spec.alternate {
                format!("0x{v:x}")
            } else {
                format!("{v:x}")
            }
        }
        'X' => {
            if spec.alternate {
                format!("0X{v:X}")
            } else {
                format!("{v:X}")
            }
        }
        'o' => {
            if spec.alternate {
                format!("0o{v:o}")
            } else {
                format!("{v:o}")
            }
        }
        'b' => {
            if spec.alternate {
                format!("0b{v:b}")
            } else {
                format!("{v:b}")
            }
        }
        _ => v.to_string(),
    };
    let body = add_sign(body, false, spec);
    pad_numeric(body, spec)
}

fn format_float(v: f64, spec: &Spec) -> String {
    let negative = v.is_sign_negative() && v != 0.0;
    let abs = v.abs();
    let p = spec.precision;
    let ty = spec.ty;

    let body = match ty {
        Some('f') => format!("{:.*}", p.unwrap_or(6), abs),
        Some('e') => format!("{:.*e}", p.unwrap_or(6), abs),
        Some('E') => format!("{:.*E}", p.unwrap_or(6), abs),
        Some('g') | Some('G') => format_general(abs, p.unwrap_or(6), ty == Some('G')),
        Some('%') => format!("{:.*}%", p.unwrap_or(0), abs * 100.0),
        _ => match p {
            Some(p) => format_general_trim(abs, p),
            None => {
                let s = format!("{abs}");
                s
            }
        },
    };
    let body = if negative {
        format!("-{body}")
    } else {
        add_sign(body, false, spec)
    };
    pad_numeric(body, spec)
}

fn format_general(v: f64, precision: usize, upper: bool) -> String {
    if v == 0.0 {
        return "0".to_string();
    }
    let precision = precision.max(1);
    let exp = v.abs().log10().floor() as i32;
    if exp < -4 || exp >= precision as i32 {
        let mut s = format!("{:.*e}", precision - 1, v);
        if !upper {
            s = s.to_lowercase();
        }
        s
    } else {
        let decimals = (precision as i32 - 1 - exp).max(0) as usize;
        let s = format!("{:.*}", decimals, v);
        trim_float(&s)
    }
}

fn format_general_trim(v: f64, precision: usize) -> String {
    let s = format!("{:.*}", precision, v);
    trim_float(&s)
}

fn trim_float(s: &str) -> String {
    if s.contains('.') {
        let t = s.trim_end_matches('0').trim_end_matches('.');
        t.to_string()
    } else {
        s.to_string()
    }
}

fn pad_numeric(value: String, spec: &Spec) -> String {
    let width = spec.width.unwrap_or(0);
    let len = value.chars().count();
    if len >= width {
        return value;
    }
    let fill = if spec.zero && spec.align.is_none() {
        // Zero padding goes after the sign/base prefix.
        let mut split = 0usize;
        let b = value.as_bytes();
        if !b.is_empty() && (b[0] == b'-' || b[0] == b'+' || b[0] == b' ') {
            split = 1;
        }
        if b.len() >= split + 2
            && b[split] == b'0'
            && matches!(b[split + 1], b'x' | b'X' | b'o' | b'b')
        {
            split += 2;
        }
        return format!(
            "{}{}{}",
            &value[..split],
            "0".repeat(width - len),
            &value[split..]
        );
    } else {
        spec.fill
    };
    let n = width - len;
    match spec.align.unwrap_or('>') {
        '<' => format!("{value}{}", fill.to_string().repeat(n)),
        '^' => {
            let left = n / 2;
            let right = n - left;
            format!(
                "{}{}{}",
                fill.to_string().repeat(left),
                value,
                fill.to_string().repeat(right)
            )
        }
        _ => format!("{}{}", fill.to_string().repeat(n), value),
    }
}

fn pad(value: &str, spec: &Spec, numeric: bool) -> String {
    let width = spec.width.unwrap_or(0);
    let len = value.chars().count();
    if len >= width {
        return value.to_string();
    }
    let n = width - len;
    let fill = spec.fill;
    match spec.align.unwrap_or(if numeric { '>' } else { '<' }) {
        '>' => format!("{}{}", fill.to_string().repeat(n), value),
        '^' => {
            let left = n / 2;
            let right = n - left;
            format!(
                "{}{}{}",
                fill.to_string().repeat(left),
                value,
                fill.to_string().repeat(right)
            )
        }
        _ => format!("{}{}", value, fill.to_string().repeat(n)),
    }
}

// ---------------------------------------------------------------------------
// pow_format (include/util/format.hpp)
// ---------------------------------------------------------------------------

struct PowSpec {
    align: Option<char>,
    width: usize,
    scale: Option<char>,
    unit_pref: Option<char>,
    base_pref: Option<char>,
    force_int: bool,
}

fn parse_pow_spec(spec: &str) -> PowSpec {
    let chars: Vec<char> = spec.chars().collect();
    let mut i = 0usize;
    let mut out = PowSpec {
        align: None,
        width: 0,
        scale: None,
        unit_pref: None,
        base_pref: None,
        force_int: false,
    };
    if i < chars.len() && chars[i] == ':' {
        i += 1;
    }
    if i < chars.len() && matches!(chars[i], '>' | '<' | '=') {
        out.align = Some(chars[i]);
        i += 1;
    }
    while i < chars.len() {
        let c = chars[i];
        match c {
            '#' | 'k' | 'M' | 'G' | 'T' | 'P' => out.scale = Some(c),
            'u' | 'U' => out.unit_pref = Some(c),
            'b' | 'B' => out.base_pref = Some(c),
            'i' => out.force_int = true,
            '0'..='9' => {
                out.width = out.width * 10 + (c as u8 - b'0') as usize;
            }
            _ => break,
        }
        i += 1;
    }
    out
}

fn format_pow(p: &PowFormat, spec: &str) -> String {
    const UNITS: [&str; 6] = ["", "k", "M", "G", "T", "P"];
    const MAX_POW: usize = 5;
    let ps = parse_pow_spec(spec);

    let binary = match ps.base_pref {
        Some('B') => true,
        Some('b') => false,
        _ => p.binary,
    };
    let base: f64 = if binary { 1024.0 } else { 1000.0 };
    let mut div: i64 = 1;
    let mut pow = 0usize;
    let mut fraction = p.val as f64;
    if let Some(scale) = ps.scale {
        pow = match scale {
            'k' => 1,
            'M' => 2,
            'G' => 3,
            'T' => 4,
            'P' => 5,
            _ => 0,
        }
        .min(MAX_POW);
        for _ in 0..pow {
            div *= base as i64;
        }
        fraction /= div as f64;
    } else {
        while pow < MAX_POW && fraction / base >= 1.0 {
            fraction /= base;
            div *= base as i64;
            pow += 1;
        }
    }

    let precision = if ps.force_int {
        0
    } else if p.skip_decimal && (p.val % div == 0) {
        0
    } else {
        1
    };
    let precision = if !ps.force_int && ps.scale.is_none() && (pow as i32) < p.min_pow_for_decimal {
        0
    } else {
        precision
    };

    let hide_unit = ps.unit_pref == Some('u') || (ps.unit_pref.is_none() && ps.scale.is_some());
    let prefix = if ps.scale.is_some() {
        String::new()
    } else {
        format!("{}{}", UNITS[pow], if binary && pow > 0 { "i" } else { "" })
    };
    let unit = if hide_unit {
        String::new()
    } else {
        p.unit.clone()
    };

    let number_width =
        3 + precision + if precision != 0 { 1 } else { 0 } + if binary { 1 } else { 0 };
    let prefix_col = if ps.scale.is_some() {
        0
    } else {
        1 + if binary { 1 } else { 0 }
    };
    let max_width = number_width + prefix_col + unit.chars().count();

    let mut number = format!("{:.*}", precision, fraction);
    let fixed_num = ps.scale.is_some() && ps.width > 0;
    if fixed_num && number.chars().count() > ps.width {
        number = "#".repeat(ps.width);
    }
    let padding = if ps.scale.is_none() && pow == 0 {
        if binary {
            "  "
        } else {
            " "
        }
    } else {
        ""
    };

    match ps.align {
        Some('=') => {
            let w = if fixed_num { ps.width } else { number_width };
            format!("{:<width$}{}{}{}", number, padding, prefix, unit, width = w)
        }
        Some('>') => {
            let body = if fixed_num {
                format!("{:>width$}", number, width = ps.width)
            } else {
                number
            };
            let body = format!("{body}{prefix}{unit}");
            format!("{:>width$}", body, width = max_width)
        }
        Some('<') => {
            let body = if fixed_num {
                format!("{:<width$}", number, width = ps.width)
            } else {
                number
            };
            let body = format!("{body}{prefix}{unit}");
            format!("{:<width$}", body, width = max_width)
        }
        _ => {
            let body = if fixed_num {
                format!("{:>width$}", number, width = ps.width)
            } else {
                number
            };
            format!("{body}{prefix}{unit}")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone as _;

    #[test]
    fn chrono_abbreviation_replaces_percent_z() {
        let dt = FixedOffset::east_opt(9 * 3600)
            .expect("offset")
            .with_ymd_and_hms(2026, 7, 15, 12, 34, 0)
            .single()
            .expect("datetime");
        let mut args = ArgStore::new();
        args.push(Arg::chrono_with_abbreviation(dt, Some("JST".to_string())));
        assert_eq!(format("{:%H:%M %Z}", &args), "12:34 JST");
        assert_eq!(format("{:%%Z %Z}", &args), "%Z JST");
        // Without an abbreviation the fixed offset remains numeric.
        let args = {
            let mut args = ArgStore::new();
            args.push(dt);
            args
        };
        assert_eq!(format("{:%H:%M %Z}", &args), "12:34 +09:00");
    }

    #[test]
    fn f32_arguments_use_shortest_decimal_representation() {
        let mut args = ArgStore::new();
        args.add("used", 1.1f32);
        args.add("spec", 1.1f32);
        assert_eq!(format("{used} {spec:.1f}", &args), "1.1 1.1");
    }

    #[test]
    fn chrono_seconds_specs_and_bare_duration() {
        let mut args = ArgStore::new();
        args.add("t", Arg::Seconds(83));
        args.add("long", Arg::Seconds(3723));
        assert_eq!(
            format("{t} {t:%M:%S} {long:%H:%M:%S}", &args),
            "83s 01:23 01:02:03"
        );
    }

    #[test]
    fn multiple_chrono_placeholders_reuse_time_argument() {
        let dt = chrono::FixedOffset::east_opt(0)
            .unwrap()
            .with_ymd_and_hms(2026, 12, 18, 9, 5, 0)
            .unwrap();
        let mut args = ArgStore::new();
        args.push(Arg::chrono_with_abbreviation(dt, Some("UTC".to_string())));
        assert_eq!(
            format("A {:%H:%M} B {:%Y-%m-%d} C", &args),
            "A 09:05 B 2026-12-18 C"
        );
    }
}
