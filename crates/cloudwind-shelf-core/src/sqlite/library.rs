//! Library queries (WP-D1): combined tab + type + search paging.
//! Kept apart from the core store so other work on `mod.rs` does not collide with it.

use std::{collections::HashMap, sync::Arc};

use super::from_db;

use rusqlite::{
    params, params_from_iter,
    types::{Value, ValueRef},
    OptionalExtension,
};

use super::{
    bad_column, collect_decoded, decode_item, fts_phrase, row_to_item, DbResult, SqliteStore,
    CARD_COLS, COLS, FTS_MIN_CHARS, ORDER_FAVORITES, ORDER_NEWEST,
};

fn tab_order_sql(tab: &LibraryTab) -> &'static str {
    match tab {
        LibraryTab::Category(_) => {
            "ORDER BY (SELECT ic.added_at FROM item_categories ic WHERE ic.item_id = items.id AND ic.category_id = ?1) DESC, created_at DESC, COALESCE(refreshed_order, seq) DESC"
        }
        LibraryTab::Favorites => ORDER_FAVORITES,
        _ => ORDER_NEWEST,
    }
}
use crate::{
    error::Result,
    library::{looks_like_code, LibraryFilter, LibraryPage, LibraryTab, TypeFilter},
    model::{ItemId, Payload},
};

pub(super) fn payload_is_code(payload: &Payload) -> bool {
    matches!(payload, Payload::Text(text) if looks_like_code(text))
}

impl SqliteStore {
    /// Classify old rows on demand in short transactions. New writes carry the flag.
    fn backfill_code(&self) -> Result<()> {
        // Fast path: check the partial index `items_code_pending` before opening any write tx.
        {
            let conn = self.lock();
            let has_pending: bool = conn
                .query_row(
                    "SELECT 1 FROM items WHERE is_code IS NULL AND ptype = 'text' AND secret_concealed = 0 LIMIT 1",
                    [],
                    |_| Ok(true),
                )
                .map_or_else(
                    |e| match e {
                        rusqlite::Error::QueryReturnedNoRows => Ok(false),
                        other => Err(other),
                    },
                    Ok,
                )
                .db()?;
            if !has_pending {
                return Ok(());
            }
        }
        loop {
            let mut conn = self.lock();
            let tx = conn.transaction().db()?;
            let pending = {
                let mut stmt = tx
                    .prepare(
                        "SELECT seq, text FROM items WHERE is_code IS NULL AND ptype = 'text' AND secret_concealed = 0
                     ORDER BY seq LIMIT 32",
                    )
                    .db()?;
                let rows = stmt
                    .query_map([], |row| {
                        let text = row.get_ref(1)?.as_str()?;
                        Ok((row.get::<_, i64>(0)?, looks_like_code(text)))
                    })
                    .db()?;
                rows.collect::<rusqlite::Result<Vec<_>>>().db()?
            };
            if pending.is_empty() {
                return Ok(());
            }
            {
                let mut stmt = tx
                    .prepare("UPDATE items SET is_code = ?1 WHERE seq = ?2")
                    .db()?;
                for (seq, is_code) in pending {
                    stmt.execute(params![is_code, seq]).db()?;
                }
            }
            tx.commit().db()?;
        }
    }

    fn build_tab_clause(tab: &LibraryTab, clauses: &mut Vec<String>, args: &mut Vec<Value>) {
        match tab {
            LibraryTab::History => clauses.push("lane = 'clipboard' AND hidden_from_history = 0".into()),
            LibraryTab::QuickSend => clauses.push("lane = 'quick_send'".into()),
            LibraryTab::Favorites => clauses.push("favorite = 1 AND lane = 'clipboard'".into()),
            LibraryTab::All => {}
            LibraryTab::Category(c) => {
                args.push(Value::Text(c.0.clone()));
                clauses.push(format!(
                    "EXISTS (SELECT 1 FROM item_categories ic WHERE ic.item_id = items.id AND ic.category_id = ?{})",
                    args.len()
                ));
            }
        }
    }

    fn build_filter_sql(&self, filter: &LibraryFilter) -> Result<(String, Vec<Value>)> {
        self.build_filter_sql_excluding(filter, &[])
    }

    fn build_filter_sql_excluding(
        &self,
        filter: &LibraryFilter,
        exclude_ids: &[ItemId],
    ) -> Result<(String, Vec<Value>)> {
        let mut clauses: Vec<String> = Vec::new();
        let mut args: Vec<Value> = Vec::new();
        Self::build_tab_clause(&filter.tab, &mut clauses, &mut args);
        if let Some(kind) = filter.kind {
            let mut marks = Vec::new();
            for k in kind.kinds() {
                args.push(Value::Text(k.as_str().to_owned()));
                marks.push(format!("?{}", args.len()));
            }
            clauses.push(format!("kind IN ({})", marks.join(",")));
        }
        if filter.kind == Some(TypeFilter::Code) {
            self.observe(self.backfill_code(), true)?;
            clauses.push("is_code = 1".into());
        }
        let needle = filter.search.trim().to_lowercase();
        if needle.is_empty() && self.hide_grain_in(&filter.tab) {
            clauses.push("grain_dictation_id IS NULL".into());
        }
        if !needle.is_empty() {
            if self.fts && needle.chars().count() >= FTS_MIN_CHARS {
                args.push(Value::Text(fts_phrase(&needle)));
                clauses.push(format!(
                    "seq IN (SELECT rowid FROM items_fts WHERE items_fts MATCH ?{})",
                    args.len()
                ));
            } else {
                args.push(Value::Text(needle));
                clauses.push(format!("instr(search_body, ?{}) > 0", args.len()));
            }
        }
        if !exclude_ids.is_empty() {
            let mut marks = Vec::with_capacity(exclude_ids.len());
            for id in exclude_ids {
                args.push(Value::Text(id.0.clone()));
                marks.push(format!("?{}", args.len()));
            }
            clauses.push(format!("id NOT IN ({})", marks.join(",")));
        }
        let filter_sql = if clauses.is_empty() {
            String::new()
        } else {
            format!("WHERE {}", clauses.join(" AND "))
        };
        Ok((filter_sql, args))
    }

