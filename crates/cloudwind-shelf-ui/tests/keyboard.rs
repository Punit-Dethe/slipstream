//! The Shelf without a mouse and through the accessibility tree: every menu row, pill and
//! preview button is reached, named and pressed, the focus never gets lost, and a protected
//! clip's content is never spoken.

mod a11y;

use std::{cell::RefCell, collections::BTreeSet, rc::Rc, sync::Arc};

use a11y::{chord, everything_spoken, key, problems, tree};
use cloudwind_shelf_core::{
    fake::{FakeShelfApi, FakeStore},
    secrets::SecretKind,
    Category, CategoryId, Device, DeviceId, DeviceType, ItemStore, Lane, NewItem, Origin,
    ShelfEdge,
};
use cloudwind_shelf_ui::{
    slint::{
        self,
        platform::{
            software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
            Key, Platform, WindowAdapter,
        },
        ComponentHandle, LogicalSize, Model,
    },
    CardKind, ShelfController, ShelfWindow,
};
use i_slint_core::accessibility::AccessibleStringProperty as Prop;

struct Headless;

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer))
    }
}

const SECRET: &str = "sk-live-THIS-MUST-NEVER-BE-SPOKEN";

fn device(id: &str, sendable: bool) -> Device {
    Device {
        id: DeviceId(id.into()),
        alias: format!("Device {id}"),
        device_type: DeviceType::Mobile,
        online: sendable,
        queues_offline: false,
    }
}

fn shelf(edge: ShelfEdge) -> ShelfController {
    let _ = slint::platform::set_platform(Box::new(Headless));
    let now = 1_800_000_000;
    let store = Arc::new(FakeStore::new());
    for (position, (id, name)) in [("work", "Work"), ("ideas", "Ideas"), ("home", "Home")]
        .into_iter()
        .enumerate()
    {
        store
            .upsert_category(Category {
                id: CategoryId(id.into()),
                name: name.into(),
                position: position as u32,
                color: None,
            })
            .unwrap();
    }
    let text =
        |body: &str, age| NewItem::from_text(Lane::Clipboard, body, Origin::pc(None), now - age);
    let file = |name: &str, mime: &str, age| {
        NewItem::from_file(
            Lane::Clipboard,
            name,
            2048,
            mime,
            None,
            Origin::device("Pixel 8"),
            now - age,
        )
    };
    store.insert(text("a plain note", 60)).unwrap();
    store.insert(text("https://example.com/page", 120)).unwrap();
    store.insert(text("#3366ff", 180)).unwrap();
    store.insert(file("photo.png", "image/png", 240)).unwrap();
    store
        .insert(file("report.pdf", "application/pdf", 300))
        .unwrap();
    let mut secret = text(SECRET, 90);
    secret.secret_concealed = true;
    secret.secret_kind = Some(SecretKind::ApiKey);
    store.insert(secret).unwrap();

    let devices = vec![device("a", true), device("b", false), device("c", true)];
    let ctrl = ShelfController::attach_deterministic(
        ShelfWindow::new().unwrap(),
        Arc::new(FakeShelfApi::with_store(store, devices)),
        now,
    );
    ctrl.set_reduced_motion(true);
    ctrl.set_position(edge, 1280.0, 720.0);
    ctrl.select_tab("history");
    let ui = ctrl.window();
    fit(ui);
    ui.window().show().unwrap();
    ui.set_keyboard_active(true);
    ui.invoke_focus_cards();
    slint::platform::update_timers_and_animations();
    ctrl
}

fn fit(ui: &ShelfWindow) {
    ui.window().set_size(LogicalSize::new(
        ui.get_shelf_canvas_width(),
        ui.get_shelf_canvas_height(),
    ));
}

/// The element the screen reader is pointed at (focus stays on the Shelf, see `key-scope`).
fn pointed_at(ui: &ShelfWindow) -> i32 {
    tree(ui.window())
        .iter()
        .find(|n| n.label == "Perch Shelf")
        .expect("the Shelf itself")
        .get(Prop::DelegateFocus)
        .parse()
        .unwrap()
}

fn label_at(ui: &ShelfWindow, index: i32) -> String {
    tree(ui.window())
        .iter()
        .find(|n| n.index() == index)
        .unwrap_or_else(|| panic!("nothing has number {index}"))
        .label
        .clone()
}

