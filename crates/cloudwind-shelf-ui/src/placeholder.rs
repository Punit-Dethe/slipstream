//! Thumbnail loading, PNG icon decoding, bounded LRU caching, background decoding, and
//! procedural placeholders for items without files.

use std::{
    collections::{HashMap, HashSet},
    fs::File,
    io::{BufRead, BufReader, Cursor, Seek},
    path::{Path, PathBuf},
    sync::{
        mpsc::{self, Receiver, Sender},
        Arc, Condvar, Mutex,
    },
    thread,
};

use cloudwind_shelf_core::{
    thumbs::MAX_THUMBNAIL_DIMENSION, Item, ItemId, Kind, LinkImageKind, LinkMeta, Payload,
};
use slint::{Image, Rgb8Pixel, Rgba8Pixel, SharedPixelBuffer};

const THUMB_W: u32 = 256;
const THUMB_H: u32 = 192;
const SVG_THUMB_DIM: u32 = 112;
const DEFAULT_FAVICON_PX: u32 = 36;
const DEFAULT_SOURCE_ICON_PX: u32 = 16;
const MAX_FAVICON_SOURCE_DIM: u32 = 256;
const MAX_CACHED_THUMBS: usize = 32;
/// Room for a full window of Large cards at 200 % (about 330 KB each).
const MAX_CACHED_THUMB_BYTES: usize = 6 * 1024 * 1024;
const MAX_CACHED_ICONS: usize = 64;
const MAX_PREVIEW_PNG_BYTES: usize = 1280 * 1024;

/// Whether `item` is an SVG file or copied `<svg>` markup eligible for the SVG card treatment.
pub fn is_svg_item(item: &Item) -> bool {
    if item.secret_concealed {
        return false;
    }
    match (&item.kind, &item.payload) {
        (Kind::Image | Kind::File, Payload::File { name, mime, .. }) => {
            crate::preview::is_svg_file(name, mime)
        }
        (Kind::Text, Payload::Text(text)) => crate::preview::looks_like_svg(text),
        _ => false,
    }
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

/// The physical size of the artwork on a card. Slint's software renderer scales pictures without
/// smoothing, so thumbnails are resampled to it in advance and drawn 1:1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct ArtSize {
    width: u32,
    height: u32,
    /// Pictures fill the card. Link previews keep their shape up to this height and are cut by
    /// the card.
    max_height: u32,
}

impl ArtSize {
    pub(crate) fn new(width: f32, height: f32, max_height: f32) -> Self {
        let px = |side: f32| (side.round() as u32).clamp(16, 1024);
        let height = px(height);
        Self {
            width: px(width),
            height,
            max_height: px(max_height).max(height),
        }
    }

    fn fit(self, pixels: image::RgbaImage) -> image::RgbaImage {
        let (w, h) = pixels.dimensions();
        if w == 0 || h == 0 {
            return pixels;
        }
        let natural = (f64::from(self.width) * f64::from(h) / f64::from(w)).round() as u32;
        let (width, height) = (self.width, natural.clamp(self.height, self.max_height));
        // The centre of the source in the shape of the target.
        let scale = (f64::from(width) / f64::from(w)).max(f64::from(height) / f64::from(h));
        let side = |target: u32, source: u32| {
            ((f64::from(target) / scale).round() as u32).clamp(1, source)
        };
        let (cut_w, cut_h) = (side(width, w), side(height, h));
        let cut = if (cut_w, cut_h) == (w, h) {
            pixels
        } else {
            image::imageops::crop_imm(&pixels, (w - cut_w) / 2, (h - cut_h) / 2, cut_w, cut_h)
                .to_image()
        };
        if cut.dimensions() == (width, height) {
            cut
        } else {
            resize_premultiplied_rgba(&cut, width, height)
        }
    }
}

/// The physical sizes artwork is prepared for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ArtSizes {
    favicon: u32,
    picture: ArtSize,
    link: ArtSize,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum DecodeKey {
    Thumb {
        id: ItemId,
        preview: Option<PathBuf>,
        fallback: Option<PathBuf>,
        size: ArtSize,
    },
    LinkFavicon {
        id: ItemId,
        path: PathBuf,
        fallback: Option<PathBuf>,
        target_px: u32,
        is_light: bool,
        explicit_theme_variant: bool,
    },
    SvgFile {
        id: ItemId,
        path: PathBuf,
    },
    SvgMarkup {
        id: ItemId,
        hash: u64,
        markup: Arc<str>,
    },
    Icon {
        bytes: Arc<[u8]>,
        target_px: u32,
        is_light: bool,
    },
}

/// Choose the preferred (and optional fallback) favicon paths for `meta` in the active theme
/// without touching the filesystem on every scroll frame.
pub(crate) fn pick_link_favicon_paths(
    meta: &LinkMeta,
    is_light: bool,
) -> Option<(&Path, Option<&Path>, bool)> {
    match meta.image_kind {
        LinkImageKind::Favicon => {
            let light = meta.image.as_deref();
            let dark = meta.favicon.as_deref();
            if is_light {
                match (light, dark) {
                    (Some(l), Some(d)) => Some((l, Some(d), true)),
                    (Some(l), None) => Some((l, None, false)),
                    (None, Some(d)) => Some((d, None, false)),
                    (None, None) => None,
                }
            } else {
                match (dark, light) {
                    (Some(d), Some(l)) => Some((d, Some(l), true)),
                    (Some(d), None) => Some((d, None, true)),
                    (None, Some(l)) => Some((l, None, false)),
                    (None, None) => None,
                }
            }
        }
        LinkImageKind::Preview => meta.favicon.as_deref().map(|p| (p, None, false)),
    }
}

/// Choose the best on-disk favicon path for `meta` in the active theme, along with whether it
/// comes from an explicit dual-theme dark/light pair (so contrast auto-inversion should leave it
/// untouched). Used by on-demand Quick Look preview loading.
pub(crate) fn pick_link_favicon_path(meta: &LinkMeta, is_light: bool) -> Option<(&Path, bool)> {
    match meta.image_kind {
        LinkImageKind::Favicon => {
            let light = meta.image.as_deref().filter(|p| p.is_file());
            let dark = meta.favicon.as_deref().filter(|p| p.is_file());
            if is_light {
                match (light, dark) {
                    (Some(l), Some(_)) => Some((l, true)),
                    (Some(l), None) => Some((l, false)),
                    (None, Some(d)) => Some((d, false)),
                    (None, None) => None,
                }
            } else {
                match (dark, light) {
                    (Some(d), _) => Some((d, true)),
                    (None, Some(l)) => Some((l, false)),
                    (None, None) => None,
                }
            }
        }
        LinkImageKind::Preview => meta
            .favicon
            .as_deref()
            .filter(|p| p.is_file())
            .map(|p| (p, false)),
    }
}

impl DecodeKey {
    /// The artwork key for `item`, or `None` for kinds that never show artwork.
    fn artwork(item: &Item, is_light: bool, sizes: ArtSizes) -> Option<Self> {
        if let Some(svg_key) = Self::svg(item) {
            return Some(svg_key);
        }
        match item.kind {
            Kind::Image | Kind::Video => Some(Self::thumb(item, sizes.picture)),
            Kind::Link => {
                let meta = item.link_meta.as_ref()?;
                match meta.image_kind {
                    LinkImageKind::Preview if meta.image.is_some() => {
                        Some(Self::thumb(item, sizes.link))
                    }
                    LinkImageKind::Favicon => {
                        let (path, fallback, explicit_theme_variant) =
                            pick_link_favicon_paths(meta, is_light)?;
                        Some(Self::LinkFavicon {
                            id: item.id.clone(),
                            path: path.to_path_buf(),
                            fallback: fallback.map(Path::to_path_buf),
                            target_px: sizes.favicon.clamp(16, 128),
                            is_light,
                            explicit_theme_variant,
                        })
                    }
                    _ => None,
                }
            }
            _ => None,
        }
    }

    fn svg(item: &Item) -> Option<Self> {
        if !is_svg_item(item) {
            return None;
        }
        match &item.payload {
            Payload::File { path, .. } => Some(Self::SvgFile {
                id: item.id.clone(),
                path: path.clone(),
            }),
            Payload::Text(text) => {
                if text.len() as u64 > crate::preview::MAX_SVG_BYTES {
                    return None;
                }
                Some(Self::SvgMarkup {
                    id: item.id.clone(),
                    hash: fnv1a_64(text.as_bytes()),
                    markup: Arc::from(text.as_str()),
                })
            }
            _ => None,
        }
    }

