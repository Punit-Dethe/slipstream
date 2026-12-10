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

use cloudwind_shelf_core::{thumbs::MAX_THUMBNAIL_DIMENSION, Item, ItemId, Kind, Payload};
use slint::{Image, Rgb8Pixel, Rgba8Pixel, SharedPixelBuffer};

const THUMB_W: u32 = 288;
const THUMB_H: u32 = 224;
const MAX_CACHED_THUMBS: usize = 32;
const MAX_CACHED_THUMB_BYTES: usize = 4 * 1024 * 1024;
const MAX_CACHED_ICONS: usize = 64;
const MAX_PREVIEW_PNG_BYTES: usize = 512 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum DecodeKey {
    Thumb {
        id: ItemId,
        preview: Option<PathBuf>,
        fallback: Option<PathBuf>,
    },
    LinkFavicon {
        id: ItemId,
        path: PathBuf,
    },
    Icon(Arc<[u8]>),
}

impl DecodeKey {
    /// The artwork key for `item`, or `None` for kinds that never show artwork.
    fn artwork(item: &Item) -> Option<Self> {
        match item.kind {
            Kind::Image | Kind::Video => {}
            Kind::Link if item.link_meta.as_ref().is_some_and(|m| m.image.is_some()) => {}
            _ => return None,
        }
        Some(Self::thumb(item))
    }

    fn link_favicon(item: &Item) -> Option<Self> {
        if item.kind != Kind::Link {
            return None;
        }
        let path = item.link_meta.as_ref()?.favicon.as_ref()?;
        Some(Self::LinkFavicon {
            id: item.id.clone(),
            path: path.clone(),
        })
    }

    fn thumb(item: &Item) -> Self {
        Self::Thumb {
            id: item.id.clone(),
            preview: preview_path(item).map(Path::to_path_buf),
            fallback: match (&item.kind, &item.payload) {
                (Kind::Image, Payload::File { path, .. }) => Some(path.clone()),
                _ => None,
            },
        }
    }

    pub(crate) fn matches(&self, item: &Item) -> bool {
        match self {
            Self::Thumb { id, .. } => *id == item.id && *self == Self::thumb(item),
            Self::LinkFavicon { id, path } => {
                *id == item.id
                    && item
                        .link_meta
                        .as_ref()
                        .and_then(|m| m.favicon.as_ref())
                        == Some(path)
            }
            Self::Icon(bytes) => {
                item.origin
                    .app
                    .as_ref()
                    .and_then(|app| app.icon_png.as_ref())
                    == Some(bytes)
            }
        }
    }

    fn decode(&self) -> Option<Pixels> {
        match self {
            Self::Thumb {
                preview, fallback, ..
            } => decode_thumb_buffer(preview.as_deref(), fallback.as_deref()).map(Pixels::opaque_as_rgb),
            Self::LinkFavicon { path, .. } => {
                decode_thumb_buffer(Some(path.as_path()), None).map(Pixels::opaque_as_rgb)
            }
            Self::Icon(bytes) => decode_png_buffer(bytes).map(Pixels::Rgba),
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
}

pub(crate) struct DecodedThumb {
    pub(crate) key: DecodeKey,
    buffer: Option<Pixels>,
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
                let buffer = key.decode();
                if tx.send(DecodedThumb { key, buffer }).is_err() {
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
            icons: HashMap::new(),
            async_decoder: None,
            on_async_ready: None,
        }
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
            DecodeKey::Icon(bytes) => self.insert_icon(bytes, decoded.map(|(image, _)| image)),
            key @ DecodeKey::LinkFavicon { .. } => {
                self.insert_thumb(key, decoded);
            }
            key => {
                let decoded = decoded.or_else(|| fallback_artwork(item));
                self.insert_thumb(key, decoded);
            }
        }
    }

    /// Keep only the artwork and source icons that `items` show: the card window plus its
    /// prefetch margin. Everything that scrolled further away is released at once, so the
    /// rasters the shelf holds depend on the window size, not on how far it was scrolled.
    pub(crate) fn retain_window(&mut self, items: &[Item]) {
        if !self.thumbs.is_empty() {
            let keys: HashSet<DecodeKey> = items
                .iter()
                .flat_map(|it| DecodeKey::artwork(it).into_iter().chain(DecodeKey::link_favicon(it)))
                .collect();
            self.thumbs.retain(|key, _| keys.contains(key));
            self.thumb_bytes = self.thumbs.values().map(|entry| entry.bytes).sum();
        }
        if !self.icons.is_empty() {
            let icons: HashSet<&Arc<[u8]>> = items.iter().filter_map(source_icon).collect();
            self.icons.retain(|bytes, _| icons.contains(bytes));
        }
    }

