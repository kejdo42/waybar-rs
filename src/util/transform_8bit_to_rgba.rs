// transform_8bit_to_rgba.cpp — rewrite `#RRGGBBAA` into GTK's `rgba()` syntax.

use std::fs;

use regex::Regex;

use crate::util::hex_checker::TransformResult;

/// Reads `file_path`, replacing every 8-digit hex colour with
/// `rgba(r,g,b,a)` where alpha is fixed at two decimals.
pub fn transform_8bit_to_hex(file_path: &str) -> Result<TransformResult, String> {
    let data =
        fs::read(file_path).map_err(|err| format!("Cannot open file: {file_path}: {err}"))?;
    let css = String::from_utf8_lossy(&data).into_owned();

    if css.is_empty() {
        return Ok(TransformResult {
            css,
            was_transformed: false,
        });
    }

    let re = Regex::new(r"#([a-fA-F0-9]{2})([a-fA-F0-9]{2})([a-fA-F0-9]{2})([a-fA-F0-9]{2})")
        .expect("static regex");
    if !re.is_match(&css) {
        return Ok(TransformResult {
            css,
            was_transformed: false,
        });
    }

    let mut final_output = String::with_capacity(css.len());
    let mut last = 0usize;
    for caps in re.captures_iter(&css) {
        let whole = caps.get(0).unwrap();
        final_output.push_str(&css[last..whole.start()]);

        let r = u8::from_str_radix(&caps[1], 16).unwrap_or(0);
        let g = u8::from_str_radix(&caps[2], 16).unwrap_or(0);
        let b = u8::from_str_radix(&caps[3], 16).unwrap_or(0);
        let a = u8::from_str_radix(&caps[4], 16).unwrap_or(0) as f64 / 255.0;

        final_output.push_str(&format!("rgba({r},{g},{b},{a:.2})"));
        last = whole.end();
    }
    final_output.push_str(&css[last..]);

    Ok(TransformResult {
        css: final_output,
        was_transformed: true,
    })
}
