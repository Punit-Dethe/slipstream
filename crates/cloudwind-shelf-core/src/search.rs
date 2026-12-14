//! Zero-AI deterministic Power Search: structured filter chips, multi-word AND matching,
//! typo-tolerant fallback, relevance + recency ranking, and context-aware progressive suggestions.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::{
    library::{LibraryFilter, TypeFilter},
    model::{Category, CategoryId, Item, Kind, Payload},
};

/// Relative date filter presets evaluated deterministically against `now` (Unix seconds).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DateFilter {
    LastHour,
    Today,
    Yesterday,
    Last7Days,
    Last30Days,
}

impl DateFilter {
    pub const ALL: [DateFilter; 5] = [
        DateFilter::Today,
        DateFilter::Yesterday,
        DateFilter::Last7Days,
        DateFilter::Last30Days,
        DateFilter::LastHour,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            DateFilter::LastHour => "last_hour",
            DateFilter::Today => "today",
            DateFilter::Yesterday => "yesterday",
            DateFilter::Last7Days => "last_7_days",
            DateFilter::Last30Days => "last_30_days",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            DateFilter::LastHour => "Last hour",
            DateFilter::Today => "Today",
            DateFilter::Yesterday => "Yesterday",
            DateFilter::Last7Days => "Last 7 days",
            DateFilter::Last30Days => "Last 30 days",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "last_hour" | "last hour" | "past hour" | "1h" | "hour" => Some(DateFilter::LastHour),
            "today" | "24h" => Some(DateFilter::Today),
            "yesterday" => Some(DateFilter::Yesterday),
            "last_7_days" | "last 7 days" | "last week" | "this week" | "week" | "7d" => {
                Some(DateFilter::Last7Days)
            }
            "last_30_days" | "last 30 days" | "last month" | "this month" | "month" | "30d" => {
                Some(DateFilter::Last30Days)
            }
            _ => None,
        }
    }

    /// Natural-language phrases that surface this preset in inline suggestions.
    pub fn aliases(self) -> &'static [&'static str] {
        match self {
            DateFilter::LastHour => &["last hour", "past hour", "recent", "1h", "hour"],
            DateFilter::Today => &["today", "24h"],
            DateFilter::Yesterday => &["yesterday"],
            DateFilter::Last7Days => &["last 7 days", "last week", "this week", "week", "7 days", "7d"],
            DateFilter::Last30Days => &["last 30 days", "last month", "this month", "month", "30 days", "30d"],
        }
    }

    /// Inclusive lower bound and optional exclusive upper bound `(min, max_excl)` in Unix seconds.
    pub fn bounds(self, now: u64) -> (u64, Option<u64>) {
        const HOUR: u64 = 3_600;
        const DAY: u64 = 86_400;
        match self {
            DateFilter::LastHour => (now.saturating_sub(HOUR), None),
            DateFilter::Today => (now.saturating_sub(DAY), None),
            DateFilter::Yesterday => (now.saturating_sub(2 * DAY), Some(now.saturating_sub(DAY))),
            DateFilter::Last7Days => (now.saturating_sub(7 * DAY), None),
            DateFilter::Last30Days => (now.saturating_sub(30 * DAY), None),
        }
    }

    pub fn matches_timestamp(self, created_at: u64, now: u64) -> bool {
        let (min, max_excl) = self.bounds(now);
        created_at >= min && max_excl.is_none_or(|max| created_at < max)
    }
}

/// One active filter chip inside the search bar.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "facet", content = "value", rename_all = "snake_case")]
pub enum SearchToken {
    Kind(TypeFilter),
    App(String),
    Date(DateFilter),
    Domain(String),
    Device(String),
}

