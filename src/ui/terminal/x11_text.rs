//! The clipboard's text on X11, when it holds an image too. Programs offer a
//! copy in several forms (a spreadsheet's cells as text and as a picture), and
//! GPUI takes the image first on X11, though the text on Wayland and on a Mac.
//! A terminal wants the text, so it's asked for here.

use std::time::{Duration, Instant};

use x11rb::connection::Connection;
use x11rb::protocol::Event;
use x11rb::protocol::xproto::{AtomEnum, ConnectionExt, CreateWindowAux, Window, WindowClass};
use x11rb::rust_connection::RustConnection;

/// How long the program that has the copy gets to answer.
const PATIENCE: Duration = Duration::from_millis(500);

/// None when there's no text (or this isn't X11).
pub fn clipboard_text() -> Option<String> {
    if std::env::var_os("WAYLAND_DISPLAY").is_some_and(|d| !d.is_empty()) {
        return None;
    }
    let (conn, screen) = RustConnection::connect(None).ok()?;
    let root = conn.setup().roots.get(screen)?.root;
    // A window of our own for the answers; it goes with the connection.
    let window = conn.generate_id().ok()?;
    conn.create_window(0, window, root, 0, 0, 1, 1, 0, WindowClass::INPUT_ONLY, 0, &CreateWindowAux::new()).ok()?;
    let atom = |name: &str| conn.intern_atom(false, name.as_bytes()).ok()?.reply().ok().map(|r| r.atom);
    let (targets, utf8) = (atom("TARGETS")?, atom("UTF8_STRING")?);
    let offered = ask(&conn, window, targets)?;
    if !offered.value32()?.any(|a| a == utf8) {
        return None;
    }
    let text = ask(&conn, window, utf8)?;
    // (Another type is a text too long for one answer: left to the image.)
    if text.type_ != utf8 {
        return None;
    }
    String::from_utf8(text.value).ok().filter(|t| !t.is_empty())
}

/// The clipboard as `form`.
fn ask(conn: &RustConnection, window: Window, form: u32) -> Option<x11rb::protocol::xproto::GetPropertyReply> {
    let atom = |name: &str| conn.intern_atom(false, name.as_bytes()).ok()?.reply().ok().map(|r| r.atom);
    let (clipboard, answer) = (atom("CLIPBOARD")?, atom("MUXIN_PASTE")?);
    conn.convert_selection(window, clipboard, form, answer, x11rb::CURRENT_TIME).ok()?;
    conn.flush().ok()?;
    let until = Instant::now() + PATIENCE;
    while Instant::now() < until {
        match conn.poll_for_event().ok()? {
            Some(Event::SelectionNotify(e)) if e.requestor == window && e.target == form => {
                if e.property == x11rb::NONE {
                    return None;
                }
                return conn.get_property(true, window, answer, AtomEnum::ANY, 0, u32::MAX / 4).ok()?.reply().ok();
            }
            Some(_) => {}
            None => std::thread::sleep(Duration::from_millis(2)),
        }
    }
    None
}
