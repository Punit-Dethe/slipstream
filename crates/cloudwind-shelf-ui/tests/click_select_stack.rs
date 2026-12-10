//! Owner decisions of 2026-12-08: a click selects (no preview), the eye icon and Space preview,
//! arrows move the single selection, empty space clears it, right-click acts on the selection,
//! and Alt+S queues the selection and arms the Paste Stack (also while typing in search).

#![cfg(windows)]

use std::{cell::Cell, rc::Rc, sync::Arc};

use cloudwind_platform::ShelfWindowHandle;
use cloudwind_shelf_core::{
    fake::{FakeCall, FakeShelfApi},
    CollectPaste, ItemId, Lane, NewItem, Origin, SecretKind, ShelfApi,
};
use cloudwind_shelf_ui::{
    slint::{
        platform::{Key, PointerEventButton, WindowEvent},
        ComponentHandle, LogicalPosition, LogicalSize, Model, SharedString,
    },
    windows::{select_notch_backend, NotchSurface},
    ShelfController, ShelfMode, ShelfWindow, UiShelfMode,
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

    // Alt+S queues the selection in on-screen order and transitions the shelf in place into
    // compact Stack mode (hiding search/tab rows and showing ONLY the 2 selected cards in order).
    let normal_card_w = w.get_card_width();
    let normal_card_h = w.get_card_height();
    let normal_shelf_h = w.get_shelf_height();
    let selected_first = card_id(&ctrl, 0);
    let selected_second = card_id(&ctrl, 2);
    w.invoke_focus_cards();
    click(&ctrl, 2, true, false);
    click(&ctrl, 0, true, false);
    chord(&w, &[Key::Alt], "s");
    assert_eq!(w.get_mode(), UiShelfMode::Stack);
    assert!(!w.get_search_row_visible(), "search row hides in stack mode");
    assert!(!w.get_tab_row_visible(), "collections/favorites row hides in stack mode");
    assert_eq!(w.get_card_width(), normal_card_w, "card width unchanged in stack mode");
    assert_eq!(w.get_card_height(), normal_card_h, "card height unchanged in stack mode");
    assert!(w.get_shelf_height() < normal_shelf_h, "stack shelf height is more compact");
    assert_eq!(w.get_stack_count(), 2);
    assert!(w.get_stack_armed());
    assert_eq!(w.get_total_card_count(), 2, "unselected cards disappear in stack mode");
    assert_eq!(card_id(&ctrl, 0), selected_first);
    assert_eq!(card_id(&ctrl, 1), selected_second);
    assert_eq!(stack_orders(&ctrl), [1, 2]);
    assert_eq!(api.calls().last(), Some(&FakeCall::CopyToClipboard(selected_first)));

    // Pause leaves stack mode (returning to normal shelf) while keeping the 2 queued items; × clears.
    w.invoke_stack_disarm();
    assert_eq!(w.get_mode(), UiShelfMode::Normal);
    assert!(w.get_search_row_visible() && w.get_tab_row_visible());
    assert!(!w.get_stack_armed());
    assert_eq!(w.get_stack_count(), 2);
    assert_eq!(stack_orders(&ctrl), [1, 0, 2, 0]);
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

    // Reset search/stack for Ctrl+1..9, macOS Cmd mapping, menu Copy, and double-click checks.
    w.invoke_stack_clear();
    w.set_search_query("".into());
    w.invoke_search_changed("".into());
    w.invoke_focus_cards();

    // Ctrl+1..9 badges are hidden by default even when keyboard-active is true, and show only
    // while Ctrl is held — completely decoupled from keyboard-active and search focus.
    assert!(w.get_pick_hints_require_modifier());
    assert!(!w.get_show_pick_hints(), "badges hidden at rest by default");
    w.set_keyboard_active(false);
    w.window().dispatch_event(WindowEvent::KeyPressed { text: Key::Control.into() });
    assert!(w.get_show_pick_hints(), "holding Ctrl shows badges even with keyboard_active=false");
    w.window().dispatch_event(WindowEvent::KeyReleased { text: Key::Control.into() });
    assert!(!w.get_show_pick_hints(), "releasing Ctrl hides badges");

    // OS-tracked modifier (used during drag-in / unfocused shelf) drives badges directly.
    w.set_os_pick_modifier_tracked(true);
    w.set_os_pick_modifier_held(true);
    assert!(w.get_show_pick_hints(), "OS-polled Ctrl shows badges during drag/unfocused shelf");
    w.set_os_pick_modifier_held(false);
    assert!(!w.get_show_pick_hints());
    w.set_os_pick_modifier_tracked(false);

    // Flipping the single flag reverts to always-shown badges.
    w.set_pick_hints_require_modifier(false);
    assert!(w.get_show_pick_hints(), "single flag restores always-visible badges");
    w.set_pick_hints_require_modifier(true);

    // Ctrl+2 picks the second visible card even while typing in search and even when
    // keyboard_active is false.
    w.invoke_focus_search();
    chord(&w, &[Key::Control], "2");
    assert_eq!(api.calls().last(), Some(&FakeCall::CopyToClipboard(card_id(&ctrl, 1))));
    assert_eq!(w.get_search_query().as_str(), "", "Ctrl+2 must not type into search");

    // macOS mode: Slint reports Cmd as Key::Control (modifiers.control) and Ctrl as Key::Meta
    // (modifiers.meta). Cmd+1..9 and Cmd+N must trigger on Control, never on Meta.
    w.set_mac_keys(true);
    w.invoke_focus_cards();
    let calls_before_meta = api.calls().len();
    chord(&w, &[Key::Meta], "1");
    assert_eq!(api.calls().len(), calls_before_meta, "macOS Ctrl (Key::Meta)+1 must not pick");
    chord(&w, &[Key::Control], "1");
    assert_eq!(
        api.calls().last(),
        Some(&FakeCall::CopyToClipboard(card_id(&ctrl, 0))),
        "macOS Cmd (Key::Control)+1 must pick card 0"
    );
    chord(&w, &[Key::Meta], "n");
    assert!(!w.get_preview().editing, "macOS Ctrl (Key::Meta)+N must not open new clip");
    chord(&w, &[Key::Control], "n");
    assert!(w.get_preview().editing && w.get_preview().edit_is_new, "macOS Cmd (Key::Control)+N opens new clip");
    w.invoke_request_preview_edit_cancel();
    w.set_mac_keys(false);

    // Rapid Ctrl+click toggles multi-select and must NEVER trigger double-click copy.
    ctrl.set_card_double_click_interval(std::time::Duration::from_secs(5));
    let calls_before_ctrl = api.calls().len();
    click(&ctrl, 1, true, false);
    click(&ctrl, 1, true, false);
    assert_eq!(api.calls().len(), calls_before_ctrl, "rapid Ctrl+click must not double-click copy");

    click(&ctrl, 2, false, false);
    click(&ctrl, 2, false, true);
    assert_eq!(api.calls().len(), calls_before_ctrl, "changing Shift between clicks must not copy");
    w.invoke_clear_selection_clicked();

    // Plain double-click selects on click 1 and copies via Enter path on click 2 (no preview).
    let calls_before_dbl = api.calls().len();
    click(&ctrl, 2, false, false);
    assert_eq!(api.calls().len(), calls_before_dbl, "first click only selects");
    assert!(!ctrl.preview_open());
    click(&ctrl, 2, false, false);
    assert_eq!(api.calls().last(), Some(&FakeCall::CopyToClipboard(card_id(&ctrl, 2))));
    assert!(!ctrl.preview_open(), "double-click never opens preview");
    assert_eq!(w.get_copied_card_id().as_str(), card_id(&ctrl, 2).0.as_str());

    // Right-click menu Copy works for both single card and multi-selection.
    w.invoke_clear_selection_clicked();
    w.invoke_menu_copy(card_id(&ctrl, 0).0.into());
    assert_eq!(api.calls().last(), Some(&FakeCall::CopyToClipboard(card_id(&ctrl, 0))));
    click(&ctrl, 0, true, false);
    click(&ctrl, 2, true, false);
    w.invoke_menu_copy(card_id(&ctrl, 2).0.into());
    assert_eq!(
        api.calls().last(),
        Some(&FakeCall::CopyItemsToClipboard(vec![card_id(&ctrl, 0), card_id(&ctrl, 2)]))
    );

    // Ctrl+E opens focused/selected item in the preview editor; Ctrl+R opens rename mode with the
    // title field focused. Both also work while search has focus (and leave search untouched).
    let mut editable_new = NewItem::from_text(
        Lane::Clipboard,
        "Editable text clip body line 1\nLine 2 with extra details so it opens in preview\nLine 3\nLine 4",
        Origin::pc(None),
        NOW + 5,
    );
    editable_new.custom_title = Some("Editable clip".to_owned());
    let editable = api.store().insert(editable_new).expect("insert editable text");
    ctrl.refresh();
    w.invoke_clear_selection_clicked();
    ctrl.set_card_double_click_interval(std::time::Duration::ZERO);
    click(&ctrl, 0, false, false);
    assert_eq!(card_id(&ctrl, 0), editable.id);
    w.invoke_focus_cards();
    chord(&w, &[Key::Control], "e");
    assert!(w.get_preview().editing, "Ctrl+E opens preview editor");
    assert_eq!(w.get_preview().id.as_str(), editable.id.0.as_str());
    assert!(w.get_preview().edit_body_editable);
    assert!(!w.get_preview_edit_focus_title(), "Ctrl+E focuses body for editable clip");
    w.invoke_request_preview_edit_cancel();
    assert!(!w.get_preview().editing);

    // Ctrl+R while search has focus opens rename mode with title focused and types nothing into search.
    w.invoke_focus_search();
    chord(&w, &[Key::Control], "r");
    assert!(w.get_preview().editing, "Ctrl+R works while search has focus");
    assert_eq!(w.get_preview().id.as_str(), editable.id.0.as_str());
    assert!(w.get_preview_edit_focus_title(), "Ctrl+R focuses title field");
    assert_eq!(w.get_search_query().as_str(), "", "Ctrl+R types nothing into search");
    w.invoke_request_preview_edit_cancel();

    // Ctrl+E while search has focus also works and types nothing into search.
    w.invoke_focus_search();
    chord(&w, &[Key::Control], "e");
    assert!(w.get_preview().editing, "Ctrl+E works while search has focus");
    assert!(!w.get_preview_edit_focus_title());
    assert_eq!(w.get_search_query().as_str(), "", "Ctrl+E types nothing into search");
    w.invoke_request_preview_edit_cancel();

    // macOS mode: Cmd+E / Cmd+R route through Slint's Key::Control (never Key::Meta).
    w.set_mac_keys(true);
    w.invoke_focus_cards();
    chord(&w, &[Key::Meta], "e");
    assert!(!w.get_preview().editing, "macOS Ctrl (Key::Meta)+E must not open editor");
    chord(&w, &[Key::Meta], "r");
    assert!(!w.get_preview().editing, "macOS Ctrl (Key::Meta)+R must not open rename");
    w.invoke_focus_search();
    chord(&w, &[Key::Control], "r");
    assert!(w.get_preview().editing && w.get_preview_edit_focus_title(), "macOS Cmd+R opens rename");
    assert_eq!(w.get_search_query().as_str(), "", "macOS Cmd+R types nothing into search");
    w.invoke_request_preview_edit_cancel();
    w.set_mac_keys(false);

    // Clicking the title in preview view mode enters rename mode with title focused.
    w.invoke_card_preview_clicked(editable.id.0.as_str().into(), 0);
    assert!(ctrl.preview_open() && !w.get_preview().editing);
    w.invoke_preview_edit(true);
    assert!(w.get_preview().editing && w.get_preview_edit_focus_title());
    w.invoke_request_preview_edit_cancel();
    w.invoke_preview_close();

    // Ctrl+R keeps the value hidden, while Ctrl+E waits for authentication before showing it.
    let fake_value = "sk-test-XXXX-FAKE";
    let mut secret_new = NewItem::from_text(Lane::Clipboard, fake_value, Origin::pc(None), NOW + 10);
    secret_new.secret_concealed = true;
    secret_new.secret_kind = Some(SecretKind::ApiKey);
    let secret = api.store().insert(secret_new).expect("insert secret");
    ctrl.refresh();
    click(&ctrl, 0, false, false);
    assert_eq!(card_id(&ctrl, 0), secret.id);
    w.invoke_focus_search();
    let calls_before_secret_edit = api.calls().len();
    chord(&w, &[Key::Control], "r");
    assert!(w.get_preview().editing, "Ctrl+R opens title-only rename on concealed secret");
    assert_eq!(w.get_preview().id.as_str(), secret.id.0.as_str());
    assert!(!w.get_preview().edit_body_editable, "secret value stays non-editable");
    assert_eq!(w.get_preview_edit_body().as_str(), "", "secret value never enters editor");
    assert!(w.get_preview_edit_focus_title(), "title field is focused for secret");
    assert_eq!(api.calls().len(), calls_before_secret_edit, "no secret copy/auth triggered");
    w.invoke_request_preview_edit_cancel();

    w.invoke_focus_search();
    chord(&w, &[Key::Control], "e");
    assert!(w.get_secret_auth_in_flight());
    assert!(!w.get_preview().editing);
    w.invoke_card_secret_reveal_finished(secret.id.0.as_str().into(), fake_value.into(), "".into());
    assert!(w.get_preview().editing && w.get_preview().edit_body_editable);
    assert_eq!(w.get_preview_edit_body().as_str(), fake_value);
    w.invoke_preview_edit_cancel();
    assert_eq!(w.get_preview_edit_body().as_str(), "");

    w.invoke_stack_clear();
    w.invoke_stack_create(secret.id.0.as_str().into());
    assert_eq!(w.get_mode(), UiShelfMode::Stack, "Create stack transitions to compact Stack mode");
    assert_eq!(w.get_stack_count(), 1, "concealed card can be queued from its menu");
    assert_eq!(w.get_total_card_count(), 1);
    let queued_secret = w.get_visible_cards().row_data(0).unwrap();
    assert!(queued_secret.secret_concealed, "concealed secret stays masked in stack card row");
    assert_eq!(queued_secret.body_text.as_str(), "");

    // Live Paste Stack: single-card exit animation on confirmed paste, no dequeue on ignored paste,
    // and collecting from empty with incoming copies arriving in order.
    let item_a = api
        .store()
        .insert(NewItem::from_text(Lane::Clipboard, "Stack item A", Origin::pc(None), NOW + 20))
        .unwrap();
    let item_b = api
        .store()
        .insert(NewItem::from_text(Lane::Clipboard, "Stack item B", Origin::pc(None), NOW + 21))
        .unwrap();
    w.invoke_stack_clear();
    assert_eq!(w.get_mode(), UiShelfMode::Normal);

    // Collect from empty: compact Stack Shelf with concise empty hint & fallback note support.
    let shared_stack = ctrl.paste_stack();
    shared_stack.lock().unwrap().start_collecting();
    ctrl.set_stack_status(false, "Pasting won’t advance the stack on this system");
    ctrl.set_mode(ShelfMode::Stack);
    assert_eq!(w.get_mode(), UiShelfMode::Stack);
    assert_eq!(w.get_total_card_count(), 0);
    assert!(!w.get_stack_can_advance());
    assert!(w.get_shelf_width() >= 300.0);

    // Incoming copies append as full-size cards in arrival order and widen the stack viewport.
    ctrl.set_stack_status(true, "");
    shared_stack.lock().unwrap().on_copied(&[item_a.id.clone()]);
    ctrl.sync_paste_stack();
    assert_eq!(w.get_total_card_count(), 1);
    let w_one = w.get_shelf_width();
    shared_stack.lock().unwrap().on_copied(&[item_b.id.clone()]);
    ctrl.sync_paste_stack();
    assert_eq!(w.get_total_card_count(), 2);
    assert_eq!(card_id(&ctrl, 0), item_a.id);
    assert_eq!(card_id(&ctrl, 1), item_b.id);
    assert!(w.get_shelf_width() > w_one, "adding a second card widens the stack row");

    // Confirmed paste (with animations enabled) exits card 0 visibly one at a time before shifting.
    ctrl.set_reduced_motion(false);
    let outcome = shared_stack.lock().unwrap().on_collect_paste();
    assert_eq!(outcome, CollectPaste::Next(item_b.id.clone()));
    ctrl.notify_stack_item_pasted(&item_a.id, false, None);
    assert!(w.get_stack_exit_active(), "pasted card enters visible exit state");
    assert_eq!(w.get_exiting_stack_item().as_str(), item_a.id.0.as_str());
    assert_eq!(w.get_total_card_count(), 2, "exiting card stays briefly while fading out");
    ctrl.step_stack_exit_for_test();
    assert!(!w.get_stack_exit_active());
    assert_eq!(w.get_total_card_count(), 1);
    assert_eq!(card_id(&ctrl, 0), item_b.id);
    assert_eq!(w.get_shelf_width(), w_one, "viewport shrinks smoothly after card exits");

    // Final paste finishes stack and invokes completion callback once the last card exits.
    let finished_flag = Rc::new(Cell::new(false));
    let outcome = shared_stack.lock().unwrap().on_collect_paste();
    assert_eq!(outcome, CollectPaste::Finished);
    {
        let flag = Rc::clone(&finished_flag);
        ctrl.notify_stack_item_pasted(
            &item_b.id,
            true,
            Some(Box::new(move || flag.set(true))),
        );
    }
    assert!(w.get_stack_exit_active());
    assert!(!finished_flag.get(), "waits for final card exit animation");
    ctrl.step_stack_exit_for_test();
    assert!(finished_flag.get(), "completion fires when final card exits");
    assert_eq!(w.get_total_card_count(), 0);

    // Pure Paste parity controls: remove-from-stack never deletes from History, Reverse flips
    // order, Move reorders, Plain text toggles, and Paste All copies all remaining items & exits.
    let item_c = api
        .store()
        .insert(NewItem::from_text(
            Lane::Clipboard,
            "stack parity c",
            Origin::pc(None),
            NOW + 30,
        ))
        .unwrap();
    {
        let mut st = shared_stack.lock().unwrap();
        st.enqueue(item_a.id.clone());
        st.enqueue(item_b.id.clone());
        st.enqueue(item_c.id.clone());
        st.start_collecting();
    }
    ctrl.set_reduced_motion(true);
    ctrl.set_mode(cloudwind_shelf_ui::ShelfMode::Stack);
    assert_eq!(w.get_stack_count(), 3);
    assert_eq!(card_id(&ctrl, 0), item_a.id);
    assert_eq!(card_id(&ctrl, 2), item_c.id);

    // Reverse order flips [a, b, c] -> [c, b, a].
    w.invoke_stack_reverse();
    assert_eq!(card_id(&ctrl, 0), item_c.id);
    assert_eq!(card_id(&ctrl, 1), item_b.id);
    assert_eq!(card_id(&ctrl, 2), item_a.id);

    // Drag-reorder moves index 2 (a) to index 0 -> [a, c, b].
    w.invoke_stack_move(2, 0);
    assert_eq!(card_id(&ctrl, 0), item_a.id);
    assert_eq!(card_id(&ctrl, 1), item_c.id);
    assert_eq!(card_id(&ctrl, 2), item_b.id);

    // Hover remove inside Stack mode removes ONLY from the Stack — History keeps the item.
    w.invoke_card_delete(item_c.id.0.clone().into());
    assert!(!ctrl.undo_pending(), "removing from stack must not soft-delete from History");
    assert!(api.store().get(&item_c.id).is_some(), "item stays in History");
    assert_eq!(w.get_stack_count(), 2);
    assert_eq!(card_id(&ctrl, 0), item_a.id);
    assert_eq!(card_id(&ctrl, 1), item_b.id);

    // Plain-text toggle updates the UI property.
    assert!(!w.get_stack_plain_text());
    w.invoke_stack_toggle_plain_text();
    assert!(w.get_stack_plain_text());

    // "+ Add" expands back into the Normal shelf while keeping the live stack intact so the
    // user can pick more history items and append them.
    w.invoke_stack_open_shelf();
    assert_eq!(w.get_mode(), UiShelfMode::Normal);
    assert_eq!(w.get_stack_count(), 2);
    assert!(w.get_stack_armed());

    // Close & clear empties the stack and resets plain-text mode.
    w.invoke_stack_clear();
    assert_eq!(w.get_stack_count(), 0);
    assert!(!w.get_stack_armed());
    assert!(!w.get_stack_plain_text());
}
