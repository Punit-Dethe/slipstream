//! Inline video playback in the preview panel (docs/perf/VIDEO_PLAYBACK.md). Shared code: the
//! player itself is `cloudwind_platform::video` (a helper process on Windows, unavailable
//! elsewhere, which shows "Open in player").
//!
//! Lifecycle, owned by [`crate::preview_view::PreviewView`]:
//! - a click that opens a video's preview starts the player at once; arrowing onto a video while
//!   the preview is open starts it after [`FOLLOW_DEBOUNCE`], so fast arrowing never spawns and
//!   kills players back to back. Nothing starts on hover, scroll or shelf open;
//! - the player pre-rolls paused on the first frame, so Play (button or Space) starts at once;
//! - switching to another item, closing the preview or hiding the shelf drops the player: the
//!   helper exits and every frame buffer here is freed.
//!
//! Frames: the shelf copies each new frame from the player's ring into one of two RGB8 pixel
//! buffers (ping-pong, so Slint never sees a buffer being written) and installs it on the frame
//! `Image` only, so a frame redraws just the video rectangle. Polling happens on the compositor
//! clock (a `FrameDriver` on the shelf window) only while loading, playing or settling a seek;
//! paused, nothing runs.

use std::{
    cell::{Cell, RefCell},
    path::PathBuf,
    rc::{Rc, Weak},
    time::{Duration, Instant},
};

use cloudwind_platform::video::{format_clock, open_video, VideoPlayer, VideoState, VideoStatus};
use cloudwind_shelf_core::ItemId;
use slint::{ComponentHandle, Image, Rgb8Pixel, SharedPixelBuffer, Timer, TimerMode};

use crate::{PreviewVideo, ShelfWindow};

/// Makes a player for (file, max width, max height); `None` = unsupported.
pub type PlayerFactory = Rc<dyn Fn(&std::path::Path, u32, u32) -> Option<Box<dyn VideoPlayer>>>;

thread_local! {
    static FACTORY: RefCell<Option<PlayerFactory>> = const { RefCell::new(None) };
}

/// Replace the platform player (tests and screenshots: a scripted fake player). `None` restores it.
#[doc(hidden)]
pub fn set_player_factory(factory: Option<PlayerFactory>) {
    FACTORY.set(factory);
}

/// Arrowing onto a video waits this long before starting its player.
pub(crate) const FOLLOW_DEBOUNCE: Duration = Duration::from_millis(150);
/// Keep polling this long after a command (its effect arrives asynchronously).
/// Time-based rather than frame-counted so 60 Hz and 240 Hz displays behave identically.
const SETTLE_DURATION: Duration = Duration::from_millis(750);
/// Scrub seeks go out at most this often; the last one always goes out (exact) on release.
const SCRUB_INTERVAL: Duration = Duration::from_millis(40);

#[derive(Default)]
struct Inner {
    /// Monotonic token bumped on every `prepare` and `stop` so a cancelled debounce timer can
    /// never open a player for a later or already-dismissed target.
    generation: u64,
    /// What should play: the previewed item, its file and the frame box (physical px).
    target: Option<(ItemId, PathBuf, (u32, u32))>,
    player: Option<Box<dyn VideoPlayer>>,
    /// No player could start (unsupported OS or failure to launch), or one stopped twice.
    failed: bool,
    /// A player went away without a verdict once (`VideoState::Stopped`) and was restarted.
    retried: bool,
    status: VideoStatus,
    seq: u64,
    /// The user pressed play or scrubbed: frames replace the poster from now on.
    started: bool,
    buffers: [Option<SharedPixelBuffer<Rgb8Pixel>>; 2],
    next_buffer: usize,
    has_frame: bool,
    settle_until: Option<Instant>,
    /// Scrub in progress: the fraction shown, whether to resume afterwards, the last seek sent.
    scrub: Option<f32>,
    resume_after_scrub: bool,
    last_scrub_seek: Option<Instant>,
    pending_scrub_seek: Option<u64>,
    /// What the window shows, to set properties only on change.
    shown: PreviewVideo,
    shown_progress: f32,
    /// Trace mark for the pre-rolled player was written (perf harness).
    ready_marked: bool,
    /// When the window last got the playback position (see `tick`).
    published_at: Option<Instant>,
}

