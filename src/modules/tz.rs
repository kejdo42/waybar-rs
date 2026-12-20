//! Minimal IANA timezone support backed by the system TZif database.
//!
//! The `chrono-tz` crate embeds several megabytes of timezone tables in the
//! binary, all of which become resident in a PIE's data/RELRO segment. Reading
//! `/usr/share/zoneinfo` on demand keeps binary size and RSS small while
//! handling the same `timezone` / `timezones` config names Waybar accepts.

use std::fs;

use chrono::{DateTime, Datelike, FixedOffset, NaiveDate, Utc, Weekday};

#[derive(Clone, Debug)]
struct LocalType {
    offset: i32,
    abbreviation_index: u8,
}

#[derive(Clone, Debug)]
pub struct Zone {
    transitions: Vec<i64>,
    transition_types: Vec<u8>,
    types: Vec<LocalType>,
    /// NUL-terminated timezone abbreviation strings referenced by
    /// `LocalType::abbreviation_index` (the TZif designations block).
    designations: Vec<u8>,
    tail: Option<PosixTz>,
}

#[derive(Clone, Debug)]
struct PosixTz {
    std_name: String,
    std_offset: i32,
    dst: Option<PosixDst>,
}

#[derive(Clone, Debug)]
struct PosixDst {
    name: String,
    offset: i32,
    start: PosixRule,
    end: PosixRule,
}

#[derive(Clone, Debug)]
struct PosixRule {
    date: RuleDate,
    /// Seconds since local midnight; may be negative or > 24h per POSIX.
    time: i64,
}

#[derive(Clone, Debug)]
enum RuleDate {
    /// `Mm.w.d`: month 1..=12, week 1..=5 (5 means last), weekday 0=Sun.
    MonthWeekDay { month: u32, week: u8, weekday: u8 },
    /// `Jn`: 1-based day of year, never counting Feb 29.
    JulianNoLeap(u16),
    /// `n`: 0-based day of year, counting Feb 29.
    DayOfYear(u16),
}

impl Zone {
    pub fn parse(name: &str) -> Result<Self, String> {
        let name = name.trim();
        if name.is_empty()
            || name.starts_with('/')
            || name.contains('\\')
            || name
                .split('/')
                .any(|part| part.is_empty() || part == "." || part == "..")
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'_' | b'-' | b'+'))
        {
            return Err(format!("invalid timezone name '{name}'"));
        }
        let mut data = None;
        for base in [
            "/usr/share/zoneinfo",
            "/usr/share/lib/zoneinfo",
            "/usr/lib/zoneinfo",
        ] {
            let path = std::path::Path::new(base).join(name);
            if let Ok(bytes) = fs::read(&path) {
                data = Some(bytes);
                break;
            }
        }
        let data = data.ok_or_else(|| format!("unknown timezone '{name}'"))?;
        parse_tzif(&data).ok_or_else(|| format!("invalid TZif data for '{name}'"))
    }

    pub fn offset_at_utc(&self, timestamp: i64) -> i32 {
        // Find the last transition <= timestamp.
        let index = self.transitions.partition_point(|&t| t <= timestamp);
        if index > 0 {
            let type_index = self.transition_types[index - 1] as usize;
            if let Some(local_type) = self.types.get(type_index) {
                // If a POSIX TZ footer exists and this timestamp lies beyond
                // the last explicit transition, the footer governs it.
                if index < self.transitions.len() {
                    return local_type.offset;
                }
                if let Some(tail) = &self.tail {
                    return tail.offset_at(timestamp);
                }
                return local_type.offset;
            }
        }
        if index == 0 && !self.transitions.is_empty() && self.tail.is_none() {
            return self.types.first().map_or(0, |t| t.offset);
        }
        if let Some(tail) = &self.tail {
            return tail.offset_at(timestamp);
        }
        self.types.first().map_or(0, |t| t.offset)
    }

    pub fn fixed_offset_at(&self, utc: &DateTime<Utc>) -> FixedOffset {
        FixedOffset::east_opt(self.offset_at_utc(utc.timestamp()))
            .unwrap_or_else(|| FixedOffset::east_opt(0).expect("zero offset valid"))
    }

    fn type_abbreviation(&self, local_type: &LocalType) -> String {
        let start = usize::from(local_type.abbreviation_index);
        if start >= self.designations.len() {
            return String::new();
        }
        let slice = &self.designations[start..];
        let end = slice
            .iter()
            .position(|byte| *byte == 0)
            .unwrap_or(slice.len());
        String::from_utf8_lossy(&slice[..end]).into_owned()
    }

    /// Timezone abbreviation (e.g. `JST`, `CET`, `CEST`) at a UTC timestamp.
    pub fn abbreviation_at_utc(&self, timestamp: i64) -> String {
        let index = self.transitions.partition_point(|&t| t <= timestamp);
        if index > 0 {
            let type_index = self.transition_types[index - 1] as usize;
            if let Some(local_type) = self.types.get(type_index) {
                if index < self.transitions.len() {
                    return self.type_abbreviation(local_type);
                }
                if let Some(tail) = &self.tail {
                    return tail.abbreviation_at(timestamp);
                }
                return self.type_abbreviation(local_type);
            }
        }
        if index == 0 && !self.transitions.is_empty() && self.tail.is_none() {
            return self
                .types
                .first()
                .map_or_else(String::new, |t| self.type_abbreviation(t));
        }
        if let Some(tail) = &self.tail {
            return tail.abbreviation_at(timestamp);
        }
        self.types
            .first()
            .map_or_else(String::new, |t| self.type_abbreviation(t))
    }
}