    fn thumb(item: &Item, size: ArtSize) -> Self {
        Self::Thumb {
            id: item.id.clone(),
            preview: preview_path(item).map(Path::to_path_buf),
            fallback: match (&item.kind, &item.payload) {
                (Kind::Image, Payload::File { path, .. }) => Some(path.clone()),
                _ => None,
            },
            size,
        }
    }

    pub(crate) fn matches(&self, item: &Item) -> bool {
        match self {
            Self::Thumb { id, size, .. } => *id == item.id && *self == Self::thumb(item, *size),
            Self::LinkFavicon {
                id,
                path,
                is_light,
                ..
            } => {
                *id == item.id
                    && item
                        .link_meta
                        .as_ref()
                        .and_then(|m| pick_link_favicon_paths(m, *is_light))
                        .is_some_and(|(p, _, _)| p == path.as_path())
            }
            Self::SvgFile { id, path } => {
                *id == item.id
                    && matches!(&item.payload, Payload::File { path: p, .. } if p == path)
            }
            Self::SvgMarkup { id, hash, .. } => {
                *id == item.id
                    && matches!(&item.payload, Payload::Text(t) if fnv1a_64(t.as_bytes()) == *hash)
            }
            Self::Icon { bytes, .. } => {
                item.origin
                    .app
                    .as_ref()
                    .and_then(|app| app.icon_png.as_ref())
                    == Some(bytes)
            }
        }
    }

    fn decode(&self) -> (Option<Pixels>, bool) {
        match self {
            Self::Thumb {
                preview,
                fallback,
                size,
                ..
            } => (
                decode_thumb_buffer(preview.as_deref(), fallback.as_deref())
                    .and_then(|pixels| {
                        let (width, height) = (pixels.width(), pixels.height());
                        image::RgbaImage::from_raw(width, height, pixels.as_bytes().to_vec())
                    })
                    .map(|pixels| {
                        let art = size.fit(pixels);
                        SharedPixelBuffer::clone_from_slice(art.as_raw(), art.width(), art.height())
                    })
                    .map(Pixels::opaque_as_rgb),
                false,
            ),
            Self::LinkFavicon {
                path,
                fallback,
                target_px,
                is_light,
                explicit_theme_variant,
                ..
            } => (
                decode_favicon_buffer(path, *target_px, *is_light, *explicit_theme_variant)
                    .or_else(|| {
                        fallback
                            .as_deref()
                            .and_then(|fb| decode_favicon_buffer(fb, *target_px, *is_light, false))
                    }),
                false,
            ),
            Self::SvgFile { path, .. } => decode_svg_file_buffer(path),
            Self::SvgMarkup { markup, .. } => decode_svg_bytes_buffer(markup.as_bytes()),
            Self::Icon {
                bytes,
                target_px,
                is_light,
            } => (decode_source_icon_buffer(bytes, *target_px, *is_light), false),
        }
    }
}

/// Decoded artwork. Opaque thumbnails are kept as RGB8: Slint's software renderer draws an RGB8
/// and an opaque RGBA8 texel through the same `from_rgb` path (identical pixels), and RGB8 needs
/// a quarter less memory for every card raster the shelf holds.
pub(crate) enum Pixels {
    Rgba(SharedPixelBuffer<Rgba8Pixel>),
    Rgb(SharedPixelBuffer<Rgb8Pixel>),
}

impl Pixels {
    fn opaque_as_rgb(buffer: SharedPixelBuffer<Rgba8Pixel>) -> Self {
        if !buffer.as_slice().iter().all(|p| p.a == u8::MAX) {
            return Self::Rgba(buffer);
        }
        let mut rgb = SharedPixelBuffer::<Rgb8Pixel>::new(buffer.width(), buffer.height());
        for (out, p) in rgb.make_mut_slice().iter_mut().zip(buffer.as_slice()) {
            *out = Rgb8Pixel::new(p.r, p.g, p.b);
        }
        Self::Rgb(rgb)
    }

    fn byte_len(&self) -> usize {
        match self {
            Self::Rgba(b) => b.as_bytes().len(),
            Self::Rgb(b) => b.as_bytes().len(),
        }
    }

    fn into_image(self) -> (Image, usize) {
        let bytes = self.byte_len();
        let image = match self {
            Self::Rgba(b) => Image::from_rgba8(b),
            Self::Rgb(b) => Image::from_rgb8(b),
        };
        (image, bytes)
    }
}

struct CachedThumb {
    image: Option<Image>,
    bytes: usize,
    last_used: u64,
    svg_dark_canvas: bool,
}

pub(crate) struct DecodedThumb {
    pub(crate) key: DecodeKey,
    buffer: Option<Pixels>,
    svg_dark_canvas: bool,
}

#[derive(Default)]
struct DecodeQueue {
    jobs: Vec<DecodeKey>,
    stopping: bool,
}

#[derive(Default)]
struct WorkerShared {
    queue: Mutex<DecodeQueue>,
    ready: Condvar,
}

struct AsyncThumbDecoder {
    shared: Arc<WorkerShared>,
    results: Receiver<DecodedThumb>,
    in_flight: HashSet<DecodeKey>,
}

impl AsyncThumbDecoder {
    fn new(on_ready: Arc<dyn Fn() + Send + Sync>) -> Option<Self> {
        let shared = Arc::new(WorkerShared::default());
        let worker = Arc::clone(&shared);
        let (tx, rx): (Sender<DecodedThumb>, Receiver<DecodedThumb>) = mpsc::channel();
        thread::Builder::new()
            .name("shelf-card-thumbs".into())
            .stack_size(256 * 1024)
            .spawn(move || loop {
                let key = {
                    let mut queue = worker.queue.lock().unwrap();
                    while queue.jobs.is_empty() && !queue.stopping {
                        queue = worker.ready.wait(queue).unwrap();
                    }
                    if queue.stopping {
                        return;
                    }
                    queue.jobs.pop().unwrap()
                };
                let (buffer, svg_dark_canvas) = key.decode();
                if tx.send(DecodedThumb { key, buffer, svg_dark_canvas }).is_err() {
                    return;
                }
                on_ready();
            })
            .ok()?;
        Some(Self {
            shared,
            results: rx,
            in_flight: HashSet::new(),
        })
    }

    /// The worker pops from the back: visible cards go there, prefetch (`urgent == false`) to the
    /// front so it never delays a card that is already on screen.
    fn enqueue(&mut self, key: DecodeKey, urgent: bool) {
        if self.in_flight.insert(key.clone()) {
            let mut queue = self.shared.queue.lock().unwrap();
            if urgent {
                queue.jobs.push(key);
            } else {
                queue.jobs.insert(0, key);
            }
            drop(queue);
            self.shared.ready.notify_one();
        }
    }

    fn retain_queued(&mut self, items: &[Item]) {
        let mut queue = self.shared.queue.lock().unwrap();
        queue.jobs.retain(|key| {
            let keep = items.iter().any(|item| key.matches(item));
            if !keep {
                self.in_flight.remove(key);
            }
            keep
        });
    }

    fn drain(&mut self) -> Vec<DecodedThumb> {
        let mut out = Vec::new();
        while let Ok(result) = self.results.try_recv() {
            self.in_flight.remove(&result.key);
            out.push(result);
        }
        out
    }
}

impl Drop for AsyncThumbDecoder {
    fn drop(&mut self) {
        // The worker may be inside a file decoder. Release queued jobs immediately and
        // let that one decode finish without blocking the UI or publishing into a new shelf.
        let mut queue = self.shared.queue.lock().unwrap();
        queue.stopping = true;
        queue.jobs.clear();
        self.shared.ready.notify_one();
    }
}

/// True LRU for artwork with a separate cache for content-addressed source icons.
pub struct ThumbnailCache {
    thumbs: HashMap<DecodeKey, CachedThumb>,
    thumb_bytes: usize,
    use_seq: u64,
    is_light: bool,
    sizes: ArtSizes,
    source_icon_px: u32,
    icons: HashMap<Arc<[u8]>, Option<Image>>,
    async_decoder: Option<AsyncThumbDecoder>,
    on_async_ready: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl Default for ThumbnailCache {
    fn default() -> Self {
        Self::new()
    }
}

impl ThumbnailCache {
    pub fn new() -> Self {
        Self {
            thumbs: HashMap::new(),
            thumb_bytes: 0,
            use_seq: 0,
            is_light: false,
            sizes: ArtSizes {
                favicon: DEFAULT_FAVICON_PX,
                picture: ArtSize::new(172.0, 134.0, 134.0),
                link: ArtSize::new(172.0, 75.0, 402.0),
            },
            source_icon_px: DEFAULT_SOURCE_ICON_PX,
            icons: HashMap::new(),
            async_decoder: None,
            on_async_ready: None,
        }
    }

