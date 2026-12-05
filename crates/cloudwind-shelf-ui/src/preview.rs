//! The preview panel attached to the shelf: which items preview and how, the colour formats,
//! the panel's size, its open / switch / close motion, and the bounded decode that feeds it.
//!
//! Everything here is pure (no Slint window), so the state machine and the geometry are unit
//! tested on any platform. `lib.rs` wires it to the window; `docs/SHELF_PREVIEW.md` has the
//! interaction mapping and the memory design.

use std::{
    fs::File,
    io::{self, BufReader, Read},
    path::{Path, PathBuf},
};

use cloudwind_shelf_core::{thumbs::Thumbnail, Item, Kind, Payload};
use slint::{Rgba8Pixel, SharedPixelBuffer};

/// What the panel shows for an item. Files other than images and videos have no preview.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreviewKind {
    Image,
    Video,
    Svg,
    Text,
    Color,
    Link,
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

/// The preview for `item`, or `None` when it has none (files other than images and videos).
pub fn classify(item: &Item) -> Option<PreviewKind> {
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
        (Kind::Video, Payload::File { .. }) => Some(PreviewKind::Video),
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
        image: meta.and_then(|m| m.image.clone()),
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

fn is_svg_file(name: &str, mime: &str) -> bool {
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
        let alpha_text = format_alpha(a);
        let (hex, rgb_text, hsl) = if a == 255 {
            (
                format!("#{r:02X}{g:02X}{b:02X}"),
                format!("rgb({r}, {g}, {b})"),
                format!("hsl({h}, {s}%, {l}%)"),
            )
        } else {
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

    /// Whether dark text reads better than white on this swatch.
    pub fn prefers_dark_text(&self) -> bool {
        let (r, g, b) = self.rgb;
        let lum = 0.2126 * f32::from(r) + 0.7152 * f32::from(g) + 0.0722 * f32::from(b);
        lum > 150.0
    }
}

fn format_alpha(a: u8) -> String {
    let v = (f32::from(a) / 255.0 * 100.0).round() / 100.0;
    let s = format!("{v:.2}");
    s.trim_end_matches('0').trim_end_matches('.').to_owned()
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

/// Space between the shelf body and the panel (logical px).
pub const PANEL_GAP: f32 = 8.0;
/// Inner padding of the panel.
pub const PANEL_PAD: f32 = 12.0;
/// The header row (chips and buttons).
pub const HEADER_H: f32 = 28.0;
/// Between the header and the body.
pub const HEADER_GAP: f32 = 10.0;
/// The file-name line under media and SVG files (with its gap above).
pub const FOOTER_H: f32 = 28.0;
/// Media (images, videos) never get shorter or taller than these, before the work-area limit.
pub const MIN_MEDIA_H: f32 = 120.0;
pub const MAX_PANEL_H: f32 = 620.0;
/// Fixed bodies.
pub const COLOR_BODY_H: f32 = 128.0 + 10.0 + 4.0 * 20.0;
pub const SVG_RENDER_H: f32 = 150.0;
pub const SVG_MARKUP_H: f32 = 132.0;
pub const SVG_BODY_H: f32 = SVG_RENDER_H + 10.0 + 16.0 + SVG_MARKUP_H;
pub const TEXT_LINE_H: f32 = 18.0;
pub const TEXT_MIN_H: f32 = 3.0 * TEXT_LINE_H;
pub const TEXT_MAX_H: f32 = 16.0 * TEXT_LINE_H;
/// Side panels (left / right mounts) are this wide at most.
pub const SIDE_PANEL_MAX_W: f32 = 440.0;
pub const SIDE_PANEL_MIN_W: f32 = 240.0;
/// Room kept between the panel and the far edge of the work area.
pub const WORK_MARGIN: f32 = 16.0;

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
    /// Panel width: the notch width on top / bottom, a fixed column beside a side shelf.
    pub fn panel_width(&self) -> f32 {
        if self.vertical {
            let room = self.work_depth - self.canvas_depth - PANEL_GAP - WORK_MARGIN;
            room.clamp(SIDE_PANEL_MIN_W, SIDE_PANEL_MAX_W)
        } else {
            self.shelf_along.max(1.0)
        }
    }

    /// The tallest the panel may be: under / over the notch it shares the work area's depth with
    /// the shelf; beside a column it may be as tall as the column.
    pub fn max_panel_height(&self) -> f32 {
        let room = if self.vertical {
            self.shelf_along
        } else {
            self.work_depth - self.canvas_depth - PANEL_GAP - WORK_MARGIN
        };
        room.min(MAX_PANEL_H)
            .max(panel_chrome_height(self.panel_width(), true) + MIN_MEDIA_H.min(80.0))
    }

    /// Extra canvas depth (across the edge) for a panel of `size`.
    pub fn reserve_for(&self, size: PanelSize) -> f32 {
        if size.width <= 0.0 || size.height <= 0.0 {
            return 0.0;
        }
        PANEL_GAP + if self.vertical { size.width } else { size.height }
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

/// What decides the body's height.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum BodySpec {
    /// Width / height of the media; `None` until known (16:9 meanwhile).
    Media(Option<(u32, u32)>),
    Color,
    Svg,
    /// Estimated wrapped line count.
    Text(u32),
    /// A link with a preview image (its size once known) above the title, description lines
    /// (0–2) and URL.
    LinkThumb(Option<(u32, u32)>, u8),
    /// A link without a big image: logo (favicon or globe) beside the title and host, then the
    /// description lines (0–2) and URL.
    LinkCompact(u8),
}

/// Link text block: title, description lines and URL.
pub const LINK_TITLE_H: f32 = 20.0;
pub const LINK_DESC_LINE_H: f32 = 17.0;
pub const LINK_URL_H: f32 = 16.0;
pub const LINK_GAP: f32 = 6.0;
/// The logo row in the compact link body, and the favicon (or globe) size in it.
pub const LINK_LOGO: f32 = 44.0;
pub const LINK_FAVICON: f32 = 32.0;

/// Height of the text under a link's preview image.
pub fn link_text_h(desc_lines: u8) -> f32 {
    let desc = desc_lines.min(2) as f32;
    let desc_h = if desc > 0.0 { LINK_GAP + desc * LINK_DESC_LINE_H } else { 0.0 };
    LINK_TITLE_H + desc_h + LINK_GAP + LINK_URL_H
}

/// Height of the compact link body (logo row, description, URL).
pub fn link_compact_h(desc_lines: u8) -> f32 {
    let desc = desc_lines.min(2) as f32;
    let desc_h = if desc > 0.0 { 10.0 + desc * LINK_DESC_LINE_H } else { 0.0 };
    LINK_LOGO + desc_h + 10.0 + LINK_URL_H
}

/// Description lines to reserve: 0 without one, else 1 or 2 by an estimate at 12 px.
pub fn description_lines(description: Option<&str>, content_w: f32) -> u8 {
    match description {
        None => 0,
        Some(d) => estimate_lines(d, content_w).clamp(1, 2) as u8,
    }
}

/// The panel size for `spec` in `layout`, clamped so it always fits the work area.
pub fn panel_size(layout: &ShelfLayout, spec: BodySpec, footer: bool) -> PanelSize {
    let width = layout.panel_width();
    let content_w = (width - 2.0 * PANEL_PAD).max(1.0);
    let chrome = panel_chrome_height(width, footer);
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
        BodySpec::Text(lines) => (lines.max(1) as f32 * TEXT_LINE_H)
            .clamp(TEXT_MIN_H, TEXT_MAX_H)
            .min(max_body),
        BodySpec::LinkThumb(dims, desc) => {
            let text = 10.0 + link_text_h(desc);
            let max_media = (max_body - text).max(1.0);
            let (w, h) = dims.filter(|(w, h)| *w > 0 && *h > 0).unwrap_or((16, 9));
            let natural = content_w * h as f32 / w as f32;
            natural.clamp(MIN_MEDIA_H.min(max_media), max_media) + text
        }
        BodySpec::LinkCompact(desc) => link_compact_h(desc).min(max_body),
    };
    PanelSize {
        width,
        height: (body + chrome).round(),
    }
}

/// A rough wrapped line count for `text` in a body `content_w` px wide (12 px Segoe UI averages
/// about 6.4 px per character).
pub fn estimate_lines(text: &str, content_w: f32) -> u32 {
    let per_line = (content_w / 6.4).max(8.0) as usize;
    let mut lines = 0u32;
    for line in text.split('\n').take(64) {
        let chars = line.chars().count();
        lines = lines.saturating_add((chars.max(1).div_ceil(per_line)) as u32);
        if lines > 64 {
            break;
        }
    }
    lines
}

/// The decode box (physical px) for media in a panel of `size` at `scale`.
pub fn media_box(size: PanelSize, footer: bool, scale: f32) -> (u32, u32) {
    let scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    let w = (size.width - 2.0 * PANEL_PAD).max(1.0) * scale;
    let h = (size.height - panel_chrome_height(size.width, footer)).max(1.0) * scale;
    (w.round() as u32, h.round() as u32)
}

/// The decode box (physical px) for a link's preview image in a panel of `size`.
pub fn link_media_box(size: PanelSize, desc_lines: u8, scale: f32) -> (u32, u32) {
    let scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    let w = (size.width - 2.0 * PANEL_PAD).max(1.0) * scale;
    let h = (size.height - panel_chrome_height(size.width, false) - 10.0 - link_text_h(desc_lines))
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
    pub media: Option<MediaFacts>,
    /// SVG markup read from a file.
    pub markup: Option<String>,
    pub error: Option<String>,
}

/// Image dimensions from the file header only (no pixel decode).
pub fn image_dimensions(path: &Path) -> Option<(u32, u32)> {
    let reader = image::ImageReader::open(path).ok()?.with_guessed_format().ok()?;
    reader.into_dimensions().ok()
}

/// Decode `path` to fit `side` pixels on its longest side, bounded.
///
/// This is the single seam for bounded decoding: on Windows it asks the Shell (WIC decoders
/// with scaled JPEG decode and the thumbnail cache, video posters through Media Foundation's
/// thumbnail provider); elsewhere, and as the fallback, it uses
/// `cloudwind_shelf_core::thumbs::decode_bounded_image`, which samples large non-interlaced
/// PNGs row by row instead of decoding the full raster.
pub fn decode_bounded(path: &Path, side: u32) -> io::Result<Thumbnail> {
    let side = side.clamp(1, 4096);
    #[cfg(windows)]
    {
        if let Ok(image) = cloudwind_platform::shell_thumbnail(path, side) {
            let (w, h) = (image.width, image.height);
            if let Some(rgba) = Thumbnail::from_raw(w, h, image.rgba) {
                return Ok(rgba);
            }
        }
    }
    cloudwind_shelf_core::thumbs::decode_bounded_image(path, side, side)
}

/// Stream-decode a non-interlaced still PNG directly into a Slint `SharedPixelBuffer`, using a
/// row-streaming area-average (box) filter when downscaling so neither a full-resolution raster
/// nor a second `Thumbnail` copy is ever allocated.
///
/// Returns `Ok(None)` for non-PNG files, interlaced PNGs, or animated PNGs so the caller can
/// fall back to `decode_bounded`.
fn decode_png_to_buffer(path: &Path, side: u32) -> io::Result<Option<SharedPixelBuffer<Rgba8Pixel>>> {
    let file = File::open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() || meta.len() < 8 || meta.len() > 32 * 1024 * 1024 {
        return Ok(None);
    }
    let mut reader = BufReader::new(file);
    let mut sig = [0u8; 8];
    if reader.read_exact(&mut sig).is_err() || sig != [137, 80, 78, 71, 13, 10, 26, 10] {
        return Ok(None);
    }
    use std::io::Seek;
    reader.rewind()?;

    let png_err = |e| io::Error::new(io::ErrorKind::InvalidData, e);
    let mut decoder = png::Decoder::new(reader);
    let header = decoder.read_header_info().map_err(png_err)?;
    let (src_w, src_h, interlaced) = (header.width, header.height, header.interlaced);
    if interlaced || src_w == 0 || src_h == 0 || src_w.max(src_h) > 16_384 {
        return Ok(None);
    }
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut png_reader = decoder.read_info().map_err(png_err)?;
    if png_reader.info().animation_control.is_some() {
        return Ok(None);
    }
    let (color_type, _) = png_reader.output_color_type();
    let channels = color_type.samples();
    if !matches!(channels, 1 | 2 | 3 | 4) {
        return Ok(None);
    }

    let side = side.clamp(1, 4096);
    let (out_w, out_h) = if src_w <= side && src_h <= side {
        (src_w, src_h)
    } else if src_w >= src_h {
        let h = ((u64::from(src_h) * u64::from(side) + u64::from(src_w) / 2) / u64::from(src_w))
            .max(1) as u32;
        (side, h)
    } else {
        let w = ((u64::from(src_w) * u64::from(side) + u64::from(src_h) / 2) / u64::from(src_h))
            .max(1) as u32;
        (w, side)
    };

    let mut buffer = SharedPixelBuffer::<Rgba8Pixel>::new(out_w, out_h);
    let dst = buffer.make_mut_bytes();
    let out_stride = (out_w as usize) * 4;

    if out_w == src_w && out_h == src_h {
        for y in 0..src_h as usize {
            let row = png_reader
                .next_row()
                .map_err(png_err)?
                .ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "missing PNG row"))?;
            let src = row.data();
            let dst_row = &mut dst[y * out_stride..(y + 1) * out_stride];
            match channels {
                4 => dst_row.copy_from_slice(&src[..out_stride]),
                3 => {
                    for (px, s) in dst_row.chunks_exact_mut(4).zip(src.chunks_exact(3)) {
                        px[0] = s[0];
                        px[1] = s[1];
                        px[2] = s[2];
                        px[3] = 255;
                    }
                }
                2 => {
                    for (px, s) in dst_row.chunks_exact_mut(4).zip(src.chunks_exact(2)) {
                        px[0] = s[0];
                        px[1] = s[0];
                        px[2] = s[0];
                        px[3] = s[1];
                    }
                }
                1 => {
                    for (px, &g) in dst_row.chunks_exact_mut(4).zip(src.iter()) {
                        px[0] = g;
                        px[1] = g;
                        px[2] = g;
                        px[3] = 255;
                    }
                }
                _ => unreachable!(),
            }
        }
        return Ok(Some(buffer));
    }

    // Streaming area-average (box) downscale: holds only one output accumulator row in memory.
    let src_w_usize = src_w as usize;
    let out_w_usize = out_w as usize;
    let x_spans: Vec<(usize, usize)> = (0..out_w_usize)
        .map(|dx| {
            let x0 = (dx * src_w_usize) / out_w_usize;
            let x1 = (((dx + 1) * src_w_usize) / out_w_usize)
                .max(x0 + 1)
                .min(src_w_usize);
            (x0, x1)
        })
        .collect();
    let mut accum = vec![[0u32; 4]; out_w_usize];
    let mut cur_src_y = 0usize;

    for dy in 0..out_h as usize {
        let y0 = (dy * src_h as usize) / out_h as usize;
        let y1 = (((dy + 1) * src_h as usize) / out_h as usize)
            .max(y0 + 1)
            .min(src_h as usize);
        while cur_src_y < y0 {
            let _ = png_reader
                .next_row()
                .map_err(png_err)?
                .ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "missing PNG row"))?;
            cur_src_y += 1;
        }
        accum.fill([0; 4]);
        let rows_in_band = (y1 - y0) as u32;
        while cur_src_y < y1 {
            let row = png_reader
                .next_row()
                .map_err(png_err)?
                .ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "missing PNG row"))?;
            let src = row.data();
            match channels {
                4 => {
                    for (&(x0, x1), acc) in x_spans.iter().zip(accum.iter_mut()) {
                        let (mut r, mut g, mut b, mut a) = (acc[0], acc[1], acc[2], acc[3]);
                        for px in src[x0 * 4..x1 * 4].chunks_exact(4) {
                            r += u32::from(px[0]);
                            g += u32::from(px[1]);
                            b += u32::from(px[2]);
                            a += u32::from(px[3]);
                        }
                        *acc = [r, g, b, a];
                    }
                }
                3 => {
                    for (&(x0, x1), acc) in x_spans.iter().zip(accum.iter_mut()) {
                        let (mut r, mut g, mut b) = (acc[0], acc[1], acc[2]);
                        for px in src[x0 * 3..x1 * 3].chunks_exact(3) {
                            r += u32::from(px[0]);
                            g += u32::from(px[1]);
                            b += u32::from(px[2]);
                        }
                        acc[0] = r;
                        acc[1] = g;
                        acc[2] = b;
                    }
                }
                2 => {
                    for (&(x0, x1), acc) in x_spans.iter().zip(accum.iter_mut()) {
                        let (mut g, mut a) = (acc[0], acc[3]);
                        for px in src[x0 * 2..x1 * 2].chunks_exact(2) {
                            g += u32::from(px[0]);
                            a += u32::from(px[1]);
                        }
                        acc[0] = g;
                        acc[3] = a;
                    }
                }
                1 => {
                    for (&(x0, x1), acc) in x_spans.iter().zip(accum.iter_mut()) {
                        let mut g = acc[0];
                        for &px in &src[x0..x1] {
                            g += u32::from(px);
                        }
                        acc[0] = g;
                    }
                }
                _ => unreachable!(),
            }
            cur_src_y += 1;
        }
        let dst_row = &mut dst[dy * out_stride..(dy + 1) * out_stride];
        match channels {
            4 => {
                for ((&(x0, x1), acc), px) in x_spans
                    .iter()
                    .zip(accum.iter())
                    .zip(dst_row.chunks_exact_mut(4))
                {
                    let count = rows_in_band * ((x1 - x0) as u32);
                    let half = count / 2;
                    px[0] = ((acc[0] + half) / count) as u8;
                    px[1] = ((acc[1] + half) / count) as u8;
                    px[2] = ((acc[2] + half) / count) as u8;
                    px[3] = ((acc[3] + half) / count) as u8;
                }
            }
            3 => {
                for ((&(x0, x1), acc), px) in x_spans
                    .iter()
                    .zip(accum.iter())
                    .zip(dst_row.chunks_exact_mut(4))
                {
                    let count = rows_in_band * ((x1 - x0) as u32);
                    let half = count / 2;
                    px[0] = ((acc[0] + half) / count) as u8;
                    px[1] = ((acc[1] + half) / count) as u8;
                    px[2] = ((acc[2] + half) / count) as u8;
                    px[3] = 255;
                }
            }
            2 => {
                for ((&(x0, x1), acc), px) in x_spans
                    .iter()
                    .zip(accum.iter())
                    .zip(dst_row.chunks_exact_mut(4))
                {
                    let count = rows_in_band * ((x1 - x0) as u32);
                    let half = count / 2;
                    let g = ((acc[0] + half) / count) as u8;
                    px[0] = g;
                    px[1] = g;
                    px[2] = g;
                    px[3] = ((acc[3] + half) / count) as u8;
                }
            }
            1 => {
                for ((&(x0, x1), acc), px) in x_spans
                    .iter()
                    .zip(accum.iter())
                    .zip(dst_row.chunks_exact_mut(4))
                {
                    let count = rows_in_band * ((x1 - x0) as u32);
                    let half = count / 2;
                    let g = ((acc[0] + half) / count) as u8;
                    px[0] = g;
                    px[1] = g;
                    px[2] = g;
                    px[3] = 255;
                }
            }
            _ => unreachable!(),
        }
    }

    Ok(Some(buffer))
}

