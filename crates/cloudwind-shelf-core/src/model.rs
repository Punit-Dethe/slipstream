//! The shelf item model.

use std::{fmt, path::PathBuf};

use serde::{Deserialize, Serialize};

use crate::kind::{detect_kind, kind_for_file, normalize_color};

/// What an item is. The card design and the drag-out format follow from this.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Image,
    Video,
    File,
    Text,
    Link,
    Color,
}

impl Kind {
    pub const ALL: [Kind; 6] = [
        Kind::Image,
        Kind::Video,
        Kind::File,
        Kind::Text,
        Kind::Link,
        Kind::Color,
    ];

    /// Kinds whose payload is a file on disk (dragged out as a file list).
    pub fn is_file_backed(self) -> bool {
        matches!(self, Kind::Image | Kind::Video | Kind::File)
    }

    /// File kinds whose card shows a picture made from the file. Any other file shows the glyph
    /// of its type, the same one on every system.
    pub fn has_picture(self) -> bool {
        matches!(self, Kind::Image | Kind::Video)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Image => "image",
            Kind::Video => "video",
            Kind::File => "file",
            Kind::Text => "text",
            Kind::Link => "link",
            Kind::Color => "color",
        }
    }
}

/// Which life cycle an item follows (see SHELF_PLAN 2.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Lane {
    /// Sent from the phone or another device. Expires by `expires_at` (the Quick Send TTL).
    QuickSend,
    /// Copied on this PC ("History"). Keeps the newest N items younger than the max age.
    Clipboard,
    /// In a locked collection. No list, count or search shows it (docs/LOCKED_COLLECTIONS.md).
    Locked,
}

impl Lane {
    pub fn as_str(self) -> &'static str {
        match self {
            Lane::QuickSend => "quick_send",
            Lane::Clipboard => "clipboard",
            Lane::Locked => "locked",
        }
    }
}

/// Opaque item identifier.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ItemId(pub String);

/// Whether the shelf controls a file's lifetime.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FileProvenance {
    Owned,
    Referenced,
}

/// Opaque category identifier.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct CategoryId(pub String);

macro_rules! string_id {
    ($t:ty) => {
        impl fmt::Display for $t {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }
        impl From<&str> for $t {
            fn from(s: &str) -> Self {
                Self(s.to_owned())
            }
        }
        impl From<String> for $t {
            fn from(s: String) -> Self {
                Self(s)
            }
        }
        impl $t {
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }
    };
}
string_id!(ItemId);
string_id!(CategoryId);

/// The content of an item.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "value", rename_all = "lowercase")]
pub enum Payload {
    /// A file on disk: [`Kind::Image`], [`Kind::Video`] or [`Kind::File`].
    File {
        path: PathBuf,
        name: String,
        size: u64,
        mime: String,
        /// Lowercase hex SHA-256 when known (used for de-duplication).
        sha256: Option<String>,
    },
    /// A shared file whose verified contents have yet to arrive.
    PendingFile {
        name: String,
        size: u64,
        mime: String,
        sha256: String,
    },
    /// [`Kind::Text`].
    Text(String),
    /// [`Kind::Link`].
    Url(String),
    /// [`Kind::Color`], normalised `#RRGGBB` or `#RRGGBBAA` (uppercase).
    Hex(String),
}

impl Payload {
    pub fn is_pending(&self) -> bool {
        matches!(self, Self::PendingFile { .. })
    }

    /// The string a text-like payload is dragged out / copied as. `None` for files.
    pub fn as_text(&self) -> Option<&str> {
        match self {
            Payload::Text(s) | Payload::Url(s) | Payload::Hex(s) => Some(s),
            Payload::File { .. } | Payload::PendingFile { .. } => None,
        }
    }

    /// File name for file payloads.
    pub fn file_name(&self) -> Option<&str> {
        match self {
            Payload::File { name, .. } | Payload::PendingFile { name, .. } => Some(name),
            _ => None,
        }
    }

    /// Size in bytes: the file size, or the UTF-8 length of text payloads.
    pub fn size(&self) -> u64 {
        match self {
            Payload::File { size, .. } | Payload::PendingFile { size, .. } => *size,
            Payload::Text(s) | Payload::Url(s) | Payload::Hex(s) => s.len() as u64,
        }
    }
}

/// The app an item was copied from (clipboard lane).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SourceApp {
    pub name: String,
    /// Stable normalized app identity (e.g. `exe:c:\...` or `aumid:...`).
    /// `None` for the neutral `"Clipboard"` fallback or legacy items without a stored key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// Small PNG icon (typically 32x32), if one was captured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_png: Option<std::sync::Arc<[u8]>>,
}

