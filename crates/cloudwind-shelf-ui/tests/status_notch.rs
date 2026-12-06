//! The "Received from" / "Sent to" status notch on the native Win32 platform: its own layered,
//! no-activate tool window that drops down without taking focus, reports clicks and hover, and
//! is gone (HWND destroyed) once the component is dropped.

#![cfg(windows)]

use std::{
    cell::Cell,
    rc::Rc,
    time::{Duration, Instant},
};

use cloudwind_platform::ShelfWindowHandle;
use cloudwind_shelf_core::{ItemId, ShelfEdge};
use cloudwind_shelf_ui::{
    configure_status_notch,
    slint::{self, ComponentHandle, LogicalSize, Timer, TimerMode},
    windows::select_notch_backend,
    NotchAction, NotchEvent, NotchPhase, StatusNotch, StatusNotchMotion, StatusNotchScheduler,
    StatusNotice, TransferDirection, NOTCH_HOLD,
};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM},
    UI::WindowsAndMessaging::{
        GetForegroundWindow, GetWindowLongPtrW, IsWindow, IsWindowVisible, SendMessageW,
        GWL_EXSTYLE, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WS_EX_LAYERED, WS_EX_NOACTIVATE,
        WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    },
};

fn run_for(ms: u64) {
    let quit = Timer::default();
    quit.start(TimerMode::SingleShot, Duration::from_millis(ms), || {
        let _ = slint::quit_event_loop();
    });
    slint::run_event_loop_until_quit().expect("run Win32 event loop");
}

fn pack_coords(x: i32, y: i32) -> LPARAM {
    ((x as u16 as usize) | ((y as u16 as usize) << 16)) as LPARAM
}

#[test]
fn status_notch_drops_without_focus_reports_clicks_and_frees_its_window() {
    select_notch_backend().expect("install Win32 platform");

    let notch = StatusNotch::new().expect("create StatusNotch");
    configure_status_notch(&notch, StatusNotice::Received, "Pixel 8", ShelfEdge::Top, false);
    assert_eq!(notch.get_lead().as_str(), "Received from");
    assert_eq!(notch.get_device().as_str(), "Pixel 8");
    let (w, h) = (notch.get_canvas_width(), notch.get_canvas_height());
    assert!(w <= 400.0 && h <= 60.0, "a small canvas: {w}x{h}");
    notch.window().set_size(LogicalSize::new(w, h));

    let native = ShelfWindowHandle::from_window(&notch.window().window_handle())
        .expect("Win32 window handle");
    let hwnd = native.hwnd().expect("HWND") as HWND;
    let ex = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) } as u32;
    assert_ne!(ex & WS_EX_LAYERED, 0);
    assert_ne!(ex & WS_EX_TOOLWINDOW, 0, "no taskbar button or Alt+Tab entry");
    assert_ne!(ex & WS_EX_TOPMOST, 0);
    assert_ne!(ex & WS_EX_NOACTIVATE, 0, "never activated, even when clicked");

    let clicks = Rc::new(Cell::new(0));
    {
        let clicks = clicks.clone();
        notch.on_clicked(move || clicks.set(clicks.get() + 1));
    }

    let closed_calls = Rc::new(Cell::new(0));
    let motion = {
        let closed_calls = closed_calls.clone();
        StatusNotchMotion::new(&notch, move || closed_calls.set(closed_calls.get() + 1))
    };

    let foreground = unsafe { GetForegroundWindow() };
    motion.open(false);
    assert_eq!(
        notch.get_progress(),
        0.0,
        "starts invisible at progress 0 so frame 0 never pops in"
    );
    notch.show().expect("show notch");
    run_for(450);
    assert_ne!(unsafe { IsWindowVisible(hwnd) }, 0);
    assert!(
        (notch.get_progress() - 1.0).abs() < 0.001,
        "compositor-clocked open must settle at 1.0 within 450 ms, got {}",
        notch.get_progress()
    );
    assert_eq!(
        unsafe { GetForegroundWindow() },
        foreground,
        "showing the notch must not take the foreground"
    );

    // Hover and click the middle of the body (top edge: centred, hanging from y = 0).
    let scale = notch.window().scale_factor();
    let (x, y) = ((w / 2.0 * scale) as i32, (16.0 * scale) as i32);
    unsafe {
        SendMessageW(hwnd, WM_MOUSEMOVE, 0, pack_coords(x, y));
    }
    assert!(notch.get_hovered(), "the pointer over the body holds the notch down");
    unsafe {
        SendMessageW(hwnd, WM_LBUTTONDOWN, 1, pack_coords(x, y));
        SendMessageW(hwnd, WM_LBUTTONUP, 0, pack_coords(x, y));
    }
    assert_eq!(clicks.get(), 1, "a click on the body opens the shelf");
    assert_eq!(unsafe { GetForegroundWindow() }, foreground, "clicking does not activate it");

    // Retarget to a "Sent to" notch and retract it smoothly via StatusNotchMotion.
    configure_status_notch(&notch, StatusNotice::Sent, "Pixel 8", ShelfEdge::Top, false);
    assert_eq!(notch.get_lead().as_str(), "Sent to");
    motion.close();
    run_for(350);
    assert_eq!(notch.get_progress(), 0.0, "close must settle cleanly at 0.0");
    assert_eq!(
        closed_calls.get(),
        1,
        "on_closed callback fires once the close animation finishes"
    );

    notch.hide().expect("hide notch");
    drop(motion);
    drop(notch);
    assert_eq!(unsafe { IsWindow(hwnd) }, 0, "dropping the notch destroys its window");

    assert_batch_lifecycle_morph_queue_and_coalescing();
}

