//! Cloudwind shelf core: the UI-agnostic, OS-agnostic heart of the shelf.
//!
//! This crate holds the contracts every other shelf work package codes against
//! (see `docs/SHELF_PLAN.md`, section 4.2):
//!
//! - the item model ([`Item`], [`Kind`], [`Lane`], [`Payload`], [`Category`], ...),
//! - the [`ItemStore`] trait (implemented by the SQLite store in WP-F and by [`fake::FakeStore`]),
//! - the [`ShelfApi`] trait (what the UI needs from the agent),
//! - pure helpers: [`detect_kind`], [`normalize_hex`], retention math ([`items_to_expire`]) and
//!   de-duplication ([`is_duplicate`]).
//!
//! Errors: the crate uses its own small [`ShelfError`] enum (via `thiserror`) and the alias
//! [`Result`]. `ShelfError::Other` wraps an `anyhow::Error`, so implementations in the agent can
//! use `?` on `anyhow` results, and callers can `?` a `ShelfError` into `anyhow::Result`.
//!
//! Time is always Unix seconds (`u64`), matching `cloudwind-agent`'s `drops.rs`.

mod api;
pub mod capture;
mod dedupe;
mod error;
mod health;
mod kind;
mod library;
mod model;
mod multi_copy;
pub mod paste_stack;
pub mod protected;
mod retention;
pub mod search;
pub mod secrets;
mod store;
pub mod transforms;

#[cfg(any(test, feature = "fake"))]
pub mod fake;
#[cfg(feature = "linkmeta")]
pub mod linkmeta;
mod pictures;
pub use pictures::locked_picture;
#[cfg(feature = "sqlite")]
pub mod sqlite;
#[cfg(feature = "sqlite")]
pub mod vault;
#[cfg(feature = "thumbnails")]
pub mod thumbs;

pub use api::{
    clamp_hover_open_delay_ms, CardSize, CollectionLock, CollectionShortcuts, Device, DeviceId, DeviceSyncSettings,
    DeviceType, DownloadState, FileDownload, SendHandle, SendProgress, SendState, ShelfApi,
    ShelfAppearance, ShelfEdge, ShelfSettings, ShelfSize, ShelfStyle, ShortcutAction, ShortcutKind,
    DEFAULT_CAPTURE_HOTKEY, DEFAULT_HOTKEY, DEFAULT_HOVER_OPEN_DELAY_MS,
    DEFAULT_PASTE_STACK_HOTKEY, DEFAULT_SCREENSHOT_HOTKEY, MAX_HOVER_OPEN_DELAY_MS,
    MIN_HOVER_OPEN_DELAY_MS, PORTAL_CAPTURE_SLOTS,
};
pub use capture::{
    default_blocklist, effective_blocklist, execute_capture, html_to_plain_text, plan_capture,
    CaptureDecision, CaptureFile, CaptureImage, CaptureInput, CaptureItemResult, CaptureOutcome,
    CapturePolicy, FileMode, OwnedFileWriter, PlannedItem, SkipReason, DEFAULT_BLOCKLIST,
    DEFAULT_COPY_FILES_UP_TO_BYTES, DEFAULT_MAX_IMAGE_BYTES, DEFAULT_MAX_RICH_FORMAT_BYTES,
    DEFAULT_MAX_TEXT_BYTES, DEFAULT_PAUSE_HOTKEY,
};
pub use dedupe::{dedupe_key, find_duplicate, is_duplicate, is_history_recopy, DEDUPE_WINDOW_SECS};
pub use error::{plain_message, Result, ShelfError, CANCELLED};
pub use health::{default_message as storage_health_message, StorageHealth, StorageHealthKind};
pub use kind::{
    detect_kind, extract_shared_url, kind_for_file, normalize_category_color, normalize_hex,
};
pub use library::{looks_like_code, LibraryFilter, LibraryPage, LibraryTab, TypeFilter};
pub use model::{
    Category, CategoryColorPreset, CategoryId, FileProvenance, Item, ItemId, Kind, Lane,
    LinkImageKind, LinkMeta, NewItem, Origin, Payload, RichFormats, SourceApp,
    CATEGORY_COLORS_MUTED, CATEGORY_COLORS_TONAL,
};
pub use multi_copy::{
    combine_for_clipboard, CombinedClip, MAX_MULTI_COPY_TEXT_BYTES, MULTI_COPY_SEPARATOR,
};
pub use paste_stack::{CollectPaste, PasteStack, ANY_APP_TARGET};
pub use protected::{
    ItemAction, ProtectedPayload, ProtectedType, ProtectionState, SecretSessions, ZeroizingBytes,
    SECRET_SESSION_WINDOW,
};
pub use retention::{
    clipboard_survivors, is_exempt, items_to_expire, quick_send_expires_at, RetentionPolicy,
    DEFAULT_CLIPBOARD_MAX_AGE_SECS, DEFAULT_CLIPBOARD_MAX_ITEMS, DEFAULT_QUICK_SEND_TTL_SECS,
    MIN_CLIPBOARD_MAX_AGE_SECS, MIN_CLIPBOARD_MAX_ITEMS,
};
pub use search::{
    apply_tokens_to_filter, damerau_levenshtein_within, extract_url_host, fuzzy_term_matches,
    fuzzy_terms_match, has_fuzzy_eligible_term, parse_search_terms, suggest_search_filters,
    text_search_rank, type_filter_aliases, type_icon_kind, url_matches_domain, DateFilter,
    SearchFacets, SearchSuggestion, SearchSuggestionAction, SearchToken,
};
pub use secrets::{detect_secret, SecretKind, SecretSealer, TestSealer};
pub use store::{Counts, EventWake, ItemStore, Query, ShelfEvent};
pub use transforms::TransformKind;

/// Current time as Unix seconds (saturating to 0 if the clock is before 1970).
pub fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}
