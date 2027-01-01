//! The [`ItemStore`] contract, queries, counts and change events.

use std::{collections::BTreeMap, path::Path, sync::{mpsc::Receiver, Arc}};

use serde::{Deserialize, Serialize};

use crate::{
    error::Result,
    health::StorageHealth,
    model::{Category, CategoryId, Item, ItemId, Lane, NewItem, Payload, RichFormats},
    retention::RetentionPolicy,
};

/// Notification that an event channel has work to drain.
pub type EventWake = Arc<dyn Fn() + Send + Sync>;

/// What a tab / search shows.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "type", content = "value", rename_all = "snake_case")]
pub enum Query {
    /// Every item in a lane, categorized or not.
    Lane(Lane),
    Category(CategoryId),
    Favorites,
    All,
    /// Case-insensitive substring search (stores may use smarter matching, e.g. FTS5).
    Search(String),
    TypedSearch {
        kind: crate::TypeFilter,
        search: String,
    },
}

impl Query {
    /// Shelf search supports an optional leading type qualifier, such as
    /// "type:link Firefox". Unrecognized qualifiers are ordinary text.
    pub fn shelf_search(search: &str) -> Self {
        let search = search.trim();
        let token = search.split_whitespace().next().unwrap_or_default();
        if let Some(kind) = token
            .to_ascii_lowercase()
            .strip_prefix("type:")
            .and_then(crate::TypeFilter::parse)
        {
            return Self::TypedSearch {
                kind,
                search: search[token.len()..].trim_start().to_owned(),
            };
        }
        Self::Search(search.to_owned())
    }

    /// Reference semantics of a query for a single item. The SQLite store may implement
    /// `Search` differently (FTS5), but every other variant must match this exactly.
    pub fn matches(&self, item: &Item) -> bool {
        match self {
            Query::Lane(l) => {
                item.lane == *l && (*l != Lane::Clipboard || !item.hidden_from_history)
            }
            Query::Category(c) => item.lane != Lane::Locked && item.has_category(c),
            Query::Favorites => item.lane == Lane::Clipboard && item.favorite,
            Query::All => item.lane != Lane::Locked,
            Query::Search(needle) => item.lane != Lane::Locked && search_matches(item, needle),
            Query::TypedSearch { kind, search } => {
                item.lane != Lane::Locked && kind.matches(item) && search_matches(item, search)
            }
        }
    }
}

/// Build the lowercased searchable haystack for `item`, matching `sqlite::search_body`.
/// Concealed secrets expose ONLY their detected type label and optional custom title.
pub(crate) fn item_search_haystack(item: &Item) -> String {
    let sep = crate::kind::SEARCH_SEP.to_string();
    if item.secret_concealed {
        let mut parts: Vec<&str> = Vec::with_capacity(2);
        parts.push(item.secret_kind.map(|k| k.label()).unwrap_or("Secret"));
        if let Some(title) = item.custom_title.as_deref() {
            parts.push(title);
        }
        return parts.join(&sep).to_lowercase();
    }
    let mut parts: Vec<&str> = Vec::with_capacity(6);
    parts.push(match &item.payload {
        Payload::Text(s) | Payload::Url(s) | Payload::Hex(s) => s,
        Payload::File { name, .. } | Payload::PendingFile { name, .. } => name,
    });
    if let Some(title) = item.custom_title.as_deref() {
        parts.push(title);
    }
    if let Some(meta) = item.link_meta.as_ref() {
        if let Some(t) = meta.title.as_deref() {
            parts.push(t);
        }
        if let Some(d) = meta.description.as_deref() {
            parts.push(d);
        }
    }
    if let Some(a) = &item.origin.app {
        parts.push(&a.name);
    }
    parts.push(&item.origin.device);
    let mut body = parts.join(&sep).to_lowercase();
    if let Payload::Hex(hex) = &item.payload {
        if let Some(terms) = crate::kind::color_search_terms(hex) {
            body.push(crate::kind::SEARCH_SEP);
            body.push_str(&terms);
        }
    }
    body
}

