//! In-memory fakes for UI work and tests (cargo feature `fake`).
//!
//! - [`FakeStore`]: a thread-safe in-memory [`ItemStore`] with a real `subscribe()` channel. It is
//!   also the reference implementation of the store contract (the SQLite store must behave the same).
//! - [`FakeShelfApi`]: a [`ShelfApi`] with ~30 sample items covering every [`Kind`] and both lanes,
//!   4 categories (Prompts, Colors, Assets, Inspirations) and 2 devices. File payloads point at
//!   paths that do not exist; the UI must cope with that (it shows placeholders).

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{
        mpsc::{channel, Receiver, Sender},
        Arc, Mutex, MutexGuard,
    },
};

use crate::{
    api::{
        Device, DeviceId, DeviceType, SendHandle, SendProgress, SendState, ShelfApi, ShelfSettings,
    },
    error::{Result, ShelfError},
    model::{
        Category, CategoryId, Item, ItemId, Kind, Lane, LinkMeta, NewItem, Origin, RichFormats,
        SourceApp,
    },
    retention::{items_to_expire, quick_send_expires_at, RetentionPolicy},
    secrets::SecretSealer,
    store::{Counts, EventWake, ItemStore, Query, ShelfEvent},
    transforms::TransformKind,
};

#[derive(Default)]
struct State {
    items: Vec<Item>,
    categories: Vec<Category>,
    /// Shared flag per category (`true` by default, matching SQLite).
    category_shared: HashMap<CategoryId, bool>,
    category_cloud: HashMap<CategoryId, bool>,
    subscribers: Vec<(Sender<ShelfEvent>, EventWake)>,
    next_id: u64,
    recent_grain_dictations: HashMap<String, u64>,
    rich_formats: HashMap<ItemId, RichFormats>,
    sealed_secrets: HashMap<ItemId, Vec<u8>>,
}

impl State {
    fn emit(&mut self, ev: ShelfEvent) {
        self.subscribers.retain(|(tx, wake)| {
            if tx.send(ev.clone()).is_err() {
                return false;
            }
            wake();
            true
        });
    }

    fn find_mut(&mut self, id: &ItemId) -> Result<&mut Item> {
        self.items
            .iter_mut()
            .find(|it| &it.id == id)
            .ok_or_else(|| ShelfError::ItemNotFound(id.0.clone()))
    }

    fn check_category(&self, c: &Option<CategoryId>) -> Result<()> {
        match c {
            Some(c) if !self.categories.iter().any(|k| &k.id == c) => {
                Err(ShelfError::CategoryNotFound(c.0.clone()))
            }
            _ => Ok(()),
        }
    }
}

/// Thread-safe in-memory [`ItemStore`].
#[derive(Default)]
pub struct FakeStore {
    state: Mutex<State>,
}

impl FakeStore {
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        // A panic in another test thread must not poison every later call.
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Number of stored items.
    pub fn len(&self) -> usize {
        self.lock().items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Replace an item's link preview (no `ItemStore` method exists for this yet; WP-J adds one).
    pub fn set_link_meta(&self, id: &ItemId, meta: Option<LinkMeta>) -> Result<()> {
        let mut st = self.lock();
        st.find_mut(id)?.link_meta = meta;
        st.emit(ShelfEvent::Changed(id.clone()));
        Ok(())
    }

    /// Whether the category exists and is shared with the paired phone (defaults to `true`).
    pub fn category_shared(&self, id: &CategoryId) -> Option<bool> {
        let st = self.lock();
        (id.0 == "all" || st.categories.iter().any(|c| &c.id == id))
            .then(|| st.category_shared.get(id).copied().unwrap_or(true))
    }

    /// Share a category with the paired phone (`true`) or mark it private (`false`).
    pub fn set_category_shared(&self, id: &CategoryId, shared: bool) -> Result<()> {
        let mut st = self.lock();
        if id.0 != "all" && !st.categories.iter().any(|c| &c.id == id) {
            return Err(ShelfError::CategoryNotFound(id.0.clone()));
        }
        st.category_shared.insert(id.clone(), shared);
        st.emit(ShelfEvent::CountsChanged);
        Ok(())
    }

    pub fn set_category_cloud(&self, id: &CategoryId, cloud: bool) -> Result<()> {
        let mut st = self.lock();
        if id.0 == "all" {
            st.category_cloud.insert(id.clone(), cloud);
            st.emit(ShelfEvent::CountsChanged);
            return Ok(());
        }
        if !st.categories.iter().any(|c| &c.id == id) {
            return Err(ShelfError::CategoryNotFound(id.0.clone()));
        }
        if st.category_shared.get(id) != Some(&false) {
            st.category_cloud.insert(id.clone(), cloud);
            st.emit(ShelfEvent::CountsChanged);
        }
        Ok(())
    }

    /// Set or clear a category's pill background colour (`#RRGGBB` uppercase or `None`).
    pub fn set_category_color(&self, id: &CategoryId, color: Option<&str>) -> Result<()> {
        let normalized = match color {
            None => None,
            Some(raw) => Some(crate::normalize_category_color(raw).ok_or_else(|| {
                ShelfError::InvalidInput(format!("invalid category colour: {raw}"))
            })?),
        };
        let mut st = self.lock();
        let cat = st
            .categories
            .iter_mut()
            .find(|c| &c.id == id)
            .ok_or_else(|| ShelfError::CategoryNotFound(id.0.clone()))?;
        cat.color = normalized;
        st.emit(ShelfEvent::CountsChanged);
        Ok(())
    }

    /// Delete a category, keeping all its items as uncategorized (matching `SqliteStore`).
    pub fn delete_category(&self, id: &CategoryId) -> Result<bool> {
        let mut st = self.lock();
        let before = st.categories.len();
        st.categories.retain(|c| &c.id != id);
        if st.categories.len() == before {
            return Ok(false);
        }
        st.category_shared.remove(id);
        st.category_cloud.remove(id);
        let mut moved = Vec::new();
        for item in &mut st.items {
            let had = item.has_category(id);
            if had {
                item.categories.retain(|c| c != id);
                if item.category.as_ref() == Some(id) {
                    item.category = item.categories.first().cloned();
                }
                if !item.is_categorized() {
                    item.hidden_from_history = false;
                }
                moved.push(item.id.clone());
            }
        }
        for item_id in moved {
            st.emit(ShelfEvent::Changed(item_id));
        }
        st.emit(ShelfEvent::CountsChanged);
        Ok(true)
    }
}

impl ItemStore for FakeStore {
    fn list(&self, q: &Query, limit: usize, offset: usize) -> Vec<Item> {
        let st = self.lock();
        let mut v: Vec<Item> = st
            .items
            .iter()
            .rev()
            .filter(|it| q.matches(it))
            .cloned()
            .collect();
        v.sort_by_key(|item| std::cmp::Reverse(item.created_at));
        v.into_iter().skip(offset).take(limit).collect()
    }

    fn counts(&self) -> Counts {
        let st = self.lock();
        Counts::compute(&st.items, &st.categories)
    }

    fn get(&self, id: &ItemId) -> Option<Item> {
        self.lock().items.iter().find(|it| &it.id == id).cloned()
    }

    fn insert_grain_dictation(&self, mut item: NewItem) -> Result<Option<Item>> {
        let id = item
            .origin
            .grain_dictation_id
            .clone()
            .ok_or_else(|| ShelfError::InvalidInput("missing Grain dictation id".into()))?;
        let mut st = self.lock();
        st.recent_grain_dictations
            .retain(|_, at| item.created_at.saturating_sub(*at) < 600);
        if st.recent_grain_dictations.contains_key(&id) {
            return Ok(None);
        }
        st.recent_grain_dictations.insert(id, item.created_at);
        let category = CategoryId("builtin-grain".into());
        if !st.categories.iter().any(|c| c.id == category) {
            let position = st.categories.iter().map(|c| c.position).max().map_or(0, |p| p + 1);
            st.categories.push(Category {
                id: category.clone(),
                name: "Grain".into(),
                position,
                color: Some("#24323C".into()),
            });
        }
        item.category = Some(category);
        st.next_id += 1;
        let id = ItemId(format!("fake-{:04}", st.next_id));
        let stored = Item::from_new(id.clone(), item);
        st.items.push(stored.clone());
        st.emit(ShelfEvent::Added(id));
        st.emit(ShelfEvent::CountsChanged);
        Ok(Some(stored))
    }

