//! Quick Send with several devices: one card until the drag is over it, then one card per device
//! and "All devices" farthest away. With one device there is nothing to open; with more than fit,
//! a drop on "More" lists them all to pick from.

#![cfg(windows)]

use std::{cell::RefCell, rc::Rc, sync::Arc, time::Duration};

use cloudwind_platform::ShelfWindowHandle;
use cloudwind_shelf_core::{
    fake::{FakeCall, FakeShelfApi},
    Device, DeviceId, DeviceType, ItemId, ShelfApi, ShelfEdge,
};
use cloudwind_shelf_ui::{
    slint::{self, ComponentHandle, LogicalSize, Model, Timer, TimerMode},
    windows::{select_notch_backend, NotchSurface},
    ShelfController, ShelfMode, ShelfWindow, StatusNotice,
};

const NOW: u64 = 1_800_000_000;

fn device(id: &str, online: bool) -> Device {
    Device {
        id: DeviceId(id.into()),
        alias: id.to_uppercase(),
        device_type: DeviceType::Mobile,
        online,
        queues_offline: false,
    }
}

/// Every different target along the card row, from its far end towards the start.
fn sweep(ctrl: &ShelfController, y: f32) -> Vec<String> {
    let mut hits: Vec<String> = Vec::new();
    for x in (0..ctrl.window().get_shelf_canvas_width() as i32).rev() {
        let target = ctrl.drop_target_at(x as f32, y);
        if !target.is_empty() && hits.last() != Some(&target) {
            hits.push(target);
        }
    }
    hits
}

fn run_for(ms: u64) {
    let quit = Timer::default();
    quit.start(TimerMode::SingleShot, Duration::from_millis(ms), || {
        let _ = slint::quit_event_loop();
    });
    slint::run_event_loop_until_quit().expect("run Win32 event loop");
}