    /// Which [`TypeFilter`] kinds have at least one item in `tab`, in [`TypeFilter::ALL`] order.
    /// Runs a single `SELECT kind, COALESCE(MAX(is_code), 0) ... GROUP BY kind` query.
    pub fn present_types(&self, tab: &LibraryTab) -> Result<Vec<TypeFilter>> {
        self.observe(self.backfill_code(), true)?;
        let mut clauses: Vec<String> = Vec::new();
        let mut args: Vec<Value> = Vec::new();
        Self::build_tab_clause(tab, &mut clauses, &mut args);
        if self.hide_grain_in(tab) {
            clauses.push("grain_dictation_id IS NULL".into());
        }
        let where_sql = if clauses.is_empty() {
            String::new()
        } else {
            format!("WHERE {}", clauses.join(" AND "))
        };
        let res = (|| -> Result<Vec<TypeFilter>> {
            let conn = self.lock();
            let sql = format!(
                "SELECT kind, COALESCE(MAX(is_code), 0) FROM items {where_sql} GROUP BY kind"
            );
            let mut st = conn.prepare(&sql).db()?;
            let rows = st
                .query_map(params_from_iter(args.iter()), |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
                })
                .db()?;
            let (mut text, mut link, mut image, mut video, mut file, mut color, mut code) =
                (false, false, false, false, false, false, false);
            for row in rows {
                let (kind, has_code) = row.db()?;
                match kind.as_str() {
                    "text" => {
                        text = true;
                        if has_code != 0 {
                            code = true;
                        }
                    }
                    "link" => link = true,
                    "image" => image = true,
                    "video" => video = true,
                    "file" => file = true,
                    "color" => color = true,
                    _ => {}
                }
            }
            let mut out = Vec::with_capacity(7);
            for (present, tf) in [
                (text, TypeFilter::Text),
                (link, TypeFilter::Link),
                (image, TypeFilter::Image),
                (video, TypeFilter::Video),
                (file, TypeFilter::File),
                (color, TypeFilter::Color),
                (code, TypeFilter::Code),
            ] {
                if present {
                    out.push(tf);
                }
            }
            Ok(out)
        })();
        self.observe(res, false)
    }

    /// Return `(seq, id)` pairs matching `filter_sql`/`args`, ranked by perceptual colour
    /// confidence + last-used recency + last-added recency for `color_query`.
    /// Only reads the `text` column for `ptype = 'hex'` rows (never loads large text blobs)
    /// and parses hex strings zero-copy directly from SQLite's row buffer.
    fn ranked_color_rows(
        conn: &rusqlite::Connection,
        filter_sql: &str,
        args: &[Value],
        color_query: crate::kind::ColorQuery,
    ) -> Result<Vec<(i64, ItemId)>> {
        let mut stmt = conn
            .prepare_cached(&format!(
                "SELECT seq, id, CASE WHEN ptype = 'hex' THEN text ELSE NULL END, created_at, last_used_at
                 FROM items {filter_sql} {ORDER_NEWEST}"
            ))
            .db()?;
        let now = crate::now_secs();
        let mut scored: Vec<(i64, ItemId, f32)> = Vec::new();
        let mut rows = stmt.query(params_from_iter(args.iter())).db()?;
        while let Some(row) = rows.next().db()? {
            let seq: i64 = row.get(0).db()?;
            let id = ItemId(row.get::<_, String>(1).db()?);
            let created_at = from_db(row.get::<_, i64>(3).db()?);
            let last_used_at = row.get::<_, Option<i64>>(4).db()?.map(from_db);
            let score = match row.get_ref(2).db()?.as_str_or_null().ok().flatten() {
                Some(hex) => crate::kind::color_search_rank(hex, color_query, created_at, last_used_at, now),
                None => crate::kind::blend_color_rank(0.55, created_at, last_used_at, now),
            };
            scored.push((seq, id, score));
        }
        // Stable sort preserves ORDER_NEWEST tie-breaking when scores are equal.
        scored.sort_by(|a, b| b.2.total_cmp(&a.2));
        Ok(scored.into_iter().map(|(seq, id, _)| (seq, id)).collect())
    }

    /// Newest-first items matching `filter` without running a separate `COUNT(*)` query.
    pub fn library_items(
        &self,
        filter: &LibraryFilter,
        limit: usize,
        offset: usize,
    ) -> Result<Vec<crate::Item>> {
        let (filter_sql, mut args) = self.build_filter_sql(filter)?;
        let color_query = crate::kind::parse_color_query(&filter.search);
        let res = (|| -> Result<Vec<crate::Item>> {
            let conn = self.lock();
            if let Some(cq) = color_query {
                let ranked = Self::ranked_color_rows(&conn, &filter_sql, &args, cq)?;
                let end = offset.saturating_add(limit).min(ranked.len());
                if offset >= end {
                    return Ok(Vec::new());
                }
                let mut stmt = conn
                    .prepare_cached(&format!("SELECT {COLS} FROM items WHERE seq = ?1"))
                    .db()?;
                let mut out = Vec::with_capacity(end - offset);
                for (seq, _) in &ranked[offset..end] {
                    if let Some(item) = stmt.query_row([*seq], row_to_item).optional().db()? {
                        out.push(item);
                    }
                }
                return Ok(out);
            }
            let n = args.len();
            args.push(Value::Integer(i64::try_from(limit).unwrap_or(i64::MAX)));
            args.push(Value::Integer(i64::try_from(offset).unwrap_or(i64::MAX)));
            let order = tab_order_sql(&filter.tab);
            let sql = format!(
                "SELECT {COLS} FROM items {filter_sql} {order} LIMIT ?{} OFFSET ?{}",
                n + 1,
                n + 2
            );
            let mut st = conn.prepare(&sql).db()?;
            let rows = st
                .query_map(params_from_iter(args.iter()), row_to_item)
                .db()?;
            collect_decoded(rows).db()
        })();
        self.observe(res, false)
    }

    fn decode_card_row(
        row: &rusqlite::Row<'_>,
        read_icon: &mut rusqlite::Statement<'_>,
        icons: &mut HashMap<i64, Option<Arc<[u8]>>>,
    ) -> rusqlite::Result<crate::Item> {
        let text = match row.get_ref(4)? {
            ValueRef::Blob(bytes) => {
                // The byte cap can cut the final UTF-8 character.
                let text = match std::str::from_utf8(bytes) {
                    Ok(text) => text,
                    Err(err) if err.error_len().is_none() => {
                        std::str::from_utf8(&bytes[..err.valid_up_to()])
                            .map_err(|_| bad_column(4, "text"))?
                    }
                    Err(_) => return Err(bad_column(4, "text")),
                };
                Some(text.to_owned())
            }
            _ => row.get(4)?,
        };
        decode_item(row, 0, text, || {
            let Some(id) = row.get::<_, Option<i64>>(12)? else {
                return Ok(None);
            };
            if let Some(icon) = icons.get(&id) {
                return Ok(icon.clone());
            }
            let icon = read_icon
                .query_row([id], |r| r.get::<_, Vec<u8>>(0))
                .optional()?
                .map(Arc::from);
            icons.insert(id, icon.clone());
            Ok(icon)
        })
    }

    /// The shelf's card model carries a text prefix and one encoded allocation per icon ID.
    pub(super) fn library_cards(&self, filter: &LibraryFilter) -> Result<Vec<crate::Item>> {
        let (filter_sql, args) = self.build_filter_sql(filter)?;
        let res = (|| -> Result<_> {
            let conn = self.lock();
            let mut stmt = conn
                .prepare(&format!(
                    "SELECT {CARD_COLS} FROM items {filter_sql} {ORDER_NEWEST}"
                ))
                .db()?;
            let mut read_icon = conn
                .prepare("SELECT png FROM source_icons WHERE id = ?1")
                .db()?;
            let mut icons = HashMap::<i64, Option<Arc<[u8]>>>::new();
            let rows = stmt
                .query_map(params_from_iter(args.iter()), |row| {
                    Self::decode_card_row(row, &mut read_icon, &mut icons)
                })
                .db()?;
            collect_decoded(rows).db()
        })();
        self.observe(res, false)
    }

    /// Fast covering-index path for 1-2 char substring searches in History or Quick Send.
    /// Evaluates `substr(CAST(search_body AS BLOB), 1, 128)` and `length(CAST(search_body AS BLOB))` straight from
    /// `items_search_prefix`, only touching the `items` table (and its overflow pages) when a row
    /// is longer than 128 bytes and did not already match in its prefix.
    fn short_lane_search_seqs(
        &self,
        conn: &rusqlite::Connection,
        filter: &LibraryFilter,
        needle: &str,
        limit: usize,
        offset: usize,
        need_total: bool,
    ) -> Result<Option<(usize, Vec<i64>)>> {
        let lane = match filter.tab {
            LibraryTab::History => "clipboard",
            LibraryTab::QuickSend => "quick_send",
            _ => return Ok(None),
        };
        let mut clauses: Vec<String> = vec!["lane = ?1".into()];
        if filter.tab == LibraryTab::History {
            clauses.push("hidden_from_history = 0".into());
        }
        let mut args: Vec<Value> = vec![Value::Text(lane.into()), Value::Text(needle.to_owned())];
        if let Some(kind) = filter.kind {
            let mut marks = Vec::new();
            for k in kind.kinds() {
                args.push(Value::Text(k.as_str().to_owned()));
                marks.push(format!("?{}", args.len()));
            }
            clauses.push(format!("kind IN ({})", marks.join(",")));
        }
        if filter.kind == Some(TypeFilter::Code) {
            clauses.push("is_code = 1".into());
        }
        let sql = format!(
            "SELECT seq,
                    CASE
                        WHEN instr(substr(CAST(search_body AS BLOB), 1, 128), CAST(?2 AS BLOB)) > 0 THEN 1
                        WHEN length(CAST(search_body AS BLOB)) <= 128 THEN 0
                        ELSE -1
                    END
             FROM items
             WHERE {}
             {ORDER_NEWEST}",
            clauses.join(" AND ")
        );
        let mut scan = conn.prepare_cached(&sql).db()?;
        let mut fallback = conn
            .prepare_cached("SELECT 1 FROM items WHERE seq = ?1 AND instr(search_body, ?2) > 0")
            .db()?;
        let mut rows = scan.query(params_from_iter(args.iter())).db()?;
        let mut total = 0usize;
        let end = offset.saturating_add(limit);
        let mut page_seqs = Vec::with_capacity(limit.min(64));
        while let Some(row) = rows.next().db()? {
            let verdict: i64 = row.get(1).db()?;
            let matched = match verdict {
                1 => true,
                0 => false,
                _ => {
                    let seq: i64 = row.get(0).db()?;
                    fallback
                        .query_row(params![seq, needle], |_| Ok(true))
                        .optional()
                        .db()?
                        .unwrap_or(false)
                }
            };
            if matched {
                if total >= offset && total < end {
                    page_seqs.push(row.get::<_, i64>(0).db()?);
                }
                total += 1;
                if !need_total && total >= end {
                    break;
                }
            }
        }
        Ok(Some((total, page_seqs)))
    }

    fn fetch_cards_by_seqs(
        conn: &rusqlite::Connection,
        seqs: &[i64],
    ) -> Result<Vec<crate::Item>> {
        if seqs.is_empty() {
            return Ok(Vec::new());
        }
        let mut by_seq = conn
            .prepare_cached(&format!("SELECT {CARD_COLS} FROM items WHERE seq = ?1"))
            .db()?;
        let mut read_icon = conn
            .prepare_cached("SELECT png FROM source_icons WHERE id = ?1")
            .db()?;
        let mut icons = HashMap::<i64, Option<Arc<[u8]>>>::new();
        let mut items = Vec::with_capacity(seqs.len());
        for &seq in seqs {
            if let Some(item) = by_seq
                .query_row([seq], |row| {
                    Self::decode_card_row(row, &mut read_icon, &mut icons)
                })
                .optional()
                .db()?
            {
                items.push(item);
            }
        }
        Ok(items)
    }

    /// Paged card-projected rows plus total match count.
    pub(super) fn library_cards_page(
        &self,
        filter: &LibraryFilter,
        limit: usize,
        offset: usize,
        exclude_ids: &[ItemId],
    ) -> Result<LibraryPage> {
        let needle = filter.search.trim().to_lowercase();
        let is_search = !needle.is_empty();
        let use_short_prefix = is_search
            && exclude_ids.is_empty()
            && !(self.fts && needle.chars().count() >= FTS_MIN_CHARS)
            && matches!(filter.tab, LibraryTab::History | LibraryTab::QuickSend);
        let res = (|| -> Result<LibraryPage> {
            if use_short_prefix {
                if filter.kind == Some(TypeFilter::Code) {
                    self.observe(self.backfill_code(), true)?;
                }
                let conn = self.lock();
                if let Some((total, page_seqs)) =
                    self.short_lane_search_seqs(&conn, filter, &needle, limit, offset, true)?
                {
                    let items = Self::fetch_cards_by_seqs(&conn, &page_seqs)?;
                    return Ok(LibraryPage { total, items });
                }
            }

            let (filter_sql, mut args) = self.build_filter_sql_excluding(filter, exclude_ids)?;
            let conn = self.lock();
            if let Some(cq) = crate::kind::parse_color_query(&needle) {
                let ranked = Self::ranked_color_rows(&conn, &filter_sql, &args, cq)?;
                let total = ranked.len();
                let end = offset.saturating_add(limit).min(total);
                let page_seqs: Vec<i64> = if offset < end {
                    ranked[offset..end].iter().map(|(seq, _)| *seq).collect()
                } else {
                    Vec::new()
                };
                let items = Self::fetch_cards_by_seqs(&conn, &page_seqs)?;
                return Ok(LibraryPage { total, items });
            }
            if is_search {
                // Single pass over search matches (avoids running FTS5 / instr() twice for
                // COUNT(*) + SELECT). Collects only the `limit` rowids inside [offset..offset+limit].
                let mut seq_stmt = conn
                    .prepare_cached(&format!(
                        "SELECT seq FROM items {filter_sql} {ORDER_NEWEST}"
                    ))
                    .db()?;
                let mut rows = seq_stmt.query(params_from_iter(args.iter())).db()?;
                let mut total = 0usize;
                let end = offset.saturating_add(limit);
                let mut page_seqs = Vec::with_capacity(limit.min(64));
                while let Some(row) = rows.next().db()? {
                    if total >= offset && total < end {
                        page_seqs.push(row.get::<_, i64>(0).db()?);
                    }
                    total += 1;
                }
                drop(rows);
                drop(seq_stmt);
                let items = Self::fetch_cards_by_seqs(&conn, &page_seqs)?;
                return Ok(LibraryPage { total, items });
            }

            let total: i64 = conn
                .prepare_cached(&format!("SELECT COUNT(*) FROM items {filter_sql}"))
                .db()?
                .query_row(params_from_iter(args.iter()), |r| r.get(0))
                .db()?;
            let total = total.max(0) as usize;
            if total == 0 || limit == 0 || offset >= total {
                return Ok(LibraryPage {
                    total,
                    items: Vec::new(),
                });
            }
            let n = args.len();
            args.push(Value::Integer(i64::try_from(limit).unwrap_or(i64::MAX)));
            args.push(Value::Integer(i64::try_from(offset).unwrap_or(i64::MAX)));
            let order = tab_order_sql(&filter.tab);
            let mut stmt = conn
                .prepare_cached(&format!(
                    "SELECT {CARD_COLS} FROM items {filter_sql} {order} LIMIT ?{} OFFSET ?{}",
                    n + 1,
                    n + 2
                ))
                .db()?;
            let mut read_icon = conn
                .prepare_cached("SELECT png FROM source_icons WHERE id = ?1")
                .db()?;
            let mut icons = HashMap::<i64, Option<Arc<[u8]>>>::new();
            let rows = stmt
                .query_map(params_from_iter(args.iter()), |row| {
                    Self::decode_card_row(row, &mut read_icon, &mut icons)
                })
                .db()?;
            let items = collect_decoded(rows).db()?;
            Ok(LibraryPage { total, items })
        })();
        self.observe(res, false)
    }

    /// Window slice of card-projected rows without a separate `COUNT(*)` query.
    pub(super) fn library_cards_window(
        &self,
        filter: &LibraryFilter,
        limit: usize,
        offset: usize,
        exclude_ids: &[ItemId],
    ) -> Result<Vec<crate::Item>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let needle = filter.search.trim().to_lowercase();
        let use_short_prefix = !needle.is_empty()
            && exclude_ids.is_empty()
            && !(self.fts && needle.chars().count() >= FTS_MIN_CHARS)
            && matches!(filter.tab, LibraryTab::History | LibraryTab::QuickSend);
        let res = (|| -> Result<Vec<crate::Item>> {
            if use_short_prefix {
                if filter.kind == Some(TypeFilter::Code) {
                    self.observe(self.backfill_code(), true)?;
                }
                let conn = self.lock();
                if let Some((_, page_seqs)) =
                    self.short_lane_search_seqs(&conn, filter, &needle, limit, offset, false)?
                {
                    return Self::fetch_cards_by_seqs(&conn, &page_seqs);
                }
            }
            let (filter_sql, mut args) = self.build_filter_sql_excluding(filter, exclude_ids)?;
            let conn = self.lock();
            if let Some(cq) = crate::kind::parse_color_query(&needle) {
                let ranked = Self::ranked_color_rows(&conn, &filter_sql, &args, cq)?;
                let end = offset.saturating_add(limit).min(ranked.len());
                let page_seqs: Vec<i64> = if offset < end {
                    ranked[offset..end].iter().map(|(seq, _)| *seq).collect()
                } else {
                    Vec::new()
                };
                return Self::fetch_cards_by_seqs(&conn, &page_seqs);
            }
            let n = args.len();
            args.push(Value::Integer(i64::try_from(limit).unwrap_or(i64::MAX)));
            args.push(Value::Integer(i64::try_from(offset).unwrap_or(i64::MAX)));
            let order = tab_order_sql(&filter.tab);
            let mut stmt = conn
                .prepare_cached(&format!(
                    "SELECT {CARD_COLS} FROM items {filter_sql} {order} LIMIT ?{} OFFSET ?{}",
                    n + 1,
                    n + 2
                ))
                .db()?;
            let mut read_icon = conn
                .prepare_cached("SELECT png FROM source_icons WHERE id = ?1")
                .db()?;
            let mut icons = HashMap::<i64, Option<Arc<[u8]>>>::new();
            let rows = stmt
                .query_map(params_from_iter(args.iter()), |row| {
                    Self::decode_card_row(row, &mut read_icon, &mut icons)
                })
                .db()?;
            collect_decoded(rows).db()
        })();
        self.observe(res, false)
    }

    /// Single card-projected row by ID.
    pub(super) fn get_card(&self, id: &ItemId) -> Result<Option<crate::Item>> {
        let res = (|| -> Result<Option<crate::Item>> {
            let conn = self.lock();
            let mut stmt = conn
                .prepare_cached(&format!("SELECT {CARD_COLS} FROM items WHERE id = ?1"))
                .db()?;
            let mut read_icon = conn
                .prepare_cached("SELECT png FROM source_icons WHERE id = ?1")
                .db()?;
            let mut icons = HashMap::<i64, Option<Arc<[u8]>>>::new();
            stmt.query_row([&id.0], |row| {
                Self::decode_card_row(row, &mut read_icon, &mut icons)
            })
            .optional()
            .db()
        })();
        self.observe(res, false)
    }

    /// IDs of items matching `filter` in display order (no payload projection).
    pub(super) fn library_card_ids(
        &self,
        filter: &LibraryFilter,
        limit: usize,
        offset: usize,
        exclude_ids: &[ItemId],
    ) -> Result<Vec<ItemId>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let (filter_sql, mut args) = self.build_filter_sql_excluding(filter, exclude_ids)?;
        let color_query = crate::kind::parse_color_query(&filter.search);
        let res = (|| -> Result<Vec<ItemId>> {
            let conn = self.lock();
            if let Some(cq) = color_query {
                let ranked = Self::ranked_color_rows(&conn, &filter_sql, &args, cq)?;
                let end = offset.saturating_add(limit).min(ranked.len());
                return Ok(if offset < end {
                    ranked[offset..end].iter().map(|(_, id)| id.clone()).collect()
                } else {
                    Vec::new()
                });
            }
            let n = args.len();
            args.push(Value::Integer(i64::try_from(limit).unwrap_or(i64::MAX)));
            args.push(Value::Integer(i64::try_from(offset).unwrap_or(i64::MAX)));
            let mut stmt = conn
                .prepare(&format!(
                    "SELECT id FROM items {filter_sql} {ORDER_NEWEST} LIMIT ?{} OFFSET ?{}",
                    n + 1,
                    n + 2
                ))
                .db()?;
            let rows = stmt
                .query_map(params_from_iter(args.iter()), |r| {
                    Ok(ItemId(r.get::<_, String>(0)?))
                })
                .db()?;
            rows.collect::<rusqlite::Result<Vec<_>>>().db()
        })();
        self.observe(res, false)
    }

    /// 0-based display position of `id` in `filter` (excluding `exclude_ids`).
    pub(super) fn card_index(
        &self,
        filter: &LibraryFilter,
        id: &ItemId,
        exclude_ids: &[ItemId],
    ) -> Result<Option<usize>> {
        let (filter_sql, mut args) = self.build_filter_sql_excluding(filter, exclude_ids)?;
        let color_query = crate::kind::parse_color_query(&filter.search);
        let res = (|| -> Result<Option<usize>> {
            let conn = self.lock();
            if let Some(cq) = color_query {
                let ranked = Self::ranked_color_rows(&conn, &filter_sql, &args, cq)?;
                return Ok(ranked.iter().position(|(_, row_id)| row_id == id));
            }
            let joiner = if filter_sql.is_empty() { "WHERE" } else { "AND" };
            let mut probe_args = args.clone();
            probe_args.push(Value::Text(id.0.clone()));
            let key: Option<(i64, i64)> = conn
                .query_row(
                    &format!(
                        "SELECT created_at, COALESCE(refreshed_order, seq)
                         FROM items {filter_sql} {joiner} id = ?{}",
                        probe_args.len()
                    ),
                    params_from_iter(probe_args.iter()),
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()
                .db()?;
            let Some((created_at, order_val)) = key else {
                return Ok(None);
            };
            let n = args.len();
            args.push(Value::Integer(created_at));
            args.push(Value::Integer(order_val));
            let before: i64 = conn
                .query_row(
                    &format!(
                        "SELECT COUNT(*) FROM items {filter_sql} {joiner}
                         (created_at > ?{} OR (created_at = ?{} AND COALESCE(refreshed_order, seq) > ?{}))",
                        n + 1,
                        n + 1,
                        n + 2
                    ),
                    params_from_iter(args.iter()),
                    |r| r.get(0),
                )
                .db()?;
            Ok(Some(before.max(0) as usize))
        })();
        self.observe(res, false)
    }

    /// Newest-first page of items matching `filter`, plus the total number of matches.
    pub fn library_page(&self, filter: &LibraryFilter, limit: usize, offset: usize) -> Result<LibraryPage> {
        let (filter_sql, mut args) = self.build_filter_sql(filter)?;
        let res = (|| -> Result<LibraryPage> {
            let conn = self.lock();

            let total: i64 = conn
                .query_row(
                    &format!("SELECT COUNT(*) FROM items {filter_sql}"),
                    params_from_iter(args.iter()),
                    |r| r.get(0),
                )
                .db()?;
            let n = args.len();
            args.push(Value::Integer(i64::try_from(limit).unwrap_or(i64::MAX)));
            args.push(Value::Integer(i64::try_from(offset).unwrap_or(i64::MAX)));
            let order = tab_order_sql(&filter.tab);
            let sql = format!(
                "SELECT {COLS} FROM items {filter_sql} {order} LIMIT ?{} OFFSET ?{}",
                n + 1,
                n + 2
            );
            let mut st = conn.prepare(&sql).db()?;
            let rows = st
                .query_map(params_from_iter(args.iter()), row_to_item)
                .db()?;
            let items = collect_decoded(rows).db()?;
            Ok(LibraryPage {
                total: total.max(0) as usize,
                items,
            })
        })();
        self.observe(res, false)
    }
}

