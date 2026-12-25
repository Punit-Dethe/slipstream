use std::{
    collections::{HashMap, HashSet},
    rc::Weak,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};

use cloudwind_shelf_core::{DownloadState, FileDownload};

use super::*;

pub(super) enum Action {
    Copy,
    Drag(ItemId),
    Stack,
}

static DOWNLOAD_GENERATION: AtomicU64 = AtomicU64::new(0);
static COPY_WHEN_REOPENED: std::sync::Mutex<Vec<ItemId>> = std::sync::Mutex::new(Vec::new());

struct Intent {
    generation: u64,
    action: Action,
    ids: Vec<ItemId>,
    token: Option<u64>,
    clipboard_sequence: u64,
    kind: Option<Kind>,
}

#[derive(Default)]
pub(super) struct Downloads {
    pub owner: Weak<RefCell<ControllerState>>,
    pub pressed: Option<ItemId>,
    pub thumbnails: HashSet<ItemId>,
    pub retry: Vec<ItemId>,
    pub retry_stack: bool,
    pub copy_ready: Vec<ItemId>,
    pub notify_closed: Option<Arc<dyn Fn(NotchEvent) + Send + Sync>>,
    states: HashMap<ItemId, DownloadState>,
    batches: Vec<(Vec<ItemId>, FileDownload)>,
    intent: Option<Intent>,
    timer: Timer,
    clear: Timer,
    writer: Option<Arc<AtomicBool>>,
}

impl ControllerState {
    pub(super) fn request_files(&mut self, window: &ShelfWindow, ids: &[ItemId]) {
        let fresh: Vec<_> = ids
            .iter()
            .filter(|id| {
                !self
                    .downloads
                    .states
                    .get(*id)
                    .is_some_and(|state| state.active())
                    && self
                        .item_by_id(id)
                        .is_some_and(|item| item.payload.is_pending())
            })
            .cloned()
            .collect();
        if !fresh.is_empty() {
            if let Some(ticket) = self.api.download_files(&fresh) {
                for id in &fresh {
                    self.downloads
                        .states
                        .insert(id.clone(), DownloadState::Waiting);
                }
                self.downloads.batches.push((fresh, ticket));
            } else {
                for id in fresh {
                    self.downloads.states.insert(id, DownloadState::Unavailable);
                }
            }
        }
        self.paint_downloads();
        self.paint_preview_download(window);
        self.arm_download_timer(window);
    }

    pub(super) fn defer_files(
        &mut self,
        window: &ShelfWindow,
        ids: &[ItemId],
        action: Action,
    ) -> bool {
        let store = self.api.store();
        if !ids.iter().any(|id| {
            self.item_by_id(id)
                .is_some_and(|item| item.payload.is_pending())
                && store.get(id).is_some_and(|item| item.payload.is_pending())
        }) {
            return false;
        }
        let mut kinds = ids
            .iter()
            .filter_map(|id| self.item_by_id(id).map(|item| item.kind));
        let kind = kinds
            .next()
            .filter(|first| kinds.all(|kind| kind == *first));
        if let Some(writer) = self.downloads.writer.take() {
            writer.store(false, Ordering::Release);
        }
        self.downloads.retry.clear();
        self.downloads.copy_ready.clear();
        COPY_WHEN_REOPENED.lock().unwrap().clear();
        window.set_download_can_copy(false);
        self.downloads.intent = Some(Intent {
            generation: DOWNLOAD_GENERATION.fetch_add(1, Ordering::AcqRel) + 1,
            token: if matches!(action, Action::Stack) {
                None
            } else {
                cloudwind_platform::clipboard_token()
            },
            clipboard_sequence: cloudwind_platform::selection::clipboard_sequence(),
            action,
            ids: ids.to_vec(),
            kind,
        });
        self.request_files(window, ids);
        true
    }

