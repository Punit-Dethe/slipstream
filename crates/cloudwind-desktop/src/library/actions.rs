//! What can be done with items: copy, open, save, star, sort into collections, send, delete, write
//! and drag out. The agent does the work.

use std::time::Duration;

use serde_json::{json, Value};
use slint::{ComponentHandle, SharedString, Timer, TimerMode};

use super::{
    backend::{self, error_text, get_json, Backend, Detail, Summary},
    cards, with_lib, Library, Removal,
};
use crate::LibraryState;

/// How long a delete can be undone.
const UNDO_TIME: Duration = Duration::from_secs(5);
const NOT_HERE: &str = "This file isn't here yet. Open Slipstream on the device that has it.";

fn item_path(id: &str, verb: &str) -> String {
    format!("/api/shelf/items/{}/{verb}", backend::encode(id))
}

/// "3 items", or nothing special for one.
fn counted(one: &str, many: &str, count: usize) -> String {
    if count == 1 { one.to_owned() } else { format!("{count} {many}") }
}

impl Library {
    pub(super) fn toast(&self, text: impl Into<SharedString>) {
        crate::notifications::show(&self.window, text, false);
    }

    pub(super) fn error_toast(&self, text: impl Into<SharedString>) {
        crate::notifications::show(&self.window, text, true);
    }

    /// The items an action is about, in the order of the grid: all that are chosen when `id` is
    /// one of them (or empty), otherwise only `id`.
    pub(super) fn targets(&self, id: &str) -> Vec<String> {
        let st = self.st.borrow();
        if !id.is_empty() && !st.selected.contains(id) {
            return vec![id.to_owned()];
        }
        let mut ids: Vec<String> =
            st.items.iter().flatten().filter(|item| st.selected.contains(&item.id)).map(|item| item.id.clone()).collect();
        if ids.len() < st.selected.len() {
            let known: std::collections::HashSet<&String> = ids.iter().collect();
            let rest: Vec<String> = st.selected.iter().filter(|id| !known.contains(id)).cloned().collect();
            ids.extend(rest);
        }
        ids
    }

    fn known(&self, ids: &[String]) -> Vec<Summary> {
        let st = self.st.borrow();
        ids.iter().filter_map(|id| st.summary(id)).cloned().collect()
    }

    /// Post `body` for each item, then say `done` once or the first error, and refresh once.
    fn post_all(&self, ids: &[String], verb: &'static str, body: Value, done: Option<String>) {
        let ids = ids.to_vec();
        self.spawn(
            true,
            move |b| {
                let mut failed = None;
                for id in &ids {
                    // May wait for the person, who is asked by the system.
                    if let Err(e) = b.post_export(&item_path(id, verb), &body) {
                        failed.get_or_insert(e);
                    }
                }
                failed
            },
            move |l, failed| {
                match (failed, done) {
                    (Some(e), _) => l.error_toast(error_text(&e)),
                    (None, Some(done)) => l.toast(done),
                    (None, None) => {}
                }
                l.reload(false);
            },
        );
    }

    /// From a button or a key: an empty `id` stands for the chosen cards, any other only for itself.
    pub(super) fn action(&self, name: &str, id: &str) {
        let ids = if id.is_empty() { self.targets("") } else { vec![id.to_owned()] };
        self.act(name, &ids);
    }

    pub(super) fn act(&self, name: &str, ids: &[String]) {
        let Some(first) = ids.first() else { return };
        match name {
            "copy" => self.copy(ids),
            "open" => self.open(first),
            "reveal" => self.post_quiet(first, "reveal"),
            "save" => self.save_item(first),
            "download" => self.fetch_file(first),
            "unlock" => self.show_secret(first),
            "hide" => self.hide_secret(),
            "star" | "unstar" => self.star(ids, name == "star"),
            "keep" => self.post_all(ids, "promote", json!({}), Some(counted("Now in All", "items are now in All", ids.len()))),
            "protect" => self.post_all(ids, "protect", json!({}), Some("Protected".into())),
            "unprotect" => self.post_all(ids, "unprotect", json!({}), Some("No longer protected".into())),
            "delete" | "delete-everywhere" => self.delete(ids, name == "delete-everywhere"),
            _ => {}
        }
    }

