//! On-demand clipboard access for the capture shortcuts: read what is on the clipboard right now,
//! and save / restore the user's previous clipboard around a synthetic copy.

use windows::Win32::System::DataExchange::{EnumClipboardFormats, GetClipboardFormatNameW};

use super::{
    available, is_excluded_by_privacy, read_payload, read_privacy_signals, read_raw,
    ClipboardFormats, ClipboardOpenGuard, RawSnapshot,
};
use crate::{
    selection::{restore_plan, ClipboardFormatInfo, RESTORE_MAX_BYTES},
    ClipboardSnapshot, Result,
};
use windows::Win32::System::DataExchange::{GetClipboardSequenceNumber, OpenClipboard};

fn open() -> Option<ClipboardOpenGuard> {
    for attempt in 0..10u64 {
        if unsafe { OpenClipboard(None) }.is_ok() {
            return Some(ClipboardOpenGuard);
        }
        std::thread::sleep(std::time::Duration::from_millis(10 + attempt * 5));
    }
    None
}

/// The clipboard's current content as a snapshot attributed to the foreground app. Privacy
/// markers are honoured (`excluded` set, content left empty). `None` when the clipboard is busy.
pub(crate) fn read_now() -> Option<ClipboardSnapshot> {
    let formats = ClipboardFormats::register();
    let open_guard = open()?;
    let excluded = is_excluded_by_privacy(read_privacy_signals(&formats));
    let mut job = RawSnapshot {
        sequence: unsafe { GetClipboardSequenceNumber() },
        excluded,
        ..Default::default()
    };
    if !excluded && read_payload(&formats, &mut job) != 0 {
        // A partially readable file list is not captured (like the watcher).
        job.files.clear();
    }
    drop(open_guard);
    let mut snapshot = job.decode();
    if !snapshot.excluded {
        snapshot.source = super::super::window::foreground_app().or(snapshot.source);
    }
    Some(snapshot)
}

/// A bounded copy of the clipboard's standard formats, written back by [`restore_transient`].
#[derive(Debug, Default)]
pub(crate) struct SavedClipboard {
    formats: Vec<(u32, Vec<u8>)>,
}

fn format_name(id: u32) -> String {
    if id < 0xC000 {
        return String::new();
    }
    let mut buf = [0u16; 128];
    let len = unsafe { GetClipboardFormatNameW(id, &mut buf) }.max(0) as usize;
    String::from_utf16_lossy(&buf[..len])
}

/// Snapshot the clipboard for restoring, or `None` when that is not safe: OLE / delayed-render
/// content (Office, Photoshop), images without a PNG copy, unknown-only formats, or more than
/// [`RESTORE_MAX_BYTES`]. Reading only the formats it keeps never forces a delayed render of the
/// others.
pub(crate) fn save_for_restore() -> Option<SavedClipboard> {
    let _open = open()?;
    let mut listed = Vec::new();
    let mut id = 0;
    loop {
        id = unsafe { EnumClipboardFormats(id) };
        if id == 0 || listed.len() >= 256 {
            break;
        }
        listed.push(ClipboardFormatInfo {
            id,
            name: format_name(id),
        });
    }
    let keep = restore_plan(&listed)?;
    let mut saved = SavedClipboard::default();
    let mut total = 0;
    for id in keep {
        if !available(id) {
            continue;
        }
        let bytes = read_raw(id, RESTORE_MAX_BYTES - total);
        if bytes.is_empty() {
            // Unreadable or over the remaining budget: a partial restore would lose data.
            return None;
        }
        total += bytes.len();
        saved.formats.push((id, bytes));
    }
    Some(saved)
}

/// Write `saved` back, marked transient for clipboard managers and Win+V
/// (`ExcludeClipboardContentFromMonitorProcessing`, `CanIncludeInClipboardHistory = 0`) and as
/// our own write, so neither Slipstream nor clipboard history records a duplicate.
pub(crate) fn restore_transient(saved: &SavedClipboard) -> Result<()> {
    super::super::clipboard_write::write_transient(saved.formats.clone())
}
