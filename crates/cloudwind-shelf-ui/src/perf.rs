//! Opt-in frame trace for the whole-process perf harness (docs/perf/HARNESS.md). Plain std, so
//! it builds on every OS (the preview mark is shared code).
//!
//! Off by default: each presented frame costs one relaxed atomic load. The agent's perf probe
//! turns it on only when `CLOUDWIND_PERF_PROBE` is set, and drains the records into its trace.

use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        Mutex,
    },
    time::Instant,
};

static ENABLED: AtomicBool = AtomicBool::new(false);
static FRAMES: Mutex<Vec<Frame>> = Mutex::new(Vec::new());
static LAST: Mutex<Option<Instant>> = Mutex::new(None);
static MARKS: Mutex<Vec<(Instant, &'static str)>> = Mutex::new(Vec::new());

/// One `present` of a layered window: Slint rendering plus `UpdateLayeredWindowIndirect`.
#[derive(Clone, Copy, Debug)]
pub struct Frame {
    pub hwnd: isize,
    pub start: Instant,
    pub end: Instant,
}

/// Start recording frames (the perf probe calls this once at startup).
pub fn enable() {
    FRAMES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .reserve(4096);
    ENABLED.store(true, Ordering::Relaxed);
}

/// Take the frames recorded so far.
pub fn take_frames() -> Vec<Frame> {
    std::mem::take(&mut *FRAMES.lock().unwrap_or_else(|e| e.into_inner()))
}

/// Note a named moment, such as preview pixels arriving (if tracing is on).
#[inline]
pub(crate) fn mark(name: &'static str) {
    if ENABLED.load(Ordering::Relaxed) {
        MARKS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push((Instant::now(), name));
    }
}

/// Take the marks recorded so far.
pub fn take_marks() -> Vec<(Instant, &'static str)> {
    std::mem::take(&mut *MARKS.lock().unwrap_or_else(|e| e.into_inner()))
}

/// When the most recent frame finished.
pub fn last_frame_end() -> Option<Instant> {
    *LAST.lock().unwrap_or_else(|e| e.into_inner())
}

/// Records one frame when dropped (if tracing is on). Used by the native window platform
/// (Windows today); a future native macOS/Linux platform wraps its present the same way.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) struct FrameTrace(Option<(isize, Instant)>);

#[cfg_attr(not(windows), allow(dead_code))]
impl FrameTrace {
    #[inline]
    pub(crate) fn begin(hwnd: isize) -> Self {
        Self(ENABLED.load(Ordering::Relaxed).then(|| (hwnd, Instant::now())))
    }
}

impl Drop for FrameTrace {
    #[inline]
    fn drop(&mut self) {
        if let Some((hwnd, start)) = self.0 {
            let end = Instant::now();
            *LAST.lock().unwrap_or_else(|e| e.into_inner()) = Some(end);
            FRAMES
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(Frame { hwnd, start, end });
        }
    }
}