/// Local timezone abbreviation from libc `localtime_r` (`tm_zone`).
pub fn local_abbreviation(timestamp: i64) -> Option<String> {
    let time = timestamp as libc::time_t;
    let mut tm = std::mem::MaybeUninit::<libc::tm>::zeroed();
    // SAFETY: `tm` points to writable storage for `libc::tm`, and
    // `localtime_r` initializes it before returning a non-null pointer.
    let result = unsafe { libc::localtime_r(&time, tm.as_mut_ptr()) };
    if result.is_null() {
        return None;
    }
    // SAFETY: `result` is non-null and points to the initialized `tm`.
    let tm = unsafe { tm.assume_init() };
    if tm.tm_zone.is_null() {
        return None;
    }
    // SAFETY: `tm_zone` points to a NUL-terminated timezone abbreviation.
    let zone = unsafe { std::ffi::CStr::from_ptr(tm.tm_zone) };
    let text = zone.to_string_lossy();
    if text.is_empty() {
        None
    } else {
        Some(text.into_owned())
    }
}

fn be_u32(data: &[u8], offset: usize) -> Option<u32> {
    data.get(offset..offset + 4)
        .map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
}

struct Counts {
    timecnt: usize,
    typecnt: usize,
    charcnt: usize,
    leapcnt: usize,
    isstdcnt: usize,
    isgmtcnt: usize,
}

fn header_counts(data: &[u8], header: usize) -> Option<(u8, Counts)> {
    if data.get(header..header + 4)? != b"TZif" {
        return None;
    }
    let version = *data.get(header + 4)?;
    Some((
        version,
        Counts {
            isgmtcnt: be_u32(data, header + 20)? as usize,
            isstdcnt: be_u32(data, header + 24)? as usize,
            leapcnt: be_u32(data, header + 28)? as usize,
            timecnt: be_u32(data, header + 32)? as usize,
            typecnt: be_u32(data, header + 36)? as usize,
            charcnt: be_u32(data, header + 40)? as usize,
        },
    ))
}

fn block_len(counts: &Counts, time_size: usize) -> Option<usize> {
    let mut len = counts.timecnt.checked_mul(time_size)?;
    len = len.checked_add(counts.timecnt)?;
    len = len.checked_add(counts.typecnt.checked_mul(6)?)?;
    len = len.checked_add(counts.charcnt)?;
    len = len.checked_add(counts.leapcnt.checked_mul(time_size.checked_add(4)?)?)?;
    len = len.checked_add(counts.isstdcnt)?;
    len.checked_add(counts.isgmtcnt)
}

