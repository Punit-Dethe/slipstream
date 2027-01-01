//! The menus of the Library: of cards, of collections, and the ones that open from a button.

use serde_json::{json, Value};
use slint::{ComponentHandle, Model, VecModel};

use super::{
    CategoryDto,
    backend::{self, error_text, Summary},
    cards, format, sync_model, unlock_name, Library, State,
};
use crate::{LibMenuRow, LibraryState};

pub(super) struct Menu {
    /// "card", "more" (in the preview), "add", "send", "where" or "tab".
    kind: String,
    /// The collection of a "tab" menu.
    owner: String,
    /// The items it is about.
    ids: Vec<String>,
    /// The page that is open inside of it.
    page: Option<&'static str>,
}

fn row(id: &str, icon: &str, label: &str) -> LibMenuRow {
    LibMenuRow { id: id.into(), icon: icon.into(), label: label.into(), enabled: true, ..Default::default() }
}

fn submenu(id: &str, icon: &str, label: &str) -> LibMenuRow {
    LibMenuRow { submenu: true, ..row(id, icon, label) }
}

fn line() -> LibMenuRow {
    LibMenuRow { kind: "line".into(), ..Default::default() }
}

fn text(label: &str) -> LibMenuRow {
    LibMenuRow { kind: "text".into(), label: label.into(), ..Default::default() }
}

fn danger(id: &str, icon: &str, label: &str) -> LibMenuRow {
    LibMenuRow { danger: true, ..row(id, icon, label) }
}

/// The next row that can be chosen, round and round.
pub(super) fn next_row(rows: &VecModel<LibMenuRow>, from: i32, by: i32) -> i32 {
    let count = rows.row_count() as i32;
    let mut at = if from < 0 && by < 0 { count } else { from };
    for _ in 0..count {
        at = (at + by).rem_euclid(count);
        let can = rows.row_data(at as usize).is_some_and(|row| row.enabled && (row.kind.is_empty() || row.kind == "back"));
        if can {
            return at;
        }
    }
    -1
}

fn card_rows(items: &[&Summary], tab: &str, in_preview: bool) -> Vec<LibMenuRow> {
    let mut rows = Vec::new();
    let any = |test: fn(&Summary) -> bool| items.iter().any(|item| test(item));
    let hidden = any(|item| item.secret_concealed);
    let quick = any(|item| item.lane == "quick_send");
    let one = match items {
        [item] => Some(*item),
        _ => None,
    };
    if !in_preview {
        rows.push(row("copy", "copy", "Copy"));
        if one.is_some() {
            rows.push(row("preview", "eye", "Preview"));
        }
    }
    if let Some(item) = one {
        let file_here = item.is_file() && !item.pending_file;
        if hidden {
            rows.push(row("unlock", "unlock", "Show"));
        } else {
            if !in_preview && (item.kind == "link" || file_here) {
                rows.push(row("open", "open", "Open"));
            }
            if item.pending_file {
                rows.push(row("download", "save", "Download"));
            }
            if file_here {
                rows.push(row("reveal", "folder", if cfg!(target_os = "macos") { "Show in Finder" } else { "Show in folder" }));
            }
            if item.lane == "quick_send" && item.expires_at.is_some() && item.mime.is_some() && !item.exported {
                rows.push(row("save", "save", "Save to this computer"));
            }
        }
        let editable = !hidden && matches!(item.kind.as_str(), "text" | "code");
        rows.push(row("edit", "edit", if editable { "Edit" } else { "Rename" }));
    }
    rows.push(line());
    if quick {
        rows.push(row("keep", "all", "Keep in All"));
    } else {
        let starred = items.iter().all(|item| item.favorite);
        if !in_preview {
            rows.push(row(if starred { "unstar" } else { "star" }, "star", if starred { "Remove the star" } else { "Star" }));
        }
    }
    rows.push(submenu("page:add", "add-to", "Collections"));
    if !hidden {
        rows.push(submenu("page:send", "send", "Send"));
    }
    if let Some(item) = one.filter(|item| item.lane != "quick_send" && !item.pending_file) {
        rows.push(if item.secret_concealed {
            row("unprotect", "unlock", "Remove the protection")
        } else {
            row("protect", "lock", "Protect")
        });
    }
    rows.push(line());
    rows.push(danger("delete", "trash", "Delete"));
    if tab != "quick_send" && any(|item| item.multiple_places) {
        rows.push(danger("delete-everywhere", "trash", "Delete everywhere"));
    }
    rows
}

