//! Quick Send status lifetime on the real Slint event loop: a successful send shows "Sent to …"
//! briefly and then clears itself (running the host hook), while an error stays until the user
//! dismisses it. Closing the shelf mid-send keeps tracking it, and the host hears once about the
//! success (for the "Sent to" notch).

#![cfg(windows)]

use std::{cell::{Cell, RefCell}, rc::Rc, sync::Arc, time::Duration};

use cloudwind_platform::ShelfWindowHandle;
use cloudwind_shelf_core::{fake::FakeShelfApi, ItemId, Query, ShelfApi, ShelfError};
use cloudwind_shelf_ui::{
    slint::{self, ComponentHandle, LogicalSize, Timer, TimerMode},
    windows::{select_notch_backend, NotchSurface},
    ShelfController, ShelfWindow,
};

const NOW: u64 = 1_800_000_000;

fn run_for(ms: u64) {
    let quit = Timer::default();
    quit.start(TimerMode::SingleShot, Duration::from_millis(ms), || {
        let _ = slint::quit_event_loop();
    });
    slint::run_event_loop_until_quit().expect("run Win32 event loop");
}

#[test]
fn success_clears_itself_and_errors_stay_until_dismissed() {
    select_notch_backend().expect("install Win32 platform");

    let api = Arc::new(FakeShelfApi::with_now(NOW));
    let ui = ShelfWindow::new().expect("create ShelfWindow");
    ui.window().set_size(LogicalSize::new(
        ui.get_shelf_canvas_width(),
        ui.get_shelf_canvas_height(),
    ));
    ui.set_layered_preview(true);
    let native =
        ShelfWindowHandle::from_window(&ui.window().window_handle()).expect("Win32 window handle");
    let surface = NotchSurface::attach(&ui, &native, |err| panic!("render error: {err:#}"))
        .expect("attach NotchSurface");
    let ctrl = ShelfController::attach_deterministic(ui, api.clone() as Arc<dyn ShelfApi>, NOW);
    ctrl.set_reduced_motion(true);
    surface.present(ctrl.window().window()).expect("present");
    ctrl.window().show().expect("show window");

    let cleared = Rc::new(Cell::new(0));
    {
        let cleared = cleared.clone();
        ctrl.on_send_cleared(move || cleared.set(cleared.get() + 1));
    }
    let succeeded = Rc::new(RefCell::new(Vec::<String>::new()));
    {
        let succeeded = succeeded.clone();
        ctrl.on_send_notice(move |notice, alias| {
            if notice == cloudwind_shelf_ui::StatusNotice::SentItems(3) {
                succeeded.borrow_mut().push(alias.to_owned());
            }
        });
    }

    // 1. A send that completes: progress, then "Sent 3 items to Pixel 8", then nothing.
    let device = api
        .devices()
        .into_iter()
        .find(|d| d.can_send())
        .expect("a sendable fake device");
    let item: ItemId = api.store().list(&Query::All, 1, 0)[0].id.clone();
    for _ in 0..3 {
        let handle = api.send_to_device(&device.id, std::slice::from_ref(&item));
        ctrl.track_send("Pixel 8".into(), handle);
    }
    assert_eq!(
        ctrl.window().get_send_status().state_label.as_str(),
        "Added to queue · 3 waiting"
    );
    run_for(500);
    assert_eq!(
        ctrl.window().get_send_status().state_label.as_str(),
        "Dropping 1 of 3"
    );
    let status = ctrl.window().get_send_status();
    assert!(status.active && !status.finished, "starts in progress");

    // Close the shelf while it sends: the transfer keeps being tracked while hidden.
    ctrl.window().hide().expect("hide window");
    ctrl.suspend();

    // The fake finishes after five polls (450 ms apart); stop just after it reports Done.
    let mut saw_sent = false;
    for _ in 0..28 {
        run_for(250);
        let status = ctrl.window().get_send_status();
        if status.is_done {
            assert_eq!(status.state_label.as_str(), "Sent 3 items to Pixel 8");
            assert!(ctrl.send_auto_clear_pending(), "a success schedules its own clear");
            saw_sent = true;
            break;
        }
    }
    assert!(saw_sent, "the send must reach the Sent state");
    assert_eq!(cleared.get(), 0, "the success stays visible for a moment");
    run_for(2000);
    assert!(!ctrl.window().get_send_status().active, "success clears itself");
    assert_eq!(cleared.get(), 1, "the host hook runs once on auto-clear");
    assert_eq!(
        *succeeded.borrow(),
        vec!["Pixel 8".to_owned()],
        "the success hook runs exactly once, even with the shelf closed"
    );
    ctrl.resume();
    ctrl.window().show().expect("show window");

    // 2. A send that fails: sticky until dismissed.
    ctrl.track_send(
        "Pixel 8".into(),
        Err(ShelfError::Unsupported("Sending is unavailable".into())),
    );
    let status = ctrl.window().get_send_status();
    assert!(status.active && status.is_error);
    assert_eq!(status.state_label.as_str(), "Couldn't send to Pixel 8");
    assert_eq!(status.verb.as_str(), "Couldn't send");
    assert!(!ctrl.send_auto_clear_pending());
    run_for(2200);
    assert!(ctrl.window().get_send_status().active, "errors do not clear themselves");
    assert_eq!(cleared.get(), 1);

    ctrl.window().invoke_dismiss_send_status();
    assert!(!ctrl.window().get_send_status().active, "dismiss clears the error");
    assert_eq!(cleared.get(), 2, "the host hook runs on dismiss too");
    assert_eq!(succeeded.borrow().len(), 1, "a failed send never reports success");
}
