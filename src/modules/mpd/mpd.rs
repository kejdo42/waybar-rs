// mpd.cpp / mpd/state.cpp — Music Player Daemon over its text protocol.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

use crate::a_label::ALabel;
use crate::a_module::{AModuleBase, IModule, ModuleEvent};
use crate::util::format::{format as format_args, ArgStore};
use crate::util::sleeper_thread::{SleeperHandle, SleeperThread};

const DEFAULT_PORT: u16 = 6600;
/// `timeout_` default: 30 s expressed in milliseconds by upstream.
const DEFAULT_TIMEOUT_MS: u64 = 30_000;
/// `playing_interval_` default.
const DEFAULT_PLAYING_INTERVAL_MS: u64 = 1_000;
const DEFAULT_FORMAT: &str = "{album} - {artist} - {title}";
const DEFAULT_UNKNOWN_TAG: &str = "N/A";

enum Socket {
    Tcp(TcpStream),
    Unix(UnixStream),
}

impl Socket {
    fn connect(
        server: &str,
        port: u16,
        connect_timeout: Duration,
        io_timeout: Duration,
    ) -> Option<Self> {
        let io_timeout = (!io_timeout.is_zero()).then_some(io_timeout);
        if server.starts_with('/') {
            let stream = UnixStream::connect(server).ok()?;
            let _ = stream.set_read_timeout(io_timeout);
            let _ = stream.set_write_timeout(io_timeout);
            return Some(Self::Unix(stream));
        }
        let addrs: Vec<_> = (server, port).to_socket_addrs().ok()?.collect();
        addrs
            .into_iter()
            .find_map(|addr| TcpStream::connect_timeout(&addr, connect_timeout).ok())
            .map(|stream| {
                let _ = stream.set_read_timeout(io_timeout);
                let _ = stream.set_write_timeout(io_timeout);
                Self::Tcp(stream)
            })
    }
}

impl Read for Socket {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Self::Tcp(stream) => stream.read(buf),
            Self::Unix(stream) => stream.read(buf),
        }
    }
}

impl Write for Socket {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match self {
            Self::Tcp(stream) => stream.write(buf),
            Self::Unix(stream) => stream.write(buf),
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            Self::Tcp(stream) => stream.flush(),
            Self::Unix(stream) => stream.flush(),
        }
    }
}

#[derive(Clone)]
struct MpdClient {
    server: String,
    port: u16,
    password: String,
    timeout: Duration,
}

impl MpdClient {
    fn command(&self, command: &str) -> Option<Vec<(String, String)>> {
        // Upstream caps the connect timeout at 2 s and only applies the
        // configured read timeout once connected.
        let connect_timeout = if self.timeout.is_zero() {
            Duration::from_secs(2)
        } else {
            self.timeout.min(Duration::from_secs(2))
        };
        let io_timeout = if self.timeout.is_zero() {
            Duration::from_secs(25)
        } else {
            self.timeout
        };
        let stream = Socket::connect(&self.server, self.port, connect_timeout, io_timeout)?;
        let mut reader = BufReader::new(stream);
        let mut greeting = String::new();
        reader.read_line(&mut greeting).ok()?;
        if !self.password.is_empty() {
            writeln!(reader.get_mut(), "password {}", self.password).ok()?;
            reader.get_mut().flush().ok()?;
            let mut reply = String::new();
            reader.read_line(&mut reply).ok()?;
            if reply.starts_with("ACK") {
                return None;
            }
        }
        writeln!(reader.get_mut(), "{command}").ok()?;
        reader.get_mut().flush().ok()?;

        let mut result = Vec::new();
        let mut acknowledged = false;
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line).ok()? == 0 {
                break;
            }
            let line = line.trim_end();
            if line.starts_with("ACK") {
                acknowledged = true;
                break;
            }
            if line.starts_with("OK") {
                break;
            }
            if let Some((key, value)) = line.split_once(": ") {
                result.push((key.to_string(), value.to_string()));
            }
        }
        if acknowledged {
            None
        } else {
            Some(result)
        }
    }
}

#[derive(Clone, Default, PartialEq)]
struct MpdSnapshot {
    status: Option<Vec<(String, String)>>,
    song: Option<Vec<(String, String)>>,
}

