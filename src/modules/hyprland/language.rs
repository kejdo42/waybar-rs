//! hyprland/language — active Hyprland keyboard layout.
//!
//! Queries the initial keymap from `j/devices` (or the `activelayout` IPC
//! event stream), resolves the libxkbregistry-style description into layout
//! code/variant metadata and renders the configured format.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use crate::a_label::ALabel;
use crate::a_module::{AModuleBase, IModule, ModuleEvent};
use crate::modules::hyprland::backend::{Backend, EventCallback, EVENT_RECONNECT};
use crate::util::format::{format as format_args, ArgStore};
use crate::util::sleeper_thread::SleeperThread;
use crate::util::string::to_single_line;

#[derive(Clone, Debug, Default)]
struct Layout {
    full_name: String,
    short_name: String,
    variant: String,
    short_description: String,
}

struct LayoutMeta {
    code: String,
    variant: String,
    brief: String,
}

fn decode_xml_entities(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(index) = rest.find('&') {
        out.push_str(&rest[..index]);
        let after = &rest[index..];
        let Some(end) = after.find(';') else {
            out.push_str(after);
            return out;
        };
        let entity = &after[1..end];
        let decoded = match entity {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            value if value.starts_with("#x") || value.starts_with("#X") => {
                u32::from_str_radix(&value[2..], 16)
                    .ok()
                    .and_then(char::from_u32)
            }
            value if value.starts_with('#') => {
                value[1..].parse::<u32>().ok().and_then(char::from_u32)
            }
            _ => None,
        };
        if let Some(c) = decoded {
            out.push(c);
        } else {
            out.push_str(&after[..=end]);
        }
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    out
}

fn xkb_rules_files() -> Vec<std::path::PathBuf> {
    let mut xkb_roots = Vec::new();
    if let Some(root) = std::env::var_os("XKB_CONFIG_ROOT") {
        xkb_roots.push(std::path::PathBuf::from(root));
    }
    if let Some(dirs) = std::env::var_os("XDG_DATA_DIRS") {
        for dir in std::env::split_paths(&dirs) {
            xkb_roots.push(dir.join("xkb"));
        }
    }
    xkb_roots.push(std::path::PathBuf::from("/usr/share/X11/xkb"));
    xkb_roots.push(std::path::PathBuf::from("/usr/local/share/X11/xkb"));
    xkb_roots.push(std::path::PathBuf::from("/etc/X11/xkb"));
    let mut files = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for root in xkb_roots {
        for file in ["rules/evdev.xml", "rules/evdev.extras.xml"] {
            let path = root.join(file);
            if seen.insert(path.clone()) && path.is_file() {
                files.push(path);
            }
        }
    }
    files
}

fn layout_meta() -> &'static HashMap<String, LayoutMeta> {
    static META: OnceLock<HashMap<String, LayoutMeta>> = OnceLock::new();
    META.get_or_init(|| {
        let mut map = HashMap::new();
        let tag = |segment: &str, name: &str| -> Option<String> {
            let start_tag = format!("<{name}>");
            let end_tag = format!("</{name}>");
            let start = segment.find(&start_tag)? + start_tag.len();
            let end = segment[start..].find(&end_tag)? + start;
            Some(
                decode_xml_entities(segment[start..end].trim())
                    .trim()
                    .to_string(),
            )
        };
        for path in xkb_rules_files() {
            let Ok(content) = std::fs::read_to_string(&path) else {
                continue;
            };
            for segment in content.split("<layout>").skip(1) {
                let Some(segment) = segment.split("</layout>").next() else {
                    continue;
                };
                // Only look at this layout's own configItem, not nested variants.
                let layout_item = segment.split("<variantList>").next().unwrap_or(segment);
                let Some(code) = tag(layout_item, "name") else {
                    continue;
                };
                let brief = tag(layout_item, "shortDescription").unwrap_or_else(|| code.clone());
                let description = tag(layout_item, "description").unwrap_or_else(|| code.clone());
                map.entry(description.clone())
                    .or_insert_with(|| LayoutMeta {
                        code: code.clone(),
                        variant: String::new(),
                        brief: brief.clone(),
                    });
                // Variants inherit the layout code/brief and have their own full
                // description from xkbregistry.
                if let Some(variant_list) = segment.split("<variantList>").nth(1) {
                    for variant in variant_list.split("<variant>").skip(1) {
                        let Some(variant) = variant.split("</variant>").next() else {
                            continue;
                        };
                        let Some(variant_name) = tag(variant, "name") else {
                            continue;
                        };
                        let Some(description) = tag(variant, "description") else {
                            continue;
                        };
                        map.entry(description).or_insert_with(|| LayoutMeta {
                            code: code.clone(),
                            variant: variant_name,
                            brief: brief.clone(),
                        });
                    }
                }
            }
        }
        map
    })
}

