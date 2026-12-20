//! Hyprland IPC client: request/reply socket (`.socket.sock`) and event
//! stream (`.socket2.sock`), used by the native Hyprland modules.
//!
//! The event listener is a single process-wide daemon thread. Modules
//! register callbacks which run on that thread and must only wake their UI
//! dispatcher (never touch widgets).

use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use serde_json::Value;

pub type EventCallback = Arc<dyn Fn(&str) + Send + Sync>;

pub const EVENT_RECONNECT: &str = "__reconnect__";

struct Registration {
    event: String,
    callback: EventCallback,
}

pub struct Backend {
    folder: Option<PathBuf>,
    registrations: Arc<Mutex<HashMap<usize, Registration>>>,
    next_id: AtomicUsize,
    started: AtomicBool,
    lua_protocol: OnceLock<bool>,
}

fn socket_folder() -> Option<PathBuf> {
    let signature = std::env::var("HYPRLAND_INSTANCE_SIGNATURE").ok()?;
    if signature.is_empty() {
        return None;
    }
    let base = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .map(|dir| dir.join("hypr"))
        .filter(|dir| dir.exists())
        .unwrap_or_else(|| PathBuf::from("/tmp/hypr"));
    Some(base.join(signature))
}

impl Backend {
    /// Creates a backend for an explicit instance folder or signature.
    ///
    /// The modules normally use [`Backend::instance`], which resolves the
    /// folder from `HYPRLAND_INSTANCE_SIGNATURE` and `XDG_RUNTIME_DIR`.
    pub fn new(socket: &str) -> Self {
        let path = PathBuf::from(socket);
        let folder = if path.join(".socket.sock").exists() {
            Some(path)
        } else {
            let base = std::env::var_os("XDG_RUNTIME_DIR")
                .map(PathBuf::from)
                .map(|dir| dir.join("hypr"))
                .filter(|dir| dir.exists())
                .unwrap_or_else(|| PathBuf::from("/tmp/hypr"));
            Some(base.join(socket))
        };
        Self {
            folder,
            registrations: Arc::new(Mutex::new(HashMap::new())),
            next_id: AtomicUsize::new(1),
            started: AtomicBool::new(false),
            lua_protocol: OnceLock::new(),
        }
    }