/// Case-insensitive multi-word AND match over the item's text, URL, hex (plus colour names),
/// file name, custom title, link title & description, source-app name, and origin device.
/// An empty / whitespace-only needle matches everything.
/// Concealed secrets match only their detected type label and optional custom title (never their
/// secret value or source metadata).
pub(crate) fn search_matches(item: &Item, needle: &str) -> bool {
    let trimmed = needle.trim();
    if trimmed.is_empty() {
        return true;
    }
    let body = item_search_haystack(item);
    // Color queries like "light grey" match their exact phrase in `color_search_terms`.
    if crate::kind::parse_color_query(trimmed).is_some() {
        return body.contains(&trimmed.to_lowercase());
    }
    let terms = crate::search::parse_search_terms(trimmed);
    if terms.is_empty() {
        return true;
    }
    terms.iter().all(|t| body.contains(t.as_str()))
}

/// Typo-tolerant fallback matching for `item` (used only when exact multi-word search yields 0).
pub(crate) fn search_matches_fuzzy(item: &Item, needle: &str) -> bool {
    let trimmed = needle.trim();
    if trimmed.is_empty() {
        return true;
    }
    let terms = crate::search::parse_search_terms(trimmed);
    if terms.is_empty() || !crate::search::has_fuzzy_eligible_term(&terms) {
        return false;
    }
    let body = item_search_haystack(item);
    crate::search::fuzzy_terms_match(&terms, &body)
}

/// Badge counts for the tab chips.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Counts {
    /// Every item.
    pub all: u32,
    /// Items in the Quick Send lane (categorized included, same as [`Query::Lane`]).
    pub quick_send: u32,
    /// Items in the Clipboard lane ("History"; categorized included, same as [`Query::Lane`]).
    pub clipboard: u32,
    pub favorites: u32,
    /// Items per category. Every known category has an entry, possibly 0.
    pub by_category: BTreeMap<CategoryId, u32>,
}

impl Counts {
    /// Reference computation over a set of items and the known categories.
    pub fn compute<'a>(items: impl IntoIterator<Item = &'a Item>, categories: &[Category]) -> Self {
        let mut c = Counts {
            by_category: categories.iter().map(|cat| (cat.id.clone(), 0)).collect(),
            ..Default::default()
        };
        for it in items {
            if it.lane == Lane::Locked {
                continue;
            }
            c.all += 1;
            match it.lane {
                Lane::QuickSend => c.quick_send += 1,
                Lane::Clipboard => {
                    if !it.hidden_from_history {
                        c.clipboard += 1;
                    }
                }
                Lane::Locked => {}
            }
            if it.lane == Lane::Clipboard && it.favorite {
                c.favorites += 1;
            }
            for cat in it.all_categories() {
                *c.by_category.entry(cat).or_insert(0) += 1;
            }
        }
        c
    }

    pub fn lane(&self, lane: Lane) -> u32 {
        match lane {
            Lane::QuickSend => self.quick_send,
            Lane::Clipboard => self.clipboard,
            Lane::Locked => 0,
        }
    }

    pub fn category(&self, id: &CategoryId) -> u32 {
        self.by_category.get(id).copied().unwrap_or(0)
    }
}

/// Change notifications delivered to every [`ItemStore::subscribe`] receiver.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ShelfEvent {
    Added(ItemId),
    Removed(ItemId),
    Changed(ItemId),
    /// Badge counts or the category list changed.
    CountsChanged,
    /// The device list changed (emitted by the `ShelfApi` implementation, not the store).
    DevicesChanged,
}

/// Persistent item index the shelf UI reads. Implemented by the SQLite store (WP-F) and by
/// `fake::FakeStore`.
///
/// Contract notes for implementors:
/// - `list` returns newest first (`created_at` descending, then id descending).
/// - `insert` de-duplicates with [`crate::is_duplicate`]; on a duplicate it returns the existing
///   item unchanged and emits no event.
/// - `insert` / `set_category` with an unknown category fail with `ShelfError::CategoryNotFound`.
/// - Unknown item ids fail with `ShelfError::ItemNotFound`.
/// - `sweep` removes exactly [`crate::items_to_expire`] and returns how many it removed.
/// - Mutations emit `Added` / `Removed` / `Changed` for the item, plus `CountsChanged` when
///   counts or categories may have changed (`set_thumb` emits `Changed` only).
///   Receivers that were dropped are silently forgotten.
pub trait ItemStore: Send + Sync {
    fn list(&self, q: &Query, limit: usize, offset: usize) -> Vec<Item>;
    fn counts(&self) -> Counts;
    fn get(&self, id: &ItemId) -> Option<Item>;
    fn insert(&self, item: NewItem) -> Result<Item> {
        self.insert_with_status(item, false).map(|(item, _)| item)
    }

