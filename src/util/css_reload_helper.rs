// css_reload_helper.cpp — watch a stylesheet and its `@import`s.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gio::prelude::*;
use regex::Regex;

const IMPORT_REGEX: &str = r#"@import\s+(?:url\()?(?:"|')([^"')]+)(?:"|')\)?;"#;

/// Watches a CSS file (and imports) and calls `callback(css_file)` when the
/// style changes.
pub struct CssReloadHelper {
    css_file: String,
    callback: Rc<dyn Fn(&str)>,
    file_monitors: Vec<gio::FileMonitor>,
}

impl CssReloadHelper {
    pub fn new(css_file: impl Into<String>, callback: impl Fn(&str) + 'static) -> Self {
        Self {
            css_file: css_file.into(),
            callback: Rc::new(callback),
            file_monitors: Vec::new(),
        }
    }

    pub fn monitor_changes(&mut self) {
        let files = self.parse_imports(&self.css_file);
        for file in files {
            let gio_file = gio::File::for_path(&file);
            let monitor =
                match gio_file.monitor_file(gio::FileMonitorFlags::NONE, gio::Cancellable::NONE) {
                    Ok(m) => m,
                    Err(e) => {
                        log::error!("Failed to create file monitor for path: {file}: {e}");
                        continue;
                    }
                };

            let css_file = self.css_file.clone();
            let callback = Rc::clone(&self.callback);
            monitor.connect_changed(move |_monitor, file, _other, event| {
                // Multiple events are fired on file changed (attributes, write,
                // changes done hint, etc.), only fire for one.
                if event == gio::FileMonitorEvent::ChangesDoneHint {
                    log::debug!(
                        "Reloading style, file changed: {}",
                        file.path()
                            .map(|p| p.display().to_string())
                            .unwrap_or_default()
                    );
                    callback(&css_file);
                }
            });

            self.file_monitors.push(monitor);
        }
    }

    pub fn change_css_file(&mut self, new_css_file: impl Into<String>) {
        self.file_monitors.clear();
        self.css_file = new_css_file.into();
        self.monitor_changes();
    }

    fn parse_imports(&self, css_file: &str) -> Vec<String> {
        let mut imports: HashMap<String, bool> = HashMap::new();

        let css_full_path = self.find_path(css_file);
        if css_full_path.is_empty() {
            log::error!("Failed to find css file: {css_file}");
            return Vec::new();
        }

        log::debug!("Parsing imports for file: {css_full_path}");
        imports.insert(css_full_path, false);

        let mut previous_size;
        let mut max_iterations = 100u32;
        loop {
            previous_size = imports.len();
            let to_parse: Vec<String> = imports
                .iter()
                .filter(|(_, parsed)| !**parsed)
                .map(|(file, _)| file.clone())
                .collect();
            for file in to_parse {
                self.parse_import_file(&file, &mut imports);
            }

            if imports.len() <= previous_size || max_iterations == 0 {
                break;
            }
            max_iterations -= 1;
        }

        imports
            .into_iter()
            .filter_map(|(file, parsed)| {
                if parsed {
                    log::debug!("Adding file to watch list: {file}");
                    Some(file)
                } else {
                    None
                }
            })
            .collect()
    }

    fn parse_import_file(&self, css_file: &str, imports: &mut HashMap<String, bool>) {
        // If the file has already been parsed, skip.
        if imports.get(css_file).copied() == Some(true) {
            return;
        }

        let mut contents = self.get_file_contents(css_file);
        let re = Regex::new(IMPORT_REGEX).expect("static regex");
        while let Some(caps) = re.captures(&contents) {
            let whole = caps.get(0).unwrap();
            let import_file = self.find_path(&caps[1]);
            if !import_file.is_empty() && !imports.contains_key(&import_file) {
                imports.insert(import_file, false);
            }

            contents = contents[whole.end()..].to_string();
        }

        imports.insert(css_file.to_string(), true);
    }

    fn get_file_contents(&self, filename: &str) -> String {
        if filename.is_empty() {
            return String::new();
        }
        std::fs::read_to_string(filename).unwrap_or_default()
    }

    fn find_path(&self, filename: &str) -> String {
        // Try the path and fall back to looking relative to the config.
        let mut result = if Path::new(filename).exists() {
            filename.to_string()
        } else {
            find_config_path(filename).unwrap_or_default()
        };

        // File monitors do not work with symlinks, so resolve them.
        let original = result.clone();
        while Path::new(&result).is_symlink() {
            result = match std::fs::read_link(&result) {
                Ok(target) => target.display().to_string(),
                Err(_) => break,
            };
            // Prevent an infinite cycle.
            if result == original {
                break;
            }
        }

        result
    }
}

/// Mirror of `Config::findConfigPath({filename})` for the stylesheet paths.
fn find_config_path(filename: &str) -> Option<String> {
    let path = PathBuf::from(filename);
    if path.exists() {
        return Some(path.display().to_string());
    }

    let mut candidates = Vec::new();
    if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME") {
        candidates.push(PathBuf::from(xdg).join("waybar"));
    } else if let Some(home) = dirs::home_dir() {
        candidates.push(home.join(".config").join("waybar"));
    }
    if let Some(home) = dirs::home_dir() {
        candidates.push(home.join(".config").join("waybar"));
    }
    candidates.push(PathBuf::from("/etc/waybar"));
    if let Ok(cwd) = std::env::current_dir() {
        candidates.push(cwd.join("waybar"));
    }

    for dir in candidates {
        let candidate = dir.join(&path);
        if candidate.exists() {
            return Some(candidate.display().to_string());
        }
    }
    None
}