    fn insert_with_status(&self, mut item: NewItem, refresh_history: bool) -> Result<(Item, bool)> {
        let mut st = self.lock();
        st.check_category(&item.category)?;
        if !item.secret_concealed {
            if let Some((index, dup)) = st
                .items
                .iter()
                .enumerate()
                .filter(|(_, old)| {
                    !old.secret_concealed
                        && (crate::is_duplicate(&item, old)
                            || (refresh_history && crate::is_history_recopy(&item, old)))
                })
                .min_by_key(|(_, old)| &old.id)
            {
                let mut dup = dup.clone();
                if refresh_history
                    && item.lane == crate::Lane::Clipboard
                    && item.category.is_none()
                    && item.created_at >= dup.created_at
                {
                    dup.created_at = item.created_at;
                    dup.origin = item.origin;
                    st.items.remove(index);
                    st.items.push(dup.clone());
                    st.emit(ShelfEvent::Changed(dup.id.clone()));
                }
                return Ok((dup, false));
            }
        }
        st.next_id += 1;
        let id = ItemId(format!("fake-{:04}", st.next_id));
        if item.secret_concealed {
            let plain = item.payload.as_text().unwrap_or_default().as_bytes().to_vec();
            let sealer = crate::secrets::TestSealer::default();
            let sealed = sealer.seal(&plain)?;
            st.sealed_secrets.insert(id.clone(), sealed);
            item.payload = crate::Payload::Text(String::new());
        }
        let stored = Item::from_new(id.clone(), item);
        st.items.push(stored.clone());
        st.emit(ShelfEvent::Added(id));
        st.emit(ShelfEvent::CountsChanged);
        Ok((stored, true))
    }

    fn set_category(&self, id: &ItemId, c: Option<CategoryId>) -> Result<()> {
        let mut st = self.lock();
        st.check_category(&c)?;
        let item = st.find_mut(id)?;
        if c.is_none() {
            item.hidden_from_history = false;
        }
        item.categories = c.iter().cloned().collect();
        item.category = c;
        st.emit(ShelfEvent::Changed(id.clone()));
        st.emit(ShelfEvent::CountsChanged);
        Ok(())
    }

    fn add_category(&self, id: &ItemId, c: &CategoryId) -> Result<()> {
        let mut st = self.lock();
        st.check_category(&Some(c.clone()))?;
        let item = st.find_mut(id)?;
        if !item.categories.iter().any(|x| x == c) {
            item.categories.push(c.clone());
        }
        if item.category.is_none() {
            item.category = Some(c.clone());
        }
        st.emit(ShelfEvent::Changed(id.clone()));
        st.emit(ShelfEvent::CountsChanged);
        Ok(())
    }

    fn remove_category(&self, id: &ItemId, c: &CategoryId) -> Result<()> {
        let mut st = self.lock();
        let item = st.find_mut(id)?;
        item.categories.retain(|x| x != c);
        if item.category.as_ref() == Some(c) {
            item.category = item.categories.first().cloned();
        }
        if item.lane == Lane::Clipboard && !item.is_categorized() && item.hidden_from_history {
            drop(st);
            return self.delete(id);
        }
        st.emit(ShelfEvent::Changed(id.clone()));
        st.emit(ShelfEvent::CountsChanged);
        Ok(())
    }

    fn set_hidden_from_history(&self, id: &ItemId, hidden: bool) -> Result<()> {
        let mut st = self.lock();
        st.find_mut(id)?.hidden_from_history = hidden;
        st.emit(ShelfEvent::Changed(id.clone()));
        st.emit(ShelfEvent::CountsChanged);
        Ok(())
    }

    fn set_favorite(&self, id: &ItemId, fav: bool) -> Result<()> {
        let mut st = self.lock();
        st.find_mut(id)?.favorite = fav;
        st.emit(ShelfEvent::Changed(id.clone()));
        st.emit(ShelfEvent::CountsChanged);
        Ok(())
    }

    fn update_item(
        &self,
        id: &ItemId,
        text: Option<String>,
        custom_title: Option<Option<String>>,
    ) -> Result<Item> {
        let mut st = self.lock();
        let mut clear_rich = false;
        let updated = {
            let item = st.find_mut(id)?;
            if let Some(new_text) = text {
                if item.secret_concealed {
                    return Err(ShelfError::InvalidInput(
                        "Concealed secrets cannot be edited".into(),
                    ));
                }
                match item.payload {
                    crate::Payload::Text(_) => {
                        if new_text.trim().is_empty() {
                            return Err(ShelfError::InvalidInput(
                                "Clip text cannot be empty".into(),
                            ));
                        }
                        item.payload = crate::Payload::Text(new_text);
                    }
                    crate::Payload::Url(_) => {
                        let trimmed = new_text.trim();
                        if trimmed.is_empty() {
                            return Err(ShelfError::InvalidInput(
                                "Link URL cannot be empty".into(),
                            ));
                        }
                        item.payload = crate::Payload::Url(trimmed.to_owned());
                    }
                    _ => {
                        return Err(ShelfError::InvalidInput(
                            "Only text and link clips can edit their body".into(),
                        ));
                    }
                }
                if item.has_rich {
                    item.has_rich = false;
                    clear_rich = true;
                }
            }
            if let Some(title) = custom_title {
                item.custom_title = crate::model::normalize_custom_title(title);
            }
            item.clone()
        };
        if clear_rich {
            st.rich_formats.remove(id);
        }
        st.emit(ShelfEvent::Changed(id.clone()));
        Ok(updated)
    }

    fn set_thumb(&self, id: &ItemId, thumb: Option<&Path>) -> Result<()> {
        let mut st = self.lock();
        st.find_mut(id)?.thumb = thumb.map(Path::to_path_buf);
        st.emit(ShelfEvent::Changed(id.clone()));
        Ok(())
    }

    fn set_rich_formats(
        &self,
        id: &ItemId,
        html: Option<&[u8]>,
        rtf: Option<&[u8]>,
    ) -> Result<()> {
        let html = html.filter(|b| !b.is_empty()).map(<[u8]>::to_vec);
        let rtf = rtf.filter(|b| !b.is_empty()).map(<[u8]>::to_vec);
        let has_rich = html.is_some() || rtf.is_some();
        let mut st = self.lock();
        let prev = {
            let item = st.find_mut(id)?;
            let prev = item.has_rich;
            item.has_rich = has_rich;
            prev
        };
        if has_rich {
            st.rich_formats
                .insert(id.clone(), RichFormats { html, rtf });
        } else {
            st.rich_formats.remove(id);
        }
        if prev != has_rich {
            st.emit(ShelfEvent::Changed(id.clone()));
        }
        Ok(())
    }

    fn get_rich_formats(&self, id: &ItemId) -> Result<RichFormats> {
        Ok(self
            .lock()
            .rich_formats
            .get(id)
            .cloned()
            .unwrap_or_default())
    }

    fn rich_format_kinds(&self, id: &ItemId) -> (bool, bool) {
        self.lock()
            .rich_formats
            .get(id)
            .map(|r| (r.html.is_some(), r.rtf.is_some()))
            .unwrap_or((false, false))
    }

    fn touch_used(&self, id: &ItemId, now: u64) -> Result<()> {
        let mut st = self.lock();
        if let Ok(item) = st.find_mut(id) {
            item.last_used_at = Some(now);
        }
        Ok(())
    }

    fn delete(&self, id: &ItemId) -> Result<()> {
        let mut st = self.lock();
        let before = st.items.len();
        st.items.retain(|it| &it.id != id);
        if st.items.len() == before {
            return Err(ShelfError::ItemNotFound(id.0.clone()));
        }
        st.rich_formats.remove(id);
        st.sealed_secrets.remove(id);
        st.emit(ShelfEvent::Removed(id.clone()));
        st.emit(ShelfEvent::CountsChanged);
        Ok(())
    }

