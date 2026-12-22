//! Verification for roadmap items S6, S7, and S8 (category pill row):
//! - S6: When category pills don't overflow, "+" and the add-category input stay inline.
//!   When pills overflow the right edge of the row, "+" stays pinned at the right edge with an
//!   opaque black cover + gradient fade, and clicking "+" expands the input leftward in place
//!   without scrolling the tab row to the end. Esc and blur cancel; Enter creates the category.
//! - S7: Right-clicking a user category pill opens the pill menu with Private toggle and Delete
//!   category (matching desktop behaviour: never deletes items, keeps them uncategorized in All).
//!   Built-in pills (All, Quick Send, Favorites, etc.) never open the pill menu.
//! - S8: Palette exposes 6 muted + 6 bright Material You tonal swatches plus "None". Choosing a
//!   swatch persists the colour in the category model and updates pill rendering; clearing restores
//!   the default look.

use std::{cell::RefCell, rc::Rc, sync::Arc};

use cloudwind_shelf_core::{
    fake::{FakeShelfApi, FakeStore, CAT_COLORS},
    Category, CategoryId, ItemStore, Lane, NewItem, Origin, ShelfApi,
    CATEGORY_COLORS_MUTED, CATEGORY_COLORS_TONAL,
};
use cloudwind_shelf_ui::{
    slint::{
        self,
        platform::{
            software_renderer::{MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType},
            Key, Platform, WindowAdapter, WindowEvent,
        },
        ComponentHandle, LogicalSize, Model,
    },
    ShelfController, ShelfWindow,
};

const NOW: u64 = 1_800_000_000;

thread_local! {
    static CURRENT_WINDOW: RefCell<Option<Rc<MinimalSoftwareWindow>>> = const { RefCell::new(None) };
}

struct Headless;

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        let win = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        CURRENT_WINDOW.with(|slot| *slot.borrow_mut() = Some(win.clone()));
        Ok(win)
    }
}

/// Trigger Slint layout & rendering on the active software window so geometry properties settle.
fn layout(w: &ShelfWindow) {
    let win = CURRENT_WINDOW.with(|slot| slot.borrow().clone().expect("active software window"));
    let width = w.get_shelf_canvas_width().ceil().max(1.0) as usize;
    let height = w.get_shelf_canvas_height().ceil().max(1.0) as usize;
    let mut buf = vec![PremultipliedRgbaColor::default(); width * height];
    for _ in 0..2 {
        win.draw_if_needed(|renderer| {
            renderer.render(&mut buf, width);
        });
    }
}

fn new_window(api: Arc<FakeShelfApi>) -> ShelfController {
    let ui = ShelfWindow::new().expect("create ShelfWindow");
    ui.window().set_size(LogicalSize::new(
        ui.get_shelf_canvas_width(),
        ui.get_shelf_canvas_height(),
    ));
    let ctrl = ShelfController::attach_deterministic(ui, api as Arc<dyn ShelfApi>, NOW);
    ctrl.set_reduced_motion(true);
    layout(ctrl.window());
    ctrl
}

fn press(w: &ShelfWindow, key: Key) {
    w.window()
        .dispatch_event(WindowEvent::KeyPressed { text: key.into() });
    w.window()
        .dispatch_event(WindowEvent::KeyReleased { text: key.into() });
}

fn type_text(w: &ShelfWindow, text: &str) {
    for ch in text.chars() {
        let s = slint::SharedString::from(ch.to_string());
        w.window()
            .dispatch_event(WindowEvent::KeyPressed { text: s.clone() });
        w.window()
            .dispatch_event(WindowEvent::KeyReleased { text: s });
    }
}

