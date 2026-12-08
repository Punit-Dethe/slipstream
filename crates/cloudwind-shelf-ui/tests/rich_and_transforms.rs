use std::{cell::Cell, rc::Rc, sync::Arc};

use cloudwind_shelf_core::{
    fake::{FakeCall, FakeShelfApi, FakeStore},
    ItemStore, Lane, NewItem, Origin, ShelfEdge, TransformKind,
};
use cloudwind_shelf_ui::{
    slint::{
        self,
        platform::{
            software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
            Key, Platform, WindowAdapter, WindowEvent,
        },
        ComponentHandle, LogicalSize, Model,
    },
    ShelfController, ShelfWindow,
};

struct Headless;

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer))
    }
}

#[test]
fn alt_enter_plain_text_rich_badge_and_quick_transforms() {
    slint::platform::set_platform(Box::new(Headless)).unwrap();
    let now = 1_800_000_000;
    let store = Arc::new(FakeStore::new());

    let rich_text = store
        .insert(NewItem::from_text(
            Lane::Clipboard,
            "hello rich world",
            Origin::pc(None),
            now - 10,
        ))
        .unwrap();
    store
        .set_rich_formats(
            &rich_text.id,
            Some(b"<b>hello rich world</b>"),
            Some(b"{\\rtf1\\ansi {\\b hello rich world}}"),
        )
        .unwrap();

    let link = store
        .insert(NewItem::from_text(
            Lane::Clipboard,
            "https://www.youtube.com/watch?v=abc123&utm_source=share&si=xyz",
            Origin::pc(None),
            now - 20,
        ))
        .unwrap();

    let color = store
        .insert(NewItem::from_text(
            Lane::Clipboard,
            "#3B82F6",
            Origin::pc(None),
            now - 30,
        ))
        .unwrap();

    let api = Arc::new(FakeShelfApi::with_store(store, Vec::new()));
    let ctrl = ShelfController::attach_deterministic(
        ShelfWindow::new().unwrap(),
        api.clone(),
        now,
    );
    ctrl.set_reduced_motion(true);
    ctrl.set_position(ShelfEdge::Top, 1000.0, 480.0);
    ctrl.select_tab("history");
    let ui = ctrl.window();
    ui.window().set_size(LogicalSize::new(
        ui.get_shelf_canvas_width(),
        ui.get_shelf_canvas_height(),
    ));
    ui.window().show().unwrap();

    // 1. Card model carries has_rich flag accurately.
    let visible = ui.get_visible_cards();
    assert_eq!(visible.row_count(), 3);
    assert_eq!(visible.row_data(0).unwrap().id.as_str(), rich_text.id.as_str());
    assert!(visible.row_data(0).unwrap().has_rich);
    assert!(!visible.row_data(1).unwrap().has_rich);
    assert!(!visible.row_data(2).unwrap().has_rich);

    let picked = Rc::new(Cell::new(0usize));
    let picked_flag = Rc::clone(&picked);
    ui.on_item_picked(move || picked_flag.set(picked_flag.get() + 1));

    // 2. Normal Enter triggers copy_to_clipboard (rich) with pick_from_keyboard = true.
    ui.invoke_focus_cards();
    ui.window().dispatch_event(WindowEvent::KeyPressed {
        text: Key::Return.into(),
    });
    assert_eq!(api.calls(), vec![FakeCall::CopyToClipboard(rich_text.id.clone())]);
    assert!(ui.get_pick_from_keyboard());
    assert_eq!(picked.get(), 1);
    ui.set_pick_from_keyboard(false);

    // 3. Shift+Enter triggers copy_as_plain_text (never writes HTML/RTF) with pick_from_keyboard = true.
    ui.window().dispatch_event(WindowEvent::KeyPressed {
        text: Key::Shift.into(),
    });
    ui.window().dispatch_event(WindowEvent::KeyPressed {
        text: Key::Return.into(),
    });
    ui.window().dispatch_event(WindowEvent::KeyReleased {
        text: Key::Return.into(),
    });
    ui.window().dispatch_event(WindowEvent::KeyReleased {
        text: Key::Shift.into(),
    });
    assert_eq!(
        api.calls().last(),
        Some(&FakeCall::CopyAsPlainText(rich_text.id.clone()))
    );
    assert!(ui.get_pick_from_keyboard());
    assert!(!ui.get_pick_keep_open());
    assert_eq!(picked.get(), 2);
    ui.set_pick_from_keyboard(false);

    // 3b. Shift+double-click triggers copy_as_plain_text (matching Shift+Enter).
    ctrl.set_card_double_click_interval(std::time::Duration::from_secs(5));
    let calls_before_shift_dbl = api.calls().len();
    ui.invoke_card_clicked(rich_text.id.as_str().into(), 0, false, true);
    assert_eq!(
        api.calls().len(),
        calls_before_shift_dbl,
        "first Shift+click does not copy"
    );
    ui.invoke_card_clicked(rich_text.id.as_str().into(), 0, false, true);
    assert_eq!(
        api.calls().last(),
        Some(&FakeCall::CopyAsPlainText(rich_text.id.clone()))
    );
    assert!(ui.get_pick_from_keyboard());
    assert!(!ui.get_pick_keep_open());
    assert_eq!(picked.get(), 3);
    ui.set_pick_from_keyboard(false);

    // 4. Context menu "Copy as plain text" invokes copy_as_plain_text + toast + item_picked.
    ui.invoke_card_copy_plain(rich_text.id.as_str().into());
    assert_eq!(
        api.calls().last(),
        Some(&FakeCall::CopyAsPlainText(rich_text.id.clone()))
    );
    assert_eq!(ui.get_toast_text().as_str(), "Copied as plain text");
    assert_eq!(picked.get(), 4);

    // 5. Context menu "Transform & copy" page expands height cleanly and triggers text/link/color transforms.
    ui.invoke_open_menu_for_slot(0, 200.0, 140.0);
    assert!(ui.get_category_menu_open());
    ui.set_category_menu_page("transforms".into());
    assert_eq!(ui.get_category_menu_page().as_str(), "transforms");
    ui.invoke_card_transform(rich_text.id.as_str().into(), "uppercase".into());
    assert_eq!(
        api.calls().last(),
        Some(&FakeCall::CopyTransformed(
            rich_text.id.clone(),
            TransformKind::Uppercase
        ))
    );
    assert_eq!(ui.get_toast_text().as_str(), "Copied UPPERCASE");
    assert_eq!(picked.get(), 5);

    // Link transform: Strip tracking parameters.
    ui.invoke_card_transform(link.id.as_str().into(), "strip_tracking".into());
    assert_eq!(
        api.calls().last(),
        Some(&FakeCall::CopyTransformed(
            link.id.clone(),
            TransformKind::StripTrackingParams
        ))
    );
    assert_eq!(ui.get_toast_text().as_str(), "Copied clean link");
    assert_eq!(picked.get(), 6);

    // Color transform: Copy as RGB.
    ui.invoke_card_transform(color.id.as_str().into(), "color_rgb".into());
    assert_eq!(
        api.calls().last(),
        Some(&FakeCall::CopyTransformed(
            color.id.clone(),
            TransformKind::ColorRgb
        ))
    );
    assert_eq!(ui.get_toast_text().as_str(), "Copied as RGB");
    assert_eq!(picked.get(), 7);
}
