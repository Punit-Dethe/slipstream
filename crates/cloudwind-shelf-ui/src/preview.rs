//! The preview panel attached to the shelf: which items preview and how, the colour formats,
//! the panel's size, its open / switch / close motion, and the bounded decode that feeds it.
//!
//! Everything here is pure (no Slint window), so the state machine and the geometry are unit
//! tested on any platform. `lib.rs` wires it to the window; `docs/SHELF_PREVIEW.md` has the
//! interaction mapping and the memory design.

use std::{
    io::{self, Read},
    path::{Path, PathBuf},
};

use cloudwind_shelf_core::{thumbs::Thumbnail, transforms::format_css_alpha, Item, Kind, Payload};

/// What the panel shows for an item. Files other than images and videos have no view-mode
/// preview (`classify` returns `None`), but `PreviewKind::File` is used when opening the preview
/// panel to rename a file item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreviewKind {
    Image,
    Video,
    Svg,
    Text,
    Color,
    Link,
    Secret,
    File,
}

impl PreviewKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Image => "image",
            Self::Video => "video",
            Self::Svg => "svg",
            Self::Text => "text",
            Self::Color => "color",
            Self::Link => "link",
            Self::Secret => "secret",
            Self::File => "file",
        }
    }

    /// The type chip in the header.
    pub fn label(self) -> &'static str {
        match self {
            Self::Image => "Image",
            Self::Video => "Video",
            Self::Svg => "SVG",
            Self::Text => "Text",
            Self::Color => "Color",
            Self::Link => "Link",
            Self::Secret => "Secret",
            Self::File => "File",
        }
    }

    /// Whether the content may include a decoded raster loaded off the UI thread (a link only
    /// when it has a fetched image).
    pub fn needs_decode(self) -> bool {
        matches!(self, Self::Image | Self::Video | Self::Svg | Self::Link)
    }
}

/// SVG markup larger than this is not rasterized (the markup still shows, truncated).
pub const MAX_SVG_BYTES: u64 = 2 * 1024 * 1024;
/// Text shown in the panel is cut here; the rest stays one Copy away.
pub const MAX_PREVIEW_CHARS: usize = 20_000;
/// Line cap for text/markup previews so total layout height stays safely below the software
/// renderer's 16-bit physical coordinate ceiling even at 200% DPI.
pub const MAX_PREVIEW_LINES: usize = 600;
/// Maximum lines per rendered `Text` chunk inside the preview `Flickable`.
pub const PREVIEW_CHUNK_LINES: usize = 40;
/// Maximum characters per rendered `Text` chunk inside the preview `Flickable`.
pub const PREVIEW_CHUNK_CHARS: usize = 2_000;
/// Largest clip body opened inside the inline `TextInput` editor; larger clips can still rename
/// their title without laying out megabytes of editable text.
pub const MAX_EDIT_CHARS: usize = 100_000;

/// The preview for `item`, or `None` when it cannot be previewed.
/// Concealed secrets preview in a locked state with an explicit Authenticate button;
/// regular files preview as a compact File identity card matching Figma Quick Look.
pub fn classify(item: &Item) -> Option<PreviewKind> {
    if item.secret_concealed {
        return Some(PreviewKind::Secret);
    }
    match (&item.kind, &item.payload) {
        (Kind::Color, Payload::Hex(_)) => Some(PreviewKind::Color),
        (Kind::Link, Payload::Url(_)) => Some(PreviewKind::Link),
        (Kind::Text, Payload::Text(text)) => Some(if looks_like_svg(text) {
            PreviewKind::Svg
        } else {
            PreviewKind::Text
        }),
        (Kind::Image, Payload::File { name, mime, .. }) => Some(if is_svg_file(name, mime) {
            PreviewKind::Svg
        } else {
            PreviewKind::Image
        }),
        (Kind::Image, Payload::PendingFile { .. }) => Some(PreviewKind::Image),
        (Kind::Video, Payload::File { .. } | Payload::PendingFile { .. }) => {
            Some(PreviewKind::Video)
        }
        (_, Payload::File { .. } | Payload::PendingFile { .. }) => Some(PreviewKind::File),
        _ => None,
    }
}

/// What the link fetcher's image is. Unknown or missing means a preview image: when the two
/// cannot be told apart the image is shown big.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LinkImageKind {
    /// A page preview (`og:image`, a video thumbnail): shown at panel width.
    #[default]
    Preview,
    /// Only the site's icon: shown as a small logo beside the title.
    Favicon,
}

impl LinkImageKind {
    pub fn parse(raw: Option<&str>) -> Self {
        match raw.map(str::trim) {
            Some(kind) if kind.eq_ignore_ascii_case("favicon") => Self::Favicon,
            _ => Self::Preview,
        }
    }
}

/// Descriptions longer than this are cut (the fetcher keeps about 300 characters).
pub const MAX_LINK_DESCRIPTION_CHARS: usize = 300;

/// Everything the link preview shows, gathered from the item and its fetched metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkFacts {
    pub url: String,
    pub host: String,
    pub title: Option<String>,
    pub description: Option<String>,
    pub image: Option<PathBuf>,
    pub image_kind: LinkImageKind,
}

impl LinkFacts {
    /// Whether the image is shown big (a preview) rather than as a logo (a favicon).
    pub fn has_thumbnail(&self) -> bool {
        self.image.is_some() && self.image_kind == LinkImageKind::Preview
    }
}

/// The link facts for a link item.
pub fn link_facts(item: &Item) -> Option<LinkFacts> {
    link_facts_with_previews(item, true)
}

/// The link facts for a link item, optionally hiding the stored preview image when the user
/// has turned Link Previews off (while keeping the page title and description).
pub fn link_facts_with_previews(item: &Item, link_previews_enabled: bool) -> Option<LinkFacts> {
    let Payload::Url(url) = &item.payload else {
        return None;
    };
    let meta = item.link_meta.as_ref();
    let (description, image_kind) = meta.map(link_extras).unwrap_or_default();
    let clean = |s: &str| {
        let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
        (!s.is_empty()).then_some(s)
    };
    Some(LinkFacts {
        url: url.trim().to_owned(),
        host: crate::format::extract_domain(url),
        title: meta.and_then(|m| m.title.as_deref()).and_then(clean),
        description: description.as_deref().and_then(clean).map(|d| {
            let (shown, cut) = truncate_chars(&d, MAX_LINK_DESCRIPTION_CHARS);
            if cut {
                format!("{}…", shown.trim_end())
            } else {
                d
            }
        }),
        image: link_previews_enabled
            .then(|| meta.and_then(|m| m.image.clone()))
            .flatten(),
        image_kind,
    })
}

/// `description` and `image_kind` of the fetched metadata.
fn link_extras(meta: &cloudwind_shelf_core::LinkMeta) -> (Option<String>, LinkImageKind) {
    let kind = match meta.image_kind {
        cloudwind_shelf_core::LinkImageKind::Favicon => LinkImageKind::Favicon,
        cloudwind_shelf_core::LinkImageKind::Preview => LinkImageKind::Preview,
    };
    (meta.description.clone(), kind)
}

pub(crate) fn is_svg_file(name: &str, mime: &str) -> bool {
    mime.trim().eq_ignore_ascii_case("image/svg+xml")
        || name
            .rsplit_once('.')
            .is_some_and(|(_, ext)| ext.eq_ignore_ascii_case("svg"))
}

/// Copied SVG markup (an icon from a website, an asset from a design tool).
pub fn looks_like_svg(text: &str) -> bool {
    let head: String = text.trim_start().chars().take(512).collect::<String>().to_ascii_lowercase();
    let head = head.trim_start_matches('\u{feff}');
    let body = if head.starts_with("<?xml") {
        head.split_once("?>").map_or("", |(_, rest)| rest.trim_start())
    } else {
        head
    };
    let body = if body.starts_with("<!--") {
        body.split_once("-->").map_or("", |(_, rest)| rest.trim_start())
    } else {
        body
    };
    let body = if body.starts_with("<!doctype") {
        body.split_once('>').map_or("", |(_, rest)| rest.trim_start())
    } else {
        body
    };
    body.starts_with("<svg") && text.contains("</svg>") || body.starts_with("<svg") && text.trim_end().ends_with("/>")
}

/// Cut `text` to at most `max` characters (on a char boundary). Returns the shown text and
/// whether anything was left out.
pub fn truncate_chars(text: &str, max: usize) -> (&str, bool) {
    match text.char_indices().nth(max) {
        Some((cut, _)) => (&text[..cut], true),
        None => (text, false),
    }
}

/// Capped and chunked preview text ready for the Slint `Flickable` text view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedPreviewText {
    /// Capped, `\n`-normalized text (at most `MAX_PREVIEW_CHARS` chars and `MAX_PREVIEW_LINES`
    /// lines).
    pub shown: String,
    /// `shown` split into bounded chunks (`<= PREVIEW_CHUNK_LINES` lines and
    /// `<= PREVIEW_CHUNK_CHARS` chars) so Slint never lays out one huge `Text` block.
    pub chunks: Vec<String>,
    pub total_chars: usize,
    pub total_lines: usize,
    pub truncated_by_chars: bool,
    pub truncated_by_lines: bool,
}

impl PreparedPreviewText {
    pub fn truncated(&self) -> bool {
        self.truncated_by_chars || self.truncated_by_lines
    }
}

