//! The whole page with a small library in memory behind it: choosing, deleting, sorting, previews,
//! menus and locked collections, with the mouse calls and keys the window makes.

use std::sync::mpsc;

use slint::platform::Key;

use super::*;
use crate::accessibility_tests::{audit, chord, focus_name, key, settle, tab_to, Headless};
use crate::DesktopTheme;

#[derive(Default)]
struct World {
    items: Vec<Value>,
    lock: &'static str,
    posts: Vec<String>,
}

#[derive(Clone, Default)]
struct Fake(Arc<Mutex<World>>);

impl Backend for Fake {
    fn get(&self, path: &str) -> anyhow::Result<Vec<u8>> {
        let world = self.0.lock().unwrap();
        let (path, query) = path.split_once('?').unwrap_or((path, ""));
        let param = |key: &str| {
            query.split('&').find_map(|pair| pair.strip_prefix(key)?.strip_prefix('=')).unwrap_or("").replace("%3A", ":").replace("%20", " ")
        };
        let value = match path {
            "/api/settings" => json!({ "shelf": { "clipboard_capture": true } }),
            "/api/shelf/devices" => json!([{ "id": "phone", "alias": "Pixel", "online": true, "can_send": true }]),
            "/api/shelf/overview" => json!({
                "counts": { "history": world.items.len(), "favorites": 0, "quick_send": 0 },
                "all": { "shared": true, "cloud": false },
                "categories": [
                    { "id": "work", "name": "Work", "count": 0 },
                    { "id": "safe", "name": "Safe", "count": 0, "lock": world.lock },
                ],
                "colors": [{ "name": "Navy", "hex": "#1A2B45" }],
            }),
            "/api/shelf/items" => {
                let (tab, kind, search) = (param("tab"), param("type"), param("q"));
                let found: Vec<&Value> = world
                    .items
                    .iter()
                    .filter(|item| match tab.strip_prefix("cat:") {
                        Some("safe") => world.lock == "open",
                        Some(id) => item["categories"].as_array().unwrap().iter().any(|c| c == id),
                        None => tab != "favorites" || item["favorite"] == true,
                    })
                    .filter(|item| kind.is_empty() || item["kind"] == kind.as_str())
                    .filter(|item| item["text"].as_str().unwrap().contains(&search))
                    .collect();
                let (offset, limit): (usize, usize) = (param("offset").parse()?, param("limit").parse()?);
                let page: Vec<&Value> = found.iter().skip(offset).take(limit).copied().collect();
                json!({ "total": found.len(), "offset": offset, "items": page })
            }
            _ => {
                let id = path.strip_prefix("/api/shelf/items/").unwrap_or_default();
                let item = world.items.iter().find(|item| item["id"] == id);
                let Some(item) = item else {
                    return Err(anyhow::anyhow!(backend::ApiError { status: 404, message: "not_found".into() }));
                };
                let mut detail = item.clone();
                detail["full_text"] = item["text"].clone();
                detail["truncated"] = json!(false);
                detail["path"] = Value::Null;
                detail["file_exists"] = json!(true);
                detail
            }
        };
        Ok(serde_json::to_vec(&value)?)
    }

    fn post(&self, path: &str, body: &Value) -> anyhow::Result<Vec<u8>> {
        let mut world = self.0.lock().unwrap();
        let path = path.strip_prefix("/api/shelf/").unwrap_or(path);
        world.posts.push(format!("{path} {body}"));
        match path.split('/').collect::<Vec<_>>().as_slice() {
            ["items", id, "delete"] => world.items.retain(|item| item["id"] != *id),
            ["items", id, "favorite"] => {
                let item = world.items.iter_mut().find(|item| item["id"] == *id).unwrap();
                item["favorite"] = body["favorite"].clone();
            }
            ["items", id, "category"] => {
                let item = world.items.iter_mut().find(|item| item["id"] == *id).unwrap();
                let categories = item["categories"].as_array_mut().unwrap();
                categories.retain(|c| *c != body["remove"]);
                if !body["add"].is_null() {
                    categories.push(body["add"].clone());
                }
            }
            ["categories", "safe", "unlock"] => world.lock = "open",
            ["close-locked"] => world.lock = "closed",
            ["categories"] => return Ok(b"{\"id\":\"made\"}".to_vec()),
            _ => {}
        }
        Ok(b"{}".to_vec())
    }