pub struct Mpd {
    pub label_base: ALabel,
    snapshot: Arc<Mutex<MpdSnapshot>>,
    commands: mpsc::Sender<String>,
    wake: SleeperHandle,
    playing: Arc<AtomicBool>,
    _thread: SleeperThread,
}

impl Mpd {
    pub fn new(id: &str, config: &serde_json::Value) -> Self {
        let label_base = ALabel::new(config, "mpd", id, DEFAULT_FORMAT, 5, false, true, true);
        let configured_server = config
            .get("server")
            .and_then(|v| v.as_str())
            .filter(|value| !value.is_empty());
        let server = configured_server.map(str::to_string).unwrap_or_else(|| {
            std::env::var("MPD_HOST")
                .ok()
                .filter(|value| !value.is_empty())
                .unwrap_or_else(|| "localhost".to_string())
        });
        let configured_port = config.get("port").and_then(|v| v.as_u64());
        let port = configured_port
            .map(|n| n as u16)
            .or_else(|| {
                if config.get("port").is_none() || config.get("port").is_some_and(|v| v.is_null()) {
                    std::env::var("MPD_PORT").ok()?.parse::<u16>().ok()
                } else {
                    None
                }
            })
            .unwrap_or(DEFAULT_PORT);
        let password = config
            .get("password")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string();
        let module_name = if id.is_empty() {
            "mpd".to_string()
        } else {
            format!("mpd#{id}")
        };
        let timeout_ms = match config.get("timeout") {
            Some(value) => match value.as_u64() {
                Some(seconds) => seconds * 1_000,
                None => {
                    log::warn!("{module_name}: `timeout` configuration should be an unsigned int");
                    DEFAULT_TIMEOUT_MS
                }
            },
            None => DEFAULT_TIMEOUT_MS,
        };
        let playing_interval_ms = match config.get("playing-interval") {
            Some(value) => match value.as_u64() {
                Some(millis) => millis,
                None => {
                    log::warn!(
                        "{module_name}: `playing-interval` configuration should be an unsigned int"
                    );
                    DEFAULT_PLAYING_INTERVAL_MS
                }
            },
            None => DEFAULT_PLAYING_INTERVAL_MS,
        };
        if config
            .get("port")
            .is_some_and(|value| value.as_u64().is_none())
        {
            log::warn!("{module_name}: `port` configuration should be an unsigned int");
        }
        if let Some(value) = config.get("server") {
            if !value.is_string() {
                log::warn!("{module_name}: `server` configuration should be a string");
            }
        }

        let client = MpdClient {
            server,
            port,
            password,
            timeout: Duration::from_millis(timeout_ms),
        };
        // Upstream arms a millisecond timer while MPD plays and the generic
        // `interval` otherwise (`state.cpp`), and performs all protocol I/O
        // off the main loop. The worker owns the snapshot; `update_inner`
        // only renders it.
        let playing = Arc::new(AtomicBool::new(false));
        let snapshot = Arc::new(Mutex::new(MpdSnapshot::default()));
        let (commands, command_rx) = mpsc::channel::<String>();
        let dp = label_base.base.dp.clone();
        let interval = label_base.interval.max(Duration::from_millis(1));
        let playing_interval = Duration::from_millis(playing_interval_ms.max(1));
        let mut thread = SleeperThread::new();
        let handle = thread.handle();
        let wake = handle.clone();
        let playing_flag = Arc::clone(&playing);
        let snapshot_worker = Arc::clone(&snapshot);
        let client_worker = client.clone();
        let mut initialized = false;
        thread.set(move || {
            if !initialized {
                initialized = true;
                dp.emit();
            }
            for command in command_rx.try_iter() {
                let _ = client_worker.command(&command);
            }
            let status = client_worker.command("status");
            let song = client_worker.command("currentsong");
            let new_snapshot = MpdSnapshot { status, song };
            let changed = {
                let mut current = snapshot_worker.lock().unwrap();
                if *current != new_snapshot {
                    *current = new_snapshot;
                    true
                } else {
                    false
                }
            };
            let is_playing = {
                let current = snapshot_worker.lock().unwrap();
                let state = current
                    .status
                    .as_ref()
                    .map(|entries| {
                        entries
                            .iter()
                            .find(|(key, _)| key == "state")
                            .map(|(_, value)| value.as_str())
                            .unwrap_or("")
                    })
                    .unwrap_or("");
                let has_song = current.song.as_ref().is_some_and(|entries| {
                    entries
                        .iter()
                        .find(|(key, _)| key == "file")
                        .is_some_and(|(_, value)| !value.is_empty())
                });
                state == "play" && has_song
            };
            playing_flag.store(is_playing, Ordering::Relaxed);
            if changed {
                dp.emit();
            }
            let wait = if is_playing {
                playing_interval
            } else {
                interval
            };
            handle.sleep_for(wait);
        });
        let _thread = thread;
        Self {
            label_base,
            snapshot,
            commands,
            wake,
            playing,
            _thread,
        }
    }