/// Normalize line endings, cap to `MAX_PREVIEW_CHARS` and `MAX_PREVIEW_LINES`, and split into
/// bounded chunks without ever allocating more than the capped preview text.
pub fn prepare_preview_text(raw: &str) -> PreparedPreviewText {
    let total_lines = raw.lines().count().max(1);
    let mut shown = String::with_capacity(raw.len().min(MAX_PREVIEW_CHARS));
    let mut total_chars = 0usize;
    let mut shown_chars = 0usize;
    let mut shown_lines = 1usize;
    let mut truncated_by_chars = false;
    let mut truncated_by_lines = false;
    let mut chars = raw.chars().peekable();
    while let Some(mut ch) = chars.next() {
        if ch == '\r' {
            if chars.peek() == Some(&'\n') {
                chars.next();
            }
            ch = '\n';
        }
        total_chars += 1;
        if truncated_by_chars || truncated_by_lines {
            continue;
        }
        if shown_chars >= MAX_PREVIEW_CHARS {
            truncated_by_chars = true;
            continue;
        }
        if ch == '\n' {
            if shown_lines >= MAX_PREVIEW_LINES {
                truncated_by_lines = true;
                continue;
            }
            shown_lines += 1;
        }
        shown.push(ch);
        shown_chars += 1;
    }
    let chunks = chunk_preview_text(&shown);
    PreparedPreviewText {
        shown,
        chunks,
        total_chars,
        total_lines,
        truncated_by_chars,
        truncated_by_lines,
    }
}

/// Split already-capped `\n`-normalized text into chunks of at most `PREVIEW_CHUNK_LINES` lines
/// and `PREVIEW_CHUNK_CHARS` characters.
pub fn chunk_preview_text(text: &str) -> Vec<String> {
    if text.is_empty() {
        return vec![String::new()];
    }
    let mut chunks = Vec::new();
    let mut cur = String::new();
    let mut cur_lines = 0usize;
    let mut cur_chars = 0usize;
    for line in text.split('\n') {
        let line_chars = line.chars().count();
        if line_chars > PREVIEW_CHUNK_CHARS {
            if cur_lines > 0 {
                chunks.push(std::mem::take(&mut cur));
                cur_lines = 0;
                cur_chars = 0;
            }
            let mut rest = line;
            while !rest.is_empty() {
                let (part, cut) = truncate_chars(rest, PREVIEW_CHUNK_CHARS);
                chunks.push(part.to_owned());
                if !cut {
                    break;
                }
                rest = &rest[part.len()..];
            }
            continue;
        }
        if cur_lines > 0
            && (cur_lines >= PREVIEW_CHUNK_LINES || cur_chars + 1 + line_chars > PREVIEW_CHUNK_CHARS)
        {
            chunks.push(std::mem::take(&mut cur));
            cur_lines = 0;
            cur_chars = 0;
        }
        if cur_lines > 0 {
            cur.push('\n');
            cur_chars += 1;
        }
        cur.push_str(line);
        cur_lines += 1;
        cur_chars += line_chars;
    }
    if cur_lines > 0 || chunks.is_empty() {
        chunks.push(cur);
    }
    chunks
}

/// Whether raw text looks like code or HTML/XML/RTF markup (renders in monospace with char-wrap).
pub fn looks_like_code_or_markup(text: &str) -> bool {
    if cloudwind_shelf_core::looks_like_code(text) {
        return true;
    }
    let head: String = text
        .trim_start()
        .chars()
        .take(64)
        .collect::<String>()
        .to_ascii_lowercase();
    head.starts_with("<!doctype")
        || head.starts_with("<html")
        || head.starts_with("<head")
        || head.starts_with("<body")
        || head.starts_with("<div")
        || head.starts_with("<table")
        || head.starts_with("<section")
        || head.starts_with("<article")
        || head.starts_with("<p>")
        || head.starts_with("<p ")
        || head.starts_with("{\\rtf")
}

// ---------------------------------------------------------------------------------------------
// Colours
// ---------------------------------------------------------------------------------------------

/// A colour in every format the panel lists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColorFormats {
    pub rgb: (u8, u8, u8),
    pub alpha: u8,
    pub hex: String,
    pub rgb_text: String,
    pub cmyk: String,
    pub hsl: String,
}

impl ColorFormats {
    /// Parse `#RGB`, `#RGBA`, `#RRGGBB` or `#RRGGBBAA` (the `#` is optional).
    pub fn from_hex(raw: &str) -> Option<Self> {
        let hex = raw.trim().trim_start_matches('#');
        if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let nibble = |i: usize| u8::from_str_radix(&hex[i..=i], 16).ok().map(|v| v * 17);
        let byte = |i: usize| u8::from_str_radix(&hex[i..i + 2], 16).ok();
        let (r, g, b, a) = match hex.len() {
            3 => (nibble(0)?, nibble(1)?, nibble(2)?, 255),
            4 => (nibble(0)?, nibble(1)?, nibble(2)?, nibble(3)?),
            6 => (byte(0)?, byte(2)?, byte(4)?, 255),
            8 => (byte(0)?, byte(2)?, byte(4)?, byte(6)?),
            _ => return None,
        };
        let (c, m, y, k) = rgb_to_cmyk(r, g, b);
        let (h, s, l) = rgb_to_hsl(r, g, b);
        let (hex, rgb_text, hsl) = if a == 255 {
            (
                format!("#{r:02X}{g:02X}{b:02X}"),
                format!("rgb({r}, {g}, {b})"),
                format!("hsl({h}, {s}%, {l}%)"),
            )
        } else {
            let alpha_text = format_css_alpha(a);
            (
                format!("#{r:02X}{g:02X}{b:02X}{a:02X}"),
                format!("rgba({r}, {g}, {b}, {alpha_text})"),
                format!("hsla({h}, {s}%, {l}%, {alpha_text})"),
            )
        };
        Some(Self {
            rgb: (r, g, b),
            alpha: a,
            hex,
            rgb_text,
            cmyk: format!("cmyk({c}%, {m}%, {y}%, {k}%)"),
            hsl,
        })
    }

    /// Compact RGB display for Figma Quick Look Color rows (`224, 109, 83`).
    pub fn rgb_display(&self) -> String {
        let (r, g, b) = self.rgb;
        if self.alpha == 255 {
            format!("{r}, {g}, {b}")
        } else {
            format!("{r}, {g}, {b}, {}", format_css_alpha(self.alpha))
        }
    }

    /// Compact HSL display for Figma Quick Look Color rows (`11°, 69%, 60%`).
    pub fn hsl_display(&self) -> String {
        let (r, g, b) = self.rgb;
        let (h, s, l) = rgb_to_hsl(r, g, b);
        if self.alpha == 255 {
            format!("{h}°, {s}%, {l}%")
        } else {
            format!("{h}°, {s}%, {l}%, {}", format_css_alpha(self.alpha))
        }
    }

    /// Whether dark text reads better than white on this swatch.
    pub fn prefers_dark_text(&self) -> bool {
        let (r, g, b) = self.rgb;
        let lum = 0.2126 * f32::from(r) + 0.7152 * f32::from(g) + 0.0722 * f32::from(b);
        lum > 150.0
    }
}

/// Naive (device-independent) CMYK in whole percent, as design tools show it.
pub fn rgb_to_cmyk(r: u8, g: u8, b: u8) -> (u8, u8, u8, u8) {
    let (r, g, b) = (f32::from(r) / 255.0, f32::from(g) / 255.0, f32::from(b) / 255.0);
    let k = 1.0 - r.max(g).max(b);
    if k >= 1.0 - f32::EPSILON {
        return (0, 0, 0, 100);
    }
    let pct = |v: f32| (v * 100.0).round().clamp(0.0, 100.0) as u8;
    let c = (1.0 - r - k) / (1.0 - k);
    let m = (1.0 - g - k) / (1.0 - k);
    let y = (1.0 - b - k) / (1.0 - k);
    (pct(c), pct(m), pct(y), pct(k))
}

/// HSL with the hue in whole degrees and saturation / lightness in whole percent.
pub fn rgb_to_hsl(r: u8, g: u8, b: u8) -> (u16, u8, u8) {
    let (r, g, b) = (f32::from(r) / 255.0, f32::from(g) / 255.0, f32::from(b) / 255.0);
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let l = (max + min) / 2.0;
    let d = max - min;
    let pct = |v: f32| (v * 100.0).round().clamp(0.0, 100.0) as u8;
    if d <= f32::EPSILON {
        return (0, 0, pct(l));
    }
    let s = d / (1.0 - (2.0 * l - 1.0).abs());
    let h = if max == r {
        60.0 * ((g - b) / d).rem_euclid(6.0)
    } else if max == g {
        60.0 * ((b - r) / d + 2.0)
    } else {
        60.0 * ((r - g) / d + 4.0)
    };
    ((h.round() as u16) % 360, pct(s), pct(l))
}

// ---------------------------------------------------------------------------------------------
// Geometry
// ---------------------------------------------------------------------------------------------

