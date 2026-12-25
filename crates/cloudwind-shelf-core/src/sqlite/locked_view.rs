//! The Shelf's store with locked collections that can be opened (docs/LOCKED_COLLECTIONS.md).
//!
//! [`LockedShelf`] stands in front of the [`SqliteStore`]. Closed, items of locked collections
//! do not exist for it. Open, what is in them is decrypted into memory and answers every question
//! about those collections, search included; everything else goes to the store as before.
//! Files are decrypted only when one is asked for. Whoever calls [`LockedShelf::open`] has
//! asked the person to unlock first.

use std::{
    io::{BufWriter, Write},
    path::{Path, PathBuf},
    sync::{
        mpsc::{self, Receiver},
        Arc, Mutex, MutexGuard,
    },
};

use base64::{engine::general_purpose::STANDARD, Engine as _};
use zeroize::{Zeroize as _, Zeroizing};

use super::{LockedItem, SqliteStore};
use crate::{
    error::{Result, ShelfError},
    health::StorageHealth,
    library::{LibraryFilter, LibraryPage, LibraryTab},
    model::{
        Category, CategoryId, Item, ItemId, Kind, Lane, LinkMeta, NewItem, Payload, RichFormats,
        SourceApp,
    },
    pictures::{show_pictures, Pictures},
    retention::RetentionPolicy,
    store::{Counts, EventWake, ItemStore, Query, ShelfEvent},
    vault::Envelope,
};

/// One item of an open locked collection. Its [`Item`] is kept as an ordinary hidden clipboard
/// item, so that the usual filters and search apply to it.
struct Entry {
    item: Item,
    envelope: Option<Zeroizing<Envelope>>,
}

#[derive(Default)]
struct Items(Vec<Entry>);

struct Open {
    items: Items,
    unreadable: usize,
    changes: Receiver<ShelfEvent>,
}

/// See the [module](self).
pub struct LockedShelf {
    main: Arc<SqliteStore>,
    open: Mutex<Option<Open>>,
}

fn is_closed(id: &ItemId) -> ShelfError {
    ShelfError::ItemNotFound(id.0.clone())
}

impl LockedShelf {
    pub fn new(main: Arc<SqliteStore>) -> Self {
        Self {
            main,
            open: Mutex::default(),
        }
    }

    /// Open all locked collections. Returns the number of items this device has no key for.
    pub fn open(&self) -> Result<usize> {
        let mut state = self.state();
        let changes = self.main.subscribe();
        let (items, unreadable) = self.read(Items::default())?;
        *state = Some(Open {
            items,
            unreadable,
            changes,
        });
        Ok(unreadable)
    }

    /// Forget everything that was decrypted.
    pub fn close(&self) {
        *self.state() = None;
        show_pictures(None);
    }

    pub fn is_open(&self) -> bool {
        self.state().is_some()
    }

    fn state(&self) -> MutexGuard<'_, Option<Open>> {
        self.open.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn read(&self, mut old: Items) -> Result<(Items, usize)> {
        let (rows, unreadable) = self.main.open_locked_items()?;
        let mut pictures = Pictures::new();
        let mut items = Vec::with_capacity(rows.len());
        for LockedItem { item, envelope } in rows {
            items.push(self.entry(item, envelope, &mut pictures));
        }
        old.wipe();
        show_pictures((!pictures.is_empty()).then_some(pictures));
        Ok((Items(items), unreadable))
    }