/// Down must visit exactly the rows of the open menu page that are enabled.
fn check_menu_page(ui: &ShelfWindow, what: &str) {
    fit(ui);
    let rows: BTreeSet<i32> = tree(ui.window())
        .iter()
        .filter(|n| (1000..100_000).contains(&n.index()) && n.is(Prop::Enabled))
        .map(|n| n.index())
        .filter(|i| *i < 1100)
        .collect();
    assert!(!rows.is_empty(), "{what}: no rows");
    let mut seen = BTreeSet::new();
    for _ in 0..rows.len() {
        key(ui, Key::DownArrow);
        seen.insert(pointed_at(ui));
    }
    assert_eq!(
        seen, rows,
        "{what}: Down must reach every enabled row and no other"
    );
    assert!(
        problems(ui.window()).is_empty(),
        "{what}: {:?}",
        problems(ui.window())
    );
}

fn focus_card(ui: &ShelfWindow, kind: CardKind, secret: bool) -> i32 {
    let index = ui
        .get_visible_cards()
        .iter()
        .find(|c| c.kind == kind && c.secret_concealed == secret)
        .expect("card")
        .model_index;
    key(ui, Key::Home);
    for _ in 0..index {
        key(ui, Key::RightArrow);
    }
    assert_eq!(pointed_at(ui), 100_000 + index);
    index
}

#[test]
fn card_menu_works_from_the_keyboard_for_every_kind() {
    let ctrl = shelf(ShelfEdge::Top);
    let ui = ctrl.window();
    for (kind, secret) in [
        (CardKind::Text, false),
        (CardKind::Link, false),
        (CardKind::Color, false),
        (CardKind::Image, false),
        (CardKind::File, false),
        (CardKind::Text, true),
    ] {
        let what = format!("{kind:?} secret={secret}");
        focus_card(ui, kind, secret);
        key(ui, Key::Menu);
        assert!(
            ui.get_category_menu_open(),
            "{what}: Menu key opens the menu"
        );
        assert!(pointed_at(ui) >= 1000, "{what}: starts on a row");
        check_menu_page(ui, &what);

        for (row, page) in [
            (1011, "categories"),
            (1003, "transforms"),
            (1009, "send-devices"),
        ] {
            let there = tree(ui.window()).iter().any(|n| n.index() == row);
            if !there {
                continue;
            }
            key(ui, Key::Home);
            for _ in 0..20 {
                if pointed_at(ui) == row {
                    break;
                }
                key(ui, Key::DownArrow);
            }
            key(ui, Key::Return);
            assert_eq!(ui.get_category_menu_page(), page, "{what}");
            check_menu_page(ui, &format!("{what} {page}"));
            // Esc: one step back, onto the row it came from.
            key(ui, Key::Escape);
            assert_eq!(ui.get_category_menu_page(), "main");
            assert_eq!(
                pointed_at(ui),
                row,
                "{what}: back on the row that opened {page}"
            );
        }
        key(ui, Key::Escape);
        assert!(!ui.get_category_menu_open(), "{what}");
        assert!(
            pointed_at(ui) >= 100_000,
            "{what}: focus is back on the card"
        );
    }
}

#[test]
fn keys_in_a_menu_never_reach_the_cards_behind_it() {
    let ctrl = shelf(ShelfEdge::Top);
    let ui = ctrl.window();
    let closed = Rc::new(RefCell::new(0));
    let count = Rc::clone(&closed);
    ui.on_request_close(move || *count.borrow_mut() += 1);
    let deleted = Rc::new(RefCell::new(0));
    let count = Rc::clone(&deleted);
    ui.on_key_delete(move || *count.borrow_mut() += 1);

    // Opened with the mouse: no ring, and arrows start at the first row.
    ui.invoke_open_menu_for_slot(0, 240.0, 150.0);
    assert_eq!(pointed_at(ui), -1);
    key(ui, Key::Delete);
    key(ui, "x");
    assert_eq!(*deleted.borrow(), 0);
    assert_eq!(ui.get_search_query(), "");
    assert!(ui.get_category_menu_open());
    key(ui, Key::DownArrow);
    assert_eq!(label_at(ui, pointed_at(ui)), "Copy");
    let copied = Rc::new(RefCell::new(0));
    let count = Rc::clone(&copied);
    ui.on_menu_copy(move |_| *count.borrow_mut() += 1);
    key(ui, " ");
    assert_eq!(*copied.borrow(), 1, "Space presses the row");
    assert!(!ui.get_category_menu_open());
    assert_eq!(*closed.borrow(), 0);
    key(ui, Key::Escape);
    assert_eq!(*closed.borrow(), 1, "the next Esc is the Shelf's");
}

