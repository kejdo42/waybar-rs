// AAppIconLabel.cpp / AAppIconLabel.hpp — application icons.

use std::path::{Path, PathBuf};

use crate::a_icon_label::AIconLabel;
use crate::a_module::{AModuleBase, IModule, ModuleEvent};
use crate::util::gtk_icon::DefaultGtkIconThemeWrapper;
use crate::util::string::to_lower;

pub struct AAppIconLabel {
    pub icon_label: AIconLabel,
    pub app_icon_size: u32,
    pub update_app_icon: bool,
    pub app_icon_name: String,
}

impl AAppIconLabel {
    pub fn new(
        config: &serde_json::Value,
        name: &str,
        id: &str,
        format: &str,
        interval: u16,
        ellipsize: bool,
        enable_click: bool,
        enable_scroll: bool,
    ) -> Self {
        let icon_label = AIconLabel::new(
            config,
            name,
            id,
            format,
            interval,
            ellipsize,
            enable_click,
            enable_scroll,
        );

        let mut app_icon_size: u32 = 24;
        if let Some(size) = config.get("icon-size").and_then(|v| v.as_u64()) {
            app_icon_size = size as u32;
        }
        icon_label.image.set_pixel_size(app_icon_size as i32);
        // `image_.set_pixel_size`. (AIconLabel already read `icon-size`.)

        Self {
            icon_label,
            app_icon_size,
            update_app_icon: true,
            app_icon_name: String::new(),
        }
    }

    pub fn update_app_icon_name(&mut self, app_identifier: &str, alternative_app_identifier: &str) {
        if !self.icon_enabled() {
            return;
        }

        match get_icon_name(app_identifier, alternative_app_identifier) {
            Some(icon_name) => self.app_icon_name = icon_name,
            None => self.app_icon_name = String::new(),
        }
        self.update_app_icon = true;
    }

    pub fn icon_enabled(&self) -> bool {
        self.icon_label.icon_enabled()
    }

    pub fn update_app_icon(&mut self) {
        if self.update_app_icon || (!self.icon_enabled() && self.icon_label.image.is_visible()) {
            self.update_app_icon = false;
            if self.app_icon_name.is_empty() {
                self.icon_label.image.set_visible(false);
            } else if self.app_icon_name.starts_with('/') {
                let path = Path::new(&self.app_icon_name);
                match crate::ui::gdk::Texture::from_filename(path) {
                    Ok(texture) => {
                        self.icon_label.image.set_paintable(Some(&texture));
                        self.icon_label
                            .image
                            .set_pixel_size(self.app_icon_size as i32);
                        self.icon_label.image.set_visible(true);
                    }
                    Err(e) => {
                        log::warn!("Failed to load app icon {}: {e}", self.app_icon_name);
                        self.icon_label.image.set_visible(false);
                    }
                }
            } else {
                self.icon_label
                    .image
                    .set_icon_name(Some(&self.app_icon_name));
                self.icon_label.image.set_visible(true);
            }
        }
    }
}

fn to_lower_case(input: &str) -> String {
    to_lower(input)
}

fn get_file_by_suffix(dir: &Path, suffix: &str, check_lower_case: bool) -> Option<String> {
    let lowered_suffix = if check_lower_case {
        suffix.to_lowercase()
    } else {
        String::new()
    };
    get_file_by_suffix_inner(dir, suffix, check_lower_case, &lowered_suffix)
}

fn get_file_by_suffix_inner(
    dir: &Path,
    suffix: &str,
    check_lower_case: bool,
    lowered_suffix: &str,
) -> Option<String> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return None;
    };
    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else { continue };
        if ft.is_file() {
            let filename = entry.file_name().to_string_lossy().into_owned();
            if filename.ends_with(suffix)
                || (check_lower_case && filename.ends_with(lowered_suffix))
            {
                return Some(entry.path().display().to_string());
            }
        } else if ft.is_dir() {
            if let Some(found) =
                get_file_by_suffix_inner(&entry.path(), suffix, check_lower_case, lowered_suffix)
            {
                return Some(found);
            }
        }
    }
    None
}