    fn entry(
        &self,
        mut item: Item,
        envelope: Option<Zeroizing<Envelope>>,
        pictures: &mut Pictures,
    ) -> Entry {
        item.lane = Lane::Clipboard;
        item.hidden_from_history = true;
        item.expires_at = None;
        let Some(envelope) = envelope else {
            return Entry {
                item,
                envelope: None,
            };
        };
        item.kind = super::kind_from_str(&envelope.kind).unwrap_or(Kind::File);
        // One that was protected before it came in here keeps its title until it is sealed again.
        item.custom_title = envelope.title.clone().or(item.custom_title);
        item.secret_kind = None;
        item.secret_concealed = false;
        item.origin.app = envelope.app.clone().map(|name| SourceApp {
            name,
            key: None,
            icon_png: None,
        });
        item.has_rich = !envelope.formats.is_empty();
        if let Some(name) = &envelope.name {
            let mime = envelope.mime.clone().unwrap_or_default();
            if mime.starts_with("video/") {
                item.kind = Kind::Video;
            }
            let size = envelope.size.unwrap_or_default();
            item.payload = match item.payload {
                Payload::PendingFile { sha256, .. } => Payload::PendingFile {
                    name: name.clone(),
                    size,
                    mime,
                    sha256,
                },
                // The path of the encrypted file would mislead; `file` makes a readable one.
                _ => Payload::File {
                    path: PathBuf::from("locked").join(&item.id.0),
                    name: name.clone(),
                    size,
                    mime,
                    sha256: None,
                },
            };
        } else {
            let text = match &envelope.text {
                Some(text) => text.clone(),
                None => self.long_text(&item.id, &envelope).unwrap_or_default(),
            };
            item.payload = match item.kind {
                Kind::Link => Payload::Url(text),
                Kind::Color => Payload::Hex(text),
                _ => Payload::Text(text),
            };
        }
        if let Some(link) = &envelope.link {
            item.link_meta = Some(LinkMeta {
                title: link.title.clone(),
                description: link.description.clone(),
                ..LinkMeta::default()
            });
        }
        if let Some(bytes) = envelope
            .thumb
            .as_ref()
            .and_then(|v| STANDARD.decode(v).ok())
        {
            let path = PathBuf::from("locked-picture").join(&item.id.0);
            pictures.insert(path.clone(), Arc::new(Zeroizing::new(bytes)));
            item.thumb = Some(path);
        }
        Entry {
            item,
            envelope: Some(envelope),
        }
    }

    /// A text that was too long for the envelope.
    fn long_text(&self, id: &ItemId, envelope: &Envelope) -> Option<String> {
        let mut bytes = Vec::new();
        self.main.read_locked_file(id, envelope, &mut bytes).ok()?;
        String::from_utf8(bytes).ok()
    }

    /// Ask the open items, brought up to date first. `None` while closed.
    fn with<T>(&self, ask: impl FnOnce(&Items) -> T) -> Option<T> {
        let mut state = self.state();
        let open = state.as_mut()?;
        let mut changed = false;
        while open.changes.try_recv().is_ok() {
            changed = true;
        }
        if changed {
            match self.read(std::mem::take(&mut open.items)) {
                Ok((items, unreadable)) => {
                    open.items = items;
                    open.unreadable = unreadable;
                }
                // The lock was taken off everything, or the store can't be read now.
                Err(_) => open.items = Items::default(),
            }
        }
        Some(ask(&open.items))
    }

    /// How many items this device has no key for. 0 while closed.
    pub fn unreadable(&self) -> usize {
        self.state().as_ref().map_or(0, |open| open.unreadable)
    }

    fn locked_tab(&self, tab: &LibraryTab) -> bool {
        matches!(tab, LibraryTab::Category(id) if self.main.category_locked(id))
    }

    /// The items the filter is about: of locked collections, or everything else.
    fn ask<T: Default>(
        &self,
        filter: &LibraryFilter,
        locked: impl FnOnce(&Items) -> Result<T>,
        main: impl FnOnce(&SqliteStore) -> Result<T>,
    ) -> Result<T> {
        if self.locked_tab(&filter.tab) {
            self.with(locked).unwrap_or_else(|| Ok(T::default()))
        } else {
            main(&self.main)
        }
    }