/// Space between the shelf body and the panel (logical px — exact Figma 265 - 257 = 8px).
pub const PANEL_GAP: f32 = 8.0;
/// Inner padding of the panel (exact Figma 16px on all four sides).
pub const PANEL_PAD: f32 = 16.0;
/// The header row (28px pills at y=16..44).
pub const HEADER_H: f32 = 28.0;
/// Between the header and the body (44 + 18 = y=62).
pub const HEADER_GAP: f32 = 18.0;
/// Optional filename/title row above media or code (20px line + 10px gap = 30px).
pub const FOOTER_H: f32 = 30.0;
/// Media (images, videos) never get shorter or taller than these, before the work-area limit.
pub const MIN_MEDIA_H: f32 = 140.0;
pub const MAX_PANEL_H: f32 = 620.0;
/// Fixed Quick Look bodies (exact Figma 07 Core Quick Look dimensions).
/// Color: 180px swatch + 14px gap + 3 × 34px format rows + 18px = 314px (total 392px).
pub const COLOR_BODY_H: f32 = 180.0 + 14.0 + 3.0 * 34.0 + 18.0;
/// SVG: 180px artwork plate + 12px gap + 22px filename + 10px gap + 90px markup = 314px (total 392px).
pub const SVG_RENDER_H: f32 = 180.0;
pub const SVG_MARKUP_H: f32 = 90.0;
pub const SVG_BODY_H: f32 = SVG_RENDER_H + 12.0 + 22.0 + 10.0 + SVG_MARKUP_H;
/// File identity card: 100px (total 178px ≈ 180px).
pub const FILE_BODY_H: f32 = 100.0;
/// Plain / Rich text: 15.5px Segoe UI renders at ~21px per line + 26px container padding.
pub const TEXT_LINE_H: f32 = 21.0;
pub const CODE_LINE_H: f32 = 22.0;
pub const TEXT_MIN_H: f32 = 52.0;
pub const TEXT_MAX_H: f32 = 460.0;
/// Concealed secret locked card: total 264px -> body 186px.
pub const SECRET_HIDDEN_BODY_H: f32 = 186.0;
/// Revealed secret: 50px value box + 16px gap + 15px countdown = 81px (total 159px).
pub const SECRET_REVEALED_BAR_H: f32 = 31.0;
/// Inline Title field height in Edit mode (52px field + 10px gap below = 62px).
pub const EDIT_TITLE_FIELD_H: f32 = 62.0;
/// Footer bar for New Clip mode (12px gap + 28px Save/Cancel row = 40px).
pub const EDIT_FOOTER_H: f32 = 40.0;
/// New Clip editor body (full photo-style spacious editing canvas, clamped to work area).
pub const EDIT_BODY_H: f32 = 440.0;
/// Compact rename-only editor body fallback.
pub const EDIT_RENAME_COMPACT_H: f32 = 160.0;
/// Figma preferred widths per clip type on horizontal shelves (clamped to `layout.panel_width()`).
pub const QL_WIDTH_MEDIA: f32 = 850.0;
pub const QL_WIDTH_WIDE: f32 = 760.0;
pub const QL_WIDTH_MEDIUM: f32 = 680.0;
/// Short text / rich text / code width (1–3 lines); anything longer jumps straight to `QL_WIDTH_MEDIA`.
pub const QL_WIDTH_TEXT_SHORT: f32 = 600.0;
pub const QL_WIDTH_COMPACT: f32 = 560.0;
/// When a preview's preferred width is at least this fraction of the horizontal shelf's width,
/// expand it flush to the shelf width for cohesive alignment instead of leaving narrow step-ins.
pub const QL_SNAP_TO_SHELF_RATIO: f32 = 0.90;
/// Side panels (left / right mounts) share the exact same max width as top / bottom (`QL_WIDTH_MEDIA`),
/// clamped down only when the monitor work area beside the column is narrower.
pub const SIDE_PANEL_MAX_W: f32 = QL_WIDTH_MEDIA;
pub const SIDE_PANEL_MIN_W: f32 = 240.0;
/// Room kept between the panel and the far edge of the work area.
pub const WORK_MARGIN: f32 = 16.0;
/// The lowest useful panel. With less room than this under a top shelf (or over a bottom one:
/// 1280x720 at 200%) the panel covers part of the cards instead of cutting off its buttons.
const MIN_USABLE_H: f32 = 200.0;

/// The shelf's layout as the panel needs it (logical px, read from the window).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ShelfLayout {
    pub vertical: bool,
    /// Body length along the mounted edge (the notch width on top / bottom).
    pub shelf_along: f32,
    /// Body depth away from the edge.
    pub shelf_depth: f32,
    /// The canvas depth without a preview (body plus the reveal slack).
    pub canvas_depth: f32,
    /// The work area across the edge.
    pub work_depth: f32,
}

/// The panel's size in window axes, plus the extra canvas depth it needs.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PanelSize {
    pub width: f32,
    pub height: f32,
}

impl ShelfLayout {
    /// Maximum panel width allowed by the shelf and monitor work area.
    /// - Top / bottom: the notch width (`shelf_along`).
    /// - Left / right: the room beside the side column, capped at `SIDE_PANEL_MAX_W` (`QL_WIDTH_MEDIA`),
    ///   never exceeding the room available in `work_depth` (e.g. vertical 1080x1920 at 200% DPI).
    pub fn panel_width(&self) -> f32 {
        if self.vertical {
            let room = self.work_depth - self.canvas_depth - PANEL_GAP - WORK_MARGIN;
            let hard_cap = (self.work_depth - self.canvas_depth - PANEL_GAP).max(120.0);
            if room < SIDE_PANEL_MIN_W {
                room.max(120.0).min(hard_cap)
            } else {
                room.clamp(SIDE_PANEL_MIN_W, SIDE_PANEL_MAX_W).min(hard_cap)
            }
        } else {
            self.shelf_along.max(1.0)
        }
    }

    /// The tallest the panel may be: under / over the notch it shares the work area's depth with
    /// the shelf; beside a column it may be as tall as the column.
    /// Never exceeds the work area's remaining depth on shallow/high-DPI screens.
    pub fn max_panel_height(&self) -> f32 {
        let room = if self.vertical {
            self.shelf_along
        } else {
            self.work_depth - self.canvas_depth - PANEL_GAP - WORK_MARGIN
        };
        let min_preferred = panel_chrome_height(self.panel_width(), true) + MIN_MEDIA_H.min(80.0);
        if self.vertical {
            room.min(MAX_PANEL_H).max(min_preferred.min(room.max(panel_chrome_height(self.panel_width(), true))))
        } else {
            let hard_cap = (self.work_depth - self.canvas_depth - PANEL_GAP)
                .max(panel_chrome_height(self.panel_width(), true));
            room.min(MAX_PANEL_H)
                .max(min_preferred.min(hard_cap))
                .min(hard_cap)
                .max(MIN_USABLE_H.min(self.work_depth - 2.0 * WORK_MARGIN))
        }
    }

    /// Final panel width for a given Figma `preferred_w`:
    /// - Horizontal shelves snap flush to `shelf_along` whenever `preferred_w` is at least 90%
    ///   of the shelf width (avoiding awkward small side step-ins), otherwise stay centered at
    ///   `preferred_w` (clamped to `shelf_along`).
    /// - Vertical (left / right) shelves follow the exact same per-element `preferred_w` rules
    ///   (`560 / 600 / 680 / 760 / 850 px`), clamped to the available room beside the column.
    pub fn resolved_width(&self, preferred_w: f32) -> f32 {
        let max_w = self.panel_width();
        if !self.vertical && preferred_w >= max_w * QL_SNAP_TO_SHELF_RATIO {
            max_w
        } else {
            preferred_w.min(max_w).max(max_w.min(360.0))
        }
    }

    /// Extra canvas depth (across the edge) for a panel of `size`.
    pub fn reserve_for(&self, size: PanelSize) -> f32 {
        if size.width <= 0.0 || size.height <= 0.0 {
            return 0.0;
        }
        if self.vertical {
            return PANEL_GAP + size.width;
        }
        // Never past the end of the screen: the rest of the panel lies over the shelf.
        let room = (self.work_depth - self.canvas_depth).max(1.0);
        (PANEL_GAP + size.height).min(room)
    }
}

/// Header, padding and (optionally) the file-name line around a body.
pub fn chrome_height(footer: bool) -> f32 {
    2.0 * PANEL_PAD + HEADER_H + HEADER_GAP + if footer { FOOTER_H } else { 0.0 }
}

fn panel_chrome_height(width: f32, footer: bool) -> f32 {
    // Keep the narrow header's action row in sync with PreviewPanel.
    chrome_height(footer) + if width < 480.0 { 30.0 } else { 0.0 }
}

/// What decides the body's height (and Figma target width on horizontal shelves).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum BodySpec {
    /// Width / height of the media; `None` until known (16:9 meanwhile).
    Media(Option<(u32, u32)>),
    Color,
    Svg,
    File,
    /// Estimated wrapped line count for plain text.
    Text(u32),
    /// Estimated line count and longest line length for syntax-highlighted code.
    Code {
        lines: u32,
        max_line_chars: u32,
    },
    /// Estimated visual line count and total character count for formatted rich text.
    RichText {
        lines: u32,
        chars: u32,
    },
    /// A link with a preview image (its size once known), thumbnail on top, domain/title/desc/URL below.
    LinkThumb(Option<(u32, u32)>, u8),
    /// A link without a page preview: globe + domain, title, description (0–2) and URL box.
    LinkCompact(u8),
    /// A concealed secret in its locked state (lock icon, title, Authenticate button).
    SecretHidden,
    /// A revealed secret showing monospace value box + countdown + bottom progress bar.
    SecretRevealed(u32),
    /// Inline editor inside the preview panel (New clip, Edit clip, or Rename).
    Editor {
        is_new: bool,
        body_editable: bool,
        preferred_w: f32,
        media_dims: Option<(u32, u32)>,
        base_body_h: f32,
    },
}