    /// Update the exact physical pixel side for card favicons (`CardMetrics.center-icon * scale`)
    /// so Slint's software renderer blits 1:1 without nearest-neighbor stair-stepping.
    pub(crate) fn set_favicon_px(&mut self, px: u32) -> bool {
        let clamped = px.clamp(16, 128);
        if self.sizes.favicon == clamped {
            return false;
        }
        self.sizes.favicon = clamped;
        self.thumbs
            .retain(|key, _| !matches!(key, DecodeKey::LinkFavicon { .. }));
        self.thumb_bytes = self.thumbs.values().map(|entry| entry.bytes).sum();
        true
    }

    /// Update the exact physical size of pictures and link previews on cards.
    pub(crate) fn set_art_sizes(&mut self, picture: ArtSize, link: ArtSize) -> bool {
        if (self.sizes.picture, self.sizes.link) == (picture, link) {
            return false;
        }
        (self.sizes.picture, self.sizes.link) = (picture, link);
        self.thumbs
            .retain(|key, _| !matches!(key, DecodeKey::Thumb { .. }));
        self.thumb_bytes = self.thumbs.values().map(|entry| entry.bytes).sum();
        true
    }

    /// Update the exact physical pixel side for footer source-app icons (`CardMetrics.icon * scale`)
    /// so Slint's software renderer blits 1:1 with premultiplied Lanczos3 resampling.
    pub(crate) fn set_source_icon_px(&mut self, px: u32) -> bool {
        let clamped = px.clamp(12, 64);
        if self.source_icon_px == clamped {
            return false;
        }
        self.source_icon_px = clamped;
        self.icons.clear();
        true
    }

    /// Update the active shelf theme so favicons and monochrome source app icons pick their
    /// dark/light variant or contrast adaptation. Evicts cached favicons & source icons on flip.
    pub(crate) fn set_light_theme(&mut self, is_light: bool) -> bool {
        if self.is_light == is_light {
            return false;
        }
        self.is_light = is_light;
        self.thumbs
            .retain(|key, _| !matches!(key, DecodeKey::LinkFavicon { .. }));
        self.thumb_bytes = self.thumbs.values().map(|entry| entry.bytes).sum();
        self.icons.clear();
        true
    }

    /// Enable off-UI-thread thumbnail decoding. `on_ready` is invoked from the worker thread when
    /// one or more decodes finish (typically `slint::invoke_from_event_loop`).
    pub(crate) fn enable_async(&mut self, on_ready: Arc<dyn Fn() + Send + Sync>) {
        self.on_async_ready = Some(on_ready);
    }

    pub fn clear(&mut self) {
        self.thumbs.clear();
        self.thumb_bytes = 0;
        self.icons.clear();
        self.async_decoder = None;
    }

    pub fn len(&self) -> usize {
        self.thumbs.len() + self.icons.len()
    }

    pub fn is_empty(&self) -> bool {
        self.thumbs.is_empty() && self.icons.is_empty()
    }

    pub fn cached_thumb_bytes(&self) -> usize {
        self.thumb_bytes
    }

    pub(crate) fn icon_count(&self) -> usize {
        self.icons.len()
    }

    pub(crate) fn retain_queued(&mut self, items: &[Item]) {
        if let Some(decoder) = &mut self.async_decoder {
            decoder.retain_queued(items);
        }
    }

    pub(crate) fn drain_async(&mut self) -> Vec<DecodedThumb> {
        self.async_decoder
            .as_mut()
            .map_or_else(Vec::new, AsyncThumbDecoder::drain)
    }

    pub(crate) fn install_decoded(&mut self, result: DecodedThumb, item: &Item) {
        let decoded = result.buffer.map(Pixels::into_image);
        match result.key {
            DecodeKey::Icon { bytes, .. } => self.insert_icon(bytes, decoded.map(|(image, _)| image)),
            key @ (DecodeKey::SvgFile { .. } | DecodeKey::SvgMarkup { .. }) => {
                self.insert_thumb(key, decoded, result.svg_dark_canvas);
            }
            key => {
                let decoded = decoded.or_else(|| fallback_artwork(item));
                self.insert_thumb(key, decoded, false);
            }
        }
    }

    /// Keep only the artwork and source icons that `items` show: the card window plus its
    /// prefetch margin. Everything that scrolled further away is released at once, so the
    /// rasters the shelf holds depend on the window size, not on how far it was scrolled.
    pub(crate) fn retain_window(&mut self, items: &[Item]) {
        if !self.thumbs.is_empty() {
            let is_light = self.is_light;
            let sizes = self.sizes;
            let keys: HashSet<DecodeKey> = items
                .iter()
                .filter_map(|item| DecodeKey::artwork(item, is_light, sizes))
                .collect();
            self.thumbs.retain(|key, _| keys.contains(key));
            self.thumb_bytes = self.thumbs.values().map(|entry| entry.bytes).sum();
            if self.thumbs.capacity() > 64 && self.thumbs.len() <= 16 {
                self.thumbs.shrink_to_fit();
            }
        }
        if !self.icons.is_empty() {
            let icons: HashSet<&Arc<[u8]>> = items.iter().filter_map(source_icon).collect();
            self.icons.retain(|bytes, _| icons.contains(bytes));
            if self.icons.capacity() > 64 && self.icons.len() <= 16 {
                self.icons.shrink_to_fit();
            }
        }
    }

    /// Queue background decodes for window cards whose artwork isn't cached yet (the cards
    /// just outside the visible slice), so they arrive before the card scrolls into view.
    /// Only with the async worker; the synchronous (screenshot) path decodes on demand.
    pub(crate) fn prefetch(&mut self, items: &[Item]) {
        if self.on_async_ready.is_none() {
            return;
        }
        let is_light = self.is_light;
        let sizes = self.sizes;
        for item in items {
            if let Some(key) = DecodeKey::artwork(item, is_light, sizes) {
                let decodable = !matches!(
                    &key,
                    DecodeKey::Thumb {
                        preview: None,
                        fallback: None,
                        ..
                    }
                );
                if decodable && !self.thumbs.contains_key(&key) {
                    self.queue_decode_with(key, false);
                }
            }
            if let Some(bytes) = source_icon(item) {
                if !self.icons.contains_key(bytes) {
                    let target_px = self.source_icon_px;
                    self.queue_decode_with(
                        DecodeKey::Icon {
                            bytes: Arc::clone(bytes),
                            target_px,
                            is_light,
                        },
                        false,
                    );
                }
            }
        }
    }

    fn queue_decode(&mut self, key: DecodeKey) -> bool {
        self.queue_decode_with(key, true)
    }

    fn queue_decode_with(&mut self, key: DecodeKey, urgent: bool) -> bool {
        let Some(ready) = &self.on_async_ready else {
            return false;
        };
        if self.async_decoder.is_none() {
            self.async_decoder = AsyncThumbDecoder::new(Arc::clone(ready));
        }
        if let Some(decoder) = &mut self.async_decoder {
            decoder.enqueue(key, urgent);
        }
        true
    }

    /// Return cached artwork or schedule a decode. Screenshots use the same decoder
    /// synchronously to make the final card pixels deterministic.
    pub fn get_or_load(&mut self, item: &Item) -> Option<Image> {
        self.get_or_load_with_canvas(item).0
    }

    /// Return cached artwork plus whether an SVG item prefers a dark preview canvas.
    pub fn get_or_load_with_canvas(&mut self, item: &Item) -> (Option<Image>, bool) {
        let Some(key) = DecodeKey::artwork(item, self.is_light, self.sizes) else {
            return (None, false);
        };
        if let Some(entry) = self.thumbs.get_mut(&key) {
            self.use_seq += 1;
            entry.last_used = self.use_seq;
            return (entry.image.clone(), entry.svg_dark_canvas);
        }
        let is_svg = matches!(key, DecodeKey::SvgFile { .. } | DecodeKey::SvgMarkup { .. });
        let (decoded, svg_dark_canvas) = if matches!(
            &key,
            DecodeKey::Thumb {
                preview: None,
                fallback: None,
                ..
            }
        ) {
            (None, false)
        } else if self.queue_decode(key.clone()) {
            return (None, false);
        } else {
            let (px, dark) = key.decode();
            (px.map(Pixels::into_image), dark)
        };
        let decoded = if is_svg {
            decoded
        } else {
            decoded.or_else(|| fallback_artwork(item))
        };
        let image = decoded.as_ref().map(|(image, _)| image.clone());
        self.insert_thumb(key, decoded, svg_dark_canvas);
        (image, svg_dark_canvas)
    }