fn add_rows(st: &State, items: &[&Summary], in_preview: bool) -> Vec<LibMenuRow> {
    let mut rows: Vec<LibMenuRow> = st
        .overview
        .categories
        .iter()
        .map(|category| {
            let tab = cards::collection(category, "");
            LibMenuRow {
                color: tab.color,
                has_color: tab.has_color,
                checked: !items.is_empty() && items.iter().all(|item| cards::is_in(item, &category.id)),
                ..row(&format!("cat:{}", category.id), if category.locked() { "lock" } else { "folder" }, &category.name)
            }
        })
        .collect();
    if rows.is_empty() {
        rows.push(text("You have no collections yet."));
    }
    // The name is typed in the sidebar, which the preview covers.
    if !in_preview {
        rows.push(line());
        rows.push(row("new-collection", "plus", "New collection"));
    }
    rows
}

fn send_rows(st: &State) -> Vec<LibMenuRow> {
    if st.devices.is_empty() {
        return vec![text("No other device yet. Add one under Devices.")];
    }
    st.devices
        .iter()
        .map(|device| LibMenuRow {
            enabled: device.can_send,
            detail: match (device.online, device.can_send) {
                (true, _) => "",
                (_, true) => "Later",
                _ => "Offline",
            }
            .into(),
            ..row(&format!("device:{}", device.id), "devices", &device.alias)
        })
        .collect()
}

fn where_rows(st: &State) -> Vec<LibMenuRow> {
    [("", "devices", "Anywhere"), ("here", "computer", "On this computer"), ("away", "cloud", "Not on this computer")]
        .into_iter()
        .map(|(id, icon, label)| LibMenuRow { checked: st.place == id, ..row(&format!("place:{id}"), icon, label) })
        .collect()
}

fn sync_choices(rows: &mut Vec<LibMenuRow>, st: &State, shared: bool, cloud: bool, locked: bool) {
    // A locked collection always syncs.
    if !locked {
        rows.push(LibMenuRow { checked: shared, ..row("sync", "sync", "Sync with your devices") });
    }
    if st.backed_up {
        rows.push(LibMenuRow {
            checked: cloud,
            enabled: shared,
            ..row(if cloud { "page:stop-backup" } else { "cloud-on" }, "cloud", "Back up to Google Drive")
        });
    }
}

fn stop_backup_rows() -> Vec<LibMenuRow> {
    vec![
        text("It stays on your devices either way."),
        row("cloud-keep", "cloud", "Keep what's in Drive"),
        danger("cloud-remove", "cloud-off", "Remove it from Drive"),
    ]
}

/// `tab`: a collection, or All with only its two switches.
fn tab_rows(st: &State, tab: &str, page: Option<&str>) -> Vec<LibMenuRow> {
    if let ("history", Some(all)) = (tab, st.overview.all) {
        if page == Some("stop-backup") {
            return stop_backup_rows();
        }
        let mut rows = Vec::new();
        sync_choices(&mut rows, st, all.shared, all.cloud, false);
        return rows;
    }
    let Some(category) = st.collection(tab) else { return Vec::new() };
    match page {
        Some("color") => {
            let is = |hex: Option<&str>| match (hex, category.color.as_deref()) {
                (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
                (None, None) => true,
                _ => false,
            };
            let none = LibMenuRow { color: cards::rgb((140, 140, 146)), has_color: true, ..row("color:", "", "None") };
            let mut rows = vec![LibMenuRow { checked: is(None), ..none }];
            rows.extend(st.overview.colors.iter().map(|color| {
                let mark = format::collection_mark(&color.hex);
                LibMenuRow {
                    color: mark.map(cards::rgb).unwrap_or_default(),
                    has_color: mark.is_some(),
                    checked: is(Some(&color.hex)),
                    ..row(&format!("color:{}", color.hex), "", &color.name)
                }
            }));
            rows
        }
        Some("stop-backup") => stop_backup_rows(),
        Some("lock") => vec![
            text(&format!("Its items are encrypted and leave All and search. Open them with {}.", unlock_name())),
            row("lock", "lock", "Lock"),
        ],
        Some("clear") => {
            // What is in a locked collection is nowhere else.
            if category.locked() {
                let what = "Everything in it is deleted on all your devices.";
                return vec![text(what), danger("clear-collection:everywhere", "trash", "Delete everything")];
            }
            vec![
                text("The collection stays. \"Only here\" keeps what is also in All."),
                danger("clear-collection:here", "trash", "Only here"),
                danger("clear-collection:everywhere", "trash", "Everywhere"),
            ]
        }
        Some("delete") => {
            vec![text("Its items stay in All."), danger("delete-collection", "trash", "Delete collection")]
        }
        _ => {
            let mut rows = vec![row("rename", "edit", "Rename"), submenu("page:color", "palette", "Color"), line()];
            sync_choices(&mut rows, st, category.shared, category.cloud, category.locked());
            match category.lock.as_str() {
                "closed" => {
                    rows.push(row("unlock", "unlock", "Unlock"));
                    rows.push(row("remove-lock", "close", "Remove lock"));
                }
                "open" => {
                    rows.push(row("lock", "lock", "Lock now"));
                    rows.push(row("remove-lock", "close", "Remove lock"));
                }
                "no_key" => {}
                _ => rows.push(submenu("page:lock", "lock", "Lock")),
            }
            rows.push(line());
            if matches!(category.lock.as_str(), "" | "none" | "open") {
                rows.push(submenu("page:clear", "slash", "Clear"));
            }
            rows.push(LibMenuRow { submenu: true, ..danger("page:delete", "trash", "Delete collection") });
            rows
        }
    }
}

fn page_title(page: &str) -> &'static str {
    match page {
        "add" => "Collections",
        "send" => "Send to",
        "color" => "Color",
        "stop-backup" => "Stop backing up?",
        "lock" => "Lock this collection?",
        "clear" => "Delete everything in it?",
        _ => "Delete this collection?",
    }
}

