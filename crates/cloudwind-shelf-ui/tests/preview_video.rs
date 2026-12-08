//! Inline video in the preview panel (docs/perf/VIDEO_PLAYBACK.md): the player starts when a
//! click opens a video's preview (pre-rolled, never playing on its own), arrowing onto a video
//! starts it only after the debounce, the Play/Pause button toggles playback, Space closes the
//! preview like any other preview (never toggling playback), and switching items, closing the
//! preview or hiding the shelf drop the player and its frames. A scripted player stands in for
//! the helper process.

use std::{
    cell::RefCell,
    path::Path,
    rc::Rc,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
    time::Duration,
};

use cloudwind_platform::video::{VideoPlayer, VideoState, VideoStatus};
use cloudwind_shelf_core::{
    fake::{FakeShelfApi, FakeStore},
    ItemStore, Lane, NewItem, Origin, ShelfApi,
};
use cloudwind_shelf_ui::{
    slint::{
        self,
        platform::{software_renderer::MinimalSoftwareWindow, Platform, WindowAdapter},
        ComponentHandle, LogicalSize,
    },
    ShelfController, ShelfWindow,
};

const NOW: u64 = 1_800_000_000;

struct Headless {
    clock_ms: Arc<AtomicU64>,
}

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(MinimalSoftwareWindow::new(
            slint::platform::software_renderer::RepaintBufferType::NewBuffer,
        ))
    }

    fn duration_since_start(&self) -> Duration {
        Duration::from_millis(self.clock_ms.load(Ordering::Relaxed))
    }
}

#[derive(Default)]
struct Log {
    opened: Vec<String>,
    dropped: usize,
    playing: bool,
    plays: usize,
    unsupported: bool,
    /// Report this state instead of playing/paused (still loading, or the helper died).
    forced: Option<VideoState>,
}

struct Scripted {
    log: Rc<RefCell<Log>>,
}

impl Drop for Scripted {
    fn drop(&mut self) {
        let mut log = self.log.borrow_mut();
        log.dropped += 1;
        log.playing = false;
    }
}

impl VideoPlayer for Scripted {
    fn play(&mut self) {
        let mut log = self.log.borrow_mut();
        log.playing = true;
        log.plays += 1;
    }
    fn pause(&mut self) {
        self.log.borrow_mut().playing = false;
    }
    fn seek(&mut self, _position_ms: u64, _exact: bool) {}
    fn set_muted(&mut self, _muted: bool) {}
    fn status(&self) -> VideoStatus {
        VideoStatus {
            state: match self.log.borrow().forced {
                Some(state) => state,
                None if self.log.borrow().playing => VideoState::Playing,
                None => VideoState::Paused,
            },
            position_ms: 1_000,
            duration_ms: 10_000,
            muted: false,
            frame_width: 64,
            frame_height: 36,
        }
    }
    fn read_frame(&self, after: u64, sink: &mut dyn FnMut(u32, u32, &[u8])) -> Option<u64> {
        if after >= 1 || self.log.borrow().forced.is_some() {
            return None;
        }
        sink(64, 36, &vec![128u8; 64 * 36 * 4]);
        Some(1)
    }
}

fn file_item(path: &Path, mime: &str, at: u64) -> NewItem {
    let size = std::fs::metadata(path).unwrap().len();
    NewItem::from_file(Lane::Clipboard, path.to_path_buf(), size, mime, None, Origin::pc(None), at)
}

fn advance(clock_ms: &AtomicU64, ms: u64) {
    clock_ms.fetch_add(ms, Ordering::Relaxed);
    slint::platform::update_timers_and_animations();
}

