//! Library queries (WP-D1): combined tab + type + search paging.
//! Kept apart from the core store so other work on `mod.rs` does not collide with it.

use std::{collections::HashMap, sync::Arc};

use super::{from_db, to_db};

use rusqlite::{
    params, params_from_iter,
    types::{Value, ValueRef},
    OptionalExtension,
};

use super::{
    bad_column, collect_decoded, decode_item, fts_phrase, row_to_item, DbResult, SqliteStore,
    CARD_COLS, COLS, FTS_MIN_CHARS, ORDER_FAVORITES, ORDER_NEWEST,
};

fn decode_prefix_str(val: ValueRef<'_>) -> Option<&str> {
    match val {
        ValueRef::Text(bytes) | ValueRef::Blob(bytes) => match std::str::from_utf8(bytes) {
            Ok(s) => Some(s),
            Err(err) if err.error_len().is_none() => std::str::from_utf8(&bytes[..err.valid_up_to()]).ok(),
            Err(_) => None,
        },
        _ => None,
    }
}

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
            LibraryTab::All => clauses.push("lane != 'locked'".into()),
            LibraryTab::Category(c) => {
                args.push(Value::Text(c.0.clone()));
                clauses.push(format!(
                    "EXISTS (SELECT 1 FROM item_categories ic WHERE ic.item_id = items.id AND ic.category_id = ?{}) AND lane != 'locked'",
                    args.len()
                ));
            }
        }
    }

    fn ensure_code_backfill(&self, filter: &LibraryFilter) -> Result<()> {
        if filter.kind == Some(TypeFilter::Code) {
            self.observe(self.backfill_code(), true)?;
        }
        Ok(())
    }

    fn build_facet_sql_excluding(
        &self,
        filter: &LibraryFilter,
        exclude_ids: &[ItemId],
        include_grain_hide: bool,
    ) -> Result<(Vec<String>, Vec<Value>)> {
        let mut clauses: Vec<String> = Vec::new();
        let mut args: Vec<Value> = Vec::new();
        // Searching while on All (History) searches across every collection and lane,
        // including items hidden from All that still belong to a collection, Grain dictations,
        // and Drop items. Browsing with an empty query keeps the standard All view.
        if include_grain_hide || filter.tab != LibraryTab::History {
            Self::build_tab_clause(&filter.tab, &mut clauses, &mut args);
        } else {
            clauses.push("lane != 'locked'".into());
        }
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
        if let Some(app) = filter.app.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            args.push(Value::Text(app.to_lowercase()));
            clauses.push(format!(
                "secret_concealed = 0 AND LOWER(app_name) = ?{}",
                args.len()
            ));
        }
        if let Some(df) = filter.date {
            let (min_ts, max_excl) = df.bounds(filter.effective_now());
            args.push(Value::Integer(to_db(min_ts)));
            clauses.push(format!("created_at >= ?{}", args.len()));
            if let Some(max_ts) = max_excl {
                args.push(Value::Integer(to_db(max_ts)));
                clauses.push(format!("created_at < ?{}", args.len()));
            }
        }
        if let Some(domain) = filter
            .domain
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let norm = domain.to_ascii_lowercase();
            let norm = norm.strip_prefix("www.").unwrap_or(&norm).to_owned();
            args.push(Value::Text(norm));
            clauses.push(format!(
                "secret_concealed = 0 AND kind = 'link' AND instr(LOWER(text), ?{}) > 0",
                args.len()
            ));
        }
        if let Some(dev) = filter
            .device
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            args.push(Value::Text(dev.to_lowercase()));
            clauses.push(format!(
                "secret_concealed = 0 AND LOWER(origin_device) = ?{}",
                args.len()
            ));
        }
        if let Some(pending) = filter.pending {
            clauses.push(format!("ptype {} 'pending_file'", if pending { "=" } else { "!=" }));
        }
        if include_grain_hide && self.hide_grain_in(&filter.tab) {
            clauses.push("grain_dictation_id IS NULL".into());
        }
        if !exclude_ids.is_empty() {
            let mut marks = Vec::with_capacity(exclude_ids.len());
            for id in exclude_ids {
                args.push(Value::Text(id.0.clone()));
                marks.push(format!("?{}", args.len()));
            }
            clauses.push(format!("id NOT IN ({})", marks.join(",")));
        }
        Ok((clauses, args))
    }

    fn join_where(clauses: &[String]) -> String {
        if clauses.is_empty() {
            String::new()
        } else {
            format!("WHERE {}", clauses.join(" AND "))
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
        let trimmed = filter.search.trim();
        let (mut clauses, mut args) =
            self.build_facet_sql_excluding(filter, exclude_ids, trimmed.is_empty())?;
        if !trimmed.is_empty() {
            if crate::kind::parse_color_query(trimmed).is_some() {
                let needle = trimmed.to_lowercase();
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
            } else {
                let terms = crate::search::parse_search_terms(trimmed);
                let mut fts_terms: Vec<String> = Vec::new();
                let mut instr_terms: Vec<String> = Vec::new();
                for t in terms {
                    if self.fts && t.chars().count() >= FTS_MIN_CHARS {
                        fts_terms.push(fts_phrase(&t));
                    } else {
                        instr_terms.push(t);
                    }
                }
                if !fts_terms.is_empty() {
                    args.push(Value::Text(fts_terms.join(" AND ")));
                    clauses.push(format!(
                        "seq IN (SELECT rowid FROM items_fts WHERE items_fts MATCH ?{})",
                        args.len()
                    ));
                }
                for t in instr_terms {
                    args.push(Value::Text(t));
                    clauses.push(format!("instr(search_body, ?{}) > 0", args.len()));
                }
            }
        }
        Ok((Self::join_where(&clauses), args))
    }

    /// True if `filter` can safely use the ultra-fast 1-2 char covering-index prefix scan.
    fn can_use_short_prefix(&self, filter: &LibraryFilter, exclude_ids: &[ItemId]) -> bool {
        let trimmed = filter.search.trim();
        if trimmed.is_empty()
            || !exclude_ids.is_empty()
            || filter.app.is_some()
            || filter.date.is_some()
            || filter.domain.is_some()
            || filter.device.is_some()
            || filter.pending.is_some()
            || !matches!(filter.tab, LibraryTab::History | LibraryTab::QuickSend)
        {
            return false;
        }
        let terms = crate::search::parse_search_terms(trimmed);
        terms.len() == 1 && !(self.fts && terms[0].chars().count() >= FTS_MIN_CHARS)
    }

    /// Exact domain-verified `(seq, id)` rows in tab order when `filter.domain` is active
    /// without free-text search.
    fn domain_filtered_rows(
        &self,
        conn: &rusqlite::Connection,
        filter: &LibraryFilter,
        exclude_ids: &[ItemId],
    ) -> Result<Vec<(i64, ItemId)>> {
        let domain = filter.domain.as_deref().unwrap_or("");
        let (filter_sql, args) = self.build_filter_sql_excluding(filter, exclude_ids)?;
        let order = tab_order_sql(&filter.tab);
        let mut stmt = conn
            .prepare(&format!(
                "SELECT seq, id, text FROM items {filter_sql} {order}"
            ))
            .db()?;
        let mut rows = stmt.query(params_from_iter(args.iter())).db()?;
        let mut out = Vec::new();
        while let Some(row) = rows.next().db()? {
            let url = row.get_ref(2).db()?.as_str_or_null().ok().flatten().unwrap_or("");
            if crate::search::url_matches_domain(url, domain) {
                out.push((row.get::<_, i64>(0).db()?, ItemId(row.get::<_, String>(1).db()?)));
            }
        }
        Ok(out)
    }

    /// Multi-word AND search with typo-tolerant fallback and deterministic relevance + recency
    /// ranking. Never loads full large text blobs or thumbnails; streams `search_body` zero-copy
    /// during fuzzy fallback.
    fn ranked_text_search_rows(
        &self,
        conn: &rusqlite::Connection,
        filter: &LibraryFilter,
        exclude_ids: &[ItemId],
    ) -> Result<Vec<(i64, ItemId)>> {
        let trimmed = filter.search.trim();
        let terms = crate::search::parse_search_terms(trimmed);
        let now = filter.effective_now();
        let domain_filter = filter
            .domain
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());

        let (filter_sql, args) = self.build_filter_sql_excluding(filter, exclude_ids)?;
        let mut scored: Vec<(i64, ItemId, f32)> = Vec::new();
        {
            let mut stmt = conn
                .prepare(&format!(
                    "SELECT seq, id, custom_title, link_title, app_name, file_name,
                            CASE WHEN ptype = 'url' THEN text ELSE NULL END,
                            CASE WHEN ptype = 'text' THEN substr(CAST(text AS BLOB), 1, 256) ELSE text END,
                            created_at, last_used_at
                     FROM items {filter_sql} {ORDER_NEWEST}"
                ))
                .db()?;
            let mut rows = stmt.query(params_from_iter(args.iter())).db()?;
            while let Some(row) = rows.next().db()? {
                let url = row.get_ref(6).db()?.as_str_or_null().ok().flatten();
                if let Some(dom) = domain_filter {
                    if !url.is_some_and(|u| crate::search::url_matches_domain(u, dom)) {
                        continue;
                    }
                }
                let seq: i64 = row.get(0).db()?;
                let id = ItemId(row.get::<_, String>(1).db()?);
                let custom_title = row.get_ref(2).db()?.as_str_or_null().ok().flatten();
                let link_title = row.get_ref(3).db()?.as_str_or_null().ok().flatten();
                let app_name = row.get_ref(4).db()?.as_str_or_null().ok().flatten();
                let file_name = row.get_ref(5).db()?.as_str_or_null().ok().flatten();
                let primary_text = decode_prefix_str(row.get_ref(7).db()?);
                let created_at = from_db(row.get::<_, i64>(8).db()?);
                let last_used_at = row.get::<_, Option<i64>>(9).db()?.map(from_db);
                let score = crate::search::text_search_rank(
                    trimmed,
                    &terms,
                    custom_title,
                    link_title,
                    app_name,
                    file_name,
                    url,
                    primary_text,
                    true,
                    created_at,
                    last_used_at,
                    now,
                );
                scored.push((seq, id, score));
            }
        }

        // Deterministic typo-tolerant fallback when exact multi-term search returns 0 matches.
        if scored.is_empty() && crate::search::has_fuzzy_eligible_term(&terms) {
            let (facet_clauses, facet_args) =
                self.build_facet_sql_excluding(filter, exclude_ids, false)?;
            let facet_sql = Self::join_where(&facet_clauses);
            let mut stmt = conn
                .prepare(&format!(
                    "SELECT seq, id, custom_title, link_title, app_name, file_name,
                            CASE WHEN ptype = 'url' THEN text ELSE NULL END,
                            CASE WHEN ptype = 'text' THEN substr(CAST(text AS BLOB), 1, 256) ELSE text END,
                            created_at, last_used_at,
                            substr(CAST(search_body AS BLOB), 1, 2048)
                     FROM items {facet_sql} {ORDER_NEWEST} LIMIT 1500"
                ))
                .db()?;
            let mut rows = stmt.query(params_from_iter(facet_args.iter())).db()?;
            while let Some(row) = rows.next().db()? {
                let url = row.get_ref(6).db()?.as_str_or_null().ok().flatten();
                if let Some(dom) = domain_filter {
                    if !url.is_some_and(|u| crate::search::url_matches_domain(u, dom)) {
                        continue;
                    }
                }
                let Some(body) = decode_prefix_str(row.get_ref(10).db()?) else {
                    continue;
                };
                if !crate::search::fuzzy_terms_match(&terms, body) {
                    continue;
                }
                let seq: i64 = row.get(0).db()?;
                let id = ItemId(row.get::<_, String>(1).db()?);
                let custom_title = row.get_ref(2).db()?.as_str_or_null().ok().flatten();
                let link_title = row.get_ref(3).db()?.as_str_or_null().ok().flatten();
                let app_name = row.get_ref(4).db()?.as_str_or_null().ok().flatten();
                let file_name = row.get_ref(5).db()?.as_str_or_null().ok().flatten();
                let primary_text = decode_prefix_str(row.get_ref(7).db()?);
                let created_at = from_db(row.get::<_, i64>(8).db()?);
                let last_used_at = row.get::<_, Option<i64>>(9).db()?.map(from_db);
                let score = crate::search::text_search_rank(
                    trimmed,
                    &terms,
                    custom_title,
                    link_title,
                    app_name,
                    file_name,
                    url,
                    primary_text,
                    false,
                    created_at,
                    last_used_at,
                    now,
                );
                scored.push((seq, id, score));
            }
        }

        // Stable sort preserves ORDER_NEWEST tie-breaking when scores are equal.
        scored.sort_by(|a, b| b.2.total_cmp(&a.2));
        Ok(scored.into_iter().map(|(seq, id, _)| (seq, id)).collect())
    }

    /// Context-aware facet values (types, apps, domains, devices, dates) scoped to the
    /// already-active structured facets in `filter` (ignoring free-text `filter.search`).
    pub fn search_facets(&self, filter: &LibraryFilter) -> Result<crate::SearchFacets> {
        self.observe(self.backfill_code(), true)?;
        let scoped = filter.without_search();
        let now = scoped.effective_now();
        let domain_filter = scoped
            .domain
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let (clauses, args) = self.build_facet_sql_excluding(&scoped, &[], true)?;
        let where_sql = Self::join_where(&clauses);
        let res = (|| -> Result<crate::SearchFacets> {
            let conn = self.lock();
            let mut stmt = conn
                .prepare(&format!(
                    "SELECT kind, COALESCE(is_code, 0), created_at, secret_concealed,
                            app_name, origin_device,
                            CASE WHEN kind = 'link' AND secret_concealed = 0 THEN substr(text, 1, 256) ELSE NULL END
                     FROM items {where_sql}"
                ))
                .db()?;
            let mut rows = stmt.query(params_from_iter(args.iter())).db()?;

            let mut type_counts = [0usize; 7];
            let mut app_counts: HashMap<String, (String, usize, u64)> = HashMap::new();
            let mut domain_counts: HashMap<String, (usize, u64)> = HashMap::new();
            let mut device_counts: HashMap<String, (String, usize, u64)> = HashMap::new();
            let mut date_counts = [0usize; 5];

            while let Some(row) = rows.next().db()? {
                let url = row.get_ref(6).db()?.as_str_or_null().ok().flatten();
                if let Some(dom) = domain_filter {
                    if !url.is_some_and(|u| crate::search::url_matches_domain(u, dom)) {
                        continue;
                    }
                }
                let kind = row.get_ref(0).db()?.as_str().unwrap_or("");
                let is_code = row.get::<_, i64>(1).db()? != 0;
                let created_at = from_db(row.get::<_, i64>(2).db()?);
                let concealed = row.get::<_, i64>(3).db()? != 0;

                match kind {
                    "text" => {
                        type_counts[0] += 1; // Text
                        if is_code {
                            type_counts[6] += 1; // Code
                        }
                    }
                    "link" => type_counts[1] += 1,
                    "image" => type_counts[2] += 1,
                    "video" => type_counts[3] += 1,
                    "file" => type_counts[4] += 1,
                    "color" => type_counts[5] += 1,
                    _ => {}
                }
                for (i, df) in crate::DateFilter::ALL.iter().enumerate() {
                    if df.matches_timestamp(created_at, now) {
                        date_counts[i] += 1;
                    }
                }
                if concealed {
                    continue;
                }
                if let Some(app_raw) = row.get_ref(4).db()?.as_str_or_null().ok().flatten() {
                    let name = app_raw.trim();
                    if !name.is_empty() && !name.eq_ignore_ascii_case("Clipboard") {
                        let key = name.to_lowercase();
                        let entry = app_counts
                            .entry(key)
                            .or_insert_with(|| (name.to_owned(), 0, created_at));
                        entry.1 += 1;
                        entry.2 = entry.2.max(created_at);
                    }
                }
                if let Some(u) = url {
                    if let Some(host) = crate::search::extract_url_host(u) {
                        let entry = domain_counts.entry(host).or_insert((0, created_at));
                        entry.0 += 1;
                        entry.1 = entry.1.max(created_at);
                    }
                }
                if let Some(dev_raw) = row.get_ref(5).db()?.as_str_or_null().ok().flatten() {
                    let dev = dev_raw.trim();
                    if !dev.is_empty() {
                        let key = dev.to_lowercase();
                        let entry = device_counts
                            .entry(key)
                            .or_insert_with(|| (dev.to_owned(), 0, created_at));
                        entry.1 += 1;
                        entry.2 = entry.2.max(created_at);
                    }
                }
            }

            let types = TypeFilter::ALL
                .into_iter()
                .enumerate()
                .filter_map(|(i, tf)| (type_counts[i] > 0).then_some((tf, type_counts[i])))
                .collect();

            let mut apps: Vec<(String, usize, u64)> = app_counts.into_values().collect();
            apps.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| b.2.cmp(&a.2)).then_with(|| a.0.cmp(&b.0)));
            apps.truncate(64);

            let mut domains: Vec<(String, usize, u64)> = domain_counts
                .into_iter()
                .map(|(h, (c, ts))| (h, c, ts))
                .collect();
            domains.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| b.2.cmp(&a.2)).then_with(|| a.0.cmp(&b.0)));
            domains.truncate(64);

            let has_peer_device = device_counts
                .values()
                .any(|(d, _, _)| !d.eq_ignore_ascii_case(crate::Origin::THIS_PC));
            let mut devices: Vec<(String, usize, u64)> = if has_peer_device {
                device_counts.into_values().collect()
            } else {
                Vec::new()
            };
            devices.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| b.2.cmp(&a.2)).then_with(|| a.0.cmp(&b.0)));

            let dates = crate::DateFilter::ALL
                .into_iter()
                .enumerate()
                .filter_map(|(i, df)| (date_counts[i] > 0).then_some((df, date_counts[i])))
                .collect();

            Ok(crate::SearchFacets {
                types,
                apps: apps.into_iter().map(|(n, c, _)| (n, c)).collect(),
                domains: domains.into_iter().map(|(h, c, _)| (h, c)).collect(),
                devices: devices.into_iter().map(|(d, c, _)| (d, c)).collect(),
                dates,
            })
        })();
        self.observe(res, false)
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

    fn fetch_full_items_by_seqs(
        conn: &rusqlite::Connection,
        seqs: &[i64],
    ) -> Result<Vec<crate::Item>> {
        if seqs.is_empty() {
            return Ok(Vec::new());
        }
        let mut stmt = conn
            .prepare_cached(&format!("SELECT {COLS} FROM items WHERE seq = ?1"))
            .db()?;
        let mut out = Vec::with_capacity(seqs.len());
        for &seq in seqs {
            if let Some(item) = stmt.query_row([seq], row_to_item).optional().db()? {
                out.push(item);
            }
        }
        Ok(out)
    }

    /// Resolve a slice of `(seq, id)` rows when a filter requires ranked search (color or
    /// multi-word/fuzzy text) or exact domain verification. Returns `None` when plain SQL
    /// paging applies directly.
    fn resolve_ranked_or_domain_rows(
        &self,
        conn: &rusqlite::Connection,
        filter: &LibraryFilter,
        exclude_ids: &[ItemId],
    ) -> Result<Option<Vec<(i64, ItemId)>>> {
        let trimmed = filter.search.trim();
        if !trimmed.is_empty() {
            if let Some(cq) = crate::kind::parse_color_query(trimmed) {
                let (filter_sql, args) = self.build_filter_sql_excluding(filter, exclude_ids)?;
                return Ok(Some(Self::ranked_color_rows(conn, &filter_sql, &args, cq)?));
            }
            return Ok(Some(self.ranked_text_search_rows(conn, filter, exclude_ids)?));
        }
        if filter.domain.as_deref().is_some_and(|d| !d.trim().is_empty()) {
            return Ok(Some(self.domain_filtered_rows(conn, filter, exclude_ids)?));
        }
        Ok(None)
    }

    /// Newest-first items matching `filter` without running a separate `COUNT(*)` query.
    pub fn library_items(
        &self,
        filter: &LibraryFilter,
        limit: usize,
        offset: usize,
    ) -> Result<Vec<crate::Item>> {
        let res = (|| -> Result<Vec<crate::Item>> {
            self.ensure_code_backfill(filter)?;
            let conn = self.lock();
            if let Some(ranked) = self.resolve_ranked_or_domain_rows(&conn, filter, &[])? {
                let end = offset.saturating_add(limit).min(ranked.len());
                if offset >= end {
                    return Ok(Vec::new());
                }
                let seqs: Vec<i64> = ranked[offset..end].iter().map(|(s, _)| *s).collect();
                return Self::fetch_full_items_by_seqs(&conn, &seqs);
            }
            let (filter_sql, mut args) = self.build_filter_sql(filter)?;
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
        let res = (|| -> Result<_> {
            self.ensure_code_backfill(filter)?;
            let conn = self.lock();
            if let Some(ranked) = self.resolve_ranked_or_domain_rows(&conn, filter, &[])? {
                let seqs: Vec<i64> = ranked.iter().map(|(s, _)| *s).collect();
                return Self::fetch_cards_by_seqs(&conn, &seqs);
            }
            let (filter_sql, args) = self.build_filter_sql(filter)?;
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
        let mut clauses: Vec<String> = Vec::new();
        let mut args: Vec<Value> = vec![Value::Text(needle.to_owned())];
        match filter.tab {
            LibraryTab::History => clauses.push("lane != 'locked'".into()),
            LibraryTab::QuickSend => {
                args.push(Value::Text("quick_send".into()));
                clauses.push(format!("lane = ?{}", args.len()));
            }
            _ => return Ok(None),
        }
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
        let where_sql = Self::join_where(&clauses);
        let sql = format!(
            "SELECT seq,
                    CASE
                        WHEN instr(substr(CAST(search_body AS BLOB), 1, 128), CAST(?1 AS BLOB)) > 0 THEN 1
                        WHEN length(CAST(search_body AS BLOB)) <= 128 THEN 0
                        ELSE -1
                    END
             FROM items
             {where_sql}
             {ORDER_NEWEST}"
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
        let use_short_prefix = self.can_use_short_prefix(filter, exclude_ids);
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

            self.ensure_code_backfill(filter)?;
            let conn = self.lock();
            if let Some(ranked) = self.resolve_ranked_or_domain_rows(&conn, filter, exclude_ids)? {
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

            let (filter_sql, mut args) = self.build_filter_sql_excluding(filter, exclude_ids)?;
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
        let use_short_prefix = self.can_use_short_prefix(filter, exclude_ids);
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
            self.ensure_code_backfill(filter)?;
            let conn = self.lock();
            if let Some(ranked) = self.resolve_ranked_or_domain_rows(&conn, filter, exclude_ids)? {
                let end = offset.saturating_add(limit).min(ranked.len());
                let page_seqs: Vec<i64> = if offset < end {
                    ranked[offset..end].iter().map(|(seq, _)| *seq).collect()
                } else {
                    Vec::new()
                };
                return Self::fetch_cards_by_seqs(&conn, &page_seqs);
            }
            let (filter_sql, mut args) = self.build_filter_sql_excluding(filter, exclude_ids)?;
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
        let res = (|| -> Result<Vec<ItemId>> {
            self.ensure_code_backfill(filter)?;
            let conn = self.lock();
            if !self.can_use_short_prefix(filter, exclude_ids) {
                if let Some(ranked) = self.resolve_ranked_or_domain_rows(&conn, filter, exclude_ids)? {
                    let end = offset.saturating_add(limit).min(ranked.len());
                    return Ok(if offset < end {
                        ranked[offset..end].iter().map(|(_, id)| id.clone()).collect()
                    } else {
                        Vec::new()
                    });
                }
            }
            let (filter_sql, mut args) = self.build_filter_sql_excluding(filter, exclude_ids)?;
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
        let res = (|| -> Result<Option<usize>> {
            self.ensure_code_backfill(filter)?;
            let conn = self.lock();
            if !self.can_use_short_prefix(filter, exclude_ids) {
                if let Some(ranked) = self.resolve_ranked_or_domain_rows(&conn, filter, exclude_ids)? {
                    return Ok(ranked.iter().position(|(_, row_id)| row_id == id));
                }
            }
            let (filter_sql, mut args) = self.build_filter_sql_excluding(filter, exclude_ids)?;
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
        let res = (|| -> Result<LibraryPage> {
            self.ensure_code_backfill(filter)?;
            let conn = self.lock();
            if let Some(ranked) = self.resolve_ranked_or_domain_rows(&conn, filter, &[])? {
                let total = ranked.len();
                let end = offset.saturating_add(limit).min(total);
                let seqs: Vec<i64> = if offset < end {
                    ranked[offset..end].iter().map(|(s, _)| *s).collect()
                } else {
                    Vec::new()
                };
                let items = Self::fetch_full_items_by_seqs(&conn, &seqs)?;
                return Ok(LibraryPage { total, items });
            }
            let (filter_sql, mut args) = self.build_filter_sql(filter)?;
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
            ..Default::default()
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
            ..Default::default()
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
            let f = LibraryFilter { tab, kind, search: search.into(), ..Default::default() };
            store.library_page(&f, 10, 0).unwrap()
        };
        let p = page(LibraryTab::History, None, "");
        assert_eq!(p.total, 4);
        assert_eq!(p.items[0].id, ids[3], "newest first");
        assert_eq!(page(LibraryTab::All, None, "world").total, 3);
        // Searching while on All (History) spans every lane including Quick Send.
        assert_eq!(page(LibraryTab::History, None, "world").total, 3);
        assert_eq!(page(LibraryTab::All, Some(TypeFilter::Link), "").total, 1);
        assert_eq!(page(LibraryTab::All, Some(TypeFilter::Color), "").total, 1);
        assert_eq!(page(LibraryTab::All, Some(TypeFilter::Code), "").items[0].id, ids[1]);
        assert_eq!(page(LibraryTab::All, Some(TypeFilter::Text), "").total, 3);
        assert_eq!(page(LibraryTab::Favorites, None, "").items[0].id, ids[2]);
        assert_eq!(page(LibraryTab::QuickSend, None, "wo").total, 1);
        assert_eq!(page(LibraryTab::Category("c1".into()), None, "").items[0].id, ids[0]);
        for (pending, search, total) in [(true, "", 0), (false, "", 5), (true, "world", 0), (false, "world", 3), (false, "wo", 3)] {
            let filter = LibraryFilter {
                tab: LibraryTab::All,
                pending: Some(pending),
                search: search.into(),
                ..Default::default()
            };
            assert_eq!(store.library_page(&filter, 10, 0).unwrap().total, total, "{pending} {search}");
        }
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
            ..Default::default()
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
        // Searching in All (History) still finds items hidden from All that live in a collection
        // (both normal search and 1-2 char short prefix search).
        let search_full = store
            .library_page(
                &LibraryFilter {
                    tab: LibraryTab::History,
                    search: "snippet".into(),
                    ..Default::default()
                },
                10,
                0,
            )
            .unwrap();
        assert_eq!(search_full.total, 1);
        assert_eq!(search_full.items[0].id, item.id);
        let search_short = store
            .library_page(
                &LibraryFilter {
                    tab: LibraryTab::History,
                    search: "sn".into(),
                    ..Default::default()
                },
                10,
                0,
            )
            .unwrap();
        assert_eq!(search_short.total, 1);
        assert_eq!(search_short.items[0].id, item.id);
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

    #[test]
    fn power_search_structured_facets_multiword_typo_ranking_and_secret_safety() {
        use crate::{
            fake::FakeStore,
            model::{LinkMeta, SourceApp},
            secrets::{SecretKind, TestSealer},
            DateFilter,
        };

        const NOW: u64 = 1_800_000_000;
        let dir = tempfile::tempdir().unwrap();
        let sqlite = SqliteStore::open_in_memory(dir.path()).unwrap();
        sqlite.set_sealer(std::sync::Arc::new(TestSealer::default()));
        let fake = FakeStore::new();

        let mk_app = |name: &str| {
            Origin::pc(Some(SourceApp {
                name: name.into(),
                key: None,
                icon_png: None,
            }))
        };

        let link_gh = NewItem::from_text(
            Lane::Clipboard,
            "https://docs.github.com/en/actions/pricing",
            mk_app("Firefox"),
            NOW - 1_200,
        )
        .with_custom_title(Some("GitHub Actions Pricing".into()));
        let link_figma = NewItem::from_text(
            Lane::Clipboard,
            "https://www.figma.com/file/abc/System",
            mk_app("Chrome"),
            NOW - 100_000, // Yesterday
        );
        let link_fake_gh = NewItem::from_text(
            Lane::Clipboard,
            "https://notgithub.com/other",
            mk_app("Firefox"),
            NOW - 500,
        );
        let note_big = NewItem::from_text(
            Lane::Clipboard,
            format!("{} mentions pricing deep in the log", "lorem ipsum ".repeat(20)),
            mk_app("Notion"),
            NOW - 100, // Newer than link_gh, but only incidental body mention
        );
        let from_phone = NewItem::from_text(
            Lane::QuickSend,
            "Boarding pass gate B12",
            Origin::device("Pixel 8"),
            NOW - 600,
        );

        let gh_id = sqlite.insert(link_gh.clone()).unwrap().id;
        let figma_id = sqlite.insert(link_figma.clone()).unwrap().id;
        let _fake_gh_id = sqlite.insert(link_fake_gh.clone()).unwrap().id;
        let big_id = sqlite.insert(note_big.clone()).unwrap().id;
        let _phone_id = sqlite.insert(from_phone.clone()).unwrap().id;

        let f_gh = fake.insert(link_gh).unwrap().id;
        let f_figma = fake.insert(link_figma).unwrap().id;
        let _f_fake_gh = fake.insert(link_fake_gh).unwrap().id;
        let _f_big = fake.insert(note_big).unwrap().id;
        let _f_phone = fake.insert(from_phone).unwrap().id;

        // Attach link metadata including link_description (now indexed!).
        let figma_meta = Some(LinkMeta {
            title: Some("Design Tokens Spec".into()),
            description: Some("Shared typography and elevation palette".into()),
            fetched_at: NOW,
            ..Default::default()
        });
        sqlite.set_link_meta(&figma_id, figma_meta.clone()).unwrap();
        fake.set_link_meta(&f_figma, figma_meta).unwrap();

        // Insert a concealed secret from Firefox — its app/domain/plaintext must NEVER leak into
        // structured app filters or search facets!
        let mut secret = NewItem::from_text(
            Lane::Clipboard,
            "ghp_superSecretToken1234567890abcdef",
            mk_app("Firefox"),
            NOW - 50,
        );
        secret.secret_kind = Some(SecretKind::ApiKey);
        secret.secret_concealed = true;
        sqlite.insert(secret).unwrap();

        // 1. Multi-word AND across non-adjacent fields ("firefox pricing").
        let f_and = LibraryFilter {
            tab: LibraryTab::History,
            search: "firefox pricing".into(),
            now: Some(NOW),
            ..Default::default()
        };
        let p_and = sqlite.library_cards_page(&f_and, 10, 0, &[]).unwrap();
        assert_eq!(p_and.total, 1);
        assert_eq!(p_and.items[0].id, gh_id);

        // 2. Link description is searchable ("elevation palette").
        let f_desc = LibraryFilter {
            tab: LibraryTab::History,
            search: "elevation palette".into(),
            now: Some(NOW),
            ..Default::default()
        };
        assert_eq!(
            sqlite.library_cards_page(&f_desc, 10, 0, &[]).unwrap().items[0].id,
            figma_id
        );
        assert_eq!(
            fake.try_list_cards_page(&f_desc, 10, 0, &[]).unwrap().items[0].id,
            f_figma
        );

        // 3. Domain filter matches subdomain docs.github.com and excludes notgithub.com!
        let f_dom = LibraryFilter {
            tab: LibraryTab::History,
            kind: Some(TypeFilter::Link),
            domain: Some("github.com".into()),
            now: Some(NOW),
            ..Default::default()
        };
        let p_dom = sqlite.library_cards_page(&f_dom, 10, 0, &[]).unwrap();
        assert_eq!(p_dom.total, 1);
        assert_eq!(p_dom.items[0].id, gh_id);
        assert_eq!(
            fake.try_list_cards_page(&f_dom, 10, 0, &[]).unwrap().items[0].id,
            f_gh
        );

        // 4. Stacked structured facets: Link + App(Firefox) + Date(Today) excludes concealed secret
        //    and yesterday's Chrome link!
        let f_stack = LibraryFilter {
            tab: LibraryTab::History,
            kind: Some(TypeFilter::Link),
            app: Some("Firefox".into()),
            date: Some(DateFilter::Today),
            now: Some(NOW),
            ..Default::default()
        };
        let p_stack = sqlite.library_cards_page(&f_stack, 10, 0, &[]).unwrap();
        assert_eq!(p_stack.total, 2, "only the two non-secret Firefox links from Today");
        assert!(p_stack.items.iter().all(|i| !i.secret_concealed));

        // Yesterday preset matches only Figma link.
        let f_yest = LibraryFilter {
            tab: LibraryTab::History,
            date: Some(DateFilter::Yesterday),
            now: Some(NOW),
            ..Default::default()
        };
        let p_yest = sqlite.library_cards_page(&f_yest, 10, 0, &[]).unwrap();
        assert_eq!(p_yest.total, 1);
        assert_eq!(p_yest.items[0].id, figma_id);

        // 5. Typo-tolerant fallback: "prcing" finds pricing items; "githb" finds GitHub link.
        let f_typo = LibraryFilter {
            tab: LibraryTab::History,
            kind: Some(TypeFilter::Link),
            search: "githb".into(),
            now: Some(NOW),
            ..Default::default()
        };
        let p_typo = sqlite.library_cards_page(&f_typo, 10, 0, &[]).unwrap();
        assert!(p_typo.items.iter().any(|i| i.id == gh_id), "typo 'githb' should find github link");

        // 6. Deterministic relevance + recency ranking:
        //    Searching "pricing" puts "GitHub Actions Pricing" (title match!) ahead of newer
        //    incidental body mention in `note_big`.
        let f_rank = LibraryFilter {
            tab: LibraryTab::History,
            search: "pricing".into(),
            now: Some(NOW),
            ..Default::default()
        };
        let ranked = sqlite.library_cards_page(&f_rank, 10, 0, &[]).unwrap();
        assert_eq!(ranked.total, 2);
        assert_eq!(ranked.items[0].id, gh_id, "custom title match should outrank incidental body mention");
        assert_eq!(ranked.items[1].id, big_id);

        // 7. Context-aware progressive facets (SQLite vs FakeStore parity!):
        //    Scoped to [Links], Notion must NOT appear in `apps`, and secret count must NOT inflate Firefox.
        let scoped_links = LibraryFilter {
            tab: LibraryTab::History,
            kind: Some(TypeFilter::Link),
            now: Some(NOW),
            ..Default::default()
        };
        let sql_facets = sqlite.search_facets(&scoped_links).unwrap();
        let fake_facets = fake.try_search_facets(&scoped_links).unwrap();
        assert_eq!(sql_facets.apps, fake_facets.apps);
        assert_eq!(sql_facets.domains, fake_facets.domains);
        assert_eq!(sql_facets.dates, fake_facets.dates);
        assert!(sql_facets.apps.iter().all(|(a, _)| a != "Notion"));
        assert!(sql_facets.apps.iter().any(|(a, c)| a == "Firefox" && *c == 2));
        assert!(sql_facets.domains.iter().any(|(d, _)| d == "docs.github.com"));
        assert!(sql_facets.domains.iter().any(|(d, _)| d == "figma.com"));
    }
}