    fn field<'a>(map: &'a [(String, String)], key: &str) -> &'a str {
        map.iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.as_str())
            .unwrap_or("")
    }

    pub fn update_inner(&mut self) {
        let snapshot = {
            let current = self.snapshot.lock().unwrap();
            current.clone()
        };
        let status = snapshot.status;
        let song_reply = snapshot.song;
        let state = status
            .as_ref()
            .map(|status| Self::field(status, "state"))
            .unwrap_or("disconnected");
        let has_song = song_reply
            .as_ref()
            .is_some_and(|song| !Self::field(song, "file").is_empty());
        let stopped = state == "stop" || (state != "disconnected" && !has_song);
        let class = if status.is_none() {
            "disconnected"
        } else if stopped {
            "stopped"
        } else {
            match state {
                "play" => "playing",
                "pause" => "paused",
                _ => "stopped",
            }
        };
        self.playing.store(class == "playing", Ordering::Relaxed);
        for old in ["playing", "paused", "stopped", "disconnected"] {
            self.label_base.label.remove_css_class(old);
        }
        self.label_base.label.add_css_class(class);

        let song = song_reply.unwrap_or_default();
        let status = status.unwrap_or_default();
        let config = &self.label_base.base.config;
        let ellipsis = config
            .get("ellipsis")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let truncate = |value: &str, key: &str| -> String {
            let max = config.get(key).and_then(|v| v.as_u64()).unwrap_or(0) as usize;
            crate::util::string::truncate(value, max, ellipsis)
        };
        let unknown = config
            .get("unknown-tag")
            .and_then(|v| v.as_str())
            .unwrap_or(DEFAULT_UNKNOWN_TAG);
        let tag = |key: &str| -> String {
            let value = Self::field(&song, key);
            if value.is_empty() {
                unknown.to_string()
            } else {
                value.to_string()
            }
        };
        let artist = truncate(&tag("Artist"), "artist-len");
        let album_artist = truncate(&tag("AlbumArtist"), "album-artist-len");
        let album = truncate(&tag("Album"), "album-len");
        let title = truncate(&tag("Title"), "title-len");
        let icon = |key: &str, index: &str| -> String {
            config
                .get(key)
                .and_then(|map| map.get(index))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string()
        };
        let on_off = |key: &str| {
            if Self::field(&status, key) == "1" {
                "on"
            } else {
                "off"
            }
        };
        let escape = |value: &str| glib::markup_escape_text(value).to_string();

        let mut args = ArgStore::new();
        args.add("artist", escape(&artist));
        args.add("albumArtist", escape(&album_artist));
        args.add("album", escape(&album));
        args.add("title", escape(&title));
        let (date, filename, uri, song_position, volume, queue_length, elapsed, total) =
            if class == "disconnected" {
                (
                    String::new(),
                    String::new(),
                    String::new(),
                    0i64,
                    0i64,
                    0i64,
                    crate::util::format::Arg::Seconds(0),
                    crate::util::format::Arg::Seconds(0),
                )
            } else if stopped {
                (
                    String::new(),
                    String::new(),
                    String::new(),
                    0i64,
                    0i64,
                    0i64,
                    crate::util::format::Arg::Seconds(0),
                    crate::util::format::Arg::Seconds(0),
                )
            } else {
                let file = Self::field(&song, "file");
                let filename = file.rsplit_once('/').map(|(_, name)| name).unwrap_or(file);
                let song_position = Self::field(&status, "song")
                    .parse::<i64>()
                    .map(|n| n + 1)
                    .unwrap_or(0);
                let volume = Self::field(&status, "volume")
                    .parse::<i64>()
                    .unwrap_or(0)
                    .max(0);
                let queue_length = Self::field(&status, "playlistlength")
                    .parse::<i64>()
                    .unwrap_or(0);
                let elapsed = crate::util::format::Arg::Seconds(
                    Self::field(&status, "elapsed")
                        .parse::<i64>()
                        .unwrap_or(0)
                        .max(0),
                );
                let total = crate::util::format::Arg::Seconds(
                    Self::field(&status, "duration")
                        .parse::<i64>()
                        .unwrap_or(0)
                        .max(0),
                );
                (
                    escape(&tag("Date")),
                    escape(filename),
                    escape(file),
                    song_position,
                    volume,
                    queue_length,
                    elapsed,
                    total,
                )
            };
        args.add("date", date);
        args.add("volume", volume);
        args.add("elapsedTime", elapsed);
        args.add("totalTime", total);
        args.add("stateIcon", icon("state-icons", class));
        args.add("consumeIcon", icon("consume-icons", on_off("consume")));
        args.add("randomIcon", icon("random-icons", on_off("random")));
        args.add("repeatIcon", icon("repeat-icons", on_off("repeat")));
        args.add("singleIcon", icon("single-icons", on_off("single")));
        args.add("filename", filename);
        args.add("uri", uri);
        args.add("songPosition", song_position);
        args.add("queueLength", queue_length);

        if class == "disconnected" {
            let format = config
                .get("format-disconnected")
                .and_then(|v| v.as_str())
                .unwrap_or("disconnected")
                .to_string();
            if format.is_empty() {
                self.label_base.label.set_visible(false);
            } else {
                self.label_base.label.set_visible(true);
                self.label_base.label.set_markup(&format);
            }
            if self.label_base.base.tooltip_enabled() {
                let tooltip = config
                    .get("tooltip-format-disconnected")
                    .and_then(|v| v.as_str())
                    .unwrap_or("MPD (disconnected)")
                    .to_string();
                self.label_base.set_tooltip_markup(&tooltip);
            }
            self.label_base.base.update();
            return;
        }

        let format = if class == "stopped" {
            config
                .get("format-stopped")
                .and_then(|v| v.as_str())
                .unwrap_or("stopped")
                .to_string()
        } else if class == "paused" {
            config
                .get("format-paused")
                .and_then(|v| v.as_str())
                .map(str::to_string)
                .unwrap_or_else(|| self.label_base.format.clone())
        } else {
            self.label_base.format.clone()
        };
        let rendered = format_args(&format, &args);
        if rendered.is_empty() {
            self.label_base.label.set_visible(false);
        } else {
            self.label_base.label.set_visible(true);
            self.label_base.label.set_markup(&rendered);
        }

        if self.label_base.base.tooltip_enabled() {
            let tooltip = config
                .get("tooltip-format")
                .and_then(|v| v.as_str())
                .unwrap_or("MPD (connected)")
                .to_string();
            let tooltip = format_args(&tooltip, &args);
            self.label_base.set_tooltip_markup(&tooltip);
        }
        self.label_base.base.update();
    }

    fn send(&self, command: &str) {
        // Queue protocol commands for the worker so clicks never block the UI.
        let _ = self.commands.send(command.to_string());
        self.wake.wake_up();
    }

    pub fn handle_toggle(&mut self, event: ModuleEvent) -> bool {
        if event.button == 1 {
            if self.playing.load(Ordering::Relaxed) {
                self.send("pause");
            } else {
                self.send("play");
            }
        } else if event.button == 3 {
            self.send("stop");
        }
        self.label_base.handle_toggle(event)
    }
}

impl IModule for Mpd {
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
        match name {
            "play" => self.send("play"),
            "pause" => self.send("pause"),
            "toggle" => {
                if self.playing.load(Ordering::Relaxed) {
                    self.send("pause");
                } else {
                    self.send("play");
                }
            }
            "next" => self.send("next"),
            "prev" | "previous" => self.send("previous"),
            "stop" => self.send("stop"),
            _ => {}
        }
    }

    fn handle_toggle(&mut self, event: ModuleEvent) -> bool {
        Mpd::handle_toggle(self, event)
    }
}