#[test]
fn category_pill_row_pinned_plus_context_menu_and_colors() {
    slint::platform::set_platform(Box::new(Headless)).expect("headless platform");

    quick_send_hits_all_on_every_edge();

    // -------------------------------------------------------------------------
    // S6a: Non-overflowing row keeps "+" and add-category input inline.
    // -------------------------------------------------------------------------
    {
        let store = Arc::new(FakeStore::new());
        store
            .upsert_category(Category {
                id: "cat-notes".into(),
                name: "Notes".into(),
                position: 0,
                color: None,
            })
            .unwrap();
        let api = Arc::new(FakeShelfApi::with_store(store, Vec::new()));
        let ctrl = new_window(api);
        let w = ctrl.window();

        assert!(
            !w.get_tab_plus_overflows(),
            "single category must not overflow the tab row"
        );
        assert!(!w.get_add_input_pinned());
        assert_eq!(w.get_tab_pinned_cover(), 0.0);

        w.invoke_start_add_category();
        layout(w);
        assert!(w.get_adding_category());
        assert!(
            !w.get_add_input_pinned(),
            "non-overflowing input stays inline instead of pinning to the right edge"
        );
        assert!(
            w.get_add_pill_x() + w.get_add_pill_width()
                < w.get_tab_clip_x() + w.get_tab_clip_width() - 40.0,
            "inline input should sit immediately after the last pill, well left of the right edge"
        );

        // Esc cancels inline add-category.
        press(w, Key::Escape);
        layout(w);
        assert!(!w.get_adding_category());
        assert_eq!(w.get_new_category_name().as_str(), "");
    }

    // -------------------------------------------------------------------------
    // S6b: Overflowing row pins "+" to the right edge, expands input leftward in
    //      place without scrolling, cancels on Esc/blur, creates on Enter.
    // -------------------------------------------------------------------------
    {
        let store = Arc::new(FakeStore::new());
        for (i, name) in [
            "Design Specs",
            "Email templates",
            "Color palettes",
            "Meeting notes",
            "Code snippets",
            "Invoices 2026",
            "Client briefs",
            "Assets & Icons",
            "Bookmarks",
            "Release notes",
        ]
        .iter()
        .enumerate()
        {
            store
                .upsert_category(Category {
                    id: format!("cat-{i}").into(),
                    name: (*name).into(),
                    position: i as u32,
                    color: None,
                })
                .unwrap();
        }
        let api = Arc::new(FakeShelfApi::with_store(store.clone(), Vec::new()));
        let ctrl = new_window(api);
        let w = ctrl.window();

        assert!(
            w.get_tab_plus_overflows(),
            "10 long categories must overflow the tab row"
        );
        assert!(w.get_add_input_pinned());
        assert!(
            w.get_tab_pinned_cover() > 20.0,
            "pinned '+' must reserve a solid right-edge backing cover"
        );
        let clip_right = w.get_tab_clip_x() + w.get_tab_clip_width();
        let plus_right = w.get_add_pill_x() + w.get_add_pill_width();
        assert!(
            (plus_right - clip_right).abs() <= 1.5,
            "pinned '+' right edge ({plus_right}) must align with tab viewport right edge ({clip_right})"
        );
        assert_eq!(w.get_tab_scroll_pos(), 0.0);

        // Pressing "+" expands that same right-edge area leftward without scrolling.
        let plus_x_before = w.get_add_pill_x();
        let plus_w_before = w.get_add_pill_width();
        w.invoke_start_add_category();
        layout(w);
        assert!(w.get_adding_category());
        assert!(w.get_add_input_pinned());
        assert_eq!(
            w.get_tab_scroll_pos(),
            0.0,
            "expanding pinned '+' must NOT scroll the tab row to the end"
        );
        assert!(
            w.get_add_pill_width() > plus_w_before + 60.0,
            "input should expand wider than '+' button"
        );
        assert!(
            w.get_add_pill_x() < plus_x_before - 60.0,
            "input should expand leftward from the pinned right edge"
        );
        let input_right = w.get_add_pill_x() + w.get_add_pill_width();
        assert!(
            (input_right - clip_right).abs() <= 1.5,
            "expanded input right edge ({input_right}) must stay anchored at {clip_right}"
        );

        // Blur (moving focus away from the input) cancels cleanly.
        w.set_new_category_name("Unsaved".into());
        w.invoke_focus_cards();
        layout(w);
        assert!(
            !w.get_adding_category(),
            "blurring the add-category input must cancel"
        );
        assert_eq!(w.get_new_category_name().as_str(), "");
        assert_eq!(store.categories().len(), 10);

        // Esc also cancels cleanly.
        w.invoke_start_add_category();
        layout(w);
        type_text(w, "Canceled");
        press(w, Key::Escape);
        layout(w);
        assert!(!w.get_adding_category());
        assert_eq!(store.categories().len(), 10);

        // Typing a name and pressing Enter creates the category and selects it.
        w.invoke_start_add_category();
        layout(w);
        type_text(w, "Brand Kit");
        press(w, Key::Return);
        layout(w);
        assert!(!w.get_adding_category());
        let created = store
            .categories()
            .into_iter()
            .find(|c| c.name == "Brand Kit")
            .expect("Enter must create the new category");
        assert_eq!(w.get_active_tab_id().as_str(), created.id.as_str());
    }

    // -------------------------------------------------------------------------
    // S7 & S8: Pill right-click menu (user pills only), Private toggle,
    //          Delete category (keeps items!), and 6x2 colour swatches + None.
    // -------------------------------------------------------------------------
    {
        let api = Arc::new(FakeShelfApi::with_now(NOW));
        let store = api.store().clone();
        // Add an extra known item to CAT_COLORS so we verify it survives deletion.
        let kept_item = store
            .insert(
                NewItem::from_text(Lane::Clipboard, "#FF6B6B", Origin::pc(None), NOW + 10)
                    .in_category(Some(CategoryId::from(CAT_COLORS))),
            )
            .unwrap();

        let ctrl = new_window(api.clone());
        let w = ctrl.window();

        // Palette exposes 5 muted + 5 tonal swatches matching shelf-core constants.
        assert_eq!(w.get_color_swatches_muted().row_count(), CATEGORY_COLORS_MUTED.len());
        assert_eq!(w.get_color_swatches_tonal().row_count(), CATEGORY_COLORS_TONAL.len());
        for (i, preset) in CATEGORY_COLORS_MUTED.iter().enumerate() {
            assert_eq!(
                w.get_color_swatches_muted().row_data(i).unwrap().hex.as_str(),
                preset.hex
            );
        }
        for (i, preset) in CATEGORY_COLORS_TONAL.iter().enumerate() {
            assert_eq!(
                w.get_color_swatches_tonal().row_data(i).unwrap().hex.as_str(),
                preset.hex
            );
        }

        // All opens the shared switch menu. Quick Send has no collection settings.
        let tabs: Vec<_> = w.get_tabs().iter().collect();
        let all_idx = tabs.iter().position(|t| t.id.as_str() == "history").unwrap();
        assert!(!tabs[all_idx].is_category);
        w.invoke_open_pill_menu_for_slot(all_idx as i32, 240.0, 82.0);
        layout(w);
        assert!(w.get_pill_menu_open());
        assert_eq!(w.get_pill_menu_cat_id().as_str(), "all");
        assert!(!w.get_pill_menu_private());
        assert!(w.get_pill_menu_cloud_off());
        w.set_pill_menu_open(false);
        if let Some(qs_idx) = tabs.iter().position(|t| t.id.as_str() == "quick-send") {
            assert!(!tabs[qs_idx].is_category);
            w.invoke_open_pill_menu_for_slot(qs_idx as i32, 240.0, 82.0);
            layout(w);
            assert!(
                !w.get_pill_menu_open(),
                "built-in 'Quick Send' pill must never open the category pill menu"
            );
        }

        // Opening the menu on a user category populates id, name, private flag, and colour.
        let colors_idx = tabs
            .iter()
            .position(|t| t.id.as_str() == CAT_COLORS)
            .expect("Colors category pill");
        assert!(tabs[colors_idx].is_category);
        w.invoke_open_pill_menu_for_slot(colors_idx as i32, 240.0, 82.0);
        layout(w);
        assert!(w.get_pill_menu_open());
        assert_eq!(w.get_pill_menu_cat_id().as_str(), CAT_COLORS);
        assert_eq!(w.get_pill_menu_cat_name().as_str(), "Colors");
        assert!(!w.get_pill_menu_private());
        assert_eq!(w.get_pill_menu_color().as_str(), "");
        assert_eq!(w.get_pill_menu_color_name().as_str(), "None");
        assert!(!w.get_pill_menu_color_expanded(), "F4: menu opens compact with swatches collapsed");
        assert_eq!(w.get_pill_menu_drawer_height(), 0.0);
        assert_eq!(w.get_pill_menu_page().as_str(), "main");

        // F4: Expanding the Colour row reveals the inline swatch drawer; setting a colour
        // updates the row's label/swatch and collapsing hides the drawer again.
        w.set_pill_menu_color_expanded(true);
        layout(w);
        assert!(
            w.get_pill_menu_drawer_height() >= 70.0,
            "expanding Colour row must open the inline swatch drawer"
        );
        w.set_pill_menu_color_expanded(false);
        layout(w);
        assert_eq!(w.get_pill_menu_drawer_height(), 0.0);

        // Setting a muted colour persists to shelf-core and updates pill data + Colour row name.
        let muted_navy = CATEGORY_COLORS_MUTED[0].hex;
        w.invoke_category_set_color(CAT_COLORS.into(), muted_navy.into());
        layout(w);
        assert_eq!(w.get_pill_menu_color_name().as_str(), CATEGORY_COLORS_MUTED[0].name);
        assert_eq!(
            store
                .categories()
                .into_iter()
                .find(|c| c.id.as_str() == CAT_COLORS)
                .unwrap()
                .color
                .as_deref(),
            Some(muted_navy)
        );
        let tab = w
            .get_tabs()
            .iter()
            .find(|t| t.id.as_str() == CAT_COLORS)
            .unwrap();
        assert!(tab.has_color);
        assert_eq!(tab.color_hex.as_str(), muted_navy);

        // F4: Grain's default slate colour (#24323C, outside the 12-swatch palette) displays as "Slate".
        w.invoke_category_set_color(CAT_COLORS.into(), "#24323C".into());
        layout(w);
        assert_eq!(w.get_pill_menu_color_name().as_str(), "Slate");

        // Switching to a bright Material You tonal shade updates store and pill data.
        let tonal_green = CATEGORY_COLORS_TONAL[2].hex;
        w.invoke_category_set_color(CAT_COLORS.into(), tonal_green.into());
        layout(w);
        assert_eq!(w.get_pill_menu_color_name().as_str(), CATEGORY_COLORS_TONAL[2].name);
        assert_eq!(
            store
                .categories()
                .into_iter()
                .find(|c| c.id.as_str() == CAT_COLORS)
                .unwrap()
                .color
                .as_deref(),
            Some(tonal_green)
        );
        let tab = w
            .get_tabs()
            .iter()
            .find(|t| t.id.as_str() == CAT_COLORS)
            .unwrap();
        assert!(tab.has_color);
        assert_eq!(tab.color_hex.as_str(), tonal_green);

        // Choosing "None" clears the colour back to default.
        w.invoke_category_set_color(CAT_COLORS.into(), "".into());
        layout(w);
        assert_eq!(w.get_pill_menu_color_name().as_str(), "None");
        assert_eq!(
            store
                .categories()
                .into_iter()
                .find(|c| c.id.as_str() == CAT_COLORS)
                .unwrap()
                .color,
            None
        );
        let tab = w
            .get_tabs()
            .iter()
            .find(|t| t.id.as_str() == CAT_COLORS)
            .unwrap();
        assert!(!tab.has_color);
        assert_eq!(tab.color_hex.as_str(), "");

        // Toggling Private flips `shared` in the API and shows `private_cat` on the pill.
        assert_eq!(api.category_shared(&CategoryId::from(CAT_COLORS)), Some(true));
        w.invoke_category_toggle_private(CAT_COLORS.into());
        layout(w);
        assert_eq!(api.category_shared(&CategoryId::from(CAT_COLORS)), Some(false));
        let tab = w
            .get_tabs()
            .iter()
            .find(|t| t.id.as_str() == CAT_COLORS)
            .unwrap();
        assert!(tab.private_cat);
        assert!(w.get_pill_menu_private());

        // Backup cannot change while device sync is off.
        let color_id = CategoryId::from(CAT_COLORS);
        w.invoke_category_set_cloud(CAT_COLORS.into(), false);
        assert_ne!(api.category_cloud(&color_id), Some(false));
        assert!(!w.get_pill_menu_cloud_off());

        // Toggle back to shared.
        w.invoke_category_toggle_private(CAT_COLORS.into());
        layout(w);
        assert_eq!(api.category_shared(&CategoryId::from(CAT_COLORS)), Some(true));
        let tab = w
            .get_tabs()
            .iter()
            .find(|t| t.id.as_str() == CAT_COLORS)
            .unwrap();
        assert!(!tab.private_cat);

        w.invoke_category_set_cloud(CAT_COLORS.into(), false);
        layout(w);
        assert_eq!(api.category_cloud(&color_id), Some(false));
        assert!(w.get_pill_menu_cloud_off());
        let tab = w
            .get_tabs()
            .iter()
            .find(|tab| tab.id.as_str() == CAT_COLORS)
            .unwrap();
        assert!(tab.cloud_off);

        w.invoke_category_set_cloud(CAT_COLORS.into(), true);
        layout(w);
        assert_eq!(api.category_cloud(&color_id), Some(true));
        assert!(!w.get_pill_menu_cloud_off());

        // Either answer to "Stop backing up?" turns backup off and keeps the category.
        w.invoke_category_backup_off(CAT_COLORS.into(), true);
        layout(w);
        assert_eq!(api.category_cloud(&color_id), Some(false));
        assert!(store
            .categories()
            .iter()
            .any(|c| c.id.as_str() == CAT_COLORS));
        w.invoke_category_set_cloud(CAT_COLORS.into(), true);
        w.invoke_category_backup_off(CAT_COLORS.into(), false);
        layout(w);
        assert_eq!(api.category_cloud(&color_id), Some(false));
        w.invoke_category_set_cloud(CAT_COLORS.into(), true);
        layout(w);

        // Esc dismisses the open pill menu.
        press(w, Key::Escape);
        layout(w);
        assert!(!w.get_pill_menu_open());

        // Deleting the active category removes the category, falls back to "All" ("history"),
        // and keeps every item intact and uncategorized.
        ctrl.select_tab(CAT_COLORS);
        layout(w);
        assert_eq!(w.get_active_tab_id().as_str(), CAT_COLORS);

        w.invoke_category_delete(CAT_COLORS.into());
        layout(w);
        assert_eq!(w.get_active_tab_id().as_str(), "history");
        assert!(
            !store.categories().iter().any(|c| c.id.as_str() == CAT_COLORS),
            "deleted category must be removed from store"
        );
        assert!(
            !w.get_tabs().iter().any(|t| t.id.as_str() == CAT_COLORS),
            "deleted category pill must be removed from tabs"
        );
        let survived = store
            .get(&kept_item.id)
            .expect("deleting a category must NEVER delete its items");
        assert_eq!(survived.category, None);
    }
}


