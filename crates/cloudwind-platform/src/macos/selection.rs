//! macOS side of [`crate::selection`]: ⌘C / ⌘V via `CGEventPostToPid`, pasteboard change count,
//! a bounded pasteboard save / transient restore, and `screencapture`.

use std::{ffi::c_void, path::Path};

use objc2::{rc::Retained, runtime::ProtocolObject};
use objc2_app_kit::{
    NSApplicationActivationOptions, NSPasteboard, NSPasteboardItem, NSPasteboardWriting,
    NSRunningApplication, NSWorkspace,
};
use objc2_foundation::{NSArray, NSData, NSString};

use crate::{
    selection::{ForegroundWindow, RESTORE_MAX_BYTES},
    ClipboardSnapshot, Modifiers, PlatformError, Result,
};

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGPreflightPostEventAccess() -> bool;
    fn CGPreflightScreenCaptureAccess() -> bool;
    fn CGEventSourceFlagsState(state: i32) -> u64;
    fn CGEventCreateKeyboardEvent(source: *const c_void, key: u16, down: bool) -> *mut c_void;
    fn CGEventSetFlags(event: *mut c_void, flags: u64);
    fn CGEventPostToPid(pid: i32, event: *mut c_void);
    fn CGEventPost(tap: u32, event: *mut c_void);
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(value: *const c_void);
}

const FLAG_SHIFT: u64 = 1 << 17;
const FLAG_CONTROL: u64 = 1 << 18;
const FLAG_OPTION: u64 = 1 << 19;
const FLAG_COMMAND: u64 = 1 << 20;

/// Pasteboard types saved for a restore (eager, standard).
const SAFE_TYPES: &[&str] = &[
    "public.utf8-plain-text",
    "public.utf16-external-plain-text",
    "public.html",
    "public.rtf",
    "public.png",
    "public.file-url",
    "public.url",
    "public.url-name",
    "com.apple.pasteboard.promised-file-url",
];

pub(crate) fn foreground() -> Option<ForegroundWindow> {
    objc2::rc::autoreleasepool(|_| {
        let app = NSWorkspace::sharedWorkspace().frontmostApplication()?;
        let pid = app.processIdentifier();
        let name = app
            .localizedName()
            .map(|name| name.to_string())
            .unwrap_or_default();
        Some(ForegroundWindow {
            id: pid as isize,
            pid: pid as u32,
            name,
            // ⌘C in Terminal / iTerm copies; it never sends SIGINT.
            terminal: false,
            input_blocked: !unsafe { CGPreflightPostEventAccess() },
        })
    })
}

pub(crate) fn foreground_id() -> Option<isize> {
    super::frontmost_pid().map(|pid| pid as isize)
}

pub(crate) fn held_modifiers() -> Modifiers {
    // kCGEventSourceStateCombinedSessionState
    let flags = unsafe { CGEventSourceFlagsState(0) };
    Modifiers {
        ctrl: flags & FLAG_CONTROL != 0,
        shift: flags & FLAG_SHIFT != 0,
        alt: flags & FLAG_OPTION != 0,
        win: flags & FLAG_COMMAND != 0,
    }
}

fn post_keys(pid: Option<i32>, keys: &[(u16, bool, u64)]) -> bool {
    unsafe {
        let events: Vec<_> = keys
            .iter()
            .map(|&(key, down, flags)| {
                let event = CGEventCreateKeyboardEvent(std::ptr::null(), key, down);
                if !event.is_null() {
                    CGEventSetFlags(event, flags);
                }
                event
            })
            .collect();
        // Create every event before posting any, so a failure cannot leave a key down.
        let ready = events.iter().all(|event| !event.is_null());
        for event in events.into_iter().filter(|event| !event.is_null()) {
            if ready {
                match pid {
                    Some(pid) => CGEventPostToPid(pid, event),
                    None => CGEventPost(0, event), // kCGHIDEventTap
                }
            }
            CFRelease(event);
        }
        ready
    }
}

pub(crate) fn release_modifiers(held: Modifiers) {
    let mut keys = Vec::new();
    // Left and right key codes: Control 59/62, Shift 56/60, Option 58/61, Command 55/54.
    for (on, codes) in [
        (held.ctrl, [59, 62]),
        (held.shift, [56, 60]),
        (held.alt, [58, 61]),
        (held.win, [55, 54]),
    ] {
        if on {
            keys.extend(codes.map(|code| (code, false, 0)));
        }
    }
    if !keys.is_empty() {
        post_keys(None, &keys);
    }
}

fn command_chord(key: u16) -> Result<()> {
    if !unsafe { CGPreflightPostEventAccess() } {
        return Err(PlatformError::Unsupported("synthetic input without Accessibility"));
    }
    let pid = super::frontmost_pid().ok_or(PlatformError::Unsupported("no frontmost app"))?;
    if post_keys(Some(pid), &[(key, true, FLAG_COMMAND), (key, false, FLAG_COMMAND)]) {
        Ok(())
    } else {
        Err(PlatformError::Os {
            op: "CGEventCreateKeyboardEvent",
            code: 0,
        })
    }
}

