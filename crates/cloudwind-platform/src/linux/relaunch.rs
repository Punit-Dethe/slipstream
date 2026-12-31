//! XWayland can end while the desktop goes on (a crash; GNOME and KDE start it again when a
//! program needs it). libX11 then ends every program with X11 windows, and with it the clipboard
//! history. Slipstream starts itself again instead.

use std::{
    ffi::{c_int, c_void},
    os::unix::{net::UnixStream, process::CommandExt},
    path::PathBuf,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const STARTS: &str = "SLIPSTREAM_X11_RESTARTS";
const MOST: usize = 3;
const WITHIN: u64 = 300;

/// Call before any thread starts. Does nothing where the X server is the desktop itself.
pub fn survive_xwayland_restart() {
    if !super::wayland_session() || super::wayland_windows() {
        return;
    }
    type Handler = unsafe extern "C" fn(*mut c_void) -> c_int;
    unsafe {
        // The same library that winit loads; it stays loaded.
        let library = libc::dlopen(c"libX11.so.6".as_ptr(), libc::RTLD_NOW);
        if library.is_null() {
            return;
        }
        let set = libc::dlsym(library, c"XSetIOErrorHandler".as_ptr());
        if !set.is_null() {
            let set: unsafe extern "C" fn(Handler) -> *mut c_void = std::mem::transmute(set);
            set(connection_lost);
        }
    }
}

unsafe extern "C" fn connection_lost(_display: *mut c_void) -> c_int {
    // At logout the compositor goes away together with XWayland.
    std::thread::sleep(Duration::from_millis(700));
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |now| now.as_secs());
    if compositor_answers() {
        if let Some(starts) = next_start(&std::env::var(STARTS).unwrap_or_default(), now) {
            eprintln!("warning: XWayland ended; starting again");
            // `--do <entry>` was for the first start only.
            let mut arguments: Vec<_> = std::env::args_os().skip(1).collect();
            if let Some(at) = arguments.iter().position(|argument| argument == "--do") {
                arguments.drain(at..arguments.len().min(at + 2));
            }
            let error = std::process::Command::new("/proc/self/exe")
                .args(arguments)
                .env(STARTS, starts)
                .exec();
            eprintln!("warning: could not start again: {error}");
        }
    }
    std::process::exit(1)
}

fn compositor_answers() -> bool {
    let name = PathBuf::from(std::env::var_os("WAYLAND_DISPLAY").unwrap_or("wayland-0".into()));
    let dir = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").unwrap_or_default());
    UnixStream::connect(dir.join(name)).is_ok()
}

/// The times of the last starts with this one added, or `None` when it keeps ending.
fn next_start(before: &str, now: u64) -> Option<String> {
    let mut recent: Vec<u64> = before
        .split(',')
        .filter_map(|time| time.parse().ok())
        .filter(|time| now.saturating_sub(*time) < WITHIN)
        .collect();
    if recent.len() >= MOST {
        return None;
    }
    recent.push(now);
    Some(recent.iter().map(u64::to_string).collect::<Vec<_>>().join(","))
}

#[cfg(test)]
mod tests {
    use super::next_start;

    #[test]
    fn gives_up_when_the_x_server_keeps_ending() {
        let first = next_start("", 1000).unwrap();
        let second = next_start(&first, 1010).unwrap();
        let third = next_start(&second, 1020).unwrap();
        assert_eq!(third, "1000,1010,1020");
        assert_eq!(next_start(&third, 1030), None);
        assert_eq!(next_start(&third, 1300).unwrap(), "1010,1020,1300");
    }
}
