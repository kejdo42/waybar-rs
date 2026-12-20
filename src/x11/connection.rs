// x11/connection.rs — shared X11 connection used by the X11 module set.
//
// The X11 backend is primary (Wayland stays feature-gated). Everything here
// is synchronous x11rb; GTK widget updates happen on the main thread.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::os::fd::AsRawFd;

use anyhow::Context as _;
use x11rb::connection::Connection as _;
use x11rb::protocol::xproto::{self, AtomEnum, ConnectionExt as _, PropMode, Window};
use x11rb::protocol::Event;
use x11rb::rust_connection::{DefaultStream, RustConnection};
use x11rb::wrapper::ConnectionExt as _;

pub struct X11Connection {
    pub conn: RustConnection<DefaultStream>,
    pub screen_num: usize,
    /// Interned atom IDs are permanent for the lifetime of an X11 server, so
    /// cache them instead of issuing an `InternAtom` round-trip on every
    /// property query (workspaces/taskbar poll twice per second).
    atoms: RefCell<HashMap<String, u32>>,
}

impl X11Connection {
    /// Opens `DISPLAY` (or the default display) and caches the screen number.
    pub fn connect() -> anyhow::Result<Self> {
        let (conn, screen_num) = x11rb::connect(None).context("cannot connect to X11 display")?;
        Ok(Self {
            conn,
            screen_num,
            atoms: RefCell::new(HashMap::new()),
        })
    }

    pub fn root(&self) -> Window {
        self.conn.setup().roots[self.screen_num].root
    }

    /// Interns an atom, caching the result per connection. Creating the atom
    /// if absent keeps the cached ID valid even when a WM/client advertises
    /// that property only later (atoms are immutable once created).
    pub fn atom(&self, name: &str) -> anyhow::Result<u32> {
        if let Some(atom) = self.atoms.borrow().get(name).copied() {
            return Ok(atom);
        }
        let atom = self
            .conn
            .intern_atom(false, name.as_bytes())
            .context("intern_atom request failed")?
            .reply()
            .context("intern_atom reply failed")?
            .atom;
        self.atoms.borrow_mut().insert(name.to_string(), atom);
        Ok(atom)
    }

    /// Reads a 32-bit EWMH property (CARDINAL / WINDOW / ATOM).
    pub fn property_u32(&self, window: Window, property: u32) -> anyhow::Result<Vec<u32>> {
        let reply = self
            .conn
            .get_property(false, window, property, AtomEnum::ANY, 0, u32::MAX)
            .context("get_property request failed")?
            .reply()
            .context("get_property reply failed")?;
        Ok(reply.value32().map(Iterator::collect).unwrap_or_default())
    }

    /// Reads an UTF8_STRING / STRING property into a lossy Rust string.
    pub fn property_string(&self, window: Window, property: u32) -> anyhow::Result<String> {
        let reply = self
            .conn
            .get_property(false, window, property, AtomEnum::ANY, 0, u32::MAX)
            .context("get_property request failed")?
            .reply()
            .context("get_property reply failed")?;
        let bytes: Vec<u8> = reply.value8().map(Iterator::collect).unwrap_or_default();
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }

