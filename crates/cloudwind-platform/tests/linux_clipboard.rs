//! The clipboard against a real X server (Xvfb). Skipped where that is not installed.
#![cfg(target_os = "linux")]

use std::{
    io::{BufRead, BufReader},
    process::{Child, Command, Stdio},
    sync::mpsc,
    thread,
    time::Duration,
};

use x11rb::{
    connection::Connection,
    protocol::{xproto::*, Event},
    wrapper::ConnectionExt as _,
    CURRENT_TIME, NONE,
};

struct Server(Child);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn x_server() -> Option<Server> {
    let mut child = Command::new("Xvfb")
        .args(["-displayfd", "1", "-nolisten", "tcp", "-ac"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut number = String::new();
    BufReader::new(child.stdout.take()?)
        .read_line(&mut number)
        .ok()?;
    if number.trim().is_empty() {
        // No place for its socket (a read-only /tmp/.X11-unix, as in WSL).
        return None;
    }
    std::env::set_var("DISPLAY", format!(":{}", number.trim()));
    std::env::set_var("XDG_SESSION_TYPE", "x11");
    Some(Server(child))
}

/// A small program that copies `text` and lives until something else is copied.
fn program_copies(text: &'static str) {
    let (ready, copied) = mpsc::channel();
    thread::spawn(move || {
        let (conn, screen) = x11rb::connect(None).unwrap();
        let atom = |name: &str| {
            let cookie = conn.intern_atom(false, name.as_bytes()).unwrap();
            cookie.reply().unwrap().atom
        };
        let clipboard = atom("CLIPBOARD");
        let (targets, utf8) = (atom("TARGETS"), atom("UTF8_STRING"));
        let window = conn.generate_id().unwrap();
        let root = conn.setup().roots[screen].root;
        let kind = WindowClass::INPUT_ONLY;
        conn.create_window(0, window, root, 0, 0, 1, 1, 0, kind, 0, &Default::default())
            .unwrap();
        conn.set_selection_owner(window, clipboard, CURRENT_TIME)
            .unwrap()
            .check()
            .unwrap();
        ready.send(()).unwrap();
        loop {
            let request = match conn.wait_for_event().unwrap() {
                Event::SelectionClear(_) => return,
                Event::SelectionRequest(request) => request,
                _ => continue,
            };
            let (to, at) = (request.requestor, request.property);
            let mut property = at;
            if request.target == targets {
                let offered = [targets, utf8];
                conn.change_property32(PropMode::REPLACE, to, at, AtomEnum::ATOM, &offered)
                    .unwrap();
            } else if request.target == utf8 {
                conn.change_property8(PropMode::REPLACE, to, at, utf8, text.as_bytes())
                    .unwrap();
            } else {
                property = NONE;
            }
            let notify = SelectionNotifyEvent {
                response_type: SELECTION_NOTIFY_EVENT,
                sequence: 0,
                time: request.time,
                requestor: to,
                selection: request.selection,
                target: request.target,
                property,
            };
            conn.send_event(false, to, EventMask::NO_EVENT, notify)
                .unwrap();
            conn.flush().unwrap();
        }
    });
    copied.recv().unwrap();
}

#[test]
fn copies_after_our_own_entry_are_all_noticed() {
    let Some(_server) = x_server() else {
        eprintln!("skipped: no Xvfb");
        return;
    };
    let (sender, seen) = mpsc::channel();
    let _watch = cloudwind_platform::watch_clipboard(Box::new(move |snapshot| {
        if let Some(text) = snapshot.text {
            let _ = sender.send(text);
        }
    }))
    .unwrap();
    // What a received copy or a click on Copy puts there.
    cloudwind_platform::set_clipboard_text("ours").unwrap();
    for text in ["first", "second", "third"] {
        thread::sleep(Duration::from_millis(100));
        program_copies(text);
        assert_eq!(
            seen.recv_timeout(Duration::from_secs(2)).as_deref(),
            Ok(text)
        );
    }
}
