// string.hpp — string helpers, ported 1:1.

use std::borrow::Cow;

pub const WHITESPACE: &str = " \n\r\t\x0c\x0b";

pub fn ltrim(s: &str) -> &str {
    s.trim_start_matches(|c: char| WHITESPACE.contains(c))
}

pub fn rtrim(s: &str) -> &str {
    s.trim_end_matches(|c: char| WHITESPACE.contains(c))
}

pub fn trim(s: &str) -> &str {
    rtrim(ltrim(s))
}

/// C++ uses `std::toupper` on `unsigned char`, i.e. ASCII-only.
pub fn capitalize(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_ascii() {
                c.to_ascii_uppercase()
            } else {
                c
            }
        })
        .collect()
}

/// C++ uses `std::tolower` on `unsigned char`, i.e. ASCII-only.
pub fn to_lower(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_ascii() {
                c.to_ascii_lowercase()
            } else {
                c
            }
        })
        .collect()
}

/// Replaces line breaks Pango honours (LF, CR, U+2028, U+2029) with spaces.
pub fn to_single_line(s: &str) -> Cow<'_, str> {
    if !s.contains(['\n', '\r', '\u{2028}', '\u{2029}']) {
        return Cow::Borrowed(s);
    }
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\n' | '\r' | '\u{2028}' | '\u{2029}' => out.push(' '),
            _ => out.push(c),
        }
    }
    Cow::Owned(out)
}

/// Finds the last occurrence of `c` outside parentheses, scanning from the end.
/// Unbalanced brackets are tolerated. Returns byte index.
pub fn rfind_outside_parens(s: &str, c: char) -> Option<usize> {
    let mut depth: i32 = 0;
    for (i, ch) in s.char_indices().rev() {
        if ch == ')' {
            depth += 1;
        } else if ch == '(' {
            if depth > 0 {
                depth -= 1;
            }
        } else if ch == c && depth == 0 {
            return Some(i);
        }
    }
    None
}

/// C++ `split`: when `max_splits > 0`, stop after that many separators and keep
/// the remainder as the last element.
/// Truncates to `max_len` display columns, appending `ellipsis`. A zero
/// length means "no limit" (upstream's length options use 0 as disabled).
pub fn truncate(value: &str, max_len: usize, ellipsis: &str) -> String {
    if max_len == 0 {
        return value.to_string();
    }
    let mut out = value.to_string();
    crate::util::utf8_string::utf8_truncate(&mut out, ellipsis, max_len);
    out
}

pub fn split(s: &str, delimiter: &str, max_splits: i32) -> Vec<String> {
    let mut result = Vec::new();
    let mut pos = 0usize;
    while let Some(rel) = s[pos..].find(delimiter) {
        let next_pos = pos + rel;
        result.push(s[pos..next_pos].to_string());
        pos = next_pos + delimiter.len();
        if max_splits > 0 && result.len() == max_splits as usize {
            break;
        }
    }
    result.push(s[pos.min(s.len())..].to_string());
    result
}