#[test]
fn video_player_lifecycle() {
    let clock_ms = Arc::new(AtomicU64::new(0));
    slint::platform::set_platform(Box::new(Headless {
        clock_ms: clock_ms.clone(),
    }))
    .expect("headless platform");
    let dir = std::env::temp_dir().join(format!("cloudwind-video-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let a = dir.join("a.mp4");
    let b = dir.join("b.mp4");
    std::fs::write(&a, b"not really a video").unwrap();
    std::fs::write(&b, b"not really a video either").unwrap();

    let log = Rc::new(RefCell::new(Log::default()));
    {
        let log = log.clone();
        cloudwind_shelf_ui::set_player_factory(Some(Rc::new(move |path: &Path, w: u32, h: u32| {
            assert!(w > 0 && h > 0, "a frame box");
            if log.borrow().unsupported {
                return None;
            }
            log.borrow_mut().opened.push(path.file_name().unwrap().to_string_lossy().into_owned());
            Some(Box::new(Scripted { log: log.clone() }) as Box<dyn VideoPlayer>)
        })));
    }

    let store = Arc::new(FakeStore::new());
    // Newest first: 0 = video a, 1 = text, 2 = video b.
    store.insert(file_item(&a, "video/mp4", NOW - 1)).unwrap();
    store.insert(NewItem::from_text(Lane::Clipboard, "plain text", Origin::pc(None), NOW - 2)).unwrap();
    store.insert(file_item(&b, "video/mp4", NOW - 3)).unwrap();
    let api = Arc::new(FakeShelfApi::with_store(store, vec![]));
    let ctrl = ShelfController::attach_deterministic(
        ShelfWindow::new().expect("window"),
        api.clone() as Arc<dyn ShelfApi>,
        NOW,
    );
    ctrl.set_reduced_motion(true);
    ctrl.set_preview_double_click_interval(Duration::ZERO);
    ctrl.select_tab("history");
    let w = ctrl.window();
    w.window().set_size(LogicalSize::new(w.get_shelf_canvas_width(), w.get_shelf_canvas_height()));
    w.show().unwrap();

    // Nothing starts before a video preview opens.
    assert!(log.borrow().opened.is_empty());
    assert_eq!(ctrl.preview_video_state(), "");

    // A click opens the preview and starts the player at once, paused (no autoplay).
    ctrl.preview_card(0);
    assert_eq!(log.borrow().opened, ["a.mp4"]);
    ctrl.step_preview_video();
    assert_eq!(ctrl.preview_video_state(), "paused");
    assert_eq!(log.borrow().plays, 0, "no autoplay");

    // The Play/Pause button plays and pauses; the frame replaces the poster once playing.
    w.invoke_preview_video_toggle();
    assert!(ctrl.preview_open());
    assert!(log.borrow().playing);
    assert_eq!(ctrl.preview_video_state(), "playing");
    ctrl.step_preview_video();
    assert!(w.get_preview_video().show_frame);
    w.invoke_preview_video_toggle();
    assert!(!log.borrow().playing);
    w.invoke_preview_video_toggle();
    assert!(log.borrow().playing);

    // Space in an open video preview closes the preview (and drops the player), never toggling playback.
    let plays_before_space = log.borrow().plays;
    w.invoke_key_preview_toggle();
    assert!(!ctrl.preview_open(), "Space must close an open video preview");
    assert_eq!(log.borrow().plays, plays_before_space, "Space must never toggle video playback");
    assert_eq!(log.borrow().dropped, 1);
    assert_eq!(ctrl.preview_video_state(), "");

    // Reopen video a to verify navigation and debounce behavior.
    ctrl.preview_card(0);
    assert_eq!(log.borrow().opened, ["a.mp4", "a.mp4"]);
    ctrl.step_preview_video();
    assert_eq!(ctrl.preview_video_state(), "paused");

    // Arrowing to a non-video drops the player and the frame.
    w.invoke_key_navigate(1);
    assert_eq!(log.borrow().dropped, 2);
    assert_eq!(ctrl.preview_video_state(), "");
    assert_eq!(w.get_preview_video_frame().size().width, 0, "frame freed");

    // Arrowing onto a video waits for the debounce; moving on before it never starts a player.
    w.invoke_key_navigate(1);
    assert_eq!(ctrl.preview_video_state(), "idle");
    advance(&clock_ms, 100);
    assert_eq!(log.borrow().opened.len(), 2, "not started before the 150ms debounce");
    w.invoke_key_navigate(-1);
    advance(&clock_ms, 200);
    assert_eq!(log.borrow().opened.len(), 2, "skipped past b within the debounce");
    w.invoke_key_navigate(1);
    advance(&clock_ms, 149);
    assert_eq!(log.borrow().opened.len(), 2, "still waiting 1ms before debounce");
    advance(&clock_ms, 1);
    assert_eq!(log.borrow().opened, ["a.mp4", "a.mp4", "b.mp4"], "started after the debounce");
    ctrl.step_preview_video();
    assert_eq!(ctrl.preview_video_state(), "paused");

    // Closing the preview releases it.
    ctrl.close_preview();
    assert_eq!(log.borrow().dropped, 3);
    assert_eq!(ctrl.preview_video_state(), "");

    // A player that can't start shows "Open in player"; Space still closes the preview.
    log.borrow_mut().unsupported = true;
    ctrl.preview_card(2);
    assert!(ctrl.preview_open());
    assert_eq!(ctrl.preview_video_state(), "unsupported");
    w.invoke_key_preview_toggle();
    assert!(!ctrl.preview_open(), "Space must also close an unsupported video preview");

    // Play pressed while the file is still loading: "loading" (the dots), never "unsupported".
    log.borrow_mut().unsupported = false;
    log.borrow_mut().forced = Some(VideoState::Loading);
    ctrl.preview_card(0);
    assert_eq!(log.borrow().opened.len(), 4);
    w.invoke_preview_video_toggle();
    ctrl.step_preview_video();
    assert_eq!(ctrl.preview_video_state(), "loading");
    assert!(w.get_preview_video().started);

    // Its helper goes away without a verdict: one fresh player, Play intent kept.
    log.borrow_mut().forced = Some(VideoState::Stopped);
    ctrl.step_preview_video();
    assert_eq!(log.borrow().opened.len(), 5, "restarted once");
    assert_eq!(log.borrow().dropped, 4);
    assert_eq!(ctrl.preview_video_state(), "loading");
    log.borrow_mut().forced = None;
    ctrl.step_preview_video();
    assert_eq!(ctrl.preview_video_state(), "playing");
    assert!(log.borrow().playing, "still playing after the restart");

    // A second loss gives up: "Open in player".
    log.borrow_mut().forced = Some(VideoState::Stopped);
    ctrl.step_preview_video();
    assert_eq!(log.borrow().opened.len(), 5, "no second restart");
    assert_eq!(log.borrow().dropped, 5);
    assert_eq!(ctrl.preview_video_state(), "unsupported");
    log.borrow_mut().forced = None;

    // Hiding the shelf releases it too (a new item starts with a fresh retry budget).
    ctrl.preview_card(2);
    assert_eq!(log.borrow().opened.len(), 6);
    w.invoke_preview_video_toggle();
    assert!(log.borrow().playing);
    ctrl.begin_hide();
    ctrl.suspend();
    assert_eq!(log.borrow().dropped, 6);
    assert_eq!(ctrl.preview_video_state(), "");

    // Double-clicking a video card copies it via the Enter path (never opening the external
    // player or the inline preview); the eye icon opens the inline preview, and the preview's
    // Open button still opens the external player.
    ctrl.resume();
    w.window().set_size(LogicalSize::new(
        w.get_shelf_canvas_width(),
        w.get_shelf_canvas_height(),
    ));
    let picked = Rc::new(std::cell::Cell::new(0usize));
    {
        let picked = picked.clone();
        w.on_item_picked(move || picked.set(picked.get() + 1));
    }
    ctrl.set_preview_double_click_interval(Duration::from_secs(5));
    ctrl.set_card_double_click_interval(Duration::from_secs(5));
    let card0_point = slint::LogicalPosition::new(
        (w.get_shelf_canvas_width() - w.get_shelf_along()) / 2.0 + 12.0 + w.get_card_width() / 2.0,
        w.get_tab_row_y() + w.get_tab_row_height() + 20.0 + w.get_card_height() / 2.0,
    );
    for _ in 0..2 {
        w.window().dispatch_event(slint::platform::WindowEvent::PointerPressed {
            position: card0_point,
            button: slint::platform::PointerEventButton::Left,
        });
        w.window().dispatch_event(slint::platform::WindowEvent::PointerReleased {
            position: card0_point,
            button: slint::platform::PointerEventButton::Left,
        });
    }
    assert!(!ctrl.preview_open(), "double-click must never open the preview");
    assert_eq!(w.get_selected_count(), 1);
    assert!(
        matches!(
            api.calls().last(),
            Some(cloudwind_shelf_core::fake::FakeCall::CopyToClipboard(_))
        ),
        "double-click copies the video clip rather than opening an external player"
    );
    assert_eq!(picked.get(), 1, "double-click copies and picks once");
    ctrl.preview_card(0);
    assert!(ctrl.preview_open(), "the eye icon opens the inline video preview cleanly");
    assert_eq!(log.borrow().opened.len(), 7, "inline player prepared once");
    w.invoke_preview_open();
    assert!(matches!(
        api.calls().last(),
        Some(cloudwind_shelf_core::fake::FakeCall::Open(_))
    ));
    assert_eq!(picked.get(), 2);

    cloudwind_shelf_ui::set_player_factory(None);
    let _ = std::fs::remove_dir_all(&dir);
}
