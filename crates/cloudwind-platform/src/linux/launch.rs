//! The right to bring a window to the front, given to a program we open something with. Without
//! it a browser or viewer that runs already opens the page behind the other windows and only
//! asks for attention.
//!
//! This is the startup notification of X11 desktops. GNOME takes its names as activation tokens
//! of Wayland windows too, so one way serves both.

use std::sync::atomic::{AtomicU32, Ordering};

use x11rb::{
    connection::Connection,
    protocol::{xproto::*, Event},
    wrapper::ConnectionExt as _,
};

/// Tell the desktop that a program is being started now, by a click in our window. The answer
/// goes to the program as `XDG_ACTIVATION_TOKEN` and `DESKTOP_STARTUP_ID`. `None` without an X
/// server.
pub fn activation_token() -> Option<String> {
    static COUNT: AtomicU32 = AtomicU32::new(0);
    // The shelf closes after the same click, and the desktop turns to the window below it. Only
    // what is asked for after that comes to the front.
    std::thread::sleep(std::time::Duration::from_millis(150));
    let (conn, screen) = x11rb::connect(None).ok()?;
    let root = conn.setup().roots[screen].root;
    let window = conn.generate_id().ok()?;
    let values = CreateWindowAux::new().override_redirect(1).event_mask(EventMask::PROPERTY_CHANGE);
    conn.create_window(0, window, root, -100, -100, 1, 1, 0, WindowClass::INPUT_ONLY, 0, &values)
        .ok()?;
    let begin = conn.intern_atom(false, b"_NET_STARTUP_INFO_BEGIN").ok()?;
    let more = conn.intern_atom(false, b"_NET_STARTUP_INFO").ok()?;
    let (begin, more) = (begin.reply().ok()?.atom, more.reply().ok()?.atom);

    // The time now, as the X server counts it.
    conn.change_property8(PropMode::APPEND, window, AtomEnum::WM_NAME, AtomEnum::STRING, b"x").ok()?;
    conn.flush().ok()?;
    let time = loop {
        if let Event::PropertyNotify(event) = conn.wait_for_event().ok()? {
            break event.time;
        }
    };
    let id = format!(
        "slipstream-{}-{}_TIME{time}",
        std::process::id(),
        COUNT.fetch_add(1, Ordering::Relaxed)
    );
    for (index, data) in pieces(&message(&id, screen, time)).into_iter().enumerate() {
        let kind = if index == 0 { begin } else { more };
        let event = ClientMessageEvent::new(8, window, kind, data);
        conn.send_event(false, root, EventMask::PROPERTY_CHANGE, event).ok()?;
    }
    // Wait until the server has it, so that the program cannot be faster.
    conn.sync().ok()?;
    Some(id)
}

fn message(id: &str, screen: usize, time: u32) -> String {
    format!("new: ID={id} NAME=Slipstream SCREEN={screen} TIMESTAMP={time}")
}

/// Messages of 20 bytes, ended by a zero.
fn pieces(text: &str) -> Vec<[u8; 20]> {
    let mut bytes = text.as_bytes().to_vec();
    bytes.push(0);
    bytes
        .chunks(20)
        .map(|chunk| {
            let mut piece = [0; 20];
            piece[..chunk.len()].copy_from_slice(chunk);
            piece
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_message_goes_out_in_pieces_and_always_ends_with_a_zero() {
        assert_eq!(message("a_TIME7", 0, 7), "new: ID=a_TIME7 NAME=Slipstream SCREEN=0 TIMESTAMP=7");
        let text = "x".repeat(40);
        let sent = pieces(&text);
        assert_eq!(sent.len(), 3);
        assert_eq!(sent[2], [0; 20]);
        assert_eq!(pieces("ab")[0][..3], [b'a', b'b', 0]);
    }
}
