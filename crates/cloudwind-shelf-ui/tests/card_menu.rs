use std::{
    cell::{Cell, RefCell},
    path::PathBuf,
    rc::Rc,
    sync::Arc,
};

use cloudwind_shelf_core::{
    fake::{FakeCall, FakeShelfApi, FakeStore},
    secrets::SecretKind,
    Category, CategoryId, Device, DeviceId, DeviceType, ItemStore, Lane, NewItem, Origin,
    ShelfEdge,
};
use cloudwind_shelf_ui::{
    slint::{
        self,
        platform::{
            software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
            Key, Platform, PointerEventButton, WindowAdapter, WindowEvent,
        },
        ComponentHandle, LogicalPosition, LogicalSize, Model, ModelRc, VecModel,
    },
    CategoryOption, ShelfController, ShelfWindow,
};

struct Headless;

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer))
    }
}

fn init_platform() {
    // Slint keeps the platform per thread and each test runs on its own thread, so set it on
    // every call (a second call on the same thread is a harmless Err).
    let _ = slint::platform::set_platform(Box::new(Headless));
}

fn click_at(ui: &ShelfWindow, pos: LogicalPosition) {
    ui.window().dispatch_event(WindowEvent::PointerPressed {
        position: pos,
        button: PointerEventButton::Left,
    });
    ui.window().dispatch_event(WindowEvent::PointerReleased {
        position: pos,
        button: PointerEventButton::Left,
    });
}

#[test]
fn long_category_menu_extends_scrolls_and_releases_canvas() {
    init_platform();
    let now = 1_800_000_000;
    let ctrl = ShelfController::attach_deterministic(
        ShelfWindow::new().unwrap(),
        Arc::new(FakeShelfApi::with_now(now)),
        now,
    );
    ctrl.set_reduced_motion(true);
    ctrl.set_position(ShelfEdge::Top, 1000.0, 480.0);
    ctrl.select_tab("history");
    let ui = ctrl.window();
    let fit_canvas = || {
        ui.window().set_size(LogicalSize::new(
            ui.get_shelf_canvas_width(),
            ui.get_shelf_canvas_height(),
        ));
    };
    fit_canvas();
    ui.window().show().unwrap();
    let base_height = ui.get_shelf_canvas_height();

    let categories = (0..32)
        .map(|i| CategoryOption {
            id: i.to_string().into(),
            name: format!("Category {}", i + 1).into(),
            count: 0,
            checked: false,
        })
        .collect::<Vec<_>>();
    ui.set_categories(ModelRc::new(VecModel::from(categories)));

    let open_categories = || {
        ui.invoke_open_menu_for_slot(0, 240.0, 150.0);
        assert!(ui.get_category_menu_open());
        ui.set_category_menu_page("categories".into());
        slint::platform::update_timers_and_animations();
        fit_canvas();
    };
    open_categories();
    let expanded_height = ui.get_shelf_canvas_height();
    assert!(expanded_height > base_height);
    assert!(expanded_height <= 480.0);

    let chosen = Rc::new(RefCell::new(None));
    let result = Rc::clone(&chosen);
    ui.on_card_move_to_category(move |_, category| *result.borrow_mut() = Some(category));
    let bottom_row = LogicalPosition::new(260.0, 460.0);
    ui.window().dispatch_event(WindowEvent::PointerScrolled {
        position: bottom_row,
        delta_x: 0.0,
        delta_y: -2000.0,
    });
    click_at(ui, bottom_row);
    assert_eq!(chosen.borrow().as_deref(), Some("31"));
    assert!(!ui.get_category_menu_open());
    assert_eq!(ui.get_shelf_canvas_height(), base_height);

    fit_canvas();
    open_categories();
    ui.invoke_focus_cards();
    // Esc goes back one step: from the list of categories to the menu, then out of it.
    for page_left in [true, false] {
        ui.window().dispatch_event(WindowEvent::KeyPressed {
            text: Key::Escape.into(),
        });
        assert_eq!(ui.get_category_menu_open(), page_left);
    }
    assert_eq!(ui.get_shelf_canvas_height(), base_height);
}

