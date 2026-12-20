// tooltip.hpp — bounded tooltips for text coming from other programs.
//
// Pango lays out some text in quadratic time and a tooltip window over
// 32767 px on a side cannot be allocated, so tooltip text is cut to the
// limits below.

use std::os::raw::c_char;

pub const TOOLTIP_MAX_CHARS: i64 = 4096;
pub const TOOLTIP_MAX_LINES: i64 = 128;
/// Characters in a row without a line-break opportunity, which the tooltip
/// label cannot wrap.
pub const TOOLTIP_MAX_WORD: i64 = 128;

/// Cuts plain tooltip text in place to the limits above, ending it with
/// `"..."`. Returns whether it cut.
pub fn limit_tooltip_text(text: &mut String) -> bool {
    // Like GTK, read up to the first NUL; Pango draws what precedes the first
    // invalid byte.
    let bytes = text.as_bytes();
    let nul = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    let bytes = &bytes[..nul];

    let mut end_ptr: *const c_char = std::ptr::null();
    // SAFETY: `g_utf8_validate` reads at most `max_len` bytes from the pointer.
    let ok =
        unsafe { glib::ffi::g_utf8_validate(bytes.as_ptr(), bytes.len() as isize, &mut end_ptr) };
    let valid_len = if ok != 0 || end_ptr.is_null() {
        bytes.len()
    } else {
        end_ptr as usize - bytes.as_ptr() as usize
    };
    let valid = &bytes[..valid_len.min(bytes.len())];

    if valid.len() as i64 <= TOOLTIP_MAX_WORD {
        return false;
    }

    let s = match std::str::from_utf8(valid) {
        Ok(s) => s,
        Err(_) => return false,
    };

    let char_count = s.chars().count() as i64;
    let chars = char_count.min(TOOLTIP_MAX_CHARS + 1);
    if chars <= 0 {
        return false;
    }

    // Approximate Pango's log attributes: a mandatory break is recognised at
    // the character following a newline, and a space run only provides a
    // break opportunity when it separates two non-space characters (matching
    // Pango's attachment of leading spaces to the next word).
    let all_chars: Vec<char> = s.chars().collect();
    let mut lines: i64 = 1;
    let mut word: i64 = 0;
    let mut pending_mandatory = false;
    for i in 0..chars as usize {
        let ch = all_chars[i];
        if pending_mandatory {
            lines += 1;
            pending_mandatory = false;
        }
        if ch == '\n' || ch == '\r' || ch == '\u{2028}' || ch == '\u{2029}' {
            pending_mandatory = true;
            word = 0;
        } else if ch == ' ' || ch == '\t' {
            let next_nonspace = all_chars
                .get(i + 1)
                .is_some_and(|next| *next != ' ' && *next != '\t');
            if next_nonspace {
                word = 1;
            } else {
                word += 1;
            }
        } else {
            word += 1;
        }
        if i as i64 == TOOLTIP_MAX_CHARS || lines > TOOLTIP_MAX_LINES || word > TOOLTIP_MAX_WORD {
            let byte = s
                .char_indices()
                .nth(i)
                .map(|(idx, _)| idx)
                .unwrap_or(s.len());
            text.truncate(byte);
            text.push_str("...");
            return true;
        }
    }
    false
}

/// The same for valid UTF-8 Pango markup, counting its text. Markup that has to
/// be cut cannot be cut at an arbitrary place, so it is replaced by its cut
/// text, escaped.
pub fn limit_tooltip_markup(markup: &mut String) {
    let size = match markup.as_bytes().iter().position(|&b| b == 0) {
        Some(p) => p,
        None => markup.len(),
    };
    if size as i64 <= TOOLTIP_MAX_WORD {
        return;
    }

    let Some(text) = markup_text(markup) else {
        // GTK shows nothing for markup it cannot parse.
        return;
    };

    let mut text = text;
    if limit_tooltip_text(&mut text) {
        *markup = glib::markup_escape_text(&text).to_string();
    }
}

/// Extract the concatenated text nodes of `markup`, mirroring
/// `Glib::Markup::Parser`'s `on_text` handler.
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "the GLib parser context is created, fed, and freed in one bounded sequence"
)]
fn markup_text(markup: &str) -> Option<String> {
    struct State {
        text: String,
    }

    unsafe extern "C" fn on_text(
        _context: *mut glib::ffi::GMarkupParseContext,
        text: *const c_char,
        len: usize,
        user_data: glib::ffi::gpointer,
        _error: *mut *mut glib::ffi::GError,
    ) {
        if text.is_null() || user_data.is_null() {
            return;
        }
        // SAFETY: GLib passes a text slice of `len` bytes.
        let bytes = unsafe { std::slice::from_raw_parts(text as *const u8, len) };
        // SAFETY: `user_data` is the `State` pointer passed to the parser.
        let state = unsafe { &mut *(user_data as *mut State) };
        state.text.push_str(&String::from_utf8_lossy(bytes));
    }

    let parser = glib::ffi::GMarkupParser {
        start_element: None,
        end_element: None,
        text: Some(on_text),
        passthrough: None,
        error: None,
    };
    let mut state = State {
        text: String::new(),
    };

    // SAFETY: the parser outlives the context, `state` is valid for the calls,
    // and no destroy notify is needed because `state` is stack-borrowed.
    unsafe {
        let context = glib::ffi::g_markup_parse_context_new(
            &parser,
            0,
            &mut state as *mut State as glib::ffi::gpointer,
            None,
        );
        if context.is_null() {
            return None;
        }

        let mut ok = true;
        let mut err: *mut glib::ffi::GError = std::ptr::null_mut();
        let pieces = ["<markup>", markup, "</markup>"];
        for piece in pieces {
            if !ok {
                break;
            }
            let len = piece.len();
            ok = glib::ffi::g_markup_parse_context_parse(
                context,
                piece.as_ptr() as *const c_char,
                len as isize,
                &mut err,
            ) != 0;
        }
        if ok {
            ok = glib::ffi::g_markup_parse_context_end_parse(context, &mut err) != 0;
        }
        glib::ffi::g_markup_parse_context_free(context);
        if !err.is_null() {
            glib::ffi::g_error_free(err);
        }
        if !ok {
            return None;
        }
    }

    Some(state.text)
}

/// Sets a bounded tooltip on the widget node. The UI runtime paints the
/// tooltip popup from the node's stored markup.
pub fn set_tooltip_markup(widget: &crate::ui::Widget, markup: &str) {
    let mut tooltip = markup.to_string();
    limit_tooltip_markup(&mut tooltip);
    widget.set_has_tooltip(true);
    widget.set_tooltip_markup(Some(&tooltip));
}
