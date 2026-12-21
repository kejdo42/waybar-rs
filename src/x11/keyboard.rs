// x11/keyboard.rs — current XKB layout group, X11 replacement for
// `sway/language`, `hyprland/language`, `niri/language`, `keyboard-state`.

use std::collections::HashMap;
use std::sync::OnceLock;

use x11rb::connection::Connection as _;
use x11rb::protocol::xkb::{self, NameDetail};
use x11rb::protocol::xproto::{ConnectionExt as _, ModMask};
use x11rb::wrapper::ConnectionExt as _;

use crate::a_label::ALabel;
use crate::a_module::{AModuleBase, IModule, ModuleEvent};
use crate::modules::start_periodic;
use crate::util::format::{format as format_args, ArgStore};
use crate::util::sleeper_thread::SleeperThread;
use crate::x11::connection::X11Connection;

pub struct Keyboard {
    pub label_base: ALabel,
    hide_single_layout: bool,
    tooltip_defaults_to_label: bool,
    /// `keyboard-name` from `hyprland/language`. X11 XKB keeps the layout
    /// group per core keyboard, so a per-device filter has no effect. The
    /// value is accepted for config compatibility and logged once.
    #[allow(
        dead_code,
        reason = "parsed for config compatibility; X11 has one core keyboard"
    )]
    keyboard_name: Option<String>,
    applied_class: String,
    #[allow(dead_code, reason = "retained so the periodic worker lives until drop")]
    thread_: SleeperThread,
}

/// Top-level XKB layout metadata from `/usr/share/X11/xkb/rules/evdev.xml`.
/// Keyed by layout code (`us`, `ru`, …) -> (shortDescription, description).
fn xkb_layout_meta() -> &'static HashMap<String, (String, String)> {
    static META: OnceLock<HashMap<String, (String, String)>> = OnceLock::new();
    META.get_or_init(|| {
        let mut map = HashMap::new();
        let Ok(content) = std::fs::read_to_string("/usr/share/X11/xkb/rules/evdev.xml") else {
            return map;
        };
        for segment in content.split("<layout>").skip(1) {
            let Some(segment) = segment.split("</layout>").next() else {
                continue;
            };
            let tag = |name: &str| -> Option<String> {
                let start_tag = format!("<{name}>");
                let end_tag = format!("</{name}>");
                let start = segment.find(&start_tag)? + start_tag.len();
                let end = segment[start..].find(&end_tag)? + start;
                Some(segment[start..end].trim().to_string())
            };
            let Some(code) = tag("name") else {
                continue;
            };
            let brief = tag("shortDescription").unwrap_or_else(|| code.clone());
            let description = tag("description").unwrap_or_else(|| code.clone());
            map.entry(code).or_insert((brief, description));
        }
        map
    })
}

/// `(layout codes, variants)` from the root `_XKB_RULES_NAMES` property.
fn xkb_rules_layouts(x: &X11Connection) -> (Vec<String>, Vec<String>) {
    let Ok(atom) = x.atom("_XKB_RULES_NAMES") else {
        return (Vec::new(), Vec::new());
    };
    let Ok(raw) = x.property_string(x.root(), atom) else {
        return (Vec::new(), Vec::new());
    };
    let fields: Vec<&str> = raw.split('\0').collect();
    let split_list = |index: usize| -> Vec<String> {
        fields
            .get(index)
            .map(|list| {
                list.split(',')
                    .map(|item| item.trim().to_string())
                    .collect()
            })
            .unwrap_or_default()
    };
    (split_list(2), split_list(3))
}

fn infer_layout_code(layout: &str) -> String {
    let lower = layout.to_ascii_lowercase();
    if lower.len() == 2 && lower.chars().all(|c| c.is_ascii_alphabetic()) {
        return lower;
    }
    let language = lower.split([' ', '(', '_', '-']).next().unwrap_or("");
    let mapped = match language {
        "english" => "en",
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
        "hungarian" => "hu",
        "romanian" => "ro",
        "bulgarian" => "bg",
        "serbian" => "sr",
        "croatian" => "hr",
        "slovak" => "sk",
        "slovenian" => "sl",
        "dutch" => "nl",
        "latvian" => "lv",
        "lithuanian" => "lt",
        "estonian" => "et",
        "icelandic" => "is",
        "persian" => "fa",
        "thai" => "th",
        "vietnamese" => "vi",
        "indonesian" => "id",
        "malay" => "ms",
        "hindi" => "hi",
        _ => "",
    };
    if !mapped.is_empty() {
        return mapped.to_string();
    }
    lower.chars().take(2).collect()
}