#[cfg(test)]
mod tests {
    use crate::{
        library::{LibraryFilter, LibraryTab, TypeFilter},
        model::{Category, Lane, NewItem, Origin},
        sqlite::SqliteStore,
        store::ItemStore,
    };

    #[test]
    fn short_prefix_search_matches_full_body_and_boundary_exact() {
        let dir = tempfile::tempdir().unwrap();
        let store = SqliteStore::open_in_memory(dir.path()).unwrap();

        // 1. Short row <= 128 bytes, matches 'xy' inside prefix.
        let i_short_hit = store
            .insert(NewItem::from_text(Lane::Clipboard, "hello xy world", Origin::pc(None), 10))
            .unwrap();
        // 2. Short row <= 128 bytes, does NOT match 'xy'.
        let _i_short_miss = store
            .insert(NewItem::from_text(Lane::Clipboard, "plain note without target", Origin::pc(None), 20))
            .unwrap();
        // 3. Long row > 128 bytes where 'xy' spans exact boundary char 128..=129 (1-based).
        let boundary = format!("{}xy{}", "a".repeat(127), "b".repeat(40));
        let i_boundary = store
            .insert(NewItem::from_text(Lane::Clipboard, boundary, Origin::pc(None), 30))
            .unwrap();
        // 4. Long row > 128 bytes where 'xy' appears only well past char 128.
        let tail = format!("{}xy", "c".repeat(300));
        let i_tail = store
            .insert(NewItem::from_text(Lane::Clipboard, tail, Origin::pc(None), 40))
            .unwrap();
        // 5. Long row > 128 bytes with NO 'xy'.
        let _i_long_miss = store
            .insert(NewItem::from_text(Lane::Clipboard, "d".repeat(300), Origin::pc(None), 50))
            .unwrap();
        // 6. Code item with 'xy' past char 128.
        let code_tail = format!("fn main() {{\n{}\n    let xy = 1;\n}}", "    let z = 0;\n".repeat(12));
        let i_code = store
            .insert(NewItem::from_text(Lane::Clipboard, code_tail, Origin::pc(None), 60))
            .unwrap();

        let after_nul = store
            .insert(NewItem::from_text(Lane::Clipboard, "leading\0xy", Origin::pc(None), 70))
            .unwrap();

        let f2 = LibraryFilter {
            tab: LibraryTab::History,
            kind: None,
            search: "xy".into(),
        };
        let page = store.try_list_cards_page(&f2, 20, 0, &[]).unwrap();
        let got: Vec<_> = page.items.iter().map(|i| i.id.clone()).collect();
        assert_eq!(page.total, 5);
        assert_eq!(got, vec![after_nul.id, i_code.id.clone(), i_tail.id, i_boundary.id, i_short_hit.id]);

        // Combined with Code type filter.
        let f_code = LibraryFilter {
            tab: LibraryTab::History,
            kind: Some(TypeFilter::Code),
            search: "xy".into(),
        };
        let page_code = store.try_list_cards_page(&f_code, 20, 0, &[]).unwrap();
        assert_eq!(page_code.total, 1);
        assert_eq!(page_code.items[0].id, i_code.id);

        // Verify SQLite uses COVERING INDEX items_search_prefix for the prefix scan.
        let conn = store.lock();
        let mut st = conn
            .prepare(
                "EXPLAIN QUERY PLAN
                 SELECT seq,
                        CASE
                            WHEN instr(substr(CAST(search_body AS BLOB), 1, 128), CAST('xy' AS BLOB)) > 0 THEN 1
                            WHEN length(CAST(search_body AS BLOB)) <= 128 THEN 0
                            ELSE -1
                        END
                 FROM items
                 WHERE lane = 'clipboard'
                 ORDER BY created_at DESC, COALESCE(refreshed_order, seq) DESC",
            )
            .unwrap();
        let plan: Vec<String> = st
            .query_map([], |r| r.get::<_, String>(3))
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        let joined = plan.join(" | ");
        assert!(
            joined.contains("COVERING INDEX items_search_prefix"),
            "expected covering index scan, got: {joined}"
        );
    }