impl BodySpec {
    /// Target width from Figma 07 Core Quick Look components (before clamping to shelf/side width).
    pub fn preferred_width(self) -> f32 {
        match self {
            Self::Media(_) => QL_WIDTH_MEDIA,
            Self::LinkThumb(_, _) => QL_WIDTH_WIDE,
            Self::LinkCompact(_) => QL_WIDTH_MEDIUM,
            // Unified 2-mode text width across Plain Text, Rich Text, and Code:
            // short (1–3 lines) uses `QL_WIDTH_TEXT_SHORT`, anything longer jumps straight to
            // full media width (`QL_WIDTH_MEDIA`, snapping flush to shelf width at >= 90%).
            Self::Code {
                lines,
                max_line_chars,
            } => {
                if lines > 3 || max_line_chars > 52 {
                    QL_WIDTH_MEDIA
                } else {
                    QL_WIDTH_TEXT_SHORT
                }
            }
            Self::RichText { lines, chars } => {
                if lines > 3 || chars > 180 {
                    QL_WIDTH_MEDIA
                } else {
                    QL_WIDTH_TEXT_SHORT
                }
            }
            Self::Text(lines) => {
                if lines > 3 {
                    QL_WIDTH_MEDIA
                } else {
                    QL_WIDTH_TEXT_SHORT
                }
            }
            Self::Color
            | Self::Svg
            | Self::File
            | Self::SecretHidden
            | Self::SecretRevealed(_) => QL_WIDTH_COMPACT,
            Self::Editor {
                is_new,
                preferred_w,
                ..
            } => {
                if is_new {
                    QL_WIDTH_MEDIA
                } else if preferred_w > 0.0 {
                    preferred_w
                } else {
                    QL_WIDTH_MEDIA
                }
            }
        }
    }
}

/// Link text block (exact Figma 07):
/// Globe+domain (19px) + 6px + Title (25px) + optional (8px + desc*21px) + 14px + URL well (44px).
pub const LINK_DOMAIN_H: f32 = 19.0;
pub const LINK_TITLE_H: f32 = 25.0;
pub const LINK_DESC_LINE_H: f32 = 21.0;
pub const LINK_URL_H: f32 = 44.0;
pub const LINK_GAP: f32 = 8.0;
/// Thumbnail height inside Link-with-preview (exact Figma 728x220).
pub const LINK_THUMB_H: f32 = 220.0;
/// Unused legacy constant kept for any external reference.
pub const LINK_FAVICON: f32 = 32.0;

/// Height of the text stack below a link's preview thumbnail (Figma: 18 + 19 + 6 + 25 + [8 + desc*21] + 14 + 44).
pub fn link_text_h(desc_lines: u8) -> f32 {
    let desc = desc_lines.min(2) as f32;
    let desc_h = if desc > 0.0 { LINK_GAP + desc * LINK_DESC_LINE_H } else { 0.0 };
    18.0 + LINK_DOMAIN_H + 6.0 + LINK_TITLE_H + desc_h + 14.0 + LINK_URL_H
}

/// Height of the compact link body (no thumbnail: domain + title + optional desc + URL well).
pub fn link_compact_h(desc_lines: u8) -> f32 {
    let desc = desc_lines.min(2) as f32;
    let desc_h = if desc > 0.0 { LINK_GAP + desc * LINK_DESC_LINE_H } else { 0.0 };
    LINK_DOMAIN_H + 6.0 + LINK_TITLE_H + desc_h + 24.0 + LINK_URL_H
}

/// Description lines to reserve: 0 without one, else 1 or 2 by an estimate at 14 px.
pub fn description_lines(description: Option<&str>, content_w: f32) -> u8 {
    match description {
        None => 0,
        Some(d) => estimate_lines(d, content_w).clamp(1, 2) as u8,
    }
}

/// The panel size for `spec` in `layout`, clamped so it always fits the work area.
pub fn panel_size(layout: &ShelfLayout, spec: BodySpec, footer: bool) -> PanelSize {
    let width = layout.resolved_width(spec.preferred_width());
    let content_w = (width - 2.0 * PANEL_PAD).max(1.0);
    let chrome = match spec {
        BodySpec::Editor { is_new: true, .. } => {
            2.0 * PANEL_PAD + HEADER_H + HEADER_GAP + EDIT_FOOTER_H
        }
        BodySpec::Editor { is_new: false, .. } => {
            // Existing-item edit puts Save/Cancel in the top header and Title field in body.
            panel_chrome_height(width, false)
        }
        _ => panel_chrome_height(width, footer),
    };
    let max_h = layout.max_panel_height();
    let max_body = (max_h - chrome).max(1.0);
    let body = match spec {
        BodySpec::Media(dims) => {
            let (w, h) = dims.filter(|(w, h)| *w > 0 && *h > 0).unwrap_or((16, 9));
            let natural = content_w * h as f32 / w as f32;
            natural.clamp(MIN_MEDIA_H.min(max_body), max_body)
        }
        BodySpec::Color => COLOR_BODY_H.min(max_body),
        BodySpec::Svg => SVG_BODY_H.min(max_body),
        BodySpec::File => FILE_BODY_H.min(max_body),
        BodySpec::Text(lines) => (lines.max(1) as f32 * TEXT_LINE_H + 26.0)
            .clamp(TEXT_MIN_H, TEXT_MAX_H)
            .min(max_body),
        BodySpec::Code { lines, .. } => (lines.max(1) as f32 * CODE_LINE_H + 26.0)
            .clamp(64.0, TEXT_MAX_H)
            .min(max_body),
        BodySpec::RichText { lines, .. } => (lines.max(1) as f32 * 22.0 + 26.0)
            .clamp(TEXT_MIN_H, TEXT_MAX_H)
            .min(max_body),
        BodySpec::LinkThumb(_dims, desc) => {
            let text = link_text_h(desc);
            let max_media = (max_body - text).max(1.0);
            LINK_THUMB_H.min(max_media).max(MIN_MEDIA_H.min(max_media)) + text
        }
        BodySpec::LinkCompact(desc) => link_compact_h(desc).min(max_body),
        BodySpec::SecretHidden => SECRET_HIDDEN_BODY_H.min(max_body),
        BodySpec::SecretRevealed(lines) => ((lines.max(1) as f32 * CODE_LINE_H + 28.0)
            .clamp(50.0, 160.0)
            + SECRET_REVEALED_BAR_H)
            .min(max_body),
        BodySpec::Editor {
            is_new,
            body_editable,
            media_dims,
            base_body_h,
            ..
        } => {
            if is_new {
                EDIT_BODY_H.min(max_body)
            } else if base_body_h > 0.0 {
                (EDIT_TITLE_FIELD_H + base_body_h).min(max_body)
            } else if body_editable {
                (EDIT_TITLE_FIELD_H + 180.0).min(max_body)
            } else if let Some((w, h)) = media_dims.filter(|(w, h)| *w > 0 && *h > 0) {
                let natural = content_w * h as f32 / w as f32;
                (EDIT_TITLE_FIELD_H + natural.clamp(MIN_MEDIA_H, 460.0)).min(max_body)
            } else {
                EDIT_RENAME_COMPACT_H.min(max_body)
            }
        }
    };
    PanelSize {
        width: width.round(),
        height: (body + chrome).round(),
    }
}

/// A rough wrapped line count for `text` in a body `content_w` px wide (15.5 px Segoe UI averages
/// about 7.0 px per character).
pub fn estimate_lines(text: &str, content_w: f32) -> u32 {
    let trimmed = text.trim_end_matches(['\r', '\n']);
    let per_line = (content_w / 7.0).max(8.0) as usize;
    let mut lines = 0u32;
    for line in trimmed.split('\n').take(64) {
        let chars = line.chars().count();
        lines = lines.saturating_add((chars.max(1).div_ceil(per_line)) as u32);
        if lines > 64 {
            break;
        }
    }
    lines.max(1)
}

/// The decode box (physical px) for media in a panel of `size` at `scale`.
pub fn media_box(size: PanelSize, footer: bool, scale: f32) -> (u32, u32) {
    let scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    let w = (size.width - 2.0 * PANEL_PAD).max(1.0) * scale;
    let h = (size.height - panel_chrome_height(size.width, footer)).max(1.0) * scale;
    (w.round() as u32, h.round() as u32)
}

/// The decode box (physical px) for rename-only media inside existing-item Edit mode
/// (where `InlineTitleField` + gap takes `EDIT_TITLE_FIELD_H` above `PreviewMedia`).
pub fn edit_media_box(size: PanelSize, scale: f32) -> (u32, u32) {
    let scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    let w = (size.width - 2.0 * PANEL_PAD).max(1.0) * scale;
    let h = (size.height - panel_chrome_height(size.width, false) - EDIT_TITLE_FIELD_H).max(1.0) * scale;
    (w.round() as u32, h.round() as u32)
}

/// The decode box (physical px) for a link's preview image in a panel of `size`.
pub fn link_media_box(size: PanelSize, desc_lines: u8, scale: f32) -> (u32, u32) {
    let scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    let w = (size.width - 2.0 * PANEL_PAD).max(1.0) * scale;
    let h = (size.height - panel_chrome_height(size.width, false) - link_text_h(desc_lines))
        .max(1.0) * scale;
    (w.round() as u32, h.round() as u32)
}

/// The longest side to request so `(src_w, src_h)` fits `(box_w, box_h)` without upscaling.
pub fn fit_side(src: Option<(u32, u32)>, box_w: u32, box_h: u32) -> u32 {
    let box_w = box_w.max(1);
    let box_h = box_h.max(1);
    match src.filter(|(w, h)| *w > 0 && *h > 0) {
        Some((w, h)) => {
            let scale = (box_w as f32 / w as f32).min(box_h as f32 / h as f32).min(1.0);
            ((w.max(h) as f32 * scale).round() as u32).max(1)
        }
        None => box_w.max(box_h),
    }
}

// ---------------------------------------------------------------------------------------------
// Motion
// ---------------------------------------------------------------------------------------------

pub const OPEN_MS: f32 = 200.0;
pub const CLOSE_MS: f32 = 150.0;
pub const FADE_OUT_MS: f32 = 90.0;
pub const FADE_IN_MS: f32 = 140.0;
pub const RESIZE_MS: f32 = 200.0;