/// Drive the real Slint card context menu (clicking the actual MenuRow items) for link, file,
/// image, video, and protected-file cards, verifying `api.open` and `api.reveal` receive the
/// card's real ID (never `""` after `close-card-menu()`) and that preview actions share the path.
#[test]
fn right_click_open_and_show_in_folder_dispatch_real_ids_for_every_item_type() {
    init_platform();
    let now = 1_800_000_000;
    let store = Arc::new(FakeStore::new());
    store
        .upsert_category(Category {
            id: CategoryId("work".into()),
            name: "Work".into(),
            position: 0,
            color: None,
        })
        .unwrap();

    let link = store
        .insert(NewItem::from_text(
            Lane::Clipboard,
            "https://example.org/handbook",
            Origin::pc(None),
            now - 50,
        ))
        .unwrap();
    let pdf = store
        .insert(NewItem::from_file(
            Lane::Clipboard,
            PathBuf::from("report.pdf"),
            4096,
            "application/pdf",
            None,
            Origin::pc(None),
            now - 40,
        ))
        .unwrap();
    let image = store
        .insert(NewItem::from_file(
            Lane::Clipboard,
            PathBuf::from("shot.png"),
            8192,
            "image/png",
            None,
            Origin::pc(None),
            now - 30,
        ))
        .unwrap();
    let video = store
        .insert(NewItem::from_file(
            Lane::Clipboard,
            PathBuf::from("clip.mp4"),
            65536,
            "video/mp4",
            None,
            Origin::pc(None),
            now - 20,
        ))
        .unwrap();
    let mut protected_file_new = NewItem::from_file(
        Lane::Clipboard,
        PathBuf::from("secret-plan.pdf"),
        1024,
        "application/pdf",
        None,
        Origin::pc(None),
        now - 10,
    );
    protected_file_new.secret_kind = Some(SecretKind::ProtectedFile);
    protected_file_new.secret_concealed = true;
    let protected_file = store.insert(protected_file_new).unwrap();

    let api = Arc::new(FakeShelfApi::with_store(store.clone(), Vec::new()));
    let ctrl = ShelfController::attach_deterministic(ShelfWindow::new().unwrap(), api.clone(), now);
    ctrl.set_reduced_motion(true);
    ctrl.set_position(ShelfEdge::Top, 1000.0, 600.0);
    ctrl.select_tab("history");
    let ui = ctrl.window();
    let fit_canvas = || {
        ui.window().set_size(LogicalSize::new(
            ui.get_shelf_canvas_width(),
            ui.get_shelf_canvas_height(),
        ));
    };
    fit_canvas();
    ui.window().show().unwrap();

    let picked_count = Rc::new(Cell::new(0usize));
    let picked_ext = Rc::new(Cell::new(false));
    {
        let (picked_count, picked_ext) = (Rc::clone(&picked_count), Rc::clone(&picked_ext));
        let weak = ui.as_weak();
        ui.on_item_picked(move || {
            picked_count.set(picked_count.get() + 1);
            if let Some(w) = weak.upgrade() {
                picked_ext.set(w.get_pick_external_launch());
                w.set_pick_external_launch(false);
            }
        });
    }

    let slot_of = |id: &str| -> i32 {
        let cards = ui.get_visible_cards();
        for i in 0..cards.row_count() {
            if cards.row_data(i).unwrap().id.as_str() == id {
                return i as i32;
            }
        }
        panic!("card {id} not found in visible shelf cards");
    };

    // Menu geometry on Top edge with menu opened at (400, 60):
    // menu_top = 60, padding = 5, row_height = 26, spacing = 1 => row i center y = 60 + 5 + i*27 + 13.
    let click_menu_row = |slot: i32, row_index: usize| {
        ui.invoke_open_menu_for_slot(slot, 400.0, 60.0);
        assert!(ui.get_category_menu_open());
        slint::platform::update_timers_and_animations();
        fit_canvas();
        let canvas_left = (1000.0 - ui.get_shelf_canvas_width()) / 2.0;
        let x = 400.0 - canvas_left + 40.0;
        let y = 60.0 + 5.0 + (row_index as f32) * 27.0 + 13.0;
        click_at(ui, LogicalPosition::new(x, y));
    };

    // Link: row 0 = Copy, row 1 = Open (no Show in folder).
    click_menu_row(slot_of(&link.id.0), 1);
    assert!(!ui.get_category_menu_open());
    assert_eq!(api.calls().last(), Some(&FakeCall::Open(link.id.clone())));
    assert!(picked_ext.get());

    // File, image, video: row 0 = Copy, row 1 = Open, row 2 = Show in folder.
    for item in [&pdf, &image, &video] {
        let slot = slot_of(&item.id.0);
        let before_picks = picked_count.get();
        picked_ext.set(false);
        click_menu_row(slot, 1);
        assert!(!ui.get_category_menu_open());
        assert_eq!(
            api.calls().last(),
            Some(&FakeCall::Open(item.id.clone())),
            "right-click Open must invoke api.open with real ID for {:?}",
            item.kind
        );
        assert_eq!(picked_count.get(), before_picks + 1);
        assert!(picked_ext.get());

        picked_ext.set(false);
        click_menu_row(slot, 2);
        assert!(!ui.get_category_menu_open());
        assert_eq!(
            api.calls().last(),
            Some(&FakeCall::Reveal(item.id.clone())),
            "right-click Show in folder must invoke api.reveal with real ID for {:?}",
            item.kind
        );
        assert_eq!(picked_count.get(), before_picks + 2);
        assert!(picked_ext.get());
    }

    // Preview Open and Show in folder share the same code path and dispatch identical calls.
    let video_slot = slot_of(&video.id.0) as usize;
    ctrl.preview_card(video_slot);
    ui.invoke_preview_open();
    assert_eq!(api.calls().last(), Some(&FakeCall::Open(video.id.clone())));
    ctrl.preview_card(video_slot);
    ui.invoke_preview_reveal_file();
    assert_eq!(api.calls().last(), Some(&FakeCall::Reveal(video.id.clone())));

    // Protected file: rows are Unlock, Copy secret, Rename title, Open, Create stack,
    // Categories; Show in folder is NOT present, so row 5 opens the Categories submenu
    // and NEVER calls api.reveal.
    let reveals_before = api
        .calls()
        .iter()
        .filter(|c| matches!(c, FakeCall::Reveal(_)))
        .count();
    click_menu_row(slot_of(&protected_file.id.0), 5);
    assert_eq!(
        ui.get_category_menu_page().as_str(),
        "categories",
        "protected file row 5 must be Categories (no Show in folder row)"
    );
    assert_eq!(
        api.calls()
            .iter()
            .filter(|c| matches!(c, FakeCall::Reveal(_)))
            .count(),
        reveals_before
    );
    ui.invoke_card_reveal(protected_file.id.0.as_str().into());
    assert_eq!(
        api.calls()
            .iter()
            .filter(|c| matches!(c, FakeCall::Reveal(_)))
            .count(),
        reveals_before,
        "card-reveal callback must ignore concealed protected files"
    );
}

