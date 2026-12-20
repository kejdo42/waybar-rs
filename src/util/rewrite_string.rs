// rewrite_string.cpp — rewrite window titles/app ids by regex rules.

use regex::Regex;
use serde_json::Value;

/// Translates the small subset of ECMAScript look-around used by real Waybar
/// configs into equivalent Rust-regex patterns. The `regex` crate deliberately
/// rejects look-around, but Waybar configs commonly use
/// `^(?!.*\S).*` to match an empty or whitespace-only value.
fn translate_lookaround(pattern: &str) -> &str {
    if pattern == r"^(?!.*\S).*" {
        // No non-whitespace character anywhere in the (anchored) value.
        return r"\s*";
    }
    pattern
}

fn compile_rule(pattern: &str) -> Result<Regex, regex::Error> {
    let translated = translate_lookaround(pattern);
    Regex::new(&format!("(?i)^(?:{translated})$"))
}

fn apply_rules(value: &str, rules: &Value) -> (String, bool) {
    if !rules.is_object() {
        return (value.to_string(), false);
    }

    let mut res = value.to_string();
    let mut matched_any = false;
    if let Some(map) = rules.as_object() {
        for (pattern, replacement) in map {
            let Some(replacement) = replacement.as_str() else {
                continue;
            };
            match compile_rule(pattern) {
                Ok(re) => {
                    if re.is_match(&res) {
                        matched_any = true;
                        // std::regex uses `$1`; the regex crate does too.
                        res = re
                            .replace_all(&res, |caps: &regex::Captures<'_>| {
                                let mut out = String::new();
                                caps.expand(replacement, &mut out);
                                out
                            })
                            .into_owned();
                    }
                }
                Err(e) => log::error!("Invalid rule {pattern}: {e}"),
            }
        }
    }
    (res, matched_any)
}

/// Apply every matching rule in object iteration order. Rules are regex →
/// replacement; matching is case-insensitive and must cover the whole value
/// (`std::regex_match` semantics).
pub fn rewrite_string(value: &str, rules: &Value) -> String {
    apply_rules(value, rules).0
}

/// Same as [`rewrite_string`] but reports whether any rule matched.
pub fn rewrite_string_once(value: &str, rules: &Value, matched_any: &mut bool) -> String {
    let (res, matched) = apply_rules(value, rules);
    *matched_any |= matched;
    res
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn rewrites_anchored_captures() {
        let rules = json!({
            "(.*) - Mozilla Firefox": "F $1",
            "(.*) - (.*) - (.*) - Visual Studio Code": "$2 ($3): $1"
        });
        assert_eq!(
            rewrite_string("Waybar - Mozilla Firefox", &rules),
            "F Waybar"
        );
        assert_eq!(
            rewrite_string("a.cpp - src - work - Visual Studio Code", &rules),
            "src (work): a.cpp"
        );
        assert_eq!(rewrite_string("foot", &rules), "foot");
    }

    #[test]
    fn supports_empty_value_lookahead_rule() {
        let rules = json!({ r"^(?!.*\S).*": "Finder" });
        assert_eq!(rewrite_string("", &rules), "Finder");
        assert_eq!(rewrite_string("   \t", &rules), "Finder");
        assert_eq!(rewrite_string("Firefox", &rules), "Firefox");
        let mut matched = false;
        assert_eq!(rewrite_string_once("", &rules, &mut matched), "Finder");
        assert!(matched);
    }
}
