//! Platform-agnostic state machine for the desktop status notch:
//! - One batch notch for multi-item transfers (phone→PC and PC→phone) with live progress ring.
//! - Smooth in-place morph to completion if the batch finishes while the notch is still up.
//! - Full close animation (200 ms) then fresh full open animation (250 ms) if it finishes later.
//! - Animations are never interrupted mid-way: anything arriving while opening or closing is
//!   queued and coalesced until the active motion finishes cleanly.
//! - Optional bounded near-completion hold when throughput + remaining bytes reliably show the
//!   batch is about to finish within ~1.8 s.
//! - A pairing code stays down until its session ends; other notices wait behind it.
//! - Time-window coalescing for older peers that send no batch metadata.

use std::{
    collections::{HashSet, VecDeque},
    time::{Duration, Instant},
};

use cloudwind_shelf_core::ItemId;

use crate::{PairCode, StatusNotice, TransferDirection, STATUS_NOTCH_OPEN_SECS};

/// How long a status notch stays down before retracting (same for single and batch notices).
pub const NOTCH_HOLD: Duration = Duration::from_millis(2600);
/// Recheck cadence while the pointer hovers over the notch.
pub const NOTCH_HOVER_RECHECK: Duration = Duration::from_millis(600);

/// Maximum ETA (seconds) at which a batch notch stays open rather than closing and immediately
/// reopening for completion.
const NEAR_COMPLETION_ETA_SECS: f64 = 1.8;
/// Hard cap on near-completion extension beyond [`NOTCH_HOLD`].
const NEAR_COMPLETION_MAX_EXTEND: Duration = Duration::from_millis(2000);
/// Minimum elapsed transfer time before trusting throughput estimates.
const NEAR_COMPLETION_MIN_ELAPSED: Duration = Duration::from_millis(500);
/// Maximum time since the last progress increment for a transfer to count as actively moving.
const NEAR_COMPLETION_STALE_PROGRESS: Duration = Duration::from_millis(1000);
/// Recheck interval while holding open near completion.
const NEAR_COMPLETION_RECHECK: Duration = Duration::from_millis(300);

/// Extra dwell granted when an older peer's unbatched arrivals coalesce into the active notch.
const COALESCE_TRAILING_DWELL: Duration = Duration::from_millis(1400);
/// Hard cap on how long an unbatched arrival burst can hold a single notch open.
const COALESCE_MAX_HOLD: Duration = Duration::from_millis(4500);
/// Bound on remembered dismissed batch IDs so long sessions never grow memory.
const MAX_DISMISSED_BATCHES: usize = 64;

/// Compute smoothed progress in permille (`0..=1000`), anchored on item count (`done / total`)
/// and smoothly interpolated within the current item using byte progress when available.
pub fn batch_progress_permille(done: u32, total: u32, bytes_done: u64, bytes_total: u64) -> u16 {
    if total == 0 {
        return 0;
    }
    if done >= total {
        return 1000;
    }
    let base = f64::from(done) / f64::from(total);
    let ceil = (f64::from(done + 1) / f64::from(total)).min(0.995);
    let frac = if bytes_total > 0 && bytes_done > 0 {
        let bytes_frac = (bytes_done as f64 / bytes_total as f64).clamp(0.0, 0.995);
        bytes_frac.clamp(base, ceil)
    } else {
        base
    };
    (frac * 1000.0).round().clamp(0.0, 1000.0) as u16
}

/// A capture saved into the collection an open "Saved to" notch already shows: the summed notice.
fn merge_captured(
    shown: &NotchPresentation,
    count: u32,
    screenshot: bool,
    device: &str,
) -> Option<StatusNotice> {
    match shown.notice {
        StatusNotice::Captured {
            count: old,
            screenshot: old_shot,
        } if shown.device == device => Some(StatusNotice::Captured {
            count: old.saturating_add(count),
            screenshot: old_shot && screenshot,
        }),
        _ => None,
    }
}

/// What the host should render inside the status notch window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotchPresentation {
    pub notice: StatusNotice,
    pub device: String,
    pub item: Option<ItemId>,
}

/// High-level events fed into [`StatusNotchScheduler`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotchEvent {
    /// A single-item or non-batch notice (single Received, single Sent, Queued, Failed).
    Single {
        notice: StatusNotice,
        device: String,
        item: Option<ItemId>,
    },
    /// Live progress update for a multi-item batch (`total > 1`).
    BatchProgress {
        batch_id: String,
        direction: TransferDirection,
        device: String,
        done: u32,
        total: u32,
        bytes_done: u64,
        bytes_total: u64,
    },
    /// Completion summary for a multi-item batch (`total > 1`).
    BatchComplete {
        batch_id: String,
        direction: TransferDirection,
        device: String,
        succeeded: u32,
        total: u32,
        failed: u32,
    },
}

/// Command emitted by [`StatusNotchScheduler`] for the platform host to execute.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotchAction {
    /// Open a fresh notch window (only emitted when phase transitions `Closed -> Open`).
    Open {
        presentation: NotchPresentation,
        hold: Duration,
    },
    /// Update content of the currently visible notch in place without restarting open/close motion.
    UpdateInPlace {
        presentation: NotchPresentation,
        reschedule_hold: Option<Duration>,
    },
    /// Morph the currently visible notch in place into a completion state (replays check/warning
    /// badge draw-in without restarting the open drop-down animation) and resets the hold timer.
    MorphInPlace {
        presentation: NotchPresentation,
        hold: Duration,
    },
    /// Start the 200 ms close animation.
    Close,
    /// Keep the notch open and invoke `on_hold_expired` again after `Duration`.
    HoldMore(Duration),
    /// No visual action needed.
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotchPhase {
    Closed,
    Open,
    Closing,
}