    // The X11, Wayland and AppKit hosts destroy the hidden window and its timers.
    pub(super) fn detach_download(&mut self) {
        let Some(notify) = self.downloads.notify_closed.clone() else {
            return;
        };
        self.downloads.timer.stop();
        let mut batches = std::mem::take(&mut self.downloads.batches);
        self.downloads.states = HashMap::new();
        let Some(intent) = self.downloads.intent.take() else {
            return;
        };
        let store = self.api.store();
        let stack = Arc::clone(&self.paste_stack);
        std::thread::spawn(move || {
            let announce = |notice, device: String| {
                notify(NotchEvent::Single {
                    notice,
                    device,
                    item: None,
                })
            };
            let still_current = || {
                DOWNLOAD_GENERATION.load(Ordering::Acquire) == intent.generation
                    && (matches!(intent.action, Action::Stack)
                        || intent.clipboard_sequence == 0
                        || cloudwind_platform::selection::clipboard_sequence()
                            == intent.clipboard_sequence)
            };
            while !batches.is_empty() && still_current() {
                let mut progress = 0;
                batches.retain(|(ids, ticket)| {
                    let states = ticket();
                    let active = states.iter().any(|state| state.active());
                    if active {
                        for (id, state) in ids.iter().zip(states) {
                            if intent.ids.contains(id) {
                                progress += match state {
                                    DownloadState::Waiting => 0,
                                    DownloadState::Transferring(n) => usize::from(n),
                                    _ => 1000,
                                };
                            }
                        }
                    }
                    active && ids.iter().any(|id| intent.ids.contains(id))
                });
                if !batches.is_empty() {
                    announce(
                        StatusNotice::FileDownload((progress / intent.ids.len()) as u16),
                        "Downloading…".into(),
                    );
                    std::thread::sleep(Duration::from_millis(160));
                }
            }
            if !still_current() {
                return;
            }
            let items: Vec<_> = intent
                .ids
                .iter()
                .filter_map(|id| store.get(id))
                .filter(|item| !item.payload.is_pending())
                .collect();
            let label = ready_label(items.len(), intent.ids.len(), intent.kind);
            if items.is_empty() {
                announce(
                    StatusNotice::FileReady,
                    "This file isn't here yet. Open Slipstream on the device that has it.".into(),
                );
            } else if matches!(intent.action, Action::Stack) {
                let mut stack = stack.lock().unwrap_or_else(|e| e.into_inner());
                for item in items {
                    if stack.position_of(&item.id).is_none() {
                        stack.enqueue(item.id);
                    }
                }
                announce(
                    StatusNotice::FileReady,
                    format!("{label} in the paste stack"),
                );
            } else if let Some(token) = intent.token {
                let written = write_downloaded_clip(token, &items, still_current);
                if written {
                    let pronoun = if items.len() == 1 { "it" } else { "them" };
                    announce(
                        StatusNotice::FileReady,
                        format!("{label} ready. Paste {pronoun}"),
                    );
                }
            } else {
                *COPY_WHEN_REOPENED.lock().unwrap() =
                    items.into_iter().map(|item| item.id).collect();
                announce(
                    StatusNotice::FileReady,
                    format!("{label} ready. Open the shelf to copy"),
                );
            }
        });
    }

    fn arm_download_timer(&self, window: &ShelfWindow) {
        if self.downloads.timer.running()
            || (self.downloads.batches.is_empty() && self.downloads.intent.is_none())
        {
            return;
        }
        let weak = window.as_weak();
        let owner = self.downloads.owner.clone();
        self.downloads
            .timer
            .start(TimerMode::Repeated, Duration::from_millis(80), move || {
                let (Some(w), Some(owner)) = (weak.upgrade(), owner.upgrade()) else {
                    return;
                };
                let drag = owner.borrow_mut().tick_downloads(&w);
                if let Some(id) = drag {
                    w.invoke_card_drag_started(id.0.into());
                }
            });
    }

    pub(super) fn paint_downloads(&mut self) {
        let intent = self.downloads.intent.as_ref();
        self.downloads.states.retain(|id, state| {
            state.active()
                || self.visible_ids.contains(id)
                || intent.is_some_and(|intent| intent.ids.contains(id))
        });
        for (i, id) in self.visible_ids.iter().enumerate() {
            let Some(mut card) = self.visible_model.row_data(i) else {
                continue;
            };
            if !card.pending_file {
                continue;
            }
            let (progress, hint) = match self.downloads.states.get(id) {
                Some(DownloadState::Waiting) => (0.0, "Waiting to download"),
                Some(DownloadState::Transferring(n)) => (*n as f32 / 1000.0, "Downloading"),
                Some(DownloadState::Error) => (-1.0, "Couldn't get this file. Select to try again."),
                Some(DownloadState::Unavailable) => {
                    (-1.0, "On another device. Select to try again.")
                }
                _ => (-1.0, "Select to get this file"),
            };
            if card.download_progress != progress || card.download_hint.as_str() != hint {
                card.download_progress = progress;
                card.download_hint = hint.into();
                self.visible_model.set_row_data(i, card);
            }
        }
    }

    fn tick_downloads(&mut self, window: &ShelfWindow) -> Option<ItemId> {
        let mut preview_changed = false;
        let target = self.preview.target_id();
        let states = &mut self.downloads.states;
        self.downloads.batches.retain(|(ids, ticket)| {
            let progress = ticket();
            let mut active = false;
            for (id, state) in ids.iter().zip(progress) {
                active |= state.active();
                preview_changed |= target.as_ref() == Some(id)
                    && state == DownloadState::Here
                    && states.get(id) != Some(&state);
                states.insert(id.clone(), state);
            }
            active
        });
        if preview_changed && self.open_events.is_none() && !self.preview.is_editing() {
            if let Some((item, rich)) = target
                .as_ref()
                .and_then(|id| self.full_item_for_preview(id))
            {
                self.preview.show_with_rich(&item, rich);
                if item.kind == Kind::Video {
                    self.preview.video_toggle();
                }
            }
        }
        self.paint_downloads();
        self.paint_preview_download(window);
        let drag = self.finish_download_action(window);
        if self.downloads.batches.is_empty() && self.downloads.intent.is_none() {
            self.downloads.timer.stop();
        }
        drag
    }

