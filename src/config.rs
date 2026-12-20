// config.cpp / config.hpp — JSONC config, includes, output sections.

use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::util::json::JsonParser;

pub const SYSCONFDIR: &str = "/etc";

pub const CONFIG_PATH_ENV: &str = "WAYBAR_CONFIG_DIR";

/// `CONFIG_DIRS`, raw entries; `$XDG_CONFIG_HOME` / `$HOME` are expanded at
/// lookup time (upstream relies on `wordexp`).
pub const CONFIG_DIRS: [&str; 6] = [
    "$XDG_CONFIG_HOME/waybar/",
    "$HOME/.config/waybar/",
    "$HOME/waybar/",
    "/etc/xdg/waybar/",
    "SYSCONFDIR/xdg/waybar/", // SYSCONFDIR "/xdg/waybar/"
    "./resources/",
];

pub fn config_dirs() -> Vec<String> {
    CONFIG_DIRS
        .iter()
        .map(|dir| {
            if let Some(rest) = dir.strip_prefix("SYSCONFDIR") {
                format!("{SYSCONFDIR}{rest}")
            } else {
                (*dir).to_string()
            }
        })
        .collect()
}

#[derive(Clone, Debug, Default)]
pub struct Config {
    config_file_: String,
    config_: Value,
}

/// Expand `~`, `$VAR`, `${VAR}` in `path`, mirroring `wordexp`.
fn expand_vars(path: &str) -> String {
    let mut out = String::new();
    let mut rest = path;

    if let Some(stripped) = rest.strip_prefix('~') {
        if stripped.is_empty() || stripped.starts_with('/') {
            if let Some(home) = std::env::var_os("HOME") {
                out.push_str(&home.to_string_lossy());
                rest = stripped;
            }
        }
    }

    let chars: Vec<char> = rest.chars().collect();
    let mut i = 0usize;
    while i < chars.len() {
        let c = chars[i];
        if c != '$' {
            out.push(c);
            i += 1;
            continue;
        }
        // `$VAR` / `${VAR}`.
        let (var_name, advance) = if i + 1 < chars.len() && chars[i + 1] == '{' {
            let mut j = i + 2;
            let mut name = String::new();
            while j < chars.len() && chars[j] != '}' {
                name.push(chars[j]);
                j += 1;
            }
            (name, j + 1 - i)
        } else {
            let mut j = i + 1;
            let mut name = String::new();
            while j < chars.len() && (chars[j].is_alphanumeric() || chars[j] == '_') {
                name.push(chars[j]);
                j += 1;
            }
            (name, j - i)
        };
        if var_name.is_empty() {
            out.push('$');
            i += 1;
            continue;
        }
        if let Some(value) = std::env::var_os(&var_name) {
            out.push_str(&value.to_string_lossy());
        }
        i += advance;
    }
    out
}

pub fn try_expand_path(base: &str, filename: &str) -> Vec<String> {
    let path = if !filename.is_empty() {
        Path::new(base).join(filename)
    } else {
        PathBuf::from(base)
    };

    log::debug!("Try expanding: {}", path.display());

    let pattern = expand_vars(&path.display().to_string());
    let mut results = Vec::new();

    // `wordexp` also globs; `glob::glob` matches. Keep literal-existing first.
    if Path::new(&pattern).exists() {
        results.push(pattern.clone());
    } else if let Ok(matches) = glob::glob(&pattern) {
        for entry in matches.flatten() {
            let s = entry.display().to_string();
            if Path::new(&s).exists() {
                log::debug!("Found config file: {s}");
                results.push(s);
            }
        }
    }

    results
}

pub fn find_config_path(names: &[&str], dirs: &[String]) -> Option<String> {
    find_config_path_opt(names, dirs)
}

fn find_config_path_opt(names: &[&str], dirs: &[String]) -> Option<String> {
    if let Some(dir) = std::env::var_os(CONFIG_PATH_ENV) {
        let dir = dir.to_string_lossy().into_owned();
        for name in names {
            if let Some(res) = try_expand_path(&dir, name).into_iter().next() {
                return Some(res);
            }
        }
    }

    for dir in dirs {
        for name in names {
            if let Some(res) = try_expand_path(dir, name).into_iter().next() {
                return Some(res);
            }
        }
    }
    None
}

