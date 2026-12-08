use std::{rc::Rc, sync::Arc, time::Instant};

use cloudwind_shelf_core::{
    fake::{FakeCall, FakeShelfApi, FakeStore},
    Category, ItemId, ItemStore, Lane, NewItem, Origin, Payload, ShelfApi, ShelfEdge, ShelfSize,
};
use cloudwind_shelf_ui::{
    slint::{
        self,
        platform::{
            software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
            Key, Platform, PointerEventButton, WindowAdapter, WindowEvent,
        },
        ComponentHandle, LogicalPosition, LogicalSize, Model,
    },
    status_notch_text, NotchAction, NotchEvent, ShelfController, ShelfWindow, StatusNotchScheduler,
    StatusNotice, ThemeMode,
};

struct Headless;

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer))
    }
}

fn setup_controller(now: u64) -> (ShelfController, Arc<FakeShelfApi>) {
    let _ = slint::platform::set_platform(Box::new(Headless));
    let store = Arc::new(FakeStore::new());
    store
        .upsert_category(Category {
            id: "work".into(),
            name: "Work".into(),
            position: 0,
            color: None,
        })
        .unwrap();
    store
        .upsert_category(Category {
            id: "insp".into(),
            name: "Inspiration".into(),
            position: 1,
            color: None,
        })
        .unwrap();
    store
        .insert(NewItem::from_text(
            Lane::Clipboard,
            "first clip body",
            Origin::pc(None),
            now - 10,
        ))
        .unwrap();
    store
        .insert(
            NewItem::from_text(Lane::Clipboard, "second clip body", Origin::pc(None), now - 5)
                .with_custom_title(Some("Prod SSH".into())),
        )
        .unwrap();
    store
        .insert(
            NewItem::from_file(
                Lane::QuickSend,
                "photo.png",
                4096,
                "image/png",
                None,
                Origin::device("Pixel 8"),
                now - 2,
            )
            .expiring_at(Some(now + 3600)),
        )
        .unwrap();

    let api = Arc::new(FakeShelfApi::with_store(store, Vec::new()));
    let ctrl = ShelfController::attach_deterministic(ShelfWindow::new().unwrap(), api.clone(), now);
    ctrl.set_reduced_motion(true);
    ctrl.set_position(ShelfEdge::Top, 1200.0, 720.0);
    let ui = ctrl.window();
    ui.window().set_size(LogicalSize::new(
        ui.get_shelf_canvas_width(),
        ui.get_shelf_canvas_height(),
    ));
    ui.window().show().unwrap();
    (ctrl, api)
}