impl Library {
    /// `owner`: an item, a collection, or nothing for the chosen cards.
    pub(super) fn open_menu(&self, kind: &str, owner: &str, x: f32, y: f32) {
        let ids = match kind {
            "tab" | "where" => Vec::new(),
            // In the preview only the item that is shown.
            "more" => vec![owner.to_owned()],
            "add" if !owner.is_empty() => vec![owner.to_owned()],
            _ => self.targets(owner),
        };
        let menu = Menu { kind: kind.to_owned(), owner: owner.to_owned(), ids, page: None };
        self.st.borrow_mut().menu = Some(menu);
        self.update_menu();
        if self.menu_rows.row_count() == 0 {
            return self.close_menu();
        }
        if let Some(ui) = self.ui() {
            let state = ui.global::<LibraryState>();
            state.set_menu_kind(kind.into());
            state.set_menu_for(owner.into());
            state.set_menu_x(x.into());
            state.set_menu_y(y.into());
            state.set_menu_open(true);
        }
        if matches!(kind, "card" | "more" | "send") {
            self.load_devices();
        }
    }

    /// The rows of the open menu, again after something changed.
    pub(super) fn update_menu(&self) {
        let st = self.st.borrow();
        let Some(menu) = &st.menu else { return };
        let items: Vec<&Summary> = menu.ids.iter().filter_map(|id| st.summary(id)).collect();
        let in_preview = st.preview.is_some();
        let mut rows = match (menu.kind.as_str(), menu.page) {
            ("tab", page) => tab_rows(&st, &menu.owner, page),
            ("where", _) => where_rows(&st),
            (_, Some("add")) | ("add", _) => add_rows(&st, &items, in_preview),
            (_, Some("send")) | ("send", _) => send_rows(&st),
            _ if items.is_empty() => Vec::new(),
            _ => card_rows(&items, &st.tab, in_preview),
        };
        if let Some(page) = menu.page {
            rows.insert(0, LibMenuRow { kind: "back".into(), ..row("back", "left", page_title(page)) });
        }
        sync_model(&self.menu_rows, rows);
    }

    pub(super) fn close_menu(&self) {
        if self.hide_menu() {
            self.focus_page();
        }
    }

    /// Without giving the keys back to the page.
    fn hide_menu(&self) -> bool {
        let open = self.st.borrow_mut().menu.take().is_some();
        if let Some(ui) = self.ui().filter(|_| open) {
            ui.global::<LibraryState>().set_menu_open(false);
        }
        open
    }

    fn set_menu_page(&self, page: Option<&'static str>) {
        if let Some(menu) = self.st.borrow_mut().menu.as_mut() {
            menu.page = page;
        }
        self.update_menu();
    }