pub(crate) struct VideoView {
    window: slint::Weak<ShelfWindow>,
    inner: RefCell<Inner>,
    start_timer: Timer,
    /// Without a compositor-backed window (tests, other OSes): a 16 ms timer while active.
    fallback_timer: Timer,
    compositor_backed: Cell<Option<bool>>,
    this: Weak<VideoView>,
}

impl VideoView {
    pub(crate) fn new(window: &ShelfWindow) -> Rc<Self> {
        Rc::new_cyclic(|this| Self {
            window: window.as_weak(),
            inner: RefCell::new(Inner::default()),
            start_timer: Timer::default(),
            fallback_timer: Timer::default(),
            compositor_backed: Cell::new(None),
            this: this.clone(),
        })
    }

    /// The preview now shows the video `id` at `path`: start its player now, or after `delay`.
    pub(crate) fn prepare(&self, id: &ItemId, path: PathBuf, frame_box: (u32, u32), delay: Option<Duration>) {
        if self.inner.borrow().target.as_ref().is_some_and(|(t, p, _)| t == id && *p == path) {
            if delay.is_none() {
                let needs_start = {
                    let inner = self.inner.borrow();
                    inner.player.is_none() && !inner.failed
                };
                if needs_start {
                    self.start(false);
                }
            }
            return;
        }
        self.stop();
        let generation = {
            let mut inner = self.inner.borrow_mut();
            inner.generation = inner.generation.wrapping_add(1);
            inner.target = Some((id.clone(), path, frame_box));
            inner.generation
        };
        self.publish();
        match delay {
            Some(delay) => {
                let this = self.this.clone();
                self.start_timer.start(TimerMode::SingleShot, delay, move || {
                    if let Some(view) = this.upgrade() {
                        if view.inner.borrow().generation == generation {
                            view.start(false);
                        }
                    }
                });
            }
            None => self.start(false),
        }
    }

    /// Whether a video is targeted (its preview is showing).
    #[allow(dead_code)]
    pub(crate) fn is_active(&self) -> bool {
        self.inner.borrow().target.is_some()
    }

    /// Drop the player and every frame; the window shows the poster again.
    pub(crate) fn stop(&self) {
        self.start_timer.stop();
        self.fallback_timer.stop();
        let player = {
            let mut inner = self.inner.borrow_mut();
            let generation = inner.generation.wrapping_add(1);
            let player = inner.player.take();
            *inner = Inner {
                generation,
                ..Inner::default()
            };
            player
        };
        // Dropping the player ends the helper process (never waits on it).
        drop(player);
        if let Some(window) = self.window.upgrade() {
            window.set_preview_video_frame(Image::default());
            window.set_preview_video(PreviewVideo::default());
            window.set_preview_video_progress(0.0);
        }
    }

    fn start(&self, play: bool) {
        self.start_timer.stop();
        {
            let mut inner = self.inner.borrow_mut();
            if inner.player.is_some() {
                return;
            }
            let Some((_, path, (w, h))) = inner.target.clone() else {
                return;
            };
            let opened = match FACTORY.with_borrow(Clone::clone) {
                Some(factory) => factory(&path, w, h).ok_or(()),
                None => open_video(&path, w, h).map_err(|_| ()),
            };
            match opened {
                Ok(mut player) => {
                    crate::perf::mark("video_open");
                    if play {
                        player.play();
                        crate::perf::mark("video_play");
                        inner.started = true;
                    }
                    inner.player = Some(player);
                    inner.failed = false;
                }
                Err(_) => inner.failed = true,
            }
        }
        self.publish();
        self.kick();
    }