    fn categories(&self) -> Vec<Category> {
        let mut v = self.lock().categories.clone();
        v.sort_by(|a, b| {
            a.position
                .cmp(&b.position)
                .then_with(|| a.name.cmp(&b.name))
        });
        v
    }

    fn reorder_category(&self, id: &CategoryId, anchor: &CategoryId) -> Result<()> {
        let mut st = self.lock();
        st.categories.sort_by(|a, b| {
            a.position
                .cmp(&b.position)
                .then_with(|| a.name.cmp(&b.name))
        });
        let ids = st.categories.iter().map(|cat| cat.id.clone()).collect();
        let order = crate::store::move_category(ids, id, anchor)?;
        for cat in &mut st.categories {
            cat.position = order
                .iter()
                .position(|id| id == &cat.id)
                .expect("present category") as u32;
        }
        st.emit(ShelfEvent::CountsChanged);
        Ok(())
    }

    fn upsert_category(&self, mut c: Category) -> Result<()> {
        if c.name.trim().is_empty() {
            return Err(ShelfError::InvalidInput("category name is empty".into()));
        }
        c.color = match c.color.as_deref() {
            None => None,
            Some(raw) => Some(crate::normalize_category_color(raw).ok_or_else(|| {
                ShelfError::InvalidInput(format!("invalid category colour: {raw}"))
            })?),
        };
        let mut st = self.lock();
        match st.categories.iter_mut().find(|k| k.id == c.id) {
            Some(k) => *k = c,
            None => {
                st.category_shared.entry(c.id.clone()).or_insert(true);
                st.categories.push(c);
            }
        }
        st.emit(ShelfEvent::CountsChanged);
        Ok(())
    }

    fn sweep(&self, now: u64, policy: &RetentionPolicy) -> usize {
        let mut st = self.lock();
        let gone = items_to_expire(&st.items, now, policy);
        if gone.is_empty() {
            return 0;
        }
        for id in &gone {
            if let Ok(item) = st.find_mut(id) {
                if item.is_categorized() {
                    item.hidden_from_history = true;
                    st.emit(ShelfEvent::Changed(id.clone()));
                    continue;
                }
            }
            st.items.retain(|item| &item.id != id);
            st.rich_formats.remove(id);
            st.sealed_secrets.remove(id);
            st.emit(ShelfEvent::Removed(id.clone()));
        }
        st.emit(ShelfEvent::CountsChanged);
        gone.len()
    }

    fn unseal_protected(&self, id: &ItemId) -> Result<Option<crate::ProtectedPayload>> {
        let st = self.lock();
        let Some(sealed) = st.sealed_secrets.get(id) else {
            return Ok(None);
        };
        let bytes = crate::secrets::TestSealer::default().unseal(sealed)?;
        crate::ProtectedPayload::decode(bytes).map(Some)
    }

    fn protect_item(&self, id: &ItemId) -> Result<Item> {
        use crate::{secrets::SecretKind, Payload, ProtectedPayload, ProtectedType};
        let mut st = self.lock();
        let rich = st.rich_formats.remove(id);
        let item = st.find_mut(id)?;
        if item.secret_concealed {
            return Err(ShelfError::InvalidInput("This item is already protected".into()));
        }
        // In-memory reference only: a fake file stays where it is (no real file crypto).
        let (mut payload, kind) = match &item.payload {
            Payload::PendingFile { .. } => {
                return Err(crate::ShelfError::InvalidInput(
                    "File is on your other devices".into(),
                ))
            }
            Payload::Text(t) => (
                ProtectedPayload::text(ProtectedType::Text, item.kind, t.clone()),
                SecretKind::ProtectedNote,
            ),
            Payload::Hex(h) => (
                ProtectedPayload::text(ProtectedType::Hex, item.kind, h.clone()),
                SecretKind::ProtectedNote,
            ),
            Payload::Url(u) => (
                ProtectedPayload::text(ProtectedType::Url, item.kind, u.clone()),
                SecretKind::ProtectedLink,
            ),
            Payload::File {
                name, mime, size, ..
            } => {
                let mut p = ProtectedPayload::text(ProtectedType::File, item.kind, String::new());
                p.file_name = name.clone();
                p.mime = mime.clone();
                p.size = *size;
                (p, SecretKind::ProtectedFile)
            }
        };
        if let Some(rich) = rich {
            payload.html = rich.html;
            payload.rtf = rich.rtf;
        }
        let sealed = crate::secrets::TestSealer::default().seal(&payload.encode())?;
        item.kind = Kind::Text;
        item.payload = Payload::Text(String::new());
        item.has_rich = false;
        item.thumb = None;
        item.link_meta = None;
        item.secret_kind = Some(kind);
        item.secret_concealed = true;
        let out = item.clone();
        st.sealed_secrets.insert(id.clone(), sealed);
        st.emit(ShelfEvent::Changed(id.clone()));
        Ok(out)
    }

    fn unprotect_item(&self, id: &ItemId) -> Result<Item> {
        use crate::{Payload, ProtectedType};
        let mut payload = self
            .unseal_protected(id)?
            .ok_or_else(|| ShelfError::ItemNotFound(id.0.clone()))?;
        let mut st = self.lock();
        let html = payload.html.take();
        let rtf = payload.rtf.take();
        let item = st.find_mut(id)?;
        item.secret_kind = None;
        item.secret_concealed = false;
        let text = std::mem::take(&mut payload.text);
        if payload.is_file() {
            item.kind = payload.kind;
            item.payload = Payload::File {
                path: PathBuf::from(&payload.file_name),
                name: payload.file_name.clone(),
                size: payload.size,
                mime: payload.mime.clone(),
                sha256: None,
            };
        } else if payload.enveloped {
            item.kind = payload.kind;
            item.payload = match payload.ptype {
                ProtectedType::Url => Payload::Url(text),
                ProtectedType::Hex => Payload::Hex(text),
                _ => Payload::Text(text),
            };
        } else {
            let fresh = NewItem::from_text(Lane::Clipboard, text, Origin::pc(None), 0);
            item.kind = fresh.kind;
            item.payload = fresh.payload;
        }
        item.has_rich = html.is_some() || rtf.is_some();
        let out = item.clone();
        if out.has_rich {
            st.rich_formats.insert(id.clone(), RichFormats { html, rtf });
        }
        st.sealed_secrets.remove(id);
        st.emit(ShelfEvent::Changed(id.clone()));
        Ok(out)
    }

    fn update_secret_value(&self, id: &ItemId, value: String) -> Result<Item> {
        if value.trim().is_empty() {
            return Err(ShelfError::InvalidInput("The secret value cannot be empty".into()));
        }
        let mut payload = self
            .unseal_protected(id)?
            .ok_or_else(|| ShelfError::ItemNotFound(id.0.clone()))?;
        if payload.is_file() {
            return Err(ShelfError::InvalidInput(
                "Protected files can be renamed but not edited".into(),
            ));
        }
        payload.text = value;
        payload.html = None;
        payload.rtf = None;
        let sealed = crate::secrets::TestSealer::default().seal(&payload.encode())?;
        let mut st = self.lock();
        let out = st.find_mut(id)?.clone();
        st.sealed_secrets.insert(id.clone(), sealed);
        st.emit(ShelfEvent::Changed(id.clone()));
        Ok(out)
    }

    fn unseal_secret(&self, id: &ItemId) -> Result<Option<String>> {
        let Some(mut payload) = self.unseal_protected(id)? else {
            return Ok(None);
        };
        if payload.is_file() {
            return Err(ShelfError::InvalidInput(
                "Protected files open or copy as files".into(),
            ));
        }
        Ok(Some(std::mem::take(&mut payload.text)))
    }

    fn set_expires_at(&self, id: &ItemId, expires_at: Option<u64>) -> Result<()> {
        let mut st = self.lock();
        st.find_mut(id)?.expires_at = expires_at;
        st.emit(ShelfEvent::Changed(id.clone()));
        Ok(())
    }