/// Decode `path` to fit `side` pixels on its longest side directly into a Slint pixel buffer,
/// avoiding a second full-raster copy for PNGs.
pub(crate) fn decode_bounded_buffer(
    path: &Path,
    side: u32,
) -> io::Result<SharedPixelBuffer<Rgba8Pixel>> {
    let side = side.clamp(1, 4096);
    if let Ok(Some(buf)) = decode_png_to_buffer(path, side) {
        return Ok(buf);
    }
    let px = decode_bounded(path, side)?;
    let (w, h) = (px.width(), px.height());
    let buffer = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(px.as_raw(), w, h);
    drop(px);
    Ok(buffer)
}

/// Rasterize SVG markup directly into a Slint `SharedPixelBuffer` (zero intermediate pixmap).
pub(crate) fn rasterize_svg_buffer(
    markup: &[u8],
    box_w: u32,
    box_h: u32,
) -> io::Result<SharedPixelBuffer<Rgba8Pixel>> {
    let invalid = |e: String| io::Error::new(io::ErrorKind::InvalidData, e);
    let options = resvg::usvg::Options::default();
    let tree = resvg::usvg::Tree::from_data(markup, &options).map_err(|e| invalid(e.to_string()))?;
    let size = tree.size();
    let (sw, sh) = (size.width().max(1.0), size.height().max(1.0));
    let scale = (box_w.max(1) as f32 / sw).min(box_h.max(1) as f32 / sh);
    let w = ((sw * scale).round() as u32).clamp(1, 4096);
    let h = ((sh * scale).round() as u32).clamp(1, 4096);
    let mut buffer = SharedPixelBuffer::<Rgba8Pixel>::new(w, h);
    {
        let mut pixmap = resvg::tiny_skia::PixmapMut::from_bytes(buffer.make_mut_bytes(), w, h)
            .ok_or_else(|| invalid("empty SVG raster".into()))?;
        resvg::render(
            &tree,
            resvg::tiny_skia::Transform::from_scale(w as f32 / sw, h as f32 / sh),
            &mut pixmap,
        );
    }
    // tiny-skia pixels are premultiplied; Slint's RGBA8 images are straight.
    for px in buffer.make_mut_bytes().chunks_exact_mut(4) {
        let a = px[3];
        if a != 0 && a != 255 {
            for c in &mut px[..3] {
                *c = ((u16::from(*c) * 255 + u16::from(a) / 2) / u16::from(a)).min(255) as u8;
            }
        }
    }
    Ok(buffer)
}