    /// Queue background decodes for window cards whose artwork isn't cached yet (the cards
    /// just outside the visible slice), so they arrive before the card scrolls into view.
    /// Only with the async worker; the synchronous (screenshot) path decodes on demand.
    pub(crate) fn prefetch(&mut self, items: &[Item]) {
        if self.on_async_ready.is_none() {
            return;
        }
        for item in items {
            if let Some(key) = DecodeKey::artwork(item) {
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
            if let Some(key) = DecodeKey::link_favicon(item) {
                if !self.thumbs.contains_key(&key) {
                    self.queue_decode_with(key, false);
                }
            }
            if let Some(bytes) = source_icon(item) {
                if !self.icons.contains_key(bytes) {
                    self.queue_decode_with(DecodeKey::Icon(Arc::clone(bytes)), false);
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
        let key = DecodeKey::artwork(item)?;
        if let Some(entry) = self.thumbs.get_mut(&key) {
            self.use_seq += 1;
            entry.last_used = self.use_seq;
            return entry.image.clone();
        }
        let decoded = if matches!(
            &key,
            DecodeKey::Thumb {
                preview: None,
                fallback: None,
                ..
            }
        ) {
            None
        } else if self.queue_decode(key.clone()) {
            return None;
        } else {
            key.decode().map(Pixels::into_image)
        };
        let decoded = decoded.or_else(|| fallback_artwork(item));
        let image = decoded.as_ref().map(|(image, _)| image.clone());
        self.insert_thumb(key, decoded);
        image
    }

    /// Return cached website favicon for a link preview card, or schedule a decode.
    pub fn get_or_load_link_favicon(&mut self, item: &Item) -> Option<Image> {
        let key = DecodeKey::link_favicon(item)?;
        if let Some(entry) = self.thumbs.get_mut(&key) {
            self.use_seq += 1;
            entry.last_used = self.use_seq;
            return entry.image.clone();
        }
        let decoded = if self.queue_decode(key.clone()) {
            return None;
        } else {
            key.decode().map(Pixels::into_image)
        };
        let image = decoded.as_ref().map(|(image, _)| image.clone());
        self.insert_thumb(key, decoded);
        image
    }

    pub fn get_or_decode_icon(&mut self, bytes: &Arc<[u8]>) -> Option<Image> {
        if let Some(image) = self.icons.get(bytes) {
            return image.clone();
        }
        if self.queue_decode(DecodeKey::Icon(Arc::clone(bytes))) {
            return None;
        }
        let image = decode_png_image(bytes);
        self.insert_icon(Arc::clone(bytes), image.clone());
        image
    }

    fn insert_icon(&mut self, bytes: Arc<[u8]>, image: Option<Image>) {
        if self.icons.len() >= MAX_CACHED_ICONS {
            self.icons.clear();
        }
        self.icons.insert(bytes, image);
    }

    fn insert_thumb(&mut self, key: DecodeKey, decoded: Option<(Image, usize)>) {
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
        Kind::Image | Kind::Video => item.thumb.as_deref(),
        _ => None,
    }
}

fn decode_thumb_buffer(
    preview: Option<&Path>,
    fallback: Option<&Path>,
) -> Option<SharedPixelBuffer<Rgba8Pixel>> {
    let max_side = MAX_THUMBNAIL_DIMENSION;
    let path = preview.or(fallback)?;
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
        Payload::File { name, .. } => name.as_str(),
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
        assert_eq!((fallback.width(), fallback.height()), (256, 144));
        assert_eq!(fallback.as_bytes().len(), 256 * 144 * 4);

        let generated = dir.path().join("screenshot.png");
        write_png(&generated, 16, 9);
        item.thumb = Some(generated);
        let refreshed = cache.get_or_load(&item).unwrap().to_rgba8().unwrap();
        assert_eq!((refreshed.width(), refreshed.height()), (16, 9));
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
        assert_eq!((img.width(), img.height()), (256, 256));
        assert_eq!(cache.cached_thumb_bytes(), 256 * 256 * 4);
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
        assert_eq!(cache.cached_thumb_bytes(), 6 * 64 * 40 * 3);
        cache.retain_window(&items[2..4]);
        assert_eq!(cache.cached_thumb_bytes(), 2 * 64 * 40 * 3);
        assert_eq!(cache.len(), 2);
    }
}