    #[test]
    fn code_filter_backfills_legacy_rows_and_pages_in_sql() {
        use crate::{ItemStore, Payload};
        let dir = tempfile::tempdir().unwrap();
        let store = SqliteStore::open_in_memory(dir.path()).unwrap();
        let item = store
            .insert(NewItem::from_text(
                Lane::Clipboard,
                "fn main() {\n    let a = 1;\n    println!(\"{}\", a);\n}",
                Origin::pc(None),
                1,
            ))
            .unwrap();
        store
            .lock()
            .execute("UPDATE items SET is_code = NULL", [])
            .unwrap();
        let filter = LibraryFilter {
            kind: Some(TypeFilter::Code),
            ..Default::default()
        };
        let page = store.library_page(&filter, 1, 0).unwrap();
        assert_eq!(page.total, 1);
        assert_eq!(page.items[0].id, item.id);
        let mut edited = item;
        edited.payload = Payload::Text("plain words".into());
        store.replace_item(&edited).unwrap();
        assert_eq!(store.library_page(&filter, 1, 0).unwrap().total, 0);
    }

    #[test]
    fn library_page_combines_tab_type_and_search() {
        let dir = tempfile::tempdir().unwrap();
        let store = SqliteStore::open_in_memory(dir.path()).unwrap();
        store
            .upsert_category(Category {
                id: "c1".into(),
                name: "Work".into(),
                position: 0,
                color: None,
            })
            .unwrap();
        let texts = [
            (Lane::Clipboard, "hello world"),
            (Lane::Clipboard, "fn main() {\n    run();\n}"),
            (Lane::Clipboard, "https://example.com/world"),
            (Lane::Clipboard, "#FF0000"),
            (Lane::QuickSend, "world from phone"),
        ];
        let mut ids = Vec::new();
        for (i, (lane, t)) in texts.iter().enumerate() {
            let item = store
                .insert(NewItem::from_text(*lane, *t, Origin::pc(None), 100 + i as u64))
                .unwrap();
            ids.push(item.id);
        }
        store.set_category(&ids[0], Some("c1".into())).unwrap();
        store.set_favorite(&ids[2], true).unwrap();

        let page = |tab, kind, search: &str| {
            let f = LibraryFilter { tab, kind, search: search.into() };
            store.library_page(&f, 10, 0).unwrap()
        };
        let p = page(LibraryTab::History, None, "");
        assert_eq!(p.total, 4);
        assert_eq!(p.items[0].id, ids[3], "newest first");
        assert_eq!(page(LibraryTab::All, None, "world").total, 3);
        assert_eq!(page(LibraryTab::History, None, "world").total, 2);
        assert_eq!(page(LibraryTab::All, Some(TypeFilter::Link), "").total, 1);
        assert_eq!(page(LibraryTab::All, Some(TypeFilter::Color), "").total, 1);
        assert_eq!(page(LibraryTab::All, Some(TypeFilter::Code), "").items[0].id, ids[1]);
        assert_eq!(page(LibraryTab::All, Some(TypeFilter::Text), "").total, 3);
        assert_eq!(page(LibraryTab::Favorites, None, "").items[0].id, ids[2]);
        assert_eq!(page(LibraryTab::QuickSend, None, "wo").total, 1);
        assert_eq!(page(LibraryTab::Category("c1".into()), None, "").items[0].id, ids[0]);
        let f = LibraryFilter { tab: LibraryTab::All, ..Default::default() };
        let second = store.library_page(&f, 2, 2).unwrap();
        assert_eq!((second.total, second.items.len()), (5, 2));
        assert_eq!(second.items[0].id, ids[2]);
    }