fn sanitize_layout_name(value: &str) -> String {
    to_single_line(value).trim().to_string()
}

fn infer_layout_code(description: &str) -> String {
    let lower = description.to_ascii_lowercase();
    let language = lower.split([' ', '(', '_', '-']).next().unwrap_or("");
    let mapped = match language {
        "english" => "us",
        "russian" => "ru",
        "german" => "de",
        "french" => "fr",
        "spanish" => "es",
        "ukrainian" => "uk",
        "polish" => "pl",
        "czech" => "cs",
        "italian" => "it",
        "portuguese" => "pt",
        "swedish" => "sv",
        "norwegian" => "no",
        "danish" => "da",
        "finnish" => "fi",
        "turkish" => "tr",
        "arabic" => "ar",
        "hebrew" => "he",
        "chinese" => "zh",
        "japanese" => "ja",
        "korean" => "ko",
        "greek" => "el",
        "dutch" => "nl",
        "persian" => "fa",
        _ => "",
    };
    if !mapped.is_empty() {
        return mapped.to_string();
    }
    lower.chars().take(2).collect()
}

fn resolve_layout(description: &str) -> Layout {
    let description = sanitize_layout_name(description);
    if let Some(meta) = layout_meta().get(&description) {
        return Layout {
            full_name: description,
            short_name: meta.code.clone(),
            variant: meta.variant.clone(),
            short_description: meta.brief.clone(),
        };
    }
    if description.is_empty() {
        return Layout::default();
    }
    let short = infer_layout_code(&description);
    Layout {
        full_name: description,
        short_name: short.clone(),
        variant: String::new(),
        short_description: short,
    }
}

/// Splits an `activelayout` payload at the last comma outside parentheses.
fn rfind_outside_parens(value: &str, needle: char) -> Option<usize> {
    let mut depth = 0i32;
    let mut found = None;
    for (index, c) in value.char_indices() {
        match c {
            '(' => depth += 1,
            ')' => depth = (depth - 1).max(0),
            c if c == needle && depth == 0 => found = Some(index),
            _ => {}
        }
    }
    found
}

fn parse_devices_layout(devices: &str, keyboard_name: Option<&str>) -> Option<String> {
    // Parse keyboard blocks so the main keyboard (or the configured name) is
    // selected instead of an arbitrary virtual power-button device.
    let mut blocks: Vec<(Option<String>, bool, Option<String>)> = Vec::new();
    let mut name: Option<String> = None;
    let mut is_main = false;
    let mut keymap: Option<String> = None;
    let flush = |blocks: &mut Vec<_>,
                 name: &mut Option<String>,
                 is_main: &mut bool,
                 keymap: &mut Option<String>| {
        if name.is_some() || keymap.is_some() {
            blocks.push((name.take(), std::mem::take(is_main), keymap.take()));
        }
    };
    let lines: Vec<&str> = devices.lines().collect();
    let mut index = 0;
    while index < lines.len() {
        let line = lines[index];
        let trimmed = line.trim_start();
        if line.starts_with('\t')
            && !line.starts_with("\t\t")
            && trimmed.starts_with("Keyboard at ")
        {
            flush(&mut blocks, &mut name, &mut is_main, &mut keymap);
        } else if line.starts_with("\t\t") && !line.starts_with("\t\t\t") {
            // Device name line: two tabs then the name, following "Keyboard at".
            if let Some(previous) = index.checked_sub(1).and_then(|i| lines.get(i)) {
                if previous.trim_start().starts_with("Keyboard at ") {
                    name = Some(trimmed.to_string());
                }
            }
        } else if trimmed.starts_with("active keymap:") {
            keymap = Some(
                trimmed
                    .trim_start_matches("active keymap:")
                    .trim()
                    .to_string(),
            );
        } else if trimmed == "main: yes" {
            is_main = true;
        }
        index += 1;
    }
    flush(&mut blocks, &mut name, &mut is_main, &mut keymap);

    if let Some(wanted) = keyboard_name.filter(|name| !name.is_empty()) {
        if let Some((_, _, Some(keymap))) = blocks
            .iter()
            .find(|(name, _, _)| name.as_deref() == Some(wanted))
        {
            return Some(keymap.clone());
        }
    }
    if let Some((_, _, Some(keymap))) = blocks.iter().find(|(_, main, _)| *main) {
        return Some(keymap.clone());
    }
    blocks
        .into_iter()
        .find_map(|(_, _, keymap)| keymap)
        .or_else(|| {
            let start = devices.find("keymap:")? + "keymap:".len();
            let rest = &devices[start..];
            let end = rest.find(['\n', '\t']).unwrap_or(rest.len());
            Some(rest[..end].trim().to_string())
        })
}

