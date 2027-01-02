//! Locked collections from the user's side: locking, opening and closing, and a device the
//! key has not reached yet. By mouse, by keyboard and by screen reader.

mod a11y;
mod locked_api;

use std::{
    rc::Rc,
    sync::{
        atomic::Ordering::SeqCst,
        mpsc::{channel, Receiver, Sender},
        Arc, Mutex,
    },
    time::Duration,
};

use a11y::{key, problems, tree};
use cloudwind_shelf_core::{CategoryId, ItemStore, ShelfApi, ShelfEdge};
use cloudwind_shelf_ui::{
    slint::{
        self,
        platform::{
            software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
            EventLoopProxy, Key, Platform, WindowAdapter, WindowEvent,
        },
        ComponentHandle, LogicalSize, Model,
    },
    ShelfController, ShelfWindow,
};
use locked_api::{LockedApi, NOW};

type Event = Box<dyn FnOnce() + Send>;

/// Runs what other threads hand to the UI when the test asks for it.
struct Headless(Sender<Event>);

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer))
    }
    fn new_event_loop_proxy(&self) -> Option<Box<dyn EventLoopProxy>> {
        Some(Box::new(Proxy(Mutex::new(self.0.clone()))))
    }
}

struct Proxy(Mutex<Sender<Event>>);

impl EventLoopProxy for Proxy {
    fn quit_event_loop(&self) -> Result<(), slint::EventLoopError> {
        Ok(())
    }
    fn invoke_from_event_loop(&self, event: Event) -> Result<(), slint::EventLoopError> {
        let _ = self.0.lock().unwrap().send(event);
        Ok(())
    }
}

struct Shelf {
    api: Arc<LockedApi>,
    ctrl: ShelfController,
    events: Receiver<Event>,
}

impl Shelf {
    fn new() -> Self {
        let (sender, events) = channel();
        slint::platform::set_platform(Box::new(Headless(sender))).expect("one test, one platform");
        let api = Arc::new(LockedApi::new());
        let ctrl = ShelfController::attach_deterministic(
            ShelfWindow::new().unwrap(),
            Arc::clone(&api) as Arc<dyn ShelfApi>,
            NOW,
        );
        ctrl.set_reduced_motion(true);
        ctrl.set_position(ShelfEdge::Top, 1280.0, 720.0);
        ctrl.select_tab("history");
        let shelf = Self { api, ctrl, events };
        shelf.fit();
        shelf.ui().window().show().unwrap();
        shelf.ui().set_keyboard_active(true);
        shelf.ui().invoke_focus_cards();
        shelf
    }

    fn ui(&self) -> &ShelfWindow {
        self.ctrl.window()
    }

    fn fit(&self) {
        let ui = self.ui();
        slint::platform::update_timers_and_animations();
        // Slint builds menus and sheets that just opened when the next event comes.
        ui.window().dispatch_event(WindowEvent::PointerExited);
        ui.window().set_size(LogicalSize::new(
            ui.get_shelf_canvas_width(),
            ui.get_shelf_canvas_height(),
        ));
    }

    /// The answer of the thread that asked the system.
    fn answer(&self) {
        assert!(self.ui().get_secret_auth_in_flight(), "nothing was asked");
        while self.ui().get_secret_auth_in_flight() {
            let event = self.events.recv_timeout(Duration::from_secs(20));
            event.expect("an answer")();
        }
        self.fit();
    }

    fn lock_of(&self, name: &str) -> i32 {
        let tabs = self.ui().get_tabs();
        let tab = tabs.iter().find(|tab| tab.label == name);
        tab.expect("the collection").lock
    }

    fn cards(&self) -> Vec<String> {
        let mut cards: Vec<String> = self
            .ui()
            .get_visible_cards()
            .iter()
            .map(|card| card.body_text.to_string())
            .collect();
        cards.sort();
        cards
    }

    fn press(&self, label: &str) {
        self.fit();
        let found = tree(self.ui().window());
        assert!(problems(self.ui().window()).is_empty());
        let node = found.iter().find(|node| node.label == label);
        let there = || found.iter().map(|node| &node.label).collect::<Vec<_>>();
        node.unwrap_or_else(|| panic!("no \"{label}\" in {:?}", there()))
            .press();
        self.fit();
    }

    fn menu(&self, name: &str, rows: &[&str]) {
        let ui = self.ui();
        let slot = ui.get_tabs().iter().position(|tab| tab.label == name);
        ui.invoke_open_pill_menu_for_slot(slot.expect("the collection") as i32, 200.0, 80.0);
        self.fit();
        for row in rows {
            self.press(row);
        }
    }
}