#[test]
fn pills_are_reached_moved_and_opened_from_the_keyboard() {
    let ctrl = shelf(ShelfEdge::Top);
    let ui = ctrl.window();
    key(ui, Key::UpArrow);
    assert_eq!(ui.get_nav_region(), 1);
    assert_eq!(
        label_at(ui, pointed_at(ui)),
        "All",
        "starts on the open tab"
    );
    key(ui, Key::Home);
    let mut names = Vec::new();
    for _ in 0..8 {
        names.push(label_at(ui, pointed_at(ui)));
        key(ui, Key::RightArrow);
    }
    assert_eq!(
        names,
        [
            "Drop",
            "Favorites",
            "Filter by type",
            "All",
            "Work",
            "Ideas",
            "Home",
            "Add collection"
        ]
    );
    assert_eq!(pointed_at(ui), 0, "wraps around");

    for _ in 0..4 {
        key(ui, Key::RightArrow);
    }
    key(ui, Key::Return);
    assert_eq!(ui.get_active_tab_id(), "work");
    assert_eq!(ui.get_nav_region(), 1, "the keyboard stays on the pill");

    // Moving a collection, as dragging its pill does.
    let moved = Rc::new(RefCell::new(None));
    let to = Rc::clone(&moved);
    ui.on_category_reordered(move |id, anchor| *to.borrow_mut() = Some((id, anchor)));
    chord(ui, Key::Control, Key::RightArrow);
    assert_eq!(*moved.borrow(), Some(("work".into(), "ideas".into())));
    assert_eq!(pointed_at(ui), 5);

    // Its menu: every row, the colour drawer, and Esc one layer at a time.
    key(ui, Key::Menu);
    assert!(ui.get_pill_menu_open());
    check_menu_page(ui, "collection menu");
    key(ui, Key::Home);
    assert_eq!(pointed_at(ui), 1000);
    key(ui, Key::Return);
    assert!(ui.get_pill_menu_color_expanded());
    key(ui, Key::DownArrow);
    key(ui, Key::RightArrow);
    key(ui, Key::DownArrow);
    assert_eq!(pointed_at(ui), 1107, "second swatch of the second row");
    key(ui, Key::DownArrow);
    assert_eq!(label_at(ui, pointed_at(ui)), "None");
    key(ui, Key::Escape);
    assert!(!ui.get_pill_menu_color_expanded());
    assert_eq!(pointed_at(ui), 1000);
    // Every question opens below its row, with the safer answer first; Esc closes it again.
    for (row, page, first) in [
        ("Sync", "sync", "Sync with your devices"),
        ("Lock…", "lock", "Cancel"),
        ("Clear…", "clear", "Only here"),
        ("Delete collection", "confirm-delete", "Cancel"),
    ] {
        key(ui, Key::Home);
        for _ in 0..12 {
            if label_at(ui, pointed_at(ui)) == row {
                break;
            }
            key(ui, Key::DownArrow);
        }
        key(ui, Key::Return);
        assert_eq!(ui.get_pill_menu_page(), page);
        assert_eq!(label_at(ui, pointed_at(ui)), first, "{page}");
        check_menu_page(ui, page);
        key(ui, Key::Escape);
        assert_eq!(ui.get_pill_menu_page(), "main");
        assert_eq!(label_at(ui, pointed_at(ui)), row);
    }
    key(ui, Key::Home);
    key(ui, Key::UpArrow);
    assert_eq!(label_at(ui, pointed_at(ui)), "Delete collection");
    key(ui, Key::Return);
    assert_eq!(ui.get_pill_menu_page(), "confirm-delete");
    assert_eq!(
        label_at(ui, pointed_at(ui)),
        "Cancel",
        "the safe answer comes first"
    );
    check_menu_page(ui, "delete question");
    key(ui, Key::Escape);
    assert!(ui.get_pill_menu_open());
    key(ui, Key::Escape);
    assert!(!ui.get_pill_menu_open());
    assert_eq!(pointed_at(ui), 5, "back on the pill");

    // Down returns to the cards.
    key(ui, Key::DownArrow);
    assert_eq!(ui.get_nav_region(), 0);
}