    fn post_quiet(&self, id: &str, verb: &'static str) {
        let path = item_path(id, verb);
        self.spawn(
            true,
            move |b| b.post_export(&path, &json!({})),
            |l, res| {
                if let Err(e) = res {
                    l.error_toast(error_text(&e));
                }
            },
        );
    }

    /// Files that are still on another device come first.
    fn copy(&self, ids: &[String]) {
        let away: Vec<String> = self.known(ids).into_iter().filter(|item| item.pending_file).map(|item| item.id).collect();
        self.st.borrow_mut().downloading.extend(away.iter().cloned());
        if !away.is_empty() {
            self.render();
            self.show_preview();
        }
        let ids = ids.to_vec();
        let waiting = away.clone();
        self.spawn(
            true,
            move |b| {
                for id in &away {
                    b.post_export(&item_path(id, "download"), &json!({}))?;
                }
                b.post_export("/api/shelf/copy", &json!({ "ids": ids }))?;
                Ok::<usize, anyhow::Error>(away.len())
            },
            move |l, res| {
                match res {
                    Ok(0) => l.toast("Copied"),
                    Ok(1) => l.toast("File ready. Paste it"),
                    Ok(_) => l.toast("Files ready. Paste them"),
                    Err(e) => l.error_toast(error_text(&e)),
                }
                if !waiting.is_empty() {
                    l.st.borrow_mut().downloading.retain(|id| !waiting.contains(id));
                    l.render();
                    l.show_preview();
                }
            },
        );
    }

    /// Get a file that is still on another device.
    pub(super) fn fetch_file(&self, id: &str) {
        let away = self.st.borrow().summary(id).is_some_and(|item| item.pending_file);
        if !away || !self.st.borrow_mut().downloading.insert(id.to_owned()) {
            return;
        }
        self.render();
        self.show_preview();
        let path = item_path(id, "download");
        let id = id.to_owned();
        self.spawn(
            true,
            move |b| b.post_export(&path, &json!({})),
            move |l, res| {
                l.st.borrow_mut().downloading.remove(&id);
                if res.is_err() && l.st.borrow().preview.as_ref().is_some_and(|preview| preview.item.id == id) {
                    l.error_toast(NOT_HERE);
                }
                l.render();
                l.show_preview();
                l.reload(false);
            },
        );
    }

    fn open(&self, id: &str) {
        let hidden = self.st.borrow().summary(id).is_some_and(|item| item.secret_concealed);
        if hidden {
            self.show_secret(id);
        } else {
            self.post_quiet(id, "open");
        }
    }

    fn save_item(&self, id: &str) {
        {
            let mut st = self.st.borrow_mut();
            if st.summary(id).is_some_and(|item| item.exported) || !st.saving.insert(id.to_owned()) {
                return;
            }
        }
        self.render();
        self.show_preview();
        let id = id.to_owned();
        let path = item_path(&id, "save");
        self.spawn(
            true,
            move |b| b.post_export(&path, &json!({})),
            move |l, res| {
                l.st.borrow_mut().saving.remove(&id);
                match res {
                    Ok(_) => l.set_local(std::slice::from_ref(&id), |item| item.exported = true),
                    Err(e) => l.error_toast(error_text(&e)),
                }
                l.render();
                l.show_preview();
            },
        );
    }

    /// Show a change at once; the refresh that follows confirms it.
    fn set_local(&self, ids: &[String], change: impl Fn(&mut Summary)) {
        {
            let mut guard = self.st.borrow_mut();
            let st = &mut *guard;
            let shown = st.preview.as_mut().map(|preview| &mut preview.item);
            for item in st.items.iter_mut().flatten().chain(shown).filter(|item| ids.contains(&item.id)) {
                change(item);
            }
        }
        self.render();
        self.show_preview();
        self.update_tags();
        self.update_menu();
    }

    fn star(&self, ids: &[String], on: bool) {
        let ids: Vec<String> =
            self.known(ids).into_iter().filter(|item| item.lane != "quick_send").map(|item| item.id).collect();
        if ids.is_empty() {
            return;
        }
        self.set_local(&ids, |item| item.favorite = on);
        self.post_all(&ids, "favorite", json!({ "favorite": on }), None);
    }

