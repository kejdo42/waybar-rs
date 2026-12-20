// utf8_string.cpp — display width and truncation with wide/zero-width rules.

use unicode_width::UnicodeWidthChar;

/// Port of `measure_and_truncate` from src/util/utf8_string.cpp.
/// Returns the total width before truncation.
fn measure_and_truncate(s: &mut String, width: Option<usize>) -> usize {
    if s.is_empty() {
        return 0;
    }

    // Byte index to truncate at; `None` means "no truncation point found".
    let mut trunc_end: Option<usize> = if width.is_some() { Some(0) } else { None };

    let mut total_width = 0usize;
    let mut columns = 0usize;
    let mut zero_width = 0usize;

    for (idx, c) in s.char_indices() {
        let is_wide = c.width() == Some(2);
        let is_zero = c.width() == Some(0);
        let is_soft_hyphen = c == '\u{00AD}';

        if is_wide {
            columns += 2;
        } else if !is_zero && !is_soft_hyphen {
            columns += 1;
        } else {
            zero_width += 1;
        }
        total_width = columns.max(zero_width);

        if let Some(w) = width {
            if total_width <= w && !c.is_whitespace() {
                trunc_end = Some(idx + c.len_utf8());
            }
        }
    }

    if let Some(end) = trunc_end {
        if end < s.len() {
            s.truncate(end);
        }
    }

    total_width
}

pub fn utf8_width(s: &str) -> usize {
    let mut copy = s.to_string();
    measure_and_truncate(&mut copy, None)
}

pub fn utf8_truncate(s: &mut String, ellipsis: &str, max_len: usize) {
    if max_len == 0 {
        s.clear();
        return;
    }
    let len = measure_and_truncate(s, Some(max_len));
    if len > max_len {
        let ellipsis_len = utf8_width(ellipsis);
        if max_len >= ellipsis_len {
            if ellipsis_len > 0 {
                measure_and_truncate(s, Some(max_len - ellipsis_len));
            }
            s.push_str(ellipsis);
        } else {
            s.clear();
        }
    }
}
