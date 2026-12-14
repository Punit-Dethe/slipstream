//! Multi-select copy (S11) and the in-shelf drag-to-send box (S12) against the real Slint layout
//! on the native Win32 platform.

#![cfg(windows)]

use std::{rc::Rc, sync::Arc};

use cloudwind_platform::ShelfWindowHandle;
use cloudwind_shelf_core::{
    fake::{FakeCall, FakeShelfApi},
    ItemId, Lane, LibraryFilter, LibraryTab, NewItem, Origin, ShelfApi,
};
use cloudwind_shelf_ui::{
    slint::{ComponentHandle, LogicalSize, Model},
    tab_drop::CARD_SEND_TARGET,
    windows::{select_notch_backend, NotchSurface},
    ShelfController, ShelfWindow,
};

const NOW: u64 = 1_800_000_000;

fn setup() -> (Arc<FakeShelfApi>, ShelfController, Rc<NotchSurface>) {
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
    (api, ctrl, surface)
}

fn card_id(ctrl: &ShelfController, index: usize) -> ItemId {
    let cards = ctrl.window().get_visible_cards();
    let card = cards
        .iter()
        .find(|c| c.model_index as usize == index)
        .expect("card is materialized");
    ItemId(card.id.to_string())
}

fn click(ctrl: &ShelfController, index: usize, ctrl_key: bool, shift: bool) {
    let id = card_id(ctrl, index);
    ctrl.window()
        .invoke_card_clicked(id.0.into(), index as i32, ctrl_key, shift);
}

fn orders(ctrl: &ShelfController) -> Vec<i32> {
    let mut cards: Vec<_> = ctrl.window().get_visible_cards().iter().collect();
    cards.sort_by_key(|c| c.model_index);
    cards.iter().take(6).map(|c| c.select_order).collect()
}