#[derive(Debug, Clone)]
struct ActiveBatchMeta {
    batch_id: String,
    direction: TransferDirection,
    started_at: Instant,
    last_progress_at: Instant,
    last_done: u32,
    last_bytes_done: u64,
    bytes_total: u64,
    total: u32,
}

#[derive(Debug, Clone)]
struct UnbatchedBurst {
    device: String,
    count: u32,
    started_at: Instant,
}

#[derive(Debug, Clone)]
struct ActiveNotch {
    presentation: NotchPresentation,
    open_anim_until: Instant,
    hold_deadline: Instant,
    /// Original `opened_at + NOTCH_HOLD` used to bound near-completion extension.
    base_hold_deadline: Instant,
    batch: Option<ActiveBatchMeta>,
    unbatched_received: Option<UnbatchedBurst>,
}

#[derive(Debug, Clone)]
enum QueuedNotice {
    Single {
        notice: StatusNotice,
        device: String,
        item: Option<ItemId>,
        /// Counts coalesced unbatched `Received` arrivals while waiting for close to finish.
        received_count: u32,
    },
    BatchProgress {
        batch_id: String,
        direction: TransferDirection,
        device: String,
        done: u32,
        total: u32,
        bytes_done: u64,
        bytes_total: u64,
        started_at: Instant,
    },
    BatchComplete {
        direction: TransferDirection,
        device: String,
        succeeded: u32,
        total: u32,
        failed: u32,
    },
}

impl QueuedNotice {
    fn from_event(event: NotchEvent, now: Instant) -> Self {
        match event {
            NotchEvent::Single {
                notice,
                device,
                item,
            } => Self::Single {
                received_count: if notice == StatusNotice::Received { 1 } else { 0 },
                notice,
                device,
                item,
            },
            NotchEvent::BatchProgress {
                batch_id,
                direction,
                device,
                done,
                total,
                bytes_done,
                bytes_total,
            } => Self::BatchProgress {
                batch_id,
                direction,
                device,
                done,
                total,
                bytes_done,
                bytes_total,
                started_at: now,
            },
            NotchEvent::BatchComplete {
                direction,
                device,
                succeeded,
                total,
                failed,
                ..
            } => Self::BatchComplete {
                direction,
                device,
                succeeded,
                total,
                failed,
            },
        }
    }

    /// Coalesce a newer event into this queued notice so only one fresh notch opens after close.
    fn coalesce(&mut self, event: NotchEvent, now: Instant) {
        match (&mut *self, event) {
            (
                Self::Single {
                    notice,
                    device,
                    item,
                    received_count,
                },
                NotchEvent::Single {
                    notice: StatusNotice::Received,
                    device: new_dev,
                    item: new_item,
                },
            ) if *received_count > 0 && *device == new_dev => {
                *received_count = received_count.saturating_add(1);
                *notice = StatusNotice::ReceivedItems(*received_count);
                *item = new_item;
            }
            (
                Self::Single {
                    notice: notice @ StatusNotice::Captured { .. },
                    device,
                    ..
                },
                NotchEvent::Single {
                    notice: StatusNotice::Captured { count, screenshot },
                    device: new_dev,
                    ..
                },
            ) if *device == new_dev => {
                if let StatusNotice::Captured { count: old, screenshot: old_shot } = *notice {
                    *notice = StatusNotice::Captured {
                        count: old.saturating_add(count),
                        screenshot: old_shot && screenshot,
                    };
                }
            }
            (
                Self::BatchProgress {
                    batch_id,
                    done,
                    total,
                    bytes_done,
                    bytes_total,
                    ..
                },
                NotchEvent::BatchProgress {
                    batch_id: new_id,
                    done: new_done,
                    total: new_total,
                    bytes_done: new_bytes,
                    bytes_total: new_total_bytes,
                    ..
                },
            ) if *batch_id == new_id => {
                *done = new_done;
                *total = new_total;
                *bytes_done = new_bytes;
                *bytes_total = new_total_bytes;
            }
            (
                Self::BatchProgress { batch_id, .. },
                NotchEvent::BatchComplete {
                    batch_id: new_id,
                    direction,
                    device,
                    succeeded,
                    total,
                    failed,
                },
            ) if *batch_id == new_id => {
                *self = Self::BatchComplete {
                    direction,
                    device,
                    succeeded,
                    total,
                    failed,
                };
            }
            (_, other) => {
                *self = Self::from_event(other, now);
            }
        }
    }

    fn into_active(self, now: Instant, open_anim_dur: Duration) -> ActiveNotch {
        let hold_deadline = now + NOTCH_HOLD;
        match self {
            Self::Single {
                notice,
                device,
                item,
                received_count,
            } => {
                let unbatched_received = (received_count > 0).then(|| UnbatchedBurst {
                    device: device.clone(),
                    count: received_count,
                    started_at: now,
                });
                ActiveNotch {
                    presentation: NotchPresentation {
                        notice,
                        device,
                        item,
                    },
                    open_anim_until: now + open_anim_dur,
                    hold_deadline,
                    base_hold_deadline: hold_deadline,
                    batch: None,
                    unbatched_received,
                }
            }
            Self::BatchProgress {
                batch_id,
                direction,
                device,
                done,
                total,
                bytes_done,
                bytes_total,
                started_at,
            } => {
                let progress_permille =
                    batch_progress_permille(done, total, bytes_done, bytes_total);
                ActiveNotch {
                    presentation: NotchPresentation {
                        notice: StatusNotice::BatchProgress {
                            direction,
                            done,
                            total,
                            progress_permille,
                        },
                        device,
                        item: None,
                    },
                    open_anim_until: now + open_anim_dur,
                    hold_deadline,
                    base_hold_deadline: hold_deadline,
                    batch: Some(ActiveBatchMeta {
                        batch_id,
                        direction,
                        started_at,
                        last_progress_at: now,
                        last_done: done,
                        last_bytes_done: bytes_done,
                        bytes_total,
                        total,
                    }),
                    unbatched_received: None,
                }
            }
            Self::BatchComplete {
                direction,
                device,
                succeeded,
                total,
                failed,
            } => ActiveNotch {
                presentation: NotchPresentation {
                    notice: StatusNotice::BatchComplete {
                        direction,
                        succeeded,
                        total,
                        failed,
                    },
                    device,
                    item: None,
                },
                open_anim_until: now + open_anim_dur,
                hold_deadline,
                base_hold_deadline: hold_deadline,
                batch: None,
                unbatched_received: None,
            },
        }
    }
}