    /// Put a readable copy of a file from an open locked collection in a new folder in `dir`.
    /// The caller removes it.
    pub fn file(&self, id: &ItemId, dir: &Path) -> Result<PathBuf> {
        let envelope = self
            .with(|items| {
                items
                    .entry(id)
                    .map(|entry| entry.envelope.as_ref().map(|e| Zeroizing::new(Envelope::clone(e))))
            })
            .flatten()
            .ok_or_else(|| is_closed(id))?;
        self.readable_file(id, envelope, dir)
    }

    fn readable_file(
        &self,
        id: &ItemId,
        envelope: Option<Zeroizing<Envelope>>,
        dir: &Path,
    ) -> Result<PathBuf> {
        let Some(envelope) = envelope else {
            // Hidden and not sealed yet: its own file is still a plain one.
            return match self.main.try_get_item(id)?.map(|item| item.payload) {
                Some(Payload::File { path, .. }) if path.is_file() => Ok(path),
                _ => Err(is_closed(id)),
            };
        };
        super::protect::readable_copy(dir, envelope.name.as_deref().unwrap_or("file"), |out| {
            let mut out = BufWriter::new(out);
            self.main.read_locked_file(id, &envelope, &mut out)?;
            out.flush()?;
            Ok(())
        })
    }

    /// Read one item of a locked collection without opening them all, with a readable copy of its
    /// file in `dir`. For after an unlock of its own.
    pub fn read_one(&self, id: &ItemId, dir: &Path) -> Result<Item> {
        let item = self.main.try_get_item(id)?.ok_or_else(|| is_closed(id))?;
        let envelope = self.main.open_locked(id)?;
        let mut item = locked(
            self.entry(item, envelope, &mut Pictures::new())
                .item
                .clone(),
        );
        if let Payload::File { path, .. } = &mut item.payload {
            *path = self.readable_file(id, self.main.open_locked(id)?, dir)?;
        }
        Ok(item)
    }

}

impl Items {
    fn entry(&self, id: &ItemId) -> Option<&Entry> {
        self.0.iter().find(|entry| &entry.item.id == id)
    }

    fn shown(&self, id: &ItemId) -> Option<Item> {
        self.entry(id).map(|entry| locked(entry.item.clone()))
    }

    fn wipe(&mut self) {
        for entry in &mut self.0 {
            match &mut entry.item.payload {
                Payload::Text(text) | Payload::Url(text) | Payload::Hex(text) => text.zeroize(),
                Payload::File { name, .. } | Payload::PendingFile { name, .. } => name.zeroize(),
            }
            if let Some(title) = &mut entry.item.custom_title {
                title.zeroize();
            }
        }
        self.0.clear();
    }
}

impl Drop for Items {
    fn drop(&mut self) {
        self.wipe();
    }
}

/// Tell whoever gets the item that it is from a locked collection.
fn locked(mut item: Item) -> Item {
    item.lane = Lane::Locked;
    item
}

fn all_locked(items: Vec<Item>) -> Vec<Item> {
    items.into_iter().map(locked).collect()
}

fn read_only<T>() -> Result<T> {
    Err(ShelfError::Unsupported("changing open locked items".into()))
}