/// What one [`PreviewMotion::advance`] step asks of the caller.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Step {
    /// The old content is gone and the new one is ready: install it now.
    pub install: bool,
    /// The panel finished closing: free its content and shrink the canvas.
    pub closed: bool,
    /// Still animating (keep the frame timer running).
    pub running: bool,
}

/// The panel's open / switch / close animation. `reveal` slides and fades the panel out of the
/// shelf edge, `content` cross-fades the body through the panel colour (fade out, swap, fade
/// in, so only one decoded buffer is ever installed), `height` follows the content.
#[derive(Debug, Clone, PartialEq)]
pub struct PreviewMotion {
    reveal: f32,
    reveal_target: f32,
    content: f32,
    /// New content was requested and the old one has not been swapped out yet.
    swap_pending: bool,
    /// The requested content has arrived.
    ready: bool,
    height_from: f32,
    height_to: f32,
    height_t: f32,
}

impl Default for PreviewMotion {
    fn default() -> Self {
        Self {
            reveal: 0.0,
            reveal_target: 0.0,
            content: 0.0,
            swap_pending: false,
            ready: false,
            height_from: 0.0,
            height_to: 0.0,
            height_t: 1.0,
        }
    }
}

fn ease_out_cubic(t: f32) -> f32 {
    let inv = 1.0 - t.clamp(0.0, 1.0);
    1.0 - inv * inv * inv
}

impl PreviewMotion {
    /// Whether the panel is open or opening.
    pub fn is_open(&self) -> bool {
        self.reveal_target > 0.0
    }

    /// Whether nothing is on screen and nothing is animating.
    pub fn is_closed(&self) -> bool {
        self.reveal_target == 0.0 && self.reveal <= 0.0
    }

    /// Eased reveal (0 hidden, 1 fully out).
    pub fn reveal(&self) -> f32 {
        ease_out_cubic(self.reveal)
    }

    /// Body opacity.
    pub fn content(&self) -> f32 {
        if self.swap_pending {
            self.content.clamp(0.0, 1.0)
        } else {
            ease_out_cubic(self.content)
        }
    }

    /// The panel height right now (logical px).
    pub fn height(&self) -> f32 {
        let t = ease_out_cubic(self.height_t);
        self.height_from + (self.height_to - self.height_from) * t
    }

    /// The height the panel is heading to.
    pub fn target_height(&self) -> f32 {
        self.height_to
    }

    /// Whether the previous content is still on screen while new content was requested.
    pub fn swap_pending(&self) -> bool {
        self.swap_pending
    }

    /// Show new content of `height`. From closed, the panel slides out; when open, the body
    /// fades out, then the new content fades in once [`content_ready`](Self::content_ready).
    pub fn request(&mut self, height: f32) {
        let was_hidden = self.reveal <= 0.0;
        self.reveal_target = 1.0;
        self.swap_pending = true;
        self.ready = false;
        if was_hidden {
            self.content = 0.0;
            self.height_from = height;
            self.height_to = height;
            self.height_t = 1.0;
        } else {
            self.resize(height);
        }
    }

    /// Animate the panel to `height` (content metadata arrived, or a new item).
    pub fn resize(&mut self, height: f32) {
        if (height - self.height_to).abs() < 0.5 {
            return;
        }
        if self.reveal <= 0.0 {
            self.height_from = height;
            self.height_to = height;
            self.height_t = 1.0;
            return;
        }
        self.height_from = self.height();
        self.height_to = height;
        self.height_t = 0.0;
    }

    /// The requested content arrived (decoded, or synchronous).
    pub fn content_ready(&mut self) {
        if self.swap_pending {
            self.ready = true;
        }
    }

    /// Close the panel (the content stays until it has slid away).
    pub fn close(&mut self) {
        self.reveal_target = 0.0;
    }

    /// Snap to the end state at once (reduced motion, or the shelf hiding).
    pub fn finish(&mut self) -> Step {
        let mut acc = Step::default();
        for _ in 0..4 {
            let step = self.advance(1.0e9);
            acc.install |= step.install;
            acc.closed |= step.closed;
            acc.running = step.running;
            if !step.running {
                break;
            }
        }
        acc
    }

    /// Advance by `dt_ms`.
    pub fn advance(&mut self, dt_ms: f32) -> Step {
        let dt = dt_ms.max(0.0);
        let mut step = Step::default();

        // Reveal.
        if self.reveal < self.reveal_target {
            self.reveal = (self.reveal + dt / OPEN_MS).min(self.reveal_target);
        } else if self.reveal > self.reveal_target {
            self.reveal = (self.reveal - dt / CLOSE_MS).max(self.reveal_target);
        }
        if self.reveal_target <= 0.0 && self.reveal <= 0.0 {
            // Fully closed (also when closed before it ever moved): reset and report once.
            step.closed = *self != Self::default();
            *self = Self::default();
            return step;
        }

        // Content: fade out, wait for the new content, swap, fade in.
        if self.swap_pending {
            if self.content > 0.0 {
                self.content = (self.content - dt / FADE_OUT_MS).max(0.0);
            }
            if self.content <= 0.0 && self.ready {
                self.swap_pending = false;
                self.ready = false;
                step.install = true;
            }
        } else if self.content < 1.0 && self.reveal_target > 0.0 {
            self.content = (self.content + dt / FADE_IN_MS).min(1.0);
        }

        // Height.
        if self.height_t < 1.0 {
            self.height_t = (self.height_t + dt / RESIZE_MS).min(1.0);
        }

        step.running = self.reveal != self.reveal_target
            || self.height_t < 1.0
            || (self.swap_pending && (self.content > 0.0 || self.ready))
            || (!self.swap_pending && self.content < 1.0 && self.reveal_target > 0.0);
        step
    }
}

// ---------------------------------------------------------------------------------------------
// Loading
// ---------------------------------------------------------------------------------------------

/// Duration and frame size of a video, when the OS knows them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MediaFacts {
    pub width: u32,
    pub height: u32,
    pub duration_ms: u64,
}

/// What the worker needs to produce a preview raster.
#[derive(Debug, Clone)]
pub struct LoadJob {
    pub generation: u64,
    pub kind: PreviewKind,
    /// The file (images, videos, SVG files).
    pub path: Option<PathBuf>,
    /// SVG markup copied as text.
    pub svg_text: Option<String>,
    /// Optional small link favicon decode: `(path, target_px, is_light_theme, explicit_theme_variant)`.
    pub favicon: Option<(PathBuf, u32, bool, bool)>,
    /// Decode box in physical px.
    pub box_w: u32,
    pub box_h: u32,
    /// Source dimensions when already known (image header).
    pub src_dims: Option<(u32, u32)>,
}

/// A decoded preview raster (straight RGBA8) plus the facts learned while decoding.
#[derive(Debug, Default)]
pub struct LoadResult {
    pub generation: u64,
    pub pixels: Option<Thumbnail>,
    /// Small theme-adapted site favicon for Link previews.
    pub favicon_pixels: Option<Thumbnail>,
    pub media: Option<MediaFacts>,
    /// SVG markup read from a file.
    pub markup: Option<String>,
    pub error: Option<String>,
}

/// Image dimensions from the file header only (no pixel decode).
pub fn image_dimensions(path: &Path) -> Option<(u32, u32)> {
    use image::ImageDecoder;

    let reader = image::ImageReader::open(path).ok()?.with_guessed_format().ok()?;
    let mut decoder = reader.into_decoder().ok()?;
    let (width, height) = decoder.dimensions();
    match decoder.orientation().ok().map(|orientation| orientation.to_exif()) {
        Some(5..=8) => Some((height, width)),
        _ => Some((width, height)),
    }
}

/// Decode `path` to fit `side` pixels on its longest side, bounded.
///
/// PNG, JPEG, GIF (first frame), BMP, WebP and ICO use the shelf's own decoder: no full-size
/// raster for large PNGs and JPEGs, EXIF orientation, ICC profiles converted to sRGB, and no
/// Shell thumbnail stack (about 4 MiB while open, DLLs loaded for the life of the process).
/// Other formats (HEIC, TIFF, camera RAW, …), CMYK JPEGs and unusual colour encodings use the
/// Shell provider, which also handles video posters.
pub fn decode_bounded(path: &Path, side: u32) -> io::Result<Thumbnail> {
    decode_bounded_box(path, side, side)
}

/// Decode `path` to fit directly within `box_w` × `box_h` physical pixels without upscaling.
pub fn decode_bounded_box(path: &Path, box_w: u32, box_h: u32) -> io::Result<Thumbnail> {
    let box_w = box_w.clamp(1, 4096);
    let box_h = box_h.clamp(1, 4096);
    if let Some(picture) = cloudwind_shelf_core::locked_picture(path) {
        return cloudwind_shelf_core::thumbs::decode_picture_bytes(&picture, 4096);
    }
    cloudwind_shelf_core::thumbs::decode_preview_image_box(path, box_w, box_h)
        .or_else(|_| decode_platform_thumbnail(path, box_w.max(box_h)))
}

fn decode_favicon(path: &Path) -> io::Result<Thumbnail> {
    match cloudwind_shelf_core::locked_picture(path) {
        Some(picture) => cloudwind_shelf_core::thumbs::decode_picture_bytes(&picture, 1024),
        None => cloudwind_shelf_core::thumbs::decode_thumbnail(path, 256),
    }
}

fn decode_platform_thumbnail(path: &Path, side: u32) -> io::Result<Thumbnail> {
    #[cfg(any(windows, target_os = "linux"))]
    {
        if let Ok(image) = cloudwind_platform::shell_thumbnail(path, side) {
            let (w, h) = (image.width, image.height);
            if let Some(rgba) = Thumbnail::from_raw(w, h, image.rgba) {
                return Ok(rgba);
            }
        }
    }
    cloudwind_shelf_core::thumbs::decode_thumbnail(path, side)
}