fn find_include_path(name: &str, base: &str, dirs: &[String]) -> Vec<String> {
    // Upstream resolves includes relative to the including file first, then
    // through CONFIG_PATH_ENV and the standard config directories.
    if !base.is_empty() {
        let match0 = try_expand_path(base, name);
        if !match0.is_empty() {
            return match0;
        }
    }
    let match1 = try_expand_path(name, "");
    if !match1.is_empty() {
        return match1;
    }
    if let Some(dir) = std::env::var_os(CONFIG_PATH_ENV) {
        let dir = dir.to_string_lossy().into_owned();
        let res = try_expand_path(&dir, name);
        if !res.is_empty() {
            return res;
        }
    }
    for dir in dirs {
        let res = try_expand_path(dir, name);
        if !res.is_empty() {
            return res;
        }
    }
    Vec::new()
}

fn merge_config(a_config_: &mut Value, b_config_: &Value) {
    if a_config_.is_null() {
        *a_config_ = b_config_.clone();
    } else if a_config_.is_object() && b_config_.is_object() {
        let keys: Vec<String> = match b_config_.as_object() {
            Some(obj) => obj.keys().cloned().collect(),
            None => return,
        };
        for key in keys {
            let b_val = match b_config_.get(&key) {
                Some(v) => v.clone(),
                None => continue,
            };
            let a_has_object = a_config_.get(&key).map(|v| v.is_object()).unwrap_or(false);
            let already_set = a_config_
                .as_object()
                .map(|obj| obj.contains_key(&key))
                .unwrap_or(false);
            if a_has_object && b_val.is_object() {
                if let Some(a_val) = a_config_.get_mut(&key) {
                    merge_config(a_val, &b_val);
                }
            } else if !already_set {
                // do not allow overriding value set by top or previously
                // included config
                if let Some(obj) = a_config_.as_object_mut() {
                    obj.insert(key, b_val);
                }
            } else {
                log::trace!("Option {key} is already set; ignoring value {b_val}");
            }
        }
    } else {
        log::error!("Cannot merge config, conflicting or invalid JSON types");
    }
}

fn setup_config(dst: &mut Value, config_file: &str, depth: i32) -> anyhow::Result<()> {
    if depth > 100 {
        anyhow::bail!("Aborting due to likely recursive include in config files");
    }
    let contents = match std::fs::read_to_string(config_file) {
        Ok(c) => c,
        Err(_) => anyhow::bail!("Can't open config file"),
    };
    let parser = JsonParser::new();
    let mut tmp_config = match parser.parse(&contents) {
        Ok(v) => v,
        Err(e) => anyhow::bail!("Error parsing JSON in {config_file}: {e}"),
    };

    if let Value::Array(parts) = &mut tmp_config {
        for config_part in parts.iter_mut() {
            resolve_config_includes(config_part, config_file, depth)?;
        }
    } else {
        resolve_config_includes(&mut tmp_config, config_file, depth)?;
    }
    merge_config(dst, &tmp_config);
    Ok(())
}

fn resolve_config_includes(
    config: &mut Value,
    config_file: &str,
    depth: i32,
) -> anyhow::Result<()> {
    let base = Path::new(config_file)
        .parent()
        .map(|path| path.display().to_string())
        .unwrap_or_default();
    let includes = config.get("include").cloned();
    match includes {
        Some(Value::Array(list)) => {
            for include in list {
                if let Some(include_str) = include.as_str() {
                    log::info!("Including resource file: {include_str}");
                    let matches = find_include_path(include_str, &base, &config_dirs());
                    if !matches.is_empty() {
                        for match_ in matches {
                            setup_config(config, &match_, depth + 1)?;
                        }
                    } else {
                        log::warn!("Unable to find resource file: {include_str}");
                    }
                }
            }
        }
        Some(Value::String(include_str)) => {
            log::info!("Including resource file: {include_str}");
            let matches = find_include_path(&include_str, &base, &config_dirs());
            if !matches.is_empty() {
                for match_ in matches {
                    setup_config(config, &match_, depth + 1)?;
                }
            } else {
                log::warn!("Unable to find resource file: {include_str}");
            }
        }
        _ => {}
    }
    Ok(())
}