#[test]
fn quick_send_opens_into_the_devices() {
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
    let w = ctrl.window();
    w.show().expect("show window");

    // One device that can take it: Quick Send is the only target, and it never opens.
    api.set_devices(vec![device("a", true), device("off", false)]);
    ctrl.refresh();
    ctrl.set_mode(ShelfMode::Drag);
    surface.present(w.window()).expect("present");
    let y = w.get_tab_row_y() + w.get_tab_row_height() + 20.0 + w.get_card_height() / 2.0;
    assert_eq!(sweep(&ctrl, y), ["quick-send", "history"]);
    assert!(!w.get_send_open());

    // Several: coming from the cards it opens, the pointer stays on Quick Send's own device.
    api.set_devices(vec![
        device("off", false),
        device("a", true),
        device("b", true),
        device("c", true),
    ]);
    ctrl.refresh();
    surface.present(w.window()).expect("present");
    let right = (w.get_shelf_canvas_width() + w.get_shelf_width()) / 2.0;
    let edge = (0..right as i32)
        .map(|x| x as f32)
        .find(|&x| ctrl.drop_target_at(x, y) == "quick-send")
        .expect("Quick Send is there");
    let square = right - 12.0 - edge;
    assert!((square - w.get_card_height()).abs() <= 1.5, "a square: {square}");
    assert!(w.get_send_open());
    assert_eq!((w.get_send_hot_target(), w.get_send_spread()), (0, 1.0));
    let names: Vec<String> = w.get_send_targets().iter().map(|t| t.name.to_string()).collect();
    assert_eq!(names, ["A", "B", "C", "OFF", "All devices"]);
    assert_eq!(
        sweep(&ctrl, y),
        ["quick-send", "quick-send:b", "quick-send:c", "quick-send:*", "history"],
        "every device but the one that is away, all of them last"
    );
    // Away from them they fold back; over the tabs too.
    assert!(!w.get_send_open());
    assert_eq!(ctrl.drop_target_at(edge + 20.0, y), "quick-send");
    assert!(w.get_send_open());
    ctrl.close_send_targets();
    assert!(!w.get_send_open() && w.get_send_hot_target() == -1);

    // Too many to fit: the last used ones, "More" and all of them.
    let many: Vec<Device> = (0..12).map(|i| device(&format!("d{i}"), true)).collect();
    api.set_devices(many.clone());
    ctrl.refresh();
    surface.present(w.window()).expect("present");
    assert_eq!(ctrl.drop_target_at(edge + 20.0, y), "quick-send");
    let hits = sweep(&ctrl, y);
    let (last, devices) = hits.split_last().expect("targets");
    assert_eq!(last, "quick-send:*", "they take the whole row: {hits:?}");
    let (more, devices) = devices.split_last().expect("more");
    assert_eq!(more, "quick-send:?");
    assert_eq!(devices.len() + 2, w.get_send_capacity() as usize);
    assert_eq!(devices[1], "quick-send:d1");

    // A dropped card goes to the device it was dropped on, which Quick Send then stands for.
    api.set_devices(vec![device("a", true), device("b", true), device("c", true)]);
    ctrl.refresh();
    ctrl.set_mode(ShelfMode::Normal);
    surface.present(w.window()).expect("present");
    let card = ItemId(w.get_visible_cards().row_data(0).expect("a card").id.to_string());
    let sent_to = |from: usize| -> Vec<String> {
        api.calls()[from..]
            .iter()
            .filter_map(|call| match call {
                FakeCall::Send(device, ids) => {
                    assert_eq!(ids, std::slice::from_ref(&card));
                    Some(device.0.clone())
                }
                _ => None,
            })
            .collect()
    };
    let notices = Rc::new(RefCell::new(Vec::new()));
    ctrl.on_send_notice({
        let notices = notices.clone();
        move |notice, device| notices.borrow_mut().push((notice, device.to_owned()))
    });
    let drag_to = |target: &str| {
        ctrl.set_dragged_card_for_test(Some(&card));
        assert_eq!(ctrl.card_drop_tab_at(edge + 20.0, y).as_deref(), Some("quick-send"));
        assert!(w.get_send_open());
        let x = (0..right as i32)
            .map(|x| x as f32)
            .rev()
            .find(|&x| ctrl.card_drop_tab_at(x, y).as_deref() == Some(target))
            .unwrap_or_else(|| panic!("no {target}"));
        assert!(ctrl.card_drag_over(x, y) || w.get_card_drop_tab() == target);
        let items = ctrl.dragged_items();
        ctrl.set_dragged_card_for_test(None);
        assert!(!w.get_send_open());
        ctrl.drop_cards_on_target(&items, target);
        assert_eq!(w.get_card_send_reveal(), 0.0, "the cards are back at once");
    };
    let before = api.calls().len();
    drag_to("quick-send:b");
    assert_eq!(sent_to(before), ["b"]);
    assert_eq!(w.get_send_targets().row_data(0).expect("first").name, "B");
    assert!(w.get_send_status().active, "the search row shows it");
    run_for(5500);
    assert!(!w.get_send_status().active);
    assert!(notices.borrow().contains(&(StatusNotice::Sent, "B".into())));

    // On all of them: one send each, and one notice at the end.
    notices.borrow_mut().clear();
    let before = api.calls().len();
    drag_to("quick-send:*");
    assert_eq!(sent_to(before), ["b", "a", "c"]);
    run_for(5600);
    assert!(!w.get_send_status().active);
    let sent: Vec<_> = notices
        .borrow()
        .iter()
        .filter(|(n, _)| matches!(n, StatusNotice::Sent | StatusNotice::SentItems(_)))
        .cloned()
        .collect();
    assert_eq!(sent, [(StatusNotice::Sent, "3 devices".to_owned())]);

    // A drop on "More" sends nothing until a device is picked; it can be taken back.
    api.set_devices(many);
    ctrl.refresh();
    surface.present(w.window()).expect("present");
    let before = api.calls().len();
    drag_to("quick-send:?");
    assert!(w.get_send_picking());
    let rows: Vec<String> = w.get_send_pick_targets().iter().map(|t| t.id.to_string()).collect();
    assert_eq!((rows.len(), rows[0].as_str()), (13, "quick-send:*"));
    w.invoke_send_pick_cancel();
    assert!(!w.get_send_picking());
    w.invoke_send_picked("quick-send:d9".into());
    assert!(sent_to(before).is_empty());
    drag_to("quick-send:?");
    ctrl.select_tab("favorites");
    slint::platform::update_timers_and_animations();
    run_for(50);
    assert!(!w.get_send_picking(), "going elsewhere takes it back too");
    ctrl.select_tab("history");
    drag_to("quick-send:?");
    w.invoke_send_picked("quick-send:d9".into());
    assert!(!w.get_send_picking());
    assert_eq!(sent_to(before), ["d9"]);
    assert_eq!(w.get_send_targets().row_data(0).expect("first").name, "D9", "next time it's there");
    // The same for files from another app.
    let sent = Rc::new(RefCell::new(Vec::new()));
    ctrl.set_mode(ShelfMode::Drag);
    run_for(50);
    ctrl.set_mode(ShelfMode::Normal);
    ctrl.send_dropped("quick-send:?", {
        let sent = sent.clone();
        move |devices| {
            sent.borrow_mut().extend(devices.into_iter().map(|(id, _)| id.0));
            Vec::new()
        }
    });
    run_for(50);
    assert!(w.get_send_picking() && sent.borrow().is_empty());
    w.invoke_send_picked("quick-send:d7".into());
    assert_eq!(*sent.borrow(), ["d7"]);
    run_for(5600);
    api.set_devices(vec![device("a", true), device("b", true), device("c", true)]);
    ctrl.refresh();

    // A column shelf: the devices are rows above the card.
    ctrl.set_position(ShelfEdge::Left, 1032.0, 1920.0);
    w.window().set_size(LogicalSize::new(
        w.get_shelf_canvas_width(),
        w.get_shelf_canvas_height(),
    ));
    ctrl.set_mode(ShelfMode::Drag);
    surface.present(w.window()).expect("present column");
    let x = w.get_side_width() / 2.0;
    let mut hits: Vec<String> = Vec::new();
    for y in (0..w.get_shelf_canvas_height() as i32).rev() {
        let target = ctrl.drop_target_at(x, y as f32);
        if !target.is_empty() && hits.last() != Some(&target) {
            hits.push(target);
        }
    }
    assert_eq!(
        hits[..5],
        ["quick-send", "quick-send:b", "quick-send:c", "quick-send:*", "history"]
    );
}