/// Only for reading: the trait's own methods do the filtering, ranking and paging.
impl ItemStore for Items {
    fn list(&self, q: &Query, limit: usize, offset: usize) -> Vec<Item> {
        let mut found: Vec<&Item> = self
            .0
            .iter()
            .map(|entry| &entry.item)
            .filter(|item| q.matches(item))
            .collect();
        found.sort_by(|a, b| (b.created_at, &b.id).cmp(&(a.created_at, &a.id)));
        found
            .into_iter()
            .skip(offset)
            .take(limit)
            .cloned()
            .collect()
    }
    fn counts(&self) -> Counts {
        Counts::default()
    }
    fn get(&self, id: &ItemId) -> Option<Item> {
        self.entry(id).map(|entry| entry.item.clone())
    }
    fn insert_grain_dictation(&self, _: NewItem) -> Result<Option<Item>> {
        read_only()
    }
    fn insert_with_status(&self, _: NewItem, _: bool) -> Result<(Item, bool)> {
        read_only()
    }
    fn set_category(&self, _: &ItemId, _: Option<CategoryId>) -> Result<()> {
        read_only()
    }
    fn set_favorite(&self, _: &ItemId, _: bool) -> Result<()> {
        read_only()
    }
    fn update_item(
        &self,
        _: &ItemId,
        _: Option<String>,
        _: Option<Option<String>>,
    ) -> Result<Item> {
        read_only()
    }
    fn set_thumb(&self, _: &ItemId, _: Option<&Path>) -> Result<()> {
        read_only()
    }
    fn delete(&self, _: &ItemId) -> Result<()> {
        read_only()
    }
    fn categories(&self) -> Vec<Category> {
        Vec::new()
    }
    fn upsert_category(&self, _: Category) -> Result<()> {
        read_only()
    }
    fn reorder_category(&self, _: &CategoryId, _: &CategoryId) -> Result<()> {
        read_only()
    }
    fn sweep(&self, _: u64, _: &RetentionPolicy) -> usize {
        0
    }
    fn subscribe(&self) -> Receiver<ShelfEvent> {
        mpsc::channel().1
    }
    fn subscribe_with_wake(&self, _: EventWake) -> Receiver<ShelfEvent> {
        mpsc::channel().1
    }
}