    pub fn get_or_decode_icon(&mut self, bytes: &Arc<[u8]>) -> Option<Image> {
        if let Some(image) = self.icons.get(bytes) {
            return image.clone();
        }
        let target_px = self.source_icon_px;
        let is_light = self.is_light;
        if self.queue_decode(DecodeKey::Icon {
            bytes: Arc::clone(bytes),
            target_px,
            is_light,
        }) {
            return None;
        }
        let image = decode_source_icon_buffer(bytes, target_px, is_light)
            .map(|px| px.into_image().0);
        self.insert_icon(Arc::clone(bytes), image.clone());
        image
    }

    fn insert_icon(&mut self, bytes: Arc<[u8]>, image: Option<Image>) {
        if self.icons.len() >= MAX_CACHED_ICONS {
            self.icons.clear();
        }
        self.icons.insert(bytes, image);
    }

    fn insert_thumb(
        &mut self,
        key: DecodeKey,
        decoded: Option<(Image, usize)>,
        svg_dark_canvas: bool,
    ) {
        let (image, bytes) = match decoded {
            Some((image, bytes)) => (Some(image), bytes),
            None => (None, 0),
        };
        if let Some(prev) = self.thumbs.remove(&key) {
            self.thumb_bytes = self.thumb_bytes.saturating_sub(prev.bytes);
        }
        // Evict least-recently-used entries until both count and byte budgets are satisfied.
        while !self.thumbs.is_empty()
            && (self.thumbs.len() >= MAX_CACHED_THUMBS
                || self.thumb_bytes.saturating_add(bytes) > MAX_CACHED_THUMB_BYTES)
        {
            let Some(lru_key) = self
                .thumbs
                .iter()
                .min_by_key(|(_, v)| v.last_used)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            if let Some(removed) = self.thumbs.remove(&lru_key) {
                self.thumb_bytes = self.thumb_bytes.saturating_sub(removed.bytes);
            }
        }
        self.use_seq += 1;
        self.thumb_bytes = self.thumb_bytes.saturating_add(bytes);
        self.thumbs.insert(
            key,
            CachedThumb {
                image,
                bytes,
                last_used: self.use_seq,
                svg_dark_canvas,
            },
        );
    }
}

fn preview_path(item: &Item) -> Option<&Path> {
    match item.kind {
        Kind::Link => item
            .link_meta
            .as_ref()
            .and_then(|meta| meta.image.as_deref())
            .or(item.thumb.as_deref()),
        Kind::Image | Kind::Video | Kind::File => item.thumb.as_deref(),
        _ => None,
    }
}

fn decode_thumb_buffer(
    preview: Option<&Path>,
    fallback: Option<&Path>,
) -> Option<SharedPixelBuffer<Rgba8Pixel>> {
    let max_side = MAX_THUMBNAIL_DIMENSION;
    let path = preview.or(fallback)?;
    if let Some(bytes) = cloudwind_shelf_core::locked_picture(path) {
        let picture = cloudwind_shelf_core::thumbs::decode_picture_bytes(&bytes, 1024).ok()?;
        return Some(SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(
            picture.as_raw(),
            picture.width(),
            picture.height(),
        ));
    }
    if !path.is_file() {
        return None;
    }
    if preview.is_some()
        && path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("png"))
    {
        if let Some(buf) = load_small_png_buffer(path) {
            return Some(buf);
        }
    }
    let thumb = if preview.is_none() {
        // No thumbnail yet: the original stands in. Use the bounded decoder the capture
        // thumbnailer uses (reduced-size JPEG IDCT, streaming PNG scaler); a full decode of a
        // 24 MP original peaked at +77 MiB (docs/perf/J-scroll-memory.md).
        cloudwind_shelf_core::thumbs::decode_preview_image(path, max_side).ok()?
    } else {
        cloudwind_shelf_core::thumbs::decode_bounded_image(path, max_side, max_side).ok()?
    };
    Some(SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(
        thumb.as_raw(),
        thumb.width(),
        thumb.height(),
    ))
}

fn decode_source_icon_buffer(bytes: &[u8], target_px: u32, is_light: bool) -> Option<Pixels> {
    let raw = decode_png_buffer(bytes)?;
    let (w, h) = (raw.width(), raw.height());
    let img = image::RgbaImage::from_raw(w, h, raw.as_bytes().to_vec())?;
    let prepared = prepare_favicon(img, target_px, is_light, false);
    let buf = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(
        prepared.as_raw(),
        prepared.width(),
        prepared.height(),
    );
    Some(Pixels::opaque_as_rgb(buf))
}

fn decode_favicon_buffer(
    path: &Path,
    target_px: u32,
    is_light: bool,
    explicit_theme_variant: bool,
) -> Option<Pixels> {
    if !path.is_file() {
        return None;
    }
    // Use `decode_thumbnail` (not nearest-neighbor `decode_png_rows`) so high-res PNGs and
    // multi-frame `.ico` files decode at full sharpness before premultiplied resampling.
    let img = cloudwind_shelf_core::thumbs::decode_thumbnail(path, MAX_FAVICON_SOURCE_DIM).ok()?;
    let prepared = prepare_favicon(img, target_px, is_light, explicit_theme_variant);
    let buf = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(
        prepared.as_raw(),
        prepared.width(),
        prepared.height(),
    );
    Some(Pixels::opaque_as_rgb(buf))
}

/// Prepare a decoded favicon for crisp 1:1 software rendering:
/// 1. Adapts single-variant transparent monochrome silhouettes to Dark/Light card ink.
/// 2. Resamples in premultiplied-alpha space (Lanczos3/CatmullRom) directly to `target_px × target_px`
///    so Slint's software renderer blits 1:1 without nearest-neighbor stair-stepping or dark edge fringes.
/// 3. Applies smooth anti-aliased SDF rounded corners ONLY to opaque square tiles (leaving
///    transparent logos like Google's circle or YouTube's play button completely unclipped).
pub(crate) fn prepare_favicon(
    mut img: image::RgbaImage,
    target_px: u32,
    is_light: bool,
    explicit_theme_variant: bool,
) -> image::RgbaImage {
    let target = target_px.clamp(12, 128);
    let is_opaque_tile = favicon_transparent_fraction(&img) < 0.04;
    adapt_favicon_for_theme(&mut img, is_light, explicit_theme_variant);

    let (src_w, src_h) = (img.width().max(1), img.height().max(1));
    let scale = (target as f32 / src_w as f32).min(target as f32 / src_h as f32);
    let dst_w = ((src_w as f32 * scale).round() as u32).clamp(1, target);
    let dst_h = ((src_h as f32 * scale).round() as u32).clamp(1, target);

    let mut resized = if dst_w == src_w && dst_h == src_h {
        img
    } else {
        resize_premultiplied_rgba(&img, dst_w, dst_h)
    };

    if is_opaque_tile {
        apply_aa_rounded_corners(&mut resized, (target as f32 * 0.22).clamp(2.5, 20.0));
    }

    if dst_w == target && dst_h == target {
        return resized;
    }
    let mut canvas = image::RgbaImage::new(target, target);
    let ox = (target - dst_w) / 2;
    let oy = (target - dst_h) / 2;
    image::imageops::overlay(&mut canvas, &resized, i64::from(ox), i64::from(oy));
    canvas
}

fn favicon_transparent_fraction(px: &image::RgbaImage) -> f64 {
    let raw = px.as_raw();
    let total = raw.len() / 4;
    if total == 0 {
        return 0.0;
    }
    let transparent = raw.chunks_exact(4).filter(|p| p[3] < 16).count();
    transparent as f64 / total as f64
}