    /// Returns the stored row and whether it was newly inserted.
    /// File a Grain capture and return `None` for a recently seen dictation UUID.
    fn insert_for_capture(
        &self,
        item: NewItem,
        hidden_from_history: bool,
        _local_only: bool,
    ) -> Result<(Item, bool)> {
        let (mut item, inserted) = self.insert_with_status(item, true)?;
        if hidden_from_history && inserted {
            self.set_hidden_from_history(&item.id, true)?;
            item.hidden_from_history = true;
        }
        Ok((item, inserted))
    }

    fn insert_grain_dictation(&self, item: NewItem) -> Result<Option<Item>>;
    fn insert_with_status(&self, item: NewItem, refresh_history: bool) -> Result<(Item, bool)>;
    fn set_category(&self, id: &ItemId, c: Option<CategoryId>) -> Result<()>;
    /// Add `id` to `c` without removing it from any other categories.
    fn add_category(&self, id: &ItemId, c: &CategoryId) -> Result<()> {
        self.set_category(id, Some(c.clone()))
    }
    /// Remove `id` from `c`, keeping any other category memberships intact.
    fn remove_category(&self, id: &ItemId, _c: &CategoryId) -> Result<()> {
        self.set_category(id, None)
    }
    fn set_favorite(&self, id: &ItemId, fav: bool) -> Result<()>;
    /// Edit a text or link item's payload text and/or any item's custom title.
    ///
    /// - `text`: when `Some`, replaces the body of a text or link item (rejected for file/color
    ///   items, concealed secrets, or blank strings). Editing body text clears stored rich formats.
    /// - `custom_title`: `None` leaves the title unchanged; `Some(None)` clears it;
    ///   `Some(Some(t))` sets it (trimmed, blank clears it).
    /// Recomputes searchable text and bumps shared-category sync revisions. Emits `Changed`.
    fn update_item(
        &self,
        id: &ItemId,
        text: Option<String>,
        custom_title: Option<Option<String>>,
    ) -> Result<Item>;
    /// Update only an item's cached thumbnail path without touching any other fields.
    /// Fails with `ShelfError::ItemNotFound` if the item does not exist. Emits `Changed`.
    fn set_thumb(&self, id: &ItemId, thumb: Option<&Path>) -> Result<()>;
    /// Persist lazy-loaded rich formats (`html` and/or `rtf`) for an item and update its
    /// `has_rich` flag. Passing `(None, None)` clears stored rich formats.
    fn set_rich_formats(
        &self,
        _id: &ItemId,
        _html: Option<&[u8]>,
        _rtf: Option<&[u8]>,
    ) -> Result<()> {
        Ok(())
    }
    /// Lazily fetch rich formats (`html` and/or `rtf`) for a single item on copy/paste.
    fn get_rich_formats(&self, _id: &ItemId) -> Result<RichFormats> {
        Ok(RichFormats::default())
    }
    /// Report whether an item has stored `(html, rtf)` formats without reading blob payloads.
    fn rich_format_kinds(&self, id: &ItemId) -> (bool, bool) {
        self.get_rich_formats(id)
            .map(|r| (r.html.is_some(), r.rtf.is_some()))
            .unwrap_or((false, false))
    }
    /// Hide or restore a categorized item in "All" (History) without removing it from its category.
    fn set_hidden_from_history(&self, _id: &ItemId, _hidden: bool) -> Result<()> {
        Ok(())
    }
    /// Record that an item was recently copied/used from the shelf (for search ranking).
    fn touch_used(&self, _id: &ItemId, _now: u64) -> Result<()> {
        Ok(())
    }
    fn delete(&self, id: &ItemId) -> Result<()>;
    /// Categories sorted by `position`, then name.
    fn categories(&self) -> Vec<Category>;
    /// Insert or replace (by id) a category.
    fn upsert_category(&self, c: Category) -> Result<()>;
    /// Move a collection to the slot currently occupied by another collection.
    fn reorder_category(&self, id: &CategoryId, anchor: &CategoryId) -> Result<()>;
    fn sweep(&self, now: u64, policy: &RetentionPolicy) -> usize;
    fn subscribe(&self) -> Receiver<ShelfEvent>;

    /// Subscribe and wake the consumer after publishing events. The callback must be
    /// nonblocking and must not call back into the store.
    fn subscribe_with_wake(&self, wake: EventWake) -> Receiver<ShelfEvent>;