#[test]
fn multi_select_copy_and_drag_to_send() {
    let (api, ctrl, surface) = setup();
    let w = ctrl.window();
    assert!(w.get_total_card_count() >= 6, "seed data fills the row");

    // A plain click selects just that card: no preview, no order badge for a single card.
    click(&ctrl, 2, false, false);
    assert!(!ctrl.preview_open(), "a click never opens the preview");
    assert_eq!(w.get_selected_count(), 1);
    assert_eq!(w.get_focused_card_index(), 2);
    assert_eq!(orders(&ctrl), [0; 6]);
    w.invoke_clear_selection_clicked();
    assert_eq!(w.get_selected_count(), 0);

    // The first Ctrl+click selects and copies just that card.
    click(&ctrl, 4, true, false);
    assert_eq!(w.get_selected_count(), 1);
    assert_eq!(orders(&ctrl), [0; 6]);
    w.invoke_key_enter();
    assert_eq!(api.calls().last(), Some(&FakeCall::CopyToClipboard(card_id(&ctrl, 4))));

    // Badges follow on-screen order, regardless of click order.
    click(&ctrl, 0, true, false);
    assert_eq!(w.get_selected_count(), 2);
    assert_eq!(orders(&ctrl), [1, 0, 0, 0, 2, 0]);
    let expected = vec![card_id(&ctrl, 0), card_id(&ctrl, 4)];

    // Enter copies them all as one entry, in that order.
    w.invoke_key_enter();
    assert_eq!(
        api.calls().last(),
        Some(&FakeCall::CopyItemsToClipboard(expected.clone()))
    );

    // Dragging a selected card carries the whole selection; the send box takes the side
    // farther from the card (card at the left edge -> box on the right).
    let first = card_id(&ctrl, 0);
    ctrl.set_dragged_card_for_test(Some(&first));
    assert_eq!(ctrl.dragged_items(), expected);
    assert!(!w.get_card_send_at_start(), "left card -> box on the right");
    surface.present(w.window()).expect("present");

    // Find the box by sweeping the card row and drop there: it sends the selection.
    let row_y = w.get_tab_row_y() + w.get_tab_row_height() + 20.0 + w.get_card_height() / 2.0;
    let width = w.get_shelf_canvas_width();
    let hit = (0..width as i32)
        .rev()
        .map(|x| x as f32)
        .find(|&x| ctrl.card_drop_tab_at(x, row_y).as_deref() == Some(CARD_SEND_TARGET))
        .expect("the send box is a drop target on the right");
    assert!(hit > width / 2.0);
    assert!(ctrl.card_drag_over(hit, row_y), "hovering the box highlights it");
    assert_eq!(w.get_card_drop_tab().as_str(), CARD_SEND_TARGET);
    ctrl.drop_cards_on_target(&ctrl.dragged_items(), CARD_SEND_TARGET);
    assert!(
        api.calls()
            .iter()
            .any(|c| matches!(c, FakeCall::Send(_, ids) if *ids == expected)),
        "dropping on the box sends the dragged cards: {:?}",
        api.calls()
    );
    ctrl.set_dragged_card_for_test(None);
    assert!(ctrl.dragged_items().is_empty());

    // A card past the middle of the visible row puts the box on the left.
    let visible = (w.get_card_viewport_extent() / w.get_card_stride()).floor() as usize;
    assert!(visible >= 2);
    let right = card_id(&ctrl, visible - 1);
    ctrl.set_dragged_card_for_test(Some(&right));
    assert_eq!(ctrl.dragged_items(), vec![right.clone()], "unselected card drags alone");
    assert!(w.get_card_send_at_start(), "right card -> box on the left");
    ctrl.set_dragged_card_for_test(None);

    // The selection clears with the × / first Esc; a plain click replaces it with one card.
    click(&ctrl, 1, true, false);
    assert!(w.get_selected_count() > 1);
    w.invoke_clear_selection_clicked();
    assert_eq!(w.get_selected_count(), 0);
    click(&ctrl, 1, false, true);
    assert_eq!(w.get_selected_count(), 1);
    assert_eq!(orders(&ctrl), [0; 6]);
    click(&ctrl, 3, false, true);
    assert_eq!(orders(&ctrl), [0, 1, 2, 3, 0, 0]);
    click(&ctrl, 5, false, false);
    assert_eq!(w.get_selected_count(), 1);
    assert_eq!(orders(&ctrl), [0; 6]);

    // Ctrl+1..9 still copies a single card.
    w.invoke_key_pick(0);
    assert_eq!(
        api.calls().last(),
        Some(&FakeCall::CopyToClipboard(card_id(&ctrl, 0)))
    );
    click(&ctrl, 1, true, false);
    click(&ctrl, 2, true, false);
    w.invoke_focus_cards();
    w.window().dispatch_event(cloudwind_shelf_ui::slint::platform::WindowEvent::KeyPressed {
        text: cloudwind_shelf_ui::slint::platform::Key::Escape.into(),
    });
    assert_eq!(w.get_selected_count(), 0);
    click(&ctrl, 1, true, false);
    let tabs_before_hide = w.get_tabs().row_count();
    ctrl.suspend();
    ctrl.resume();
    assert_eq!(w.get_selected_count(), 0);

    assert_eq!(w.get_tabs().row_count(), tabs_before_hide, "pills rebind on reopen");

    // Select and drag a range larger than the store page.
    let store = api.store();
    for i in 0..100 {
        store.insert(NewItem::from_text(
            Lane::Clipboard, format!("range item {i}"), Origin::pc(None), NOW + i + 1,
        )).unwrap();
    }
    ctrl.refresh();
    ctrl.select_indices(&[0]);
    w.invoke_visible_range_changed(70, 6);
    click(&ctrl, 70, false, true);
    assert_eq!(w.get_selected_count(), 71);
    let picked = card_id(&ctrl, 70);
    let selected = store.try_list_cards(&LibraryFilter {
        tab: LibraryTab::History, search: String::new(), kind: None, ..Default::default()
    }).unwrap().into_iter().take(71).map(|item| item.id).collect::<Vec<_>>();
    ctrl.set_dragged_card_for_test(Some(&picked));
    assert_eq!(ctrl.dragged_items(), selected);
    ctrl.set_dragged_card_for_test(None);

    // Alt+Enter ("Paste, Keep Shelf Open") vs plain Enter ("Paste & Close"):
    let picks: Rc<std::cell::RefCell<Vec<(bool, bool)>>> = Rc::default();
    {
        let picks = Rc::clone(&picks);
        let weak = w.as_weak();
        w.on_item_picked(move || {
            let ui = weak.upgrade().unwrap();
            picks
                .borrow_mut()
                .push((ui.get_pick_from_keyboard(), ui.get_pick_keep_open()));
            ui.set_pick_from_keyboard(false);
            ui.set_pick_keep_open(false);
        });
    }
    w.invoke_clear_selection_clicked();
    w.invoke_visible_range_changed(0, 6);
    w.invoke_key_jump(false);
    w.invoke_focus_cards();

    // Plain Enter: keyboard pick, close shelf (`pick_keep_open == false`).
    w.invoke_key_enter();
    assert_eq!(*picks.borrow(), vec![(true, false)]);
    assert_eq!(
        api.calls().last(),
        Some(&FakeCall::CopyToClipboard(card_id(&ctrl, 0)))
    );

    // Alt+Enter callback: keyboard pick, keep shelf open (`pick_keep_open == true`).
    w.invoke_key_enter_keep_open();
    assert_eq!(*picks.borrow(), vec![(true, false), (true, true)]);
    assert_eq!(
        api.calls().last(),
        Some(&FakeCall::CopyToClipboard(card_id(&ctrl, 0)))
    );

    // Real Slint Alt+Return key event routes to keep-open as well.
    use cloudwind_shelf_ui::slint::platform::{Key, WindowEvent};
    w.invoke_focus_cards();
    w.window().dispatch_event(WindowEvent::KeyPressed {
        text: Key::Alt.into(),
    });
    w.window().dispatch_event(WindowEvent::KeyPressed {
        text: Key::Return.into(),
    });
    w.window().dispatch_event(WindowEvent::KeyReleased {
        text: Key::Return.into(),
    });
    w.window().dispatch_event(WindowEvent::KeyReleased {
        text: Key::Alt.into(),
    });
    assert_eq!(
        *picks.borrow(),
        vec![(true, false), (true, true), (true, true)]
    );

    // Mouse copy keeps both keyboard and keep-open false.
    let first_id = card_id(&ctrl, 0);
    w.invoke_card_copy(first_id.0.into());
    assert_eq!(
        *picks.borrow(),
        vec![(true, false), (true, true), (true, true), (false, false)]
    );
}