enum LayoutMessage {
    Name(String),
    Reconnect,
}

pub struct Language {
    pub label_base: ALabel,
    layout: Layout,
    keyboard_name: Option<String>,
    applied_class: String,
    pending: Arc<Mutex<Vec<LayoutMessage>>>,
    registration_ids: Vec<usize>,
    #[allow(
        dead_code,
        reason = "retained so the periodic fallback lives until drop"
    )]
    thread_: SleeperThread,
}

impl Language {
    pub fn new(id: &str, config: &serde_json::Value) -> Self {
        let label_base = ALabel::new(config, "language", id, "{}", 1, false, false, true);
        let keyboard_name = config
            .get("keyboard-name")
            .and_then(|v| v.as_str())
            .filter(|name| !name.is_empty())
            .map(str::to_string);
        let ipc = Backend::instance();
        let mut module = Self {
            label_base,
            layout: Layout::default(),
            keyboard_name,
            applied_class: String::new(),
            pending: Arc::new(Mutex::new(Vec::new())),
            registration_ids: Vec::new(),
            thread_: SleeperThread::new(),
        };
        module.init_language();
        module.update_inner();
        let dp = module.label_base.base.dp.clone();
        let keyboard_name = module.keyboard_name.clone();
        let pending = Arc::clone(&module.pending);
        let callback: EventCallback = std::sync::Arc::new(move |event| {
            if event == EVENT_RECONNECT {
                pending.lock().unwrap().push(LayoutMessage::Reconnect);
                dp.emit();
                return;
            }
            let Some((name, payload)) = event.split_once(">>") else {
                return;
            };
            if name != "activelayout" {
                return;
            }
            let Some(separator) = rfind_outside_parens(payload, ',') else {
                return;
            };
            let keyboard = &payload[..separator];
            if let Some(wanted) = keyboard_name.as_deref() {
                if keyboard != wanted {
                    return;
                }
            }
            let layout_name = sanitize_layout_name(&payload[separator + 1..]);
            if layout_name.is_empty() {
                // Virtual keyboards can emit empty layouts; ignore them instead
                // of blanking the module.
                return;
            }
            let meta = layout_meta();
            if !meta.is_empty() && !meta.contains_key(&layout_name) {
                // Unknown layout reported by a virtual device; ignore it.
                return;
            }
            pending
                .lock()
                .unwrap()
                .push(LayoutMessage::Name(layout_name));
            dp.emit();
        });
        module
            .registration_ids
            .push(ipc.register("activelayout", Arc::clone(&callback)));
        module
            .registration_ids
            .push(ipc.register(EVENT_RECONNECT, callback));

        // Slow fallback poll in case the event stream misses a layout change.
        let dp = module.label_base.base.dp.clone();
        let mut thread_ = SleeperThread::new();
        let handle = thread_.handle();
        thread_.set(move || {
            dp.emit();
            handle.sleep_for(std::time::Duration::from_secs(5));
        });
        module.thread_ = thread_;
        let _ = &module.registration_ids;
        module
    }

    fn init_language(&mut self) {
        let ipc = Backend::instance();
        if let Some(devices) = ipc.query("devices") {
            if let Some(layout) = parse_devices_layout(&devices, self.keyboard_name.as_deref()) {
                self.layout = resolve_layout(&layout);
            }
        }
    }

    /// Reads the current layout from Hyprland devices; called on each refresh
    /// as a fallback and on reconnect.
    fn refresh_layout(&mut self) {
        let ipc = Backend::instance();
        if let Some(devices) = ipc.query("devices") {
            if let Some(layout) = parse_devices_layout(&devices, self.keyboard_name.as_deref()) {
                let resolved = resolve_layout(&layout);
                if !resolved.full_name.is_empty() {
                    self.layout = resolved;
                }
            }
        }
    }