/// XKB requests are rejected with `BadAccess` until the client negotiates
/// the extension version on its connection.
fn xkb_ready(x: &X11Connection) -> bool {
    xkb::use_extension(&x.conn, 1, 0)
        .ok()
        .and_then(|cookie| cookie.reply().ok())
        .is_some_and(|reply| reply.supported)
}

/// Core-keyboard XKB group names and the active layout group, fetched over a
/// single negotiated connection. Group names are X atoms (`GetAtomName`), not
/// window properties.
fn xkb_state(x: &X11Connection) -> Option<(Vec<String>, usize)> {
    if !xkb_ready(x) {
        return None;
    }
    let group = xkb::get_state(&x.conn, 0x0100)
        .ok()
        .and_then(|cookie| cookie.reply().ok())
        .map(|reply| usize::from(u8::from(reply.group)))
        .unwrap_or(0);
    let names = xkb::get_names(&x.conn, 0x0100, NameDetail::GROUP_NAMES)
        .ok()
        .and_then(|cookie| cookie.reply().ok())
        .map(|reply| {
            reply
                .value_list
                .groups
                .unwrap_or_default()
                .into_iter()
                .map(|atom| {
                    if atom == 0 {
                        String::new()
                    } else {
                        x.conn
                            .get_atom_name(atom)
                            .ok()
                            .and_then(|cookie| cookie.reply().ok())
                            .map(|reply| String::from_utf8_lossy(&reply.name).into_owned())
                            .unwrap_or_default()
                    }
                })
                .collect()
        })
        .unwrap_or_default();
    Some((names, group))
}

/// A two-letter country flag for the layout code, matching the set upstream
/// exposes through `Waybar::country_flag`.
fn country_flag(layout: &str) -> String {
    let code = layout
        .split(['-', '_'])
        .next()
        .unwrap_or(layout)
        .to_ascii_lowercase();
    let mut chars = code.chars();
    let (Some(a), Some(b)) = (chars.next(), chars.next()) else {
        return String::new();
    };
    if !a.is_ascii_alphabetic() || !b.is_ascii_alphabetic() {
        return String::new();
    }
    let regional = |c: char| char::from_u32(0x1F1E6 + (c.to_ascii_uppercase() as u32 - 'A' as u32));
    match (regional(a), regional(b)) {
        (Some(first), Some(second)) => format!("{first}{second}"),
        _ => String::new(),
    }
}

impl Keyboard {
    pub fn new(id: &str, config: &serde_json::Value, module_name: &str) -> Self {
        let label_base = ALabel::new(config, "language", id, "{}", 1, false, false, true);
        let tooltip_defaults_to_label = module_name == "sway/language";
        let hide_single_layout = config
            .get("hide-single-layout")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let keyboard_name = config
            .get("keyboard-name")
            .and_then(|v| v.as_str())
            .map(str::to_string);
        if let Some(name) = keyboard_name.as_deref() {
            log::info!(
                "language: keyboard-name '{name}' is not selectable on X11; using the core keyboard"
            );
        }
        let thread_ = start_periodic(&label_base);
        Self {
            label_base,
            hide_single_layout,
            tooltip_defaults_to_label,
            keyboard_name,
            applied_class: String::new(),
            thread_,
        }
    }

    pub fn current_layout() -> String {
        let Ok(x) = X11Connection::connect() else {
            return String::new();
        };
        let Some((names, group)) = xkb_state(&x) else {
            return String::new();
        };
        names.get(group).cloned().unwrap_or_default()
    }