fn resize_premultiplied_rgba(
    src: &image::RgbaImage,
    dst_w: u32,
    dst_h: u32,
) -> image::RgbaImage {
    let mut premul = src.clone();
    for p in premul.as_mut().chunks_exact_mut(4) {
        let a = u16::from(p[3]);
        if a == 0 {
            p[0] = 0;
            p[1] = 0;
            p[2] = 0;
        } else if a < 255 {
            p[0] = ((u16::from(p[0]) * a + 127) / 255) as u8;
            p[1] = ((u16::from(p[1]) * a + 127) / 255) as u8;
            p[2] = ((u16::from(p[2]) * a + 127) / 255) as u8;
        }
    }
    let downscaling = src.width() > dst_w || src.height() > dst_h;
    let filter = if downscaling && (src.width() > dst_w * 2 || src.height() > dst_h * 2) {
        image::imageops::FilterType::Lanczos3
    } else {
        image::imageops::FilterType::CatmullRom
    };
    let mut out = image::imageops::resize(&premul, dst_w, dst_h, filter);
    for p in out.as_mut().chunks_exact_mut(4) {
        let a = u16::from(p[3]);
        if a == 0 {
            p[0] = 0;
            p[1] = 0;
            p[2] = 0;
        } else if a < 255 {
            for c in &mut p[..3] {
                // Clamp premultiplied channel <= alpha before un-premultiplying to suppress filter overshoot.
                let clamped = u16::from(*c).min(a);
                *c = ((clamped * 255 + a / 2) / a).min(255) as u8;
            }
        }
    }
    out
}

/// Apply smooth 1px anti-aliased rounded corners to an opaque square icon tile.
fn apply_aa_rounded_corners(img: &mut image::RgbaImage, radius: f32) {
    let (w, h) = (img.width() as f32, img.height() as f32);
    let r = radius.min(w * 0.5).min(h * 0.5);
    let half_w = w * 0.5;
    let half_h = h * 0.5;
    let inner_x = (half_w - r).max(0.0);
    let inner_y = (half_h - r).max(0.0);
    for (x, y, p) in img.enumerate_pixels_mut() {
        let dx = (x as f32 + 0.5 - half_w).abs() - inner_x;
        let dy = (y as f32 + 0.5 - half_h).abs() - inner_y;
        if dx <= 0.0 || dy <= 0.0 {
            continue;
        }
        let dist = (dx * dx + dy * dy).sqrt() - r;
        if dist >= 0.5 {
            p[3] = 0;
        } else if dist > -0.5 {
            let cov = (0.5 - dist).clamp(0.0, 1.0);
            p[3] = (f32::from(p[3]) * cov).round() as u8;
        }
    }
}

/// Automatically adapt single-variant transparent monochrome favicons so dark brand silhouettes
/// (e.g., black GitHub/Vercel/Apple/X/Notion icons) stay crisp on dark `#202124` cards, and
/// pure-white transparent silhouettes stay crisp on light `#FFFFFF` cards.
///
/// Leaves explicit dark/light pairs, colorful brand logos, opaque app tiles, and bicolor
/// badges (such as a dark rounded square with a white glyph inside) untouched.
pub(crate) fn adapt_favicon_for_theme(
    px: &mut image::RgbaImage,
    is_light: bool,
    explicit_theme_variant: bool,
) {
    if explicit_theme_variant {
        return;
    }
    let raw = px.as_raw();
    let total_pixels = raw.len() / 4;
    if total_pixels == 0 {
        return;
    }

    let lin = |c: u8| -> f64 {
        let s = f64::from(c) / 255.0;
        if s <= 0.03928 {
            s / 12.92
        } else {
            ((s + 0.055) / 1.055).powf(2.4)
        }
    };

    let mut transparent_count = 0usize;
    let mut weight_sum = 0.0f64;
    let mut lum_sum = 0.0f64;
    let mut chroma_sum = 0.0f64;
    let mut dark_weight = 0.0f64;
    let mut bright_weight = 0.0f64;

    for p in raw.chunks_exact(4) {
        let a = p[3];
        if a < 16 {
            transparent_count += 1;
            continue;
        }
        if a < 24 {
            continue;
        }
        let w = f64::from(a) / 255.0;
        let max_c = p[0].max(p[1]).max(p[2]);
        let min_c = p[0].min(p[1]).min(p[2]);
        let chroma = f64::from(max_c - min_c) / 255.0;
        let lum = 0.2126 * lin(p[0]) + 0.7152 * lin(p[1]) + 0.0722 * lin(p[2]);
        weight_sum += w;
        lum_sum += lum * w;
        chroma_sum += chroma * w;
        if lum < 0.30 {
            dark_weight += w;
        } else if lum > 0.55 {
            bright_weight += w;
        }
    }

    if weight_sum <= 0.0 {
        return;
    }
    let transparent_frac = transparent_count as f64 / total_pixels as f64;
    if transparent_frac < 0.04 {
        // Opaque tile (already owns its own background plate): keep exact brand art.
        return;
    }
    let avg_chroma = chroma_sum / weight_sum;
    if avg_chroma >= 0.14 {
        // Colorful logo (Google, Figma, YouTube, Slack, etc.): never desaturate or invert.
        return;
    }
    let avg_lum = lum_sum / weight_sum;
    let bright_frac = bright_weight / weight_sum;
    let dark_frac = dark_weight / weight_sum;

    if !is_light && avg_lum < 0.25 && bright_frac < 0.08 {
        // Dark monochrome silhouette on transparent background -> lift to crisp silver-white
        // for dark mode cards (`#202124`), preserving subtle anti-aliased shading.
        for p in px.as_mut().chunks_exact_mut(4) {
            if p[3] == 0 {
                continue;
            }
            for c in &mut p[..3] {
                *c = (242.0 - f64::from(*c) * 0.85).round().clamp(24.0, 242.0) as u8;
            }
        }
    } else if is_light && avg_lum > 0.72 && dark_frac < 0.08 {
        // Pure-white monochrome silhouette on transparent background -> darken to crisp charcoal
        // for light mode cards (`#FFFFFF`).
        for p in px.as_mut().chunks_exact_mut(4) {
            if p[3] == 0 {
                continue;
            }
            for c in &mut p[..3] {
                *c = ((255.0 - f64::from(*c)) * 0.85 + 24.0)
                    .round()
                    .clamp(24.0, 232.0) as u8;
            }
        }
    }
}

fn decode_svg_file_buffer(path: &Path) -> (Option<Pixels>, bool) {
    let Ok(bytes) = crate::preview::read_capped(path, crate::preview::MAX_SVG_BYTES) else {
        return (None, false);
    };
    decode_svg_bytes_buffer(&bytes)
}

fn decode_svg_bytes_buffer(bytes: &[u8]) -> (Option<Pixels>, bool) {
    let Ok(thumb) = crate::preview::rasterize_svg(bytes, SVG_THUMB_DIM, SVG_THUMB_DIM) else {
        return (None, false);
    };
    let dark_canvas = svg_prefers_dark_canvas(thumb.as_raw());
    let buf = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(
        thumb.as_raw(),
        thumb.width(),
        thumb.height(),
    );
    (Some(Pixels::Rgba(buf)), dark_canvas)
}

/// Inspect non-transparent rasterized SVG pixels and pick a dark card canvas when the SVG ink is
/// predominantly light (so white/pastel icons stay crisp instead of disappearing on `#F5F5F3`).
fn svg_prefers_dark_canvas(rgba: &[u8]) -> bool {
    let lin = |c: u8| -> f64 {
        let s = f64::from(c) / 255.0;
        if s <= 0.03928 {
            s / 12.92
        } else {
            ((s + 0.055) / 1.055).powf(2.4)
        }
    };
    let mut weight_sum = 0.0f64;
    let mut lum_sum = 0.0f64;
    for px in rgba.chunks_exact(4) {
        let a = px[3];
        if a < 24 {
            continue;
        }
        let w = f64::from(a) / 255.0;
        let lum = 0.2126 * lin(px[0]) + 0.7152 * lin(px[1]) + 0.0722 * lin(px[2]);
        weight_sum += w;
        lum_sum += lum * w;
    }
    weight_sum > 0.0 && (lum_sum / weight_sum) > 0.58
}

fn load_small_png_buffer(path: &Path) -> Option<SharedPixelBuffer<Rgba8Pixel>> {
    let file = File::open(path).ok()?;
    if file.metadata().ok()?.len() > MAX_PREVIEW_PNG_BYTES as u64 {
        return None;
    }
    decode_png_reader(BufReader::new(file))
}

/// Decode in-memory PNG bytes into a `slint::Image`.
pub fn decode_png_image(bytes: &[u8]) -> Option<Image> {
    decode_png_buffer(bytes).map(Image::from_rgba8)
}