    #[test]
    fn color_search_ranks_by_confidence_last_used_and_recency() {
        let dir = tempfile::tempdir().unwrap();
        let store = SqliteStore::open_in_memory(dir.path()).unwrap();
        let now = crate::now_secs();

        // Older pure green, newer lime green, and newest teal.
        let pure_green = store
            .insert(NewItem::from_text(
                Lane::Clipboard,
                "#22C55E",
                Origin::pc(None),
                now.saturating_sub(48 * 3600),
            ))
            .unwrap()
            .id;
        let lime = store
            .insert(NewItem::from_text(
                Lane::Clipboard,
                "#B5E61D",
                Origin::pc(None),
                now.saturating_sub(24 * 3600),
            ))
            .unwrap()
            .id;
        let teal = store
            .insert(NewItem::from_text(
                Lane::Clipboard,
                "#008080",
                Origin::pc(None),
                now.saturating_sub(3600),
            ))
            .unwrap()
            .id;

        let filter = LibraryFilter {
            tab: LibraryTab::History,
            kind: None,
            search: "green".into(),
        };
        let page = store.library_cards_page(&filter, 10, 0, &[]).unwrap();
        let ids: Vec<crate::ItemId> = page.items.iter().map(|it| it.id.clone()).collect();
        assert_eq!(ids.len(), 3, "pure green, lime, and teal all match green");
        assert_eq!(ids[0], pure_green, "pure green ranks first by colour confidence");
        assert_eq!(ids[1], lime);
        assert_eq!(ids[2], teal);

        // Using teal recently boosts it above unused lime, while pure green still leads.
        store.touch_used(&teal, now).unwrap();
        let page_after = store.library_cards_page(&filter, 10, 0, &[]).unwrap();
        let ids_after: Vec<crate::ItemId> = page_after.items.iter().map(|it| it.id.clone()).collect();
        assert_eq!(ids_after[0], pure_green, "pure green still leads");
        assert_eq!(ids_after[1], teal, "recently used teal climbs above unused lime");
        assert_eq!(ids_after[2], lime);
    }