    pub fn update_inner(&mut self) {
        let x = X11Connection::connect().ok();
        let (names, group) = x
            .as_ref()
            .and_then(xkb_state)
            .unwrap_or_else(|| (Vec::new(), 0));
        let (rule_layouts, rule_variants) = x
            .as_ref()
            .map(xkb_rules_layouts)
            .unwrap_or_else(|| (Vec::new(), Vec::new()));
        let layout_count = names.len().max(rule_layouts.len());
        if self.hide_single_layout && layout_count <= 1 {
            self.label_base.base.event_box.set_visible(false);
            self.label_base.base.update();
            return;
        }
        let xkb_name = names.get(group).cloned().unwrap_or_default();
        let meta = xkb_layout_meta();
        let code = rule_layouts
            .get(group)
            .filter(|code| !code.is_empty())
            .cloned()
            .or_else(|| {
                // Match the XKB group description against evdev.xml.
                meta.iter()
                    .find(|(_, (_, description))| description == &xkb_name)
                    .map(|(code, _)| code.clone())
            })
            .filter(|code| !code.is_empty())
            .unwrap_or_else(|| infer_layout_code(&xkb_name));
        let variant = rule_variants.get(group).cloned().unwrap_or_default();
        let (short_description, xml_description) = meta
            .get(&code)
            .cloned()
            .unwrap_or_else(|| (code.clone(), code.clone()));
        let long = if xkb_name.is_empty() {
            xml_description
        } else {
            xkb_name
        };
        let short = code.clone();
        let flag = country_flag(&code);

        let class = if short.is_empty() {
            short_description.clone()
        } else {
            short.clone()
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

        let long_escaped = glib::markup_escape_text(&long).to_string();
        let config = self.label_base.base.config.clone();
        let find_override = |prefix: &str| -> Option<String> {
            let mut keys = Vec::new();
            if !variant.is_empty() {
                keys.push(format!("{prefix}-{short_description}-{variant}"));
            }
            keys.push(format!("{prefix}-{short_description}"));
            if short != short_description {
                if !variant.is_empty() {
                    keys.push(format!("{prefix}-{short}-{variant}"));
                }
                keys.push(format!("{prefix}-{short}"));
            }
            keys.into_iter().find_map(|key| {
                config
                    .get(&key)
                    .and_then(|v| v.as_str())
                    .map(str::to_string)
            })
        };
        let build_args = |positional: &str| -> ArgStore {
            let mut args = ArgStore::new();
            // Upstream's `format-<lang>` value becomes the positional `{}` arg.
            args.push(positional.to_string());
            args.add("layout", long_escaped.clone());
            args.add("short", short.clone());
            args.add("shortDescription", short_description.clone());
            args.add("long", long_escaped.clone());
            args.add("variant", variant.clone());
            args.add("flag", flag.clone());
            args
        };

        let format_override = find_override("format");
        let args = build_args(format_override.as_deref().unwrap_or(&short));
        let rendered = format_args(&self.label_base.format, &args);
        self.label_base.label.set_markup(&rendered);
        self.label_base.base.event_box.set_visible(true);
        if self.label_base.base.tooltip_enabled() {
            let tooltip_override = find_override("tooltip-format");
            let tooltip_template = config
                .get("tooltip-format")
                .and_then(|v| v.as_str())
                .filter(|value| !value.is_empty());
            let tooltip_args = build_args(tooltip_override.as_deref().unwrap_or(&short));
            let tooltip = match tooltip_template {
                Some(template) => format_args(template, &tooltip_args),
                None if self.tooltip_defaults_to_label => rendered.clone(),
                None => format_args("{long}", &tooltip_args),
            };
            self.label_base.set_tooltip_markup(&tooltip);
        }
        self.label_base.base.update();
    }
}

impl IModule for Keyboard {
    fn handle_toggle(&mut self, e: ModuleEvent) -> bool {
        self.label_base.handle_toggle(e)
    }

    fn base(&self) -> &AModuleBase {
        &self.label_base.base
    }
    fn base_mut(&mut self) -> &mut AModuleBase {
        &mut self.label_base.base
    }

    fn update(&mut self) {
        self.update_inner();
    }

    fn widget(&self) -> &crate::ui::Widget {
        self.label_base.base.event_box.as_ref()
    }

    fn do_action(&mut self, name: &str) {
        if name == "next_layout" {
            let Ok(x) = X11Connection::connect() else {
                return;
            };
            let Some((names, group)) = xkb_state(&x) else {
                return;
            };
            let (rule_layouts, _) = xkb_rules_layouts(&x);
            let count = names.len().max(rule_layouts.len());
            if count > 1 {
                let next = (group + 1) % count;
                let _ = xkb::latch_lock_state(
                    &x.conn,
                    0x0100,
                    ModMask::from(0u16),
                    ModMask::from(0u16),
                    true,
                    xkb::Group::from(next as u8),
                    ModMask::from(0u16),
                    false,
                    0,
                );
                let _ = x.conn.flush();
                let _ = x.conn.sync();
            }
            self.update_inner();
        }
    }
}