impl SearchToken {
    pub fn facet_kind(&self) -> &'static str {
        match self {
            SearchToken::Kind(_) => "type",
            SearchToken::App(_) => "app",
            SearchToken::Date(_) => "date",
            SearchToken::Domain(_) => "domain",
            SearchToken::Device(_) => "device",
        }
    }

    pub fn category_label(&self) -> &'static str {
        match self {
            SearchToken::Kind(_) => "Type",
            SearchToken::App(_) => "App",
            SearchToken::Date(_) => "Date",
            SearchToken::Domain(_) => "Site",
            SearchToken::Device(_) => "Device",
        }
    }

    pub fn icon_kind(&self) -> &'static str {
        match self {
            SearchToken::Kind(tf) => type_icon_kind(*tf),
            SearchToken::App(_) => "app",
            SearchToken::Date(_) => "date",
            SearchToken::Domain(_) => "domain",
            SearchToken::Device(_) => "device",
        }
    }

    pub fn label(&self) -> String {
        match self {
            SearchToken::Kind(tf) => tf.label().to_owned(),
            SearchToken::App(name) => name.clone(),
            SearchToken::Date(d) => d.label().to_owned(),
            SearchToken::Domain(host) => host.clone(),
            SearchToken::Device(dev) => {
                if dev.eq_ignore_ascii_case(crate::Origin::THIS_PC) {
                    "This PC".to_owned()
                } else {
                    dev.clone()
                }
            }
        }
    }

    /// Stable serialized token id for UI callbacks (e.g. `"type:link"`, `"app:Firefox"`).
    pub fn chip_id(&self) -> String {
        match self {
            SearchToken::Kind(tf) => format!("type:{}", tf.as_str()),
            SearchToken::App(name) => format!("app:{name}"),
            SearchToken::Date(d) => format!("date:{}", d.as_str()),
            SearchToken::Domain(host) => format!("domain:{host}"),
            SearchToken::Device(dev) => format!("device:{dev}"),
        }
    }

    pub fn from_chip_id(id: &str) -> Option<Self> {
        let (prefix, rest) = id.split_once(':')?;
        match prefix {
            "type" => TypeFilter::parse(rest).map(SearchToken::Kind),
            "app" if !rest.is_empty() => Some(SearchToken::App(rest.to_owned())),
            "date" => DateFilter::parse(rest).map(SearchToken::Date),
            "domain" if !rest.is_empty() => Some(SearchToken::Domain(rest.to_ascii_lowercase())),
            "device" if !rest.is_empty() => Some(SearchToken::Device(rest.to_owned())),
            _ => None,
        }
    }
}

pub fn type_icon_kind(tf: TypeFilter) -> &'static str {
    match tf {
        TypeFilter::Text => "type-text",
        TypeFilter::Code => "type-code",
        TypeFilter::Link => "type-link",
        TypeFilter::Image => "type-image",
        TypeFilter::Video => "type-video",
        TypeFilter::File => "type-file",
        TypeFilter::Color => "type-color",
    }
}

/// Natural-language aliases for each [`TypeFilter`] so users never have to type `type:`.
pub fn type_filter_aliases(tf: TypeFilter) -> &'static [&'static str] {
    match tf {
        TypeFilter::Link => &["links", "link", "url", "urls", "web", "website", "http", "https"],
        TypeFilter::Image => &[
            "images", "image", "img", "photo", "photos", "pic", "picture", "screenshot", "png",
            "jpg", "svg",
        ],
        TypeFilter::Video => &["videos", "video", "vid", "movie", "clip", "mp4", "recording"],
        TypeFilter::File => &["files", "file", "doc", "document", "pdf", "attachment", "zip"],
        TypeFilter::Text => &["text", "txt", "plain", "note", "notes"],
        TypeFilter::Code => &["code", "snippet", "script", "json", "sql", "html", "css"],
        TypeFilter::Color => &["colors", "color", "colour", "colours", "hex", "swatch", "rgb"],
    }
}

/// Extract a normalized lowercase domain host from an `http://` or `https://` URL (stripping
/// `www.` and any port/path/query/fragment).
pub fn extract_url_host(url: &str) -> Option<String> {
    let trimmed = url.trim();
    let bytes = trimmed.as_bytes();
    let rest = if bytes.get(..8).is_some_and(|b| b.eq_ignore_ascii_case(b"https://")) {
        &trimmed[8..]
    } else if bytes.get(..7).is_some_and(|b| b.eq_ignore_ascii_case(b"http://")) {
        &trimmed[7..]
    } else {
        return None;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host_port = authority.rsplit('@').next().unwrap_or("");
    let raw_host = if host_port.starts_with('[') {
        host_port.split(']').next().unwrap_or("").trim_start_matches('[')
    } else {
        host_port.split(':').next().unwrap_or("")
    };
    let lower = raw_host.trim().to_ascii_lowercase();
    let host = lower.strip_prefix("www.").unwrap_or(&lower);
    if host.is_empty() || !host.bytes().any(|b| b.is_ascii_alphanumeric()) {
        return None;
    }
    Some(host.to_owned())
}

/// True if `url`'s normalized host equals `domain` or is a subdomain of `domain`.
pub fn url_matches_domain(url: &str, domain: &str) -> bool {
    let Some(host) = extract_url_host(url) else {
        return false;
    };
    let target = domain.trim().to_ascii_lowercase();
    let target = target.strip_prefix("www.").unwrap_or(&target);
    if target.is_empty() {
        return false;
    }
    host == target
        || (host.len() > target.len()
            && host.ends_with(target)
            && host.as_bytes()[host.len() - target.len() - 1] == b'.')
}

/// Split a free-text search query into lowercase AND terms, preserving `"quoted phrases"`.
pub fn parse_search_terms(raw: &str) -> Vec<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let mut terms: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
    for ch in trimmed.chars() {
        if ch == '"' {
            if in_quotes {
                push_unique_lower(&mut terms, &current);
                current.clear();
                in_quotes = false;
            } else {
                if !current.is_empty() {
                    push_unique_lower(&mut terms, &current);
                    current.clear();
                }
                in_quotes = true;
            }
        } else if ch.is_whitespace() && !in_quotes {
            if !current.is_empty() {
                push_unique_lower(&mut terms, &current);
                current.clear();
            }
        } else {
            current.push(ch);
        }
    }
    if !current.is_empty() {
        push_unique_lower(&mut terms, &current);
    }
    terms
}