    fn wait_events(&self, since: u64) -> anyhow::Result<u64> {
        if since > 0 {
            std::thread::sleep(Duration::from_secs(600));
        }
        Ok(1)
    }
}

struct Page {
    ui: MainWindow,
    lib: Rc<Library>,
    fake: Fake,
    work: mpsc::Receiver<Box<dyn FnOnce() + Send>>,
}

impl Page {
    /// `count` texts, "item 0" is the newest.
    fn new(count: usize) -> Self {
        let _ = slint::platform::set_platform(Box::new(Headless));
        let ui = MainWindow::new().unwrap();
        let fake = Fake::default();
        {
            let mut world = fake.0.lock().unwrap();
            world.lock = "closed";
            world.items = (0..count)
                .map(|i| {
                    json!({
                        "id": format!("i{i}"), "kind": if i % 5 == 4 { "code" } else { "text" }, "lane": "clipboard",
                        "created_at": 100_000 - i, "expires_at": null, "favorite": false, "category": null,
                        "categories": [], "text": format!("item {i}"), "size": 6, "link_title": null,
                        "link_description": null, "link_image_kind": null, "has_thumb": false, "mime": null,
                        "source_app": "Notes", "has_icon": false, "source_device": "pc",
                    })
                })
                .collect();
        }
        let (send, work) = mpsc::channel::<Box<dyn FnOnce() + Send>>();
        let send = Mutex::new(send);
        let post: Poster = Arc::new(move |f| send.lock().unwrap().send(f).is_ok());
        let lib = install(&ui, Arc::new(fake.clone()), post);
        ui.show().unwrap();
        ui.window().set_size(slint::LogicalSize::new(1180.0, 760.0));
        let page = Page { ui, lib, fake, work };
        page.rest();
        page
    }

    /// Until everything that was started has come back.
    fn rest(&self) {
        settle(&self.ui);
        while let Ok(job) = self.work.recv_timeout(Duration::from_millis(60)) {
            job();
            settle(&self.ui);
        }
    }

    fn state(&self) -> LibraryState<'_> {
        self.ui.global::<LibraryState>()
    }

    fn click(&self, id: &str, add: bool, range: bool) {
        self.state().invoke_card_clicked(id.into(), add, range);
    }

    fn chosen(&self) -> Vec<String> {
        self.lib.targets("")
    }

    /// The cards of the grid, in order.
    fn shown(&self) -> Vec<String> {
        let mut cards: Vec<LibCard> = self.state().get_cards().iter().filter(|card| !card.id.is_empty()).collect();
        cards.sort_by_key(|card| card.index);
        cards.into_iter().map(|card| card.id.into()).collect()
    }

    fn posts(&self) -> Vec<String> {
        std::mem::take(&mut self.fake.0.lock().unwrap().posts)
    }
}

#[test]
fn cards_are_chosen_as_in_a_file_manager() {
    let page = Page::new(12);
    assert_eq!(page.shown().len(), 12);
    page.click("i1", false, false);
    page.click("i3", true, false);
    assert_eq!(page.chosen(), ["i1", "i3"]);
    page.click("i6", false, true);
    assert_eq!(page.chosen(), ["i3", "i4", "i5", "i6"], "from the last card that was clicked");
    page.click("i4", true, false);
    assert_eq!(page.chosen(), ["i3", "i5", "i6"]);
    page.click("i8", false, false);
    assert_eq!(page.chosen(), ["i8"]);

    // The same with the keys: four cards in a row.
    key(&page.ui, Key::UpArrow);
    assert_eq!(page.chosen(), ["i4"]);
    chord(&page.ui, Key::Shift, Key::RightArrow);
    assert_eq!(page.chosen(), ["i4", "i5"]);
    chord(&page.ui, Key::Control, "a");
    assert_eq!(page.chosen().len(), 12);
    key(&page.ui, Key::Return);
    page.rest();
    let ids: Vec<String> = (0..12).map(|i| format!("\"i{i}\"")).collect();
    assert_eq!(page.posts(), [format!("copy {{\"ids\":[{}]}}", ids.join(","))]);
    key(&page.ui, Key::Escape);
    assert_eq!(page.state().get_selected_count(), 0);
}

