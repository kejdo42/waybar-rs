// mpris.cpp — media players over the MPRIS2 D-Bus interface.

use std::collections::HashMap;

use crate::ui::prelude::*;

use crate::a_label::ALabel;
use crate::a_module::{AModuleBase, EventType, IModule, ModuleEvent};
use crate::modules::start_periodic;
use crate::util::format::{format as format_args, ArgStore};

const DEFAULT_FORMAT: &str = "{player} ({status}): {dynamic}";

/// playerctl's `PlayerctlPlayerName.name`: the first dot-separated segment
/// after the MPRIS bus prefix (`org.mpris.MediaPlayer2.firefox.instance1` ->
/// `firefox`). CSS classes, fixed-player matching and `player-icons` keys all
/// use this short name upstream.
fn player_short_name(bus_name: &str) -> String {
    let rest = bus_name
        .strip_prefix("org.mpris.MediaPlayer2.")
        .unwrap_or(bus_name);
    rest.split('.').next().unwrap_or(rest).to_string()
}

/// Extracts a metadata string. MPRIS string fields are usually `s`, but
/// `xesam:artist` / `xesam:albumArtist` are `as`; playerctl joins those with
/// `", "`.
fn metadata_string(metadata: &HashMap<String, glib::Variant>, key: &str) -> String {
    let Some(value) = metadata.get(key) else {
        return String::new();
    };
    if let Some(text) = value.get::<String>() {
        return text;
    }
    if let Some(items) = value.get::<Vec<String>>() {
        return items.join(", ");
    }
    String::new()
}

#[cfg(test)]
mod helper_tests {
    use super::player_short_name;

    #[test]
    fn player_short_name_matches_playerctl_name() {
        assert_eq!(
            player_short_name("org.mpris.MediaPlayer2.firefox.instance123"),
            "firefox"
        );
        assert_eq!(
            player_short_name("org.mpris.MediaPlayer2.spotify"),
            "spotify"
        );
        assert_eq!(player_short_name("custom"), "custom");
    }
}

struct MprisSubscriptions {
    connection: gio::DBusConnection,
    ids: Vec<gio::SignalSubscriptionId>,
}

impl Drop for MprisSubscriptions {
    fn drop(&mut self) {
        for id in self.ids.drain(..) {
            self.connection.signal_unsubscribe(id);
        }
    }
}

pub struct Mpris {
    pub label_base: ALabel,
    last_player_class: Option<String>,
    _subscriptions: Option<MprisSubscriptions>,
    _thread: crate::util::sleeper_thread::SleeperThread,
}

fn format_time(seconds: i64, truncate_hours: bool) -> String {
    let seconds = seconds.max(0);
    let hours = seconds / 3600;
    let minutes = (seconds % 3600) / 60;
    let secs = seconds % 60;
    // `mpris.cpp` always stores `{:02}:{:02}:{:02}`; `getLengthStr(.., true)`
    // strips exactly the leading `00:`.
    let full = format!("{hours:02}:{minutes:02}:{secs:02}");
    if truncate_hours && hours == 0 {
        full[3..].to_string()
    } else {
        full
    }
}

impl Mpris {
    pub fn new(id: &str, config: &serde_json::Value) -> Self {
        let label_base = ALabel::new(config, "mpris", id, DEFAULT_FORMAT, 5, false, true, true);
        let _thread = start_periodic(&label_base);
        let subscriptions = Self::bus().map(|connection| {
            let mut ids = Vec::new();
            let dp = label_base.base.dp.clone();
            ids.push(connection.signal_subscribe(
                Some("org.freedesktop.DBus"),
                Some("org.freedesktop.DBus"),
                Some("NameOwnerChanged"),
                Some("/org/freedesktop/DBus"),
                Some("org.mpris.MediaPlayer2."),
                gio::DBusSignalFlags::NONE,
                move |_conn, _sender, _path, _iface, _signal, _params| {
                    dp.emit();
                },
            ));
            let dp = label_base.base.dp.clone();
            ids.push(connection.signal_subscribe(
                None,
                Some("org.freedesktop.DBus.Properties"),
                Some("PropertiesChanged"),
                Some("/org/mpris/MediaPlayer2"),
                Some("org.mpris.MediaPlayer2.Player"),
                gio::DBusSignalFlags::NONE,
                move |_conn, _sender, _path, _iface, _signal, _params| {
                    dp.emit();
                },
            ));
            MprisSubscriptions { connection, ids }
        });
        Self {
            label_base,
            last_player_class: None,
            _subscriptions: subscriptions,
            _thread,
        }
    }