fn get_desktop_file_path(app_identifier: &str, alternative_app_identifier: &str) -> Option<String> {
    if app_identifier.is_empty() {
        return None;
    }

    let mut data_dirs = vec![glib::user_data_dir()];
    data_dirs.extend(glib::system_data_dirs());

    for data_dir in data_dirs {
        let data_app_dir = data_dir.join("applications");
        let desktop_file_suffix = format!("{app_identifier}.desktop");
        // searching for file by suffix catches cases like terminal emulator
        // "foot" where class is "footclient" and desktop file is named
        // "org.codeberg.dnkl.footclient.desktop"
        if let Some(path) = get_file_by_suffix(&data_app_dir, &desktop_file_suffix, true) {
            return Some(path);
        }
        if !alternative_app_identifier.is_empty() {
            let desktop_file_suffix = format!("{alternative_app_identifier}.desktop");
            if let Some(path) = get_file_by_suffix(&data_app_dir, &desktop_file_suffix, true) {
                return Some(path);
            }
        }
    }
    None
}

fn get_icon_name(app_identifier: &str, alternative_app_identifier: &str) -> Option<String> {
    match get_desktop_file_path(app_identifier, alternative_app_identifier) {
        None => {
            // Try some heuristics to find a matching icon.
            if DefaultGtkIconThemeWrapper::has_icon(app_identifier) {
                return Some(app_identifier.to_string());
            }

            let app_identifier_desktop = format!("{app_identifier}-desktop");
            if DefaultGtkIconThemeWrapper::has_icon(&app_identifier_desktop) {
                return Some(app_identifier_desktop);
            }

            if let Some(first_space) = app_identifier.find([' ']) {
                let first_word = to_lower_case(&app_identifier[..first_space]);
                if DefaultGtkIconThemeWrapper::has_icon(&first_word) {
                    return Some(first_word);
                }
            }

            if let Some(first_dash) = app_identifier.find('-') {
                let first_word = to_lower_case(&app_identifier[..first_dash]);
                if DefaultGtkIconThemeWrapper::has_icon(&first_word) {
                    return Some(first_word);
                }
            }

            None
        }
        Some(desktop_file_path) => {
            let key_file = glib::KeyFile::new();
            if let Err(error) =
                key_file.load_from_file(&desktop_file_path, glib::KeyFileFlags::NONE)
            {
                log::warn!("Error while loading desktop file {desktop_file_path}: {error}");
                return None;
            }
            match key_file.string("Desktop Entry", "Icon") {
                Ok(icon) => Some(icon.to_string()),
                Err(error) => {
                    log::warn!(
                        "Error while reading Icon from desktop file {desktop_file_path}: {error}"
                    );
                    None
                }
            }
        }
    }
}

impl IModule for AAppIconLabel {
    fn handle_toggle(&mut self, e: ModuleEvent) -> bool {
        self.icon_label.label_base.handle_toggle(e)
    }

    fn base(&self) -> &AModuleBase {
        &self.icon_label.label_base.base
    }
    fn base_mut(&mut self) -> &mut AModuleBase {
        &mut self.icon_label.label_base.base
    }
    fn update(&mut self) {
        self.update_app_icon();
        self.icon_label.update_inner();
    }

    fn widget(&self) -> &crate::ui::Widget {
        self.icon_label.widget()
    }

    fn do_action(&mut self, name: &str) {
        self.icon_label.do_action(name);
    }
}

// retained type alias parity
pub type AAppIconLabelWidget = crate::ui::Widget;

#[allow(dead_code, reason = "PathBuf parity for downstream callers")]
fn _pathbuf() -> PathBuf {
    PathBuf::new()
}