#[test]
fn lock_open_and_close() {
    let shelf = Shelf::new();
    let (ui, api) = (shelf.ui(), &shelf.api);
    let keys = CategoryId::from("Keys");
    let both = ["Router: correct horse battery", "sk-live-51H8xKeQ"];

    // History is off here, but All has a card, so nothing asks to turn it on.
    assert_eq!(ui.get_empty_action(), "");
    assert_eq!(shelf.lock_of("Keys"), 0);

    // Closing the question of the system changes nothing and complains about nothing.
    api.allow.store(false, SeqCst);
    shelf.menu("Keys", &["Lock…", "Lock"]);
    shelf.answer();
    assert_eq!(shelf.lock_of("Keys"), 0);
    assert!(!ui.get_toast_shown());

    api.allow.store(true, SeqCst);
    shelf.menu("Keys", &["Lock…", "Lock"]);
    shelf.answer();
    assert_eq!(shelf.lock_of("Keys"), 1);

    // Its items left All and search. Choosing the pill asks; the button and Enter ask again.
    ui.set_search_query("router".into());
    ui.invoke_search_changed("router".into());
    assert_eq!(ui.get_total_card_count(), 0);
    api.allow.store(false, SeqCst);
    ui.invoke_tab_selected("Keys".into());
    shelf.answer();
    api.asked.store(0, SeqCst);
    assert_eq!(ui.get_empty_title(), "Keys is locked");
    shelf.press("Unlock");
    shelf.answer();
    assert_eq!(shelf.lock_of("Keys"), 1);
    api.allow.store(true, SeqCst);
    ui.invoke_focus_cards();
    key(ui, Key::Return);
    shelf.answer();
    assert_eq!(api.asked.load(SeqCst), 2);
    assert_eq!(shelf.lock_of("Keys"), 2);
    assert_eq!(shelf.cards(), both);
    assert!(ui.get_visible_cards().iter().all(|card| card.in_locked));
    ui.invoke_search_changed("router".into());
    assert_eq!(shelf.cards(), both[..1]);
    ui.invoke_search_changed("".into());

    // Everything there is encrypted, so its cards offer no "Protect".
    let card = ui.get_visible_cards().row_data(0).unwrap();
    ui.invoke_open_card_menu(card, 200.0, 120.0, false);
    shelf.fit();
    let rows = tree(ui.window());
    assert!(rows.iter().any(|node| node.label == "Collections"));
    assert!(rows.iter().all(|node| node.label != "Protect"));
    assert!(problems(ui.window()).is_empty());
    ui.set_category_menu_open(false);

    shelf.ctrl.suspend();
    shelf.ctrl.resume();
    assert_eq!(shelf.lock_of("Keys"), 1, "closing the Shelf locks");
    shelf.menu("Keys", &["Unlock"]);
    shelf.answer();
    shelf.menu("Keys", &["Lock now"]);
    assert_eq!(shelf.lock_of("Keys"), 1);

    // The collection came before its key: it says so and asks nothing.
    api.no_key.store(true, SeqCst);
    ui.invoke_tab_selected("Work".into());
    ui.invoke_tab_selected("Keys".into());
    api.note("something new", Some("Work"), 10);
    shelf.ctrl.suspend();
    shelf.ctrl.resume();
    ui.invoke_tab_selected("Keys".into());
    assert!(!ui.get_secret_auth_in_flight());
    assert_eq!(shelf.lock_of("Keys"), 3);
    assert_eq!(ui.get_empty_title(), "Keys is locked");
    assert!(ui.get_empty_subtitle().contains("on the way"));
    assert_eq!(ui.get_empty_action(), "");
    shelf.menu("Keys", &[]);
    let rows = tree(ui.window());
    assert!(rows.iter().any(|node| node.label == "Delete collection"));
    let gone = ["Lock…", "Unlock", "Lock now", "Remove lock"];
    assert!(rows.iter().all(|node| !gone.contains(&node.label.as_str())));
    ui.set_pill_menu_open(false);
    api.no_key.store(false, SeqCst);
    shelf.ctrl.suspend();
    shelf.ctrl.resume();

    // Removing the lock brings everything back; deleting a locked one takes it along.
    shelf.menu("Keys", &["Remove lock"]);
    shelf.answer();
    assert_eq!(shelf.lock_of("Keys"), 0);
    assert_eq!(shelf.cards(), both);
    shelf.menu("Keys", &["Lock…", "Lock"]);
    shelf.answer();
    let left = api.store.counts().clipboard;
    shelf.menu("Keys", &["Delete collection", "Delete"]);
    shelf.answer();
    assert!(ui.get_tabs().iter().all(|tab| tab.label != "Keys"));
    assert!(api.store.categories().iter().all(|c| c.id != keys));
    assert_eq!(api.store.counts().clipboard, left, "nothing came into All");

    clearing_asks_and_keeps_what_is_starred(&shelf);
}

// Part of the one test, because a process has one platform.
fn clearing_asks_and_keeps_what_is_starred(shelf: &Shelf) {
    let (ui, api) = (shelf.ui(), &shelf.api);
    let work = CategoryId::from("Work");
    api.note("one", Some("Work"), 20);
    api.note("two", Some("Work"), 30);
    shelf.ctrl.suspend();
    shelf.ctrl.resume();
    let inside = || {
        let query = cloudwind_shelf_core::Query::Category(work.clone());
        api.store.list(&query, 100, 0)
    };
    let all = inside();
    assert!(all.len() > 1);
    api.store.set_favorite(&all[0].id, true).unwrap();

    // The question can be left without an answer.
    shelf.menu("Work", &["Clear…", "Clear…"]);
    assert_eq!(inside().len(), all.len());
    ui.set_pill_menu_open(false);

    shelf.menu("Work", &["Clear…", "Only here"]);
    shelf.answer();
    let left: Vec<_> = inside().into_iter().map(|item| item.id).collect();
    assert_eq!(left, [all[0].id.clone()]);
    assert_eq!(ui.get_toast_text(), "Cleared · starred kept");
    let gone = |item: &cloudwind_shelf_core::Item| api.store.get(&item.id).is_none();
    assert!(!all.iter().any(gone), "they are also in All");

    api.store.set_favorite(&all[0].id, false).unwrap();
    shelf.menu("Work", &["Clear…", "Everywhere"]);
    shelf.answer();
    assert!(gone(&all[0]));
    assert_eq!(ui.get_toast_text(), "Cleared");
    assert!(api.store.categories().iter().any(|c| c.id == work));
}
