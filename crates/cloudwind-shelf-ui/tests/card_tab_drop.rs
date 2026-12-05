//! Dropping a dragged card onto a tab pill, against the real Slint layout on the native Win32
//! platform: the tab row reports pill geometry, hit-testing finds Favorites and category pills
//! (never History / All / Quick Send), and a drop runs the card-menu actions exactly once.

#![cfg(windows)]

use std::{sync::Arc, time::Duration};

use cloudwind_platform::ShelfWindowHandle;
use cloudwind_shelf_core::{fake::FakeShelfApi, CategoryId, Query, ShelfApi};
use cloudwind_shelf_ui::{
    slint::{self, ComponentHandle, LogicalSize, Model, Timer, TimerMode},
    windows::{select_notch_backend, NotchSurface},
    ShelfController, ShelfWindow,
};

const NOW: u64 = 1_800_000_000;

#[test]
fn card_drops_onto_category_and_favorite_pills() {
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
    // Shown like the other Win32 platform test; a never-shown window hangs process teardown.
    ctrl.window().show().expect("show window");

    // A History item that is in no category and not starred.
    let store = api.store();
    let item = store
        .list(&Query::All, usize::MAX, 0)
        .into_iter()
        .find(|it| it.category.is_none() && !it.favorite)
        .expect("an uncategorized item");
    let in_history = ctrl
        .window()
        .get_visible_cards()
        .iter()
        .any(|card| card.id.as_str() == item.id.as_str());
    assert!(in_history, "item must be loaded in the History tab");

    // Without a card drag nothing is a target.
    let w = ctrl.window();
    let y = w.get_tab_row_y() + w.get_tab_row_height() / 2.0;
    assert_eq!(ctrl.card_drop_tab_at(w.get_tab_clip_x() + 10.0, y), None);

    // Sweep the visible tab row and record which pill each x hits.
    ctrl.set_dragged_card_for_test(Some(&item.id));
    let left = w.get_tab_clip_x();
    let right = left + w.get_tab_clip_width();
    let mut hits: Vec<String> = Vec::new();
    let mut x = left;
    while x < right {
        if let Some(tab) = ctrl.card_drop_tab_at(x, y) {
            if hits.last() != Some(&tab) {
                hits.push(tab);
            }
        }
        x += 1.0;
    }
    assert_eq!(
        hits.first().map(String::as_str),
        Some("favorites"),
        "{hits:?}"
    );
    let categories: Vec<String> = store
        .categories()
        .into_iter()
        .map(|c| c.id.as_str().to_owned())
        .collect();
    let tab_order: Vec<String> = w.get_tabs().iter().map(|t| t.id.to_string()).collect();
    for hit in &hits[1..] {
        assert!(
            categories.contains(hit),
            "{hit} is not a category ({hits:?})"
        );
    }
    for bad in ["history", "all", "quick-send"] {
        assert!(
            !hits.iter().any(|h| h == bad),
            "{bad} must not be a drop target"
        );
    }
    // Hits follow the on-screen order of the pills.
    let positions: Vec<usize> = hits[1..]
        .iter()
        .map(|h| tab_order.iter().position(|t| t == h).unwrap())
        .collect();
    assert!(positions.windows(2).all(|p| p[0] < p[1]), "{hits:?}");
    assert!(
        !positions.is_empty(),
        "at least one category pill is visible"
    );

    // Highlight follows the pointer and clears on leave.
    let first_cat = hits[1].clone();
    let mut cat_x = left;
    while ctrl.card_drop_tab_at(cat_x, y).as_deref() != Some(first_cat.as_str()) {
        cat_x += 1.0;
    }
    assert!(
        ctrl.card_drag_over(cat_x, y),
        "entering a pill changes the highlight"
    );
    assert_eq!(w.get_card_drop_tab().as_str(), first_cat);
    assert!(
        !ctrl.card_drag_over(cat_x + 1.0, y),
        "same pill: no repaint needed"
    );
    assert!(ctrl.card_drag_over(left - 50.0, y));
    assert_eq!(w.get_card_drop_tab().as_str(), "");
    surface.present(w.window()).expect("present with highlight");
    ctrl.set_dragged_card_for_test(None);
    assert!(!ctrl.card_drag_leave());

    // F1: With animations enabled, the Quick Send box begins fading in immediately on drag start
    // (away from the edge), accepts drops immediately, and fades out smoothly when the drag ends.
    ctrl.set_reduced_motion(false);
    assert_eq!(w.get_card_send_reveal(), 0.0);
    ctrl.set_dragged_card_for_test(Some(&item.id));
    assert!(w.get_card_dragging());
    assert!(
        ctrl.step_card_send(Duration::from_millis(50)),
        "still fading in at 50 ms"
    );
    let mid_in = w.get_card_send_reveal();
    assert!(
        mid_in > 0.2 && mid_in < 0.95,
        "expected smooth mid fade-in reveal, got {mid_in}"
    );
    assert!(!ctrl.step_card_send(Duration::from_millis(120)));
    assert_eq!(w.get_card_send_reveal(), 1.0);
    // Ending the drag fades the box out smoothly.
    ctrl.set_dragged_card_for_test(None);
    assert!(!w.get_card_dragging());
    assert!(
        ctrl.step_card_send(Duration::from_millis(50)),
        "still fading out at 50 ms"
    );
    let mid_out = w.get_card_send_reveal();
    assert!(
        mid_out > 0.02 && mid_out < 0.8,
        "expected smooth mid fade-out reveal, got {mid_out}"
    );
    assert!(!ctrl.step_card_send(Duration::from_millis(120)));
    assert_eq!(w.get_card_send_reveal(), 0.0);
    ctrl.set_reduced_motion(true);

    // Dropping on the category moves the item there and pulses the pill; repeating is a no-op.
    ctrl.drop_card_on_tab(&item.id, &first_cat);
    let moved = store.get(&item.id).expect("item");
    assert_eq!(moved.category, Some(CategoryId(first_cat.clone())));
    assert_eq!(w.get_pulse_tab().as_str(), first_cat);
    ctrl.drop_card_on_tab(&item.id, &first_cat);
    assert_eq!(
        store.get(&item.id).expect("item").category,
        Some(CategoryId(first_cat.clone()))
    );

    // Favorites stars the item, and a second drop does not unstar it.
    ctrl.drop_card_on_tab(&item.id, "favorites");
    assert!(store.get(&item.id).expect("item").favorite);
    ctrl.drop_card_on_tab(&item.id, "favorites");
    assert!(
        store.get(&item.id).expect("item").favorite,
        "drop never toggles off"
    );

    // Views are never drop targets.
    for view in ["history", "all", "quick-send"] {
        ctrl.drop_card_on_tab(&item.id, view);
    }
    let after = store.get(&item.id).expect("item");
    assert_eq!(after.category, Some(CategoryId(first_cat)));
    assert!(after.favorite);

    // The pulse clears itself once the event loop runs its timers.
    let quit = Timer::default();
    quit.start(TimerMode::SingleShot, Duration::from_millis(400), || {
        let _ = slint::quit_event_loop();
    });
    slint::run_event_loop_until_quit().expect("run Win32 event loop");
    assert_eq!(w.get_pulse_tab().as_str(), "", "pulse is brief");
    surface.release_buffer();
}