/// Where an item came from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Origin {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grain_dictation_id: Option<String>,
    /// `"pc"` for this machine, otherwise the peer's alias (e.g. `"Pixel 8"`).
    pub device: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub desktop_peer: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app: Option<SourceApp>,
}

impl Origin {
    pub const THIS_PC: &'static str = "pc";

    /// An item created on this PC, optionally from a known app.
    pub fn pc(app: Option<SourceApp>) -> Self {
        Self {
            grain_dictation_id: None,
            device: Self::THIS_PC.to_owned(),
            desktop_peer: false,
            app,
        }
    }

    pub fn is_local(&self) -> bool { !self.desktop_peer && self.device == Self::THIS_PC }

    /// An item received from a peer device.
    pub fn device(alias: impl Into<String>) -> Self {
        Self {
            grain_dictation_id: None,
            device: alias.into(),
            desktop_peer: false,
            app: None,
        }
    }
}

/// How a cached image should be displayed. Older link metadata defaults to Preview.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LinkImageKind {
    #[default]
    Preview,
    Favicon,
}

impl LinkImageKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Preview => "preview",
            Self::Favicon => "favicon",
        }
    }
}

/// Link preview data. Only present if the user opted in to link previews (WP-J).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct LinkMeta {
    pub title: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    /// Cached artwork or favicon on disk.
    pub image: Option<PathBuf>,
    #[serde(default)]
    pub image_kind: LinkImageKind,
    /// Optional cached favicon on disk when `image` is a preview thumbnail.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub favicon: Option<PathBuf>,
    /// When the metadata was fetched (Unix seconds).
    pub fetched_at: u64,
}

/// Lazy-loaded rich clipboard representations (HTML and/or RTF) for a single item.
///
/// Stored out-of-line in SQLite (`item_formats`) so card-list queries and UI models never carry
/// rich blobs in memory.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RichFormats {
    pub html: Option<Vec<u8>>,
    pub rtf: Option<Vec<u8>>,
}

impl RichFormats {
    pub fn is_empty(&self) -> bool {
        self.html.as_deref().is_none_or(<[u8]>::is_empty)
            && self.rtf.as_deref().is_none_or(<[u8]>::is_empty)
    }
}

/// A stored shelf item.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Item {
    pub id: ItemId,
    pub kind: Kind,
    pub lane: Lane,
    pub payload: Payload,
    pub origin: Origin,
    /// Unix seconds.
    pub created_at: u64,
    /// Unix seconds when this item was last copied/used from the shelf (for search ranking).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_used_at: Option<u64>,
    /// Unix seconds; `None` = permanent.
    pub expires_at: Option<u64>,
    pub favorite: bool,
    /// Whether this item has lazy-loaded rich formats (`html` and/or `rtf`) in `item_formats`.
    #[serde(default)]
    pub has_rich: bool,
    pub category: Option<CategoryId>,
    /// All categories this item belongs to (deduplicated; includes `category` when present).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub categories: Vec<CategoryId>,
    /// When `true`, this categorized item was removed from "All" (History) while staying in its category.
    #[serde(default)]
    pub hidden_from_history: bool,
    /// Cached thumbnail file, if any.
    pub thumb: Option<PathBuf>,
    /// Title + preview image, only if the user opted in.
    pub link_meta: Option<LinkMeta>,
    /// Optional user-assigned title (searchable and shown on cards).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom_title: Option<String>,
    /// Detected secret classification, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret_kind: Option<crate::secrets::SecretKind>,
    /// `true` while the secret's plaintext is encrypted at rest and redacted from `payload`.
    #[serde(default)]
    pub secret_concealed: bool,
}

/// Normalize a user-supplied custom title: collapse line breaks, trim, drop empty, cap length.
pub fn normalize_custom_title(title: Option<String>) -> Option<String> {
    let raw = title?;
    let cleaned: String = raw
        .chars()
        .map(|c| {
            if c == '\r' || c == '\n' || c == '\t' {
                ' '
            } else {
                c
            }
        })
        .filter(|c| !c.is_control())
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(trimmed.chars().take(160).collect())
}

impl Item {
    /// Build a stored item from a [`NewItem`] and an id chosen by the store.
    pub fn from_new(id: ItemId, n: NewItem) -> Self {
        Self {
            id,
            kind: n.kind,
            lane: n.lane,
            payload: n.payload,
            origin: n.origin,
            created_at: n.created_at,
            last_used_at: None,
            expires_at: n.expires_at,
            favorite: n.favorite,
            has_rich: false,
            categories: n.category.iter().cloned().collect(),
            category: n.category,
            hidden_from_history: false,
            thumb: n.thumb,
            link_meta: None,
            custom_title: normalize_custom_title(n.custom_title),
            secret_kind: n.secret_kind,
            secret_concealed: n.secret_concealed,
        }
    }

