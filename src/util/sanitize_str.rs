// sanitize_str.cpp — escape markup characters.

/// Replaces `<>&"'` with encoded counterparts. `&` must be first.
pub fn sanitize_string(s: &str) -> String {
    let table = [
        ('&', "&amp;"),
        ('<', "&lt;"),
        ('>', "&gt;"),
        ('"', "&quot;"),
        ('\'', "&apos;"),
    ];
    let mut out = s.to_string();
    for (from, to) in table {
        let mut startpoint = 0usize;
        while let Some(rel) = out[startpoint..].find(from) {
            let at = startpoint + rel;
            out.replace_range(at..at + from.len_utf8(), to);
            startpoint = at + to.len();
        }
    }
    out
}