#[test]
fn a_double_click_opens_every_kind_of_card() {
    let page = Page::new(8);
    let kinds = ["text", "link", "code", "image", "file", "color", "secret", "video"];
    for (item, kind) in page.fake.0.lock().unwrap().items.iter_mut().zip(kinds) {
        item["kind"] = json!(kind);
    }
    page.lib.reload(false);
    page.rest();
    let click = |x: f32, y: f32| {
        let position = slint::LogicalPosition::new(x, y);
        let button = slint::platform::PointerEventButton::Left;
        for event in [
            slint::platform::WindowEvent::PointerMoved { position },
            slint::platform::WindowEvent::PointerPressed { position, button },
            slint::platform::WindowEvent::PointerReleased { position, button },
        ] {
            page.ui.window().dispatch_event(event);
        }
        settle(&page.ui);
    };
    for (index, kind) in kinds.iter().enumerate() {
        let card = page.state().get_cards().iter().find(|card| card.index == index as i32).unwrap();
        let (x, y) = (220.0 + 28.0 + card.x + 60.0, 135.0 + card.y + 80.0);
        // Not a double click with the last one of the card before.
        std::thread::sleep(Duration::from_millis(600));
        click(x, y);
        assert_eq!(page.chosen(), [format!("i{index}")], "{kind}");
        assert!(!page.state().get_preview_open());
        click(x, y);
        page.rest();
        assert_eq!(page.state().get_preview().id, format!("i{index}"), "{kind}");
        assert!(page.state().get_preview_open(), "{kind}");
        key(&page.ui, Key::Escape);
        page.rest();
        assert!(!page.state().get_preview_open(), "{kind}");
    }
}

#[test]
fn all_of_a_long_list_can_be_chosen() {
    let page = Page::new(1234);
    assert_eq!(page.state().get_total(), 1234);
    assert!(page.lib.st.borrow().items.iter().flatten().count() < 300, "only what is near the screen is loaded");
    key(&page.ui, Key::End);
    // It scrolls there.
    std::thread::sleep(Duration::from_millis(200));
    page.rest();
    assert_eq!(page.chosen(), ["i1233"]);
    chord(&page.ui, Key::Control, "a");
    page.rest();
    assert_eq!(page.chosen().len(), 1234);
    assert_eq!(page.chosen()[1233], "i1233");
}

#[test]
fn a_delete_can_be_undone_until_it_is_done() {
    let page = Page::new(8);
    page.click("i2", false, false);
    page.click("i3", true, false);
    key(&page.ui, Key::Delete);
    assert_eq!(page.shown(), ["i0", "i1", "i4", "i5", "i6", "i7"]);
    assert_eq!((page.state().get_deleted_count(), page.state().get_total()), (2, 6));
    page.rest();
    assert!(page.posts().is_empty(), "nothing is deleted yet");
    page.state().invoke_undo_delete();
    assert_eq!((page.shown().len(), page.state().get_deleted_count()), (8, 0));

    page.state().invoke_action("delete".into(), "i0".into());
    page.lib.reload(false);
    page.rest();
    assert_eq!(page.shown()[0], "i1", "a refresh does not bring it back");
    page.lib.delete_now();
    assert_eq!(page.shown()[0], "i1");
    page.rest();
    assert_eq!((page.shown()[0].as_str(), page.state().get_total()), ("i1", 7));
    assert_eq!(page.posts(), ["items/i0/delete {\"place\":\"all\"}"]);

    // What still waits is deleted when the window closes.
    page.state().invoke_action("delete".into(), "i1".into());
    page.lib.finish();
    assert_eq!(page.posts(), ["items/i1/delete {\"place\":\"all\"}"]);
}

#[test]
fn starred_items_are_not_deleted() {
    let page = Page::new(3);
    page.state().invoke_action("star".into(), "i1".into());
    page.rest();
    page.click("i0", false, false);
    page.click("i1", true, false);
    key(&page.ui, Key::Delete);
    assert_eq!(page.shown(), ["i1", "i2"]);
}

