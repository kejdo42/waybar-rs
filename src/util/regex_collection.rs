// regex_collection.cpp — prioritized regex → string mapping with a cache.

use std::collections::BTreeMap;

use regex::Regex;
use serde_json::Value;

const MAX_CACHE_ENTRIES: usize = 256;

pub fn default_priority_function(_key: &mut String) -> i32 {
    0
}

struct Rule {
    rule: Regex,
    repr: String,
    priority: i32,
}

pub struct RegexCollection {
    rules: Vec<Rule>,
    cache: BTreeMap<String, String>,
    default_repr: String,
    escape_captures: bool,
}

impl RegexCollection {
    pub fn new<F>(
        map: &Value,
        default_repr: &str,
        priority_function: F,
        escape_captures: bool,
    ) -> Self
    where
        F: Fn(&mut String) -> i32,
    {
        let mut rules = Vec::new();
        if let Some(obj) = map.as_object() {
            for (key, value) in obj {
                let Some(repr) = value.as_str() else {
                    continue;
                };
                let mut key_for_priority = key.clone();
                let priority = priority_function(&mut key_for_priority);
                match Regex::new(&format!("(?i){key}")) {
                    Ok(rule) => rules.push(Rule {
                        rule,
                        repr: repr.to_string(),
                        priority,
                    }),
                    Err(e) => log::error!("Invalid rule '{key}': {e}"),
                }
            }
        } else {
            log::warn!("Mapping is not an object");
        }

        rules.sort_by(|a, b| b.priority.cmp(&a.priority));

        Self {
            rules,
            cache: BTreeMap::new(),
            default_repr: default_repr.to_string(),
            escape_captures,
        }
    }

    fn find_match(&self, value: &str, matched_any: &mut bool) -> String {
        for rule in &self.rules {
            if let Some(caps) = rule.rule.captures(value) {
                *matched_any = true;
                let repr = if self.escape_captures {
                    format_escaped(&caps, &rule.repr)
                } else {
                    let mut out = String::new();
                    caps.expand(&rule.repr, &mut out);
                    out
                };
                return repr;
            }
        }
        value.to_string()
    }

    pub fn get(&mut self, value: &str, matched_any: &mut bool) -> String {
        if let Some(cached) = self.cache.get(value) {
            return cached.clone();
        }

        let mut repr = self.find_match(value, matched_any);
        if !*matched_any {
            repr = self.default_repr.clone();
        }

        if self.cache.len() >= MAX_CACHE_ENTRIES {
            self.cache.clear();
        }
        self.cache.insert(value.to_string(), repr.clone());
        repr
    }

    pub fn get_default(&mut self, value: &str) -> String {
        let mut matched_any = false;
        self.get(value, &mut matched_any)
    }
}

/// Expand `$1`-style captures, doubling braces that come from the matched text
/// so the result can be used as a fmt format string.
fn format_escaped(caps: &regex::Captures<'_>, repr: &str) -> String {
    let mut out = String::new();
    let bytes = repr.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'$' && i + 1 < bytes.len() {
            let mut len = 1usize;
            let next = bytes[i + 1] as char;
            if next == '$' {
                len = 2;
            } else if next.is_ascii_digit() {
                len = if i + 2 < bytes.len() && (bytes[i + 2] as char).is_ascii_digit() {
                    3
                } else {
                    2
                };
            } else if next == '{' {
                // `${name}` — find closing brace.
                if let Some(rel) = repr[i + 2..].find('}') {
                    len = 2 + rel + 1;
                }
            }
            let token = &repr[i..(i + len).min(repr.len())];
            if token == "$$" {
                out.push('$');
            } else {
                let mut expanded = String::new();
                caps.expand(token, &mut expanded);
                for c in expanded.chars() {
                    if c == '{' || c == '}' {
                        out.push(c);
                    }
                    out.push(c);
                }
            }
            i += len;
        } else {
            let ch = repr[i..].chars().next().unwrap_or('\u{FFFD}');
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}