    #[test]
    fn hidden_from_history_keeps_item_in_category_and_restores_on_uncategorize() {
        let dir = tempfile::tempdir().unwrap();
        let store = SqliteStore::open_in_memory(dir.path()).unwrap();
        let cat = Category {
            id: "work".into(),
            name: "Work".into(),
            position: 0,
            color: None,
        };
        store.upsert_category(cat).unwrap();
        let item = store
            .insert(NewItem::from_text(
                Lane::Clipboard,
                "important snippet",
                Origin::pc(None),
                1_000,
            ))
            .unwrap();
        store.set_category(&item.id, Some("work".into())).unwrap();

        // Hide from All (History): absent from History & clipboard count, present in Work.
        store.set_hidden_from_history(&item.id, true).unwrap();
        let hist = store
            .library_page(&LibraryFilter { tab: LibraryTab::History, ..Default::default() }, 10, 0)
            .unwrap();
        assert_eq!(hist.total, 0);
        let work = store
            .library_page(
                &LibraryFilter {
                    tab: LibraryTab::Category("work".into()),
                    ..Default::default()
                },
                10,
                0,
            )
            .unwrap();
        assert_eq!(work.total, 1);
        assert_eq!(work.items[0].id, item.id);
        let counts = store.try_counts_snapshot().unwrap();
        assert_eq!(counts.clipboard, 0);
        assert_eq!(counts.category(&"work".into()), 1);

        // Deleting the category restores hidden_from_history = false so the item is never orphaned.
        store.delete_category(&"work".into()).unwrap();
        let hist_after = store
            .library_page(&LibraryFilter { tab: LibraryTab::History, ..Default::default() }, 10, 0)
            .unwrap();
        assert_eq!(hist_after.total, 1);
        assert!(!hist_after.items[0].hidden_from_history);
    }

