//! Video playback for the shelf's preview panel (docs/perf/VIDEO_PLAYBACK.md).
//!
//! Shared, OS-free part: the [`VideoPlayer`] interface the shelf drives, and the frame ring a
//! player process writes and the shelf reads ([`FrameRing`]). Nothing here loads a codec, starts
//! a thread or allocates until [`open_video`] is called, which only happens when the user opens a
//! video's preview with a click (or arrows onto one while the preview is open). The player then
//! opens the file and pre-rolls, paused on the first frame, so Play starts at once.
//!
//! Windows: [`open_video`] starts a short-lived helper process (this same executable with
//! [`HELPER_ARG`]) that decodes with Media Foundation, plays the audio itself and writes
//! panel-sized frames into a shared-memory [`FrameRing`]. Control goes over the helper's stdin.
//! The helper exits when the player is dropped, or when the shelf process dies (its stdin
//! closes). Nothing of Media Foundation, Direct3D or the audio stack ever loads into the shelf.
//!
//! Other OSes: [`open_video`] reports [`PlatformError::Unsupported`]; the shelf then offers
//! "Open in player" (the default app). See docs/perf/CROSS_PLATFORM.md for the AVFoundation
//! (macOS) and GStreamer (Linux) plans, which can reuse this ring and protocol unchanged.

use std::{
    path::Path,
    sync::atomic::{AtomicU32, AtomicU64, Ordering},
};

use crate::{PlatformError, Result};

/// First argument that turns this executable into the video helper. Every binary that hosts the
/// shelf calls [`run_video_helper_if_requested`] first thing in `main`.
pub const HELPER_ARG: &str = "--slipstream-video-helper";

/// Where playback is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
#[repr(u32)]
pub enum VideoState {
    /// Starting the player, opening the file, waiting for the first frame.
    #[default]
    Loading = 0,
    Playing = 1,
    Paused = 2,
    /// Reached the end (paused on the last frame).
    Ended = 3,
    /// A definitive verdict: this system can't decode the file (Media Foundation rejected it, or
    /// isn't installed). Slow loads never turn into this; they stay `Loading`.
    Unsupported = 4,
    /// The player went away without a verdict (its helper process ended or crashed). Worth one
    /// retry; it says nothing about the file.
    Stopped = 5,
}

impl VideoState {
    pub fn from_u32(v: u32) -> Self {
        match v {
            1 => Self::Playing,
            2 => Self::Paused,
            3 => Self::Ended,
            4 => Self::Unsupported,
            5 => Self::Stopped,
            _ => Self::Loading,
        }
    }
}

/// What the player reports. Times are milliseconds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VideoStatus {
    pub state: VideoState,
    pub position_ms: u64,
    pub duration_ms: u64,
    pub muted: bool,
    /// Size of the frames in the ring (fitted into the requested box), 0 until known.
    pub frame_width: u32,
    pub frame_height: u32,
}

/// A playing video. Dropping it stops playback and releases everything (the helper exits).
pub trait VideoPlayer {
    fn play(&mut self);
    fn pause(&mut self);
    /// Seek to `position_ms`. `exact` = frame-accurate (on release of a scrub); otherwise the
    /// nearest key frame is fine (while scrubbing).
    fn seek(&mut self, position_ms: u64, exact: bool);
    fn set_muted(&mut self, muted: bool);
    fn status(&self) -> VideoStatus;
    /// If a frame newer than `after` is ready, call `sink(width, height, bgra)` with its tightly
    /// packed BGRA rows and return its sequence number.
    fn read_frame(&self, after: u64, sink: &mut dyn FnMut(u32, u32, &[u8])) -> Option<u64>;
}

/// Open `path` paused, with frames fitted into `max_width` × `max_height` physical pixels.
/// Returns at once. The player decodes the first frame and pre-rolls (status `Loading`, then
/// `Paused` with that frame in the ring); [`VideoPlayer::play`] then starts without delay.
pub fn open_video(path: &Path, max_width: u32, max_height: u32) -> Result<Box<dyn VideoPlayer>> {
    if max_width == 0 || max_height == 0 {
        return Err(PlatformError::InvalidArgument("empty video box".into()));
    }
    // The helper is this executable: only one whose `main` routes the helper argument may start
    // it (otherwise a test or example binary would re-run itself).
    if !HELPER_CAPABLE.load(Ordering::Acquire) {
        return Err(PlatformError::Unsupported("video playback in this executable"));
    }
    crate::imp::open_video(path, max_width, max_height)
}