    /// Play/pause (the button, Space). Starts the player if it isn't running yet.
    pub(crate) fn toggle(&self) {
        let (needs_start, failed) = {
            let inner = self.inner.borrow();
            (inner.target.is_some() && inner.player.is_none(), inner.failed)
        };
        if failed {
            return;
        }
        if needs_start {
            self.start(true);
            return;
        }
        {
            let mut inner = self.inner.borrow_mut();
            let state = inner.status.state;
            let Some(player) = inner.player.as_mut() else { return };
            match state {
                VideoState::Playing => player.pause(),
                // Stopped: the next tick restarts the player.
                VideoState::Unsupported | VideoState::Stopped => return,
                _ => {
                    player.play();
                    crate::perf::mark("video_play");
                    inner.started = true;
                    // Show the playing state at once; the player confirms within a frame.
                    inner.status.state = VideoState::Playing;
                }
            }
            if state == VideoState::Playing {
                inner.status.state = VideoState::Paused;
            }
            inner.settle_until = Some(Instant::now() + SETTLE_DURATION);
        }
        self.publish();
        self.kick();
    }

    pub(crate) fn toggle_mute(&self) {
        {
            let mut inner = self.inner.borrow_mut();
            let muted = !inner.status.muted;
            let Some(player) = inner.player.as_mut() else { return };
            player.set_muted(muted);
            inner.status.muted = muted;
            inner.settle_until = Some(Instant::now() + SETTLE_DURATION);
        }
        self.publish();
        self.kick();
    }

    /// The seek bar: `pressed` starts a scrub (pauses), moves update it, release seeks exactly
    /// and resumes if it was playing.
    pub(crate) fn scrub(&self, fraction: f32, phase: ScrubPhase) {
        let fraction = fraction.clamp(0.0, 1.0);
        {
            let mut inner = self.inner.borrow_mut();
            if inner.player.is_none() || inner.status.duration_ms == 0 {
                return;
            }
            let target = (fraction as f64 * inner.status.duration_ms as f64) as u64;
            if phase == ScrubPhase::Begin {
                inner.resume_after_scrub = inner.status.state == VideoState::Playing;
                if inner.resume_after_scrub {
                    if let Some(p) = inner.player.as_mut() {
                        p.pause();
                    }
                    inner.status.state = VideoState::Paused;
                }
                inner.last_scrub_seek = None;
            }
            inner.started = true;
            inner.scrub = Some(fraction);
            inner.settle_until = Some(Instant::now() + SETTLE_DURATION);
            match phase {
                ScrubPhase::End => {
                    inner.scrub = None;
                    inner.pending_scrub_seek = None;
                    inner.status.position_ms = target;
                    let resume = std::mem::take(&mut inner.resume_after_scrub);
                    if let Some(p) = inner.player.as_mut() {
                        p.seek(target, true);
                        if resume {
                            p.play();
                        }
                    }
                    if resume {
                        inner.status.state = VideoState::Playing;
                    }
                }
                _ => {
                    let due = inner.last_scrub_seek.is_none_or(|t| t.elapsed() >= SCRUB_INTERVAL);
                    if due {
                        inner.last_scrub_seek = Some(Instant::now());
                        inner.pending_scrub_seek = None;
                        if let Some(p) = inner.player.as_mut() {
                            p.seek(target, false);
                        }
                    } else {
                        inner.pending_scrub_seek = Some(target);
                    }
                }
            }
        }
        self.publish();
        self.kick();
    }

    /// Bytes of frame buffers held here (0 unless frames are on screen).
    pub(crate) fn held_bytes(&self) -> usize {
        self.inner
            .borrow()
            .buffers
            .iter()
            .flatten()
            .map(|b| b.width() as usize * b.height() as usize * 3)
            .sum()
    }

    fn needs_frames(&self) -> bool {
        let inner = self.inner.borrow();
        let settling = inner
            .settle_until
            .is_some_and(|until| Instant::now() < until);
        inner.player.is_some()
            && (matches!(inner.status.state, VideoState::Loading | VideoState::Playing)
                || settling
                || inner.pending_scrub_seek.is_some())
    }

    /// Make sure frames are being polled (compositor clock, or the fallback timer).
    fn kick(&self) {
        if !self.needs_frames() {
            return;
        }
        let Some(window) = self.window.upgrade() else { return };
        if self.compositor_backed.get().is_none() {
            self.compositor_backed.set(Some(self.register(&window)));
        }
        if self.compositor_backed.get() == Some(true) {
            #[cfg(windows)]
            if let Ok(handle) = cloudwind_platform::ShelfWindowHandle::from_window(&window.window().window_handle()) {
                crate::windows::request_frame_for_handle(&handle);
            }
        } else if !self.fallback_timer.running() {
            let this = self.this.clone();
            self.fallback_timer.start(TimerMode::Repeated, Duration::from_millis(16), move || {
                if let Some(view) = this.upgrade() {
                    view.tick();
                }
            });
        }
    }