    fn bus() -> Option<gio::DBusConnection> {
        gio::bus_get_sync(gio::BusType::Session, None::<&gio::Cancellable>).ok()
    }

    fn players(bus: &gio::DBusConnection, ignored: &[String]) -> Vec<String> {
        bus.call_sync(
            Some("org.freedesktop.DBus"),
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
            "ListNames",
            None::<&glib::Variant>,
            None,
            gio::DBusCallFlags::NONE,
            1500,
            None::<&gio::Cancellable>,
        )
        .ok()
        .and_then(|reply| reply.child_value(0).get::<Vec<String>>())
        .unwrap_or_default()
        .into_iter()
        .filter(|name| name.starts_with("org.mpris.MediaPlayer2."))
        .filter(|name| {
            let short = player_short_name(name);
            let instance = name.strip_prefix("org.mpris.MediaPlayer2.").unwrap_or(name);
            !ignored
                .iter()
                .any(|part| part == &short || part == name || part == instance)
        })
        .collect()
    }

    fn ignored_players(&self) -> Vec<String> {
        self.label_base
            .base
            .config
            .get("ignored-players")
            .and_then(|v| v.as_array())
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| item.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default()
    }

    fn select_player(&self, players: Vec<String>) -> Option<String> {
        let wanted = self
            .label_base
            .base
            .config
            .get("player")
            .and_then(|v| v.as_str());
        match wanted {
            Some(wanted) => players
                .iter()
                .find(|name| {
                    let name = name.as_str();
                    let instance = name.strip_prefix("org.mpris.MediaPlayer2.").unwrap_or(name);
                    instance == wanted || name == wanted || player_short_name(name) == wanted
                })
                .cloned(),
            None => players.first().cloned(),
        }
    }

    fn hide(&mut self) {
        self.label_base.base.event_box.set_visible(false);
        self.label_base.label.set_label("");
        for class in ["playing", "paused", "stopped"] {
            self.label_base.label.remove_css_class(class);
        }
        if let Some(class) = self.last_player_class.take() {
            self.label_base.label.remove_css_class(&class);
        }
        self.label_base.base.update();
    }

    fn property(bus: &gio::DBusConnection, player: &str, key: &str) -> Option<glib::Variant> {
        let params = glib::Variant::tuple_from_iter([
            "org.mpris.MediaPlayer2.Player".to_variant(),
            key.to_variant(),
        ]);
        bus.call_sync(
            Some(player),
            "/org/mpris/MediaPlayer2",
            "org.freedesktop.DBus.Properties",
            "Get",
            Some(&params),
            None,
            gio::DBusCallFlags::NONE,
            1500,
            None::<&gio::Cancellable>,
        )
        .ok()
        .and_then(|reply| reply.child_value(0).get::<glib::Variant>())
    }

    fn call(bus: &gio::DBusConnection, player: &str, method: &str) {
        let _ = bus.call_sync(
            Some(player),
            "/org/mpris/MediaPlayer2",
            "org.mpris.MediaPlayer2.Player",
            method,
            None::<&glib::Variant>,
            None,
            gio::DBusCallFlags::NONE,
            1500,
            None::<&gio::Cancellable>,
        );
    }

