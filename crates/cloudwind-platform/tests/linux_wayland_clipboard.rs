//! Received copies on a real Wayland compositor (headless sway), with wl-clipboard as the other
//! program. Skipped where those are not installed.
#![cfg(target_os = "linux")]

use std::{
    fs,
    io::Write,
    path::Path,
    process::{Child, Command, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

use cloudwind_platform::{clipboard_token, write_peer_clipboard};

struct Compositor(Child);

impl Drop for Compositor {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn compositor(dir: &Path) -> Option<Compositor> {
    Command::new("wl-copy").arg("--version").output().ok()?;
    let config = dir.join("config");
    fs::write(&config, "xwayland disable\n").ok()?;
    std::env::set_var("XDG_RUNTIME_DIR", dir);
    let child = Command::new("sway")
        .arg("-c")
        .arg(&config)
        .env("WLR_BACKENDS", "headless")
        .env("WLR_LIBINPUT_NO_DEVICES", "1")
        .env("WLR_RENDERER", "pixman")
        .env_remove("WAYLAND_DISPLAY")
        .env_remove("DISPLAY")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let child = Compositor(child);
    let end = Instant::now() + Duration::from_secs(10);
    let socket = loop {
        let found = fs::read_dir(dir).unwrap().flatten().find_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            (name.starts_with("wayland-") && !name.ends_with(".lock")).then_some(name)
        });
        if let Some(name) = found {
            break name;
        }
        assert!(Instant::now() < end, "the compositor did not start");
        thread::sleep(Duration::from_millis(20));
    };
    std::env::set_var("WAYLAND_DISPLAY", socket);
    std::env::set_var("XDG_SESSION_TYPE", "wayland");
    Some(child)
}

fn copy(text: &str) {
    let mut child = Command::new("wl-copy")
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(text.as_bytes())
        .unwrap();
    assert!(child.wait().unwrap().success());
}

fn paste(kind: &str) -> Vec<u8> {
    let output = Command::new("wl-paste")
        .args(["--no-newline", "--type", kind])
        .output()
        .unwrap();
    output.stdout
}

#[test]
fn a_received_copy_reaches_the_clipboard_unless_something_was_copied_meanwhile() {
    let dir = tempfile::tempdir().unwrap();
    let Some(_compositor) = compositor(dir.path()) else {
        eprintln!("skipped: no sway or wl-clipboard");
        return;
    };
    let (sender, seen) = mpsc::channel();
    let _watch = cloudwind_platform::watch_clipboard(Box::new(move |snapshot| {
        let _ = sender.send(snapshot.text);
    }))
    .unwrap();
    let wait = Duration::from_secs(2);
    let write = |token, text| write_peer_clipboard(token, Some(text), None, None, &[], None);

    copy("before");
    assert_eq!(seen.recv_timeout(wait).unwrap().as_deref(), Some("before"));
    let token = clipboard_token().unwrap();
    assert!(write(token, "received").unwrap());
    assert_eq!(paste("text/plain"), b"received");
    // A token is good for one write.
    assert!(!write(token, "again").unwrap());

    let token = clipboard_token().unwrap();
    let html = Some(&b"<b>rich</b>"[..]);
    assert!(write_peer_clipboard(token, Some("rich"), html, None, &[], None).unwrap());
    assert_eq!(paste("text/html"), b"<b>rich</b>");

    let png = dir.path().join("picture.png");
    let bytes: Vec<u8> = (0..300_000_u32).map(|n| (n % 251) as u8).collect();
    fs::write(&png, &bytes).unwrap();
    let token = clipboard_token().unwrap();
    assert!(write_peer_clipboard(token, None, None, None, &[], Some(&png)).unwrap());
    assert!(paste("image/png") == bytes);

    // None of these came back as a new copy.
    assert!(seen.recv_timeout(Duration::from_millis(300)).is_err());

    let token = clipboard_token().unwrap();
    copy("copied meanwhile");
    assert!(!write(token, "late").unwrap());
    assert_eq!(paste("text/plain"), b"copied meanwhile");
    // Copying the same text once more counts as well.
    let token = clipboard_token().unwrap();
    copy("copied meanwhile");
    assert!(!write(token, "late").unwrap());
}