    pub(super) fn pick_menu(&self, id: &str) {
        let (kind, owner, ids) = match &self.st.borrow().menu {
            Some(menu) => (menu.kind.clone(), menu.owner.clone(), menu.ids.clone()),
            None => return,
        };
        let (name, value) = id.split_once(':').unwrap_or((id, ""));
        match name {
            "back" => return self.set_menu_page(None),
            "page" => {
                let page = ["add", "send", "color", "stop-backup", "lock", "clear", "delete"].into_iter().find(|page| *page == value);
                return self.set_menu_page(page);
            }
            // Stays open: an item can go into several.
            "cat" => return self.toggle_collection(&ids, value),
            _ => {}
        }
        if matches!(name, "rename" | "new-collection") {
            // The field for the name takes the keys.
            self.hide_menu();
        } else {
            self.close_menu();
        }
        if kind == "tab" {
            return self.pick_for_collection(&owner, name, value);
        }
        match name {
            "place" => self.select_place(value),
            "device" => self.send_to(&ids, value),
            "new-collection" => {
                self.st.borrow_mut().for_new_collection = ids;
                self.name_new("new");
            }
            "preview" => self.open_preview(&ids[0]),
            "edit" => self.edit(&ids[0]),
            _ => self.act(name, &ids),
        }
    }

    /// Type a name in the sidebar: of a new collection, or of `tab`.
    fn name_new(&self, tab: &str) {
        if let Some(ui) = self.ui() {
            // The narrow sidebar has no room for it.
            ui.global::<crate::SidebarState>().set_compact(false);
            ui.global::<LibraryState>().set_naming(tab.into());
        }
    }

    fn pick_for_collection(&self, tab: &str, name: &str, value: &str) {
        let done = |text: &str| Some(text.to_owned());
        let all = self.st.borrow().overview.all.filter(|_| tab == "history");
        let Some(category) = self.st.borrow().collection(tab).cloned().or_else(|| {
            all.map(|all| CategoryDto { shared: all.shared, cloud: all.cloud, ..CategoryDto::default() })
        }) else {
            return;
        };
        match name {
            "rename" => self.name_new(tab),
            "color" => {
                let color = if value.is_empty() { Value::Null } else { json!(value) };
                self.change_collection(tab, "color", json!({ "color": color }), None);
            }
            "sync" => {
                let shared = !category.shared;
                let text = if shared { "Syncs with your devices" } else { "Only on this computer now" };
                self.change_collection(tab, "shared", json!({ "shared": shared }), done(text));
            }
            "cloud-on" => self.change_collection(tab, "cloud", json!({ "cloud": true }), done("Backed up to Google Drive")),
            "cloud-keep" => self.change_collection(tab, "cloud", json!({ "cloud": false }), done("No longer backed up")),
            "cloud-remove" => self.change_collection(
                tab,
                "cloud",
                json!({ "cloud": false, "remove": true }),
                done("Being removed from Google Drive"),
            ),
            "lock" => {
                let text = (!category.locked()).then(|| format!("{} is locked", category.name));
                self.change_collection(tab, "lock", json!({}), text);
            }
            "unlock" => self.unlock_collection(tab),
            "remove-lock" => self.change_collection(tab, "remove-lock", json!({}), done("Lock removed")),
            "clear-collection" => {
                let body = json!({ "everywhere": value == "everywhere" });
                self.change_collection(tab, "clear", body, done("Collection cleared"));
            }
            "delete-collection" => {
                self.change_collection(tab, "delete", json!({}), done("Collection deleted"));
            }
            _ => {}
        }
    }

    /// One of the two switches in the list on the Devices page.
    pub(super) fn set_synced(&self, tab: &str, shared: bool) {
        self.change_collection(tab, "shared", json!({ "shared": shared }), None);
    }

    pub(super) fn set_backed_up(&self, tab: &str, cloud: bool, remove: bool) {
        let done = remove.then(|| "Being removed from Google Drive".to_owned());
        self.change_collection(tab, "cloud", json!({ "cloud": cloud, "remove": remove }), done);
    }

    fn change_collection(&self, tab: &str, verb: &str, body: Value, done: Option<String>) {
        let Some(id) = tab.strip_prefix("cat:").or((tab == "history").then_some("all")) else { return };
        let path = format!("/api/shelf/categories/{}/{verb}", backend::encode(id));
        // May wait for the person, who is asked by the system.
        self.spawn(
            true,
            move |b| b.post_export(&path, &body),
            move |l, res| {
                match res {
                    Ok(_) => {
                        if let Some(done) = done {
                            l.toast(done);
                        }
                    }
                    Err(e) => l.error_toast(error_text(&e)),
                }
                l.reload(false);
            },
        );
    }