    pub fn update_inner(&mut self) {
        let Some(bus) = Self::bus() else {
            self.hide();
            return;
        };
        let players = Self::players(&bus, &self.ignored_players());
        let Some(player) = self.select_player(players) else {
            self.hide();
            return;
        };

        let status = Self::property(&bus, &player, "PlaybackStatus")
            .and_then(|v| v.get::<String>())
            .unwrap_or_else(|| "Stopped".to_string());
        let class = match status.as_str() {
            "Playing" => "playing",
            "Paused" => "paused",
            _ => "stopped",
        };
        if class == "stopped" {
            // mpris.cpp returns before rendering stopped players, leaving the
            // previous visibility/content untouched.
            return;
        }
        for old in ["playing", "paused", "stopped"] {
            self.label_base.label.remove_css_class(old);
        }
        self.label_base.label.add_css_class(class);
        let player_short = player_short_name(&player);
        if self.last_player_class.as_deref() != Some(player_short.as_str()) {
            if let Some(old) = self.last_player_class.replace(player_short.clone()) {
                self.label_base.label.remove_css_class(&old);
            }
            self.label_base.label.add_css_class(&player_short);
        }

        let metadata: HashMap<String, glib::Variant> = Self::property(&bus, &player, "Metadata")
            .and_then(|v| v.get::<HashMap<String, glib::Variant>>())
            .unwrap_or_default();
        let string_field = |key: &str| -> String { metadata_string(&metadata, key) };
        let config = &self.label_base.base.config;
        let ellipsis = config
            .get("ellipsis")
            .and_then(|v| v.as_str())
            .unwrap_or("…");
        let truncate = |value: &str, key: &str| -> String {
            match config.get(key).and_then(|v| v.as_i64()) {
                Some(max) if max == 0 => String::new(),
                Some(max) if max > 0 => {
                    crate::util::string::truncate(value, max as usize, ellipsis)
                }
                _ => value.to_string(),
            }
        };
        let album_artist = string_field("xesam:albumArtist");
        let prefer_album_artist = config
            .get("prefer-album-artist")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let raw_artist = string_field("xesam:artist").trim().to_string();
        let artist_raw = if prefer_album_artist && !album_artist.is_empty() {
            album_artist.clone()
        } else {
            raw_artist
        };
        let album_raw = string_field("xesam:album");
        let title_raw = string_field("xesam:title");
        let tooltip_len_limits = config
            .get("enable-tooltip-len-limits")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let escape = |value: &str| glib::markup_escape_text(value).to_string();
        let artist = truncate(&artist_raw, "artist-len");
        let truncated_album_artist = truncate(&album_artist, "album-len");
        let album = truncate(&album_raw, "album-len");
        let title = truncate(&title_raw, "title-len");
        // Upstream runs player/metadata strings through markup escaping so
        // `&`, `<`, `>` in song titles or player names render literally.
        let artist_escaped = escape(&artist);
        let artist_raw_escaped = escape(&artist_raw);
        let album_artist_escaped = escape(&truncated_album_artist);
        let album_escaped = escape(&album);
        let album_raw_escaped = escape(&album_raw);
        let title_escaped = escape(&title);
        let title_raw_escaped = escape(&title_raw);
        let player_escaped = escape(&player_short);
        let length: i64 = metadata
            .get("mpris:length")
            .and_then(|v| v.get::<i64>())
            .unwrap_or(0)
            / 1_000_000;
        let position: i64 = Self::property(&bus, &player, "Position")
            .and_then(|v| v.get::<i64>())
            .unwrap_or(0)
            / 1_000_000;

        let mut args = ArgStore::new();
        args.add("player", player_escaped.clone());
        args.add("status", class);
        args.add("artist", &artist_escaped);
        args.add("albumArtist", &album_artist_escaped);
        args.add("album", &album_escaped);
        args.add("title", &title_escaped);
        let truncate_hours = config
            .get("truncate-hours")
            .and_then(|v| v.as_bool())
            .unwrap_or(true);
        let label_length = format_time(length, truncate_hours);
        let label_position = format_time(position, truncate_hours && label_length.len() < 6);
        args.add("length", &label_length);
        args.add("position", &label_position);

        // `{dynamic}`: tags in `dynamic-order`, fitted into `dynamic-len`.
        let dynamic_order: Vec<String> = config
            .get("dynamic-order")
            .and_then(|v| v.as_array())
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| item.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_else(|| {
                ["title", "artist", "album", "position", "length"]
                    .iter()
                    .map(|item| (*item).to_string())
                    .collect()
            });
        let separator = config
            .get("dynamic-separator")
            .and_then(|v| v.as_str())
            .unwrap_or(" - ");
        let dynamic_len = config
            .get("dynamic-len")
            .and_then(|v| v.as_u64())
            .unwrap_or(0) as usize;
        // "dynamic-priority" has been kept for backward compatibility;
        // `dynamic-importance-order` wins when both are arrays.
        let priority_array = config
            .get("dynamic-importance-order")
            .and_then(|v| v.as_array())
            .or_else(|| config.get("dynamic-priority").and_then(|v| v.as_array()));
        let dynamic_importance: Vec<String> = priority_array
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| item.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_else(|| dynamic_order.clone());
        // `getDynamicStr(info, truncated, ..)`: per-field truncation and the
        // `dynamic-len` fitting only apply when `truncated` is true.
        let build_dynamic = |truncated: bool| -> String {
            let value_of = |field: &str| -> String {
                match field {
                    "title" if truncated => title.clone(),
                    "title" => title_raw.clone(),
                    "artist" if truncated => artist.clone(),
                    "artist" => artist_raw.clone(),
                    "album" if truncated => album.clone(),
                    "album" => album_raw.clone(),
                    "position" => format_time(position, truncate_hours && truncated),
                    "length" => format_time(length, truncate_hours && truncated),
                    _ => String::new(),
                }
            };
            let escape_field = |field: &str, value: String| -> String {
                match field {
                    "title" | "artist" | "album" => escape(&value),
                    _ => value,
                }
            };
            let mut parts: Vec<(String, String)> = dynamic_order
                .iter()
                .map(|field| (field.clone(), value_of(field)))
                .filter(|(_, value)| !value.is_empty())
                .map(|(field, value)| {
                    let escaped = escape_field(&field, value);
                    (field, escaped)
                })
                .collect();
            if truncated && dynamic_len > 0 {
                // Truncate the least important tag first, as documented.
                for field in dynamic_importance.iter().rev() {
                    let current: String = parts
                        .iter()
                        .map(|(_, value)| value.as_str())
                        .collect::<Vec<_>>()
                        .join(separator);
                    if crate::util::utf8_string::utf8_width(&current) <= dynamic_len {
                        break;
                    }
                    if let Some(entry) = parts.iter_mut().find(|(name, _)| name == field) {
                        let rendered = entry.1.clone();
                        entry.1 = crate::util::string::truncate(&rendered, dynamic_len, ellipsis);
                    }
                }
            }
            parts
                .iter()
                .map(|(_, value)| value.as_str())
                .collect::<Vec<_>>()
                .join(separator)
        };
        args.add("dynamic", build_dynamic(true));
        let icon_for = |map_key: &str, key: &str| -> Option<String> {
            config
                .get(map_key)
                .and_then(|map| map.get(key))
                .and_then(|v| v.as_str())
                .map(str::to_string)
        };
        let icon_from_json = |map_key: &str, key: &str| -> String {
            icon_for(map_key, key)
                .or_else(|| icon_for(map_key, "default"))
                .unwrap_or_default()
        };
        let player_icon = icon_from_json("player-icons", &player_short);
        let status_icon = icon_from_json("status-icons", class);
        args.add("player_icon", player_icon.clone());
        args.add("status_icon", status_icon.clone());
        let icon = if !status_icon.is_empty() {
            status_icon.clone()
        } else if !player_icon.is_empty() {
            player_icon.clone()
        } else {
            icon_for("player-icons", class)
                .or_else(|| icon_for("player-icons", &player_short))
                .unwrap_or_else(|| self.label_base.get_icon(0, class, 1))
        };
        args.add("icon", icon);
        let status_format_key = format!("format-{class}");
        let template = config
            .get(&status_format_key)
            .and_then(|v| v.as_str())
            .filter(|value| !value.is_empty())
            .unwrap_or(self.label_base.format.as_str());
        let rendered = format_args(template, &args);
        self.label_base.label.set_markup(&rendered);

        let hide_on_paused = config
            .get("hide-on-paused")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        self.label_base
            .base
            .event_box
            .set_visible(!(hide_on_paused && class == "paused"));

        if self.label_base.base.tooltip_enabled() {
            let tooltip_key = format!("tooltip-format-{class}");
            let base_tooltip = config
                .get("tooltip-format")
                .and_then(|v| v.as_str())
                .unwrap_or(DEFAULT_FORMAT);
            let tooltip_template = config
                .get(&tooltip_key)
                .and_then(|v| v.as_str())
                .filter(|value| !value.is_empty())
                .unwrap_or(base_tooltip);
            // Tooltip truncation is opt-in (`enable-tooltip-len-limits`).
            // Length/position switch to the full `HH:MM:SS` form unless
            // the label form is already longer than five characters.
            let mut tooltip_args = ArgStore::new();
            tooltip_args.add("player", player_escaped.clone());
            tooltip_args.add("status", class);
            tooltip_args.add(
                "artist",
                if tooltip_len_limits {
                    &artist_escaped
                } else {
                    &artist_raw_escaped
                },
            );
            tooltip_args.add("albumArtist", &album_artist_escaped);
            tooltip_args.add(
                "album",
                if tooltip_len_limits {
                    &album_escaped
                } else {
                    &album_raw_escaped
                },
            );
            tooltip_args.add(
                "title",
                if tooltip_len_limits {
                    &title_escaped
                } else {
                    &title_raw_escaped
                },
            );
            let length = if tooltip_len_limits || label_length.len() > 5 {
                label_length.clone()
            } else {
                format_time(length, false)
            };
            let position = if tooltip_len_limits || label_position.len() > 5 {
                label_position.clone()
            } else {
                format_time(position, false)
            };
            tooltip_args.add("length", length);
            tooltip_args.add("position", position);
            tooltip_args.add("dynamic", build_dynamic(tooltip_len_limits));
            tooltip_args.add("player_icon", player_icon.clone());
            tooltip_args.add("status_icon", status_icon.clone());
            tooltip_args.add(
                "icon",
                if !status_icon.is_empty() {
                    status_icon.clone()
                } else if !player_icon.is_empty() {
                    player_icon.clone()
                } else {
                    icon_for("player-icons", class)
                        .or_else(|| icon_for("player-icons", &player_short))
                        .unwrap_or_else(|| self.label_base.get_icon(0, class, 1))
                },
            );
            let tooltip = format_args(tooltip_template, &tooltip_args);
            self.label_base.set_tooltip_markup(&tooltip);
        }
        self.label_base.base.update();
    }