static HELPER_CAPABLE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// If this process was started as the video helper, run it and never return. Call first thing
/// in `main` of every binary that can host the shelf. Costs one `args_os` check otherwise, and
/// marks this executable as able to host the helper ([`open_video`] refuses until then).
pub fn run_video_helper_if_requested() {
    let mut args = std::env::args_os().skip(1);
    if args.next().is_some_and(|a| a == HELPER_ARG) {
        let rest: Vec<std::ffi::OsString> = args.collect();
        crate::imp::run_video_helper(rest);
    }
    HELPER_CAPABLE.store(true, Ordering::Release);
}

/// Size of a `src_w` × `src_h` frame fitted into `max_w` × `max_h` (aspect kept, even sizes, never
/// upscaled past the source).
pub fn fit_frame(src_w: u32, src_h: u32, max_w: u32, max_h: u32) -> (u32, u32) {
    if src_w == 0 || src_h == 0 {
        return (max_w.max(2) & !1, max_h.max(2) & !1);
    }
    let scale = (max_w as f64 / src_w as f64).min(max_h as f64 / src_h as f64).min(1.0);
    let w = ((src_w as f64 * scale).round() as u32).max(2) & !1;
    let h = ((src_h as f64 * scale).round() as u32).max(2) & !1;
    (w, h)
}