fn decode_png_buffer(bytes: &[u8]) -> Option<SharedPixelBuffer<Rgba8Pixel>> {
    if bytes.len() > MAX_PREVIEW_PNG_BYTES {
        return None;
    }
    decode_png_reader(Cursor::new(bytes))
}

/// Decode a size-bounded PNG into the final Slint buffer without a second RGBA copy.
fn decode_png_reader<R: BufRead + Seek>(reader: R) -> Option<SharedPixelBuffer<Rgba8Pixel>> {
    let mut decoder = png::Decoder::new(reader);
    let header = decoder.read_header_info().ok()?;
    let (width, height, interlaced) = (header.width, header.height, header.interlaced);
    if width.max(height) > MAX_THUMBNAIL_DIMENSION {
        return None;
    }
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().ok()?;
    let channels = match reader.output_color_type().0 {
        png::ColorType::Rgba => 4,
        png::ColorType::Rgb => 3,
        png::ColorType::GrayscaleAlpha => 2,
        png::ColorType::Grayscale => 1,
        png::ColorType::Indexed => return None,
    };
    let mut pixels = SharedPixelBuffer::<Rgba8Pixel>::new(width, height);
    if interlaced {
        let mut frame = vec![0; reader.output_buffer_size()?];
        let info = reader.next_frame(&mut frame).ok()?;
        copy_packed_to_rgba(
            &frame[..info.buffer_size()],
            channels,
            pixels.make_mut_bytes(),
        );
    } else {
        for dest in pixels.make_mut_bytes().chunks_exact_mut(width as usize * 4) {
            copy_packed_to_rgba(reader.next_row().ok()??.data(), channels, dest);
        }
    }
    Some(pixels)
}

#[inline]
fn copy_packed_to_rgba(src: &[u8], channels: usize, dst: &mut [u8]) {
    match channels {
        4 => dst.copy_from_slice(&src[..dst.len()]),
        3 => {
            for (p, out) in src.chunks_exact(3).zip(dst.chunks_exact_mut(4)) {
                out[0] = p[0];
                out[1] = p[1];
                out[2] = p[2];
                out[3] = 255;
            }
        }
        2 => {
            for (p, out) in src.chunks_exact(2).zip(dst.chunks_exact_mut(4)) {
                out[0] = p[0];
                out[1] = p[0];
                out[2] = p[0];
                out[3] = p[1];
            }
        }
        1 => {
            for (&g, out) in src.iter().zip(dst.chunks_exact_mut(4)) {
                out[0] = g;
                out[1] = g;
                out[2] = g;
                out[3] = 255;
            }
        }
        _ => unreachable!("PNG channel count"),
    }
}

#[derive(Clone, Copy)]
struct PaletteSpec {
    top_left: [f32; 3],
    bottom_right: [f32; 3],
    orb_a: [f32; 3],
    orb_b: [f32; 3],
    motif: Motif,
}

#[derive(Clone, Copy)]
enum Motif {
    Landscape,
    WindowMock,
    StudioWaves,
    VideoFrame,
    VectorEmblem,
}

fn hash_str(s: &str) -> u32 {
    let mut h: u32 = 2166136261;
    for b in s.bytes() {
        h ^= b as u32;
        h = h.wrapping_mul(16777619);
    }
    h
}

fn spec_for_item(item: &Item) -> PaletteSpec {
    let seed_text = match &item.payload {
        Payload::File { name, .. } | Payload::PendingFile { name, .. } => name.as_str(),
        Payload::Url(u) => u.as_str(),
        Payload::Text(t) => t.as_str(),
        Payload::Hex(h) => h.as_str(),
    };
    let lower = seed_text.to_ascii_lowercase();
    let h = hash_str(seed_text);

    match item.kind {
        Kind::Video => {
            if h % 2 == 0 {
                PaletteSpec {
                    top_left: [24.0, 32.0, 64.0],
                    bottom_right: [128.0, 58.0, 92.0],
                    orb_a: [245.0, 158.0, 82.0],
                    orb_b: [56.0, 189.0, 248.0],
                    motif: Motif::VideoFrame,
                }
            } else {
                PaletteSpec {
                    top_left: [16.0, 40.0, 56.0],
                    bottom_right: [48.0, 92.0, 134.0],
                    orb_a: [99.0, 102.0, 241.0],
                    orb_b: [45.0, 212.0, 191.0],
                    motif: Motif::VideoFrame,
                }
            }
        }
        Kind::Image => {
            if lower.ends_with(".svg") || lower.contains("logo") {
                PaletteSpec {
                    top_left: [24.0, 26.0, 34.0],
                    bottom_right: [44.0, 48.0, 64.0],
                    orb_a: [56.0, 189.0, 248.0],
                    orb_b: [129.0, 140.0, 248.0],
                    motif: Motif::VectorEmblem,
                }
            } else if lower.contains("screenshot") || lower.contains("clip-") {
                PaletteSpec {
                    top_left: [32.0, 46.0, 74.0],
                    bottom_right: [58.0, 88.0, 126.0],
                    orb_a: [96.0, 165.0, 250.0],
                    orb_b: [167.0, 139.0, 250.0],
                    motif: Motif::WindowMock,
                }
            } else if lower.contains("landscape") || lower.contains("img_") {
                if h % 2 == 0 {
                    // Warm coastal golden hour
                    PaletteSpec {
                        top_left: [68.0, 58.0, 112.0],
                        bottom_right: [224.0, 122.0, 84.0],
                        orb_a: [252.0, 200.0, 124.0],
                        orb_b: [184.0, 86.0, 124.0],
                        motif: Motif::Landscape,
                    }
                } else {
                    // Alpine dusk
                    PaletteSpec {
                        top_left: [28.0, 52.0, 92.0],
                        bottom_right: [110.0, 136.0, 166.0],
                        orb_a: [244.0, 162.0, 126.0],
                        orb_b: [74.0, 144.0, 204.0],
                        motif: Motif::Landscape,
                    }
                }
            } else {
                // Studio editorial mesh
                let palettes: [([f32; 3], [f32; 3], [f32; 3], [f32; 3]); 3] = [
                    (
                        [38.0, 30.0, 84.0],
                        [116.0, 52.0, 156.0],
                        [56.0, 189.0, 248.0],
                        [244.0, 114.0, 182.0],
                    ),
                    (
                        [20.0, 58.0, 68.0],
                        [32.0, 122.0, 112.0],
                        [110.0, 231.0, 183.0],
                        [56.0, 189.0, 248.0],
                    ),
                    (
                        [74.0, 34.0, 54.0],
                        [178.0, 88.0, 68.0],
                        [251.0, 191.0, 36.0],
                        [244.0, 114.0, 182.0],
                    ),
                ];
                let p = palettes[(h as usize) % palettes.len()];
                PaletteSpec {
                    top_left: p.0,
                    bottom_right: p.1,
                    orb_a: p.2,
                    orb_b: p.3,
                    motif: Motif::StudioWaves,
                }
            }
        }
        _ => PaletteSpec {
            top_left: [32.0, 32.0, 38.0],
            bottom_right: [52.0, 52.0, 62.0],
            orb_a: [99.0, 102.0, 241.0],
            orb_b: [56.0, 189.0, 248.0],
            motif: Motif::StudioWaves,
        },
    }
}

fn lerp3(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    let t = t.clamp(0.0, 1.0);
    [
        a[0] + (b[0] - a[0]) * t,
        a[1] + (b[1] - a[1]) * t,
        a[2] + (b[2] - a[2]) * t,
    ]
}

fn add_glow(base: [f32; 3], orb: [f32; 3], strength: f32) -> [f32; 3] {
    let s = strength.clamp(0.0, 1.0);
    [
        (base[0] + orb[0] * s).min(255.0),
        (base[1] + orb[1] * s).min(255.0),
        (base[2] + orb[2] * s).min(255.0),
    ]
}