    /// Whether this item belongs to `id`.
    pub fn has_category(&self, id: &CategoryId) -> bool {
        self.categories.iter().any(|c| c == id) || self.category.as_ref() == Some(id)
    }

    /// Protected by itself or in a locked collection: what leaves the shelf must not be kept by
    /// the clipboard history or sent on in the open.
    pub fn is_private(&self) -> bool {
        self.secret_concealed || self.lane == Lane::Locked
    }

    /// Whether this item belongs to at least one category.
    pub fn is_categorized(&self) -> bool {
        !self.categories.is_empty() || self.category.is_some()
    }

    /// All categories this item belongs to (deduplicated, always including `category` if set).
    pub fn is_in_multiple_places(&self) -> bool {
        self.lane == Lane::Clipboard
            && self.all_categories().len() + usize::from(!self.hidden_from_history) > 1
    }

    pub fn all_categories(&self) -> Vec<CategoryId> {
        let mut out = self.categories.clone();
        if let Some(primary) = &self.category {
            if !out.iter().any(|c| c == primary) {
                out.insert(0, primary.clone());
            }
        }
        out
    }

    /// Favorites and categorized items never expire (SHELF_PLAN 2.2), except concealed secrets
    /// which always honor their configured `expires_at`.
    pub fn is_exempt(&self) -> bool {
        crate::retention::is_exempt(self)
    }

    /// When this item will actually expire by TTL: `None` if permanent, exempt, or a concealed secret.
    /// Concealed secrets stay protected until manually deleted.
    /// (Clipboard items can additionally be evicted by the 500 / 15-day rule.)
    pub fn effective_expires_at(&self) -> Option<u64> {
        if self.secret_concealed || self.is_exempt() {
            None
        } else {
            self.expires_at
        }
    }
}

/// What a producer hands to [`crate::ItemStore::insert`]. The store assigns the id.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewItem {
    pub kind: Kind,
    pub lane: Lane,
    pub payload: Payload,
    pub origin: Origin,
    pub created_at: u64,
    pub expires_at: Option<u64>,
    #[serde(default)]
    pub favorite: bool,
    #[serde(default)]
    pub category: Option<CategoryId>,
    #[serde(default)]
    pub thumb: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret_kind: Option<crate::secrets::SecretKind>,
    #[serde(default)]
    pub secret_concealed: bool,
}

impl NewItem {
    /// A text-like item: runs [`detect_kind`] and stores a Link as [`Payload::Url`] (trimmed),
    /// a Color as normalised [`Payload::Hex`], and anything else as [`Payload::Text`] (verbatim).
    pub fn from_text(lane: Lane, text: impl Into<String>, origin: Origin, created_at: u64) -> Self {
        let text = text.into();
        let kind = detect_kind(&text);
        let payload = match kind {
            Kind::Link => Payload::Url(text.trim().to_owned()),
            Kind::Color => Payload::Hex(normalize_color(&text).expect("detect_kind said Color")),
            _ => Payload::Text(text),
        };
        Self {
            kind,
            lane,
            payload,
            origin,
            created_at,
            expires_at: None,
            favorite: false,
            category: None,
            thumb: None,
            custom_title: None,
            secret_kind: None,
            secret_concealed: false,
        }
    }

    /// A file-backed item; the kind (image/video/file) comes from the MIME type and extension.
    pub fn from_file(
        lane: Lane,
        path: impl Into<PathBuf>,
        size: u64,
        mime: impl Into<String>,
        sha256: Option<String>,
        origin: Origin,
        created_at: u64,
    ) -> Self {
        let path = path.into();
        let mime = mime.into();
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let kind = kind_for_file(&mime, &name);
        Self {
            kind,
            lane,
            payload: Payload::File {
                path,
                name,
                size,
                mime,
                sha256,
            },
            origin,
            created_at,
            expires_at: None,
            favorite: false,
            category: None,
            thumb: None,
            custom_title: None,
            secret_kind: None,
            secret_concealed: false,
        }
    }

    /// Set `expires_at` (builder style).
    pub fn expiring_at(mut self, at: Option<u64>) -> Self {
        self.expires_at = at;
        self
    }

    /// Put the item into a category on insert (builder style).
    pub fn in_category(mut self, c: Option<CategoryId>) -> Self {
        self.category = c;
        self
    }