/// A pairing code waiting to be shown or on show, until its session ends.
struct PinnedPair {
    presentation: NotchPresentation,
    until: Instant,
}

fn open_duration(reduced_motion: bool) -> Duration {
    if reduced_motion {
        Duration::ZERO
    } else {
        Duration::from_secs_f32(STATUS_NOTCH_OPEN_SECS)
    }
}

/// Platform-agnostic coordinator for the status notch lifecycle.
#[derive(Default)]
pub struct StatusNotchScheduler {
    phase: Option<NotchPhase>,
    active: Option<ActiveNotch>,
    queued: Option<QueuedNotice>,
    pair: Option<PinnedPair>,
    /// Batches whose progress notch already expired and closed; further progress ticks for these
    /// IDs are suppressed until completion arrives.
    dismissed_batches: HashSet<String>,
    dismissed_order: VecDeque<String>,
}

impl StatusNotchScheduler {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn phase(&self) -> NotchPhase {
        self.phase.unwrap_or(NotchPhase::Closed)
    }

    pub fn active_presentation(&self) -> Option<&NotchPresentation> {
        self.active.as_ref().map(|a| &a.presentation)
    }

    pub fn has_queued(&self) -> bool {
        self.queued.is_some()
    }

    /// Whether a pairing session still needs its code on screen.
    pub fn pair_pending(&self, now: Instant) -> bool {
        self.pair.as_ref().is_some_and(|pair| now < pair.until)
    }

    fn showing_pair(&self) -> bool {
        self.phase() == NotchPhase::Open
            && self
                .active
                .as_ref()
                .is_some_and(|a| matches!(a.presentation.notice, StatusNotice::PairCode(_)))
    }

    /// Show the code of an incoming pairing (`name`, code, time left), or end it with `None`.
    /// An open notice makes way for it; the code itself stays until the session ends.
    pub fn set_pair(
        &mut self,
        pair: Option<(String, PairCode, Duration)>,
        now: Instant,
        reduced_motion: bool,
    ) -> NotchAction {
        let showing = self.showing_pair();
        let Some((device, code, left)) = pair else {
            self.pair = None;
            return if showing { self.close_when_opened(now) } else { NotchAction::None };
        };
        self.hold_pair(Some((device.clone(), code, left)), now);
        let presentation = NotchPresentation {
            notice: StatusNotice::PairCode(code),
            device,
            item: None,
        };
        match (self.phase(), self.active.as_mut()) {
            (NotchPhase::Open, Some(active)) if showing => {
                active.presentation = presentation.clone();
                NotchAction::UpdateInPlace { presentation, reschedule_hold: Some(left) }
            }
            (NotchPhase::Open, _) => self.close_when_opened(now),
            (NotchPhase::Closing, _) => NotchAction::None,
            (NotchPhase::Closed, _) => self.resume_pair(now, reduced_motion),
        }
    }

    /// Keep a code for [`Self::resume_pair`] without showing it (the shelf is open).
    pub fn hold_pair(&mut self, pair: Option<(String, PairCode, Duration)>, now: Instant) {
        self.pair = pair.map(|(device, code, left)| PinnedPair {
            presentation: NotchPresentation {
                notice: StatusNotice::PairCode(code),
                device,
                item: None,
            },
            until: now + left,
        });
    }

    /// Bring a pending code back after the host had to dismiss the notch (the shelf was open).
    pub fn resume_pair(&mut self, now: Instant, reduced_motion: bool) -> NotchAction {
        if self.phase() != NotchPhase::Closed || !self.pair_pending(now) {
            return NotchAction::None;
        }
        let Some(pair) = &self.pair else { return NotchAction::None };
        let presentation = pair.presentation.clone();
        self.active = Some(ActiveNotch {
            presentation: presentation.clone(),
            open_anim_until: now + open_duration(reduced_motion),
            hold_deadline: pair.until,
            base_hold_deadline: pair.until,
            batch: None,
            unbatched_received: None,
        });
        self.phase = Some(NotchPhase::Open);
        NotchAction::Open { presentation, hold: pair.until.saturating_duration_since(now) }
    }

    /// Close the open notch, but let a running open animation finish first.
    fn close_when_opened(&mut self, now: Instant) -> NotchAction {
        match self.active.as_ref().map(|active| active.open_anim_until) {
            Some(until) if now < until => NotchAction::HoldMore(until - now),
            _ => self.begin_close(),
        }
    }

