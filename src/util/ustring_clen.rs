// ustring_clen.hpp — column width of a UTF-8 string.

use unicode_width::UnicodeWidthChar;

/// `g_unichar_iswide(c) + 1` per code point.
pub fn ustring_clen(s: &str) -> i32 {
    s.chars()
        .map(|c| if c.width() == Some(2) { 2 } else { 1 })
        .sum()
}