    fn paint_preview_download(&self, window: &ShelfWindow) {
        let state = self
            .preview
            .target_id()
            .and_then(|id| self.downloads.states.get(&id));
        let (status, progress) = match state {
            Some(DownloadState::Waiting) => ("Waiting to download", 0.0),
            Some(DownloadState::Transferring(n)) => ("Downloading", f32::from(*n) / 1000.0),
            Some(DownloadState::Error | DownloadState::Unavailable) => {
                ("On another device. Select to try again.", -1.0)
            }
            _ => ("On your other devices", -1.0),
        };
        window.set_preview_download_hint(status.into());
        window.set_preview_download_progress(progress);
    }

    fn finish_download_action(&mut self, window: &ShelfWindow) -> Option<ItemId> {
        let intent = self.downloads.intent.as_ref()?;
        if intent.clipboard_sequence != 0
            && !matches!(intent.action, Action::Stack)
            && cloudwind_platform::selection::clipboard_sequence() != intent.clipboard_sequence
        {
            self.downloads.intent = None;
            window.set_download_message("".into());
            return None;
        }
        let total = intent.ids.len();
        let progress = intent
            .ids
            .iter()
            .map(|id| match self.downloads.states.get(id) {
                Some(DownloadState::Waiting) => 0,
                Some(DownloadState::Transferring(n)) => usize::from(*n),
                _ => 1000,
            })
            .sum::<usize>();
        if intent
            .ids
            .iter()
            .any(|id| self.downloads.states.get(id).is_some_and(|s| s.active()))
        {
            // The cards and the preview show the progress. Only the notch does, with the shelf closed.
            if self.suspended {
                self.announce_download(window, "Downloading…", Some((progress / total) as u16));
            } else {
                window.set_download_message("".into());
            }
            window.set_download_can_retry(false);
            return None;
        }

        let store = self.api.store();
        let ready: Vec<_> = intent
            .ids
            .iter()
            .filter(|id| store.get(id).is_some_and(|item| !item.payload.is_pending()))
            .cloned()
            .collect();
        let dragging = match &intent.action {
            Action::Drag(id) if self.downloads.pressed.as_ref() == Some(id) => {
                if ready.len() != total {
                    return None;
                }
                Some(id.clone())
            }
            _ => None,
        };
        let intent = self.downloads.intent.take()?;
        window.set_download_progress(-1.0);
        window.set_download_message("".into());
        if dragging.is_some() {
            // Refresh the card data before constructing the native drag payload.
            self.reload_all(window);
            return dragging;
        }

        self.downloads.retry = intent
            .ids
            .iter()
            .filter(|id| {
                !ready.contains(id) && store.get(id).is_some_and(|item| item.payload.is_pending())
            })
            .cloned()
            .collect();
        self.downloads.retry_stack = matches!(intent.action, Action::Stack);
        window.set_download_can_retry(!self.downloads.retry.is_empty());
        if ready.is_empty() {
            self.announce_download(window, "This file isn't here yet. Open Slipstream on the device that has it.", None);
            return None;
        }
        if matches!(intent.action, Action::Stack) {
            self.enqueue_for_stack(&ready);
            self.sync_paste_stack_ui(window);
            self.announce_download(
                window,
                &format!(
                    "{} in the paste stack",
                    ready_label(ready.len(), total, intent.kind)
                ),
                None,
            );
            return None;
        }

        let Some(token) = intent.token else {
            self.downloads.copy_ready = ready;
            window.set_download_can_copy(true);
            self.announce_download(
                window,
                "Download ready. Select Copy to put it on the clipboard.",
                None,
            );
            return None;
        };
        let weak = window.as_weak();
        let current = Arc::new(AtomicBool::new(true));
        self.downloads.writer = Some(Arc::clone(&current));
        let written_label = ready_label(ready.len(), total, intent.kind);
        let notify_closed = self.downloads.notify_closed.clone();
        std::thread::spawn(move || {
            let items: Vec<_> = ready.iter().filter_map(|id| store.get(id)).collect();
            let written = write_downloaded_clip(token, &items, || {
                DOWNLOAD_GENERATION.load(Ordering::Acquire) == intent.generation
                    && current.load(Ordering::Acquire)
            });
            if written {
                if let Some(notify) = notify_closed {
                    let pronoun = if ready.len() == 1 { "it" } else { "them" };
                    notify(NotchEvent::Single {
                        notice: StatusNotice::FileReady,
                        device: format!("{written_label} ready. Paste {pronoun}"),
                        item: None,
                    });
                }
            }
            let _ = weak.upgrade_in_event_loop(move |w| {
                if current.load(Ordering::Acquire) {
                    let text = if written {
                        let pronoun = if ready.len() == 1 { "it" } else { "them" };
                        format!("{written_label} ready. Paste {pronoun}")
                    } else {
                        String::new()
                    };
                    w.invoke_download_finished(text.into());
                }
            });
        });
        None
    }