impl ItemStore for LockedShelf {
    fn list(&self, q: &Query, limit: usize, offset: usize) -> Vec<Item> {
        self.try_list(q, limit, offset).unwrap_or_default()
    }
    fn try_list(&self, q: &Query, limit: usize, offset: usize) -> Result<Vec<Item>> {
        match q {
            Query::Category(id) if self.main.category_locked(id) => Ok(self
                .with(|items| all_locked(items.list(q, limit, offset)))
                .unwrap_or_default()),
            _ => self.main.try_list(q, limit, offset),
        }
    }
    fn try_get(&self, id: &ItemId) -> Result<Option<Item>> {
        let item = self.main.try_get(id)?;
        if !item.as_ref().is_some_and(|item| item.lane == Lane::Locked) {
            return Ok(item);
        }
        Ok(self.with(|items| items.shown(id)).flatten())
    }
    fn get(&self, id: &ItemId) -> Option<Item> {
        self.try_get(id).ok().flatten()
    }
    fn try_get_card(&self, id: &ItemId) -> Result<Option<Item>> {
        let item = self.main.try_get_card(id)?;
        if !item.as_ref().is_some_and(|item| item.lane == Lane::Locked) {
            return Ok(item);
        }
        Ok(self.with(|items| items.shown(id)).flatten())
    }
    fn try_list_filtered(
        &self,
        filter: &LibraryFilter,
        limit: usize,
        offset: usize,
    ) -> Result<Vec<Item>> {
        self.ask(
            filter,
            |items| {
                items
                    .try_list_filtered(filter, limit, offset)
                    .map(all_locked)
            },
            |main| main.try_list_filtered(filter, limit, offset),
        )
    }
    fn try_list_cards(&self, filter: &LibraryFilter) -> Result<Vec<Item>> {
        self.ask(
            filter,
            |items| items.try_list_cards(filter).map(all_locked),
            |main| main.try_list_cards(filter),
        )
    }
    fn try_list_cards_page(
        &self,
        filter: &LibraryFilter,
        limit: usize,
        offset: usize,
        exclude_ids: &[ItemId],
    ) -> Result<LibraryPage> {
        self.ask(
            filter,
            |items| {
                let page = items.try_list_cards_page(filter, limit, offset, exclude_ids)?;
                Ok(LibraryPage {
                    total: page.total,
                    items: all_locked(page.items),
                })
            },
            |main| main.try_list_cards_page(filter, limit, offset, exclude_ids),
        )
    }
    fn try_list_cards_window(
        &self,
        filter: &LibraryFilter,
        limit: usize,
        offset: usize,
        exclude_ids: &[ItemId],
    ) -> Result<Vec<Item>> {
        self.ask(
            filter,
            |items| {
                items
                    .try_list_cards_window(filter, limit, offset, exclude_ids)
                    .map(all_locked)
            },
            |main| main.try_list_cards_window(filter, limit, offset, exclude_ids),
        )
    }
    fn try_list_card_ids(
        &self,
        filter: &LibraryFilter,
        limit: usize,
        offset: usize,
        exclude_ids: &[ItemId],
    ) -> Result<Vec<ItemId>> {
        self.ask(
            filter,
            |items| items.try_list_card_ids(filter, limit, offset, exclude_ids),
            |main| main.try_list_card_ids(filter, limit, offset, exclude_ids),
        )
    }
    fn try_card_index(
        &self,
        filter: &LibraryFilter,
        id: &ItemId,
        exclude_ids: &[ItemId],
    ) -> Result<Option<usize>> {
        self.ask(
            filter,
            |items| items.try_card_index(filter, id, exclude_ids),
            |main| main.try_card_index(filter, id, exclude_ids),
        )
    }
    fn try_present_types(&self, tab: &LibraryTab) -> Result<Vec<crate::TypeFilter>> {
        if self.locked_tab(tab) {
            self.with(|items| items.try_present_types(tab))
                .unwrap_or_else(|| Ok(Vec::new()))
        } else {
            self.main.try_present_types(tab)
        }
    }
    fn try_search_facets(&self, filter: &LibraryFilter) -> Result<crate::SearchFacets> {
        self.ask(
            filter,
            |items| items.try_search_facets(filter),
            |main| main.try_search_facets(filter),
        )
    }
    fn get_rich_formats(&self, id: &ItemId) -> Result<RichFormats> {
        if !self.is_locked(id) {
            return self.main.get_rich_formats(id);
        }
        let read = |entry: &Entry, name: &str| {
            let value = entry.envelope.as_ref()?.formats.get(name)?;
            STANDARD.decode(value).ok()
        };
        Ok(self
            .with(|items| {
                items.entry(id).map(|entry| RichFormats {
                    html: read(entry, "html"),
                    rtf: read(entry, "rtf"),
                })
            })
            .flatten()
            .unwrap_or_default())
    }
    fn rich_format_kinds(&self, id: &ItemId) -> (bool, bool) {
        if !self.is_locked(id) {
            return self.main.rich_format_kinds(id);
        }
        self.with(|items| {
            let formats = &items.entry(id)?.envelope.as_ref()?.formats;
            Some((formats.contains_key("html"), formats.contains_key("rtf")))
        })
        .flatten()
        .unwrap_or_default()
    }
    fn update_item(
        &self,
        id: &ItemId,
        text: Option<String>,
        custom_title: Option<Option<String>>,
    ) -> Result<Item> {
        if self.is_locked(id) && !self.is_open() {
            return Err(is_closed(id));
        }
        self.main.update_item(id, text, custom_title)?;
        self.try_get(id)?.ok_or_else(|| is_closed(id))
    }