/// A finished decode carrying Slint's `SharedPixelBuffer` directly (no `Thumbnail` copy).
#[derive(Default)]
pub(crate) struct LoadBufferResult {
    pub generation: u64,
    pub buffer: Option<SharedPixelBuffer<Rgba8Pixel>>,
    pub media: Option<MediaFacts>,
    pub markup: Option<String>,
    pub error: Option<String>,
}

/// Run a preview job directly into a Slint `SharedPixelBuffer`.
pub(crate) fn run_job_buffer(job: &LoadJob) -> LoadBufferResult {
    let mut result = LoadBufferResult {
        generation: job.generation,
        ..LoadBufferResult::default()
    };
    let outcome: io::Result<()> = (|| {
        match job.kind {
            PreviewKind::Image | PreviewKind::Link => {
                let path = job.path.as_deref().ok_or_else(missing)?;
                let side =
                    fit_side(job.src_dims.or_else(|| image_dimensions(path)), job.box_w, job.box_h);
                result.buffer = Some(decode_bounded_buffer(path, side)?);
            }
            PreviewKind::Video => {
                let path = job.path.as_deref().ok_or_else(missing)?;
                let facts = media_facts(path);
                let dims = facts
                    .filter(|f| f.width > 0 && f.height > 0)
                    .map(|f| (f.width, f.height));
                let side = fit_side(dims, job.box_w, job.box_h);
                result.media = facts;
                // A video without a thumbnail provider still previews its facts.
                result.buffer = decode_bounded_buffer(path, side).ok();
            }
            PreviewKind::Svg => {
                let owned_bytes;
                let slice: &[u8] = match (&job.svg_text, &job.path) {
                    (Some(text), _) => text.as_bytes(),
                    (None, Some(path)) => {
                        owned_bytes = read_capped(path, MAX_SVG_BYTES)?;
                        let text = String::from_utf8_lossy(&owned_bytes);
                        let (shown, _) = truncate_chars(&text, MAX_PREVIEW_CHARS);
                        result.markup = Some(shown.to_owned());
                        &owned_bytes
                    }
                    (None, None) => return Err(missing()),
                };
                if slice.len() as u64 <= MAX_SVG_BYTES {
                    result.buffer = Some(rasterize_svg_buffer(slice, job.box_w, job.box_h)?);
                }
            }
            PreviewKind::Text | PreviewKind::Color => {}
        }
        Ok(())
    })();
    if let Err(err) = outcome {
        result.error = Some(err.to_string());
    }
    result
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
            PreviewKind::Image | PreviewKind::Link => {
                let path = job.path.as_deref().ok_or_else(missing)?;
                let side = fit_side(job.src_dims.or_else(|| image_dimensions(path)), job.box_w, job.box_h);
                result.pixels = Some(decode_bounded(path, side)?);
            }
            PreviewKind::Video => {
                let path = job.path.as_deref().ok_or_else(missing)?;
                let facts = media_facts(path);
                let dims = facts.filter(|f| f.width > 0 && f.height > 0).map(|f| (f.width, f.height));
                let side = fit_side(dims, job.box_w, job.box_h);
                result.media = facts;
                // A video without a thumbnail provider still previews its facts.
                result.pixels = decode_bounded(path, side).ok();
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
            PreviewKind::Text | PreviewKind::Color => {}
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
    #[cfg(windows)]
    {
        cloudwind_platform::media_info(path).map(|m| MediaFacts {
            width: m.width,
            height: m.height,
            duration_ms: m.duration_ms,
        })
    }
    #[cfg(not(windows))]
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
        assert_eq!(classify(&file("a.pdf", "application/pdf")), None);
        assert_eq!(classify(&file("a.zip", "application/zip")), None);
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
    }

    #[test]
    fn link_bodies_follow_the_image_and_description() {
        let layout = top_layout();
        let content_w = layout.panel_width() - 2.0 * PANEL_PAD;
        assert_eq!(description_lines(None, content_w), 0);
        assert_eq!(description_lines(Some("Short"), content_w), 1);
        assert_eq!(description_lines(Some(&"long words ".repeat(80)), content_w), 2);

        let compact = panel_size(&layout, BodySpec::LinkCompact(0), false).height;
        let compact2 = panel_size(&layout, BodySpec::LinkCompact(2), false).height;
        assert_eq!(compact, (chrome_height(false) + link_compact_h(0)).round());
        assert_eq!(compact2 - compact, 10.0 + 2.0 * LINK_DESC_LINE_H);

        let wide = panel_size(&layout, BodySpec::LinkThumb(Some((1200, 400)), 2), false);
        let expected = content_w * 400.0 / 1200.0 + 10.0 + link_text_h(2) + chrome_height(false);
        assert!((wide.height - expected.round()).abs() <= 1.0);
        assert!(wide.height > compact2);
        let tall = panel_size(&layout, BodySpec::LinkThumb(Some((600, 3000)), 1), false);
        assert!(tall.height <= layout.max_panel_height());
        let (bw, bh) = link_media_box(wide, 2, 2.0);
        assert_eq!(bw, (content_w * 2.0).round() as u32);
        assert!((bh as f32 - content_w * 2.0 * 400.0 / 1200.0).abs() <= 2.0);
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
        assert_eq!(alpha.rgb_text, "rgba(255, 0, 0, 0.5)");
        assert_eq!(alpha.hsl, "hsla(0, 100%, 50%, 0.5)");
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
        let content_w = 920.0 - 2.0 * PANEL_PAD;
        let chrome = chrome_height(true);

        // 2:1 landscape: natural height.
        let landscape = panel_size(&layout, BodySpec::Media(Some((2000, 1000))), true);
        assert_eq!(landscape.width, 920.0);
        assert_eq!(landscape.height, (content_w / 2.0 + chrome).round());

        // Very wide: clamped up to the minimum body.
        let banner = panel_size(&layout, BodySpec::Media(Some((10_000, 100))), true);
        assert_eq!(banner.height, (MIN_MEDIA_H + chrome).round());

        // Portrait: clamped to the panel maximum.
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

        // Unknown size: 16:9.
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
        let p = panel_size(&side, BodySpec::Media(Some((1000, 3000))), true);
        assert_eq!(p.width, SIDE_PANEL_MAX_W);
        assert_eq!(p.height, MAX_PANEL_H);
        assert_eq!(side.reserve_for(p), PANEL_GAP + SIDE_PANEL_MAX_W);
        let narrow = ShelfLayout {
            work_depth: 500.0,
            ..side
        };
        assert_eq!(narrow.panel_width(), (500.0 - 228.0 - PANEL_GAP - WORK_MARGIN).max(SIDE_PANEL_MIN_W));
        assert_eq!(side.reserve_for(PanelSize { width: 0.0, height: 0.0 }), 0.0);
    }

    #[test]
    fn fit_side_never_upscales() {
        assert_eq!(fit_side(Some((3840, 2160)), 896, 504), 896);
        assert_eq!(fit_side(Some((1000, 3000)), 896, 500), 500);
        assert_eq!(fit_side(Some((64, 32)), 896, 504), 64);
        assert_eq!(fit_side(None, 896, 504), 896);
        assert_eq!(media_box(PanelSize { width: 920.0, height: 600.0 }, true, 1.5), (1344, 765));
    }

    #[test]
    fn text_helpers() {
        assert_eq!(truncate_chars("héllo", 3), ("hél", true));
        assert_eq!(truncate_chars("hi", 3), ("hi", false));
        assert_eq!(estimate_lines("a", 640.0), 1);
        assert_eq!(estimate_lines("a\nb\nc", 640.0), 3);
        assert_eq!(estimate_lines(&"x".repeat(250), 640.0), 3);
        assert_eq!(format_duration(65_000), "1:05");
        assert_eq!(format_duration(3_723_000), "1:02:03");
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