    #[test]
    fn present_types_per_tab_matches_sqlite_and_fake() {
        use crate::fake::FakeStore;

        let dir = tempfile::tempdir().unwrap();
        let sqlite = SqliteStore::open_in_memory(dir.path()).unwrap();
        let fake = FakeStore::new();

        let setup = |store: &dyn ItemStore| {
            store
                .upsert_category(Category {
                    id: "c-code".into(),
                    name: "CodeOnly".into(),
                    position: 0,
                    color: None,
                })
                .unwrap();
            store
                .upsert_category(Category {
                    id: "c-media".into(),
                    name: "Media".into(),
                    position: 1,
                    color: None,
                })
                .unwrap();
            store
                .upsert_category(Category {
                    id: "c-empty".into(),
                    name: "Empty".into(),
                    position: 2,
                    color: None,
                })
                .unwrap();

            // History (Clipboard): plain text, link, color, video
            let t = store
                .insert(NewItem::from_text(
                    Lane::Clipboard,
                    "just plain notes",
                    Origin::pc(None),
                    10,
                ))
                .unwrap();
            let l = store
                .insert(NewItem::from_text(
                    Lane::Clipboard,
                    "https://example.com",
                    Origin::pc(None),
                    20,
                ))
                .unwrap();
            let col = store
                .insert(NewItem::from_text(
                    Lane::Clipboard,
                    "#0080ff",
                    Origin::pc(None),
                    30,
                ))
                .unwrap();
            let vid = store
                .insert(NewItem::from_file(
                    Lane::Clipboard,
                    "clip.mp4",
                    1234,
                    "video/mp4",
                    None,
                    Origin::pc(None),
                    40,
                ))
                .unwrap();
            // Code item in category c-code.
            let code_item = store
                .insert(
                    NewItem::from_text(
                        Lane::Clipboard,
                        "fn main() {\n    println!(\"hi\");\n}",
                        Origin::pc(None),
                        50,
                    )
                    .in_category(Some("c-code".into())),
                )
                .unwrap();
            // Quick Send: file + code only (no link, no color, no image)
            let qs_file = store
                .insert(NewItem::from_file(
                    Lane::QuickSend,
                    "doc.pdf",
                    2048,
                    "application/pdf",
                    None,
                    Origin::device("Pixel 8"),
                    60,
                ))
                .unwrap();
            let _qs_code = store
                .insert(NewItem::from_text(
                    Lane::QuickSend,
                    "cargo test --workspace",
                    Origin::device("Pixel 8"),
                    70,
                ))
                .unwrap();

            store.set_favorite(&l.id, true).unwrap();
            store.set_favorite(&col.id, true).unwrap();
            store.set_category(&vid.id, Some("c-media".into())).unwrap();
            let _ = (t, code_item, qs_file);
        };

        setup(&sqlite);
        setup(&fake);

        let tabs = [
            (
                LibraryTab::History,
                vec![
                    TypeFilter::Text,
                    TypeFilter::Link,
                    TypeFilter::Video,
                    TypeFilter::Color,
                    TypeFilter::Code,
                ],
            ),
            (
                LibraryTab::QuickSend,
                vec![TypeFilter::Text, TypeFilter::File, TypeFilter::Code],
            ),
            (
                LibraryTab::Favorites,
                vec![TypeFilter::Link, TypeFilter::Color],
            ),
            (
                LibraryTab::Category("c-code".into()),
                vec![TypeFilter::Text, TypeFilter::Code],
            ),
            (
                LibraryTab::Category("c-media".into()),
                vec![TypeFilter::Video],
            ),
            (LibraryTab::Category("c-empty".into()), vec![]),
        ];

        for (tab, expected) in tabs {
            assert_eq!(
                sqlite.try_present_types(&tab).unwrap(),
                expected,
                "sqlite mismatch for {tab:?}"
            );
            assert_eq!(
                fake.try_present_types(&tab).unwrap(),
                expected,
                "fake mismatch for {tab:?}"
            );
        }

        // Legacy rows with is_code = NULL are backfilled on demand before presence is reported.
        sqlite
            .lock()
            .execute("UPDATE items SET is_code = NULL", [])
            .unwrap();
        assert_eq!(
            sqlite
                .present_types(&LibraryTab::Category("c-code".into()))
                .unwrap(),
            vec![TypeFilter::Text, TypeFilter::Code]
        );
    }