    /// Put the items into a collection, or take them out when all of them are in it.
    pub(super) fn toggle_collection(&self, ids: &[String], collection: &str) {
        let items = self.known(ids);
        if !items.is_empty() && items.iter().all(|item| cards::is_in(item, collection)) {
            self.set_local(ids, |item| {
                item.categories.retain(|id| id != collection);
                if item.category.as_deref() == Some(collection) {
                    item.category = None;
                }
            });
            self.post_all(ids, "category", json!({ "remove": collection }), None);
        } else {
            self.set_local(ids, |item| {
                if !cards::is_in(item, collection) {
                    item.categories.push(collection.to_owned());
                }
            });
            self.post_all(ids, "category", json!({ "add": collection }), None);
        }
    }

    pub(super) fn add_to(&self, ids: &[String], collection: &str, name: &str) {
        self.post_all(ids, "category", json!({ "add": collection }), Some(format!("Added to {name}")));
    }

    pub(super) fn drop_on_tab(&self, id: &str, tab: &str) {
        let ids = self.targets(id);
        match tab {
            "history" => self.act("keep", &ids),
            "favorites" => self.act("star", &ids),
            _ => {
                let collection = self.st.borrow().collection(tab).map(|c| (c.id.clone(), c.name.clone()));
                if let Some((collection, name)) = collection {
                    self.add_to(&ids, &collection, &name);
                }
            }
        }
    }

    pub(super) fn send_to(&self, ids: &[String], device: &str) {
        if self.known(ids).iter().any(|item| item.secret_concealed) {
            return self.error_toast("Protected items can't be sent");
        }
        let name = self.st.borrow().devices.iter().find(|d| d.id == device).map(|d| d.alias.clone()).unwrap_or_default();
        self.post_all(ids, "send", json!({ "device": device }), Some(format!("Sending to {name}")));
    }

    // ---- delete -------------------------------------------------------------------------

    fn delete(&self, ids: &[String], everywhere: bool) {
        let items = self.known(ids);
        let keeps = |item: &Summary| item.lane != "quick_send" && item.favorite;
        let hidden = |item: &Summary| item.secret_concealed && !item.secret_unlocked;
        if items.iter().any(keeps) {
            self.error_toast(if ids.len() == 1 {
                "Unstar this item before deleting it"
            } else {
                "Starred items stay. Remove the star to delete them"
            });
        } else if items.iter().any(hidden) {
            self.error_toast(if ids.len() == 1 {
                "Show this item before deleting it"
            } else {
                "Protected items stay. Show them to delete them"
            });
        }
        let ids: Vec<String> = ids
            .iter()
            .filter(|id| !items.iter().any(|item| &item.id == *id && (keeps(item) || hidden(item))))
            .cloned()
            .collect();
        if ids.is_empty() {
            return;
        }
        let (index, shown) = {
            let st = self.st.borrow();
            let index = ids.iter().filter_map(|id| st.index_of(id)).min();
            (index, st.preview.as_ref().is_some_and(|preview| ids.contains(&preview.item.id)))
        };
        {
            let mut st = self.st.borrow_mut();
            let place = match st.tab.as_str() {
                _ if everywhere => None,
                "history" => Some("all".to_owned()),
                tab => tab.strip_prefix("cat:").map(str::to_owned),
            };
            st.selected.retain(|id| !ids.contains(id));
            if st.cursor.as_ref().is_some_and(|id| ids.contains(id)) {
                // The arrow keys go on from the item that takes its place.
                st.cursor = None;
            }
            st.anchor = None;
            st.removals.push(Removal { ids, place, done: None });
            if st.cursor.is_none() {
                st.cursor = index.and_then(|index| {
                    let last = st.shown_total().checked_sub(1)?;
                    st.at_index(index.min(last)).map(|item| item.id.clone())
                });
            }
        }
        self.deletes_changed();
        if shown {
            self.after_delete(index);
        }
        self.delete_timer.start(TimerMode::SingleShot, UNDO_TIME, || with_lib(|l| l.delete_now()));
    }

    fn deletes_changed(&self) {
        let waiting: usize =
            self.st.borrow().removals.iter().filter(|r| r.done.is_none()).map(|r| r.ids.len()).sum();
        if let Some(ui) = self.ui() {
            ui.global::<LibraryState>().set_deleted_count(waiting as i32);
        }
        self.update_selection();
        self.render();
        self.update_empty();
        self.update_steps();
    }