#[test]
fn adding_a_collection_from_the_keyboard() {
    let ctrl = shelf(ShelfEdge::Top);
    let ui = ctrl.window();
    let added = Rc::new(RefCell::new(Vec::new()));
    let names = Rc::clone(&added);
    ui.on_add_category_submitted(move |name| names.borrow_mut().push(name.to_string()));
    key(ui, Key::UpArrow);
    key(ui, Key::End);
    assert_eq!(label_at(ui, pointed_at(ui)), "Add collection");
    key(ui, Key::Return);
    assert!(ui.get_adding_category());
    assert!(
        problems(ui.window()).is_empty(),
        "{:?}",
        problems(ui.window())
    );
    for c in ["R", "e", "i"] {
        key(ui, c);
    }
    key(ui, Key::Tab);
    assert_eq!(
        ui.get_new_category_name(),
        "Rei",
        "Tab must not throw the name away"
    );
    key(ui, Key::Return);
    assert_eq!(*added.borrow(), ["Rei"]);
    assert!(!ui.get_adding_category());
    assert_eq!(ui.get_nav_region(), 1, "back on the pills");

    key(ui, Key::Return);
    assert!(ui.get_adding_category());
    key(ui, Key::Escape);
    assert!(!ui.get_adding_category());
    assert_eq!(ui.get_nav_region(), 1);
}

#[test]
fn every_screen_has_names_and_a_secret_stays_secret() {
    for edge in [ShelfEdge::Top, ShelfEdge::Left] {
        let ctrl = shelf(edge);
        let ui = ctrl.window();
        let check = |what: &str| {
            fit(ui);
            assert!(
                problems(ui.window()).is_empty(),
                "{edge:?} {what}: {:?}",
                problems(ui.window())
            );
            assert!(
                !everything_spoken(ui.window()).contains("NEVER"),
                "{edge:?} {what}: secret spoken"
            );
        };
        check("cards");
        let cards: Vec<_> = tree(ui.window())
            .iter()
            .filter(|n| n.index() >= 100_000)
            .map(|n| (n.label.clone(), n.get(Prop::Description)))
            .collect();
        assert!(
            cards
                .iter()
                .any(|(l, d)| l == "a plain note, Text" && d.starts_with("1m")),
            "{cards:?}"
        );
        assert!(
            cards.iter().any(|(l, _)| l == "API key, protected"),
            "{cards:?}"
        );
        assert!(
            cards.iter().any(|(l, _)| l == "photo.png, Image"),
            "{cards:?}"
        );

        ui.set_force_hover_card_id(ui.get_visible_cards().row_data(0).unwrap().id);
        check("hover buttons");
        ui.set_force_hover_card_id("".into());
        ui.set_toast_text("Deleted".into());
        ui.set_toast_kind("deleted".into());
        ui.set_toast_action("Undo".into());
        ui.set_toast_shown(true);
        check("undo notice");
        ui.set_toast_shown(false);
        ui.set_show_about(true);
        check("about");
        ui.set_show_about(false);

        for index in 0..ui.get_total_card_count() {
            key(ui, Key::Home);
            for _ in 0..index {
                key(
                    ui,
                    if edge == ShelfEdge::Top {
                        Key::RightArrow
                    } else {
                        Key::DownArrow
                    },
                );
            }
            key(ui, " ");
            assert!(ui.get_preview().active, "card {index}");
            check(&format!(
                "preview of card {index} ({})",
                ui.get_preview().kind
            ));
            key(ui, " ");
            assert!(!ui.get_preview().active);
        }
    }
}

#[test]
fn preview_buttons_take_the_keyboard_and_give_it_back() {
    let ctrl = shelf(ShelfEdge::Top);
    let ui = ctrl.window();
    focus_card(ui, CardKind::Text, false);
    key(ui, " ");
    assert!(ui.get_preview().active);
    // Tab goes to Copy, on to Edit; Enter there opens the editor.
    let edits = Rc::new(RefCell::new(0));
    key(ui, Key::Tab);
    let tab = ui.get_active_tab_id();
    key(ui, Key::Tab);
    assert_eq!(ui.get_active_tab_id(), tab, "Tab stays in the preview");
    key(ui, Key::Return);
    assert!(
        ui.get_preview().editing,
        "second button is Edit ({})",
        edits.borrow()
    );
    *edits.borrow_mut() += 1;

    // Unsaved text: Esc asks, Esc again goes back to the text, and only the button discards.
    key(ui, "x");
    assert_ne!(
        ui.get_preview_edit_body(),
        ui.get_preview_edit_initial_body()
    );
    key(ui, Key::Escape);
    assert!(ui.get_preview_edit_confirm_discard());
    key(ui, Key::Escape);
    assert!(!ui.get_preview_edit_confirm_discard());
    assert!(ui.get_preview().editing);
    let body = ui.get_preview_edit_body();
    key(ui, "y");
    assert_ne!(
        ui.get_preview_edit_body(),
        body,
        "typing goes on in the text"
    );
    key(ui, Key::Escape);
    assert!(
        problems(ui.window()).is_empty(),
        "{:?}",
        problems(ui.window())
    );
    key(ui, Key::Tab);
    key(ui, Key::Return);
    assert!(!ui.get_preview().editing, "Discard changes");

    // The Shelf has the keyboard again: arrows and Esc work.
    let before = ui.get_focused_card_index();
    key(ui, Key::RightArrow);
    assert_eq!(ui.get_focused_card_index(), before + 1);
    if ui.get_preview().active {
        key(ui, Key::Tab);
        key(ui, Key::Escape);
        assert!(
            !ui.get_preview().active,
            "Esc from a preview button closes the preview"
        );
    }
    key(ui, Key::LeftArrow);
    assert_eq!(ui.get_focused_card_index(), before);
}