#[test]
fn the_preview_goes_through_the_list_and_back() {
    let page = Page::new(5);
    page.click("i1", false, false);
    key(&page.ui, " ");
    page.rest();
    let state = page.state();
    assert!(state.get_preview_open());
    assert_eq!((state.get_preview().title.as_str(), state.get_preview().loading), ("item 1", false));
    key(&page.ui, Key::RightArrow);
    page.rest();
    assert_eq!(state.get_preview().body, "item 2");
    assert!(state.get_has_previous() && state.get_has_next());
    audit(&page.ui, "a preview");

    // The next one takes the place of a deleted one.
    state.invoke_action("delete".into(), "i2".into());
    page.rest();
    assert_eq!(state.get_preview().id, "i3");
    state.invoke_step_preview(1);
    page.rest();
    assert_eq!(state.get_preview().id, "i4");
    assert!(!state.get_has_next());
    state.invoke_close_preview();
    assert_eq!(page.chosen(), ["i4"], "the card that was looked at last is the chosen one");
    settle(&page.ui);
    key(&page.ui, Key::LeftArrow);
    assert_eq!(page.chosen(), ["i3"], "and the arrow keys go on from it");
}

#[test]
fn items_go_into_collections_from_the_menu() {
    let page = Page::new(6);
    page.click("i0", false, false);
    page.click("i1", true, false);
    let state = page.state();
    state.invoke_card_menu("i1".into(), 300.0, 300.0);
    settle(&page.ui);
    // Down to "Collections", in, and the first one: with the keys.
    let rows = || state.get_menu().iter().map(|row| row.label.to_string()).collect::<Vec<_>>();
    let at = rows().iter().filter(|label| !label.is_empty()).position(|label| label == "Collections").unwrap();
    for _ in 0..=at {
        key(&page.ui, Key::DownArrow);
    }
    key(&page.ui, Key::Return);
    settle(&page.ui);
    assert_eq!(rows()[..3], ["Collections", "Work", "Safe"]);
    state.invoke_pick_menu("cat:work".into());
    assert!(state.get_menu().row_data(1).unwrap().checked && state.get_menu_open());
    page.rest();
    assert_eq!(page.posts(), ["items/i0/category {\"add\":\"work\"}", "items/i1/category {\"add\":\"work\"}"]);
    state.invoke_pick_menu("cat:work".into());
    page.rest();
    assert!(!state.get_menu().row_data(1).unwrap().checked);
    assert_eq!(page.posts().len(), 2);
    key(&page.ui, Key::Escape);
    assert!(!state.get_menu_open());
    settle(&page.ui);
    key(&page.ui, Key::Escape);
    assert_eq!(state.get_selected_count(), 0, "the keys belong to the grid again");

    // Dropped on a name, and into one that is made for it.
    state.invoke_drop_on_tab("i5".into(), "cat:work".into());
    page.rest();
    state.invoke_select_tab("cat:work".into());
    page.rest();
    assert_eq!((page.shown(), state.get_title().as_str()), (vec!["i5".to_owned()], "Work"));
    page.posts();
    state.invoke_open_menu("add".into(), "i5".into(), 0.0, 0.0);
    state.invoke_pick_menu("new-collection".into());
    settle(&page.ui);
    assert_eq!((state.get_naming().as_str(), focus_name(&page.ui).as_str()), ("new", "TextInput Name of the collection"));
    for letter in [" ", "T", "r", "i", "p", "s", " "] {
        key(&page.ui, letter);
    }
    key(&page.ui, Key::Return);
    page.rest();
    assert_eq!(page.posts(), ["categories {\"name\":\"Trips\"}", "items/i5/category {\"add\":\"made\"}"]);
}

