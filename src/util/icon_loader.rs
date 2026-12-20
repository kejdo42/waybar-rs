// icon_loader.cpp — desktop-entry lookup and icon loading.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use crate::ui::prelude::*;

use crate::util::gtk_icon::DefaultGtkIconThemeWrapper;
use crate::util::string::trim;

pub struct IconLoader {
    custom_icon_themes: Vec<RefCell<crate::ui::IconTheme>>,
    default_icon_theme: RefCell<crate::ui::IconTheme>,
}

impl IconLoader {
    pub fn new() -> Self {
        Self {
            custom_icon_themes: Vec::new(),
            default_icon_theme: RefCell::new(crate::ui::IconTheme::new()),
        }
    }

    fn search_prefix() -> &'static Vec<String> {
        static PREFIXES: OnceLock<Vec<String>> = OnceLock::new();
        PREFIXES.get_or_init(|| {
            let mut prefixes = Vec::new();

            if let Some(home_dir) = std::env::var_os("HOME") {
                let home_dir = home_dir.to_string_lossy();
                if !home_dir.is_empty() {
                    prefixes.push(format!("{home_dir}/.local/share/"));
                }
            }

            match std::env::var("XDG_DATA_DIRS") {
                Ok(dirs) => {
                    let mut start = 0usize;
                    loop {
                        let end = dirs[start..].find(':').map(|i| i + start);
                        let p = &dirs[start..end.unwrap_or(dirs.len())];
                        prefixes.push(format!("{}/", trim(p)));
                        match end {
                            Some(end) => start = end + 1,
                            None => break,
                        }
                    }
                }
                Err(_) => {
                    prefixes.push("/usr/share/".to_string());
                    prefixes.push("/usr/local/share/".to_string());
                }
            }

            for p in &prefixes {
                log::debug!("Using 'desktop' search path prefix: {p}");
            }

            prefixes
        })
    }

    /// Lazily-built index of installed `.desktop` entries by lowercase
    /// desktop id and `StartupWMClass`. Scanning the 200+ files once avoids
    /// repeated `g_desktop_app_info_search()` full scans on cold startup.
    fn desktop_index() -> &'static HashMap<String, PathBuf> {
        static INDEX: OnceLock<HashMap<String, PathBuf>> = OnceLock::new();
        INDEX.get_or_init(|| {
            let mut map: HashMap<String, PathBuf> = HashMap::new();
            for prefix in Self::search_prefix() {
                let dir = Path::new(prefix).join("applications");
                let Ok(entries) = std::fs::read_dir(&dir) else {
                    continue;
                };
                let mut paths: Vec<PathBuf> = entries
                    .flatten()
                    .map(|entry| entry.path())
                    .filter(|path| path.extension().is_some_and(|ext| ext == "desktop"))
                    .collect();
                paths.sort();
                for path in paths {
                    let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) else {
                        continue;
                    };
                    map.entry(stem.to_lowercase())
                        .or_insert_with(|| path.clone());
                    let Ok(content) = std::fs::read_to_string(&path) else {
                        continue;
                    };
                    let mut in_entry = false;
                    for line in content.lines() {
                        let line = line.trim();
                        if line.starts_with('[') && line.ends_with(']') {
                            in_entry = line.eq_ignore_ascii_case("[Desktop Entry]");
                            continue;
                        }
                        if !in_entry {
                            continue;
                        }
                        if let Some(value) = line.strip_prefix("StartupWMClass=") {
                            let value = value.trim().trim_matches('"').to_lowercase();
                            if !value.is_empty() {
                                map.entry(value).or_insert_with(|| path.clone());
                            }
                        }
                    }
                }
            }
            map
        })
    }

    fn get_app_info_by_name(app_id: &str) -> Option<gio::DesktopAppInfo> {
        // App ids come from other clients: they name a desktop entry and are
        // never a path.
        if app_id.is_empty() || app_id.contains('/') {
            return None;
        }

        let app_folders = [
            "",
            "applications/",
            "applications/kde/",
            "applications/org.kde.",
        ];
        let suffixes = ["", ".desktop"];

        for prefix in Self::search_prefix() {
            for folder in app_folders {
                for suffix in suffixes {
                    let filename = format!("{prefix}{folder}{app_id}{suffix}");
                    if Path::new(&filename).is_file() {
                        if let Some(info) = gio::DesktopAppInfo::from_filename(&filename) {
                            return Some(info);
                        }
                    }
                }
            }
        }
        let key = app_id.trim_end_matches(".desktop").to_lowercase();
        if let Some(path) = Self::desktop_index().get(&key) {
            if let Some(info) = gio::DesktopAppInfo::from_filename(path) {
                return Some(info);
            }
        }
        None
    }

    fn get_desktop_app_info(
        app_id: &str,
        search_words_left: &mut u32,
    ) -> Option<gio::DesktopAppInfo> {
        thread_local! {
            static CACHE: RefCell<HashMap<String, Option<gio::DesktopAppInfo>>> =
                RefCell::new(HashMap::new());
        }
        if let Some(hit) = CACHE.with(|cache| cache.borrow().get(app_id).cloned()) {
            return hit;
        }
        let result = Self::get_desktop_app_info_uncached(app_id, search_words_left);
        CACHE.with(|cache| {
            cache
                .borrow_mut()
                .insert(app_id.to_string(), result.clone());
        });
        result
    }

    fn get_desktop_app_info_uncached(
        app_id: &str,
        search_words_left: &mut u32,
    ) -> Option<gio::DesktopAppInfo> {
        if let Some(app_info) = Self::get_app_info_by_name(app_id) {
            return Some(app_info);
        }

        // The search walks the index of every installed application once per
        // word of `app_id`. `g_str_tokenize_and_fold` is approximated by
        // splitting on non-alphanumeric characters; only the bound is needed.
        let n_search_words = app_id
            .split(|c: char| !c.is_alphanumeric())
            .filter(|word| !word.is_empty())
            .count() as u32;
        if n_search_words == 0 || n_search_words > *search_words_left {
            return None;
        }
        *search_words_left -= n_search_words;

        let mut desktop_file = String::new();
        let desktop_list = gio::DesktopAppInfo::search(app_id);
        if let Some(first) = desktop_list.first() {
            for candidate in first {
                if desktop_file.is_empty() {
                    desktop_file = candidate.to_string();
                } else {
                    let Some(tmp_info) = gio::DesktopAppInfo::new(candidate) else {
                        // see https://github.com/Alexays/Waybar/issues/1446
                        continue;
                    };
                    if tmp_info.startup_wm_class().as_deref() == Some(app_id) {
                        desktop_file = candidate.to_string();
                        break;
                    }
                }
            }
        }

        if desktop_file.is_empty() {
            return None;
        }
        Self::get_app_info_by_name(&desktop_file)
    }

    fn get_icon_name_from_icon_theme(
        icon_theme: &mut crate::ui::IconTheme,
        app_id: &str,
    ) -> Option<String> {
        if icon_theme.has_icon(app_id) {
            Some(app_id.to_string())
        } else {
            None
        }
    }

    fn image_load_icon_with_theme(
        image: &crate::ui::Image,
        icon_theme: &mut crate::ui::IconTheme,
        app_info: Option<&gio::DesktopAppInfo>,
        size: i32,
    ) -> bool {
        let mut ret_icon_name = "unknown".to_string();
        if let Some(app_info) = app_info {
            let icon_name = app_info
                .startup_wm_class()
                .and_then(|wm| Self::get_icon_name_from_icon_theme(icon_theme, &wm));
            if let Some(icon_name) = icon_name {
                ret_icon_name = icon_name;
            } else if let Some(icon) = app_info.icon() {
                if let Some(name) = icon.to_string() {
                    ret_icon_name = name.to_string();
                }
            }
        }

        let scaled_icon_size = size * image.scale_factor().max(1);
        image.set_pixel_size(size);

        if let Some(path) = icon_theme.resolve(&ret_icon_name) {
            image.set_from_file(Some(&path));
            return true;
        }

        if Path::new(&ret_icon_name).exists() {
            image.set_from_file(Some(Path::new(&ret_icon_name)));
            return true;
        }

        if let Some(texture) =
            DefaultGtkIconThemeWrapper::load_icon("image-missing", scaled_icon_size)
        {
            image.set_paintable(Some(&texture));
            image.set_pixel_size(size);
            return true;
        }

        false
    }

    pub fn add_custom_icon_theme(&mut self, theme_name: &str) {
        let mut icon_theme = crate::ui::IconTheme::new();
        icon_theme.set_theme_name(theme_name);
        self.custom_icon_themes.push(RefCell::new(icon_theme));
        log::debug!("Use custom icon theme: {theme_name}");
    }

    pub fn image_load_icon(
        &self,
        image: &crate::ui::Image,
        app_info: Option<&gio::DesktopAppInfo>,
        size: i32,
    ) -> bool {
        for icon_theme in &self.custom_icon_themes {
            if Self::image_load_icon_with_theme(image, &mut icon_theme.borrow_mut(), app_info, size)
            {
                return true;
            }
        }
        Self::image_load_icon_with_theme(
            image,
            &mut self.default_icon_theme.borrow_mut(),
            app_info,
            size,
        )
    }

    /// Loads an icon by its theme name directly, without a desktop entry.
    /// Used by the X11 taskbar for clients whose window class already maps to
    /// an installed icon but has no matching `.desktop` file.
    pub fn image_load_icon_by_name(
        &self,
        image: &crate::ui::Image,
        icon_name: &str,
        size: i32,
    ) -> bool {
        if icon_name.is_empty() {
            return false;
        }
        let load = |theme: &mut crate::ui::IconTheme| -> bool {
            let Some(path) = theme.resolve(icon_name) else {
                return false;
            };
            image.set_pixel_size(size);
            image.set_from_file(Some(&path));
            true
        };
        for theme in &self.custom_icon_themes {
            if load(&mut theme.borrow_mut()) {
                return true;
            }
        }
        load(&mut self.default_icon_theme.borrow_mut())
    }

    pub fn get_app_info_from_app_id_list(app_id_list: &str) -> Option<gio::DesktopAppInfo> {
        // Bounds the cost of the desktop app searches of the whole list,
        // whatever its shape.
        let mut search_words_left: u32 = 32;

        // Wayfire sends a list of app-ids in space-separated format, other
        // compositors send a single app-id. The list comes from other clients
        // and a miss costs hundreds of file probes on the main thread, so only
        // the first entries are tried.
        let mut seen: HashSet<String> = HashSet::new();
        for app_id in app_id_list.split_whitespace().take(8) {
            let lower_app_id = app_id.to_lowercase();
            let after_dot = app_id
                .rfind('.')
                .map(|pos| &app_id[pos + 1..])
                .unwrap_or(app_id);
            let before_dash = app_id.find('-').map(|pos| &app_id[..pos]).unwrap_or(app_id);
            for candidate in [app_id, lower_app_id.as_str(), after_dot, before_dash] {
                if candidate.is_empty() || !seen.insert(candidate.to_string()) {
                    continue;
                }
                if let Some(app_info) =
                    Self::get_desktop_app_info(candidate, &mut search_words_left)
                {
                    return Some(app_info);
                }
            }
        }
        None
    }
}

impl Default for IconLoader {
    fn default() -> Self {
        Self::new()
    }
}