    #[cfg(windows)]
    fn register(&self, window: &ShelfWindow) -> bool {
        let Ok(handle) = cloudwind_platform::ShelfWindowHandle::from_window(&window.window().window_handle()) else {
            return false;
        };
        let weak: Weak<dyn crate::notch_motion::FrameDriver> = self.this.clone();
        crate::windows::register_frame_driver(&handle, weak)
    }

    #[cfg(not(windows))]
    fn register(&self, _window: &ShelfWindow) -> bool {
        false
    }

    /// One frame: read the player's status and newest frame, update the window.
    pub(crate) fn tick(&self) {
        let Some(window) = self.window.upgrade() else { return };
        if self.inner.borrow().player.as_ref().is_some_and(|p| p.status().state == VideoState::Stopped) {
            self.recover();
            return;
        }
        let publish = {
            let mut inner = self.inner.borrow_mut();
            let inner = &mut *inner;
            let Some(player) = inner.player.as_mut() else {
                self.fallback_timer.stop();
                return;
            };
            if let Some(target) = inner.pending_scrub_seek {
                if inner.last_scrub_seek.is_none_or(|t| t.elapsed() >= SCRUB_INTERVAL) {
                    inner.pending_scrub_seek = None;
                    inner.last_scrub_seek = Some(Instant::now());
                    player.seek(target, false);
                }
            }
            let status = player.status();
            // Local predictions (play/pause pressed) stand until the player catches up or the
            // settle window ends.
            let settling = inner
                .settle_until
                .is_some_and(|until| Instant::now() < until);
            if !settling {
                inner.settle_until = None;
            }
            let keep_predicted = settling
                && matches!(inner.status.state, VideoState::Playing | VideoState::Paused)
                && matches!(status.state, VideoState::Playing | VideoState::Paused)
                && status.state != inner.status.state;
            let predicted = inner.status;
            inner.status = status;
            if keep_predicted {
                inner.status.state = predicted.state;
                inner.status.muted = predicted.muted;
            }
            if settling && inner.status.muted != predicted.muted && status.muted != predicted.muted {
                inner.status.muted = predicted.muted;
            }
            if !inner.ready_marked && status.state != VideoState::Loading {
                inner.ready_marked = true;
                crate::perf::mark("video_ready");
            }
            let mut frame_installed = false;
            // Frames: once started, or when there is no poster (or the Shell poster is lower-res
            // than the pre-rolled hardware-decoded first frame, e.g. Explorer's 256 px thumbcache).
            let preview = window.get_preview();
            let poster_size = preview.image.size();
            let upgrade_poster = !preview.has_image
                || (status.frame_width > 0
                    && status.frame_height > 0
                    && (status.frame_width > poster_size.width
                        || status.frame_height > poster_size.height));
            if inner.started || upgrade_poster || inner.has_frame {
                let slot = inner.next_buffer;
                let mut installed = None;
                let buffers = &mut inner.buffers;
                if let Some(seq) = player.read_frame(inner.seq, &mut |w, h, bgra| {
                    let buffer = buffers[slot]
                        .take()
                        .filter(|b| b.width() == w && b.height() == h)
                        .unwrap_or_else(|| SharedPixelBuffer::new(w, h));
                    let mut buffer = buffer;
                    bgra_to_rgb(bgra, buffer.make_mut_bytes());
                    installed = Some(buffer);
                }) {
                    inner.seq = seq;
                }
                frame_installed = installed.is_some();
                if let Some(buffer) = installed {
                    window.set_preview_video_frame(Image::from_rgb8(buffer.clone()));
                    inner.buffers[slot] = Some(buffer);
                    inner.next_buffer = 1 - slot;
                    inner.has_frame = true;
                    crate::perf::mark("video_frame");
                }
            }
            // While playing, the position moves on every tick, but the window only needs it with a
            // new frame: publishing between frames would re-render the seek bar at the display rate
            // instead of the video's. State changes (ended, paused) and audio-only files (no frames)
            // still publish, the latter at 4 Hz.
            let changed = inner.status.state != predicted.state || inner.status.muted != predicted.muted;
            let stale = inner.published_at.is_none_or(|t| t.elapsed() >= Duration::from_millis(250));
            changed || stale || frame_installed || inner.status.state != VideoState::Playing
        };
        if publish {
            self.publish();
        }
        if !self.needs_frames() {
            self.fallback_timer.stop();
        }
    }