    /// Current typed storage health of this store.
    fn health(&self) -> StorageHealth {
        StorageHealth::ok()
    }

    /// Whether an item is in a locked collection, open or not.
    fn is_locked(&self, _id: &ItemId) -> bool {
        false
    }

    /// Give cached pages back (the shelf just hid). Reads repopulate them from the OS file cache.
    fn release_memory(&self) {}

    /// Decrypt and return the plaintext of a concealed secret on demand (never cached).
    /// Returns `Ok(None)` if the item does not exist or is not a concealed secret.
    fn unseal_secret(&self, _id: &ItemId) -> Result<Option<String>> {
        Err(crate::ShelfError::Unsupported("secret unsealing".into()))
    }

    /// Decrypt a concealed item's full sealed payload (text, rich formats, or protected-file
    /// details including the blob key). Never cached; zeroized on drop.
    fn unseal_protected(&self, _id: &ItemId) -> Result<Option<crate::ProtectedPayload>> {
        Err(crate::ShelfError::Unsupported("secret unsealing".into()))
    }

    /// Seal an existing plain item ("Protect"): its payload, rich formats and (for files) the
    /// file bytes are encrypted; every plaintext copy in the database, the search index and
    /// Slipstream's own storage is removed. Files outside app storage are never touched.
    fn protect_item(&self, _id: &ItemId) -> Result<Item> {
        Err(crate::ShelfError::Unsupported("protecting items".into()))
    }

    /// Reverse of [`Self::protect_item`] (also works on detected secrets). Callers authenticate.
    fn unprotect_item(&self, _id: &ItemId) -> Result<Item> {
        Err(crate::ShelfError::Unsupported("unprotecting items".into()))
    }

    /// Replace a concealed text-like item's value and re-seal it. Plaintext never reaches the
    /// database or the search index; stored rich formats are dropped (as for plain edits).
    fn update_secret_value(&self, _id: &ItemId, _value: String) -> Result<Item> {
        Err(crate::ShelfError::Unsupported("editing secrets".into()))
    }

    /// Decrypt a protected file into a fresh unique folder under `dst_dir` and return the path.
    /// The caller owns (and must delete) the plaintext copy.
    fn decrypt_protected_file(&self, _id: &ItemId, _dst_dir: &Path) -> Result<std::path::PathBuf> {
        Err(crate::ShelfError::Unsupported("protected files".into()))
    }

    /// Update only an item's `expires_at` timestamp (`None` = permanent / kept).
    fn set_expires_at(&self, _id: &ItemId, _expires_at: Option<u64>) -> Result<()> {
        Err(crate::ShelfError::Unsupported("updating expiry".into()))
    }

    /// Fallible reads so callers can distinguish storage failures from an empty shelf.
    fn try_list(&self, q: &Query, limit: usize, offset: usize) -> Result<Vec<Item>> {
        Ok(self.list(q, limit, offset))
    }

    fn try_counts(&self) -> Result<Counts> {
        Ok(self.counts())
    }

    fn try_get(&self, id: &ItemId) -> Result<Option<Item>> {
        Ok(self.get(id))
    }

    fn try_categories(&self) -> Result<Vec<Category>> {
        Ok(self.categories())
    }