    pub fn instance() -> &'static Backend {
        static INSTANCE: OnceLock<Backend> = OnceLock::new();
        INSTANCE.get_or_init(|| Self {
            folder: socket_folder(),
            registrations: Arc::new(Mutex::new(HashMap::new())),
            next_id: AtomicUsize::new(1),
            started: AtomicBool::new(false),
            lua_protocol: OnceLock::new(),
        })
    }

    pub fn available(&self) -> bool {
        self.folder
            .as_ref()
            .is_some_and(|folder| folder.join(".socket.sock").exists())
    }

    fn request(&self, request: &str) -> Option<String> {
        let folder = self.folder.as_ref()?;
        let path = folder.join(".socket.sock");
        let mut stream = UnixStream::connect(&path).ok()?;
        // Hyprland closes the request socket after replying, but under load
        // (or with large replies) that can take longer than a short fixed
        // timeout. Read incrementally so a complete/partial reply survives a
        // trailing timeout instead of being discarded with the buffer.
        let _ = stream.set_read_timeout(Some(Duration::from_millis(2000)));
        let _ = stream.set_write_timeout(Some(Duration::from_millis(750)));
        stream.write_all(request.as_bytes()).ok()?;
        stream.flush().ok()?;
        let mut reply = Vec::new();
        let mut buffer = [0u8; 4096];
        loop {
            match stream.read(&mut buffer) {
                Ok(0) => break,
                Ok(read) => reply.extend_from_slice(&buffer[..read]),
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(error)
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) =>
                {
                    if reply.is_empty() {
                        return None;
                    }
                    break;
                }
                Err(_) => {
                    if reply.is_empty() {
                        return None;
                    }
                    break;
                }
            }
        }
        Some(String::from_utf8_lossy(&reply).into_owned())
    }

    /// Sends a socket1 request and returns the raw reply.
    pub fn query(&self, request: &str) -> Option<String> {
        self.request(request)
    }

    /// Sends `j/<request>` and parses the JSON reply.
    pub fn query_json(&self, request: &str) -> Option<Value> {
        let reply = self.request(&format!("j/{request}"))?;
        match serde_json::from_str(&reply) {
            Ok(value) => Some(value),
            Err(error) => {
                log::debug!("Hyprland IPC: invalid JSON for j/{request}: {error}");
                None
            }
        }
    }

    fn is_lua_protocol(&self) -> bool {
        if let Some(lua) = self.lua_protocol.get() {
            return *lua;
        }
        let Some(info) = self.request("systeminfo") else {
            log::warn!("Hyprland IPC: systeminfo query failed; assuming legacy dispatch");
            return false;
        };
        let lua = info.lines().any(|line| {
            line.trim()
                .strip_prefix("configProvider:")
                .is_some_and(|value| value.trim() == "lua")
        });
        if lua {
            log::info!("Hyprland IPC: detected Lua-based dispatch protocol");
        } else {
            log::info!("Hyprland IPC: detected legacy dispatch protocol");
        }
        let _ = self.lua_protocol.set(lua);
        lua
    }

    fn lua_quote(value: &str) -> String {
        let mut out = String::with_capacity(value.len() + 2);
        out.push('"');
        for c in value.chars() {
            match c {
                '"' | '\\' => {
                    out.push('\\');
                    out.push(c);
                }
                c if (c as u32) < 0x20 => {
                    out.push_str(&format!("\\{:03}", c as u32));
                }
                c => out.push(c),
            }
        }
        out.push('"');
        out
    }

    fn lua_workspace_selector(arg: &str) -> String {
        let bytes = arg.as_bytes();
        if bytes.len() >= 3 && matches!(bytes[0], b'e' | b'm') && matches!(bytes[1], b'+' | b'-') {
            let suffix = &arg[2..];
            if suffix.chars().all(|c| c.is_ascii_digit()) {
                return format!("r{}{}", bytes[1] as char, suffix);
            }
        }
        arg.to_string()
    }

    fn build_dispatch(&self, dispatcher: &str, arg: &str) -> String {
        if !self.is_lua_protocol() {
            let mut cmd = format!("dispatch {dispatcher}");
            if !arg.is_empty() {
                cmd.push(' ');
                cmd.push_str(arg);
            }
            return cmd;
        }
        match dispatcher {
            "workspace" => {
                // Hyprland's Lua dispatch layer accepts explicit workspace
                // IDs/names and relative `r±N` selectors, but silently ignores
                // the legacy `e±N`/`m±N` forms Waybar uses for scroll cycling.
                let selector = Self::lua_workspace_selector(arg);
                format!(
                    "/dispatch hl.dsp.focus({{ workspace = {} }})",
                    Self::lua_quote(&selector)
                )
            }
            "focusworkspaceoncurrentmonitor" => format!(
                "/dispatch hl.dsp.focus({{ workspace = {}, on_current_monitor = true }})",
                Self::lua_quote(arg)
            ),
            "togglespecialworkspace" => {
                if arg.is_empty() {
                    "/dispatch hl.dsp.workspace.toggle_special()".to_string()
                } else {
                    format!(
                        "/dispatch hl.dsp.workspace.toggle_special({})",
                        Self::lua_quote(arg)
                    )
                }
            }
            other => {
                log::warn!(
                    "Hyprland IPC: unknown dispatcher '{other}' in Lua mode, attempting generic format"
                );
                format!("/dispatch hl.dsp.{}({})", other, Self::lua_quote(arg))
            }
        }
    }

    /// Runs a compositor dispatcher, adapting to Hyprland's legacy or Lua
    /// dispatch protocol.
    pub fn dispatch(&self, dispatcher: &str, arg: &str) -> Option<String> {
        let command = self.build_dispatch(dispatcher, arg);
        let reply = self.request(&command)?;
        if reply.trim().eq_ignore_ascii_case("unknown request") {
            log::debug!("Hyprland dispatch '{command}' rejected: {reply}");
        }
        Some(reply)
    }

    pub fn register(&self, event: &str, callback: EventCallback) -> usize {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        self.registrations.lock().unwrap().insert(
            id,
            Registration {
                event: event.to_string(),
                callback,
            },
        );
        self.ensure_listener();
        id
    }

    pub fn unregister(&self, id: usize) {
        self.registrations.lock().unwrap().remove(&id);
    }

    fn ensure_listener(&self) {
        if self.started.swap(true, Ordering::SeqCst) {
            return;
        }
        let Some(folder) = self.folder.clone() else {
            self.started.store(false, Ordering::SeqCst);
            return;
        };
        let registrations = Arc::clone(&self.registrations);
        let result = std::thread::Builder::new()
            .name("hyprland-ipc".to_string())
            .spawn(move || listener_loop(folder, registrations));
        if let Err(error) = result {
            self.started.store(false, Ordering::SeqCst);
            log::warn!("Hyprland IPC: failed to start event listener: {error}");
        }
    }
}

