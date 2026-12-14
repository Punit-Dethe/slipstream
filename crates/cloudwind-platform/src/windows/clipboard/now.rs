//! On-demand clipboard access for the capture shortcuts: read what is on the clipboard right now.

use super::{
    is_excluded_by_privacy, read_payload, read_privacy_signals, ClipboardFormats,
    ClipboardOpenGuard, RawSnapshot,
};
use crate::ClipboardSnapshot;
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