#[test]
fn card_send_is_one_step_with_one_target_and_opens_device_picker_with_multiple_targets() {
    init_platform();
    let now = 1_800_000_000;

    // 1. Single target (one computer): clicking "Send to device" sends immediately in one step.
    let store_one = Arc::new(FakeStore::new());
    let note_one = store_one
        .insert(NewItem::from_text(
            Lane::Clipboard,
            "single target note",
            Origin::pc(None),
            now - 10,
        ))
        .unwrap();
    let computer = Device {
        id: DeviceId("peer:studio".into()),
        alias: "Studio".into(),
        device_type: DeviceType::Desktop,
        online: true,
        queues_offline: true,
    };
    let api_one = Arc::new(FakeShelfApi::with_store(store_one, vec![computer.clone()]));
    let ctrl_one = ShelfController::attach_deterministic(
        ShelfWindow::new().unwrap(),
        api_one.clone(),
        now,
    );
    ctrl_one.set_reduced_motion(true);
    ctrl_one.set_position(ShelfEdge::Top, 1000.0, 600.0);
    ctrl_one.select_tab("history");
    let ui_one = ctrl_one.window();
    let fit_one = || {
        ui_one.window().set_size(LogicalSize::new(
            ui_one.get_shelf_canvas_width(),
            ui_one.get_shelf_canvas_height(),
        ));
    };
    fit_one();
    ui_one.window().show().unwrap();
    assert_eq!(ui_one.get_sendable_device_count(), 1);
    assert_eq!(ui_one.get_selected_device_alias().as_str(), "Studio");

    // Plain text card menu rows: 0 Copy, 1 Copy as plain text, 2 Transform & copy, 3 Send to device.
    ui_one.invoke_open_menu_for_slot(0, 400.0, 60.0);
    slint::platform::update_timers_and_animations();
    fit_one();
    let canvas_left = (1000.0 - ui_one.get_shelf_canvas_width()) / 2.0;
    click_at(ui_one, LogicalPosition::new(400.0 - canvas_left + 40.0, 60.0 + 5.0 + 3.0 * 27.0 + 13.0));
    assert!(!ui_one.get_category_menu_open());
    assert!(api_one.calls().iter().any(|c| matches!(
        c,
        FakeCall::Send(dev, ids) if dev == &computer.id && ids == &vec![note_one.id.clone()]
    )));

    // 2. Multiple targets (phone + online computer + offline computer): "Send to device" opens the device picker submenu.
    let store_two = Arc::new(FakeStore::new());
    let note_two = store_two
        .insert(NewItem::from_text(
            Lane::Clipboard,
            "multi target note",
            Origin::pc(None),
            now - 10,
        ))
        .unwrap();
    let phone = Device {
        id: DeviceId("dev-pixel".into()),
        alias: "Pixel 9".into(),
        device_type: DeviceType::Mobile,
        online: true,
        queues_offline: true,
    };
    let laptop = Device {
        id: DeviceId("peer:laptop".into()),
        alias: "Work Laptop".into(),
        device_type: DeviceType::Desktop,
        online: true,
        queues_offline: true,
    };
    let offline_pc = Device {
        id: DeviceId("peer:home".into()),
        alias: "Home PC".into(),
        device_type: DeviceType::Desktop,
        online: false,
        queues_offline: true,
    };
    let api_two = Arc::new(FakeShelfApi::with_store(
        store_two,
        vec![phone.clone(), laptop.clone(), offline_pc],
    ));
    let ctrl_two = ShelfController::attach_deterministic(
        ShelfWindow::new().unwrap(),
        api_two.clone(),
        now,
    );
    ctrl_two.set_reduced_motion(true);
    ctrl_two.set_position(ShelfEdge::Top, 1000.0, 600.0);
    ctrl_two.select_tab("history");
    let ui_two = ctrl_two.window();
    let fit_two = || {
        ui_two.window().set_size(LogicalSize::new(
            ui_two.get_shelf_canvas_width(),
            ui_two.get_shelf_canvas_height(),
        ));
    };
    fit_two();
    ui_two.window().show().unwrap();
    assert_eq!(ui_two.get_sendable_device_count(), 3);

    ui_two.invoke_open_menu_for_slot(0, 400.0, 60.0);
    slint::platform::update_timers_and_animations();
    fit_two();
    let canvas_left = (1000.0 - ui_two.get_shelf_canvas_width()) / 2.0;
    click_at(ui_two, LogicalPosition::new(400.0 - canvas_left + 40.0, 60.0 + 5.0 + 3.0 * 27.0 + 13.0));
    assert!(ui_two.get_category_menu_open());
    assert_eq!(ui_two.get_category_menu_page().as_str(), "send-devices");
    assert!(api_two.calls().iter().all(|c| !matches!(c, FakeCall::Send(_, _))));

    // Submenu rows: back row (26px) + separator (9px) + phone row (26px) + laptop row (26px).
    slint::platform::update_timers_and_animations();
    fit_two();
    let canvas_left = (1000.0 - ui_two.get_shelf_canvas_width()) / 2.0;
    // Click second device row ("Work Laptop").
    let laptop_y = 60.0 + 5.0 + 26.0 + 1.0 + 9.0 + 1.0 + 26.0 + 1.0 + 13.0;
    click_at(ui_two, LogicalPosition::new(400.0 - canvas_left + 40.0, laptop_y));
    assert!(!ui_two.get_category_menu_open());
    assert_eq!(ui_two.get_selected_device_alias().as_str(), "Work Laptop");
    assert!(api_two.calls().iter().any(|c| matches!(
        c,
        FakeCall::Send(dev, ids) if dev == &laptop.id && ids == &vec![note_two.id.clone()]
    )));
}