fn quick_send_hits_all_on_every_edge() {
    use cloudwind_shelf_core::ShelfEdge;

    let store = Arc::new(FakeStore::new());
    let item = store.insert(
        NewItem::from_text(Lane::QuickSend, "received", Origin::device("Phone"), NOW)
            .expiring_at(Some(NOW + 3600)),
    ).unwrap();
    let ctrl = new_window(Arc::new(FakeShelfApi::with_store(store, vec![])));
    ctrl.select_tab("quick-send");
    ctrl.set_dragged_card_for_test(Some(&item.id));
    for edge in [ShelfEdge::Top, ShelfEdge::Bottom, ShelfEdge::Left, ShelfEdge::Right] {
        ctrl.set_position(edge, 1000.0, 1000.0);
        let w = ctrl.window();
        w.window().set_size(LogicalSize::new(w.get_shelf_canvas_width(), w.get_shelf_canvas_height()));
        layout(w);
        let y = w.get_tab_row_y() + w.get_tab_row_height() / 2.0;
        let left = w.get_tab_clip_x();
        assert!(
            (0..w.get_tab_clip_width() as u32)
                .any(|x| ctrl.card_drop_tab_at(left + x as f32, y).as_deref() == Some("history")),
            "All must accept a Quick Send card on the {edge:?} edge",
        );
    }
}
