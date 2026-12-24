//! What the system and the person should know about a file that came from somewhere else: the
//! system's "from the internet" mark, and names that read the way they are stored.

use std::path::Path;

/// Characters that change the direction of the text around them, or show nothing at all. In a
/// file name they can make the ending look like another one, so names drop them. The same list is
/// used on Android (`ReceivedNaming`) and the iPhone (`safeName`).
pub fn is_direction_control(c: char) -> bool {
    matches!(
        c,
        '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
    )
}

/// Mark a file that arrived from another device, as a browser does for a download, so Windows
/// and macOS check it before it is run. Best effort: a drive without support keeps no mark.
pub fn mark_received(path: &Path) {
    #[cfg(windows)]
    let _ = std::fs::write(stream(path), b"[ZoneTransfer]\r\nZoneId=3\r\n");
    #[cfg(target_os = "macos")]
    {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        xattr::set(path, format!("0081;{now:08x};Slipstream;").as_bytes());
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    let _ = path;
}

/// Carry the mark of `from`, if it has one, over to a copy of it.
pub fn copy_mark(from: &Path, to: &Path) {
    #[cfg(windows)]
    {
        use std::io::Read;
        let mut mark = Vec::new();
        let read = std::fs::File::open(stream(from))
            .and_then(|file| file.take(64 * 1024).read_to_end(&mut mark));
        if read.is_ok() && !mark.is_empty() {
            let _ = std::fs::write(stream(to), mark);
        }
    }
    #[cfg(target_os = "macos")]
    if let Some(mark) = xattr::get(from) {
        xattr::set(to, &mark);
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    let _ = (from, to);
}

#[cfg(windows)]
fn stream(path: &Path) -> std::ffi::OsString {
    let mut name = path.as_os_str().to_owned();
    name.push(":Zone.Identifier");
    name
}

#[cfg(target_os = "macos")]
mod xattr {
    use std::{
        ffi::{c_char, c_int, c_void, CString},
        os::unix::ffi::OsStrExt,
        path::Path,
    };

    const NAME: &std::ffi::CStr = c"com.apple.quarantine";

    extern "C" {
        fn setxattr(
            path: *const c_char,
            name: *const c_char,
            value: *const c_void,
            size: usize,
            position: u32,
            options: c_int,
        ) -> c_int;
        fn getxattr(
            path: *const c_char,
            name: *const c_char,
            value: *mut c_void,
            size: usize,
            position: u32,
            options: c_int,
        ) -> isize;
    }

    pub(super) fn set(path: &Path, value: &[u8]) {
        let Ok(path) = CString::new(path.as_os_str().as_bytes()) else {
            return;
        };
        // SAFETY: both strings end in NUL and `value` is valid for its length.
        unsafe {
            setxattr(
                path.as_ptr(),
                NAME.as_ptr(),
                value.as_ptr().cast(),
                value.len(),
                0,
                0,
            );
        }
    }

    pub(super) fn get(path: &Path) -> Option<Vec<u8>> {
        let path = CString::new(path.as_os_str().as_bytes()).ok()?;
        let mut value = vec![0u8; 1024];
        // SAFETY: both strings end in NUL and the buffer is valid for its length.
        let read = unsafe {
            getxattr(
                path.as_ptr(),
                NAME.as_ptr(),
                value.as_mut_ptr().cast(),
                value.len(),
                0,
                0,
            )
        };
        value.truncate(usize::try_from(read).ok().filter(|n| *n > 0)?);
        Some(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn direction_controls_are_recognised_and_ordinary_text_is_not() {
        for c in "\u{061C}\u{200E}\u{200F}\u{202A}\u{202E}\u{2066}\u{2069}".chars() {
            assert!(is_direction_control(c), "{c:?}");
        }
        for c in "aé日אب👍\u{200D}\u{200C}".chars() {
            assert!(!is_direction_control(c), "{c:?}");
        }
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn a_received_file_is_marked_and_a_copy_keeps_the_mark() {
        let dir = std::env::temp_dir().join(format!("slipstream-mark-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (from, to, plain) = (dir.join("a.exe"), dir.join("b.exe"), dir.join("c.exe"));
        for path in [&from, &to, &plain] {
            std::fs::write(path, b"content").unwrap();
        }
        let mark = |path: &Path| {
            #[cfg(windows)]
            return std::fs::read(stream(path)).ok();
            #[cfg(target_os = "macos")]
            return xattr::get(path);
        };
        copy_mark(&plain, &to);
        assert_eq!(mark(&to), None);
        mark_received(&from);
        assert!(mark(&from).is_some());
        copy_mark(&from, &to);
        assert_eq!(mark(&to), mark(&from));
        assert_eq!(std::fs::read(&to).unwrap(), b"content");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