/// Generate a crisp deterministic procedural preview image directly into a `SharedPixelBuffer`.
pub fn generate_placeholder(item: &Item) -> Image {
    let spec = spec_for_item(item);
    // Opaque: RGB8 (see `Pixels`).
    let mut buffer = SharedPixelBuffer::<Rgb8Pixel>::new(THUMB_W, THUMB_H);
    let pixels = buffer.make_mut_bytes();
    let w_f = THUMB_W as f32;
    let h_f = THUMB_H as f32;

    for y in 0..THUMB_H {
        let ny = y as f32 / h_f;
        for x in 0..THUMB_W {
            let nx = x as f32 / w_f;
            let diag = (nx * 0.65 + ny * 0.85).clamp(0.0, 1.0);
            let mut rgb = lerp3(spec.top_left, spec.bottom_right, diag);

            // Soft radial glows
            let d1 = ((nx - 0.24).powi(2) + (ny - 0.28).powi(2)).sqrt();
            let g1 = (1.0 - d1 * 1.45).max(0.0).powi(2) * 0.42;
            rgb = add_glow(rgb, spec.orb_a, g1);

            let d2 = ((nx - 0.82).powi(2) + (ny - 0.72).powi(2)).sqrt();
            let g2 = (1.0 - d2 * 1.35).max(0.0).powi(2) * 0.34;
            rgb = add_glow(rgb, spec.orb_b, g2);

            match spec.motif {
                Motif::Landscape => {
                    // Sun / moon glow near upper-right
                    let sun_d = ((nx - 0.72).powi(2) * 1.6 + (ny - 0.32).powi(2)).sqrt();
                    if sun_d < 0.14 {
                        let k = (1.0 - sun_d / 0.14).powf(0.5);
                        rgb = lerp3(rgb, [255.0, 240.0, 212.0], k * 0.78);
                    }
                    // Distant ridge
                    let ridge1 = 0.60 + 0.09 * (nx * 5.2 + 0.4).sin() + 0.045 * (nx * 11.0).cos();
                    if ny > ridge1 {
                        rgb = lerp3(rgb, [22.0, 24.0, 42.0], 0.58);
                    }
                    // Foreground ridge
                    let ridge2 = 0.74 + 0.065 * (nx * 4.1 + 2.1).sin() + 0.03 * (nx * 9.3).cos();
                    if ny > ridge2 {
                        rgb = lerp3(rgb, [12.0, 14.0, 22.0], 0.78);
                    }
                }
                Motif::WindowMock => {
                    // Subtle floating mini-window card inside screenshot preview
                    if nx > 0.11 && nx < 0.89 && ny > 0.14 && ny < 0.78 {
                        let in_bar = ny < 0.24;
                        let overlay = if in_bar {
                            [255.0, 255.0, 255.0]
                        } else {
                            [18.0, 22.0, 32.0]
                        };
                        let alpha = if in_bar { 0.20 } else { 0.46 };
                        rgb = lerp3(rgb, overlay, alpha);
                        // Faint content lines
                        if !in_bar
                            && nx > 0.17
                            && nx < 0.62
                            && ((ny > 0.32 && ny < 0.37) || (ny > 0.43 && ny < 0.47))
                        {
                            rgb = lerp3(rgb, [235.0, 242.0, 255.0], 0.32);
                        }
                        if !in_bar && nx > 0.17 && nx < 0.48 && ny > 0.54 && ny < 0.58 {
                            rgb = lerp3(rgb, spec.orb_a, 0.48);
                        }
                    }
                }
                Motif::StudioWaves => {
                    let wave = 0.52 + 0.14 * (nx * 4.5 + ny * 1.4).sin();
                    let band = (1.0 - (ny - wave).abs() * 5.5).max(0.0);
                    rgb = add_glow(rgb, [255.0, 255.0, 255.0], band * 0.14);
                }
                Motif::VideoFrame => {
                    // Subtle cinematic vignette & diagonal highlight
                    let v = ((nx - 0.5).powi(2) + (ny - 0.5).powi(2)).sqrt();
                    rgb = lerp3(rgb, [8.0, 10.0, 16.0], (v * 0.75).clamp(0.0, 0.55));
                }
                Motif::VectorEmblem => {
                    // Crisp geometric ring emblem centered in upper half
                    let cx = (nx - 0.5) * (w_f / h_f);
                    let cy = ny - 0.44;
                    let r = (cx * cx + cy * cy).sqrt();
                    if (r - 0.20).abs() < 0.032 {
                        rgb = lerp3(rgb, [240.0, 248.0, 255.0], 0.85);
                    } else if r < 0.095 {
                        rgb = lerp3(rgb, spec.orb_a, 0.90);
                    }
                }
            }

            let idx = ((y * THUMB_W + x) * 3) as usize;
            pixels[idx] = rgb[0].round().clamp(0.0, 255.0) as u8;
            pixels[idx + 1] = rgb[1].round().clamp(0.0, 255.0) as u8;
            pixels[idx + 2] = rgb[2].round().clamp(0.0, 255.0) as u8;
        }
    }

    Image::from_rgb8(buffer)
}

/// The procedural artwork for an item whose file can't be decoded (links show their globe).
fn fallback_artwork(item: &Item) -> Option<(Image, usize)> {
    (item.kind != Kind::Link)
        .then(|| (generate_placeholder(item), THUMB_W as usize * THUMB_H as usize * 3))
}

fn source_icon(item: &Item) -> Option<&Arc<[u8]>> {
    item.origin.app.as_ref()?.icon_png.as_ref()
}

#[cfg(test)]
mod tests {
    use super::*;
    use cloudwind_shelf_core::{Lane, NewItem, Origin};