    fn subscribe(&self) -> Receiver<ShelfEvent> {
        self.subscribe_with_wake(Arc::new(|| {}))
    }

    fn subscribe_with_wake(&self, wake: EventWake) -> Receiver<ShelfEvent> {
        let (tx, rx) = channel();
        self.lock().subscribers.push((tx, wake));
        rx
    }

    fn try_present_types(&self, tab: &crate::LibraryTab) -> Result<Vec<crate::TypeFilter>> {
        let st = self.lock();
        let (mut text, mut link, mut image, mut video, mut file, mut color, mut code) =
            (false, false, false, false, false, false, false);
        for it in st.items.iter().filter(|it| tab.matches(it)) {
            match it.kind {
                Kind::Text => {
                    text = true;
                    if !code && crate::TypeFilter::Code.matches(it) {
                        code = true;
                    }
                }
                Kind::Link => link = true,
                Kind::Image => image = true,
                Kind::Video => video = true,
                Kind::File => file = true,
                Kind::Color => color = true,
            }
            if text && link && image && video && file && color && code {
                break;
            }
        }
        let mut out = Vec::with_capacity(7);
        for (present, tf) in [
            (text, crate::TypeFilter::Text),
            (link, crate::TypeFilter::Link),
            (image, crate::TypeFilter::Image),
            (video, crate::TypeFilter::Video),
            (file, crate::TypeFilter::File),
            (color, crate::TypeFilter::Color),
            (code, crate::TypeFilter::Code),
        ] {
            if present {
                out.push(tf);
            }
        }
        Ok(out)
    }
}

/// A call recorded by [`FakeShelfApi`] for the side-effect methods.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FakeCall {
    Open(ItemId),
    Reveal(ItemId),
    CopyToClipboard(ItemId),
    CopyAsPlainText(ItemId),
    CopyTransformed(ItemId, TransformKind),
    /// Several items copied as one clipboard entry, in order.
    CopyItemsToClipboard(Vec<ItemId>),
    Send(DeviceId, Vec<ItemId>),
    RevealSecret(ItemId),
    Protect(ItemId),
    Unprotect(ItemId),
    UpdateSecret(ItemId),
    AuthorizeSecretDrag(Vec<ItemId>),
}

struct FakeSend {
    bytes_total: u64,
    items_total: u32,
    /// Advances by one on every `send_progress` call: 0..=4 (4 = done).
    step: u64,
    cancelled: bool,
}

/// [`ShelfApi`] backed by a [`FakeStore`] full of sample data.
type FakeExporter = Box<dyn Fn(&ItemId) -> Result<()> + Send + Sync>;
type FakeDragAuthorizer = Box<dyn Fn(&[ItemId]) -> Result<()> + Send + Sync>;

pub struct FakeShelfApi {
    store: Arc<FakeStore>,
    devices: Mutex<Vec<Device>>,
    device_subscribers: Mutex<Vec<(Sender<()>, EventWake)>>,
    settings: Mutex<ShelfSettings>,
    sends: Mutex<HashMap<String, FakeSend>>,
    calls: Mutex<Vec<FakeCall>>,
    exporter: Option<FakeExporter>,
    drag_authorizer: Option<FakeDragAuthorizer>,
    exported: Mutex<std::collections::HashSet<ItemId>>,
    unlocked: crate::SecretSessions,
}

impl Default for FakeShelfApi {
    fn default() -> Self {
        Self::new()
    }
}

impl FakeShelfApi {
    /// Sample data relative to the current time.
    pub fn new() -> Self {
        Self::with_now(crate::now_secs())
    }

    /// Sample data relative to `now` (deterministic, for screenshots and tests).
    pub fn with_now(now: u64) -> Self {
        let store = Arc::new(FakeStore::new());
        seed(&store, now);
        Self::with_store(store, sample_devices())
    }

    /// Wrap an existing store (e.g. an empty one for empty-state screenshots).
    pub fn with_store(store: Arc<FakeStore>, devices: Vec<Device>) -> Self {
        let settings = ShelfSettings {
            ..ShelfSettings::default()
        };
        Self {
            store,
            devices: Mutex::new(devices),
            device_subscribers: Mutex::new(Vec::new()),
            settings: Mutex::new(settings),
            sends: Mutex::new(HashMap::new()),
            calls: Mutex::new(Vec::new()),
            exporter: None,
            drag_authorizer: None,
            exported: Mutex::default(),
            unlocked: crate::SecretSessions::default(),
        }
    }

    /// Configure a custom drop-time secret drag authorizer for tests (e.g. simulate cancel/error
    /// or count prompts). When `Ok(())` is returned, `authorize_protected_drag` grants the 60 s
    /// unlock session for each requested item id.
    pub fn with_drag_authorizer(
        mut self,
        authorizer: impl Fn(&[ItemId]) -> Result<()> + Send + Sync + 'static,
    ) -> Self {
        self.drag_authorizer = Some(Box::new(authorizer));
        self
    }

    /// Mark a concealed secret as unlocked in this fake API (for drag/Quick Send UI tests).
    pub fn unlock_secret_for_test(&self, id: &ItemId) {
        self.unlocked
            .grant(std::slice::from_ref(id), std::time::Instant::now());
    }

    /// Revoke a concealed secret's unlock grant in this fake API (simulating expiry or lock).
    pub fn lock_secret_for_test(&self, id: &ItemId) {
        self.unlocked.lock(id);
    }

    pub fn with_exporter(mut self, exporter: impl Fn(&ItemId) -> Result<()> + Send + Sync + 'static) -> Self {
        self.exporter = Some(Box::new(exporter));
        self
    }

    /// The concrete store (for test setup).
    pub fn fake_store(&self) -> Arc<FakeStore> {
        self.store.clone()
    }

    /// Side-effect calls made so far.
    pub fn calls(&self) -> Vec<FakeCall> {
        lock(&self.calls).clone()
    }

    pub fn set_settings(&self, s: ShelfSettings) {
        *lock(&self.settings) = s;
        self.notify_devices();
    }

    /// Replace the device list and notify device subscribers.
    pub fn set_devices(&self, d: Vec<Device>) {
        *lock(&self.devices) = d;
        self.notify_devices();
    }

    fn notify_devices(&self) {
        lock(&self.device_subscribers).retain(|(tx, wake)| {
            if tx.send(()).is_err() {
                return false;
            }
            wake();
            true
        });
    }

    fn record(&self, c: FakeCall) {
        lock(&self.calls).push(c);
    }