fn push_unique_lower(out: &mut Vec<String>, s: &str) {
    let norm = s.trim().to_lowercase();
    if !norm.is_empty() && !out.iter().any(|existing| existing == &norm) {
        out.push(norm);
    }
}

/// Allowed Damerau-Levenshtein edit distance for a query word of `char_len` characters.
pub fn fuzzy_max_edits(char_len: usize) -> usize {
    if char_len < 4 {
        0
    } else if char_len <= 6 {
        1
    } else {
        2
    }
}

/// Stack-allocated bounded Optimal String Alignment (Damerau-Levenshtein) distance check.
/// Returns `true` when `a` and `b` are within `max_dist` edits (insert, delete, substitute,
/// or adjacent transposition). Zero heap allocation for strings up to 63 chars.
pub fn damerau_levenshtein_within(a: &str, b: &str, max_dist: usize) -> bool {
    if max_dist == 0 {
        return a == b;
    }
    let a_chars: Vec<char> = a.chars().take(63).collect();
    let b_chars: Vec<char> = b.chars().take(63).collect();
    let m = a_chars.len();
    let n = b_chars.len();
    if m.abs_diff(n) > max_dist {
        return false;
    }
    if m == 0 || n == 0 {
        return m.max(n) <= max_dist;
    }

    let mut prev2 = [0usize; 64];
    let mut prev1 = [0usize; 64];
    let mut curr = [0usize; 64];
    for j in 0..=n {
        prev1[j] = j;
    }

    for i in 1..=m {
        curr[0] = i;
        let mut row_min = i;
        for j in 1..=n {
            let cost = usize::from(a_chars[i - 1] != b_chars[j - 1]);
            let mut best = (prev1[j] + 1)
                .min(curr[j - 1] + 1)
                .min(prev1[j - 1] + cost);
            if i > 1
                && j > 1
                && a_chars[i - 1] == b_chars[j - 2]
                && a_chars[i - 2] == b_chars[j - 1]
            {
                best = best.min(prev2[j - 2] + 1);
            }
            curr[j] = best;
            if best < row_min {
                row_min = best;
            }
        }
        if row_min > max_dist {
            return false;
        }
        prev2[..=n].copy_from_slice(&prev1[..=n]);
        prev1[..=n].copy_from_slice(&curr[..=n]);
    }
    prev1[n] <= max_dist
}

/// True if `term` (lowercased) matches `haystack_lower` either as an exact substring or via
/// bounded Damerau-Levenshtein edit distance against any alphanumeric word token (or word prefix).
pub fn fuzzy_term_matches(term: &str, haystack_lower: &str) -> bool {
    if term.is_empty() || haystack_lower.contains(term) {
        return true;
    }
    let term_len = term.chars().count();
    let max_dist = fuzzy_max_edits(term_len);
    if max_dist == 0 {
        return false;
    }
    for word in haystack_lower.split(|c: char| !c.is_alphanumeric()) {
        if word.is_empty() {
            continue;
        }
        let wlen = word.chars().count();
        if wlen + max_dist < term_len {
            continue;
        }
        if wlen <= term_len + max_dist {
            if damerau_levenshtein_within(term, word, max_dist) {
                return true;
            }
        } else {
            // Check prefix of longer word (e.g. "prcing" matching "pricingplan").
            let prefix_end = word
                .char_indices()
                .nth(term_len)
                .map(|(i, _)| i)
                .unwrap_or(word.len());
            if damerau_levenshtein_within(term, &word[..prefix_end], max_dist) {
                return true;
            }
            if max_dist >= 1 {
                let prefix_plus = word
                    .char_indices()
                    .nth(term_len + 1)
                    .map(|(i, _)| i)
                    .unwrap_or(word.len());
                if damerau_levenshtein_within(term, &word[..prefix_plus], max_dist) {
                    return true;
                }
            }
        }
    }
    false
}