    fn write_png(path: &Path, width: u32, height: u32) {
        let file = std::fs::File::create(path).unwrap();
        let mut encoder = png::Encoder::new(file, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder
            .write_header()
            .unwrap()
            .write_image_data(&vec![42; (width * height * 4) as usize])
            .unwrap();
    }

    #[test]
    fn large_png_fallback_is_bounded_and_refreshes_when_the_thumbnail_arrives() {
        let dir = tempfile::tempdir().unwrap();
        let original = dir.path().join("original.png");
        write_png(&original, 3840, 2160);
        assert!(load_small_png_buffer(&original).is_none());
        let fitted =
            cloudwind_shelf_core::thumbs::decode_bounded_image(&original, 256, 90).unwrap();
        assert_eq!(fitted.dimensions(), (160, 90));
        let mut item = Item::from_new(
            "screenshot".into(),
            NewItem::from_file(
                Lane::Clipboard,
                original.clone(),
                original.metadata().unwrap().len(),
                "image/png",
                None,
                Origin::pc(None),
                1,
            ),
        );
        let mut cache = ThumbnailCache::new();
        let fallback = cache.get_or_load(&item).unwrap().to_rgba8().unwrap();
        assert_eq!((fallback.width(), fallback.height()), (172, 134));

        let generated = dir.path().join("screenshot.png");
        write_png(&generated, 16, 9);
        item.thumb = Some(generated);
        let refreshed = cache.get_or_load(&item).unwrap().to_rgba8().unwrap();
        assert_eq!((refreshed.width(), refreshed.height()), (172, 134));

        // Another card size or screen scale needs other pixels.
        let size = ArtSize::new(258.0, 201.0, 201.0);
        assert!(cache.set_art_sizes(size, size));
        assert!(!cache.set_art_sizes(size, size));
        assert_eq!(cache.cached_thumb_bytes(), 0);
        let larger = cache.get_or_load(&item).unwrap().to_rgba8().unwrap();
        assert_eq!((larger.width(), larger.height()), (258, 201));
    }

    #[test]
    fn artwork_is_cut_to_the_card_and_links_keep_their_shape() {
        let picture = ArtSize::new(172.0, 134.0, 134.0);
        // Left and right sixths are red; the card shows the green middle only.
        let wide = image::RgbaImage::from_fn(600, 134, |x, _| {
            if (100..500).contains(&x) { image::Rgba([0, 200, 0, 255]) } else { image::Rgba([200, 0, 0, 255]) }
        });
        let art = picture.fit(wide);
        assert_eq!(art.dimensions(), (172, 134));
        assert!(art.pixels().all(|p| p.0 == [0, 200, 0, 255]));

        let link = ArtSize::new(172.0, 75.0, 402.0);
        for (source, shown) in [((512, 268), (172, 90)), ((512, 64), (172, 75)), ((100, 900), (172, 402))] {
            assert_eq!(link.fit(image::RgbaImage::new(source.0, source.1)).dimensions(), shown);
        }
    }

    #[test]
    fn byte_budget_bounds_thumbnail_cache() {
        let dir = tempfile::tempdir().unwrap();
        let mut cache = ThumbnailCache::new();

        let png_path = dir.path().join("thumb-256.png");
        write_png(&png_path, 256, 256);
        let mut item = Item::from_new(
            "img-1".into(),
            NewItem::from_file(
                Lane::Clipboard,
                png_path.clone(),
                1000,
                "image/png",
                None,
                Origin::pc(None),
                1,
            ),
        );
        item.thumb = Some(png_path);
        let img = cache.get_or_load(&item).unwrap().to_rgba8().unwrap();
        assert_eq!((img.width(), img.height()), (172, 134));
        assert_eq!(cache.cached_thumb_bytes(), 172 * 134 * 4);
    }

    fn opaque_png(path: &Path, width: u32, height: u32) {
        let file = std::fs::File::create(path).unwrap();
        let mut encoder = png::Encoder::new(file, width, height);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        encoder
            .write_header()
            .unwrap()
            .write_image_data(&vec![7; (width * height * 3) as usize])
            .unwrap();
    }

    fn image_item(id: &str, thumb: PathBuf) -> Item {
        let mut item = Item::from_new(
            id.into(),
            NewItem::from_file(Lane::Clipboard, thumb.clone(), 1000, "image/png", None, Origin::pc(None), 1),
        );
        item.thumb = Some(thumb);
        item
    }

    #[test]
    fn opaque_artwork_is_rgb8_and_the_window_bounds_the_cache() {
        let dir = tempfile::tempdir().unwrap();
        let items: Vec<Item> = (0..6)
            .map(|i| {
                let path = dir.path().join(format!("t{i}.png"));
                opaque_png(&path, 64, 40);
                image_item(&format!("img-{i}"), path)
            })
            .collect();
        let mut cache = ThumbnailCache::new();
        for item in &items {
            let pixels = cache.get_or_load(item).unwrap().to_rgba8().unwrap();
            assert!(pixels.as_slice().iter().all(|p| p.a == 255 && p.r == 7));
        }
        assert_eq!(cache.cached_thumb_bytes(), 6 * 172 * 134 * 3);
        cache.retain_window(&items[2..4]);
        assert_eq!(cache.cached_thumb_bytes(), 2 * 172 * 134 * 3);
        assert_eq!(cache.len(), 2);
    }

    fn write_rgba_png(path: &Path, width: u32, height: u32, pixels: &[u8]) {
        let file = std::fs::File::create(path).unwrap();
        let mut encoder = png::Encoder::new(file, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder
            .write_header()
            .unwrap()
            .write_image_data(pixels)
            .unwrap();
    }

    #[test]
    fn monochrome_favicons_adapt_to_theme_while_colorful_and_bicolor_stay_untouched() {
        // Transparent black silhouette (e.g. GitHub/Vercel logo): half transparent, half black.
        let mut black_logo = image::RgbaImage::from_fn(16, 16, |x, _| {
            if x < 8 {
                image::Rgba([0, 0, 0, 0])
            } else {
                image::Rgba([10, 10, 12, 255])
            }
        });
        let mut black_in_light = black_logo.clone();
        adapt_favicon_for_theme(&mut black_logo, false, false);
        assert!(
            black_logo.get_pixel(12, 8)[0] > 210,
            "black monochrome icon lifts to light ink in dark mode: {:?}",
            black_logo.get_pixel(12, 8)
        );
        assert_eq!(black_logo.get_pixel(2, 8)[3], 0, "transparency preserved");
        adapt_favicon_for_theme(&mut black_in_light, true, false);
        assert_eq!(
            black_in_light.get_pixel(12, 8)[0],
            10,
            "black monochrome icon stays dark in light mode"
        );

        // Transparent white silhouette: darkens in light mode, stays bright in dark mode.
        let mut white_logo = image::RgbaImage::from_fn(16, 16, |x, _| {
            if x < 8 {
                image::Rgba([0, 0, 0, 0])
            } else {
                image::Rgba([250, 250, 250, 255])
            }
        });
        let mut white_in_dark = white_logo.clone();
        adapt_favicon_for_theme(&mut white_logo, true, false);
        assert!(
            white_logo.get_pixel(12, 8)[0] < 60,
            "white monochrome icon darkens in light mode: {:?}",
            white_logo.get_pixel(12, 8)
        );
        adapt_favicon_for_theme(&mut white_in_dark, false, false);
        assert_eq!(white_in_dark.get_pixel(12, 8)[0], 250);

        // Colorful logo stays untouched in both themes.
        let mut colorful = image::RgbaImage::from_fn(16, 16, |x, _| {
            if x < 8 {
                image::Rgba([0, 0, 0, 0])
            } else {
                image::Rgba([24, 119, 242, 255])
            }
        });
        adapt_favicon_for_theme(&mut colorful, false, false);
        assert_eq!(colorful.get_pixel(12, 8), &image::Rgba([24, 119, 242, 255]));

        // Bicolor rounded tile (transparent corners + black body + white glyph inside) stays untouched.
        let mut badge = image::RgbaImage::from_fn(16, 16, |x, y| {
            if (x == 0 || x == 15) && (y == 0 || y == 15) {
                image::Rgba([0, 0, 0, 0])
            } else if (5..=10).contains(&x) && (5..=10).contains(&y) {
                image::Rgba([255, 255, 255, 255])
            } else {
                image::Rgba([12, 12, 14, 255])
            }
        });
        adapt_favicon_for_theme(&mut badge, false, false);
        assert_eq!(badge.get_pixel(2, 2), &image::Rgba([12, 12, 14, 255]));
        assert_eq!(badge.get_pixel(8, 8), &image::Rgba([255, 255, 255, 255]));
    }

    #[test]
    fn theme_switch_swaps_explicit_dark_and_light_favicon_variants() {
        let dir = tempfile::tempdir().unwrap();
        let light_path = dir.path().join("link-1.png");
        let dark_path = dir.path().join("link-1-dark.png");
        // Light icon is crimson, dark icon is sky blue so we can distinguish exact variant picked.
        let light_px: Vec<u8> = [200u8, 40, 40, 255].repeat(16);
        let dark_px: Vec<u8> = [40u8, 160, 240, 255].repeat(16);
        write_rgba_png(&light_path, 4, 4, &light_px);
        write_rgba_png(&dark_path, 4, 4, &dark_px);

        let mut item = Item::from_new(
            "link-themed".into(),
            NewItem::from_text(Lane::Clipboard, "https://themed.example/", Origin::pc(None), 1),
        );
        item.link_meta = Some(LinkMeta {
            title: Some("Themed".into()),
            description: None,
            image: Some(light_path),
            image_kind: LinkImageKind::Favicon,
            favicon: Some(dark_path),
            fetched_at: 1,
        });

        let mut cache = ThumbnailCache::new();
        // Default Dark mode picks dark_path (sky blue).
        let dark_img = cache.get_or_load(&item).unwrap().to_rgba8().unwrap();
        let p = dark_img.as_slice()[dark_img.as_slice().len() / 2];
        assert_eq!((p.r, p.g, p.b), (40, 160, 240));

        // Flipping to Light mode evicts cached favicons and picks light_path (crimson).
        assert!(cache.set_light_theme(true));
        let light_img = cache.get_or_load(&item).unwrap().to_rgba8().unwrap();
        let p = light_img.as_slice()[light_img.as_slice().len() / 2];
        assert_eq!((p.r, p.g, p.b), (200, 40, 40));
    }

    #[test]
    fn premultiplied_favicon_resample_has_no_dark_edge_fringe_and_rounds_opaque_tiles() {
        // Pure bright red circle on transparent black `(0, 0, 0, 0)`: premultiplied resampling
        // must keep semi-transparent edge pixels bright red (never muddied toward dark red/black).
        let src = image::RgbaImage::from_fn(32, 32, |x, y| {
            let dx = x as f32 - 15.5;
            let dy = y as f32 - 15.5;
            if dx * dx + dy * dy <= 14.0 * 14.0 {
                image::Rgba([255, 20, 20, 255])
            } else {
                image::Rgba([0, 0, 0, 0])
            }
        });
        let out = prepare_favicon(src, 34, false, false);
        assert_eq!(out.dimensions(), (34, 34));
        for p in out.pixels() {
            if p[3] > 20 && p[3] < 240 {
                assert!(
                    p[0] >= 220,
                    "semi-transparent edge pixel must stay bright red without black fringe: {p:?}"
                );
            }
        }

        // Opaque square tile gets smooth anti-aliased transparent corners.
        let opaque = image::RgbaImage::from_pixel(64, 64, image::Rgba([60, 120, 220, 255]));
        let rounded = prepare_favicon(opaque, 36, false, false);
        assert_eq!(rounded.get_pixel(0, 0)[3], 0, "corner clipped smoothly");
        assert_eq!(rounded.get_pixel(18, 18)[3], 255, "center stays opaque");
    }
}