#[test]
fn a_collection_is_renamed_in_place() {
    let page = Page::new(2);
    let state = page.state();
    let rename = || {
        state.invoke_open_menu("tab".into(), "cat:work".into(), 0.0, 0.0);
        settle(&page.ui);
        for _ in 0..1 {
            key(&page.ui, Key::DownArrow);
        }
        key(&page.ui, Key::Return);
        page.rest();
        assert_eq!((state.get_naming().as_str(), focus_name(&page.ui).as_str()), ("cat:work", "TextInput Name of the collection"));
    };
    rename();
    for letter in ["J", "o", "b", "s"] {
        key(&page.ui, letter);
    }
    key(&page.ui, Key::Return);
    page.rest();
    assert_eq!((state.get_naming().as_str(), page.posts()), ("", vec!["categories/work/rename {\"name\":\"Jobs\"}".to_owned()]));

    // The same with the mouse, which has to let go of the menu before the field is there.
    state.invoke_open_menu("tab".into(), "cat:work".into(), 80.0, 300.0);
    page.rest();
    let position = slint::LogicalPosition::new(150.0, 320.0);
    let button = slint::platform::PointerEventButton::Left;
    page.ui.window().dispatch_event(slint::platform::WindowEvent::PointerMoved { position });
    page.ui.window().dispatch_event(slint::platform::WindowEvent::PointerPressed { position, button });
    settle(&page.ui);
    page.ui.window().dispatch_event(slint::platform::WindowEvent::PointerReleased { position, button });
    page.rest();
    assert_eq!((state.get_naming().as_str(), focus_name(&page.ui).as_str()), ("cat:work", "TextInput Name of the collection"));
    key(&page.ui, "M");
    key(&page.ui, Key::Return);
    page.rest();
    assert_eq!((state.get_naming().as_str(), page.posts()), ("", vec!["categories/work/rename {\"name\":\"M\"}".to_owned()]));

    // Esc leaves the name, a click elsewhere keeps what was typed. Both once.
    rename();
    key(&page.ui, "X");
    key(&page.ui, Key::Escape);
    page.rest();
    assert_eq!((state.get_naming().as_str(), page.posts()), ("", vec![]));
    rename();
    key(&page.ui, "Y");
    state.set_focus_serial(state.get_focus_serial() + 1);
    page.rest();
    assert_eq!((state.get_naming().as_str(), page.posts()), ("", vec!["categories/work/rename {\"name\":\"Y\"}".to_owned()]));
}

#[test]
fn all_and_every_collection_have_their_two_switches() {
    let page = Page::new(2);
    let state = page.state();
    let rows: Vec<_> = state.get_sync_rows().iter().map(|row| (row.id.to_string(), row.shared, row.cloud, row.locked)).collect();
    assert_eq!(rows, [
        ("history".to_owned(), true, false, false),
        ("cat:work".to_owned(), true, true, false),
        ("cat:safe".to_owned(), true, true, true),
    ]);
    assert_eq!(state.get_sync_summary(), "Everything");
    state.invoke_set_synced("history".into(), false);
    state.invoke_set_synced("cat:work".into(), false);
    state.invoke_set_backed_up("history".into(), true, false);
    page.rest();
    let mut posts = page.posts();
    posts.sort();
    assert_eq!(posts, [
        "categories/all/cloud {\"cloud\":true,\"remove\":false}",
        "categories/all/shared {\"shared\":false}",
        "categories/work/shared {\"shared\":false}",
    ]);
    // The same behind a right click on All.
    state.invoke_open_menu("tab".into(), "history".into(), 0.0, 0.0);
    let labels: Vec<_> = state.get_menu().iter().map(|row| (row.label.to_string(), row.checked)).collect();
    assert_eq!(labels, [("Sync with your devices".to_owned(), true)]);
    state.invoke_pick_menu("sync".into());
    page.rest();
    assert_eq!(page.posts(), ["categories/all/shared {\"shared\":false}"]);
}

#[test]
fn clearing_a_collection_asks_first() {
    let page = Page::new(2);
    let state = page.state();
    let has = |id: &str| state.get_menu().iter().any(|row| row.id == id);
    state.invoke_open_menu("tab".into(), "cat:work".into(), 0.0, 0.0);
    state.invoke_pick_menu("page:clear".into());
    page.rest();
    assert!(page.posts().is_empty() && has("clear-collection:here"));
    state.invoke_pick_menu("clear-collection:everywhere".into());
    page.rest();
    assert_eq!(page.posts(), ["categories/work/clear {\"everywhere\":true}"]);
    // What is in a closed one can't be seen, so there is nothing to clear.
    state.invoke_open_menu("tab".into(), "cat:safe".into(), 0.0, 0.0);
    assert!(has("page:delete") && !has("page:clear"));
}