/// True if every term in `terms` matches `haystack_lower` (exact substring or typo fallback).
pub fn fuzzy_terms_match(terms: &[String], haystack_lower: &str) -> bool {
    terms.iter().all(|t| fuzzy_term_matches(t, haystack_lower))
}

/// True if `terms` contains at least one word eligible for typo-tolerant fallback (len >= 4).
pub fn has_fuzzy_eligible_term(terms: &[String]) -> bool {
    terms.iter().any(|t| fuzzy_max_edits(t.chars().count()) > 0)
}

/// Deterministic relevance + recency + usage score for free-text search results (no ML/embeddings).
#[allow(clippy::too_many_arguments)]
pub fn text_search_rank(
    raw_query: &str,
    terms: &[String],
    custom_title: Option<&str>,
    link_title: Option<&str>,
    app_name: Option<&str>,
    file_name: Option<&str>,
    url: Option<&str>,
    primary_text: Option<&str>,
    exact_match: bool,
    created_at: u64,
    last_used_at: Option<u64>,
    now: u64,
) -> f32 {
    let q = raw_query.trim().to_lowercase();
    let domain = url.and_then(extract_url_host);

    let field_score = |field: Option<&str>| -> f32 {
        let Some(f) = field else { return 0.0 };
        let fl = f.trim().to_lowercase();
        if fl.is_empty() {
            return 0.0;
        }
        if fl == q {
            return 1.0;
        }
        if fl.starts_with(&q) {
            return 0.92;
        }
        if !terms.is_empty() && terms.iter().all(|t| fl.contains(t.as_str())) {
            // Word-boundary prefix in title/app/domain scores higher than mid-word substring.
            let all_word_prefix = terms.iter().all(|t| {
                fl.split(|c: char| !c.is_alphanumeric())
                    .any(|w| w.starts_with(t.as_str()))
            });
            return if all_word_prefix { 0.86 } else { 0.80 };
        }
        0.0
    };

    let mut relevance = field_score(custom_title)
        .max(field_score(link_title))
        .max(field_score(app_name))
        .max(field_score(file_name))
        .max(field_score(domain.as_deref()));

    if relevance == 0.0 {
        if let Some(body) = primary_text {
            let bl = body.to_lowercase();
            if bl == q {
                relevance = 0.90;
            } else if bl.starts_with(&q) {
                relevance = 0.78;
            } else if !q.is_empty() && bl.contains(&q) {
                relevance = 0.72;
            } else if exact_match {
                relevance = 0.60;
            } else {
                relevance = 0.42;
            }
        } else {
            relevance = if exact_match { 0.58 } else { 0.40 };
        }
    }

    let used = last_used_at.map_or(0.0, |t| 1.0 / (1.0 + now.saturating_sub(t) as f32 / 86_400.0));
    let added = 1.0 / (1.0 + now.saturating_sub(created_at) as f32 / 259_200.0);
    0.62 * relevance + 0.22 * used + 0.16 * added
}

/// Available facet values (with item counts) within the currently narrowed slice.
/// Used to drive progressive, zero-dead-end suggestions.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SearchFacets {
    pub types: Vec<(TypeFilter, usize)>,
    pub apps: Vec<(String, usize)>,
    pub domains: Vec<(String, usize)>,
    pub devices: Vec<(String, usize)>,
    pub dates: Vec<(DateFilter, usize)>,
}