#[test]
fn track4_alt_digits_removed_tab_and_search_jump_work_editor_and_paste_stack() {
    let now = 1_800_000_000;
    let (ctrl, api) = setup_controller(now);
    let ui = ctrl.window();
    ui.set_keyboard_active(true);
    ui.invoke_focus_cards();

    // 1. Alt+0..9 no longer switch collections.
    assert_eq!(ui.get_active_tab_id().as_str(), "history");
    ui.window().dispatch_event(WindowEvent::KeyPressed {
        text: Key::Alt.into(),
    });
    ui.window().dispatch_event(WindowEvent::KeyPressed {
        text: "1".into(),
    });
    ui.window().dispatch_event(WindowEvent::KeyReleased {
        text: "1".into(),
    });
    ui.window().dispatch_event(WindowEvent::KeyReleased {
        text: Key::Alt.into(),
    });
    assert_eq!(
        ui.get_active_tab_id().as_str(),
        "history",
        "Alt+1 must not switch collections"
    );

    // Tab / Shift+Tab cycling still works!
    ui.window().dispatch_event(WindowEvent::KeyPressed {
        text: Key::Tab.into(),
    });
    assert_eq!(ui.get_active_tab_id().as_str(), "work");
    ui.window().dispatch_event(WindowEvent::KeyPressed {
        text: Key::Backtab.into(),
    });
    assert_eq!(ui.get_active_tab_id().as_str(), "history");

    // Search-to-jump chip still works!
    ctrl.set_search("ins");
    assert_eq!(ui.get_search_jump_id().as_str(), "insp");
    ui.window().dispatch_event(WindowEvent::KeyPressed {
        text: Key::Tab.into(),
    });
    assert_eq!(ui.get_active_tab_id().as_str(), "insp");

    // 2. Preview panel editor: New clip into active collection ("insp"), then Edit clip & Rename.
    ui.invoke_open_new_clip();
    assert!(ui.get_preview().active);
    assert!(ui.get_preview().editing);
    assert!(ui.get_preview().edit_is_new);
    assert!(ui.get_preview().edit_body_editable);
    ui.invoke_preview_edit_save("API Key Hint".into(), "sk-test-12345".into());
    assert!(!ui.get_preview().editing);
    assert!(!ctrl.preview_open());
    assert_eq!(ui.get_visible_cards().row_count(), 1);
    let created = ui.get_visible_cards().row_data(0).unwrap();
    assert_eq!(created.custom_title.as_str(), "API Key Hint");
    assert_eq!(created.body_text.as_str(), "sk-test-12345");

    // Edit the created clip's title & body inside the preview panel
    ui.invoke_open_edit_clip(created.id.clone());
    assert!(ui.get_preview().editing);
    assert!(!ui.get_preview().edit_is_new);
    assert!(ui.get_preview().edit_body_editable);
    assert_eq!(ui.get_preview_edit_title().as_str(), "API Key Hint");
    assert_eq!(ui.get_preview_edit_body().as_str(), "sk-test-12345");
    ui.invoke_preview_edit_save("Updated Title".into(), "sk-prod-99999".into());
    assert!(!ui.get_preview().editing);
    let edited = api.store().get(&ItemId(created.id.to_string())).unwrap();
    assert_eq!(edited.custom_title.as_deref(), Some("Updated Title"));
    assert_eq!(edited.payload, Payload::Text("sk-prod-99999".into()));

    // Esc cancels a clean new clip immediately, and asks confirmation only when dirty.
    ui.invoke_open_new_clip();
    assert!(ui.get_preview().editing);
    ui.invoke_request_preview_edit_cancel();
    assert!(!ui.get_preview().editing);

    ui.invoke_open_new_clip();
    assert!(ui.get_preview().editing);
    ui.set_preview_edit_body("unsaved draft".into());
    ui.invoke_request_preview_edit_cancel();
    assert!(ui.get_preview().editing, "dirty editor asks confirmation before discarding");
    assert!(ui.get_preview_edit_confirm_discard());
    ui.invoke_request_preview_edit_cancel();
    assert!(!ui.get_preview().editing, "second cancel discards unsaved changes");

    // 3. Paste Stack UI: enqueue, numbered badges, clear, arm.
    ctrl.select_tab("history");
    assert!(ui.get_visible_cards().row_count() >= 2);
    let c0 = ui.get_visible_cards().row_data(0).unwrap();
    let c1 = ui.get_visible_cards().row_data(1).unwrap();
    assert_eq!(c0.custom_title.as_str(), "Prod SSH");

    ui.invoke_stack_toggle_card(c0.id.clone());
    ui.invoke_stack_toggle_card(c1.id.clone());
    assert_eq!(ui.get_stack_count(), 2);
    assert_eq!(ui.get_visible_cards().row_data(0).unwrap().stack_order, 1);
    assert_eq!(ui.get_visible_cards().row_data(1).unwrap().stack_order, 2);

    // Arming stages #1 onto clipboard
    ui.invoke_stack_arm();
    assert!(ui.get_stack_armed());
    assert!(matches!(
        api.calls().last(),
        Some(FakeCall::CopyToClipboard(id)) if id.0 == c0.id.as_str()
    ));

    // Clearing empties stack & badges
    ui.invoke_stack_clear();
    assert_eq!(ui.get_stack_count(), 0);
    assert!(!ui.get_stack_armed());
    assert_eq!(ui.get_visible_cards().row_data(0).unwrap().stack_order, 0);

    // 4. Quick Send card layout: Copy at top-left, Save to PC at top-right across all 5 size tiers
    //    and both Dark & Light modes.
    ctrl.select_tab("quick-send");
    assert_eq!(ui.get_visible_cards().row_count(), 1);
    let qs_card = ui.get_visible_cards().row_data(0).unwrap();
    assert!(qs_card.is_quick_send);
    assert!(qs_card.show_save_button);

    for theme in [ThemeMode::Dark, ThemeMode::Light] {
        ctrl.set_theme(theme);
        for tier in [
            ShelfSize::ExtraSmall,
            ShelfSize::Small,
            ShelfSize::Medium,
            ShelfSize::Large,
            ShelfSize::ExtraLarge,
        ] {
            ctrl.set_shelf_size(tier);
            ui.window().set_size(LogicalSize::new(
                ui.get_shelf_canvas_width(),
                ui.get_shelf_canvas_height(),
            ));
            slint::platform::update_timers_and_animations();
        }
    }

    // Verify Quick Send card hover bar restores Delete at top-left while keeping Save to PC
    // (top-right) with Eye (preview) right beside it, without overlapping other controls.
    ctrl.set_shelf_size(ShelfSize::Medium);
    ui.window().set_size(LogicalSize::new(
        ui.get_shelf_canvas_width(),
        ui.get_shelf_canvas_height(),
    ));
    let card_id = qs_card.id.to_string();
    ui.set_force_hover_card_id(qs_card.id.clone());
    slint::platform::update_timers_and_animations();

    // Compute card origin inside the top-mounted horizontal shelf:
    // canvas_w = shelf_canvas_width; shelf body is centered inside canvas with shelf_width,
    // padding-left 12px, chrome top 12 + 26 + 8 + 28 + 10 = 84px.
    let body_left = (ui.get_shelf_canvas_width() - ui.get_shelf_width()) / 2.0;
    let card_x = body_left + 12.0;
    let card_w = ui.get_card_width();
    let card_h = ui.get_card_height();
    let card_y = 84.0;

    // Clicking the card body selects it without copying or deleting.
    let calls_before = api.calls().len();
    let body_pt = LogicalPosition::new(card_x + card_w / 2.0, card_y + card_h / 2.0);
    ui.window().dispatch_event(WindowEvent::PointerMoved {
        position: body_pt,
    });
    ui.window().dispatch_event(WindowEvent::PointerPressed {
        position: body_pt,
        button: PointerEventButton::Left,
    });
    ui.window().dispatch_event(WindowEvent::PointerReleased {
        position: body_pt,
        button: PointerEventButton::Left,
    });
    assert_eq!(
        api.calls().len(),
        calls_before,
        "Single click on Quick Send card body must only select"
    );
    assert_eq!(ui.get_visible_cards().row_count(), 1);
    assert_eq!(ui.get_selected_count(), 1);

    // Top-left hit (6px + half button 15px = 21px) -> Delete with Undo, then Undo restores it.
    let delete_pt = LogicalPosition::new(card_x + 21.0, card_y + 21.0);
    ui.window().dispatch_event(WindowEvent::PointerMoved {
        position: delete_pt,
    });
    ui.window().dispatch_event(WindowEvent::PointerPressed {
        position: delete_pt,
        button: PointerEventButton::Left,
    });
    ui.window().dispatch_event(WindowEvent::PointerReleased {
        position: delete_pt,
        button: PointerEventButton::Left,
    });
    assert!(
        ctrl.undo_pending(),
        "Top-left Delete button on Quick Send card must soft-delete with Undo"
    );
    assert_eq!(ui.get_visible_cards().row_count(), 0);
    assert_eq!(ui.get_toast_kind().as_str(), "deleted");
    assert_eq!(ui.get_toast_action().as_str(), "Undo");
    assert!(
        api.store().get(&ItemId(card_id.clone())).is_some(),
        "Undo window must keep the Quick Send item in the store until committed"
    );
    ui.invoke_toast_action_clicked();
    assert!(!ctrl.undo_pending());
    assert_eq!(ui.get_visible_cards().row_count(), 1);
    ui.set_force_hover_card_id(qs_card.id.clone());
    slint::platform::update_timers_and_animations();

    // Eye button sits right beside Save (card_w - 6 - 30 - 2 - 15 = card_w - 53).
    let eye_pt = LogicalPosition::new(card_x + card_w - 53.0, card_y + 21.0);
    ui.window().dispatch_event(WindowEvent::PointerMoved {
        position: eye_pt,
    });
    ui.window().dispatch_event(WindowEvent::PointerPressed {
        position: eye_pt,
        button: PointerEventButton::Left,
    });
    ui.window().dispatch_event(WindowEvent::PointerReleased {
        position: eye_pt,
        button: PointerEventButton::Left,
    });
    assert!(
        ctrl.preview_open(),
        "Eye button beside Save on Quick Send card must open preview"
    );
    ctrl.close_preview();

    // Top-right hit (card_w - 6px - 15px) -> Save to PC
    let save_pt = LogicalPosition::new(card_x + card_w - 21.0, card_y + 21.0);
    let saved_id = Rc::new(std::cell::RefCell::new(None::<String>));
    let saved_capture = Rc::clone(&saved_id);
    ui.on_card_save(move |id| *saved_capture.borrow_mut() = Some(id.to_string()));
    ui.window().dispatch_event(WindowEvent::PointerMoved {
        position: save_pt,
    });
    ui.window().dispatch_event(WindowEvent::PointerPressed {
        position: save_pt,
        button: PointerEventButton::Left,
    });
    ui.window().dispatch_event(WindowEvent::PointerReleased {
        position: save_pt,
        button: PointerEventButton::Left,
    });
    assert_eq!(
        saved_id.borrow().as_deref(),
        Some(card_id.as_str()),
        "Top-right button on Quick Send card must trigger Save to PC"
    );

    // 5. StatusNotch text and in-place scheduler updates for Paste Stack.
    assert_eq!(
        status_notch_text(StatusNotice::PasteStackArmed(3), ""),
        ("Paste stack armed (3)".into(), "".into())
    );
    assert_eq!(
        status_notch_text(StatusNotice::PasteStackRemaining(2), ""),
        ("Paste stack:".into(), "2 left".into())
    );
    assert_eq!(
        status_notch_text(StatusNotice::PasteStackDone, ""),
        ("Paste stack done".into(), "".into())
    );
    assert_eq!(
        status_notch_text(StatusNotice::PasteStackDisarmed, ""),
        ("Paste stack disarmed".into(), "".into())
    );

    let mut sched = StatusNotchScheduler::new();
    let t0 = Instant::now();
    let a1 = sched.push(
        NotchEvent::Single {
            notice: StatusNotice::PasteStackArmed(3),
            device: String::new(),
            item: None,
        },
        t0,
        false,
    );
    assert!(matches!(a1, NotchAction::Open { .. }));
    let a2 = sched.push(
        NotchEvent::Single {
            notice: StatusNotice::PasteStackRemaining(2),
            device: String::new(),
            item: None,
        },
        t0,
        false,
    );
    assert!(matches!(a2, NotchAction::UpdateInPlace { .. }));
    let a3 = sched.push(
        NotchEvent::Single {
            notice: StatusNotice::PasteStackDone,
            device: String::new(),
            item: None,
        },
        t0,
        false,
    );
    assert!(matches!(a3, NotchAction::MorphInPlace { .. }));
}