    /// Replaces a 32-bit property.
    pub fn set_property_u32(
        &self,
        window: Window,
        property: u32,
        r#type: AtomEnum,
        values: &[u32],
    ) -> anyhow::Result<()> {
        self.conn
            .change_property32(PropMode::REPLACE, window, property, r#type, values)
            .context("change_property32 request failed")?;
        self.conn.flush().context("X11 flush failed")?;
        Ok(())
    }

    /// Sends a `_NET_*` ClientMessage to the root window, as EWMH requires.
    pub fn send_client_message(
        &self,
        window: Window,
        message_type: u32,
        data: [u32; 5],
    ) -> anyhow::Result<()> {
        let event = xproto::ClientMessageEvent {
            response_type: xproto::CLIENT_MESSAGE_EVENT,
            format: 32,
            sequence: 0,
            window,
            type_: message_type,
            data: xproto::ClientMessageData::from(data),
        };
        self.conn
            .send_event(
                false,
                self.root(),
                xproto::EventMask::SUBSTRUCTURE_REDIRECT | xproto::EventMask::SUBSTRUCTURE_NOTIFY,
                event,
            )
            .context("send_event failed")?;
        self.conn.flush().context("X11 flush failed")?;
        // Action callbacks often open a short-lived connection and drop it
        // right after sending the ClientMessage; wait for the server to
        // process the request so the WM is guaranteed to receive it before
        // the connection's close request.
        self.conn.sync().context("X11 sync failed")?;
        Ok(())
    }
}

/// Watches EWMH-relevant X11 property changes on the root and client windows.
///
/// Workspaces and the taskbar are otherwise polled twice a second, which
/// costs an X11 round-trip burst per poll even on an idle desktop. The watcher
/// runs on its own connection whose fd is integrated into the GLib main loop,
/// so updates happen immediately on window/desktop changes and the periodic
/// worker becomes only a fallback.
pub struct PropertyEventWatcher {
    source: Option<glib::SourceId>,
}

impl PropertyEventWatcher {
    pub fn start(callback: impl FnMut() + 'static) -> Option<Self> {
        use x11rb::protocol::xproto::{ChangeWindowAttributesAux, ConnectionExt as _, EventMask};

        let (conn, screen_num) = x11rb::connect(None).ok()?;
        let root = conn.setup().roots.get(screen_num)?.root;
        let intern = |name: &str| -> u32 {
            conn.intern_atom(false, name.as_bytes())
                .ok()
                .and_then(|cookie| cookie.reply().ok())
                .map(|reply| reply.atom)
                .unwrap_or(0)
        };
        let client_list_atom = intern("_NET_CLIENT_LIST");
        let interesting: HashSet<u32> = [
            "_NET_WM_NAME",
            "_NET_WM_STATE",
            "_NET_WM_DESKTOP",
            "_NET_WM_WINDOW_TYPE",
            "_NET_WM_PID",
            "_NET_WM_STATE_DEMANDS_ATTENTION",
            "_NET_WM_STATE_HIDDEN",
            "_NET_WM_STATE_MAXIMIZED_VERT",
            "_NET_WM_STATE_MAXIMIZED_HORZ",
            "_NET_WM_STATE_FULLSCREEN",
            "_NET_WM_STATE_SKIP_TASKBAR",
            "_NET_WM_STATE_SKIP_PAGER",
        ]
        .into_iter()
        .map(intern)
        .filter(|atom| *atom != 0)
        .chain([
            u32::from(x11rb::protocol::xproto::AtomEnum::WM_NAME),
            u32::from(x11rb::protocol::xproto::AtomEnum::WM_CLASS),
        ])
        .collect();

        let root_mask = ChangeWindowAttributesAux::default().event_mask(EventMask::PROPERTY_CHANGE);
        if let Ok(cookie) = conn.change_window_attributes(root, &root_mask) {
            let _ = cookie.check();
        }
        let _ = conn.flush();

        let mut watched_windows: HashSet<u32> = HashSet::new();
        // Prime the watched-window set with the current clients.
        if client_list_atom != 0 {
            let list = conn
                .get_property(false, root, client_list_atom, AtomEnum::ANY, 0, u32::MAX)
                .ok()
                .and_then(|cookie| cookie.reply().ok())
                .and_then(|reply| reply.value32().map(|it| it.collect::<Vec<u32>>()))
                .unwrap_or_default();
            let mask = ChangeWindowAttributesAux::default().event_mask(EventMask::PROPERTY_CHANGE);
            for window in list {
                let _ = conn.change_window_attributes(window, &mask);
                watched_windows.insert(window);
            }
            let _ = conn.flush();
        }
        let mut sync_windows = move |conn: &RustConnection<DefaultStream>| {
            if client_list_atom == 0 {
                return;
            }
            let list = conn
                .get_property(false, root, client_list_atom, AtomEnum::ANY, 0, u32::MAX)
                .ok()
                .and_then(|cookie| cookie.reply().ok())
                .and_then(|reply| reply.value32().map(|it| it.collect::<Vec<u32>>()))
                .unwrap_or_default();
            let current: HashSet<u32> = list.into_iter().collect();
            let mask = ChangeWindowAttributesAux::default().event_mask(EventMask::PROPERTY_CHANGE);
            for window in current.difference(&watched_windows) {
                // A window may vanish between the client-list reply and this
                // request; x11rb discards the resulting BadWindow error.
                let _ = conn.change_window_attributes(*window, &mask);
            }
            let _ = conn.flush();
            // Drop closed windows (and allow XID reuse to be re-selected).
            watched_windows.retain(|window| current.contains(window));
            watched_windows.extend(current);
        };

        let fd = conn.stream().as_raw_fd();
        let mut callback = callback;
        let source = glib::source::unix_fd_add_local(
            fd,
            glib::IOCondition::IN | glib::IOCondition::HUP | glib::IOCondition::ERR,
            move |_, _| {
                let mut relevant = false;
                loop {
                    match conn.poll_for_event() {
                        Ok(Some(Event::PropertyNotify(event))) => {
                            if event.window == root {
                                if event.atom == client_list_atom {
                                    sync_windows(&conn);
                                }
                                relevant = true;
                            } else if interesting.contains(&event.atom) {
                                relevant = true;
                            }
                        }
                        Ok(Some(_)) => {}
                        Ok(None) => break,
                        Err(_) => {
                            // Stop the fd watch instead of spinning on a dead
                            // connection; the module's periodic fallback poll
                            // keeps working.
                            if relevant {
                                callback();
                            }
                            return glib::ControlFlow::Break;
                        }
                    }
                }
                if relevant {
                    callback();
                }
                glib::ControlFlow::Continue
            },
        );
        Some(Self {
            source: Some(source),
        })
    }
}

impl Drop for PropertyEventWatcher {
    fn drop(&mut self) {
        if let Some(source) = self.source.take() {
            crate::util::remove_source(source);
        }
    }
}