impl SearchFacets {
    /// Reference computation over a slice of items matching the current structured filter
    /// (excluding free-text search).
    pub fn compute<'a>(items: impl IntoIterator<Item = &'a Item>, now: u64) -> Self {
        let mut type_counts: [usize; 7] = [0; 7];
        let mut app_counts: HashMap<String, (String, usize, u64)> = HashMap::new();
        let mut domain_counts: HashMap<String, (usize, u64)> = HashMap::new();
        let mut device_counts: HashMap<String, (String, usize, u64)> = HashMap::new();
        let mut date_counts: [usize; 5] = [0; 5];

        for it in items {
            for (idx, tf) in TypeFilter::ALL.iter().enumerate() {
                if tf.matches(it) {
                    type_counts[idx] += 1;
                }
            }
            for (idx, df) in DateFilter::ALL.iter().enumerate() {
                if df.matches_timestamp(it.created_at, now) {
                    date_counts[idx] += 1;
                }
            }
            if it.secret_concealed {
                continue;
            }
            if let Some(app) = &it.origin.app {
                let name = app.name.trim();
                if !name.is_empty() && !name.eq_ignore_ascii_case("Clipboard") {
                    let key = name.to_lowercase();
                    let entry = app_counts
                        .entry(key)
                        .or_insert_with(|| (name.to_owned(), 0, it.created_at));
                    entry.1 += 1;
                    entry.2 = entry.2.max(it.created_at);
                }
            }
            if it.kind == Kind::Link {
                if let Payload::Url(url) = &it.payload {
                    if let Some(host) = extract_url_host(url) {
                        let entry = domain_counts.entry(host).or_insert((0, it.created_at));
                        entry.0 += 1;
                        entry.1 = entry.1.max(it.created_at);
                    }
                }
            }
            let dev = it.origin.device.trim();
            if !dev.is_empty() {
                let key = dev.to_lowercase();
                let entry = device_counts
                    .entry(key)
                    .or_insert_with(|| (dev.to_owned(), 0, it.created_at));
                entry.1 += 1;
                entry.2 = entry.2.max(it.created_at);
            }
        }

        let types = TypeFilter::ALL
            .into_iter()
            .enumerate()
            .filter_map(|(i, tf)| (type_counts[i] > 0).then_some((tf, type_counts[i])))
            .collect();

        let mut apps: Vec<(String, usize, u64)> = app_counts.into_values().collect();
        apps.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| b.2.cmp(&a.2)).then_with(|| a.0.cmp(&b.0)));

        let mut domains: Vec<(String, usize, u64)> = domain_counts
            .into_iter()
            .map(|(host, (cnt, ts))| (host, cnt, ts))
            .collect();
        domains.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| b.2.cmp(&a.2)).then_with(|| a.0.cmp(&b.0)));

        // Only surface Device facets when at least one non-PC device is present.
        let has_peer_device = device_counts
            .values()
            .any(|(d, _, _)| !d.eq_ignore_ascii_case(crate::Origin::THIS_PC));
        let mut devices: Vec<(String, usize, u64)> = if has_peer_device {
            device_counts.into_values().collect()
        } else {
            Vec::new()
        };
        devices.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| b.2.cmp(&a.2)).then_with(|| a.0.cmp(&b.0)));

        let dates = DateFilter::ALL
            .into_iter()
            .enumerate()
            .filter_map(|(i, df)| (date_counts[i] > 0).then_some((df, date_counts[i])))
            .collect();

        Self {
            types,
            apps: apps.into_iter().map(|(n, c, _)| (n, c)).collect(),
            domains: domains.into_iter().map(|(h, c, _)| (h, c)).collect(),
            devices: devices.into_iter().map(|(d, c, _)| (d, c)).collect(),
            dates,
        }
    }
}

/// What happens when the user selects a suggestion in the inline Power Search dropdown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SearchSuggestionAction {
    AddToken(SearchToken),
    JumpCategory { id: CategoryId, name: String },
}

/// One row in the inline Power Search suggestion dropdown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchSuggestion {
    pub action: SearchSuggestionAction,
    pub label: String,
    pub category_label: &'static str,
    pub icon_kind: &'static str,
    pub count: usize,
    pub score: u32,
}

impl SearchSuggestion {
    pub fn action_id(&self) -> String {
        match &self.action {
            SearchSuggestionAction::AddToken(tok) => tok.chip_id(),
            SearchSuggestionAction::JumpCategory { id, .. } => format!("cat:{}", id.0),
        }
    }
}

/// Score how well `draft_lower` matches `candidate` (primary label) or any `aliases`.
/// Returns `None` if there is no match.
fn match_suggestion_score(draft_lower: &str, candidate: &str, aliases: &[&str]) -> Option<u32> {
    let cand_lower = candidate.to_lowercase();
    if cand_lower == draft_lower {
        return Some(1000);
    }
    if aliases.iter().any(|a| *a == draft_lower) {
        return Some(960);
    }
    if cand_lower.starts_with(draft_lower) {
        return Some(860);
    }
    // Word-start prefix inside multi-word names (e.g. "code" -> "VS Code", "week" -> "Last 7 days").
    if cand_lower
        .split(|c: char| !c.is_alphanumeric())
        .any(|w| w.starts_with(draft_lower))
    {
        return Some(800);
    }
    if aliases.iter().any(|a| a.starts_with(draft_lower)) {
        return Some(780);
    }
    if draft_lower.chars().count() >= 2 {
        if cand_lower.contains(draft_lower) {
            return Some(620);
        }
        if aliases.iter().any(|a| a.contains(draft_lower)) {
            return Some(560);
        }
    }
    let max_edits = fuzzy_max_edits(draft_lower.chars().count());
    if max_edits > 0 {
        if damerau_levenshtein_within(draft_lower, &cand_lower, max_edits)
            || cand_lower
                .split(|c: char| !c.is_alphanumeric())
                .any(|w| damerau_levenshtein_within(draft_lower, w, max_edits))
            || aliases
                .iter()
                .any(|a| damerau_levenshtein_within(draft_lower, a, max_edits))
        {
            return Some(460);
        }
    }
    None
}

