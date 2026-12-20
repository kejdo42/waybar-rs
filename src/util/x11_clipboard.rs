// X11 CLIPBOARD selection owner for `on-click-copy`.
//
// A short-lived background thread owns the CLIPBOARD selection and serves
// UTF-8 text to paste requests until another client takes ownership.

use x11rb::connection::Connection;
use x11rb::protocol::xproto::{
    Atom, AtomEnum, ConnectionExt as _, CreateWindowAux, EventMask, PropMode, SelectionNotifyEvent,
    WindowClass,
};
use x11rb::wrapper::ConnectionExt as _;
use x11rb::CURRENT_TIME;

fn intern(
    conn: &impl Connection,
    name: &str,
) -> Result<Atom, Box<dyn std::error::Error + Send + Sync>> {
    Ok(conn.intern_atom(false, name.as_bytes())?.reply()?.atom)
}

/// Hands `text` to the X11 CLIPBOARD selection.
pub fn set_text(text: &str) {
    let text = text.to_string();
    let result = std::thread::Builder::new()
        .name("waybar-clipboard".to_string())
        .spawn(move || {
            if let Err(error) = serve_clipboard(&text) {
                log::debug!("clipboard owner ended: {error}");
            }
        });
    if let Err(error) = result {
        log::debug!("failed to start clipboard thread: {error}");
    }
}

fn serve_clipboard(text: &str) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let (conn, screen_num) = x11rb::connect(None)?;
    let screen = &conn.setup().roots[screen_num];
    let root = screen.root;

    let clipboard = intern(&conn, "CLIPBOARD")?;
    let targets = intern(&conn, "TARGETS")?;
    let utf8_string = intern(&conn, "UTF8_STRING")?;
    let text_plain = intern(&conn, "text/plain;charset=utf-8")?;
    let text_plain_bare = intern(&conn, "text/plain")?;
    let string = AtomEnum::STRING.into();
    let text_atom = intern(&conn, "TEXT")?;

    let window = conn.generate_id()?;
    conn.create_window(
        screen.root_depth,
        window,
        root,
        0,
        0,
        1,
        1,
        0,
        WindowClass::INPUT_OUTPUT,
        screen.root_visual,
        &CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE),
    )?;
    conn.set_selection_owner(window, clipboard, CURRENT_TIME)?;
    conn.flush()?;

    let mut owned = true;
    while owned {
        let event = match conn.wait_for_event() {
            Ok(event) => event,
            Err(_) => break,
        };
        match event {
            x11rb::protocol::Event::SelectionClear(clear) => {
                if clear.selection == clipboard {
                    owned = false;
                }
            }
            x11rb::protocol::Event::SelectionRequest(request) => {
                if request.selection != clipboard {
                    continue;
                }
                let property = if request.property == 0 {
                    request.target
                } else {
                    request.property
                };
                let sent = if request.target == targets {
                    let atoms: [Atom; 6] = [
                        targets,
                        utf8_string,
                        text_plain,
                        text_plain_bare,
                        text_atom,
                        string,
                    ];
                    conn.change_property32(
                        PropMode::REPLACE,
                        request.requestor,
                        property,
                        AtomEnum::ATOM,
                        &atoms,
                    )
                    .is_ok()
                } else if request.target == utf8_string
                    || request.target == text_plain
                    || request.target == text_plain_bare
                    || request.target == text_atom
                    || request.target == string
                {
                    let type_atom = if request.target == string {
                        string
                    } else {
                        utf8_string
                    };
                    conn.change_property8(
                        PropMode::REPLACE,
                        request.requestor,
                        property,
                        type_atom,
                        text.as_bytes(),
                    )
                    .is_ok()
                } else {
                    false
                };
                let notify = SelectionNotifyEvent {
                    response_type: x11rb::protocol::xproto::SELECTION_NOTIFY_EVENT,
                    sequence: 0,
                    time: request.time,
                    requestor: request.requestor,
                    selection: request.selection,
                    target: request.target,
                    property: if sent { property } else { 0 },
                };
                let _ = conn.send_event(false, request.requestor, EventMask::NO_EVENT, notify);
                let _ = conn.flush();
            }
            _ => {}
        }
    }
    let _ = conn.destroy_window(window);
    let _ = conn.flush();
    Ok(())
}