    /// Push a new transfer or status event at `now`.
    pub fn push(&mut self, event: NotchEvent, now: Instant, reduced_motion: bool) -> NotchAction {
        let open_anim_dur = open_duration(reduced_motion);

        // Suppress progress ticks for batches whose progress notch already timed out and closed.
        if let NotchEvent::BatchProgress { ref batch_id, .. } = event {
            if self.dismissed_batches.contains(batch_id) {
                return NotchAction::None;
            }
        }
        if let NotchEvent::BatchComplete { ref batch_id, .. } = event {
            self.dismissed_batches.remove(batch_id);
        }

        match self.phase() {
            NotchPhase::Closed => {
                let queued = QueuedNotice::from_event(event, now);
                let active = queued.into_active(now, open_anim_dur);
                let presentation = active.presentation.clone();
                self.active = Some(active);
                self.phase = Some(NotchPhase::Open);
                NotchAction::Open {
                    presentation,
                    hold: NOTCH_HOLD,
                }
            }
            NotchPhase::Closing => {
                // Never interrupt a closing animation: queue and coalesce until close ends.
                self.enqueue(event, now);
                NotchAction::None
            }
            NotchPhase::Open => self.handle_while_open(event, now),
        }
    }

    fn handle_while_open(&mut self, event: NotchEvent, now: Instant) -> NotchAction {
        // A pairing code is never cut short: the notice waits until the session ends.
        if self.showing_pair() && self.pair_pending(now) {
            self.enqueue(event, now);
            return NotchAction::None;
        }
        let Some(active) = self.active.as_mut() else {
            self.phase = Some(NotchPhase::Closed);
            return NotchAction::None;
        };

        if matches!(active.presentation.notice, StatusNotice::FileDownload(_)) {
            if let NotchEvent::Single {
                notice: notice @ (StatusNotice::FileDownload(_) | StatusNotice::FileReady),
                device,
                item,
            } = &event
            {
                active.presentation = NotchPresentation {
                    notice: *notice,
                    device: device.clone(),
                    item: item.clone(),
                };
                active.hold_deadline = now + NOTCH_HOLD;
                return NotchAction::UpdateInPlace {
                    presentation: active.presentation.clone(),
                    reschedule_hold: Some(NOTCH_HOLD),
                };
            }
        }

        // 1. Live progress update for the currently displayed batch: update ring/text in place
        //    without restarting motion or pushing out the normal hold deadline.
        if let NotchEvent::BatchProgress {
            ref batch_id,
            direction,
            ref device,
            done,
            total,
            bytes_done,
            bytes_total,
        } = event
        {
            if let Some(meta) = active.batch.as_mut() {
                if meta.batch_id == *batch_id && meta.direction == direction {
                    if done > meta.last_done || bytes_done > meta.last_bytes_done {
                        meta.last_progress_at = now;
                    }
                    meta.last_done = done;
                    meta.last_bytes_done = bytes_done;
                    meta.bytes_total = bytes_total;
                    meta.total = total;
                    let progress_permille =
                        batch_progress_permille(done, total, bytes_done, bytes_total);
                    active.presentation = NotchPresentation {
                        notice: StatusNotice::BatchProgress {
                            direction,
                            done,
                            total,
                            progress_permille,
                        },
                        device: device.clone(),
                        item: None,
                    };
                    return NotchAction::UpdateInPlace {
                        presentation: active.presentation.clone(),
                        reschedule_hold: None,
                    };
                }
            }
        }

        // 2. Completion for the currently displayed batch: morph smoothly in place!
        if let NotchEvent::BatchComplete {
            ref batch_id,
            direction,
            ref device,
            succeeded,
            total,
            failed,
        } = event
        {
            if active
                .batch
                .as_ref()
                .is_some_and(|meta| meta.batch_id == *batch_id && meta.direction == direction)
            {
                active.batch = None;
                active.hold_deadline = now + NOTCH_HOLD;
                active.base_hold_deadline = active.hold_deadline;
                active.presentation = NotchPresentation {
                    notice: StatusNotice::BatchComplete {
                        direction,
                        succeeded,
                        total,
                        failed,
                    },
                    device: device.clone(),
                    item: None,
                };
                return NotchAction::MorphInPlace {
                    presentation: active.presentation.clone(),
                    hold: NOTCH_HOLD,
                };
            }
        }

        // 3. Old-peer coalescing: unbatched Received arrivals from the same device coalesce in
        //    place into one notch instead of restarting or stacking animations.
        if let NotchEvent::Single {
            notice: StatusNotice::Received,
            ref device,
            ref item,
        } = event
        {
            if let Some(burst) = active.unbatched_received.as_mut() {
                if burst.device == *device {
                    burst.count = burst.count.saturating_add(1);
                    active.presentation = NotchPresentation {
                        notice: StatusNotice::ReceivedItems(burst.count),
                        device: device.clone(),
                        item: item.clone(),
                    };
                    let desired = (now + COALESCE_TRAILING_DWELL)
                        .min(burst.started_at + COALESCE_MAX_HOLD);
                    let reschedule_hold = if desired > active.hold_deadline {
                        active.hold_deadline = desired;
                        Some(desired.saturating_duration_since(now))
                    } else {
                        None
                    };
                    return NotchAction::UpdateInPlace {
                        presentation: active.presentation.clone(),
                        reschedule_hold,
                    };
                }
            }
        }

        // 4. Rapid capture-shortcut saves into the same collection add up in place.
        if let NotchEvent::Single {
            notice: StatusNotice::Captured { count, screenshot },
            ref device,
            ..
        } = event
        {
            if let Some(merged) = merge_captured(&active.presentation, count, screenshot, device) {
                active.presentation.notice = merged;
                active.hold_deadline = now + NOTCH_HOLD;
                active.base_hold_deadline = active.hold_deadline;
                return NotchAction::UpdateInPlace {
                    presentation: active.presentation.clone(),
                    reschedule_hold: Some(NOTCH_HOLD),
                };
            }
        }

        // 5. Paste Stack updates morph/update cleanly in place while a stack notice is open.
        if let NotchEvent::Single {
            notice:
                next @ (StatusNotice::PasteStackArmed(_)
                | StatusNotice::PasteStackRemaining(_)
                | StatusNotice::PasteStackDone
                | StatusNotice::PasteStackDisarmed),
            ..
        } = event
        {
            if matches!(
                active.presentation.notice,
                StatusNotice::PasteStackArmed(_)
                    | StatusNotice::PasteStackRemaining(_)
                    | StatusNotice::PasteStackDone
                    | StatusNotice::PasteStackDisarmed
            ) {
                active.presentation.notice = next;
                active.presentation.device.clear();
                active.hold_deadline = now + NOTCH_HOLD;
                active.base_hold_deadline = active.hold_deadline;
                return if matches!(next, StatusNotice::PasteStackDone | StatusNotice::PasteStackDisarmed) {
                    NotchAction::MorphInPlace {
                        presentation: active.presentation.clone(),
                        hold: NOTCH_HOLD,
                    }
                } else {
                    NotchAction::UpdateInPlace {
                        presentation: active.presentation.clone(),
                        reschedule_hold: Some(NOTCH_HOLD),
                    }
                };
            }
        }

        // 4. Unrelated notice arrived while another notch is open:
        //    Queue it. If the current notch is still playing its 250 ms open animation, wait
        //    until open finishes before starting the 200 ms close; otherwise close now so the
        //    queued notice opens cleanly right after close finishes.
        self.enqueue(event, now);
        self.close_when_opened(now)
    }