/// Produce up to `max_results` ranked, context-aware suggestions for the inline Power Search
/// dropdown. Never suggests a facet dimension that is already active in `active_tokens`, and
/// never suggests a filter with 0 matching items.
pub fn suggest_search_filters(
    draft: &str,
    active_tokens: &[SearchToken],
    facets: &SearchFacets,
    categories: &[Category],
    active_category: Option<&CategoryId>,
    max_results: usize,
) -> Vec<SearchSuggestion> {
    if max_results == 0 {
        return Vec::new();
    }
    let has_kind = active_tokens.iter().any(|t| matches!(t, SearchToken::Kind(_)));
    let has_app = active_tokens.iter().any(|t| matches!(t, SearchToken::App(_)));
    let has_date = active_tokens.iter().any(|t| matches!(t, SearchToken::Date(_)));
    let has_domain = active_tokens.iter().any(|t| matches!(t, SearchToken::Domain(_)));
    let has_device = active_tokens.iter().any(|t| matches!(t, SearchToken::Device(_)));
    let link_active = active_tokens
        .iter()
        .any(|t| matches!(t, SearchToken::Kind(TypeFilter::Link)));

    let draft_lower = draft.trim().to_lowercase();
    if draft_lower.is_empty() {
        return contextual_empty_suggestions(
            active_tokens,
            facets,
            has_kind,
            has_app,
            has_date,
            has_domain,
            link_active,
            max_results,
        );
    }

    let mut out: Vec<SearchSuggestion> = Vec::new();

    if !has_kind {
        for &(tf, count) in &facets.types {
            if let Some(base) = match_suggestion_score(&draft_lower, tf.label(), type_filter_aliases(tf)) {
                out.push(SearchSuggestion {
                    action: SearchSuggestionAction::AddToken(SearchToken::Kind(tf)),
                    label: tf.label().to_owned(),
                    category_label: "Type",
                    icon_kind: type_icon_kind(tf),
                    count,
                    score: base + 30,
                });
            }
        }
    }

    if !has_app {
        for (app, count) in &facets.apps {
            if let Some(base) = match_suggestion_score(&draft_lower, app, &[]) {
                let boost = if has_kind { 35 } else { 20 };
                out.push(SearchSuggestion {
                    action: SearchSuggestionAction::AddToken(SearchToken::App(app.clone())),
                    label: app.clone(),
                    category_label: "App",
                    icon_kind: "app",
                    count: *count,
                    score: base + boost,
                });
            }
        }
    }

    if !has_date {
        for &(df, count) in &facets.dates {
            if let Some(base) = match_suggestion_score(&draft_lower, df.label(), df.aliases()) {
                out.push(SearchSuggestion {
                    action: SearchSuggestionAction::AddToken(SearchToken::Date(df)),
                    label: df.label().to_owned(),
                    category_label: "Date",
                    icon_kind: "date",
                    count,
                    score: base + 15,
                });
            }
        }
    }

    if !has_domain {
        // Suggest domains whenever links exist; boost strongly when [Links] is already active.
        for (host, count) in &facets.domains {
            let root_name = host.split('.').next().unwrap_or(host);
            let aliases = [root_name];
            if let Some(base) = match_suggestion_score(&draft_lower, host, &aliases) {
                let boost = if link_active { 25 } else { 5 };
                out.push(SearchSuggestion {
                    action: SearchSuggestionAction::AddToken(SearchToken::Domain(host.clone())),
                    label: host.clone(),
                    category_label: "Site",
                    icon_kind: "domain",
                    count: *count,
                    score: base + boost,
                });
            }
        }
    }

    if !has_device {
        for (dev, count) in &facets.devices {
            let display = if dev.eq_ignore_ascii_case(crate::Origin::THIS_PC) {
                "This PC"
            } else {
                dev.as_str()
            };
            if let Some(base) = match_suggestion_score(&draft_lower, display, &[dev.as_str()]) {
                out.push(SearchSuggestion {
                    action: SearchSuggestionAction::AddToken(SearchToken::Device(dev.clone())),
                    label: display.to_owned(),
                    category_label: "Device",
                    icon_kind: "device",
                    count: *count,
                    score: base + 10,
                });
            }
        }
    }

    // Collection jump suggestions (when no filter tokens are stacked yet, or matching a collection).
    if active_tokens.is_empty() {
        for cat in categories {
            if active_category.is_some_and(|ac| ac == &cat.id) {
                continue;
            }
            if let Some(base) = match_suggestion_score(&draft_lower, &cat.name, &[]) {
                if base >= 780 {
                    out.push(SearchSuggestion {
                        action: SearchSuggestionAction::JumpCategory {
                            id: cat.id.clone(),
                            name: cat.name.clone(),
                        },
                        label: cat.name.clone(),
                        category_label: "Collection",
                        icon_kind: "collection",
                        count: 0,
                        score: base + 18,
                    });
                }
            }
        }
    }

    out.sort_by(|a, b| {
        b.score
            .cmp(&a.score)
            .then_with(|| b.count.cmp(&a.count))
            .then_with(|| a.label.cmp(&b.label))
    });
    out.truncate(max_results);
    out
}

