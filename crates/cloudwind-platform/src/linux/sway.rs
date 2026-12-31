//! Sway only gives the keyboard to X11 windows it manages, and only it can move those. So there
//! the shelf's windows are floating ones, put in their place through Sway's control socket.

use std::{
    io::{Read, Write},
    os::unix::net::UnixStream,
    sync::{
        atomic::{AtomicU32, Ordering},
        mpsc, OnceLock,
    },
    time::Duration,
};

use crate::Rect;

const RUN_COMMAND: u32 = 0;
const GET_OUTPUTS: u32 = 3;
const TIMEOUT: Duration = Duration::from_millis(500);
/// Sway puts a floating window back in the middle whenever its size changes, which reaches it on
/// another way than our commands do. So the place is given again until that has settled.
const AGAIN: [Duration; 6] = [
    Duration::from_millis(8),
    Duration::from_millis(16),
    Duration::from_millis(30),
    Duration::from_millis(60),
    Duration::from_millis(120),
    Duration::from_millis(250),
];

pub fn running() -> bool {
    static RUNNING: OnceLock<bool> = OnceLock::new();
    *RUNNING.get_or_init(|| {
        super::wayland_session() && std::env::var_os("SWAYSOCK").is_some_and(|path| !path.is_empty())
    })
}

/// Before one of our windows appears: it floats, without a frame, on every workspace. Sway forgets
/// this when its settings are read again, and ignores a rule it already has.
pub fn expect_window(class: &str) {
    if running() {
        let class = class.replace('.', "\\.");
        // Without the rule the window is a tile: seen at once, so not worth an error here.
        let _ = command(&format!(
            "for_window [class=\"^{class}$\"] floating enable, border none, sticky enable"
        ));
    }
}

/// The monitor in use: the pointer is on it, or it has the window with the keyboard.
pub(super) fn focused_output() -> Option<Rect> {
    let answer = request(GET_OUTPUTS, "").ok()?;
    let outputs: serde_json::Value = serde_json::from_slice(&answer).ok()?;
    let output = outputs.as_array()?.iter().find(|output| output["focused"] == true)?;
    let side = |name: &str| output["rect"][name].as_i64();
    Some(Rect::new(
        side("x")?.try_into().ok()?,
        side("y")?.try_into().ok()?,
        side("width")?.try_into().ok()?,
        side("height")?.try_into().ok()?,
    ))
}

/// Where a window that is not on the screen yet will appear. Otherwise it is seen in the middle
/// first.
pub(super) fn appear_at(window: u32, rect: Rect) {
    // Sway keeps the old one of two rules that are the same, and the newest one has to win.
    static COUNT: AtomicU32 = AtomicU32::new(0);
    let count = COUNT.fetch_add(1, Ordering::Relaxed);
    // Sway keeps every rule until its settings are read again.
    if count >= 2000 {
        return;
    }
    let _ = command(&format!(
        "for_window [id={window}] move absolute position {} px {} px, nop {}",
        rect.x,
        rect.y, count
    ));
}

pub(super) fn place(window: u32, rect: Rect) {
    static PLACER: OnceLock<mpsc::Sender<(u32, Rect)>> = OnceLock::new();
    let placer = PLACER.get_or_init(|| {
        let (sender, wanted) = mpsc::channel::<(u32, Rect)>();
        let _ = std::thread::Builder::new()
            .name("sway-place".into())
            .stack_size(128 * 1024)
            .spawn(move || {
                let mut next = wanted.recv().ok();
                while let Some((window, rect)) = next.take() {
                    let text = format!(
                        "[id={window}] move absolute position {} px {} px",
                        rect.x, rect.y
                    );
                    for pause in AGAIN {
                        let _ = command(&text);
                        match wanted.recv_timeout(pause) {
                            // A newer place for the same window, or another window: that one has
                            // had its first command at least.
                            Ok(newer) => next = Some(newer),
                            Err(mpsc::RecvTimeoutError::Timeout) => continue,
                            Err(mpsc::RecvTimeoutError::Disconnected) => return,
                        }
                        break;
                    }
                    if next.is_none() {
                        next = wanted.recv().ok();
                    }
                }
            });
        sender
    });
    let _ = placer.send((window, rect));
}

fn command(text: &str) -> std::io::Result<()> {
    // The answer says that it was done; what it was is seen on the screen.
    request(RUN_COMMAND, text).map(drop)
}

fn request(kind: u32, text: &str) -> std::io::Result<Vec<u8>> {
    let path = std::env::var_os("SWAYSOCK").ok_or(std::io::ErrorKind::NotFound)?;
    let mut socket = UnixStream::connect(path)?;
    socket.set_read_timeout(Some(TIMEOUT))?;
    socket.set_write_timeout(Some(TIMEOUT))?;
    socket.write_all(&message(kind, text))?;
    let mut head = [0; 14];
    socket.read_exact(&mut head)?;
    let length = u32::from_ne_bytes([head[6], head[7], head[8], head[9]]);
    let mut answer = Vec::new();
    socket.take(length.into()).read_to_end(&mut answer)?;
    Ok(answer)
}

/// The message format of i3 and Sway: a mark, the length and the kind, then the text.
fn message(kind: u32, text: &str) -> Vec<u8> {
    let mut message = b"i3-ipc".to_vec();
    message.extend((text.len() as u32).to_ne_bytes());
    message.extend(kind.to_ne_bytes());
    message.extend(text.as_bytes());
    message
}

#[cfg(test)]
mod tests {
    #[test]
    fn message_has_mark_length_and_kind() {
        let message = super::message(0, "nop");
        assert_eq!(&message[..6], b"i3-ipc");
        assert_eq!(message[6..10], 3u32.to_ne_bytes());
        assert_eq!(message[10..14], 0u32.to_ne_bytes());
        assert_eq!(&message[14..], b"nop");
    }
}