    pub(super) fn undo_delete(&self) {
        let more = {
            let mut st = self.st.borrow_mut();
            if st.removals.last().is_some_and(|removal| removal.done.is_none()) {
                st.removals.pop();
            }
            st.removals.iter().any(|removal| removal.done.is_none())
        };
        if !more {
            self.delete_timer.stop();
        }
        self.deletes_changed();
    }

    pub(super) fn delete_now(&self) {
        let mut waiting = Vec::new();
        {
            let mut st = self.st.borrow_mut();
            for removal in st.removals.iter_mut().filter(|removal| removal.done.is_none()) {
                // Still hidden, until a list arrives that was made afterwards.
                removal.done = Some(u64::MAX);
                waiting.extend(removal.ids.iter().map(|id| (id.clone(), removal.place.clone())));
            }
        }
        self.deletes_changed();
        if waiting.is_empty() {
            return;
        }
        self.spawn(
            true,
            move |b| delete_all(b, &waiting),
            |l, failed| {
                if let Some(e) = failed {
                    l.error_toast(error_text(&e));
                }
                {
                    let mut st = l.st.borrow_mut();
                    let next = st.generation + 1;
                    for removal in st.removals.iter_mut().filter(|removal| removal.done == Some(u64::MAX)) {
                        removal.done = Some(next);
                    }
                }
                l.reload(false);
            },
        );
    }

    /// The window closes. Nothing else runs any more, so this waits for the agent.
    pub(super) fn finish(&self) {
        let (waiting, open) = {
            let mut st = self.st.borrow_mut();
            let removals = std::mem::take(&mut st.removals);
            let waiting: Vec<(String, Option<String>)> = removals
                .into_iter()
                .filter(|removal| removal.done.is_none())
                .flat_map(|removal| removal.ids.into_iter().map(move |id| (id, removal.place.clone())))
                .collect();
            (waiting, st.overview.categories.iter().any(|category| category.lock == "open"))
        };
        delete_all(self.backend.as_ref(), &waiting);
        if open {
            let _ = self.backend.post("/api/shelf/close-locked", &json!({}));
        }
    }

    // ---- notes --------------------------------------------------------------------------

    pub(super) fn open_editor(&self, mode: &str, id: &str, title: &str, body: &str) {
        if let Some(ui) = self.ui() {
            let state = ui.global::<LibraryState>();
            state.set_editor_mode(mode.into());
            state.set_editor_item_id(id.into());
            state.set_editor_title(title.into());
            state.set_editor_body(body.into());
            state.set_editor_open(true);
        }
    }

    pub(super) fn close_editor(&self) {
        if let Some(ui) = self.ui() {
            ui.global::<LibraryState>().set_editor_open(false);
        }
        self.focus_page();
    }

    /// Change a text, or the name of anything else.
    pub(super) fn edit(&self, id: &str) {
        let Some(item) = self.st.borrow().summary(id).cloned() else { return };
        let title = item.custom_title.clone().unwrap_or_default();
        if item.secret_concealed || !matches!(item.kind.as_str(), "text" | "code") {
            return self.open_editor("rename", id, &title, "");
        }
        let path = format!("/api/shelf/items/{}", backend::encode(id));
        self.spawn(
            true,
            move |b| get_json::<Detail>(b, &path),
            move |l, res| match res {
                // Saving the beginning would lose the rest.
                Ok(detail) if detail.truncated => l.open_editor("rename", &item.id, &title, ""),
                Ok(detail) => l.open_editor("edit", &item.id, &title, &detail.full_text),
                Err(e) => l.error_toast(error_text(&e)),
            },
        );
    }

