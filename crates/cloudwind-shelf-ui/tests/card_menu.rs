use std::{
    cell::{Cell, RefCell},
    path::PathBuf,
    rc::Rc,
    sync::Arc,
};

use cloudwind_shelf_core::{
    fake::{FakeCall, FakeShelfApi, FakeStore},
    secrets::SecretKind,
    Category, CategoryId, ItemStore, Lane, NewItem, Origin, ShelfEdge,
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
    ui.window().dispatch_event(WindowEvent::KeyPressed {
        text: Key::Escape.into(),
    });
    assert!(!ui.get_category_menu_open());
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

    // Protected file: rows are Copy secret, Rename title, Keep, Open, Create stack,
    // Move to category; Show in folder is NOT present, so row 5 opens the Move submenu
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
        "protected file row 5 must be Move to category (no Show in folder row)"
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