fn dispatch_event(registrations: &Arc<Mutex<HashMap<usize, Registration>>>, event: &str) {
    let name = event
        .split_once(">>")
        .map(|(name, _)| name)
        .unwrap_or(event);
    let callbacks: Vec<EventCallback> = {
        let guard = registrations.lock().unwrap();
        guard
            .values()
            .filter(|registration| registration.event == name || registration.event == "*")
            .map(|registration| Arc::clone(&registration.callback))
            .collect()
    };
    for callback in callbacks {
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| callback(event))).is_err() {
            log::error!("Hyprland IPC: event callback panicked for '{name}'");
        }
    }
}

fn notify_reconnect(registrations: &Arc<Mutex<HashMap<usize, Registration>>>) {
    let callbacks: Vec<EventCallback> = {
        let guard = registrations.lock().unwrap();
        guard
            .values()
            .map(|registration| Arc::clone(&registration.callback))
            .collect()
    };
    let mut seen = HashSet::new();
    for callback in callbacks {
        let identity = Arc::as_ptr(&callback) as *const () as usize;
        if !seen.insert(identity) {
            continue;
        }
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| callback(EVENT_RECONNECT)))
            .is_err()
        {
            log::error!("Hyprland IPC: reconnect callback panicked");
        }
    }
}

fn listener_loop(folder: PathBuf, registrations: Arc<Mutex<HashMap<usize, Registration>>>) {
    let path = folder.join(".socket2.sock");
    let mut connected_before = false;
    loop {
        let mut stream = match UnixStream::connect(&path) {
            Ok(stream) => stream,
            Err(error) => {
                log::debug!("Hyprland IPC: event socket unavailable ({error})");
                std::thread::sleep(Duration::from_secs(2));
                continue;
            }
        };
        log::info!("Hyprland IPC: event listener connected");
        if connected_before {
            notify_reconnect(&registrations);
        } else {
            connected_before = true;
        }
        let mut pending = Vec::<u8>::new();
        let mut buffer = [0u8; 4096];
        loop {
            match stream.read(&mut buffer) {
                Ok(0) => {
                    log::debug!("Hyprland IPC: event socket closed");
                    break;
                }
                Ok(read) => {
                    pending.extend_from_slice(&buffer[..read]);
                    while let Some(position) = pending.iter().position(|byte| *byte == b'\n') {
                        let line: Vec<u8> = pending.drain(..=position).collect();
                        let event = String::from_utf8_lossy(&line[..line.len() - 1]).into_owned();
                        if !event.is_empty() {
                            dispatch_event(&registrations, &event);
                        }
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(error) => {
                    log::debug!("Hyprland IPC: event read failed ({error})");
                    break;
                }
            }
        }
        std::thread::sleep(Duration::from_secs(2));
    }
}

#[cfg(test)]
mod tests {
    use super::Backend;

    #[test]
    fn lua_workspace_selector_translates_legacy_relative_forms() {
        assert_eq!(Backend::lua_workspace_selector("m+1"), "r+1");
        assert_eq!(Backend::lua_workspace_selector("m-1"), "r-1");
        assert_eq!(Backend::lua_workspace_selector("e+2"), "r+2");
        assert_eq!(Backend::lua_workspace_selector("e-10"), "r-10");
        assert_eq!(Backend::lua_workspace_selector("2"), "2");
        assert_eq!(Backend::lua_workspace_selector("name:web"), "name:web");
        assert_eq!(
            Backend::lua_workspace_selector("special:magic"),
            "special:magic"
        );
        assert_eq!(Backend::lua_workspace_selector("m"), "m");
        assert_eq!(Backend::lua_workspace_selector("m+"), "m+");
        assert_eq!(Backend::lua_workspace_selector("m+x"), "m+x");
    }
}