    /// Mark as favorite (builder style).
    pub fn favorited(mut self, fav: bool) -> Self {
        self.favorite = fav;
        self
    }

    /// Attach an optional custom title (builder style).
    pub fn with_custom_title(mut self, title: Option<String>) -> Self {
        self.custom_title = normalize_custom_title(title);
        self
    }
}

#[cfg(any(feature = "sqlite", feature = "thumbnails"))]
pub(crate) fn valid_thumbnail_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// One preset in the category pill colour palette (6 hues × 2 shades).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CategoryColorPreset {
    /// Human-readable label for accessibility and tests.
    pub name: &'static str,
    /// Uppercase `#RRGGBB` fill stored in `Category::color`.
    pub hex: &'static str,
}

/// Row 1 of the category palette: 5 cool & classic low-saturation Liquid Glass shades
/// (navy, wine, pine, teal, slate).
pub const CATEGORY_COLORS_MUTED: [CategoryColorPreset; 5] = [
    CategoryColorPreset { name: "Navy", hex: "#1A2B45" },
    CategoryColorPreset { name: "Wine", hex: "#3E1D24" },
    CategoryColorPreset { name: "Pine", hex: "#1B3328" },
    CategoryColorPreset { name: "Teal", hex: "#18353B" },
    CategoryColorPreset { name: "Slate", hex: "#262F3D" },
];

/// Row 2 of the category palette: 5 warm, earth & dusk low-saturation Liquid Glass shades
/// (indigo, rose, terracotta, ochre, olive) — all calm smoked glass, zero neon saturation.
pub const CATEGORY_COLORS_TONAL: [CategoryColorPreset; 5] = [
    CategoryColorPreset { name: "Indigo", hex: "#282442" },
    CategoryColorPreset { name: "Rose", hex: "#3D2433" },
    CategoryColorPreset { name: "Terracotta", hex: "#40271E" },
    CategoryColorPreset { name: "Ochre", hex: "#3A2E1B" },
    CategoryColorPreset { name: "Olive", hex: "#2B3321" },
];

/// A user-created category (e.g. Prompts, Colors). Items in a category are permanent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Category {
    pub id: CategoryId,
    pub name: String,
    /// Sort order of the tab chips (ascending).
    pub position: u32,
    /// Optional `#RRGGBB` (uppercase) pill background colour; `None` uses the default grey pill.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn from_text_maps_payloads() {
        let o = Origin::pc(None);
        let l = NewItem::from_text(Lane::Clipboard, "  https://example.com/a  ", o.clone(), 1);
        assert_eq!(l.kind, Kind::Link);
        assert_eq!(l.payload, Payload::Url("https://example.com/a".into()));
        let c = NewItem::from_text(Lane::Clipboard, " #0080ff ", o.clone(), 1);
        assert_eq!(c.kind, Kind::Color);
        assert_eq!(c.payload, Payload::Hex("#0080FF".into()));
        let t = NewItem::from_text(Lane::Clipboard, "  hello  ", o, 1);
        assert_eq!(t.payload, Payload::Text("  hello  ".into()));
    }

    #[test]
    fn from_file_detects_kind_and_name() {
        let n = NewItem::from_file(
            Lane::QuickSend,
            "/tmp/x/IMG_1.JPG",
            10,
            "image/jpeg",
            None,
            Origin::device("Pixel"),
            1,
        );
        assert_eq!(n.kind, Kind::Image);
        assert_eq!(n.payload.file_name(), Some("IMG_1.JPG"));
        assert_eq!(n.payload.size(), 10);
        assert!(Kind::Image.is_file_backed() && !Kind::Text.is_file_backed());
    }

    #[test]
    fn serde_roundtrip() {
        let mut item = Item::from_new(
            ItemId("a".into()),
            NewItem::from_text(Lane::Clipboard, "#fff", Origin::pc(None), 5)
                .in_category(Some("c".into())),
        );
        item.link_meta = Some(LinkMeta::default());
        let s = serde_json::to_string(&item).unwrap();
        assert!(s.contains("\"lane\":\"clipboard\""));
        assert!(s.contains("\"kind\":\"color\""));
        assert!(
            s.contains(r##""payload":{"type":"hex","value":"#FFFFFF"}"##),
            "{s}"
        );
        let f = Payload::File {
            path: "a".into(),
            name: "a".into(),
            size: 1,
            mime: "x".into(),
            sha256: None,
        };
        let fs = serde_json::to_string(&f).unwrap();
        assert_eq!(serde_json::from_str::<Payload>(&fs).unwrap(), f);
        let back: Item = serde_json::from_str(&s).unwrap();
        assert_eq!(back, item);
        assert!(item.is_exempt());
    }
}