    pub(super) fn unlock_collection(&self, tab: &str) {
        self.select_tab(tab);
        self.change_collection(tab, "unlock", json!({}), None);
    }

    /// Locked collections that were opened here close again.
    pub(super) fn close_locked(&self) {
        let open = self.st.borrow().overview.categories.iter().any(|category| category.lock == "open");
        if open {
            self.spawn(true, |b| b.post("/api/shelf/close-locked", &json!({})), |l, _| l.load_overview());
        }
    }

    pub(super) fn name_collection(&self, id: &str, name: &str) {
        let name = name.trim().to_owned();
        let items = std::mem::take(&mut self.st.borrow_mut().for_new_collection);
        self.focus_page();
        if name.is_empty() {
            return;
        }
        if id != "new" {
            let same = self.st.borrow().collection(id).is_some_and(|category| category.name == name);
            if !same {
                self.change_collection(id, "rename", json!({ "name": name }), None);
            }
            return;
        }
        let body = json!({ "name": name });
        self.spawn(
            true,
            move |b| {
                #[derive(serde::Deserialize)]
                struct Made {
                    id: String,
                }
                Ok::<String, anyhow::Error>(serde_json::from_slice::<Made>(&b.post("/api/shelf/categories", &body)?)?.id)
            },
            move |l, res| match res {
                Ok(id) if items.is_empty() => {
                    let _ = id;
                    l.load_overview();
                }
                Ok(id) => l.add_to(&items, &id, &name),
                Err(e) => l.error_toast(error_text(&e)),
            },
        );
    }

    pub(super) fn focus_page(&self) {
        if let Some(ui) = self.ui() {
            let state = ui.global::<LibraryState>();
            state.set_focus_serial(state.get_focus_serial().wrapping_add(1));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(extra: Value) -> Summary {
        let mut item = json!({
            "id": "a", "kind": "text", "lane": "clipboard", "created_at": 1, "expires_at": null, "favorite": false,
            "category": null, "text": "hello", "size": 5, "link_title": null, "link_description": null,
            "link_image_kind": null, "has_thumb": false, "mime": null, "source_app": null, "has_icon": false,
            "source_device": "pc",
        });
        item.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        serde_json::from_value(item).unwrap()
    }

    fn ids(rows: &[LibMenuRow]) -> Vec<&str> {
        rows.iter().filter(|row| row.kind.is_empty()).map(|row| row.id.as_str()).collect()
    }

    #[test]
    fn the_menu_of_a_card_offers_what_works() {
        let text = item(json!({}));
        assert_eq!(
            ids(&card_rows(&[&text], "history", false)),
            ["copy", "preview", "edit", "star", "page:add", "page:send", "protect", "delete"]
        );
        let away = item(json!({ "kind": "image", "pending_file": true }));
        let rows = card_rows(&[&away], "history", false);
        assert!(ids(&rows).contains(&"download") && !ids(&rows).contains(&"open") && !ids(&rows).contains(&"reveal"));
        let secret = item(json!({ "secret_concealed": true, "multiple_places": true }));
        let rows = card_rows(&[&secret], "history", false);
        assert!(ids(&rows).contains(&"unprotect") && ids(&rows).contains(&"delete-everywhere"));
        assert!(!ids(&rows).contains(&"page:send") && !ids(&rows).contains(&"open"));
        assert_eq!(
            ids(&card_rows(&[&text, &away], "history", false)),
            ["copy", "star", "page:add", "page:send", "delete"]
        );
        let quick = item(json!({ "lane": "quick_send" }));
        let rows = card_rows(&[&quick], "quick_send", false);
        assert!(ids(&rows).contains(&"keep") && !ids(&rows).contains(&"star") && !ids(&rows).contains(&"protect"));
    }

    #[test]
    fn the_arrow_keys_skip_what_cannot_be_chosen() {
        let off = LibMenuRow { enabled: false, ..row("x", "", "x") };
        let rows = VecModel::from(vec![row("a", "", "a"), line(), off, row("b", "", "b")]);
        assert_eq!((next_row(&rows, -1, 1), next_row(&rows, 0, 1), next_row(&rows, 3, 1)), (0, 3, 0));
        assert_eq!((next_row(&rows, -1, -1), next_row(&rows, 0, -1)), (3, 3));
        assert_eq!(next_row(&VecModel::from(vec![line()]), -1, 1), -1);
    }
}