/// `isValidOutput`.
pub fn is_valid_output(
    config: &Value,
    name: &str,
    identifier: &str,
    width: i32,
    height: i32,
) -> bool {
    let is_output_matches = |output: &str| -> bool {
        if let Some(env_name) = output.strip_prefix('$') {
            if let Some(environment_value) = std::env::var_os(env_name) {
                let output_from_env = environment_value.to_string_lossy().into_owned();
                return output_from_env == name || output_from_env == identifier;
            }
            log::warn!("The environment value is unknown: {output}");
        }
        output == name || output == identifier
    };

    if let Some(output_arr) = config.get("output").and_then(|v| v.as_array()) {
        for output_conf in output_arr {
            if let Some(config_output) = output_conf.as_str() {
                if let Some(negated) = config_output.strip_prefix('!') {
                    if is_output_matches(negated) {
                        return false;
                    }
                    continue;
                }
                if is_output_matches(config_output) {
                    return true;
                }
                if config_output.starts_with('*') {
                    return true;
                }
            }
        }
        return false;
    }

    if let Some(config_output) = config.get("output").and_then(|v| v.as_str()) {
        if !config_output.is_empty() {
            if let Some(negated) = config_output.strip_prefix('!') {
                return !is_output_matches(negated);
            }
            return is_output_matches(config_output);
        }
    }

    // if "output-dimensions" is a string, make it an array of size 1.
    let mut output_dimensions = config
        .get("output-dimensions")
        .cloned()
        .unwrap_or(Value::Null);
    if let Value::String(_) = output_dimensions {
        let s = output_dimensions.clone();
        output_dimensions = Value::Array(vec![s]);
    }
    if let Some(dimensions) = output_dimensions.as_array() {
        for dim in dimensions {
            let Some(str_val) = dim.as_str() else {
                continue;
            };
            let original = str_val.to_string();
            let mut str_val = str_val;
            let Some(first_space) = str_val.find(' ') else {
                log::warn!(
                    "Ignoring malformed 'output-dimensions' entry (expected '<dimension> \
                     <comparator> <value>'): '{original}'"
                );
                continue;
            };
            let dimension = &str_val[..first_space];
            str_val = &str_val[first_space + 1..];
            let Some(second_space) = str_val.find(' ') else {
                log::warn!(
                    "Ignoring malformed 'output-dimensions' entry (expected '<dimension> \
                     <comparator> <value>'): '{original}'"
                );
                continue;
            };
            let comparator = &str_val[..second_space];
            let value_str = &str_val[second_space + 1..];
            let value: i32 = match stoi(value_str) {
                Some(v) => v,
                None => {
                    log::warn!(
                        "Ignoring 'output-dimensions' entry with non-integer value: '{original}'"
                    );
                    continue;
                }
            };

            let comparison_value = if dimension == "height" {
                height
            } else if dimension == "width" {
                width
            } else {
                continue;
            };

            if (comparator == "<" && comparison_value >= value)
                || (comparator == ">" && comparison_value <= value)
            {
                return false;
            }
        }
    }
    true
}

/// `std::stoi` leading-int semantic.
fn stoi(text: &str) -> Option<i32> {
    let trimmed = text.trim_start();
    let mut end = 0usize;
    let mut saw_digit = false;
    for (i, c) in trimmed.char_indices() {
        if i == 0 && (c == '-' || c == '+') {
            end = c.len_utf8();
            continue;
        }
        if c.is_ascii_digit() {
            end = i + c.len_utf8();
            saw_digit = true;
        } else {
            break;
        }
    }
    if !saw_digit {
        return None;
    }
    trimmed[..end].parse::<i32>().ok()
}

impl Config {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn get_config(&mut self) -> &mut Value {
        &mut self.config_
    }

    pub fn config(&self) -> &Value {
        &self.config_
    }

    pub fn load(&mut self, config: &str) -> anyhow::Result<()> {
        let dirs = config_dirs();
        let file = if config.is_empty() {
            find_config_path_opt(&["config", "config.jsonc"], &dirs)
        } else {
            Some(config.to_string())
        };
        let Some(file) = file else {
            anyhow::bail!("Missing required resource files");
        };
        self.config_file_ = file.clone();
        log::info!("Using configuration file {file}");
        self.config_ = Value::Null;
        setup_config(&mut self.config_, &file, 0)
    }

    pub fn config_file(&self) -> &str {
        &self.config_file_
    }

    /// `findConfigPath`, searching `CONFIG_DIRS`.
    pub fn find_config_path_global(names: &[&str]) -> Option<String> {
        find_config_path(names, &config_dirs())
    }

    /// `tryExpandPath`.
    pub fn try_expand_path(base: &str, filename: &str) -> Vec<String> {
        try_expand_path(base, filename)
    }

    pub fn get_output_configs(
        &self,
        name: &str,
        identifier: &str,
        width: i32,
        height: i32,
    ) -> Vec<Value> {
        let mut configs = Vec::new();
        if let Value::Array(list) = &self.config_ {
            for config in list {
                if config.is_object() && is_valid_output(config, name, identifier, width, height) {
                    configs.push(config.clone());
                }
            }
        } else if is_valid_output(&self.config_, name, identifier, width, height) {
            configs.push(self.config_.clone());
        }
        configs
    }
}
