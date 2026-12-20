// date.hpp — date formatting helpers.
//
// Upstream strips `{:L` and `}` before handing the spec to date/fmt. The
// chrono-based port uses the same cleaning so clock format strings are
// interchangeable.

use chrono::format::StrftimeItems;
use chrono::{DateTime, FixedOffset, TimeZone};

/// Normalizes GNU/`date`-style specifiers that chrono's strftime parser does
/// not understand. `%Ez` is the RFC3339 colon-separated numeric offset
/// (equivalent to chrono's `%:z`); POSIX `E`/`O` locale modifiers are
/// accepted by upstream's date formatting and are stripped here because the
/// C/English locale output matches the unmodified specifier.
fn normalize_spec(spec: &str) -> String {
    let mut out = String::with_capacity(spec.len() + 4);
    let mut chars = spec.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '%' {
            out.push(ch);
            continue;
        }
        let Some(&next) = chars.peek() else {
            out.push('%');
            break;
        };
        match next {
            '%' => {
                out.push_str("%%");
                chars.next();
            }
            'E' => {
                chars.next();
                if chars.peek() == Some(&'z') {
                    chars.next();
                    out.push_str("%:z");
                } else if chars.peek().is_some() {
                    out.push('%');
                } else {
                    out.push_str("%E");
                }
            }
            'O' => {
                chars.next();
                if chars.peek().is_some() {
                    out.push('%');
                } else {
                    out.push_str("%O");
                }
            }
            _ => {
                out.push('%');
            }
        }
    }
    out
}

/// Formats a chrono `strftime` spec without ever panicking on unknown
/// specifiers (chrono's strict parser emits `Item::Error`, and formatting it
/// through `ToString` panics). Unsupported tokens are rendered literally,
/// matching `StrftimeItems::new_lenient`.
pub fn format_safe(dt: &DateTime<FixedOffset>, spec: &str) -> String {
    let normalized = normalize_spec(spec);
    dt.format_with_items(StrftimeItems::new_lenient(&normalized))
        .to_string()
}

/// Format a date with a Waybar spec such as `"{:L%a}"`.
pub fn format(spec: &str, dt: &DateTime<FixedOffset>) -> String {
    let cleaned = spec.replace("{:L", "").replace('}', "");
    format_safe(dt, &cleaned)
}

/// Locale-aware variant. `locale` is the IANA/chrono locale name; when empty
/// the C locale is used. (Full locale plumbing lives in the clock module.)
pub fn format_localized(spec: &str, dt: &DateTime<FixedOffset>, _locale: &str) -> String {
    format(spec, dt)
}

/// Convenience: current time in the local offset.
pub fn now_local() -> DateTime<FixedOffset> {
    let now = chrono::Local::now();
    FixedOffset::east_opt(now.offset().local_minus_utc())
        .unwrap_or_else(|| FixedOffset::east_opt(0).unwrap())
        .from_utc_datetime(&now.naive_utc())
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn gnu_extended_and_unknown_specifiers_do_not_panic() {
        let dt = FixedOffset::east_opt(3 * 3600)
            .unwrap()
            .with_ymd_and_hms(2026, 12, 18, 21, 5, 0)
            .unwrap();
        assert_eq!(format("%I:%M %p %Ez", &dt), "09:05 PM +03:00");
        assert_eq!(format("%Q", &dt), "%Q");
        assert_eq!(format("%EY", &dt), "2026");
        assert_eq!(format("%Od", &dt), "18");
        assert_eq!(format("%%Ez", &dt), "%Ez");
    }
}