#[test]
fn an_opened_preview_leaves_the_keyboard_on_the_cards() {
    let ctrl = shelf(ShelfEdge::Top);
    let ui = ctrl.window();
    let log = Rc::new(RefCell::new(Vec::new()));
    let (copies, enters) = (Rc::clone(&log), Rc::clone(&log));
    ui.on_preview_copy(move || copies.borrow_mut().push("button"));
    ui.on_key_enter(move || enters.borrow_mut().push("card"));
    focus_card(ui, CardKind::Text, false);
    for _ in 0..2 {
        key(ui, " ");
        key(ui, Key::Return);
        key(ui, Key::Tab);
        key(ui, Key::Return);
        key(ui, Key::Escape);
        assert!(!ui.get_preview().active);
        key(ui, Key::Return);
    }
    assert_eq!(
        *log.borrow(),
        ["card", "button", "card", "card", "button", "card"]
    );
}

#[test]
fn f6_walks_through_the_parts_and_shift_arrows_select() {
    let ctrl = shelf(ShelfEdge::Top);
    let ui = ctrl.window();
    key(ui, Key::F6);
    assert_eq!(ui.get_nav_region(), 2, "buttons");
    assert_eq!(label_at(ui, pointed_at(ui)), "New clip");
    key(ui, Key::F6);
    key(ui, "z");
    assert_eq!(ui.get_search_query(), "z", "search");
    key(ui, Key::Backspace);
    key(ui, Key::F6);
    assert_eq!(ui.get_nav_region(), 1, "pills");
    key(ui, Key::F6);
    assert_eq!(ui.get_nav_region(), 0, "cards");
    chord(ui, Key::Shift, Key::F6);
    assert_eq!(ui.get_nav_region(), 1);
    key(ui, Key::DownArrow);

    key(ui, Key::Home);
    chord(ui, Key::Shift, Key::RightArrow);
    chord(ui, Key::Shift, Key::RightArrow);
    assert_eq!(ui.get_selected_count(), 3);
    assert_eq!(ui.get_focused_card_index(), 2);
    key(ui, Key::RightArrow);
    assert_eq!(ui.get_selected_count(), 1);

    let starred = Rc::new(RefCell::new(None));
    let id = Rc::clone(&starred);
    ui.on_card_favorite(move |card| *id.borrow_mut() = Some(card));
    chord(ui, Key::Control, "d");
    assert_eq!(
        *starred.borrow(),
        Some(ui.get_visible_cards().row_data(3).unwrap().id)
    );
}

#[test]
fn a_failed_send_can_be_retried_from_the_keyboard() {
    let ctrl = shelf(ShelfEdge::Top);
    let ui = ctrl.window();
    let mut status = ui.get_send_status();
    status.active = true;
    status.finished = true;
    status.is_error = true;
    status.can_retry = true;
    status.state_label = "Couldn't send to a".into();
    ui.set_send_status(status);
    fit(ui);
    let retried = Rc::new(RefCell::new(0));
    let count = Rc::clone(&retried);
    ui.on_retry_send(move || *count.borrow_mut() += 1);
    key(ui, Key::F6);
    assert_eq!(label_at(ui, pointed_at(ui)), "Retry");
    key(ui, Key::Return);
    assert_eq!(*retried.borrow(), 1);
    key(ui, Key::RightArrow);
    assert_eq!(label_at(ui, pointed_at(ui)), "Dismiss send error");
}

#[test]
fn a_side_shelf_reaches_its_pills_from_the_first_card() {
    let ctrl = shelf(ShelfEdge::Left);
    let ui = ctrl.window();
    key(ui, Key::DownArrow);
    key(ui, Key::UpArrow);
    assert_eq!(ui.get_nav_region(), 0);
    key(ui, Key::UpArrow);
    assert_eq!(ui.get_nav_region(), 1);
    key(ui, Key::DownArrow);
    assert_eq!(ui.get_nav_region(), 0);
    assert_eq!(ui.get_focused_card_index(), 0);
}