    pub fn update_inner(&mut self) {
        let class = if self.layout.short_name.is_empty() {
            self.layout.short_description.clone()
        } else {
            self.layout.short_name.clone()
        };
        if self.applied_class != class {
            if !self.applied_class.is_empty() {
                self.label_base.label.remove_css_class(&self.applied_class);
            }
            if !class.is_empty() {
                self.label_base.label.add_css_class(&class);
            }
            self.applied_class = class;
        }

        let config = self.label_base.base.config.clone();
        let find_override = |prefix: &str| -> Option<String> {
            let mut keys = Vec::new();
            if !self.layout.variant.is_empty() {
                keys.push(format!(
                    "{prefix}-{}-{}",
                    self.layout.short_description, self.layout.variant
                ));
            }
            keys.push(format!("{prefix}-{}", self.layout.short_description));
            keys.into_iter().find_map(|key| {
                config
                    .get(&key)
                    .and_then(|value| value.as_str())
                    .map(str::to_string)
            })
        };

        let escape = |value: &str| glib::markup_escape_text(value).to_string();
        let long = escape(&self.layout.full_name);
        let short = escape(&self.layout.short_name);
        let short_description = escape(&self.layout.short_description);
        let variant = escape(&self.layout.variant);

        let build_args = |override_value: Option<&str>| -> ArgStore {
            let mut args = ArgStore::new();
            if let Some(value) = override_value {
                args.push(value.to_string());
            }
            args.add("long", long.clone());
            args.add("short", short.clone());
            args.add("shortDescription", short_description.clone());
            args.add("variant", variant.clone());
            args
        };

        let format_override = find_override("format");
        let rendered = if format_override.is_some() || !self.label_base.format.is_empty() {
            let args = build_args(format_override.as_deref());
            format_args(&self.label_base.format, &args)
                .trim()
                .to_string()
        } else {
            String::new()
        };

        if self.label_base.format.is_empty() {
            self.label_base.base.event_box.set_visible(false);
        } else {
            self.label_base.label.set_markup(&rendered);
            self.label_base.base.event_box.set_visible(true);
            if self.label_base.base.tooltip_enabled() {
                let tooltip_override = find_override("tooltip-format");
                let tooltip_template = config
                    .get("tooltip-format")
                    .and_then(|v| v.as_str())
                    .unwrap_or("{long}");
                let args = build_args(tooltip_override.as_deref());
                let tooltip = format_args(tooltip_template, &args);
                self.label_base.set_tooltip_markup(tooltip.trim());
            }
        }
        self.label_base.base.update();
    }
}

impl IModule for Language {
    fn handle_toggle(&mut self, event: ModuleEvent) -> bool {
        self.label_base.handle_toggle(event)
    }

    fn base(&self) -> &AModuleBase {
        &self.label_base.base
    }

    fn base_mut(&mut self) -> &mut AModuleBase {
        &mut self.label_base.base
    }

    fn update(&mut self) {
        let messages = std::mem::take(&mut *self.pending.lock().unwrap());
        let had_messages = !messages.is_empty();
        for message in messages {
            match message {
                LayoutMessage::Name(name) => {
                    let resolved = resolve_layout(&name);
                    if !resolved.full_name.is_empty() {
                        self.layout = resolved;
                    }
                }
                LayoutMessage::Reconnect => self.refresh_layout(),
            }
        }
        if !had_messages {
            // Periodic safety poll when the event stream misses a change.
            self.refresh_layout();
        }
        self.update_inner();
    }

    fn widget(&self) -> &crate::ui::Widget {
        self.label_base.base.event_box.as_ref()
    }

    fn do_action(&mut self, _name: &str) {}
}

impl Drop for Language {
    fn drop(&mut self) {
        let ipc = Backend::instance();
        for id in self.registration_ids.drain(..) {
            ipc.unregister(id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        decode_xml_entities, infer_layout_code, parse_devices_layout, rfind_outside_parens,
    };

    #[test]
    fn parses_main_keyboard_active_keymap() {
        let devices = "\tKeyboard at 1:\n\t\tpower-button\n\t\t\tactive keymap: English (US)\n\t\t\tmain: no\n\tKeyboard at 2:\n\t\tat-translated-set-2-keyboard\n\t\t\tactive keymap: Russian\n\t\t\tmain: yes\n";
        assert_eq!(
            parse_devices_layout(devices, None).as_deref(),
            Some("Russian")
        );
        assert_eq!(
            parse_devices_layout(devices, Some("power-button")).as_deref(),
            Some("English (US)")
        );
    }

    #[test]
    fn decodes_xml_entities_in_xkb_descriptions() {
        assert_eq!(decode_xml_entities("The &lt; &gt; key"), "The < > key");
        assert_eq!(decode_xml_entities("A &amp; B &#39;C&#x27;"), "A & B 'C'");
    }

    #[test]
    fn infers_fallback_layout_codes() {
        assert_eq!(infer_layout_code("English (US)"), "us");
        assert_eq!(infer_layout_code("Russian"), "ru");
        assert_eq!(infer_layout_code("Deutsch"), "de");
    }

    #[test]
    fn splits_layout_payload_after_last_comma_outside_parentheses() {
        let payload =
            "ite-tech.-inc.-ite-device(8910)-keyboard,English (US, intl., with dead keys)";
        let separator = rfind_outside_parens(payload, ',').unwrap();
        assert_eq!(
            &payload[..separator],
            "ite-tech.-inc.-ite-device(8910)-keyboard"
        );
        assert_eq!(
            &payload[separator + 1..],
            "English (US, intl., with dead keys)"
        );
    }
}