#[allow(clippy::too_many_arguments)]
fn contextual_empty_suggestions(
    active_tokens: &[SearchToken],
    facets: &SearchFacets,
    has_kind: bool,
    has_app: bool,
    has_date: bool,
    has_domain: bool,
    link_active: bool,
    max_results: usize,
) -> Vec<SearchSuggestion> {
    let mut out: Vec<SearchSuggestion> = Vec::with_capacity(max_results);
    let mut push = |s: SearchSuggestion| {
        if out.len() < max_results {
            out.push(s);
        }
    };

    if active_tokens.is_empty() {
        // Fresh search: offer top 2 Types, top 2 Apps, and Today (or first present Date).
        for &(tf, count) in facets.types.iter().take(2) {
            push(SearchSuggestion {
                action: SearchSuggestionAction::AddToken(SearchToken::Kind(tf)),
                label: tf.label().to_owned(),
                category_label: "Type",
                icon_kind: type_icon_kind(tf),
                count,
                score: 500,
            });
        }
        for (app, count) in facets.apps.iter().take(2) {
            push(SearchSuggestion {
                action: SearchSuggestionAction::AddToken(SearchToken::App(app.clone())),
                label: app.clone(),
                category_label: "App",
                icon_kind: "app",
                count: *count,
                score: 400,
            });
        }
        if let Some(&(df, count)) = facets.dates.first() {
            push(SearchSuggestion {
                action: SearchSuggestionAction::AddToken(SearchToken::Date(df)),
                label: df.label().to_owned(),
                category_label: "Date",
                icon_kind: "date",
                count,
                score: 300,
            });
        }
        return out;
    }

    // Progressive narrowing after a chip is selected:
    if !has_app {
        let take_apps = if link_active && !has_domain && !facets.domains.is_empty() {
            2
        } else {
            3
        };
        for (app, count) in facets.apps.iter().take(take_apps) {
            push(SearchSuggestion {
                action: SearchSuggestionAction::AddToken(SearchToken::App(app.clone())),
                label: app.clone(),
                category_label: "App",
                icon_kind: "app",
                count: *count,
                score: 500,
            });
        }
    }
    if link_active && !has_domain {
        for (host, count) in facets.domains.iter().take(2) {
            push(SearchSuggestion {
                action: SearchSuggestionAction::AddToken(SearchToken::Domain(host.clone())),
                label: host.clone(),
                category_label: "Site",
                icon_kind: "domain",
                count: *count,
                score: 450,
            });
        }
    }
    if !has_kind {
        for &(tf, count) in facets.types.iter().take(3) {
            push(SearchSuggestion {
                action: SearchSuggestionAction::AddToken(SearchToken::Kind(tf)),
                label: tf.label().to_owned(),
                category_label: "Type",
                icon_kind: type_icon_kind(tf),
                count,
                score: 420,
            });
        }
    }
    if !has_date {
        for &(df, count) in facets.dates.iter().take(2) {
            push(SearchSuggestion {
                action: SearchSuggestionAction::AddToken(SearchToken::Date(df)),
                label: df.label().to_owned(),
                category_label: "Date",
                icon_kind: "date",
                count,
                score: 350,
            });
        }
    }
    out
}