    fn counts(&self) -> Counts {
        self.try_counts().unwrap_or_default()
    }
    /// The items of locked collections count only there, and only while they are open.
    fn try_counts(&self) -> Result<Counts> {
        let mut counts = self.main.try_counts()?;
        self.with(|items| {
            for entry in &items.0 {
                for category in entry.item.all_categories() {
                    if self.main.category_locked(&category) {
                        *counts.by_category.entry(category).or_insert(0) += 1;
                    }
                }
            }
        });
        Ok(counts)
    }
    fn insert_grain_dictation(&self, item: NewItem) -> Result<Option<Item>> {
        self.main.insert_grain_dictation(item)
    }
    fn insert_with_status(&self, item: NewItem, refresh_history: bool) -> Result<(Item, bool)> {
        self.main.insert_with_status(item, refresh_history)
    }
    fn insert_for_capture(
        &self,
        item: NewItem,
        hidden_from_history: bool,
        local_only: bool,
    ) -> Result<(Item, bool)> {
        self.main
            .insert_for_capture(item, hidden_from_history, local_only)
    }
    fn set_category(&self, id: &ItemId, c: Option<CategoryId>) -> Result<()> {
        self.main.set_category(id, c)
    }
    fn add_category(&self, id: &ItemId, c: &CategoryId) -> Result<()> {
        self.main.add_category(id, c)
    }
    fn remove_category(&self, id: &ItemId, c: &CategoryId) -> Result<()> {
        self.main.remove_category(id, c)
    }
    fn set_favorite(&self, id: &ItemId, fav: bool) -> Result<()> {
        self.main.set_favorite(id, fav)
    }
    fn set_thumb(&self, id: &ItemId, thumb: Option<&Path>) -> Result<()> {
        self.main.set_thumb(id, thumb)
    }
    fn set_rich_formats(&self, id: &ItemId, html: Option<&[u8]>, rtf: Option<&[u8]>) -> Result<()> {
        self.main.set_rich_formats(id, html, rtf)
    }
    fn set_hidden_from_history(&self, id: &ItemId, hidden: bool) -> Result<()> {
        self.main.set_hidden_from_history(id, hidden)
    }
    fn touch_used(&self, id: &ItemId, now: u64) -> Result<()> {
        self.main.touch_used(id, now)
    }
    fn delete(&self, id: &ItemId) -> Result<()> {
        self.main.delete(id)
    }
    fn categories(&self) -> Vec<Category> {
        self.main.categories()
    }
    fn try_categories(&self) -> Result<Vec<Category>> {
        self.main.try_categories()
    }
    fn upsert_category(&self, c: Category) -> Result<()> {
        self.main.upsert_category(c)
    }
    fn reorder_category(&self, id: &CategoryId, anchor: &CategoryId) -> Result<()> {
        self.main.reorder_category(id, anchor)
    }
    fn sweep(&self, now: u64, policy: &RetentionPolicy) -> usize {
        self.main.sweep(now, policy)
    }
    fn subscribe(&self) -> Receiver<ShelfEvent> {
        self.main.subscribe()
    }
    fn subscribe_with_wake(&self, wake: EventWake) -> Receiver<ShelfEvent> {
        ItemStore::subscribe_with_wake(&*self.main, wake)
    }
    fn is_locked(&self, id: &ItemId) -> bool {
        self.main.is_locked_item(id)
    }
    fn health(&self) -> StorageHealth {
        self.main.health()
    }
    fn release_memory(&self) {
        self.main.release_memory();
    }
    fn unseal_secret(&self, id: &ItemId) -> Result<Option<String>> {
        self.main.unseal_secret(id)
    }
    fn unseal_protected(&self, id: &ItemId) -> Result<Option<crate::ProtectedPayload>> {
        self.main.unseal_protected(id)
    }
    fn protect_item(&self, id: &ItemId) -> Result<Item> {
        self.main.protect_item(id)
    }
    fn unprotect_item(&self, id: &ItemId) -> Result<Item> {
        self.main.unprotect_item(id)
    }
    fn update_secret_value(&self, id: &ItemId, value: String) -> Result<Item> {
        self.main.update_secret_value(id, value)
    }
    fn decrypt_protected_file(&self, id: &ItemId, dst_dir: &Path) -> Result<PathBuf> {
        self.main.decrypt_protected_file(id, dst_dir)
    }
    fn set_expires_at(&self, id: &ItemId, expires_at: Option<u64>) -> Result<()> {
        self.main.set_expires_at(id, expires_at)
    }
}