#[test]
fn filters_and_search_narrow_the_list() {
    let page = Page::new(10);
    let state = page.state();
    state.invoke_select_type("code".into());
    page.rest();
    assert_eq!(page.shown(), ["i4", "i9"]);
    state.invoke_select_type("link".into());
    page.rest();
    assert_eq!((state.get_total(), state.get_empty_action().as_str()), (0, "Show everything"));
    state.invoke_empty_clicked();
    page.rest();
    assert_eq!(state.get_total(), 10);
    chord(&page.ui, Key::Control, "f");
    for letter in ["m", " ", "3"] {
        key(&page.ui, letter);
    }
    std::thread::sleep(SEARCH_DEBOUNCE + Duration::from_millis(20));
    page.rest();
    assert_eq!(page.shown(), ["i3"]);
    key(&page.ui, Key::DownArrow);
    assert_eq!(page.chosen(), ["i3"]);
    // Esc: first the chosen card, then the search.
    key(&page.ui, Key::Escape);
    key(&page.ui, Key::Escape);
    page.rest();
    assert_eq!((state.get_total(), state.get_search().as_str()), (10, ""));
}

#[test]
fn a_locked_collection_closes_when_it_is_left() {
    let page = Page::new(4);
    let state = page.state();
    state.invoke_select_tab("cat:safe".into());
    page.rest();
    assert_eq!((state.get_total(), state.get_empty_title().as_str()), (0, "Safe is locked"));
    state.invoke_empty_clicked();
    page.rest();
    assert_eq!(state.get_total(), 4);
    page.posts();
    state.invoke_select_tab("history".into());
    page.rest();
    assert!(page.posts().contains(&"close-locked {}".to_owned()));
    assert_eq!(page.fake.0.lock().unwrap().lock, "closed");
}

#[test]
fn a_note_stays_in_the_editor_until_it_is_saved() {
    let page = Page::new(3);
    let state = page.state();
    chord(&page.ui, Key::Control, "n");
    settle(&page.ui);
    assert!(state.get_editor_open());
    audit(&page.ui, "a new note");
    state.invoke_save_editor("new".into(), "".into(), "".into(), "  ".into());
    page.rest();
    assert!(state.get_editor_open() && page.posts().is_empty());
    state.invoke_save_editor("new".into(), "".into(), " Plan ".into(), "Text".into());
    page.rest();
    assert!(!state.get_editor_open());
    assert_eq!(page.posts(), ["items {\"category\":null,\"custom_title\":\"Plan\",\"text\":\"Text\"}"]);

    page.click("i1", false, false);
    settle(&page.ui);
    chord(&page.ui, Key::Control, "e");
    page.rest();
    assert_eq!((state.get_editor_mode().as_str(), state.get_editor_body().as_str()), ("edit", "item 1"));
}

#[test]
fn the_page_works_without_a_mouse() {
    let page = Page::new(6);
    key(&page.ui, Key::Tab);
    tab_to(&page.ui, "List All");
    assert_eq!(page.chosen(), ["i0"], "the arrow keys have somewhere to start");
    // The bar with what can be done comes up.
    std::thread::sleep(Duration::from_millis(220));
    for dark in [false, true] {
        page.ui.global::<DesktopTheme>().set_dark(dark);
        audit(&page.ui, "the library");
    }
    page.state().invoke_clear_selection();
    let sidebar = page.ui.global::<crate::SidebarState>();
    tab_to(&page.ui, "Button Show only the icons");
    key(&page.ui, " ");
    settle(&page.ui);
    assert!(sidebar.get_compact());
    audit(&page.ui, "the narrow sidebar");
    tab_to(&page.ui, "Tab Work");
    key(&page.ui, Key::Return);
    page.rest();
    assert_eq!(page.state().get_title(), "Work");
    assert_eq!(focus_name(&page.ui), "Tab Work");
}