    /// The player went away without saying the file can't play (its helper crashed or was
    /// killed): start a fresh one once, keeping the play intent. A second loss gives up.
    fn recover(&self) {
        let (retry, play) = {
            let mut inner = self.inner.borrow_mut();
            let play = inner.started && !matches!(inner.status.state, VideoState::Paused | VideoState::Ended);
            drop(inner.player.take());
            inner.seq = 0;
            inner.status = VideoStatus::default();
            let retry = !inner.retried;
            inner.retried = true;
            inner.failed = !retry;
            (retry, play)
        };
        if retry {
            self.start(play);
        } else {
            self.fallback_timer.stop();
            self.publish();
        }
    }

    /// Push the state to the window (only what changed).
    fn publish(&self) {
        let Some(window) = self.window.upgrade() else { return };
        let mut inner = self.inner.borrow_mut();
        inner.published_at = Some(Instant::now());
        let st = inner.status;
        let state = if inner.target.is_none() {
            ""
        } else if inner.failed {
            "unsupported"
        } else if inner.player.is_none() {
            "idle"
        } else {
            match st.state {
                // Stopped is about to be retried (`recover`): still loading as far as anyone can see.
                VideoState::Loading | VideoState::Stopped => "loading",
                VideoState::Playing => "playing",
                VideoState::Paused => "paused",
                VideoState::Ended => "ended",
                VideoState::Unsupported => "unsupported",
            }
        };
        let progress = match inner.scrub {
            Some(f) => f,
            None if st.duration_ms > 0 => (st.position_ms as f64 / st.duration_ms as f64).clamp(0.0, 1.0) as f32,
            None => 0.0,
        };
        let position = match inner.scrub {
            Some(f) => (f as f64 * st.duration_ms as f64) as u64,
            None => st.position_ms,
        };
        let next = PreviewVideo {
            state: state.into(),
            started: inner.started,
            show_frame: inner.has_frame,
            muted: st.muted,
            scrubbing: inner.scrub.is_some(),
            elapsed: if st.duration_ms > 0 { format_clock(position).into() } else { Default::default() },
            total: if st.duration_ms > 0 { format_clock(st.duration_ms).into() } else { Default::default() },
        };
        if next != inner.shown {
            window.set_preview_video(next.clone());
            inner.shown = next;
        }
        if (progress - inner.shown_progress).abs() > f32::EPSILON {
            window.set_preview_video_progress(progress);
            inner.shown_progress = progress;
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ScrubPhase {
    Begin,
    Move,
    End,
}

#[cfg(windows)]
impl crate::notch_motion::FrameDriver for VideoView {
    fn is_running(&self) -> bool {
        self.needs_frames()
    }

    fn advance_frame(&self, _now: Instant) {
        self.tick();
    }
}

/// Tightly packed BGRA → RGB (the frame is opaque; RGB8 is a quarter smaller and Slint draws it
/// without blending).
fn bgra_to_rgb(src: &[u8], dst: &mut [u8]) {
    for (d, s) in dst.chunks_exact_mut(3).zip(src.chunks_exact(4)) {
        d[0] = s[2];
        d[1] = s[1];
        d[2] = s[0];
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bgra_converts_to_rgb() {
        let src = [1, 2, 3, 255, 10, 20, 30, 255];
        let mut dst = [0u8; 6];
        bgra_to_rgb(&src, &mut dst);
        assert_eq!(dst, [3, 2, 1, 30, 20, 10]);
    }
}