/// Apply a list of active [`SearchToken`]s onto a [`LibraryFilter`].
pub fn apply_tokens_to_filter(filter: &mut LibraryFilter, tokens: &[SearchToken]) {
    for tok in tokens {
        match tok {
            SearchToken::Kind(tf) => filter.kind = Some(*tf),
            SearchToken::App(app) => filter.app = Some(app.clone()),
            SearchToken::Date(df) => filter.date = Some(*df),
            SearchToken::Domain(host) => filter.domain = Some(host.clone()),
            SearchToken::Device(dev) => filter.device = Some(dev.clone()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{ItemId, Lane, LinkMeta, NewItem, Origin, SourceApp};

    const NOW: u64 = 1_800_000_000;

    fn make_link(id: &str, url: &str, app: &str, created_at: u64) -> Item {
        let mut it = Item::from_new(
            ItemId(id.into()),
            NewItem::from_text(
                Lane::Clipboard,
                url,
                Origin::pc(Some(SourceApp {
                    name: app.into(),
                    key: None,
                    icon_png: None,
                })),
                created_at,
            ),
        );
        it.link_meta = Some(LinkMeta {
            title: Some("Example Page".into()),
            description: Some("Pricing and documentation".into()),
            ..Default::default()
        });
        it
    }

    #[test]
    fn url_host_extraction_and_subdomain_matching() {
        assert_eq!(
            extract_url_host("https://www.GitHub.com:443/rust-lang/rust?tab=1"),
            Some("github.com".into())
        );
        assert!(url_matches_domain("https://docs.github.com/en", "github.com"));
        assert!(url_matches_domain("https://www.github.com/a", "github.com"));
        assert!(!url_matches_domain("https://notgithub.com/a", "github.com"));
    }

    #[test]
    fn parse_terms_handles_multiword_and_quotes() {
        assert_eq!(parse_search_terms("  Rust   docs  "), vec!["rust", "docs"]);
        assert_eq!(
            parse_search_terms("\"exact phrase\" firefox"),
            vec!["exact phrase", "firefox"]
        );
        assert_eq!(parse_search_terms("foo FOO"), vec!["foo"]);
    }

    #[test]
    fn damerau_levenshtein_and_fuzzy_matching() {
        assert!(damerau_levenshtein_within("lnik", "link", 1));
        assert!(damerau_levenshtein_within("firefx", "firefox", 1));
        assert!(damerau_levenshtein_within("githb", "github", 1));
        assert!(!damerau_levenshtein_within("abcd", "wxyz", 1));
        assert!(fuzzy_term_matches("firefx", "copied from firefox browser"));
        assert!(fuzzy_term_matches("prcing", "stripe pricing_table"));
        assert!(!fuzzy_term_matches("xyz", "abc def"));
    }

    #[test]
    fn progressive_facets_and_zero_syntax_suggestions() {
        let items = vec![
            make_link("1", "https://github.com/cloudwind/app", "Firefox", NOW - 600),
            make_link("2", "https://figma.com/file/abc", "Chrome", NOW - 100_000),
            Item::from_new(
                ItemId("3".into()),
                NewItem::from_text(
                    Lane::Clipboard,
                    "meeting notes",
                    Origin::pc(Some(SourceApp {
                        name: "Notion".into(),
                        key: None,
                        icon_png: None,
                    })),
                    NOW - 300,
                ),
            ),
        ];

        // 1. Typing "lin" (no `type:`!) surfaces Links.
        let all_facets = SearchFacets::compute(items.iter(), NOW);
        let sug = suggest_search_filters("lin", &[], &all_facets, &[], None, 5);
        assert_eq!(sug[0].action, SearchSuggestionAction::AddToken(SearchToken::Kind(TypeFilter::Link)));
        assert_eq!(sug[0].count, 2);

        // 2. Typo "lnik" STILL surfaces Links!
        let typo_sug = suggest_search_filters("lnik", &[], &all_facets, &[], None, 5);
        assert_eq!(
            typo_sug[0].action,
            SearchSuggestionAction::AddToken(SearchToken::Kind(TypeFilter::Link))
        );

        // 3. Progressive narrowing: once [Links] is active, facets only see items 1 & 2 (NOT Notion).
        let link_facets = SearchFacets::compute(items.iter().filter(|i| TypeFilter::Link.matches(i)), NOW);
        let tokens = vec![SearchToken::Kind(TypeFilter::Link)];
        let next = suggest_search_filters("", &tokens, &link_facets, &[], None, 5);
        assert!(next.iter().any(|s| s.label == "Firefox"));
        assert!(next.iter().any(|s| s.label == "Chrome"));
        assert!(next.iter().all(|s| s.label != "Notion"), "Notion has no links: {next:?}");
        assert!(next.iter().all(|s| s.category_label != "Type"), "Type already active");

        // 4. Typing "git" after [Links] suggests domain github.com!
        let dom = suggest_search_filters("git", &tokens, &link_facets, &[], None, 5);
        assert_eq!(
            dom[0].action,
            SearchSuggestionAction::AddToken(SearchToken::Domain("github.com".into()))
        );
    }
}