/// Rasterize SVG markup to fit `box_w` x `box_h` (physical px), keeping its aspect ratio.
pub fn rasterize_svg(markup: &[u8], box_w: u32, box_h: u32) -> io::Result<Thumbnail> {
    let invalid = |e: String| io::Error::new(io::ErrorKind::InvalidData, e);
    let options = resvg::usvg::Options::default();
    let tree = resvg::usvg::Tree::from_data(markup, &options).map_err(|e| invalid(e.to_string()))?;
    let size = tree.size();
    let (sw, sh) = (size.width().max(1.0), size.height().max(1.0));
    let scale = (box_w.max(1) as f32 / sw).min(box_h.max(1) as f32 / sh);
    let w = ((sw * scale).round() as u32).clamp(1, 4096);
    let h = ((sh * scale).round() as u32).clamp(1, 4096);
    let mut pixmap =
        resvg::tiny_skia::Pixmap::new(w, h).ok_or_else(|| invalid("empty SVG raster".into()))?;
    resvg::render(
        &tree,
        resvg::tiny_skia::Transform::from_scale(w as f32 / sw, h as f32 / sh),
        &mut pixmap.as_mut(),
    );
    // tiny-skia pixels are premultiplied; Slint's RGBA8 images are straight.
    let mut data = pixmap.take();
    for px in data.chunks_exact_mut(4) {
        let a = px[3];
        if a != 0 && a != 255 {
            for c in &mut px[..3] {
                *c = ((u16::from(*c) * 255 + u16::from(a) / 2) / u16::from(a)).min(255) as u8;
            }
        }
    }
    Thumbnail::from_raw(w, h, data).ok_or_else(|| invalid("SVG raster size".into()))
}

/// Read at most `max` bytes of a text file (SVG markup).
pub fn read_capped(path: &Path, max: u64) -> io::Result<Vec<u8>> {
    let file = std::fs::File::open(path)?;
    if file.metadata()?.len() > max {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "file too large to preview"));
    }
    let mut bytes = Vec::new();
    file.take(max + 1).read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// Run a job. Blocking: call from a worker thread (or inline in tests and screenshots).
pub fn run_job(job: &LoadJob) -> LoadResult {
    let mut result = LoadResult {
        generation: job.generation,
        ..LoadResult::default()
    };
    let outcome: io::Result<()> = (|| {
        match job.kind {
            PreviewKind::Image => {
                let path = job.path.as_deref().ok_or_else(missing)?;
                result.pixels = Some(decode_bounded_box(path, job.box_w, job.box_h)?);
            }
            PreviewKind::Link => {
                if let Some((ref fav_path, target_px, is_light, explicit)) = job.favicon {
                    if let Ok(fav) = decode_favicon(fav_path) {
                        result.favicon_pixels = Some(crate::placeholder::prepare_favicon(
                            fav, target_px, is_light, explicit,
                        ));
                    }
                }
                if let Some(path) = job.path.as_deref() {
                    result.pixels = Some(decode_bounded_box(path, job.box_w, job.box_h)?);
                }
            }
            PreviewKind::Video => {
                let path = job.path.as_deref().ok_or_else(missing)?;
                let facts = media_facts(path);
                let dims = facts.filter(|f| f.width > 0 && f.height > 0).map(|f| (f.width, f.height));
                let side = fit_side(dims, job.box_w, job.box_h);
                result.media = facts;
                // A video without a thumbnail provider still previews its facts.
                result.pixels = decode_platform_thumbnail(path, side.clamp(1, 4096)).ok();
            }
            PreviewKind::Svg => {
                let bytes = match (&job.svg_text, &job.path) {
                    (Some(text), _) => text.as_bytes().to_vec(),
                    (None, Some(path)) => {
                        let bytes = read_capped(path, MAX_SVG_BYTES)?;
                        let text = String::from_utf8_lossy(&bytes);
                        let (shown, _) = truncate_chars(&text, MAX_PREVIEW_CHARS);
                        result.markup = Some(shown.to_owned());
                        bytes
                    }
                    (None, None) => return Err(missing()),
                };
                if bytes.len() as u64 <= MAX_SVG_BYTES {
                    result.pixels = Some(rasterize_svg(&bytes, job.box_w, job.box_h)?);
                }
            }
            PreviewKind::Text | PreviewKind::Color | PreviewKind::Secret | PreviewKind::File => {}
        }
        Ok(())
    })();
    if let Err(err) = outcome {
        result.error = Some(err.to_string());
    }
    result
}

fn missing() -> io::Error {
    io::Error::new(io::ErrorKind::NotFound, "file is unavailable")
}

fn media_facts(path: &Path) -> Option<MediaFacts> {
    #[cfg(any(windows, target_os = "linux"))]
    {
        cloudwind_platform::media_info(path).map(|m| MediaFacts {
            width: m.width,
            height: m.height,
            duration_ms: m.duration_ms,
        })
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        let _ = path;
        None
    }
}