    /// Called when the current hold timer fires.
    pub fn on_hold_expired(&mut self, now: Instant, hovered: bool) -> NotchAction {
        if self.phase() != NotchPhase::Open {
            return NotchAction::None;
        }
        let Some(active) = self.active.as_ref() else {
            self.phase = Some(NotchPhase::Closed);
            return NotchAction::None;
        };

        // Never cut off the 250 ms open animation early.
        if now < active.open_anim_until {
            return NotchAction::HoldMore(active.open_anim_until.saturating_duration_since(now));
        }

        if self.showing_pair() {
            return match &self.pair {
                Some(pair) if now < pair.until => NotchAction::HoldMore(pair.until - now),
                _ => {
                    self.pair = None;
                    self.begin_close()
                }
            };
        }

        // If another notice is already queued behind this one, close cleanly now (unless hovered).
        if (self.queued.is_some() || self.pair_pending(now)) && !hovered {
            return self.begin_close();
        }

        if hovered {
            return NotchAction::HoldMore(NOTCH_HOVER_RECHECK);
        }

        if now < active.hold_deadline {
            return NotchAction::HoldMore(active.hold_deadline.saturating_duration_since(now));
        }

        // Optional near-completion hold: if a batch transfer is actively moving and throughput
        // reliably estimates it will finish within ~1.8 s (within the bounded 2 s extension cap),
        // keep the notch open so it morphs cleanly instead of closing and reopening a moment later.
        if let Some(delay) = self.near_completion_delay(active, now) {
            return NotchAction::HoldMore(delay);
        }

        self.begin_close()
    }

    /// Called by the host once the 200 ms close animation has settled at `progress == 0.0`.
    pub fn on_close_finished(&mut self, now: Instant, reduced_motion: bool) -> NotchAction {
        if self.phase() != NotchPhase::Closing {
            return NotchAction::None;
        }
        self.active = None;
        self.phase = Some(NotchPhase::Closed);

        if self.pair_pending(now) {
            return self.resume_pair(now, reduced_motion);
        }
        let Some(next) = self.queued.take() else {
            return NotchAction::None;
        };
        let active = next.into_active(now, open_duration(reduced_motion));
        let presentation = active.presentation.clone();
        self.active = Some(active);
        self.phase = Some(NotchPhase::Open);
        NotchAction::Open {
            presentation,
            hold: NOTCH_HOLD,
        }
    }

    /// Immediately dismiss everything (e.g. user clicked the notch or opened the full shelf).
    /// A pending pairing code is kept for [`Self::resume_pair`].
    pub fn dismiss_all(&mut self) {
        if let Some(active) = self.active.take() {
            if let Some(meta) = active.batch {
                self.record_dismissed(meta.batch_id);
            }
        }
        self.queued = None;
        self.phase = Some(NotchPhase::Closed);
    }

    fn begin_close(&mut self) -> NotchAction {
        if let Some(active) = &self.active {
            if let Some(meta) = &active.batch {
                self.record_dismissed(meta.batch_id.clone());
            }
        }
        self.phase = Some(NotchPhase::Closing);
        NotchAction::Close
    }

    fn enqueue(&mut self, event: NotchEvent, now: Instant) {
        match &mut self.queued {
            Some(existing) => existing.coalesce(event, now),
            None => self.queued = Some(QueuedNotice::from_event(event, now)),
        }
    }

    fn record_dismissed(&mut self, batch_id: String) {
        if self.dismissed_batches.insert(batch_id.clone()) {
            self.dismissed_order.push_back(batch_id);
            while self.dismissed_order.len() > MAX_DISMISSED_BATCHES {
                if let Some(oldest) = self.dismissed_order.pop_front() {
                    self.dismissed_batches.remove(&oldest);
                }
            }
        }
    }

