//! Owner decisions of 2026-12-08: a click selects (no preview), the eye icon and Space preview,
//! arrows move the single selection, empty space clears it, right-click acts on the selection,
//! and Alt+S queues the selection and arms the Paste Stack (also while typing in search).

#![cfg(windows)]

use std::{rc::Rc, sync::Arc};

use cloudwind_platform::ShelfWindowHandle;
use cloudwind_shelf_core::{
    fake::{FakeCall, FakeShelfApi},
    ItemId, ShelfApi,
};
use cloudwind_shelf_ui::{
    slint::{
        platform::{Key, PointerEventButton, WindowEvent},
        ComponentHandle, LogicalPosition, LogicalSize, Model, SharedString,
    },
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

fn key(w: &ShelfWindow, text: impl Into<SharedString>) {
    let text = text.into();
    w.window().dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
    w.window().dispatch_event(WindowEvent::KeyReleased { text });
}

fn chord(w: &ShelfWindow, modifiers: &[Key], text: &str) {
    for m in modifiers {
        w.window().dispatch_event(WindowEvent::KeyPressed { text: (*m).into() });
    }
    key(w, text);
    for m in modifiers.iter().rev() {
        w.window().dispatch_event(WindowEvent::KeyReleased { text: (*m).into() });
    }
}

fn stack_orders(ctrl: &ShelfController) -> Vec<i32> {
    let mut cards: Vec<_> = ctrl.window().get_visible_cards().iter().collect();
    cards.sort_by_key(|c| c.model_index);
    cards.iter().take(4).map(|c| c.stack_order).collect()
}

#[test]
fn click_selects_space_previews_alt_s_arms() {
    let (api, ctrl, _surface) = setup();
    let w = ctrl.window();
    w.set_keyboard_active(true);
    w.set_notch_reveal(1.0);
    assert!(w.get_total_card_count() >= 4, "seed data fills the row");
    w.invoke_focus_cards();

    // Arrow keys move focus and the single selection together.
    w.invoke_key_jump(false);
    assert_eq!(w.get_selected_count(), 1);
    key(&w, Key::RightArrow);
    assert_eq!(w.get_focused_card_index(), 1);
    assert_eq!(w.get_selected_count(), 1);
    assert!(w.get_visible_cards().iter().any(|c| c.model_index == 1 && c.selected));
    assert!(!w.get_visible_cards().iter().any(|c| c.model_index == 0 && c.selected));

    // A click selects only; the Copy N pill needs two cards, so no badge for one.
    click(&ctrl, 2, false, false);
    assert!(!ctrl.preview_open());
    assert_eq!(w.get_selected_count(), 1);
    assert!(w.get_visible_cards().iter().all(|c| c.select_order == 0));

    // Space previews the selected card; Space again closes it.
    w.invoke_focus_cards();
    key(&w, " ");
    assert!(ctrl.preview_open());
    assert_eq!(ctrl.preview_item(), Some(card_id(&ctrl, 2)));
    key(&w, " ");
    assert!(!ctrl.preview_open());

    // The eye icon previews that card without touching the selection.
    ctrl.preview_card(0);
    assert!(ctrl.preview_open());
    assert_eq!(ctrl.preview_item(), Some(card_id(&ctrl, 0)));
    assert_eq!(w.get_selected_count(), 1);
    ctrl.close_preview();

    // A real click on empty space beside the cards clears the selection.
    // Sweep across the end of card 0: card hits select one card, the gap between cards clears.
    let row_y = w.get_tab_row_y() + w.get_tab_row_height() + 20.0 + w.get_card_height() / 2.0;
    let start = w.get_card_width() / 2.0;
    let cleared = (0..(w.get_card_stride() as i32 + 40)).any(|dx| {
        let position = LogicalPosition::new(start + dx as f32, row_y);
        w.window().dispatch_event(WindowEvent::PointerPressed { position, button: PointerEventButton::Left });
        w.window().dispatch_event(WindowEvent::PointerReleased { position, button: PointerEventButton::Left });
        w.get_selected_count() == 0
    });
    assert!(cleared, "a click on empty space between cards clears the selection");

    // Right-click Delete on a card inside a multi-selection deletes all of it.
    let total = w.get_total_card_count();
    click(&ctrl, 0, true, false);
    click(&ctrl, 1, true, false);
    w.invoke_menu_delete(card_id(&ctrl, 1).0.into());
    assert_eq!(w.get_total_card_count(), total - 2);
    w.invoke_toast_action_clicked();
    assert_eq!(w.get_total_card_count(), total, "Undo brings both back");

    // Alt+S queues the selection in on-screen order and arms at once (Ctrl+click order 2, 0).
    w.invoke_focus_cards();
    click(&ctrl, 2, true, false);
    click(&ctrl, 0, true, false);
    chord(&w, &[Key::Alt], "s");
    assert_eq!(w.get_stack_count(), 2);
    assert!(w.get_stack_armed());
    assert_eq!(stack_orders(&ctrl), [1, 0, 2, 0]);
    assert_eq!(api.calls().last(), Some(&FakeCall::CopyToClipboard(card_id(&ctrl, 0))));

    // The Arm key pauses (the queue stays); × clears.
    w.invoke_stack_disarm();
    assert!(!w.get_stack_armed());
    assert_eq!(w.get_stack_count(), 2);
    w.invoke_stack_clear();
    assert_eq!(w.get_stack_count(), 0);

    // Alt+Shift+P is gone.
    click(&ctrl, 1, false, false);
    w.invoke_stack_toggle_card(card_id(&ctrl, 1).0.into());
    chord(&w, &[Key::Alt, Key::Shift], "P");
    assert!(!w.get_stack_armed(), "Alt+Shift+P no longer arms");
    w.invoke_stack_clear();

    // While typing in search: Alt+S arms with the focused card and types nothing; other
    // Alt+letter chords type nothing either.
    w.invoke_focus_search();
    key(&w, "a");
    assert_eq!(w.get_search_query().as_str(), "a");
    chord(&w, &[Key::Alt], "x");
    assert_eq!(w.get_search_query().as_str(), "a", "Alt+X types nothing");
    w.invoke_focus_search();
    chord(&w, &[Key::Alt], "s");
    assert_eq!(w.get_search_query().as_str(), "a", "Alt+S types nothing");
    assert_eq!(w.get_stack_count(), 1);
    assert!(w.get_stack_armed());
}