/// `"1:05"`, `"12:03"` or `"1:02:03"`.
pub fn format_duration(ms: u64) -> String {
    let secs = ms / 1000;
    let (h, m, s) = (secs / 3600, (secs / 60) % 60, secs % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cloudwind_shelf_core::{ItemId, Lane, NewItem, Origin};

    fn item(new: NewItem) -> Item {
        Item::from_new(ItemId("x".into()), new)
    }

    #[test]
    fn classifies_previewable_kinds() {
        let pc = || Origin::pc(None);
        let text = item(NewItem::from_text(Lane::Clipboard, "hello", pc(), 1));
        assert_eq!(classify(&text), Some(PreviewKind::Text));
        let color = item(NewItem::from_text(Lane::Clipboard, "#c19afa", pc(), 1));
        assert_eq!(classify(&color), Some(PreviewKind::Color));
        let link = item(NewItem::from_text(Lane::Clipboard, "https://example.com", pc(), 1));
        assert_eq!(classify(&link), Some(PreviewKind::Link));
        let svg = item(NewItem::from_text(
            Lane::Clipboard,
            "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 24 24\"><path d=\"M0 0h24v24H0z\"/></svg>",
            pc(),
            1,
        ));
        assert_eq!(classify(&svg), Some(PreviewKind::Svg));
        let file = |name: &str, mime: &str| {
            item(NewItem::from_file(Lane::Clipboard, PathBuf::from(name), 10, mime, None, pc(), 1))
        };
        assert_eq!(classify(&file("a.png", "image/png")), Some(PreviewKind::Image));
        assert_eq!(classify(&file("a.svg", "image/svg+xml")), Some(PreviewKind::Svg));
        assert_eq!(classify(&file("a.mp4", "video/mp4")), Some(PreviewKind::Video));
        assert_eq!(classify(&file("a.pdf", "application/pdf")), Some(PreviewKind::File));
        assert_eq!(classify(&file("a.zip", "application/zip")), Some(PreviewKind::File));
    }

    #[test]
    fn link_facts_default_to_a_preview_image_and_no_description() {
        use cloudwind_shelf_core::LinkMeta;
        assert_eq!(LinkImageKind::parse(None), LinkImageKind::Preview);
        assert_eq!(LinkImageKind::parse(Some("preview")), LinkImageKind::Preview);
        assert_eq!(LinkImageKind::parse(Some("poster")), LinkImageKind::Preview, "unknown kind");
        assert_eq!(LinkImageKind::parse(Some(" Favicon ")), LinkImageKind::Favicon);

        let pc = Origin::pc(None);
        let mut link = item(NewItem::from_text(Lane::Clipboard, " https://www.dribbble.com/shots/1 ", pc, 1));
        let bare = link_facts(&link).unwrap();
        assert_eq!(bare.url, "https://www.dribbble.com/shots/1");
        assert_eq!(bare.host, "dribbble.com");
        assert!(!bare.has_thumbnail());
        assert_eq!((bare.title, bare.description, bare.image), (None, None, None));

        // Legacy metadata has neither field: the image is a preview, no description.
        link.link_meta = Some(LinkMeta {
            title: Some("  Mountain   poster \n".into()),
            image: Some(PathBuf::from("link-unit-a.png")),
            fetched_at: 1,
            ..LinkMeta::default()
        });
        let facts = link_facts(&link).unwrap();
        assert_eq!(facts.title.as_deref(), Some("Mountain poster"));
        assert_eq!(facts.description, None);
        assert_eq!(facts.image_kind, LinkImageKind::Preview);
        assert!(facts.has_thumbnail());

        // A favicon and a long description.
        let long = format!("A  long\ndescription {}", "word ".repeat(100));
        let meta = link.link_meta.as_mut().unwrap();
        meta.description = Some(long);
        meta.image_kind = cloudwind_shelf_core::LinkImageKind::Favicon;
        let facts = link_facts(&link).unwrap();
        assert!(!facts.has_thumbnail(), "a favicon is a logo, not a thumbnail");
        let desc = facts.description.unwrap();
        assert!(desc.starts_with("A long description word"));
        assert!(desc.ends_with('…'));
        assert!(desc.chars().count() <= MAX_LINK_DESCRIPTION_CHARS + 1);

        // With link previews disabled, the stored preview image is hidden while title/description stay.
        let hidden = link_facts_with_previews(&link, false).unwrap();
        assert_eq!(hidden.host, "dribbble.com");
        assert_eq!(hidden.title.as_deref(), Some("Mountain poster"));
        assert!(hidden.description.is_some());
        assert_eq!(hidden.image, None);
        assert!(!hidden.has_thumbnail());
    }

    #[test]
    fn link_bodies_follow_the_image_and_description() {
        let layout = top_layout();
        let content_w = layout.panel_width() - 2.0 * PANEL_PAD;
        assert_eq!(description_lines(None, content_w), 0);
        assert_eq!(description_lines(Some("Short"), content_w), 1);
        assert_eq!(description_lines(Some(&"long words ".repeat(80)), content_w), 2);

        let compact = panel_size(&layout, BodySpec::LinkCompact(0), false);
        let compact2 = panel_size(&layout, BodySpec::LinkCompact(2), false);
        // 680 / 920 = 73.9% < 90%: stays cleanly centered at 680px.
        assert_eq!(compact.width, QL_WIDTH_MEDIUM);
        assert_eq!(compact.height, (chrome_height(false) + link_compact_h(0)).round());
        assert_eq!(compact2.height - compact.height, LINK_GAP + 2.0 * LINK_DESC_LINE_H);

        let wide = panel_size(&layout, BodySpec::LinkThumb(Some((1200, 400)), 2), false);
        // 760 / 920 = 82.6% < 90%: stays cleanly centered at 760px.
        assert_eq!(wide.width, QL_WIDTH_WIDE);
        let expected = LINK_THUMB_H + link_text_h(2) + chrome_height(false);
        assert!((wide.height - expected.round()).abs() <= 1.0);
        assert!(wide.height > compact2.height);
        let tall = panel_size(&layout, BodySpec::LinkThumb(Some((600, 3000)), 1), false);
        assert!(tall.height <= layout.max_panel_height());
        let wide_content_w = wide.width - 2.0 * PANEL_PAD;
        let (bw, bh) = link_media_box(wide, 2, 2.0);
        assert_eq!(bw, (wide_content_w * 2.0).round() as u32);
        assert!((bh as f32 - LINK_THUMB_H * 2.0).abs() <= 2.0);
    }

    #[test]
    fn svg_detection_skips_prolog_and_rejects_html() {
        assert!(looks_like_svg("  <?xml version=\"1.0\"?>\n<svg width=\"1\"></svg>"));
        assert!(looks_like_svg("<!-- icon --><svg/>"));
        assert!(looks_like_svg("<svg viewBox=\"0 0 1 1\"><g/></svg>\n"));
        assert!(!looks_like_svg("<div><svg></svg></div>"));
        assert!(!looks_like_svg("svg is a format"));
        assert!(!looks_like_svg("<svg unfinished"));
    }

    #[test]
    fn hex_converts_to_rgb_cmyk_hsl() {
        let c = ColorFormats::from_hex("#C19AFA").unwrap();
        assert_eq!(c.hex, "#C19AFA");
        assert_eq!(c.rgb_text, "rgb(193, 154, 250)");
        assert_eq!(c.cmyk, "cmyk(23%, 38%, 0%, 2%)");
        assert_eq!(c.hsl, "hsl(264, 91%, 79%)");
        assert!(c.prefers_dark_text());

        let black = ColorFormats::from_hex("000").unwrap();
        assert_eq!(black.hex, "#000000");
        assert_eq!(black.cmyk, "cmyk(0%, 0%, 0%, 100%)");
        assert_eq!(black.hsl, "hsl(0, 0%, 0%)");
        assert!(!black.prefers_dark_text());

        let white = ColorFormats::from_hex("#ffffff").unwrap();
        assert_eq!(white.cmyk, "cmyk(0%, 0%, 0%, 0%)");
        assert_eq!(white.hsl, "hsl(0, 0%, 100%)");

        let red = ColorFormats::from_hex("#FF0000").unwrap();
        assert_eq!(red.cmyk, "cmyk(0%, 100%, 100%, 0%)");
        assert_eq!(red.hsl, "hsl(0, 100%, 50%)");
        let teal = ColorFormats::from_hex("#2A28AB").unwrap();
        assert_eq!(teal.rgb_text, "rgb(42, 40, 171)");
        assert_eq!(teal.hsl, "hsl(241, 62%, 41%)");
        assert_eq!(teal.cmyk, "cmyk(75%, 77%, 0%, 33%)");

        let alpha = ColorFormats::from_hex("#FF000080").unwrap();
        assert_eq!(alpha.hex, "#FF000080");
        assert_eq!(alpha.rgb_text, "rgba(255, 0, 0, 0.502)");
        assert_eq!(alpha.hsl, "hsla(0, 100%, 50%, 0.502)");
        assert_eq!(ColorFormats::from_hex("#abcd").unwrap().alpha, 0xdd);

        assert!(ColorFormats::from_hex("#12345").is_none());
        assert!(ColorFormats::from_hex("#gggggg").is_none());
        assert!(ColorFormats::from_hex("").is_none());
    }

    fn top_layout() -> ShelfLayout {
        ShelfLayout {
            vertical: false,
            shelf_along: 920.0,
            shelf_depth: 222.0,
            canvas_depth: 238.0,
            work_depth: 1040.0,
        }
    }

    #[test]
    fn media_height_follows_aspect_ratio_with_clamps() {
        let layout = top_layout();
        // On a 920px shelf, 850px / 920px = 92.4% >= 90% so media snaps flush to 920px.
        let content_w = layout.shelf_along - 2.0 * PANEL_PAD;
        let chrome = chrome_height(true);

        // 2:1 landscape: natural height at snapped shelf width (920px).
        let landscape = panel_size(&layout, BodySpec::Media(Some((2000, 1000))), true);
        assert_eq!(landscape.width, layout.shelf_along);
        assert_eq!(landscape.height, (content_w / 2.0 + chrome).round());

        // On a 1050px shelf, 850px / 1050px = 81% < 90% so media stays centered at 850px.
        let extra_wide = ShelfLayout {
            shelf_along: 1050.0,
            ..layout
        };
        let centered = panel_size(&extra_wide, BodySpec::Media(Some((2000, 1000))), true);
        assert_eq!(centered.width, QL_WIDTH_MEDIA);

        // On a 920px shelf, 560px compact types (< 90%) stay centered at 560px.
        assert_eq!(panel_size(&layout, BodySpec::Color, false).width, QL_WIDTH_COMPACT);

        // Very wide: clamped up to the minimum body.
        let banner = panel_size(&layout, BodySpec::Media(Some((10_000, 100))), true);
        assert_eq!(banner.height, (MIN_MEDIA_H + chrome).round());

        // Portrait: clamped to MAX_PANEL_H.
        let portrait = panel_size(&layout, BodySpec::Media(Some((1000, 3000))), true);
        assert_eq!(portrait.height, MAX_PANEL_H);

        // A short work area wins over the panel maximum.
        let short = ShelfLayout {
            work_depth: 600.0,
            ..layout
        };
        let tall = panel_size(&short, BodySpec::Media(Some((1000, 3000))), true);
        let room = 600.0 - 238.0 - PANEL_GAP - WORK_MARGIN;
        assert_eq!(tall.height, room.round());
        assert!(238.0 + short.reserve_for(tall) <= 600.0);

        // 1280x720 at 200%: the panel keeps a usable height and lies over the cards, still
        // inside the screen.
        let low = ShelfLayout {
            work_depth: 336.0,
            ..layout
        };
        let p = panel_size(&low, BodySpec::Media(Some((1000, 3000))), true);
        assert_eq!(p.height, MIN_USABLE_H);
        assert!(low.canvas_depth + low.reserve_for(p) <= 336.0);
        assert!(p.height + WORK_MARGIN < 336.0);

        // Unknown size: 16:9 fills the snapped shelf width cleanly.
        let unknown = panel_size(&layout, BodySpec::Media(None), true);
        assert_eq!(unknown.height, (content_w * 9.0 / 16.0 + chrome).round());
    }

    #[test]
    fn fixed_heights_and_side_panels() {
        let layout = top_layout();
        assert_eq!(
            panel_size(&layout, BodySpec::Color, false).height,
            (COLOR_BODY_H + chrome_height(false)).round()
        );
        assert_eq!(
            panel_size(&layout, BodySpec::Svg, false).height,
            (SVG_BODY_H + chrome_height(false)).round()
        );
        assert_eq!(
            panel_size(&layout, BodySpec::Text(1), false).height,
            (TEXT_MIN_H + chrome_height(false)).round()
        );
        assert_eq!(
            panel_size(&layout, BodySpec::Text(400), false).height,
            (TEXT_MAX_H + chrome_height(false)).round()
        );

        let side = ShelfLayout {
            vertical: true,
            shelf_along: 960.0,
            shelf_depth: 212.0,
            canvas_depth: 228.0,
            work_depth: 1920.0,
        };
        // Side shelves follow the exact same width, height, and per-element sizing rules as top/bottom.
        let p = panel_size(&side, BodySpec::Media(Some((1000, 3000))), true);
        assert_eq!(p.width, QL_WIDTH_MEDIA);
        assert_eq!(p.height, MAX_PANEL_H);
        assert_eq!(side.reserve_for(p), PANEL_GAP + QL_WIDTH_MEDIA);

        let top_wide = ShelfLayout {
            shelf_along: 1080.0,
            ..layout
        };
        for (spec, footer, expected_w) in [
            (BodySpec::Color, false, QL_WIDTH_COMPACT),
            (BodySpec::Svg, false, QL_WIDTH_COMPACT),
            (BodySpec::File, false, QL_WIDTH_COMPACT),
            (BodySpec::Text(2), false, QL_WIDTH_TEXT_SHORT),
            (BodySpec::Text(8), false, QL_WIDTH_MEDIA),
            (BodySpec::LinkCompact(1), false, QL_WIDTH_MEDIUM),
            (BodySpec::LinkThumb(Some((1200, 630)), 1), false, QL_WIDTH_WIDE),
            (BodySpec::Media(Some((1600, 900))), true, QL_WIDTH_MEDIA),
            (
                BodySpec::Editor {
                    is_new: true,
                    body_editable: true,
                    preferred_w: QL_WIDTH_MEDIA,
                    media_dims: None,
                    base_body_h: 0.0,
                },
                false,
                QL_WIDTH_MEDIA,
            ),
        ] {
            let side_sz = panel_size(&side, spec, footer);
            let top_sz = panel_size(&top_wide, spec, footer);
            assert_eq!(side_sz.width, expected_w, "side width mismatch for {spec:?}");
            assert_eq!(side_sz, top_sz, "side vs top mismatch for {spec:?}");
        }

        let narrow = ShelfLayout {
            work_depth: 500.0,
            ..side
        };
        assert_eq!(narrow.panel_width(), (500.0 - 228.0 - PANEL_GAP - WORK_MARGIN).max(SIDE_PANEL_MIN_W));
        assert_eq!(side.reserve_for(PanelSize { width: 0.0, height: 0.0 }), 0.0);

        // Vertical 1080x1920 at 200% DPI (540 logical px wide) with a 328px side shelf:
        // panel width must clamp inside remaining work_depth instead of overflowing.
        let vertical_200 = ShelfLayout {
            vertical: true,
            shelf_along: 900.0,
            shelf_depth: 312.0,
            canvas_depth: 328.0,
            work_depth: 540.0,
        };
        let vp = panel_size(&vertical_200, BodySpec::Media(Some((1600, 900))), true);
        assert!(
            vertical_200.canvas_depth + vertical_200.reserve_for(vp) <= vertical_200.work_depth,
            "vertical preview overflowed 540px work_depth: {vp:?}"
        );

        // Shallow laptop (1366x768 @ 175%, work_depth ~ 411 logical px, large shelf canvas 270px):
        // top preview height must clamp inside work_depth instead of getting cropped off-screen.
        let shallow_175 = ShelfLayout {
            vertical: false,
            shelf_along: 708.0,
            shelf_depth: 254.0,
            canvas_depth: 270.0,
            work_depth: 411.0,
        };
        let sp = panel_size(&shallow_175, BodySpec::Media(Some((1000, 3000))), true);
        assert!(
            shallow_175.canvas_depth + shallow_175.reserve_for(sp) <= shallow_175.work_depth,
            "shallow preview overflowed 411px work_depth: {sp:?}"
        );
    }

    #[test]
    fn fit_side_never_upscales() {
        assert_eq!(fit_side(Some((3840, 2160)), 896, 504), 896);
        assert_eq!(fit_side(Some((1000, 3000)), 896, 500), 500);
        assert_eq!(fit_side(Some((64, 32)), 896, 504), 64);
        assert_eq!(fit_side(None, 896, 504), 896);
        assert_eq!(
            media_box(PanelSize { width: 850.0, height: 568.0 }, true, 1.5),
            (((850.0 - 2.0 * PANEL_PAD) * 1.5_f32).round() as u32, ((568.0 - chrome_height(true)) * 1.5_f32).round() as u32)
        );
    }

    #[test]
    fn text_helpers() {
        assert_eq!(truncate_chars("héllo", 3), ("hél", true));
        assert_eq!(truncate_chars("hi", 3), ("hi", false));
        assert_eq!(estimate_lines("a", 640.0), 1);
        assert_eq!(estimate_lines("a\nb\nc", 640.0), 3);
        assert_eq!(estimate_lines(&"x".repeat(250), 640.0), 3);
        assert_eq!(estimate_lines(&"x".repeat(300), 640.0), 4);
        assert_eq!(format_duration(65_000), "1:05");
        assert_eq!(format_duration(3_723_000), "1:02:03");

        // Chunking and dual capping (chars + lines).
        let many_lines = (0..1_000)
            .map(|i| format!("line {i}"))
            .collect::<Vec<_>>()
            .join("\r\n");
        let prep = prepare_preview_text(&many_lines);
        assert!(prep.truncated_by_lines);
        assert!(!prep.truncated_by_chars);
        assert_eq!(prep.total_lines, 1_000);
        assert_eq!(prep.shown.lines().count(), MAX_PREVIEW_LINES);
        assert!(prep.chunks.len() >= MAX_PREVIEW_LINES / PREVIEW_CHUNK_LINES);
        assert!(prep.chunks.iter().all(|c| c.lines().count() <= PREVIEW_CHUNK_LINES));
        assert!(prep.chunks.iter().all(|c| c.chars().count() <= PREVIEW_CHUNK_CHARS));

        let minified_html = format!("<div>{}</div>", "a".repeat(30_000));
        let prep_html = prepare_preview_text(&minified_html);
        assert!(prep_html.truncated_by_chars);
        assert_eq!(prep_html.shown.chars().count(), MAX_PREVIEW_CHARS);
        assert_eq!(prep_html.chunks.len(), MAX_PREVIEW_CHARS / PREVIEW_CHUNK_CHARS);
        assert!(looks_like_code_or_markup(&minified_html));
        assert!(!looks_like_code_or_markup("Quarterly launch plan for Q4."));

        // Editor geometry expands to full media width (snapping to shelf when within 90%)
        // and stays clamped inside work area.
        let layout = top_layout();
        let ed = panel_size(
            &layout,
            BodySpec::Editor {
                is_new: true,
                body_editable: true,
                preferred_w: QL_WIDTH_MEDIA,
                media_dims: None,
                base_body_h: 0.0,
            },
            false,
        );
        assert_eq!(ed.width, layout.shelf_along);
        assert!(ed.height <= layout.max_panel_height());
        assert!(ed.height >= 350.0);

        // On a wide shelf where QL_WIDTH_MEDIA is below the 90% snap threshold, width stays QL_WIDTH_MEDIA.
        let wide_layout = ShelfLayout {
            shelf_along: 1200.0,
            ..layout
        };
        let ed_wide = panel_size(
            &wide_layout,
            BodySpec::Editor {
                is_new: true,
                body_editable: true,
                preferred_w: QL_WIDTH_MEDIA,
                media_dims: None,
                base_body_h: 0.0,
            },
            false,
        );
        assert_eq!(ed_wide.width, QL_WIDTH_MEDIA);

        let ren = panel_size(
            &layout,
            BodySpec::Editor {
                is_new: false,
                body_editable: false,
                preferred_w: QL_WIDTH_COMPACT,
                media_dims: None,
                base_body_h: FILE_BODY_H,
            },
            false,
        );
        assert_eq!(ren.width, QL_WIDTH_COMPACT);
        assert!(ren.height < ed.height);
    }

    #[test]
    fn motion_opens_installs_and_closes() {
        let mut m = PreviewMotion::default();
        assert!(m.is_closed());
        m.request(300.0);
        assert!(m.is_open());
        assert_eq!(m.height(), 300.0);
        // Not installed until the content is ready.
        let s = m.advance(50.0);
        assert!(!s.install && s.running);
        m.content_ready();
        let s = m.advance(1.0);
        assert!(s.install, "content swaps in as soon as it is ready on a fresh open");
        let s = m.finish();
        assert!(!s.running);
        assert_eq!(m.reveal(), 1.0);
        assert_eq!(m.content(), 1.0);

        m.close();
        assert!(!m.is_open());
        let s = m.advance(CLOSE_MS / 2.0);
        assert!(!s.closed && s.running);
        let s = m.advance(CLOSE_MS);
        assert!(s.closed && !s.running);
        assert!(m.is_closed());
    }

    #[test]
    fn motion_switch_fades_out_before_installing() {
        let mut m = PreviewMotion::default();
        m.request(300.0);
        m.content_ready();
        m.finish();

        // Switch to a taller item: the old body fades out first.
        m.request(500.0);
        m.content_ready();
        let s = m.advance(FADE_OUT_MS / 3.0);
        assert!(!s.install && s.running);
        assert!(m.content() < 1.0 && m.content() > 0.0);
        assert!(m.height() > 300.0 && m.height() < 500.0);
        let s = m.advance(FADE_OUT_MS);
        assert!(s.install);
        assert_eq!(m.content(), 0.0);
        m.finish();
        assert_eq!(m.content(), 1.0);
        assert_eq!(m.height(), 500.0);

        // A switch whose content is slow keeps the faded body until it arrives.
        m.request(400.0);
        let s = m.advance(FADE_OUT_MS * 2.0);
        assert!(!s.install);
        assert_eq!(m.content(), 0.0);
        m.content_ready();
        assert!(m.advance(16.0).install);
    }

    #[test]
    fn motion_reopen_during_close_and_close_during_open() {
        let mut m = PreviewMotion::default();
        m.request(300.0);
        m.content_ready();
        m.advance(OPEN_MS / 2.0);
        m.close();
        let s = m.finish();
        assert!(s.closed);
        assert!(m.is_closed());

        m.request(300.0);
        m.content_ready();
        m.finish();
        m.close();
        m.advance(CLOSE_MS / 2.0);
        // Reopening mid-close slides back out from where it is.
        m.request(320.0);
        assert!(m.is_open());
        assert!(m.reveal() > 0.0 && m.reveal() < 1.0);
        m.content_ready();
        let s = m.finish();
        assert!(!s.closed);
        assert_eq!(m.reveal(), 1.0);
    }

    #[test]
    fn svg_rasterizes_inside_its_box() {
        let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 12"><rect width="24" height="12" fill="red"/></svg>"#;
        let px = rasterize_svg(svg, 200, 200).unwrap();
        assert_eq!((px.width(), px.height()), (200, 100));
        assert_eq!(px.get_pixel(10, 10).0, [255, 0, 0, 255]);
        assert!(rasterize_svg(b"<svg", 10, 10).is_err());
    }
}