/// Format `ms` as `m:ss` (or `h:mm:ss`).
pub fn format_clock(ms: u64) -> String {
    let s = ms / 1000;
    let (h, m, s) = (s / 3600, s / 60 % 60, s % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

// ---------------------------------------------------------------------------------------------
// Frame ring: a header and `SLOTS` frame slots in one shared block. One writer (the player
// process), one reader (the shelf). The writer fills slot `(seq + 1) % SLOTS` and then publishes
// `seq + 1`; the reader copies slot `seq % SLOTS` and checks `seq` again afterwards, so a frame
// the writer started overwriting during the copy is dropped instead of shown torn.
// ---------------------------------------------------------------------------------------------

/// Frames in the ring: one being shown, one ready, one being written.
pub const SLOTS: usize = 3;
const MAGIC: u32 = 0x5653_5753; // "SWSV"
/// Header bytes (one page, so slots start page-aligned).
pub const HEADER_BYTES: usize = 4096;

/// The ring's header, at the start of the shared block.
#[repr(C)]
pub struct RingHeader {
    magic: AtomicU32,
    /// Bytes per slot (the reader sized the block for `max_w * max_h * 4`).
    slot_bytes: AtomicU32,
    width: AtomicU32,
    height: AtomicU32,
    state: AtomicU32,
    muted: AtomicU32,
    seq: AtomicU64,
    position_ms: AtomicU64,
    duration_ms: AtomicU64,
    /// Bumped by the helper on every status change (diagnostics).
    updates: AtomicU64,
}

/// Bytes a ring for frames up to `max_w` × `max_h` needs.
pub fn ring_bytes(max_w: u32, max_h: u32) -> usize {
    HEADER_BYTES + SLOTS * slot_bytes(max_w, max_h)
}

fn slot_bytes(max_w: u32, max_h: u32) -> usize {
    max_w as usize * max_h as usize * 4
}

/// A view of a ring in memory the caller owns (a shared mapping, or a `Vec` in tests).
pub struct FrameRing {
    base: *mut u8,
    len: usize,
}

// The ring is a plain shared block; all header fields are atomics and slots are guarded by the
// sequence protocol above.
unsafe impl Send for FrameRing {}
unsafe impl Sync for FrameRing {}

impl FrameRing {
    /// # Safety
    /// `base` must point to `len` bytes, 8-byte aligned, valid for as long as the ring is used.
    pub unsafe fn new(base: *mut u8, len: usize) -> Self {
        assert!(len >= HEADER_BYTES && base as usize % 8 == 0);
        Self { base, len }
    }

    fn header(&self) -> &RingHeader {
        // Safety: `new` checked the size and alignment; the header is all atomics.
        unsafe { &*(self.base as *const RingHeader) }
    }

    /// Writer side, once: lay out an empty ring for frames up to `max_w` × `max_h`.
    pub fn init(&self, max_w: u32, max_h: u32) -> bool {
        if ring_bytes(max_w, max_h) > self.len {
            return false;
        }
        let h = self.header();
        h.slot_bytes.store(slot_bytes(max_w, max_h) as u32, Ordering::Relaxed);
        h.seq.store(0, Ordering::Relaxed);
        h.state.store(VideoState::Loading as u32, Ordering::Relaxed);
        h.magic.store(MAGIC, Ordering::Release);
        true
    }

    pub fn is_ready(&self) -> bool {
        self.header().magic.load(Ordering::Acquire) == MAGIC
    }

    fn slot_ptr(&self, seq: u64) -> Option<*mut u8> {
        let bytes = self.header().slot_bytes.load(Ordering::Relaxed) as usize;
        let offset = HEADER_BYTES + (seq as usize % SLOTS) * bytes;
        (bytes > 0 && offset + bytes <= self.len).then(|| unsafe { self.base.add(offset) })
    }

    /// Writer side: the frame size from now on (must fit the slot).
    pub fn set_frame_size(&self, w: u32, h: u32) -> bool {
        let fits = (w as usize * h as usize * 4) <= self.header().slot_bytes.load(Ordering::Relaxed) as usize;
        if fits {
            self.header().width.store(w, Ordering::Relaxed);
            self.header().height.store(h, Ordering::Relaxed);
        }
        fits
    }

    /// Writer side: fill the next slot with `fill(slot)` (tightly packed BGRA rows of the current
    /// frame size) and publish it. Returns the new sequence number.
    pub fn publish(&self, fill: impl FnOnce(&mut [u8])) -> Option<u64> {
        let h = self.header();
        let (w, ht) = (h.width.load(Ordering::Relaxed), h.height.load(Ordering::Relaxed));
        let next = h.seq.load(Ordering::Relaxed) + 1;
        let ptr = self.slot_ptr(next)?;
        let len = w as usize * ht as usize * 4;
        // Safety: slot_ptr checked the slot lies in the block, and set_frame_size that the
        // frame fits the slot. The reader never holds a slot across a publish of `seq + 2`.
        let slot = unsafe { std::slice::from_raw_parts_mut(ptr, len) };
        fill(slot);
        h.seq.store(next, Ordering::Release);
        Some(next)
    }

    /// Reader side: copy the newest frame if it is newer than `after`.
    pub fn read(&self, after: u64, sink: &mut dyn FnMut(u32, u32, &[u8])) -> Option<u64> {
        if !self.is_ready() {
            return None;
        }
        let h = self.header();
        let seq = h.seq.load(Ordering::Acquire);
        if seq == 0 || seq <= after {
            return None;
        }
        let (w, ht) = (h.width.load(Ordering::Relaxed), h.height.load(Ordering::Relaxed));
        let len = w as usize * ht as usize * 4;
        let ptr = self.slot_ptr(seq)?;
        if len == 0 || len > h.slot_bytes.load(Ordering::Relaxed) as usize {
            return None;
        }
        // Safety: inside the block (slot_ptr); the writer may be writing *another* slot.
        let slot = unsafe { std::slice::from_raw_parts(ptr, len) };
        sink(w, ht, slot);
        // The writer reuses this slot only when it writes `seq + SLOTS`, which starts after it
        // published `seq + SLOTS - 1`. Seeing that means the copy may be torn.
        let now = h.seq.load(Ordering::Acquire);
        (now < seq + SLOTS as u64 - 1).then_some(seq)
    }

    /// Writer side: publish the playback status.
    pub fn set_status(&self, state: VideoState, position_ms: u64, duration_ms: u64, muted: bool) {
        let h = self.header();
        h.position_ms.store(position_ms, Ordering::Relaxed);
        h.duration_ms.store(duration_ms, Ordering::Relaxed);
        h.muted.store(u32::from(muted), Ordering::Relaxed);
        h.state.store(state as u32, Ordering::Release);
        h.updates.fetch_add(1, Ordering::Relaxed);
    }

    /// Reader side.
    pub fn status(&self) -> VideoStatus {
        if !self.is_ready() {
            return VideoStatus::default();
        }
        let h = self.header();
        VideoStatus {
            state: VideoState::from_u32(h.state.load(Ordering::Acquire)),
            position_ms: h.position_ms.load(Ordering::Relaxed),
            duration_ms: h.duration_ms.load(Ordering::Relaxed),
            muted: h.muted.load(Ordering::Relaxed) != 0,
            frame_width: h.width.load(Ordering::Relaxed),
            frame_height: h.height.load(Ordering::Relaxed),
        }
    }
}

/// A control command, as one line on the helper's stdin.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Command {
    Play,
    Pause,
    Seek { position_ms: u64, exact: bool },
    Mute(bool),
}

impl Command {
    pub fn to_line(self) -> String {
        match self {
            Self::Play => "play\n".into(),
            Self::Pause => "pause\n".into(),
            Self::Seek { position_ms, exact } => format!("seek {position_ms} {}\n", u8::from(exact)),
            Self::Mute(m) => format!("mute {}\n", u8::from(m)),
        }
    }

    pub fn parse(line: &str) -> Option<Self> {
        let mut parts = line.split_whitespace();
        match parts.next()? {
            "play" => Some(Self::Play),
            "pause" => Some(Self::Pause),
            "seek" => {
                let position_ms = parts.next()?.parse().ok()?;
                let exact = parts.next().is_some_and(|v| v == "1");
                Some(Self::Seek { position_ms, exact })
            }
            "mute" => Some(Self::Mute(parts.next()? == "1")),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ring(max_w: u32, max_h: u32) -> (Vec<u64>, FrameRing) {
        let mut mem = vec![0u64; ring_bytes(max_w, max_h).div_ceil(8)];
        let ring = unsafe { FrameRing::new(mem.as_mut_ptr().cast(), mem.len() * 8) };
        (mem, ring)
    }

    #[test]
    fn ring_publishes_and_reads_frames_in_order() {
        let (_mem, ring) = ring(4, 2);
        assert!(ring.read(0, &mut |_, _, _| panic!("not ready")).is_none());
        assert!(ring.init(4, 2));
        assert!(ring.read(0, &mut |_, _, _| panic!("no frame yet")).is_none());
        assert!(ring.set_frame_size(4, 2));
        assert!(!ring.set_frame_size(8, 2), "bigger than the slot");
        for n in 1..=7u8 {
            assert_eq!(ring.publish(|px| px.fill(n)), Some(u64::from(n)));
            let mut seen = None;
            let seq = ring.read(u64::from(n) - 1, &mut |w, h, px| {
                assert_eq!((w, h, px.len()), (4, 2, 32));
                seen = Some(px[0]);
            });
            assert_eq!((seq, seen), (Some(u64::from(n)), Some(n)));
            assert!(ring.read(u64::from(n), &mut |_, _, _| panic!("same frame")).is_none());
        }
    }

    #[test]
    fn ring_drops_a_frame_overwritten_during_the_copy() {
        let (_mem, ring) = ring(2, 2);
        ring.init(2, 2);
        ring.set_frame_size(2, 2);
        ring.publish(|px| px.fill(1));
        // The writer gets two frames ahead while the reader copies frame 1.
        let got = ring.read(0, &mut |_, _, _| {
            ring.publish(|px| px.fill(2));
            ring.publish(|px| px.fill(3));
        });
        assert_eq!(got, None);
        // One frame ahead is fine: that slot isn't the one being read.
        let (_mem2, ring2) = self::ring(2, 2);
        ring2.init(2, 2);
        ring2.set_frame_size(2, 2);
        ring2.publish(|px| px.fill(1));
        let got = ring2.read(0, &mut |_, _, _| {
            ring2.publish(|px| px.fill(2));
        });
        assert_eq!(got, Some(1));
    }

    #[test]
    fn status_round_trips() {
        let (_mem, ring) = ring(2, 2);
        assert_eq!(ring.status(), VideoStatus::default());
        ring.init(2, 2);
        ring.set_frame_size(2, 2);
        ring.set_status(VideoState::Playing, 1500, 12_000, true);
        let s = ring.status();
        assert_eq!((s.state, s.position_ms, s.duration_ms, s.muted), (VideoState::Playing, 1500, 12_000, true));
        assert_eq!((s.frame_width, s.frame_height), (2, 2));
    }

    #[test]
    fn commands_round_trip() {
        for c in [
            Command::Play,
            Command::Pause,
            Command::Seek { position_ms: 61_250, exact: true },
            Command::Seek { position_ms: 0, exact: false },
            Command::Mute(true),
            Command::Mute(false),
        ] {
            assert_eq!(Command::parse(&c.to_line()), Some(c));
        }
        assert_eq!(Command::parse("bogus"), None);
        assert_eq!(Command::parse("seek x"), None);
    }

    #[test]
    fn fit_keeps_aspect_and_never_upscales() {
        assert_eq!(fit_frame(1920, 1080, 800, 600), (800, 450));
        assert_eq!(fit_frame(3840, 2160, 1200, 700), (1200, 674));
        assert_eq!(fit_frame(640, 360, 1200, 700), (640, 360));
        assert_eq!(fit_frame(1080, 1920, 800, 600), (338, 600));
        assert_eq!(fit_frame(0, 0, 801, 601), (800, 600));
    }

    #[test]
    fn clock_format() {
        assert_eq!(format_clock(0), "0:00");
        assert_eq!(format_clock(61_999), "1:01");
        assert_eq!(format_clock(3_723_000), "1:02:03");
    }
}