    /// List items matching a combined tab + structured facets + search query.
    /// Falls back to typo-tolerant matching when exact free-text search yields 0 results,
    /// and ranks free-text search results by deterministic relevance + recency/usage.
    fn try_list_filtered(
        &self,
        filter: &crate::LibraryFilter,
        limit: usize,
        offset: usize,
    ) -> Result<Vec<Item>> {
        let all = self.try_list(&Query::All, usize::MAX, 0)?;
        let facet_matched: Vec<Item> = all
            .into_iter()
            .filter(|it| filter.matches_facets(it))
            .collect();
        let trimmed = filter.search.trim();
        if trimmed.is_empty() {
            return Ok(facet_matched.into_iter().skip(offset).take(limit).collect());
        }
        let mut items: Vec<Item> = facet_matched
            .iter()
            .filter(|it| search_matches(it, trimmed))
            .cloned()
            .collect();
        let exact = !items.is_empty();
        if items.is_empty() && crate::kind::parse_color_query(trimmed).is_none() {
            items = facet_matched
                .into_iter()
                .filter(|it| search_matches_fuzzy(it, trimmed))
                .collect();
        }
        let now = filter.effective_now();
        if let Some(cq) = crate::kind::parse_color_query(trimmed) {
            items.sort_by(|a, b| {
                let score = |it: &Item| match &it.payload {
                    Payload::Hex(hex) => {
                        crate::kind::color_search_rank(hex, cq, it.created_at, it.last_used_at, now)
                    }
                    _ => crate::kind::blend_color_rank(0.55, it.created_at, it.last_used_at, now),
                };
                score(b).total_cmp(&score(a))
            });
        } else {
            let terms = crate::search::parse_search_terms(trimmed);
            items.sort_by(|a, b| {
                let score = |it: &Item| {
                    let (file_name, url, primary) = match &it.payload {
                        Payload::File { name, .. } | Payload::PendingFile { name, .. } => {
                            (Some(name.as_str()), None, None)
                        }
                        Payload::Url(u) => (None, Some(u.as_str()), Some(u.as_str())),
                        Payload::Text(t) | Payload::Hex(t) => (None, None, Some(t.as_str())),
                    };
                    crate::search::text_search_rank(
                        trimmed,
                        &terms,
                        it.custom_title.as_deref(),
                        it.link_meta.as_ref().and_then(|m| m.title.as_deref()),
                        it.origin.app.as_ref().map(|app| app.name.as_str()),
                        file_name,
                        url,
                        primary,
                        exact,
                        it.created_at,
                        it.last_used_at,
                        now,
                    )
                };
                score(b).total_cmp(&score(a))
            });
        }
        Ok(items.into_iter().skip(offset).take(limit).collect())
    }

    /// Display rows for the shelf. Callers must read the full item before using its payload.
    fn try_list_cards(&self, filter: &crate::LibraryFilter) -> Result<Vec<Item>> {
        self.try_list_filtered(filter, usize::MAX, 0)
    }

    /// Paged display rows for the shelf plus total match count, optionally excluding a small set
    /// of soft-deleted IDs (waiting out the Undo window).
    fn try_list_cards_page(
        &self,
        filter: &crate::LibraryFilter,
        limit: usize,
        offset: usize,
        exclude_ids: &[ItemId],
    ) -> Result<crate::LibraryPage> {
        let mut items = self.try_list_cards(filter)?;
        if !exclude_ids.is_empty() {
            items.retain(|it| !exclude_ids.contains(&it.id));
        }
        let total = items.len();
        let page = items.into_iter().skip(offset).take(limit).collect();
        Ok(crate::LibraryPage { total, items: page })
    }

    /// Slice of display rows without running a separate `COUNT(*)` (for scrolling inside a known
    /// filter window).
    fn try_list_cards_window(
        &self,
        filter: &crate::LibraryFilter,
        limit: usize,
        offset: usize,
        exclude_ids: &[ItemId],
    ) -> Result<Vec<Item>> {
        self.try_list_cards_page(filter, limit, offset, exclude_ids)
            .map(|p| p.items)
    }

    /// Single display-projected row by ID (for incremental store updates).
    fn try_get_card(&self, id: &ItemId) -> Result<Option<Item>> {
        self.try_get(id)
    }

    /// IDs of items matching `filter` in display order (for Shift-range selection and cross-window
    /// multi-select ordering without materializing row payloads).
    fn try_list_card_ids(
        &self,
        filter: &crate::LibraryFilter,
        limit: usize,
        offset: usize,
        exclude_ids: &[ItemId],
    ) -> Result<Vec<ItemId>> {
        let mut items = self.try_list_cards(filter)?;
        if !exclude_ids.is_empty() {
            items.retain(|it| !exclude_ids.contains(&it.id));
        }
        Ok(items
            .into_iter()
            .skip(offset)
            .take(limit)
            .map(|it| it.id)
            .collect())
    }

    /// 0-based position of `id` within `filter` (excluding `exclude_ids`), if present.
    fn try_card_index(
        &self,
        filter: &crate::LibraryFilter,
        id: &ItemId,
        exclude_ids: &[ItemId],
    ) -> Result<Option<usize>> {
        let ids = self.try_list_card_ids(filter, usize::MAX, 0, exclude_ids)?;
        Ok(ids.iter().position(|candidate| candidate == id))
    }