    pub fn handle_toggle(&mut self, event: ModuleEvent) -> bool {
        if !matches!(event.event_type, None | Some(EventType::ButtonPress)) {
            return false;
        }
        let Some((key, method)) = (match event.button {
            1 => Some(("on-click", "PlayPause")),
            2 => Some(("on-click-middle", "Previous")),
            3 => Some(("on-click-right", "Next")),
            8 => Some(("on-click-backward", "Previous")),
            9 => Some(("on-click-forward", "Next")),
            _ => None,
        }) else {
            return true;
        };
        let Some(bus) = Self::bus() else {
            return false;
        };
        let players = Self::players(&bus, &self.ignored_players());
        let Some(player) = self.select_player(players) else {
            return false;
        };
        if self
            .label_base
            .base
            .config
            .get(key)
            .is_some_and(|value| value.is_string())
        {
            return self.label_base.handle_toggle(event);
        }
        Self::call(&bus, &player, method);
        true
    }
}

impl IModule for Mpris {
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
        if let Some(bus) = Self::bus() {
            let players = Self::players(&bus, &self.ignored_players());
            if let Some(player) = self.select_player(players) {
                let method = match name {
                    "play_pause" | "toggle" => "PlayPause",
                    "next" => "Next",
                    "prev" | "previous" => "Previous",
                    "stop" => "Stop",
                    _ => return,
                };
                Self::call(&bus, &player, method);
            }
        }
    }

    fn handle_toggle(&mut self, event: ModuleEvent) -> bool {
        Mpris::handle_toggle(self, event)
    }
}

#[cfg(test)]
mod tests {
    use super::format_time;

    #[test]
    fn length_uses_upstream_hh_mm_ss_and_strips_00() {
        // `mpris.cpp` stores `{:02}:{:02}:{:02}` and `getLengthStr(.., true)`
        // removes a leading `00:`; both forms must stay zero padded.
        assert_eq!(format_time(225, false), "00:03:45");
        assert_eq!(format_time(225, true), "03:45");
        assert_eq!(format_time(3_725, true), "01:02:05");
        assert_eq!(format_time(-5, true), "00:00");
    }
}