    fn send_to_device_inner(
        &self,
        dev: &DeviceId,
        items: &[ItemId],
        allow_unlocked_secrets: bool,
    ) -> Result<SendHandle> {
        if !self.devices().iter().any(|d| &d.id == dev && d.online) {
            return Err(ShelfError::DeviceNotFound(dev.0.clone()));
        }
        if items.is_empty() {
            return Err(ShelfError::InvalidInput("nothing to send".into()));
        }
        let mut bytes_total = 0;
        for id in items {
            let it = self
                .store
                .get(id)
                .ok_or_else(|| ShelfError::ItemNotFound(id.0.clone()))?;
            if it.secret_concealed {
                if !allow_unlocked_secrets {
                    return Err(ShelfError::InvalidInput(
                        "Concealed secrets stay on this PC and cannot be sent".into(),
                    ));
                }
                if !self.secret_unlocked(id) {
                    return Err(ShelfError::InvalidInput(
                        "Unlock this secret before sending it".into(),
                    ));
                }
            }
            bytes_total += it.payload.size();
        }
        self.record(FakeCall::Send(dev.clone(), items.to_vec()));
        let mut sends = lock(&self.sends);
        let h = SendHandle(format!("send-{}", sends.len() + 1));
        sends.insert(
            h.0.clone(),
            FakeSend {
                bytes_total,
                items_total: items.len() as u32,
                step: 0,
                cancelled: false,
            },
        );
        Ok(h)
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl ShelfApi for FakeShelfApi {
    fn store(&self) -> Arc<dyn ItemStore> {
        self.store.clone()
    }

    fn devices(&self) -> Vec<Device> {
        lock(&self.devices).clone()
    }

    fn subscribe_devices_with_wake(&self, wake: EventWake) -> Receiver<()> {
        let (tx, rx) = channel();
        lock(&self.device_subscribers).push((tx, wake));
        rx
    }

    fn send_to_device(&self, dev: &DeviceId, items: &[ItemId]) -> Result<SendHandle> {
        self.send_to_device_inner(dev, items, false)
    }

    fn send_unlocked_to_device(&self, dev: &DeviceId, items: &[ItemId]) -> Result<SendHandle> {
        self.send_to_device_inner(dev, items, true)
    }

    fn send_progress(&self, h: &SendHandle) -> SendProgress {
        let mut sends = lock(&self.sends);
        let Some(s) = sends.get_mut(&h.0) else {
            return SendProgress {
                state: SendState::Failed("unknown transfer".into()),
                bytes_sent: 0,
                bytes_total: 0,
                items_done: 0,
                items_total: 0,
            };
        };
        let step = s.step.min(4);
        let state = if s.cancelled {
            SendState::Cancelled
        } else {
            s.step += 1;
            match step {
                0 => SendState::Queued,
                1..=3 => SendState::Sending,
                _ => SendState::Done,
            }
        };
        let frac = |n: u64| n * step / 4;
        SendProgress {
            state,
            bytes_sent: frac(s.bytes_total),
            bytes_total: s.bytes_total,
            items_done: frac(s.items_total as u64) as u32,
            items_total: s.items_total,
        }
    }

    fn cancel_send(&self, h: &SendHandle) -> Result<()> {
        let mut sends = lock(&self.sends);
        let send = sends
            .get_mut(&h.0)
            .filter(|send| send.step <= 4)
            .ok_or_else(|| ShelfError::InvalidInput("No active transfer".into()))?;
        send.cancelled = true;
        Ok(())
    }

    fn save_to_device(&self, id: &ItemId) -> Result<()> {
        if let Some(exporter) = &self.exporter {
            exporter(id)?;
        }
        lock(&self.exported).insert(id.clone());
        Ok(())
    }

    fn was_exported(&self, id: &ItemId) -> bool {
        lock(&self.exported).contains(id)
    }

    fn promote(&self, id: &ItemId) -> Result<()> {
        let mut state = self.store.lock();
        let item = state.find_mut(id)?;
        if item.lane != Lane::QuickSend {
            return Err(ShelfError::InvalidInput(
                "only Quick Send items can be saved".into(),
            ));
        }
        item.expires_at = None;
        state.emit(ShelfEvent::Changed(id.clone()));
        Ok(())
    }

    fn delete(&self, id: &ItemId) -> Result<()> {
        if let Some(item) = self.store.get(id) {
            if !self.protection_state(&item).allows(crate::ItemAction::Delete) {
                return Err(ShelfError::InvalidInput(
                    "Unlock this secret before deleting it".into(),
                ));
            }
        }
        self.unlocked.forget(id);
        self.store.delete(id)
    }

    fn category_cloud(&self, id: &CategoryId) -> Option<bool> {
        self.store
            .lock()
            .category_cloud
            .get(id)
            .copied()
            .or_else(|| (id.0 == "all").then_some(false))
    }

    fn set_category_cloud(&self, id: &CategoryId, cloud: bool) -> Result<()> {
        self.store.set_category_cloud(id, cloud)
    }

    fn turn_off_category_backup(&self, id: &CategoryId, _remove_from_drive: bool) -> Result<()> {
        // The fake has no Drive state; either answer turns backup off.
        self.store.set_category_cloud(id, false)
    }

    fn category_shared(&self, id: &CategoryId) -> Option<bool> {
        self.store
            .category_shared(id)
            .or_else(|| (id.0 == "all").then_some(true))
    }

    fn set_category_shared(&self, id: &CategoryId, shared: bool) -> Result<()> {
        self.store.set_category_shared(id, shared)
    }

    fn set_category_color(&self, id: &CategoryId, color: Option<String>) -> Result<()> {
        self.store.set_category_color(id, color.as_deref())
    }

    fn delete_category(&self, id: &CategoryId) -> Result<()> {
        match self.store.delete_category(id)? {
            true => Ok(()),
            false => Err(ShelfError::CategoryNotFound(id.0.clone())),
        }
    }

    fn settings(&self) -> ShelfSettings {
        lock(&self.settings).clone()
    }

    fn turn_on_clipboard_history(&self) -> Result<()> {
        lock(&self.settings).clipboard_capture = true;
        Ok(())
    }

    fn open(&self, id: &ItemId) -> Result<()> {
        self.record(FakeCall::Open(id.clone()));
        Ok(())
    }

    fn reveal(&self, id: &ItemId) {
        self.record(FakeCall::Reveal(id.clone()));
    }

    fn copy_to_clipboard(&self, id: &ItemId) -> Result<()> {
        self.record(FakeCall::CopyToClipboard(id.clone()));
        Ok(())
    }

    fn copy_as_plain_text(&self, id: &ItemId) -> Result<()> {
        self.record(FakeCall::CopyAsPlainText(id.clone()));
        Ok(())
    }

    fn copy_transformed(&self, id: &ItemId, transform: TransformKind) -> Result<()> {
        let item = self
            .store
            .get(id)
            .ok_or_else(|| ShelfError::ItemNotFound(id.0.clone()))?;
        if item.secret_concealed {
            return Err(ShelfError::InvalidInput("Secret items cannot be transformed".into()));
        }
        let text = item
            .payload
            .as_text()
            .ok_or_else(|| ShelfError::InvalidInput("Item cannot be transformed".into()))?;
        transform
            .apply(text)
            .ok_or_else(|| ShelfError::InvalidInput("Transform not applicable".into()))?;
        self.record(FakeCall::CopyTransformed(id.clone(), transform));
        Ok(())
    }

    fn reveal_secret(&self, id: &ItemId) -> Result<String> {
        self.record(FakeCall::RevealSecret(id.clone()));
        if self.store.get(id).is_some_and(|it| it.secret_concealed) {
            self.unlocked
                .grant(std::slice::from_ref(id), std::time::Instant::now());
        }
        self.store
            .unseal_secret(id)?
            .ok_or_else(|| ShelfError::ItemNotFound(id.0.clone()))
    }

    fn protect_item(&self, id: &ItemId) -> Result<Item> {
        let item = self.store.protect_item(id)?;
        self.record(FakeCall::Protect(id.clone()));
        Ok(item)
    }

    fn unprotect_item(&self, id: &ItemId) -> Result<Item> {
        let item = self.store.unprotect_item(id)?;
        self.record(FakeCall::Unprotect(id.clone()));
        Ok(item)
    }

    fn update_secret(&self, id: &ItemId, value: String) -> Result<Item> {
        let item = self.store.update_secret_value(id, value)?;
        self.record(FakeCall::UpdateSecret(id.clone()));
        Ok(item)
    }

    fn secret_unlocked(&self, id: &ItemId) -> bool {
        !self.settings().require_auth_for_secrets
            || self.unlocked.is_unlocked(id, std::time::Instant::now())
    }

    fn secret_unlock_remaining(&self, id: &ItemId) -> Option<std::time::Duration> {
        if !self.settings().require_auth_for_secrets {
            return None;
        }
        self.unlocked.remaining(id, std::time::Instant::now())
    }

    fn has_unlocked_secrets(&self) -> bool {
        self.settings().require_auth_for_secrets
            && self.unlocked.has_active(std::time::Instant::now())
    }

    fn authorize_protected_drag(&self, ids: &[ItemId]) -> Result<()> {
        self.record(FakeCall::AuthorizeSecretDrag(ids.to_vec()));
        if let Some(auth) = &self.drag_authorizer {
            auth(ids)?;
        }
        self.unlocked.grant(ids, std::time::Instant::now());
        Ok(())
    }

    fn lock_secret(&self, id: &ItemId) {
        self.unlocked.lock(id);
    }

    fn end_secret_sessions(&self) {
        self.unlocked.end_all();
    }

    fn copy_items_to_clipboard(&self, ids: &[ItemId]) -> Result<()> {
        match ids {
            [id] => self.copy_to_clipboard(id),
            _ => {
                self.record(FakeCall::CopyItemsToClipboard(ids.to_vec()));
                Ok(())
            }
        }
    }
}

/// The two sample devices: an online, trusted phone and an offline laptop.
pub fn sample_devices() -> Vec<Device> {
    vec![
        Device {
            id: DeviceId("fp-pixel-8".into()),
            alias: "Pixel 8".into(),
            device_type: DeviceType::Mobile,
            online: true,
            queues_offline: false,
        },
        Device {
            id: DeviceId("fp-work-laptop".into()),
            alias: "Work Laptop".into(),
            device_type: DeviceType::Desktop,
            online: false,
            queues_offline: false,
        },
    ]
}

/// Ids of the sample categories.
pub const CAT_PROMPTS: &str = "cat-prompts";
pub const CAT_COLORS: &str = "cat-colors";
pub const CAT_ASSETS: &str = "cat-assets";
pub const CAT_INSPIRATIONS: &str = "cat-inspirations";

fn app(name: &str) -> Option<SourceApp> {
    Some(SourceApp {
        name: name.into(),
        key: Some(format!("exe:{}.exe", name.to_ascii_lowercase().replace(' ', ""))),
        icon_png: None,
    })
}

fn sample_dir() -> PathBuf {
    PathBuf::from(if cfg!(windows) {
        r"C:\CloudwindFake"
    } else {
        "/nonexistent/cloudwind-fake"
    })
}

/// Fill `store` with the sample categories and ~30 items relative to `now`.
pub fn seed(store: &FakeStore, now: u64) {
    for (i, (id, name)) in [
        (CAT_PROMPTS, "Prompts"),
        (CAT_COLORS, "Colors"),
        (CAT_ASSETS, "Assets"),
        (CAT_INSPIRATIONS, "Inspirations"),
    ]
    .into_iter()
    .enumerate()
    {
        store
            .upsert_category(Category {
                id: id.into(),
                name: name.into(),
                position: i as u32,
                color: None,
            })
            .expect("seed category");
    }

    let policy = RetentionPolicy::default();
    let min = 60;
    let hour = 3600;
    let day = 86_400;
    let dir = sample_dir();
    let phone = || Origin::device("Pixel 8");
    let quick = |at: u64| Some(quick_send_expires_at(at, &policy));
    let cat = |c: &str| Some(CategoryId(c.into()));

    // (offset seconds ago, item, link title) — offsets are distinct so dedupe never triggers.
    let mut samples: Vec<(NewItem, Option<&str>)> = Vec::new();
    let mut file = |ago: u64, lane: Lane, name: &str, size: u64, mime: &str, origin: Origin| {
        let at = now - ago;
        let n = NewItem::from_file(lane, dir.join(name), size, mime, None, origin, at);
        let n = if lane == Lane::QuickSend {
            n.expiring_at(quick(at))
        } else {
            n
        };
        samples.push((n, None));
    };
    // Quick Send lane: files from the phone.
    file(
        2 * min,
        Lane::QuickSend,
        "IMG_20261203_101500.jpg",
        3_670_016,
        "image/jpeg",
        phone(),
    );
    file(
        23 * min,
        Lane::QuickSend,
        "PXL_20261203_093012.mp4",
        48_234_496,
        "video/mp4",
        phone(),
    );
    file(
        hour,
        Lane::QuickSend,
        "Boarding pass.pdf",
        182_400,
        "application/pdf",
        phone(),
    );
    file(
        3 * hour,
        Lane::QuickSend,
        "Screenshot_20261203.png",
        912_384,
        "image/png",
        phone(),
    );
    file(
        5 * hour,
        Lane::QuickSend,
        "Recording 14.m4a",
        2_301_000,
        "audio/mp4",
        phone(),
    );
    file(
        20 * hour,
        Lane::QuickSend,
        "notes-export.zip",
        15_728_640,
        "application/zip",
        phone(),
    );
    // Clipboard lane: images / files copied on the PC.
    file(
        9 * min,
        Lane::Clipboard,
        "clip-2026-12-03-1014.png",
        524_288,
        "image/png",
        Origin::pc(app("Snipping Tool")),
    );
    file(
        2 * day,
        Lane::Clipboard,
        "moodboard-ref.webp",
        1_048_576,
        "image/webp",
        Origin::pc(app("Firefox")),
    );
    file(
        3 * day,
        Lane::Clipboard,
        "Q4 report.xlsx",
        88_064,
        "",
        Origin::pc(app("File Explorer")),
    );
    file(
        4 * day,
        Lane::Clipboard,
        "demo.mov",
        104_857_600,
        "",
        Origin::pc(app("File Explorer")),
    );

    let mut text = |ago: u64, lane: Lane, s: &str, origin: Origin, title: Option<&'static str>| {
        let at = now - ago;
        let n = NewItem::from_text(lane, s, origin, at);
        let n = if lane == Lane::QuickSend {
            n.expiring_at(quick(at))
        } else {
            n
        };
        samples.push((n, title));
    };
    // Quick Send lane: text / link / color from the phone.
    text(
        7 * min,
        Lane::QuickSend,
        "Wi-Fi password for the guest network is on the fridge",
        phone(),
        None,
    );
    text(
        40 * min,
        Lane::QuickSend,
        "https://www.rust-lang.org/learn",
        phone(),
        Some("Learn Rust"),
    );
    text(2 * hour, Lane::QuickSend, "#FF6B35", phone(), None);
    // Clipboard lane: text.
    text(
        min,
        Lane::Clipboard,
        "cargo test --workspace",
        Origin::pc(app("Windows Terminal")),
        None,
    );
    text(
        15 * min,
        Lane::Clipboard,
        "Meeting moved to Thursday 3pm, same room.",
        Origin::pc(app("Outlook")),
        None,
    );
    text(50 * min, Lane::Clipboard, "Lorem ipsum dolor sit amet, consectetur adipiscing elit, sed do eiusmod tempor incididunt ut labore et dolore magna aliqua. Ut enim ad minim veniam, quis nostrud exercitation ullamco laboris.", Origin::pc(app("Notepad")), None);
    text(
        4 * hour,
        Lane::Clipboard,
        "fn main() {\n    println!(\"hello\");\n}",
        Origin::pc(app("Visual Studio Code")),
        None,
    );
    text(
        day,
        Lane::Clipboard,
        "Thanks! I'll take a look tomorrow morning.",
        Origin::pc(app("Slack")),
        None,
    );
    // Clipboard lane: links.
    text(
        30 * min,
        Lane::Clipboard,
        "https://slint.dev/docs",
        Origin::pc(app("Microsoft Edge")),
        Some("Slint Documentation"),
    );
    text(
        6 * hour,
        Lane::Clipboard,
        "https://github.com/rust-lang/cargo",
        Origin::pc(app("Firefox")),
        Some("rust-lang/cargo"),
    );
    text(
        2 * day,
        Lane::Clipboard,
        "https://en.wikipedia.org/wiki/Cloud",
        Origin::pc(app("Firefox")),
        None,
    );
    // Clipboard lane: colors.
    text(
        12 * min,
        Lane::Clipboard,
        "#0080ff",
        Origin::pc(app("Figma")),
        None,
    );
    text(
        3 * hour,
        Lane::Clipboard,
        "#1E1E1E",
        Origin::pc(app("Figma")),
        None,
    );
    text(
        8 * hour,
        Lane::Clipboard,
        "#22C55E80",
        Origin::pc(app("Figma")),
        None,
    );
    // Categorized / favorite items (permanent).
    samples.push((
        NewItem::from_text(
            Lane::Clipboard,
            "You are a senior Rust reviewer. Point out bugs first, style last.",
            Origin::pc(app("Notepad")),
            now - 5 * day,
        )
        .in_category(cat(CAT_PROMPTS))
        .favorited(true),
        None,
    ));
    samples.push((
        NewItem::from_text(
            Lane::Clipboard,
            "Summarize the following text in three bullet points:",
            Origin::pc(app("Notepad")),
            now - 6 * day,
        )
        .in_category(cat(CAT_PROMPTS)),
        None,
    ));
    samples.push((
        NewItem::from_text(
            Lane::Clipboard,
            "#7C3AED",
            Origin::pc(app("Figma")),
            now - 7 * day,
        )
        .in_category(cat(CAT_COLORS)),
        None,
    ));
    samples.push((
        NewItem::from_text(
            Lane::Clipboard,
            "#F5F5F4",
            Origin::pc(app("Figma")),
            now - 8 * day,
        )
        .in_category(cat(CAT_COLORS)),
        None,
    ));
    samples.push((
        NewItem::from_file(
            Lane::QuickSend,
            dir.join("logo-dark.svg"),
            4_096,
            "image/svg+xml",
            None,
            phone(),
            now - 9 * day,
        )
        .in_category(cat(CAT_ASSETS)),
        None,
    ));
    samples.push((
        NewItem::from_file(
            Lane::Clipboard,
            dir.join("hero-banner.png"),
            2_097_152,
            "image/png",
            None,
            Origin::pc(app("Photoshop")),
            now - 10 * day,
        )
        .in_category(cat(CAT_ASSETS)),
        None,
    ));
    samples.push((
        NewItem::from_text(
            Lane::Clipboard,
            "https://www.awwwards.com/",
            Origin::pc(app("Microsoft Edge")),
            now - 11 * day,
        )
        .in_category(cat(CAT_INSPIRATIONS))
        .favorited(true),
        Some("Awwwards - Website Awards"),
    ));
    samples.push((
        NewItem::from_file(
            Lane::Clipboard,
            dir.join("inspo-landscape.jpg"),
            3_145_728,
            "image/jpeg",
            None,
            Origin::pc(app("Pinterest")),
            now - 12 * day,
        )
        .in_category(cat(CAT_INSPIRATIONS)),
        None,
    ));
    samples.push((
        NewItem::from_text(
            Lane::QuickSend,
            "Address: 221B Baker Street, London",
            phone(),
            now - 13 * day,
        )
        .favorited(true),
        None,
    ));

    for (n, title) in samples {
        let item = store.insert(n).expect("seed item");
        if let Some(t) = title {
            let meta = LinkMeta {
                title: Some(t.into()),
                image: None,
                fetched_at: now,
                ..Default::default()
            };
            store
                .set_link_meta(&item.id, Some(meta))
                .expect("seed link meta");
        }
    }
    debug_assert!(Kind::ALL
        .iter()
        .all(|k| store.lock().items.iter().any(|it| it.kind == *k)));
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::TryRecvError;

    const NOW: u64 = 1_800_000_000;

    fn drain(rx: &Receiver<ShelfEvent>) -> Vec<ShelfEvent> {
        rx.try_iter().collect()
    }

    #[test]
    fn sample_data_covers_everything() {
        let api = FakeShelfApi::with_now(NOW);
        let store = api.store();
        let all = store.list(&Query::All, usize::MAX, 0);
        assert!((28..=40).contains(&all.len()), "{}", all.len());
        for k in Kind::ALL {
            assert!(all.iter().any(|it| it.kind == k), "missing {k:?}");
        }
        for lane in [Lane::QuickSend, Lane::Clipboard] {
            assert!(
                all.iter().filter(|it| it.lane == lane).count() >= 5,
                "{lane:?}"
            );
        }
        let names: Vec<String> = store.categories().into_iter().map(|c| c.name).collect();
        assert_eq!(names, ["Prompts", "Colors", "Assets", "Inspirations"]);
        let counts = store.counts();
        assert_eq!(counts.all as usize, all.len());
        let favorites = store.list(&Query::Favorites, usize::MAX, 0);
        assert!(favorites.len() >= 2);
        assert!(favorites.iter().all(|item| item.lane == Lane::Clipboard && item.favorite));
        assert_eq!(counts.favorites as usize, favorites.len());
        assert!(counts.by_category.values().all(|n| *n >= 2));
        assert_eq!(api.devices().len(), 2);
        // Nothing in the sample set is already expired.
        assert_eq!(store.sweep(NOW, &RetentionPolicy::default()), 0);
        // Link titles were attached.
        assert!(all
            .iter()
            .any(|it| it.link_meta.as_ref().is_some_and(|m| m.title.is_some())));
    }

    #[test]
    fn insert_list_get_query_search() {
        let s = FakeStore::new();
        s.upsert_category(Category {
            id: "p".into(),
            name: "Prompts".into(),
            position: 0,
            color: None,
        })
        .unwrap();
        let a = s
            .insert(NewItem::from_text(
                Lane::Clipboard,
                "alpha text",
                Origin::pc(None),
                10,
            ))
            .unwrap();
        let b = s
            .insert(NewItem::from_text(
                Lane::QuickSend,
                "#abc",
                Origin::device("Pixel"),
                20,
            ))
            .unwrap();
        let c = s
            .insert(
                NewItem::from_text(Lane::Clipboard, "beta", Origin::pc(None), 30)
                    .in_category(Some("p".into())),
            )
            .unwrap();
        assert_eq!(s.get(&a.id), Some(a.clone()));
        assert_eq!(s.get(&ItemId("nope".into())), None);
        let ids = |q: Query, limit, off| {
            s.list(&q, limit, off)
                .into_iter()
                .map(|i| i.id)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            ids(Query::All, 10, 0),
            vec![c.id.clone(), b.id.clone(), a.id.clone()]
        );
        assert_eq!(ids(Query::All, 1, 1), vec![b.id.clone()]);
        assert_eq!(ids(Query::All, 10, 5), Vec::<ItemId>::new());
        assert_eq!(
            ids(Query::Lane(Lane::Clipboard), 10, 0),
            vec![c.id.clone(), a.id.clone()]
        );
        assert_eq!(ids(Query::Category("p".into()), 10, 0), vec![c.id.clone()]);
        assert_eq!(
            ids(Query::Search("ALPHA".into()), 10, 0),
            vec![a.id.clone()]
        );
        assert_eq!(
            ids(Query::Search("#aabbcc".into()), 10, 0),
            vec![b.id.clone()]
        );
        assert_eq!(
            ids(Query::Search("pixel".into()), 10, 0),
            vec![b.id.clone()]
        );
        s.set_favorite(&a.id, true).unwrap();
        assert_eq!(ids(Query::Favorites, 10, 0), vec![a.id.clone()]);
        let counts = s.counts();
        assert_eq!(
            (
                counts.all,
                counts.clipboard,
                counts.quick_send,
                counts.favorites
            ),
            (3, 2, 1, 1)
        );
        assert_eq!(counts.category(&"p".into()), 1);
    }

    #[test]
    fn errors() {
        let s = FakeStore::new();
        let a = s
            .insert(NewItem::from_text(
                Lane::Clipboard,
                "x",
                Origin::pc(None),
                1,
            ))
            .unwrap();
        let missing = ItemId("missing".into());
        assert!(matches!(
            s.delete(&missing),
            Err(ShelfError::ItemNotFound(_))
        ));
        assert!(matches!(
            s.set_favorite(&missing, true),
            Err(ShelfError::ItemNotFound(_))
        ));
        assert!(matches!(
            s.set_category(&a.id, Some("nope".into())),
            Err(ShelfError::CategoryNotFound(_))
        ));
        assert!(matches!(
            s.insert(
                NewItem::from_text(Lane::Clipboard, "y", Origin::pc(None), 1)
                    .in_category(Some("nope".into()))
            ),
            Err(ShelfError::CategoryNotFound(_))
        ));
        assert!(matches!(
            s.upsert_category(Category {
                id: "c".into(),
                name: " ".into(),
                position: 0,
                color: None,
            }),
            Err(ShelfError::InvalidInput(_))
        ));
    }

    #[test]
    fn dedupe_on_insert() {
        let s = FakeStore::new();
        let rx = s.subscribe();
        let a = s
            .insert(NewItem::from_text(
                Lane::Clipboard,
                "same",
                Origin::pc(None),
                100,
            ))
            .unwrap();
        drain(&rx);
        let again = s
            .insert(NewItem::from_text(
                Lane::Clipboard,
                "same",
                Origin::pc(None),
                102,
            ))
            .unwrap();
        assert_eq!(again.id, a.id);
        assert_eq!(rx.try_recv(), Err(TryRecvError::Empty));
        let later = s
            .insert(NewItem::from_text(
                Lane::Clipboard,
                "same",
                Origin::pc(None),
                103,
            ))
            .unwrap();
        assert_ne!(later.id, a.id);
        assert_eq!(s.len(), 2);
    }

    #[test]
    fn subscribe_events() {
        let s = FakeStore::new();
        let rx = s.subscribe();
        let rx2 = s.subscribe();
        s.upsert_category(Category {
            id: "p".into(),
            name: "P".into(),
            position: 0,
            color: None,
        })
        .unwrap();
        let a = s
            .insert(NewItem::from_text(
                Lane::Clipboard,
                "x",
                Origin::pc(None),
                1,
            ))
            .unwrap();
        s.set_favorite(&a.id, true).unwrap();
        s.set_category(&a.id, Some("p".into())).unwrap();
        s.delete(&a.id).unwrap();
        let expected = vec![
            ShelfEvent::CountsChanged,
            ShelfEvent::Added(a.id.clone()),
            ShelfEvent::CountsChanged,
            ShelfEvent::Changed(a.id.clone()),
            ShelfEvent::CountsChanged,
            ShelfEvent::Changed(a.id.clone()),
            ShelfEvent::CountsChanged,
            ShelfEvent::Removed(a.id.clone()),
            ShelfEvent::CountsChanged,
        ];
        assert_eq!(drain(&rx), expected);
        drop(rx2); // a dropped receiver is forgotten, not an error
        s.insert(NewItem::from_text(
            Lane::Clipboard,
            "y",
            Origin::pc(None),
            1,
        ))
        .unwrap();
        assert_eq!(drain(&rx).len(), 2);
        assert_eq!(s.lock().subscribers.len(), 1);
    }

    #[test]
    fn subscribe_across_threads() {
        let s = Arc::new(FakeStore::new());
        let rx = s.subscribe();
        let s2 = s.clone();
        std::thread::spawn(move || {
            s2.insert(NewItem::from_text(
                Lane::Clipboard,
                "t",
                Origin::pc(None),
                1,
            ))
            .unwrap();
        })
        .join()
        .unwrap();
        assert!(matches!(rx.recv().unwrap(), ShelfEvent::Added(_)));
    }

    #[test]
    fn sweep_uses_retention_rules() {
        let s = FakeStore::new();
        let p = RetentionPolicy {
            clipboard_max_items: 2,
            ..RetentionPolicy::default()
        };
        let q = s
            .insert(
                NewItem::from_text(Lane::QuickSend, "q", Origin::device("p"), 0)
                    .expiring_at(Some(50)),
            )
            .unwrap();
        for i in 0..3 {
            s.insert(NewItem::from_text(
                Lane::Clipboard,
                format!("c{i}"),
                Origin::pc(None),
                10 + i * 10,
            ))
            .unwrap();
        }
        let fav = s
            .insert(NewItem::from_text(Lane::Clipboard, "fav", Origin::pc(None), 0).favorited(true))
            .unwrap();
        let rx = s.subscribe();
        assert_eq!(s.sweep(100, &p), 2); // expired quick send + the oldest clipboard item
        assert!(s.get(&q.id).is_none());
        assert!(s.get(&fav.id).is_some());
        assert_eq!(s.len(), 3);
        let ev = drain(&rx);
        assert_eq!(ev.len(), 3);
        assert_eq!(ev.last(), Some(&ShelfEvent::CountsChanged));
        assert_eq!(s.sweep(100, &p), 0);
        assert!(drain(&rx).is_empty());
    }

    #[test]
    fn api_send_and_calls() {
        let api = FakeShelfApi::with_now(NOW);
        let items: Vec<ItemId> = api
            .store()
            .list(&Query::All, 2, 0)
            .into_iter()
            .map(|i| i.id)
            .collect();
        let phone = DeviceId("fp-pixel-8".into());
        assert!(matches!(
            api.send_to_device(&DeviceId("fp-work-laptop".into()), &items),
            Err(ShelfError::DeviceNotFound(_))
        ));
        assert!(matches!(
            api.send_to_device(&phone, &[]),
            Err(ShelfError::InvalidInput(_))
        ));
        let h = api.send_to_device(&phone, &items).unwrap();
        let states: Vec<SendState> = (0..6).map(|_| api.send_progress(&h).state).collect();
        assert_eq!(states[0], SendState::Queued);
        assert_eq!(states[2], SendState::Sending);
        assert_eq!(states[5], SendState::Done);
        let p = api.send_progress(&h);
        assert_eq!((p.bytes_sent, p.items_done), (p.bytes_total, 2));
        assert!(matches!(
            api.send_progress(&SendHandle("x".into())).state,
            SendState::Failed(_)
        ));
        api.open(&items[0]);
        api.reveal(&items[0]);
        api.copy_to_clipboard(&items[1]).unwrap();
        assert_eq!(
            api.calls(),
            vec![
                FakeCall::Send(phone, items.clone()),
                FakeCall::Open(items[0].clone()),
                FakeCall::Reveal(items[0].clone()),
                FakeCall::CopyToClipboard(items[1].clone()),
            ]
        );
    }

    #[test]
    fn set_thumb_preserves_concurrent_edits_and_never_resurrects() {
        let s = FakeStore::new();
        s.upsert_category(Category {
            id: "assets".into(),
            name: "Assets".into(),
            position: 0,
            color: None,
        })
        .unwrap();
        let item = s
            .insert(NewItem::from_file(
                Lane::QuickSend,
                PathBuf::from("/tmp/photo.png"),
                128,
                "image/png",
                None,
                Origin::device("Pixel"),
                100,
            ))
            .unwrap();
        // Stale snapshot taken before the user edits the item.
        let stale = s.get(&item.id).unwrap();

        // User favorites, moves to a category, and link metadata is attached.
        s.set_favorite(&item.id, true).unwrap();
        s.set_category(&item.id, Some("assets".into())).unwrap();
        let meta = LinkMeta {
            title: Some("Title".into()),
            image: None,
            fetched_at: 200,
            ..Default::default()
        };
        s.set_link_meta(&item.id, Some(meta.clone())).unwrap();

        // Background thumbnail worker writes only the thumb field.
        let rx = s.subscribe();
        let thumb = PathBuf::from("/thumbs/photo.png");
        s.set_thumb(&stale.id, Some(&thumb)).unwrap();
        assert_eq!(drain(&rx), vec![ShelfEvent::Changed(item.id.clone())]);

        let after = s.get(&item.id).unwrap();
        assert_eq!(after.thumb, Some(thumb.clone()));
        assert!(after.favorite);
        assert_eq!(after.category, Some("assets".into()));
        assert_eq!(after.link_meta, Some(meta));

        // Clearing the thumb keeps all other fields intact.
        s.set_thumb(&stale.id, None).unwrap();
        let cleared = s.get(&item.id).unwrap();
        assert_eq!(cleared.thumb, None);
        assert!(cleared.favorite);
        assert_eq!(cleared.category, Some("assets".into()));

        // Deleted meanwhile: set_thumb fails with ItemNotFound and does not resurrect.
        s.delete(&item.id).unwrap();
        assert!(matches!(
            s.set_thumb(&stale.id, Some(&thumb)),
            Err(ShelfError::ItemNotFound(_))
        ));
        assert!(s.get(&item.id).is_none());
        assert!(s.is_empty());
    }

    #[test]
    fn api_is_object_safe_and_shareable() {
        let api: Arc<dyn ShelfApi> = Arc::new(FakeShelfApi::with_now(NOW));
        let a2 = api.clone();
        std::thread::spawn(move || assert!(a2.store().counts().all > 0))
            .join()
            .unwrap();
    }
}