    #[test]
    fn present_types_cost_benchmark_500_and_5000() {
        use std::time::Instant;

        for total in [500usize, 5_000usize] {
            let dir = tempfile::tempdir().unwrap();
            let store = SqliteStore::open_in_state_dir(dir.path()).unwrap();
            store
                .upsert_category(Category {
                    id: "c1".into(),
                    name: "Work".into(),
                    position: 0,
                    color: None,
                })
                .unwrap();

            // Populate via raw transaction for fast test setup with realistic schema/FTS rows.
            {
                let mut conn = store.lock();
                let tx = conn.transaction().unwrap();
                let mut st = tx
                    .prepare(
                        "INSERT INTO items (
                            id, kind, lane, ptype, text, file_path, file_name, file_size, mime,
                            origin_device, created_at, favorite, category, search_body, is_code
                         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 'pc', ?10, ?11, ?12, ?13, ?14)",
                    )
                    .unwrap();
                for i in 0..total {
                    let id = format!("bench-{i}");
                    let lane = if i % 10 == 0 { "quick_send" } else { "clipboard" };
                    let fav = i32::from(i % 25 == 0);
                    let cat = if i % 7 == 0 { Some("c1") } else { None };
                    let (kind, ptype, text, fp, fnm, fsz, mime, is_code) = match i % 6 {
                        0 => ("text", "text", Some(format!("Plain note number {i}")), None, None, None, None, 0),
                        1 => ("text", "text", Some(format!("fn item_{i}() {{ return {i}; }}")), None, None, None, None, 1),
                        2 => ("link", "url", Some(format!("https://example.com/page/{i}")), None, None, None, None, 0),
                        3 => ("color", "hex", Some(format!("#{:06X}", (i * 997) & 0xFFFFFF)), None, None, None, None, 0),
                        4 => ("image", "file", None, Some(format!("img_{i}.png")), Some(format!("img_{i}.png")), Some(65536i64), Some("image/png"), 0),
                        _ => ("file", "file", None, Some(format!("doc_{i}.pdf")), Some(format!("doc_{i}.pdf")), Some(12345i64), Some("application/pdf"), 0),
                    };
                    let body = text.as_deref().or(fnm.as_deref()).unwrap_or("").to_lowercase();
                    st.execute(rusqlite::params![
                        id, kind, lane, ptype, text, fp, fnm, fsz, mime, i as i64, fav, cat, body, is_code
                    ])
                    .unwrap();
                }
                drop(st);
                tx.commit().unwrap();
            }

            let sqlite_mem = || -> i64 {
                unsafe { rusqlite::ffi::sqlite3_memory_used() }
            };

            let mem_before = sqlite_mem();
            // Cold query (first run)
            let t0 = Instant::now();
            let cold = store.present_types(&LibraryTab::History).unwrap();
            let cold_us = t0.elapsed().as_micros();
            assert_eq!(cold.len(), 6);

            // Warm average over 100 runs across tabs
            let runs = 100u32;
            let t1 = Instant::now();
            for _ in 0..runs {
                let _ = store.present_types(&LibraryTab::History).unwrap();
            }
            let hist_avg_us = t1.elapsed().as_micros() as f64 / runs as f64;

            let t2 = Instant::now();
            for _ in 0..runs {
                let _ = store.present_types(&LibraryTab::Category("c1".into())).unwrap();
            }
            let cat_avg_us = t2.elapsed().as_micros() as f64 / runs as f64;

            let t3 = Instant::now();
            for _ in 0..runs {
                let _ = store.present_types(&LibraryTab::QuickSend).unwrap();
            }
            let qs_avg_us = t3.elapsed().as_micros() as f64 / runs as f64;

            let mem_after = sqlite_mem();
            let mem_delta = mem_after - mem_before;
            eprintln!(
                "BENCH present_types ({total} items): cold={cold_us}us, history_avg={hist_avg_us:.1}us, cat_avg={cat_avg_us:.1}us, qs_avg={qs_avg_us:.1}us, sqlite_mem_before={mem_before}B, after={mem_after}B, delta={mem_delta}B"
            );
        }
    }
}