/// Exercises the Win32 `StatusNotch` + `StatusNotchMotion` + `StatusNotchScheduler` together:
/// - Burst of 12 arrivals produces ONE notch.
/// - Completion inside the hold window morphs in place without restarting open motion.
/// - Completion after close queues a fresh notch ONLY after the 200 ms close animation ends.
/// - Animations are never restarted part-way (mid-open and mid-close both complete cleanly).
/// - Old-peer unbatched arrivals coalesce into a single notch.
fn assert_batch_lifecycle_morph_queue_and_coalescing() {
    let notch = StatusNotch::new().expect("create StatusNotch");
    let closed_calls = Rc::new(Cell::new(0));
    let motion = {
        let closed_calls = closed_calls.clone();
        StatusNotchMotion::new(&notch, move || closed_calls.set(closed_calls.get() + 1))
    };

    let mut sched = StatusNotchScheduler::new();
    let t0 = Instant::now();
    let mut opens = 0usize;

    // 1. Burst of 12 batch arrivals produces ONE open and morphs in place inside the hold window.
    match sched.push(
        NotchEvent::BatchProgress {
            batch_id: "b12".into(),
            direction: TransferDirection::Receiving,
            device: "Pixel 8".into(),
            done: 0,
            total: 12,
            bytes_done: 0,
            bytes_total: 12_000_000,
        },
        t0,
        false,
    ) {
        NotchAction::Open { presentation, .. } => {
            opens += 1;
            configure_status_notch(&notch, presentation.notice, &presentation.device, ShelfEdge::Top, false);
            motion.open(false);
        }
        other => panic!("expected Open, got {other:?}"),
    }
    assert_eq!(notch.get_lead().as_str(), "Receiving 12 files from");
    assert_eq!(notch.get_device().as_str(), "Pixel 8");
    assert_eq!(notch.get_counter().as_str(), "0/12");
    assert_eq!(notch.get_notice_icon(), 3);

    // Step through the full 250 ms open animation.
    assert!(motion.step(Duration::from_millis(125)));
    let mid_progress = notch.get_progress();
    assert!(mid_progress > 0.5 && mid_progress < 1.0);

    // Progress update mid-open MUST NOT restart open motion.
    match sched.push(
        NotchEvent::BatchProgress {
            batch_id: "b12".into(),
            direction: TransferDirection::Receiving,
            device: "Pixel 8".into(),
            done: 4,
            total: 12,
            bytes_done: 4_500_000,
            bytes_total: 12_000_000,
        },
        t0 + Duration::from_millis(125),
        false,
    ) {
        NotchAction::UpdateInPlace { presentation, .. } => {
            configure_status_notch(&notch, presentation.notice, &presentation.device, ShelfEdge::Top, false);
        }
        other => panic!("expected UpdateInPlace, got {other:?}"),
    }
    assert_eq!(notch.get_progress(), mid_progress, "progress update must not reset open animation");
    assert_eq!(notch.get_counter().as_str(), "4/12");
    assert!((notch.get_transfer_progress() - 0.375).abs() < 0.01);

    // Finish open animation cleanly.
    motion.step(Duration::from_millis(200));
    assert!((notch.get_progress() - 1.0).abs() < 0.001);

    // Remaining items up to 11/12 stay in place.
    for done in 5..=11u32 {
        assert!(matches!(
            sched.push(
                NotchEvent::BatchProgress {
                    batch_id: "b12".into(),
                    direction: TransferDirection::Receiving,
                    device: "Pixel 8".into(),
                    done,
                    total: 12,
                    bytes_done: u64::from(done) * 1_000_000,
                    bytes_total: 12_000_000,
                },
                t0 + Duration::from_millis(250 + u64::from(done) * 80),
                false,
            ),
            NotchAction::UpdateInPlace { .. }
        ));
    }

    // Complete inside the 2600 ms window -> morphs smoothly in place without restarting open.
    match sched.push(
        NotchEvent::BatchComplete {
            batch_id: "b12".into(),
            direction: TransferDirection::Receiving,
            device: "Pixel 8".into(),
            succeeded: 12,
            total: 12,
            failed: 0,
        },
        t0 + Duration::from_millis(1400),
        false,
    ) {
        NotchAction::MorphInPlace { presentation, .. } => {
            configure_status_notch(&notch, presentation.notice, &presentation.device, ShelfEdge::Top, false);
            motion.morph_in_place(false);
        }
        other => panic!("expected MorphInPlace, got {other:?}"),
    }
    assert_eq!(opens, 1, "whole 12-item burst produced exactly one notch");
    assert_eq!(notch.get_lead().as_str(), "All 12 files received");
    assert_eq!(notch.get_notice_icon(), 0);
    assert_eq!(notch.get_counter().as_str(), "");
    assert!((notch.get_progress() - 1.0).abs() < 0.001, "morph keeps body fully open");

    // 2. Close cleanly, and verify a new notice arriving mid-close NEVER interrupts the close.
    let close_at = t0 + Duration::from_millis(1400) + NOTCH_HOLD;
    assert_eq!(sched.on_hold_expired(close_at, false), NotchAction::Close);
    motion.close();
    assert!(motion.is_closing());
    assert!(motion.step(Duration::from_millis(100)));
    let mid_close = notch.get_progress();
    assert!(mid_close > 0.0 && mid_close < 1.0);
    assert_eq!(closed_calls.get(), 0);

    // Partial-failure completion arrives mid-close: queued, close continues uninterrupted!
    assert_eq!(
        sched.push(
            NotchEvent::BatchComplete {
                batch_id: "b-later".into(),
                direction: TransferDirection::Sending,
                device: "Pixel 8".into(),
                succeeded: 10,
                total: 12,
                failed: 2,
            },
            close_at + Duration::from_millis(100),
            false,
        ),
        NotchAction::None
    );
    assert_eq!(sched.phase(), NotchPhase::Closing);
    assert_eq!(notch.get_progress(), mid_close, "mid-close progress must not jump or restart");

    // Finish the remaining 100 ms of close animation -> on_closed fires -> fresh open starts!
    motion.step(Duration::from_millis(110));
    assert_eq!(notch.get_progress(), 0.0);
    assert_eq!(closed_calls.get(), 1);
    match sched.on_close_finished(close_at + Duration::from_millis(210), false) {
        NotchAction::Open { presentation, .. } => {
            configure_status_notch(&notch, presentation.notice, &presentation.device, ShelfEdge::Top, false);
            motion.open(false);
        }
        other => panic!("expected queued Open after close settled, got {other:?}"),
    }
    assert_eq!(notch.get_lead().as_str(), "10 of 12 sent, 2 failed");
    assert_eq!(notch.get_notice_icon(), 4);
    assert_eq!(notch.get_progress(), 0.0, "fresh notch starts from 0 for full open animation");

    // Finish open + close so we start clean for old-peer coalescing check.
    motion.step(Duration::from_millis(300));
    let t_old = close_at + Duration::from_millis(210) + NOTCH_HOLD;
    assert_eq!(sched.on_hold_expired(t_old, false), NotchAction::Close);
    motion.close();
    motion.step(Duration::from_millis(220));
    assert_eq!(sched.on_close_finished(t_old + Duration::from_millis(220), false), NotchAction::None);

    // 3. Old-peer unbatched coalescing: 12 single arrivals produce ONE notch reading 12 files.
    let t_burst = t_old + Duration::from_millis(500);
    let mut old_opens = 0usize;
    for i in 1..=12u32 {
        let act = sched.push(
            NotchEvent::Single {
                notice: StatusNotice::Received,
                device: "Pixel 8".into(),
                item: Some(ItemId(format!("old-{i}"))),
            },
            t_burst + Duration::from_millis(u64::from(i) * 80),
            false,
        );
        match act {
            NotchAction::Open { presentation, .. } => {
                old_opens += 1;
                configure_status_notch(&notch, presentation.notice, &presentation.device, ShelfEdge::Top, false);
                motion.open(false);
            }
            NotchAction::UpdateInPlace { presentation, .. } => {
                configure_status_notch(&notch, presentation.notice, &presentation.device, ShelfEdge::Top, false);
            }
            other => panic!("unexpected action during old-peer burst at #{i}: {other:?}"),
        }
    }
    assert_eq!(old_opens, 1, "12 old-peer arrivals must coalesce into one notch");
    assert_eq!(notch.get_lead().as_str(), "Received 12 files from");
    assert_eq!(notch.get_device().as_str(), "Pixel 8");

    drop(motion);
    drop(notch);
}