pub(crate) fn send_copy() -> Result<()> {
    command_chord(8) // kVK_ANSI_C
}

pub(crate) fn send_paste() -> Result<()> {
    command_chord(9) // kVK_ANSI_V
}

pub(crate) fn clipboard_sequence() -> u64 {
    NSPasteboard::generalPasteboard().changeCount() as u64
}

pub(crate) fn read_clipboard_now() -> Option<ClipboardSnapshot> {
    super::read_clipboard(NSPasteboard::generalPasteboard().changeCount())
}

/// Saved pasteboard items: per item, its standard types and their bytes.
#[derive(Debug, Default)]
pub(crate) struct SavedClipboard {
    items: Vec<Vec<(String, Vec<u8>)>>,
}

pub(crate) fn save_clipboard() -> Option<SavedClipboard> {
    objc2::rc::autoreleasepool(|_| {
        let board = NSPasteboard::generalPasteboard();
        let mut saved = SavedClipboard::default();
        let mut total = 0;
        let Some(items) = board.pasteboardItems() else {
            return Some(saved);
        };
        for item in items.iter() {
            let types: Vec<String> = item.types().iter().map(|kind| kind.to_string()).collect();
            // Concealed / transient content (password managers) is never held or restored.
            if types.iter().any(|kind| {
                matches!(
                    kind.as_str(),
                    "org.nspasteboard.ConcealedType" | "org.nspasteboard.TransientType"
                )
            }) {
                return None;
            }
            let image_without_png = types
                .iter()
                .any(|kind| kind == "public.tiff" || kind == "com.adobe.pdf")
                && !types.iter().any(|kind| kind == "public.png");
            if image_without_png {
                return None;
            }
            let mut kept = Vec::new();
            for kind in types.iter().filter(|kind| SAFE_TYPES.contains(&kind.as_str())) {
                let data = item.dataForType(&NSString::from_str(kind))?;
                total += data.len();
                if total > RESTORE_MAX_BYTES {
                    return None;
                }
                kept.push((kind.clone(), data.to_vec()));
            }
            if kept.is_empty() && !types.is_empty() {
                // Only app-private types: cannot restore faithfully.
                return None;
            }
            saved.items.push(kept);
        }
        Some(saved)
    })
}

/// Write `saved` back with `org.nspasteboard.TransientType` and Slipstream's own marker on every
/// item, so clipboard managers (and Slipstream) ignore the restore.
pub(crate) fn restore_clipboard(saved: &SavedClipboard) -> Result<()> {
    objc2::rc::autoreleasepool(|_| {
        let board = NSPasteboard::generalPasteboard();
        let items: Vec<Retained<NSPasteboardItem>> = saved
            .items
            .iter()
            .map(|types| {
                let item = NSPasteboardItem::new();
                for (kind, bytes) in types {
                    item.setData_forType(&NSData::with_bytes(bytes), &NSString::from_str(kind));
                }
                for marker in ["org.nspasteboard.TransientType", "app.slipstream.clipboard"] {
                    item.setData_forType(&NSData::with_bytes(b"1"), &NSString::from_str(marker));
                }
                item
            })
            .collect();
        board.clearContents();
        if items.is_empty() {
            return Ok(());
        }
        let objects: Vec<&ProtocolObject<dyn NSPasteboardWriting>> = items
            .iter()
            .map(|item| ProtocolObject::from_ref(&**item))
            .collect();
        if board.writeObjects(&NSArray::from_slice(&objects)) {
            Ok(())
        } else {
            Err(PlatformError::Unsupported("pasteboard write"))
        }
    })
}

pub(crate) fn activate_window(id: isize) -> bool {
    let pid = id as i32;
    if super::frontmost_pid() == Some(pid) {
        return true;
    }
    if let Some(app) = NSRunningApplication::runningApplicationWithProcessIdentifier(pid) {
        app.activateWithOptions(NSApplicationActivationOptions::empty());
    }
    for _ in 0..10 {
        if super::frontmost_pid() == Some(pid) {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(15));
    }
    false
}

pub(crate) fn screen_capture_permitted() -> bool {
    unsafe { CGPreflightScreenCaptureAccess() }
}

/// `screencapture -i -x <path>`: the system region / window picker, no shutter sound. Esc exits
/// without writing the file.
pub(crate) fn capture_screen_region(path: &Path) -> Result<bool> {
    let _ = std::fs::remove_file(path);
    let status = std::process::Command::new("/usr/sbin/screencapture")
        .arg("-i")
        .arg("-x")
        .arg(path)
        .status()?;
    let written = std::fs::metadata(path).is_ok_and(|meta| meta.len() > 0);
    if !status.success() && !written {
        return Ok(false);
    }
    Ok(written)
}