    fn near_completion_delay(&self, active: &ActiveNotch, now: Instant) -> Option<Duration> {
        let meta = active.batch.as_ref()?;
        let max_deadline = active.base_hold_deadline + NEAR_COMPLETION_MAX_EXTEND;
        if now >= max_deadline {
            return None;
        }
        if now.saturating_duration_since(meta.last_progress_at) > NEAR_COMPLETION_STALE_PROGRESS {
            return None;
        }
        let elapsed = now.saturating_duration_since(meta.started_at);
        if elapsed < NEAR_COMPLETION_MIN_ELAPSED {
            return None;
        }
        let elapsed_secs = elapsed.as_secs_f64();
        let eta_secs = if meta.bytes_total > 0 && meta.last_bytes_done > 0 {
            let remaining = meta.bytes_total.saturating_sub(meta.last_bytes_done);
            if remaining == 0 {
                0.0
            } else {
                let rate = meta.last_bytes_done as f64 / elapsed_secs;
                if rate <= 0.0 {
                    return None;
                }
                remaining as f64 / rate
            }
        } else if meta.total > 0 && meta.last_done >= 2 {
            let remaining = meta.total.saturating_sub(meta.last_done);
            let rate = f64::from(meta.last_done) / elapsed_secs;
            if rate <= 0.0 {
                return None;
            }
            f64::from(remaining) / rate
        } else {
            return None;
        };

        if eta_secs <= NEAR_COMPLETION_ETA_SECS {
            let left = max_deadline.saturating_duration_since(now);
            Some(NEAR_COMPLETION_RECHECK.min(left))
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pair(secs: u64) -> Option<(String, PairCode, Duration)> {
        Some(("Studio Mac".into(), PairCode::parse("048213").unwrap(), Duration::from_secs(secs)))
    }

    fn received() -> NotchEvent {
        NotchEvent::Single { notice: StatusNotice::Received, device: "Pixel 8".into(), item: None }
    }

    fn opens_pair(action: &NotchAction) -> bool {
        matches!(action, NotchAction::Open { presentation, .. }
            if matches!(presentation.notice, StatusNotice::PairCode(_)))
    }

    #[test]
    fn pairing_code_stays_until_the_session_ends_and_other_notices_wait() {
        let mut sched = StatusNotchScheduler::new();
        let t0 = Instant::now();
        let at = |secs: u64| t0 + Duration::from_secs(secs);
        assert!(opens_pair(&sched.set_pair(pair(120), t0, false)));
        assert_eq!(
            sched.on_hold_expired(at(10), false),
            NotchAction::HoldMore(Duration::from_secs(110))
        );
        assert_eq!(sched.push(received(), at(20), false), NotchAction::None);
        // Cancelled or paired: the code retracts and the waiting notice follows.
        assert_eq!(sched.set_pair(None, at(30), false), NotchAction::Close);
        assert!(matches!(
            sched.on_close_finished(at(31), false),
            NotchAction::Open { presentation, .. } if presentation.notice == StatusNotice::Received
        ));
    }

    #[test]
    fn pairing_code_expires_without_a_caller() {
        let mut sched = StatusNotchScheduler::new();
        let t0 = Instant::now();
        sched.set_pair(pair(5), t0, false);
        assert_eq!(sched.on_hold_expired(t0 + Duration::from_secs(5), false), NotchAction::Close);
        let end = t0 + Duration::from_secs(6);
        assert_eq!(sched.on_close_finished(end, false), NotchAction::None);
        assert_eq!(sched.resume_pair(end, false), NotchAction::None);
    }

    #[test]
    fn open_notice_makes_way_for_a_pairing_code_after_its_open_animation() {
        let mut sched = StatusNotchScheduler::new();
        let t0 = Instant::now();
        sched.push(received(), t0, false);
        let early = t0 + Duration::from_millis(100);
        assert!(matches!(sched.set_pair(pair(120), early, false), NotchAction::HoldMore(_)));
        let opened = t0 + Duration::from_millis(300);
        assert_eq!(sched.on_hold_expired(opened, false), NotchAction::Close);
        assert!(opens_pair(&sched.on_close_finished(opened + Duration::from_millis(200), false)));
    }

    #[test]
    fn pairing_code_returns_after_the_shelf_closes() {
        let mut sched = StatusNotchScheduler::new();
        let t0 = Instant::now();
        sched.set_pair(pair(120), t0, false);
        sched.dismiss_all();
        assert_eq!(sched.phase(), NotchPhase::Closed);
        let later = t0 + Duration::from_secs(20);
        assert!(matches!(
            sched.resume_pair(later, false),
            NotchAction::Open { hold, .. } if hold == Duration::from_secs(100)
        ));
        // A new session replaces the code in place.
        assert!(matches!(
            sched.set_pair(pair(60), later, false),
            NotchAction::UpdateInPlace { reschedule_hold: Some(hold), .. }
                if hold == Duration::from_secs(60)
        ));
    }

    #[test]
    fn burst_of_12_batch_items_opens_one_notch_and_morphs_in_place() {
        let mut sched = StatusNotchScheduler::new();
        let t0 = Instant::now();

        let action = sched.push(
            NotchEvent::BatchProgress {
                batch_id: "b1".into(),
                direction: TransferDirection::Receiving,
                device: "Pixel 8".into(),
                done: 0,
                total: 12,
                bytes_done: 0,
                bytes_total: 12_000_000,
            },
            t0,
            false,
        );
        assert!(matches!(
            action,
            NotchAction::Open {
                presentation: NotchPresentation {
                    notice: StatusNotice::BatchProgress {
                        direction: TransferDirection::Receiving,
                        done: 0,
                        total: 12,
                        progress_permille: 0,
                    },
                    ..
                },
                hold,
            } if hold == NOTCH_HOLD
        ));

        // 11 intermediate progress ticks update in place without reopening.
        for i in 1..=11u32 {
            let act = sched.push(
                NotchEvent::BatchProgress {
                    batch_id: "b1".into(),
                    direction: TransferDirection::Receiving,
                    device: "Pixel 8".into(),
                    done: i,
                    total: 12,
                    bytes_done: u64::from(i) * 1_000_000,
                    bytes_total: 12_000_000,
                },
                t0 + Duration::from_millis(u64::from(i) * 150),
                false,
            );
            assert!(matches!(act, NotchAction::UpdateInPlace { reschedule_hold: None, .. }));
        }

        // Batch finishes inside the 2600 ms window -> morphs smoothly in place.
        let complete = sched.push(
            NotchEvent::BatchComplete {
                batch_id: "b1".into(),
                direction: TransferDirection::Receiving,
                device: "Pixel 8".into(),
                succeeded: 12,
                total: 12,
                failed: 0,
            },
            t0 + Duration::from_millis(1800),
            false,
        );
        assert!(matches!(
            complete,
            NotchAction::MorphInPlace {
                presentation: NotchPresentation {
                    notice: StatusNotice::BatchComplete {
                        direction: TransferDirection::Receiving,
                        succeeded: 12,
                        total: 12,
                        failed: 0,
                    },
                    ..
                },
                hold,
            } if hold == NOTCH_HOLD
        ));

        // Hold expires after completion -> closes normally.
        assert_eq!(
            sched.on_hold_expired(t0 + Duration::from_millis(1800) + NOTCH_HOLD, false),
            NotchAction::Close
        );
        assert_eq!(sched.phase(), NotchPhase::Closing);
        assert_eq!(
            sched.on_close_finished(t0 + Duration::from_millis(4700), false),
            NotchAction::None
        );
        assert_eq!(sched.phase(), NotchPhase::Closed);
    }

    #[test]
    fn slow_batch_closes_after_hold_then_reopens_fresh_on_completion() {
        let mut sched = StatusNotchScheduler::new();
        let t0 = Instant::now();

        assert!(matches!(
            sched.push(
                NotchEvent::BatchProgress {
                    batch_id: "slow".into(),
                    direction: TransferDirection::Sending,
                    device: "Pixel 8".into(),
                    done: 0,
                    total: 12,
                    bytes_done: 0,
                    bytes_total: 120_000_000,
                },
                t0,
                false,
            ),
            NotchAction::Open { .. }
        ));

        // After 2.6 s only 10 MB of 120 MB done (ETA ~28 s): must close cleanly.
        let _ = sched.push(
            NotchEvent::BatchProgress {
                batch_id: "slow".into(),
                direction: TransferDirection::Sending,
                device: "Pixel 8".into(),
                done: 1,
                total: 12,
                bytes_done: 10_000_000,
                bytes_total: 120_000_000,
            },
            t0 + Duration::from_millis(2500),
            false,
        );
        assert_eq!(sched.on_hold_expired(t0 + NOTCH_HOLD, false), NotchAction::Close);
        assert_eq!(sched.phase(), NotchPhase::Closing);

        // Progress updates while closing or after close never reopen the notch.
        assert_eq!(
            sched.push(
                NotchEvent::BatchProgress {
                    batch_id: "slow".into(),
                    direction: TransferDirection::Sending,
                    device: "Pixel 8".into(),
                    done: 2,
                    total: 12,
                    bytes_done: 20_000_000,
                    bytes_total: 120_000_000,
                },
                t0 + Duration::from_millis(2700),
                false,
            ),
            NotchAction::None
        );
        assert_eq!(
            sched.on_close_finished(t0 + Duration::from_millis(2850), false),
            NotchAction::None
        );
        assert_eq!(sched.phase(), NotchPhase::Closed);

        assert_eq!(
            sched.push(
                NotchEvent::BatchProgress {
                    batch_id: "slow".into(),
                    direction: TransferDirection::Sending,
                    device: "Pixel 8".into(),
                    done: 6,
                    total: 12,
                    bytes_done: 60_000_000,
                    bytes_total: 120_000_000,
                },
                t0 + Duration::from_secs(15),
                false,
            ),
            NotchAction::None
        );

        // Completion drops down a fresh notch with partial failure summary.
        let reopen = sched.push(
            NotchEvent::BatchComplete {
                batch_id: "slow".into(),
                direction: TransferDirection::Sending,
                device: "Pixel 8".into(),
                succeeded: 10,
                total: 12,
                failed: 2,
            },
            t0 + Duration::from_secs(30),
            false,
        );
        assert!(matches!(
            reopen,
            NotchAction::Open {
                presentation: NotchPresentation {
                    notice: StatusNotice::BatchComplete {
                        direction: TransferDirection::Sending,
                        succeeded: 10,
                        total: 12,
                        failed: 2,
                    },
                    ..
                },
                ..
            }
        ));
    }

    #[test]
    fn completion_while_closing_waits_for_close_animation_to_finish() {
        let mut sched = StatusNotchScheduler::new();
        let t0 = Instant::now();

        let _ = sched.push(
            NotchEvent::BatchProgress {
                batch_id: "b2".into(),
                direction: TransferDirection::Receiving,
                device: "Pixel 8".into(),
                done: 1,
                total: 12,
                bytes_done: 1_000_000,
                bytes_total: 120_000_000,
            },
            t0,
            false,
        );
        assert_eq!(sched.on_hold_expired(t0 + NOTCH_HOLD, false), NotchAction::Close);
        assert_eq!(sched.phase(), NotchPhase::Closing);

        // Completion arrives 80 ms into the 200 ms close animation: MUST NOT reopen yet!
        let mid_close = sched.push(
            NotchEvent::BatchComplete {
                batch_id: "b2".into(),
                direction: TransferDirection::Receiving,
                device: "Pixel 8".into(),
                succeeded: 12,
                total: 12,
                failed: 0,
            },
            t0 + NOTCH_HOLD + Duration::from_millis(80),
            false,
        );
        assert_eq!(mid_close, NotchAction::None);
        assert_eq!(sched.phase(), NotchPhase::Closing);
        assert!(sched.has_queued());

        // Once close finishes at 200 ms, the queued completion opens fresh.
        let after_close = sched.on_close_finished(t0 + NOTCH_HOLD + Duration::from_millis(200), false);
        assert!(matches!(
            after_close,
            NotchAction::Open {
                presentation: NotchPresentation {
                    notice: StatusNotice::BatchComplete {
                        succeeded: 12,
                        total: 12,
                        failed: 0,
                        ..
                    },
                    ..
                },
                ..
            }
        ));
        assert_eq!(sched.phase(), NotchPhase::Open);
    }

    #[test]
    fn near_completion_holds_briefly_then_morphs_and_stalled_transfer_closes() {
        let mut sched = StatusNotchScheduler::new();
        let t0 = Instant::now();

        let _ = sched.push(
            NotchEvent::BatchProgress {
                batch_id: "near".into(),
                direction: TransferDirection::Receiving,
                device: "Pixel 8".into(),
                done: 0,
                total: 10,
                bytes_done: 0,
                bytes_total: 10_000_000,
            },
            t0,
            false,
        );
        // 8.5 MB of 10 MB done at 2.5 s -> ETA ~0.44 s <= 1.8 s.
        let _ = sched.push(
            NotchEvent::BatchProgress {
                batch_id: "near".into(),
                direction: TransferDirection::Receiving,
                device: "Pixel 8".into(),
                done: 8,
                total: 10,
                bytes_done: 8_500_000,
                bytes_total: 10_000_000,
            },
            t0 + Duration::from_millis(2500),
            false,
        );
        assert_eq!(
            sched.on_hold_expired(t0 + NOTCH_HOLD, false),
            NotchAction::HoldMore(NEAR_COMPLETION_RECHECK)
        );
        assert_eq!(sched.phase(), NotchPhase::Open);

        // If it stalls for > 1 s, it closes cleanly instead of hanging open.
        assert_eq!(
            sched.on_hold_expired(t0 + Duration::from_millis(3600), false),
            NotchAction::Close
        );
    }

    #[test]
    fn old_peer_unbatched_burst_of_12_coalesces_into_one_notch() {
        let mut sched = StatusNotchScheduler::new();
        let t0 = Instant::now();

        let first = sched.push(
            NotchEvent::Single {
                notice: StatusNotice::Received,
                device: "Pixel 8".into(),
                item: Some(ItemId("i1".into())),
            },
            t0,
            false,
        );
        assert!(matches!(
            first,
            NotchAction::Open {
                presentation: NotchPresentation {
                    notice: StatusNotice::Received,
                    ..
                },
                ..
            }
        ));

        for idx in 2..=12u32 {
            let act = sched.push(
                NotchEvent::Single {
                    notice: StatusNotice::Received,
                    device: "Pixel 8".into(),
                    item: Some(ItemId(format!("i{idx}"))),
                },
                t0 + Duration::from_millis(u64::from(idx) * 120),
                false,
            );
            assert!(matches!(
                act,
                NotchAction::UpdateInPlace {
                    presentation: NotchPresentation {
                        notice: StatusNotice::ReceivedItems(n),
                        ..
                    },
                    ..
                } if n == idx
            ));
        }
        assert_eq!(sched.phase(), NotchPhase::Open);
    }

    #[test]
    fn progress_permille_is_monotonic_and_byte_smoothed() {
        assert_eq!(batch_progress_permille(0, 12, 0, 12_000), 0);
        assert_eq!(batch_progress_permille(0, 12, 500, 12_000), 42);
        assert_eq!(batch_progress_permille(4, 12, 4_500, 12_000), 375);
        // Even with skewed file sizes, progress stays anchored to done/total.
        let p = batch_progress_permille(1, 2, 100, 100_000_000);
        assert_eq!(p, 500);
        assert_eq!(batch_progress_permille(12, 12, 12_000, 12_000), 1000);
    }

    #[test]
    fn rapid_captures_to_one_collection_add_up_in_one_notch() {
        let mut s = StatusNotchScheduler::new();
        let t0 = Instant::now();
        let captured = |device: &str, screenshot| NotchEvent::Single {
            notice: StatusNotice::Captured { count: 1, screenshot },
            device: device.into(),
            item: None,
        };
        assert!(matches!(s.push(captured("Inspiration", false), t0, false), NotchAction::Open { .. }));
        let action = s.push(captured("Inspiration", false), t0 + Duration::from_millis(400), false);
        let NotchAction::UpdateInPlace { presentation, reschedule_hold } = action else {
            panic!("expected an in-place update, got {action:?}");
        };
        assert_eq!(presentation.notice, StatusNotice::Captured { count: 2, screenshot: false });
        assert_eq!(reschedule_hold, Some(NOTCH_HOLD));
        assert_eq!(
            crate::status_notch_text(presentation.notice, &presentation.device),
            ("Saved 2 items to".to_owned(), "Inspiration".to_owned())
        );
        // A different collection waits for its own notch.
        let other = s.push(captured("All", true), t0 + Duration::from_millis(900), false);
        assert_eq!(other, NotchAction::Close);
        assert_eq!(
            crate::status_notch_text(StatusNotice::Captured { count: 1, screenshot: true }, "All"),
            ("Saved screenshot to".to_owned(), "All".to_owned())
        );
    }
}