    pub(super) fn restore_ready_copy(&mut self, window: &ShelfWindow) {
        let ids = std::mem::take(&mut *COPY_WHEN_REOPENED.lock().unwrap());
        if !ids.is_empty() {
            self.downloads.copy_ready = ids;
            window.set_download_can_copy(true);
            self.announce_download(window, "Download ready. Select Copy.", None);
        }
    }

    pub(super) fn announce_download(
        &mut self,
        window: &ShelfWindow,
        message: &str,
        progress: Option<u16>,
    ) {
        self.downloads.clear.stop();
        window.set_download_message(message.into());
        window
            .set_download_progress(progress.map_or(-1.0, |progress| f32::from(progress) / 1000.0));
        if self.suspended && !message.is_empty() {
            if let Some(notify) = &self.on_send_batch {
                notify(NotchEvent::Single {
                    notice: progress.map_or(StatusNotice::FileReady, StatusNotice::FileDownload),
                    device: message.to_owned(),
                    item: None,
                });
            }
        }
        if progress.is_none() && !window.get_download_can_retry() && !window.get_download_can_copy()
        {
            let weak = window.as_weak();
            self.downloads
                .clear
                .start(TimerMode::SingleShot, notch_queue::NOTCH_HOLD, move || {
                    if let Some(w) = weak.upgrade() {
                        w.set_download_message("".into());
                    }
                });
        }
    }
}

fn write_downloaded_clip(token: u64, items: &[Item], current: impl FnOnce() -> bool) -> bool {
    let clip = cloudwind_shelf_core::combine_for_clipboard(
        items,
        cloudwind_shelf_core::now_secs(),
        |_, path| path.is_file().then(|| path.to_owned()),
    );
    clip.is_ok_and(|clip| {
        publish_if_current(current, token, &clip, |token, clip| {
            cloudwind_platform::write_peer_clipboard(
                token,
                clip.text.as_deref(),
                None,
                None,
                &clip.files,
                None,
            )
            .unwrap_or(false)
        })
    })
}

fn publish_if_current(
    current: impl FnOnce() -> bool,
    token: u64,
    clip: &cloudwind_shelf_core::CombinedClip,
    publish: impl FnOnce(u64, &cloudwind_shelf_core::CombinedClip) -> bool,
) -> bool {
    current() && publish(token, clip)
}

fn ready_label(ready: usize, total: usize, kind: Option<Kind>) -> String {
    let noun = match kind {
        Some(Kind::Image) => "photo",
        Some(Kind::Video) => "video",
        Some(Kind::File) => "file",
        _ => "item",
    };
    let suffix = if total == 1 { "" } else { "s" };
    if ready == total {
        format!("{ready} {noun}{suffix}")
    } else {
        format!("{ready} of {total} {noun}{suffix}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn newer_clipboard_and_replaced_intent_cancel_deferred_copy() {
        let current = AtomicBool::new(true);
        let clip = cloudwind_shelf_core::CombinedClip::default();
        let mut sequence = 15;
        let mut writes = 0;
        let mut write = |expected, _: &cloudwind_shelf_core::CombinedClip| {
            if expected == sequence {
                writes += 1;
                sequence += 1;
                true
            } else {
                false
            }
        };
        assert!(!publish_if_current(
            || current.load(Ordering::Acquire),
            14,
            &clip,
            &mut write
        ));
        assert!(publish_if_current(
            || current.load(Ordering::Acquire),
            15,
            &clip,
            &mut write
        ));
        current.store(false, Ordering::Release);
        assert!(!publish_if_current(
            || current.load(Ordering::Acquire),
            16,
            &clip,
            &mut write
        ));
        assert_eq!(writes, 1);
    }

    #[test]
    fn ready_message_counts_partial_files_and_uses_the_selected_kind() {
        assert_eq!(ready_label(4, 5, Some(Kind::Image)), "4 of 5 photos");
        assert_eq!(ready_label(1, 1, Some(Kind::Image)), "1 photo");
        assert_eq!(ready_label(2, 2, Some(Kind::Video)), "2 videos");
        assert_eq!(ready_label(1, 2, Some(Kind::File)), "1 of 2 files");
        assert_eq!(ready_label(1, 1, None), "1 item");
    }
}