fn parse_block(data: &[u8], start: usize, counts: &Counts, time_size: usize) -> Option<Zone> {
    let mut cursor = start;
    let mut transitions = Vec::with_capacity(counts.timecnt);
    for _ in 0..counts.timecnt {
        let bytes = data.get(cursor..cursor + time_size)?;
        let value = if time_size == 4 {
            i64::from(i32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
        } else {
            let mut buf = [0u8; 8];
            buf.copy_from_slice(bytes);
            i64::from_be_bytes(buf)
        };
        transitions.push(value);
        cursor += time_size;
    }
    let transition_types = data.get(cursor..cursor + counts.timecnt)?.to_vec();
    cursor += counts.timecnt;
    let mut types = Vec::with_capacity(counts.typecnt);
    for _ in 0..counts.typecnt {
        let bytes = data.get(cursor..cursor + 6)?;
        let offset = i32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
        let abbreviation_index = bytes[5];
        types.push(LocalType {
            offset,
            abbreviation_index,
        });
        cursor += 6;
    }
    let designations = data.get(cursor..cursor + counts.charcnt)?.to_vec();
    if transition_types
        .iter()
        .any(|index| usize::from(*index) >= types.len())
    {
        return None;
    }
    Some(Zone {
        transitions,
        transition_types,
        types,
        designations,
        tail: None,
    })
}

fn parse_tzif(data: &[u8]) -> Option<Zone> {
    let (version, counts) = header_counts(data, 0)?;
    let first_len = block_len(&counts, 4)?;
    if version >= b'2' {
        let second_header = 44usize.checked_add(first_len)?;
        let (_, counts2) = header_counts(data, second_header)?;
        let second_block = second_header.checked_add(44)?;
        let mut zone = parse_block(data, second_block, &counts2, 8)?;
        let second_len = block_len(&counts2, 8)?;
        let footer_start = second_block.checked_add(second_len)?;
        if let Some(footer) = data.get(footer_start..) {
            let text = String::from_utf8_lossy(footer);
            let tail = text.trim_matches('\n');
            if !tail.is_empty() {
                if let Some(posix) = parse_posix_tz(tail) {
                    zone.tail = Some(posix);
                }
            }
        }
        Some(zone)
    } else {
        parse_block(data, 44, &counts, 4)
    }
}

fn parse_posix_name(input: &str) -> Option<(String, &str)> {
    let input = input.trim_start();
    if let Some(rest) = input.strip_prefix('<') {
        let end = rest.find('>')?;
        let name = &rest[..end];
        if name.is_empty() {
            return None;
        }
        return Some((name.to_string(), &rest[end + 1..]));
    }
    let end = input
        .find(|c: char| !c.is_ascii_alphabetic())
        .unwrap_or(input.len());
    if end < 3 {
        return None;
    }
    Some((input[..end].to_string(), &input[end..]))
}

/// Parses POSIX offsets with a cleaner cursor-based implementation. Kept
/// separate from the historical helper above to avoid ambiguity at suffixes.
fn parse_posix_offset(input: &str) -> Option<(i32, &str)> {
    let bytes = input.as_bytes();
    let mut i = 0usize;
    let sign = if i < bytes.len() && (bytes[i] == b'+' || bytes[i] == b'-') {
        let s = bytes[i];
        i += 1;
        if s == b'-' {
            -1i32
        } else {
            1
        }
    } else {
        1
    };
    let digits = |i: &mut usize| -> Option<i64> {
        let start = *i;
        while *i < bytes.len() && bytes[*i].is_ascii_digit() {
            *i += 1;
        }
        if *i == start {
            return None;
        }
        std::str::from_utf8(&bytes[start..*i]).ok()?.parse().ok()
    };
    let hours = digits(&mut i)?;
    let mut minutes = 0i64;
    let mut seconds = 0i64;
    if i < bytes.len() && bytes[i] == b':' {
        i += 1;
        minutes = digits(&mut i)?;
        if i < bytes.len() && bytes[i] == b':' {
            i += 1;
            seconds = digits(&mut i)?;
        }
    }
    let total = hours * 3600 + minutes * 60 + seconds;
    // POSIX offsets are positive west of Greenwich; UTC offsets are east.
    let offset = (sign * total as i32).checked_neg()?;
    Some((offset, &input[i..]))
}

fn take_unsigned(input: &str) -> Option<(u32, &str)> {
    let end = input
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(input.len());
    if end == 0 {
        return None;
    }
    Some((input[..end].parse().ok()?, &input[end..]))
}

fn parse_rule(input: &str) -> Option<(PosixRule, &str)> {
    let input = input.trim_start();
    let (date, rest) = if let Some(rest) = input.strip_prefix('M') {
        let (month, rest) = take_unsigned(rest)?;
        let rest = rest.strip_prefix('.')?;
        let (week, rest) = take_unsigned(rest)?;
        let rest = rest.strip_prefix('.')?;
        let (weekday, rest) = take_unsigned(rest)?;
        if !(1..=12).contains(&month) || !(1..=5).contains(&week) || weekday > 6 {
            return None;
        }
        (
            RuleDate::MonthWeekDay {
                month,
                week: week as u8,
                weekday: weekday as u8,
            },
            rest,
        )
    } else if let Some(rest) = input.strip_prefix('J') {
        let (day, rest) = take_unsigned(rest)?;
        if !(1..=365).contains(&day) {
            return None;
        }
        (RuleDate::JulianNoLeap(day as u16), rest)
    } else {
        let (day, rest) = take_unsigned(input)?;
        if day > 365 {
            return None;
        }
        (RuleDate::DayOfYear(day as u16), rest)
    };
    let (time, rest) = if let Some(rest) = rest.strip_prefix('/') {
        let (value, after) = parse_signed_hms(rest);
        (value.unwrap_or(7200), after)
    } else {
        (7200i64, rest)
    };
    Some((PosixRule { date, time }, rest))
}

fn parse_signed_hms(input: &str) -> (Option<i64>, &str) {
    let bytes = input.as_bytes();
    let mut i = 0usize;
    let sign = if i < bytes.len() && (bytes[i] == b'+' || bytes[i] == b'-') {
        let s = bytes[i];
        i += 1;
        if s == b'-' {
            -1i64
        } else {
            1
        }
    } else {
        1
    };
    let digits = |i: &mut usize| -> Option<i64> {
        let start = *i;
        while *i < bytes.len() && bytes[*i].is_ascii_digit() {
            *i += 1;
        }
        if *i == start {
            None
        } else {
            std::str::from_utf8(&bytes[start..*i]).ok()?.parse().ok()
        }
    };
    let Some(hours) = digits(&mut i) else {
        return (None, input);
    };
    let mut minutes = 0i64;
    let mut seconds = 0i64;
    if i < bytes.len() && bytes[i] == b':' {
        i += 1;
        minutes = digits(&mut i).unwrap_or(0);
        if i < bytes.len() && bytes[i] == b':' {
            i += 1;
            seconds = digits(&mut i).unwrap_or(0);
        }
    }
    (
        Some(sign * (hours * 3600 + minutes * 60 + seconds)),
        &input[i..],
    )
}

fn parse_posix_tz(input: &str) -> Option<PosixTz> {
    let (std_name, rest) = parse_posix_name(input)?;
    let (std_offset, rest) = parse_posix_offset(rest)?;
    let rest = rest.trim_start();
    if rest.is_empty() {
        return Some(PosixTz {
            std_name,
            std_offset,
            dst: None,
        });
    }
    let (dst_name, rest) = parse_posix_name(rest)?;
    let rest = rest.trim_start();
    let (dst_offset, rest) = if rest.starts_with(',') || rest.is_empty() {
        (std_offset + 3600, rest)
    } else {
        parse_posix_offset(rest)?
    };
    if !rest.starts_with(',') {
        return Some(PosixTz {
            std_name,
            std_offset,
            dst: None,
        });
    }
    let rest = &rest[1..];
    let comma = rest.find(',')?;
    let (start, _) = parse_rule(&rest[..comma])?;
    let (end, _) = parse_rule(&rest[comma + 1..])?;
    Some(PosixTz {
        std_name,
        std_offset,
        dst: Some(PosixDst {
            name: dst_name,
            offset: dst_offset,
            start,
            end,
        }),
    })
}

impl PosixTz {
    fn dst_active(&self, timestamp: i64) -> bool {
        let Some(dst) = &self.dst else {
            return false;
        };
        // Determine the local year using standard time; northern and southern
        // hemisphere rules classify a timestamp within that year consistently.
        let local = timestamp.saturating_add(i64::from(self.std_offset));
        let year = DateTime::from_timestamp(local, 0)
            .map(|dt| dt.year())
            .unwrap_or(1970);
        let start = rule_timestamp(&dst.start, year, self.std_offset);
        let end = rule_timestamp(&dst.end, year, dst.offset);
        if start <= end {
            timestamp >= start && timestamp < end
        } else {
            timestamp >= start || timestamp < end
        }
    }

    fn offset_at(&self, timestamp: i64) -> i32 {
        if let Some(dst) = &self.dst {
            if self.dst_active(timestamp) {
                return dst.offset;
            }
        }
        self.std_offset
    }

    fn abbreviation_at(&self, timestamp: i64) -> String {
        if let Some(dst) = &self.dst {
            if self.dst_active(timestamp) {
                return dst.name.clone();
            }
        }
        self.std_name.clone()
    }
}

fn days_in_month(year: i32, month: u32) -> u32 {
    let next = if month == 12 {
        NaiveDate::from_ymd_opt(year + 1, 1, 1)
    } else {
        NaiveDate::from_ymd_opt(year, month + 1, 1)
    };
    let current = NaiveDate::from_ymd_opt(year, month, 1);
    match (current, next) {
        (Some(a), Some(b)) => (b - a).num_days() as u32,
        _ => 30,
    }
}

fn rule_local_midnight(year: i32, date: &RuleDate) -> Option<i64> {
    let day = match date {
        RuleDate::MonthWeekDay {
            month,
            week,
            weekday,
        } => {
            let first = NaiveDate::from_ymd_opt(year, *month, 1)?;
            let first_weekday = first.weekday().num_days_from_sunday() as i32;
            let mut day = 1i64
                + ((i32::from(*weekday) - first_weekday).rem_euclid(7) as i64)
                + i64::from(*week - 1) * 7;
            let dim = i64::from(days_in_month(year, *month));
            if *week == 5 && day > dim {
                day -= 7;
            }
            NaiveDate::from_ymd_opt(year, *month, day as u32)?
        }
        RuleDate::JulianNoLeap(n) => {
            let mut day = i64::from(*n);
            let leap = NaiveDate::from_ymd_opt(year, 2, 29).is_some();
            if leap && *n >= 60 {
                day += 1;
            }
            NaiveDate::from_yo_opt(year, day as u32)?
        }
        RuleDate::DayOfYear(n) => NaiveDate::from_yo_opt(year, u32::from(*n) + 1)?,
    };
    Some(day.and_hms_opt(0, 0, 0)?.and_utc().timestamp())
}

fn rule_timestamp(rule: &PosixRule, year: i32, offset: i32) -> i64 {
    rule_local_midnight(year, &rule.date)
        .map(|midnight| midnight + rule.time - i64::from(offset))
        .unwrap_or_else(|| i64::from(offset))
}

/// Weekday helper kept for documentation/tests.
#[allow(
    dead_code,
    reason = "parity helper retained for tests and documentation"
)]
fn weekday_number(weekday: Weekday) -> u8 {
    weekday.num_days_from_sunday() as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    fn offset(name: &str, iso_utc: &str) -> i32 {
        let zone = Zone::parse(name).expect(name);
        let dt = DateTime::parse_from_rfc3339(iso_utc)
            .expect("timestamp")
            .with_timezone(&Utc);
        zone.offset_at_utc(dt.timestamp())
    }

    #[test]
    fn system_zoneinfo_offsets_match_iana() {
        let cases: &[(&str, &str, i32)] = &[
            ("UTC", "2026-01-15T12:00:00Z", 0),
            ("UTC", "2040-07-15T12:00:00Z", 0),
            ("Europe/Berlin", "2026-01-15T12:00:00Z", 3600),
            ("Europe/Berlin", "2026-07-15T12:00:00Z", 7200),
            ("Europe/Berlin", "2040-01-15T12:00:00Z", 3600),
            ("Europe/Berlin", "2040-07-15T12:00:00Z", 7200),
            ("America/Mexico_City", "2026-01-15T12:00:00Z", -21600),
            ("America/Mexico_City", "2040-07-15T12:00:00Z", -21600),
            ("Asia/Tokyo", "2026-01-15T12:00:00Z", 32400),
            ("Asia/Tokyo", "2040-07-15T12:00:00Z", 32400),
            ("Australia/Sydney", "2026-01-15T12:00:00Z", 39600),
            ("Australia/Sydney", "2026-07-15T12:00:00Z", 36000),
            ("Australia/Sydney", "2040-01-15T12:00:00Z", 39600),
            ("Australia/Sydney", "2040-07-15T12:00:00Z", 36000),
            ("America/New_York", "2026-01-15T12:00:00Z", -18000),
            ("America/New_York", "2026-07-15T12:00:00Z", -14400),
            ("America/New_York", "2040-01-15T12:00:00Z", -18000),
            ("America/New_York", "2040-07-15T12:00:00Z", -14400),
            ("Asia/Kolkata", "2026-01-15T12:00:00Z", 19800),
            ("Pacific/Chatham", "2026-01-15T12:00:00Z", 49500),
            ("Pacific/Chatham", "2026-07-15T12:00:00Z", 45900),
            ("Pacific/Chatham", "2040-01-15T12:00:00Z", 49500),
            ("Pacific/Chatham", "2040-07-15T12:00:00Z", 45900),
            ("Etc/GMT+5", "2026-01-15T12:00:00Z", -18000),
        ];
        for (zone, utc, expected) in cases {
            assert_eq!(offset(zone, utc), *expected, "{zone} at {utc}");
        }
    }

    #[test]
    fn timezone_abbreviations_match_zoneinfo() {
        let cases: &[(&str, &str, &str)] = &[
            ("UTC", "2026-01-15T12:00:00Z", "UTC"),
            ("Europe/Berlin", "2026-01-15T12:00:00Z", "CET"),
            ("Europe/Berlin", "2026-07-15T12:00:00Z", "CEST"),
            ("Europe/Berlin", "2040-01-15T12:00:00Z", "CET"),
            ("Europe/Berlin", "2040-07-15T12:00:00Z", "CEST"),
            ("Asia/Tokyo", "2026-07-15T12:00:00Z", "JST"),
            ("America/New_York", "2026-01-15T12:00:00Z", "EST"),
            ("America/New_York", "2026-07-15T12:00:00Z", "EDT"),
            ("Australia/Sydney", "2026-01-15T12:00:00Z", "AEDT"),
            ("Australia/Sydney", "2026-07-15T12:00:00Z", "AEST"),
        ];
        for (name, iso, expected) in cases {
            let zone = Zone::parse(name).expect(name);
            let dt = DateTime::parse_from_rfc3339(iso)
                .expect("timestamp")
                .with_timezone(&Utc);
            assert_eq!(
                zone.abbreviation_at_utc(dt.timestamp()),
                *expected,
                "{name} at {iso}"
            );
        }
    }

    #[test]
    fn local_abbreviation_is_non_empty() {
        let abbrev = local_abbreviation(0).expect("local timezone abbreviation");
        assert!(!abbrev.is_empty());
    }

    #[test]
    fn invalid_timezone_names_are_rejected() {
        assert!(Zone::parse("").is_err());
        assert!(Zone::parse("../etc/passwd").is_err());
        assert!(Zone::parse("/etc/passwd").is_err());
        assert!(Zone::parse("Not/AZone").is_err());
    }
}
