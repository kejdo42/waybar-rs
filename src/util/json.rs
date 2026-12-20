// json.hpp — serde_json helpers mirroring the jsoncpp calls used upstream.

use serde_json::Value;

/// Port of `util::JsonParser`: accepts the `\xNN` escapes some IPC peers emit
/// (JSON itself only allows `\u00NN`).
pub struct JsonParser;

impl JsonParser {
    pub fn new() -> Self {
        Self
    }

    pub fn parse(&self, json: &str) -> Result<Value, String> {
        // JSONC: strip comments + trailing commas; accept `\xNN` escapes
        // (JSON itself only allows `\u00NN`); skip BOM.
        let json = json.strip_prefix('\u{feff}').unwrap_or(json);
        let text = strip_jsonc(json);
        let text = normalize_hex_escapes(&text);
        serde_json::from_str(&text).map_err(|e| format!("Error parsing JSON: {e}"))
    }

    /// `JsonCpp`-style JSONC acceptance, exposed separately.
    pub fn parse_jsonc(json: &str) -> Result<Value, String> {
        Self::new().parse(json)
    }
}

impl Default for JsonParser {
    fn default() -> Self {
        Self::new()
    }
}

/// Convenience accessors matching jsoncpp's `isString()`/`asString()` style.
pub trait JsonExt {
    fn str_at(&self, key: &str) -> Option<&str>;
    fn string_at(&self, key: &str) -> String;
    fn i64_at(&self, key: &str) -> Option<i64>;
    fn u64_at(&self, key: &str) -> Option<u64>;
    fn f64_at(&self, key: &str) -> Option<f64>;
    fn bool_at(&self, key: &str) -> Option<bool>;
    fn array_at(&self, key: &str) -> Option<&Vec<Value>>;
    fn object_at(&self, key: &str) -> Option<&serde_json::Map<String, Value>>;
}

impl JsonExt for Value {
    fn str_at(&self, key: &str) -> Option<&str> {
        self.get(key).and_then(Value::as_str)
    }

    fn string_at(&self, key: &str) -> String {
        self.str_at(key).unwrap_or_default().to_string()
    }

    fn i64_at(&self, key: &str) -> Option<i64> {
        self.get(key).and_then(Value::as_i64)
    }

    fn u64_at(&self, key: &str) -> Option<u64> {
        self.get(key).and_then(Value::as_u64)
    }

    fn f64_at(&self, key: &str) -> Option<f64> {
        self.get(key).and_then(Value::as_f64)
    }

    fn bool_at(&self, key: &str) -> Option<bool> {
        self.get(key).and_then(Value::as_bool)
    }

    fn array_at(&self, key: &str) -> Option<&Vec<Value>> {
        self.get(key).and_then(Value::as_array)
    }

    fn object_at(&self, key: &str) -> Option<&serde_json::Map<String, Value>> {
        self.get(key).and_then(Value::as_object)
    }
}

/// Rewrite unescaped `\xNN` escapes inside string literals to `\u00NN`.
/// Escaped backslashes (`"\\xNN"`) and invalid `\x` sequences are left intact
/// so literal text is preserved and malformed input still fails to parse.
fn normalize_hex_escapes(text: &str) -> String {
    if !text.contains("\\x") {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    let mut in_string = false;
    let mut escaped = false;

    while let Some(c) = chars.next() {
        if !in_string {
            if c == '"' {
                in_string = true;
            }
            out.push(c);
            continue;
        }
        if escaped {
            escaped = false;
            out.push(c);
            continue;
        }
        if c == '\\' {
            if chars.peek() == Some(&'x') {
                let mut look = chars.clone();
                look.next();
                if let (Some(h1), Some(h2)) = (look.next(), look.next()) {
                    if h1.is_ascii_hexdigit() && h2.is_ascii_hexdigit() {
                        chars.next();
                        chars.next();
                        chars.next();
                        out.push_str("\\u00");
                        out.push(h1);
                        out.push(h2);
                        continue;
                    }
                }
            }
            escaped = true;
            out.push(c);
            continue;
        }
        if c == '"' {
            in_string = false;
        }
        out.push(c);
    }
    out
}

/// Strip `//` + `/* */` comments and trailing commas (JSONC), leaving string
/// literals untouched.
pub fn strip_jsonc(text: &str) -> String {
    strip_trailing_commas(&strip_comments(text))
}

fn strip_comments(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    let mut in_string = false;
    let mut escape = false;

    while let Some(c) = chars.next() {
        if in_string {
            out.push(c);
            if escape {
                escape = false;
            } else if c == '\\' {
                escape = true;
            } else if c == '"' {
                in_string = false;
            }
            continue;
        }
        if c == '"' {
            in_string = true;
            out.push(c);
            continue;
        }
        if c == '/' {
            match chars.peek().copied() {
                Some('/') => {
                    chars.next();
                    for c2 in chars.by_ref() {
                        if c2 == '\n' {
                            out.push('\n');
                            break;
                        }
                    }
                    continue;
                }
                Some('*') => {
                    chars.next();
                    let mut star = false;
                    for c2 in chars.by_ref() {
                        if star && c2 == '/' {
                            break;
                        }
                        star = c2 == '*';
                    }
                    continue;
                }
                _ => {}
            }
        }
        out.push(c);
    }
    out
}

fn strip_trailing_commas(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut in_string = false;
    let mut escape = false;
    let mut i = 0usize;

    while i < chars.len() {
        let c = chars[i];
        if in_string {
            out.push(c);
            if escape {
                escape = false;
            } else if c == '\\' {
                escape = true;
            } else if c == '"' {
                in_string = false;
            }
            i += 1;
            continue;
        }
        if c == '"' {
            in_string = true;
            out.push(c);
            i += 1;
            continue;
        }
        if c == ',' {
            let mut j = i + 1;
            while j < chars.len() && chars[j].is_whitespace() {
                j += 1;
            }
            if j < chars.len() && (chars[j] == '}' || chars[j] == ']') {
                i += 1;
                continue;
            }
        }
        out.push(c);
        i += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_escape_conversion_respects_json_escaping() {
        let parser = JsonParser::new();
        assert_eq!(
            parser.parse(r#""\x41""#).unwrap(),
            Value::String("A".into())
        );
        assert_eq!(
            parser.parse(r#""\\x41""#).unwrap(),
            Value::String(r"\x41".into())
        );
        assert_eq!(
            parser.parse(r#""\\\x41""#).unwrap(),
            Value::String("\\A".into())
        );
        assert!(parser.parse(r#""\x4g""#).is_err());
        assert_eq!(
            parser
                .parse(
                    r#"{"a": "1\x2f2", // comment
                          "b": [1, 2,],}"#
                )
                .unwrap()["a"],
            Value::String("1/2".into())
        );
    }
}