    /// Which [`crate::TypeFilter`] kinds have at least one item in `tab`, in canonical order
    /// ([`crate::TypeFilter::ALL`]).
    fn try_present_types(&self, tab: &crate::LibraryTab) -> Result<Vec<crate::TypeFilter>> {
        let q = match tab {
            crate::LibraryTab::History => Query::Lane(Lane::Clipboard),
            crate::LibraryTab::QuickSend => Query::Lane(Lane::QuickSend),
            crate::LibraryTab::Favorites => Query::Favorites,
            crate::LibraryTab::All => Query::All,
            crate::LibraryTab::Category(c) => Query::Category(c.clone()),
        };
        let items = self.try_list(&q, usize::MAX, 0)?;
        Ok(crate::TypeFilter::ALL
            .into_iter()
            .filter(|tf| items.iter().any(|it| tf.matches(it)))
            .collect())
    }

    /// Context-aware facet values (types, apps, domains, devices, dates) present in items
    /// matching `filter` (ignoring free-text `filter.search`). Used to power progressive
    /// narrowing suggestions without dead ends.
    fn try_search_facets(&self, filter: &crate::LibraryFilter) -> Result<crate::SearchFacets> {
        let all = self.try_list(&Query::All, usize::MAX, 0)?;
        let now = filter.effective_now();
        let matched = all.iter().filter(|it| filter.matches_facets(it));
        Ok(crate::SearchFacets::compute(matched, now))
    }
}

/// Return collection IDs in their new order. Only stored category IDs can be moved.
#[cfg(any(test, feature = "fake", feature = "sqlite"))]
pub(crate) fn move_category(
    mut ids: Vec<CategoryId>,
    id: &CategoryId,
    anchor: &CategoryId,
) -> Result<Vec<CategoryId>> {
    let find = |id: &CategoryId| {
        ids.iter()
            .position(|candidate| candidate == id)
            .ok_or_else(|| crate::ShelfError::CategoryNotFound(id.0.clone()))
    };
    let from = find(id)?;
    let to = find(anchor)?;
    let moved = ids.remove(from);
    ids.insert(to, moved);
    Ok(ids)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{LinkMeta, NewItem, Origin, SourceApp};

    fn item(id: &str, lane: Lane, text: &str) -> Item {
        Item::from_new(
            ItemId(id.into()),
            NewItem::from_text(lane, text, Origin::pc(None), 1),
        )
    }

    #[test]
    fn counts_compute() {
        let cats = vec![
            Category {
                id: "p".into(),
                name: "Prompts".into(),
                position: 0,
                color: None,
            },
            Category {
                id: "e".into(),
                name: "Empty".into(),
                position: 1,
                color: None,
            },
        ];
        let mut a = item("a", Lane::Clipboard, "a");
        a.favorite = true;
        let mut b = item("b", Lane::Clipboard, "b");
        b.category = Some("p".into());
        let mut c = item("c", Lane::QuickSend, "c");
        c.category = Some("p".into());
        c.favorite = true;
        let d = item("d", Lane::QuickSend, "d");
        let counts = Counts::compute([&a, &b, &c, &d], &cats);
        assert_eq!(counts.all, 4);
        assert_eq!(counts.lane(Lane::Clipboard), 2);
        assert_eq!(counts.lane(Lane::QuickSend), 2);
        assert_eq!(counts.favorites, 1);
        assert_eq!(counts.category(&"p".into()), 2);
        assert_eq!(counts.category(&"e".into()), 0);
        assert!(counts.by_category.contains_key(&CategoryId("e".into())));
        assert_eq!(Counts::compute([], &[]), Counts::default());
    }

    #[test]
    fn query_matches() {
        let mut it = item("a", Lane::Clipboard, "Hello World");
        it.origin.app = Some(SourceApp {
            name: "Notepad".into(),
            key: None,
            icon_png: None,
        });
        assert!(Query::All.matches(&it));
        assert!(Query::Lane(Lane::Clipboard).matches(&it));
        assert!(!Query::Lane(Lane::QuickSend).matches(&it));
        assert!(!Query::Favorites.matches(&it));
        assert!(Query::Search("world".into()).matches(&it));
        assert!(Query::Search("  NOTEPAD ".into()).matches(&it));
        assert!(Query::Search("".into()).matches(&it));
        assert!(!Query::Search("xyz".into()).matches(&it));
        let mut link = item("l", Lane::QuickSend, "https://rust-lang.org");
        link.link_meta = Some(LinkMeta {
            title: Some("Rust Programming Language".into()),
            ..Default::default()
        });
        assert!(Query::Search("programming".into()).matches(&link));
        assert!(Query::Search("rust-lang".into()).matches(&link));
    }
}