    pub(super) fn save_editor(&self, mode: &str, id: &str, title: &str, body: &str) {
        let title = match title.trim() {
            "" => Value::Null,
            title => json!(title),
        };
        if mode != "rename" && body.trim().is_empty() {
            return self.error_toast("Write something first");
        }
        let (path, payload) = match mode {
            "new" => {
                let collection = self.st.borrow().tab.strip_prefix("cat:").map(str::to_owned);
                ("/api/shelf/items".to_owned(), json!({ "text": body, "custom_title": title, "category": collection }))
            }
            "edit" => (item_path(id, "update"), json!({ "text": body, "custom_title": title })),
            _ => (item_path(id, "update"), json!({ "custom_title": title })),
        };
        let new = mode == "new";
        self.spawn(
            true,
            move |b| b.post(&path, &payload),
            // The editor stays open until it is saved, so that nothing written is lost.
            move |l, res| match res {
                Ok(_) => {
                    l.close_editor();
                    if new {
                        l.toast("Saved");
                    }
                    l.reload(false);
                }
                Err(e) => l.error_toast(error_text(&e)),
            },
        );
    }

    // ---- drag out -----------------------------------------------------------------------

    pub(super) fn drag_out(&self, id: &str) {
        let ids = self.targets(id);
        let items = self.known(&ids);
        if items.iter().any(|item| item.secret_concealed) {
            return;
        }
        if items.iter().any(|item| item.pending_file) {
            for id in &ids {
                self.fetch_file(id);
            }
            return self.toast("Downloading. Drag it again in a moment");
        }
        // Quick local calls: everything must be ready before the drag of the system starts.
        let (mut files, mut texts) = (Vec::new(), Vec::new());
        for item in &items {
            match get_json::<Detail>(self.backend.as_ref(), &format!("/api/shelf/items/{}", backend::encode(&item.id))) {
                Ok(detail) if item.is_file() => match detail.path {
                    Some(path) if detail.file_exists => files.push(path.into()),
                    _ => return self.error_toast("The file is no longer there"),
                },
                Ok(detail) => texts.push(detail.full_text),
                Err(e) => return self.error_toast(error_text(&e)),
            }
        }
        use cloudwind_platform::DragPayload;
        let text = texts.join("\n\n");
        let payload = match (files.is_empty(), texts.is_empty()) {
            (true, true) => return,
            (false, true) => DragPayload::Files(files),
            (true, false) => DragPayload::Text(text),
            (false, false) => DragPayload::Mixed { files, text },
        };
        let weak = self.window.clone();
        // The system runs its own loop; let Slint finish with this pointer event first.
        Timer::single_shot(Duration::ZERO, move || start_drag(&weak, payload));
    }
}

fn delete_all(b: &dyn Backend, items: &[(String, Option<String>)]) -> Option<anyhow::Error> {
    let mut failed = None;
    for (id, place) in items {
        if let Err(e) = b.post(&item_path(id, "delete"), &json!({ "place": place })) {
            failed.get_or_insert(e);
        }
    }
    failed
}

fn start_drag(weak: &slint::Weak<crate::MainWindow>, payload: cloudwind_platform::DragPayload) {
    use cloudwind_platform::ShelfWindowHandle;
    let Some(ui) = weak.upgrade() else { return };
    let handle = ui.window().window_handle();
    let started = ShelfWindowHandle::from_window(&handle)
        .ok()
        .and_then(|handle| cloudwind_platform::start_drag(&handle, payload, None).ok());
    if started.is_none() {
        with_lib(|l| l.error_toast("This can't be dragged right now"));
    }
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    if matches!(started, Some(cloudwind_platform::DragOutcome::Started)) {
        #[cfg(target_os = "linux")]
        use cloudwind_platform::linux::drag_in_progress;
        #[cfg(target_os = "macos")]
        use cloudwind_platform::macos::drag_in_progress;
        // It goes on by itself. The timer keeps itself until the end.
        let timer = std::rc::Rc::new(std::cell::RefCell::new(Some(Timer::default())));
        let (own, weak) = (timer.clone(), weak.clone());
        if let Some(timer) = timer.borrow().as_ref() {
            timer.start(TimerMode::Repeated, Duration::from_millis(32), move || {
                if !drag_in_progress() {
                    own.borrow_mut().take();
                    release_pointer(&weak);
                }
            });
        }
        return;
    }
    release_pointer(weak);
}

/// The drag swallowed the release of the mouse button.
fn release_pointer(weak: &slint::Weak<crate::MainWindow>) {
    if let Some(ui) = weak.upgrade() {
        ui.window().dispatch_event(slint::platform::WindowEvent::PointerReleased {
            position: slint::LogicalPosition::new(-1.0, -1.0),
            button: slint::platform::PointerEventButton::Left,
        });
    }
}
