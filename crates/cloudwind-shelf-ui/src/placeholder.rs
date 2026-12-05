//! Thumbnail loading, PNG icon decoding, bounded LRU caching, background decoding, and
//! procedural placeholders for items without files.

use std::{
    collections::{HashMap, HashSet},
    fs::File,
    hash::{DefaultHasher, Hash, Hasher},
    io::{BufRead, BufReader, Cursor, Seek},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        mpsc::{self, Receiver, Sender},
        Arc, Condvar, Mutex,
    },
    thread::{self, JoinHandle},
};

use cloudwind_shelf_core::{
    thumbs::MAX_THUMBNAIL_DIMENSION, Item, ItemId, Kind, LinkImageKind, Payload,
};
use slint::{Image, Rgba8Pixel, SharedPixelBuffer};

const THUMB_W: u32 = 288;
const THUMB_H: u32 = 224;
const MAX_CACHED_THUMBS: usize = 32;
const MAX_CACHED_THUMB_BYTES: usize = 4 * 1024 * 1024;
const MAX_CACHED_ICONS: usize = 64;
const MAX_PREVIEW_PNG_BYTES: usize = 512 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct ThumbKey {
    item_id: String,
    kind: u8,
    path: PathBuf,
    max_side: u32,
}

struct CachedThumb {
    image: Image,
    bytes: usize,
    last_used: u64,
}

/// Completed background thumbnail decode ready to install on the UI thread.
pub(crate) struct DecodedThumb {
    pub(crate) item_id: ItemId,
    pub(crate) key: ThumbKey,
    pub(crate) buffer: Option<SharedPixelBuffer<Rgba8Pixel>>,
    pub(crate) is_link: bool,
}

struct DecodeJob {
    item_id: ItemId,
    key: ThumbKey,
    preview_path: Option<PathBuf>,
    fallback_path: Option<PathBuf>,
    max_side: u32,
    is_link: bool,
    generation: u64,
}

struct WorkerShared {
    /// LIFO stack of pending jobs so the newest visible viewport decodes first when scrolling fast.
    queue: Mutex<Vec<DecodeJob>>,
    cv: Condvar,
    stopping: Mutex<bool>,
}

/// Lazy single background decoder thread for card thumbnails. Spawned only on the first live
/// cache miss and stopped/joined when the shelf suspends so hidden idle thread count is zero.
struct AsyncThumbDecoder {
    shared: Arc<WorkerShared>,
    generation: Arc<AtomicU64>,
    results: Receiver<DecodedThumb>,
    in_flight: HashSet<ThumbKey>,
    worker: Option<JoinHandle<()>>,
}

impl AsyncThumbDecoder {
    fn new(on_ready: Arc<dyn Fn() + Send + Sync>) -> Self {
        let shared = Arc::new(WorkerShared {
            queue: Mutex::new(Vec::new()),
            cv: Condvar::new(),
            stopping: Mutex::new(false),
        });
        let generation = Arc::new(AtomicU64::new(1));
        let (tx, rx): (Sender<DecodedThumb>, Receiver<DecodedThumb>) = mpsc::channel();
        let worker_shared = Arc::clone(&shared);
        let worker_gen = Arc::clone(&generation);
        let worker = thread::Builder::new()
            .name("shelf-card-thumbs".into())
            .stack_size(256 * 1024)
            .spawn(move || {
                loop {
                    let job = {
                        let mut q = worker_shared.queue.lock().unwrap_or_else(|e| e.into_inner());
                        loop {
                            if *worker_shared.stopping.lock().unwrap_or_else(|e| e.into_inner()) {
                                return;
                            }
                            if let Some(job) = q.pop() {
                                break job;
                            }
                            q = worker_shared.cv.wait(q).unwrap_or_else(|e| e.into_inner());
                        }
                    };
                    // Skip jobs from an older scroll/tab generation if newer work superseded them.
                    if job.generation + 1 < worker_gen.load(Ordering::Acquire) {
                        continue;
                    }
                    let buffer = decode_thumb_buffer(
                        job.preview_path.as_deref(),
                        job.fallback_path.as_deref(),
                        job.max_side,
                    );
                    if tx
                        .send(DecodedThumb {
                            item_id: job.item_id,
                            key: job.key,
                            buffer,
                            is_link: job.is_link,
                        })
                        .is_err()
                    {
                        return;
                    }
                    on_ready();
                }
            })
            .ok();
        Self {
            shared,
            generation,
            results: rx,
            in_flight: HashSet::new(),
            worker,
        }
    }

    fn bump_generation(&self) {
        self.generation.fetch_add(1, Ordering::Release);
    }

    fn enqueue(&mut self, item: &Item, key: ThumbKey, max_side: u32) {
        if self.in_flight.contains(&key) {
            return;
        }
        let preview = preview_path(item).map(Path::to_path_buf);
        let fallback = match (&item.kind, &item.payload) {
            (Kind::Image, Payload::File { path, .. }) => Some(path.clone()),
            _ => None,
        };
        if preview.is_none() && fallback.is_none() {
            return;
        }
        self.in_flight.insert(key.clone());
        let gen = self.generation.load(Ordering::Acquire);
        let mut q = self.shared.queue.lock().unwrap_or_else(|e| e.into_inner());
        // Bound backlog to the latest 32 cards so rapid scrolling never builds an unbounded queue.
        if q.len() >= 32 {
            q.drain(0..16);
        }
        q.push(DecodeJob {
            item_id: item.id.clone(),
            key,
            preview_path: preview,
            fallback_path: fallback,
            max_side,
            is_link: item.kind == Kind::Link,
            generation: gen,
        });
        self.shared.cv.notify_one();
    }

    fn drain(&mut self) -> Vec<DecodedThumb> {
        let mut out = Vec::new();
        while let Ok(res) = self.results.try_recv() {
            self.in_flight.remove(&res.key);
            out.push(res);
        }
        out
    }
}

impl Drop for AsyncThumbDecoder {
    fn drop(&mut self) {
        {
            let mut stop = self.shared.stopping.lock().unwrap_or_else(|e| e.into_inner());
            *stop = true;
        }
        self.shared.cv.notify_all();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

/// Bounded true-LRU cache of decoded / generated `slint::Image` thumbnails with a byte budget,
/// plus a separate pointer-keyed cache for small source-app icons.
pub struct ThumbnailCache {
    thumbs: HashMap<ThumbKey, CachedThumb>,
    thumb_bytes: usize,
    use_seq: u64,
    /// Fast path for icons backed by shared `Arc<[u8]>` (no hashing or string formatting on hit).
    icon_by_ptr: HashMap<(usize, usize), Option<Image>>,
    /// Content-hash deduplication so identical icon bytes with different addresses decode once.
    icon_by_hash: HashMap<u64, Image>,
    /// Target max pixel side for card thumbnails (follows card size × display DPI, capped at 256).
    card_max_side: u32,
    /// Target max pixel side for link favicons (follows 24 logical px × display DPI).
    favicon_max_side: u32,
    /// Optional background decoder (live mode only; `None` in deterministic tests/screenshots).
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
            icon_by_ptr: HashMap::new(),
            icon_by_hash: HashMap::new(),
            card_max_side: MAX_THUMBNAIL_DIMENSION,
            favicon_max_side: 64,
            async_decoder: None,
            on_async_ready: None,
        }
    }

    /// Enable off-UI-thread thumbnail decoding. `on_ready` is invoked from the worker thread when
    /// one or more decodes finish (typically `slint::invoke_from_event_loop`).
    pub(crate) fn enable_async(&mut self, on_ready: Arc<dyn Fn() + Send + Sync>) {
        self.on_async_ready = Some(on_ready);
    }

    /// Update the target pixel dimension for card thumbnails and favicons based on the current
    /// card footprint and display DPI scale factor.
    pub fn set_display_metrics(&mut self, card_max_logical_px: f32, scale_factor: f32) {
        let scale = if scale_factor.is_finite() && scale_factor > 0.0 {
            scale_factor
        } else {
            1.0
        };
        let card_px = (card_max_logical_px * scale)
            .ceil()
            .clamp(64.0, MAX_THUMBNAIL_DIMENSION as f32) as u32;
        let fav_px = (24.0 * scale).ceil().clamp(16.0, 64.0) as u32;
        self.card_max_side = card_px;
        self.favicon_max_side = fav_px;
    }

    pub fn clear(&mut self) {
        self.thumbs.clear();
        self.thumb_bytes = 0;
        self.icon_by_ptr.clear();
        self.icon_by_hash.clear();
        self.async_decoder = None;
    }

    pub fn len(&self) -> usize {
        self.thumbs.len() + self.icon_by_hash.len()
    }

    pub fn is_empty(&self) -> bool {
        self.thumbs.is_empty() && self.icon_by_hash.is_empty()
    }

    pub fn cached_thumb_bytes(&self) -> usize {
        self.thumb_bytes
    }

    pub(crate) fn bump_async_generation(&self) {
        if let Some(dec) = &self.async_decoder {
            dec.bump_generation();
        }
    }

    /// Drain completed background decodes into the cache and return `(ItemId, Image, is_link)` for
    /// any items ready to update in the visible model.
    pub(crate) fn drain_async(&mut self) -> Vec<(ItemId, Option<Image>, bool)> {
        let Some(dec) = self.async_decoder.as_mut() else {
            return Vec::new();
        };
        let done = dec.drain();
        let mut updates = Vec::with_capacity(done.len());
        for res in done {
            let img = res.buffer.map(Image::from_rgba8);
            if let Some(image) = &img {
                self.insert_thumb(res.key, image.clone());
            }
            updates.push((res.item_id, img, res.is_link));
        }
        updates
    }

    /// Return the thumbnail for `item` (loading `Item.thumb` or `LinkMeta.image` from disk).
    /// Images and videos without usable artwork get a procedural preview.
    ///
    /// When async decoding is enabled and a real disk file is not yet cached, queues the decode
    /// on the background worker and returns `None` immediately so scrolling never blocks.
    pub fn get_or_load(&mut self, item: &Item) -> Option<Image> {
        let needs_thumb = match item.kind {
            Kind::Image | Kind::Video => true,
            Kind::Link => item.link_meta.as_ref().is_some_and(|m| m.image.is_some()),
            Kind::File | Kind::Text | Kind::Color => false,
        };
        if !needs_thumb {
            return None;
        }

        let max_side = self.target_side_for(item);
        let key = cache_key(item, max_side);
        if let Some(entry) = self.thumbs.get_mut(&key) {
            self.use_seq += 1;
            entry.last_used = self.use_seq;
            return Some(entry.image.clone());
        }

        // In live async mode, offload real file decodes to the background worker.
        if self.on_async_ready.is_some() && has_disk_source(item) {
            if self.async_decoder.is_none() {
                if let Some(cb) = &self.on_async_ready {
                    self.async_decoder = Some(AsyncThumbDecoder::new(Arc::clone(cb)));
                }
            }
            if let Some(dec) = self.async_decoder.as_mut() {
                dec.enqueue(item, key, max_side);
                return None;
            }
        }

        let img = match load_real_thumb(item, max_side) {
            Some(img) => img,
            None if item.kind == Kind::Link => return None,
            None => generate_placeholder(item),
        };
        self.insert_thumb(key, img.clone());
        Some(img)
    }

    /// Decode a `SourceApp.icon_png` payload (fast pointer-identity hit, content-hash fallback).
    pub fn get_or_decode_icon(&mut self, png_bytes: &[u8]) -> Option<Image> {
        let ptr_key = (png_bytes.as_ptr() as usize, png_bytes.len());
        if let Some(cached) = self.icon_by_ptr.get(&ptr_key) {
            return cached.clone();
        }
        let mut hash = DefaultHasher::new();
        png_bytes.hash(&mut hash);
        let h = hash.finish();
        if let Some(img) = self.icon_by_hash.get(&h) {
            let res = Some(img.clone());
            if self.icon_by_ptr.len() >= MAX_CACHED_ICONS * 4 {
                self.icon_by_ptr.clear();
            }
            self.icon_by_ptr.insert(ptr_key, res.clone());
            return res;
        }
        let img = decode_png_image(png_bytes);
        if let Some(decoded) = &img {
            if self.icon_by_hash.len() >= MAX_CACHED_ICONS {
                self.icon_by_hash.clear();
                self.icon_by_ptr.clear();
            }
            self.icon_by_hash.insert(h, decoded.clone());
        }
        self.icon_by_ptr.insert(ptr_key, img.clone());
        img
    }

    fn target_side_for(&self, item: &Item) -> u32 {
        if item.kind == Kind::Link
            && item
                .link_meta
                .as_ref()
                .is_some_and(|m| m.image_kind == LinkImageKind::Favicon)
        {
            self.favicon_max_side
        } else {
            self.card_max_side
        }
    }

    fn insert_thumb(&mut self, key: ThumbKey, img: Image) {
        let size = img.size();
        let bytes = (size.width as usize)
            .saturating_mul(size.height as usize)
            .saturating_mul(4);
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
                image: img,
                bytes,
                last_used: self.use_seq,
            },
        );
    }
}

fn kind_tag(kind: Kind) -> u8 {
    match kind {
        Kind::Image => 0,
        Kind::Video => 1,
        Kind::File => 2,
        Kind::Text => 3,
        Kind::Link => 4,
        Kind::Color => 5,
    }
}

fn cache_key(item: &Item, max_side: u32) -> ThumbKey {
    ThumbKey {
        item_id: item.id.0.clone(),
        kind: kind_tag(item.kind),
        path: preview_path(item).map(Path::to_path_buf).unwrap_or_default(),
        max_side,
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

fn has_disk_source(item: &Item) -> bool {
    if let Some(p) = preview_path(item) {
        if p.is_file() {
            return true;
        }
    }
    matches!((&item.kind, &item.payload), (Kind::Image, Payload::File { path, .. }) if path.is_file())
}

fn load_real_thumb(item: &Item, max_side: u32) -> Option<Image> {
    let preview = preview_path(item);
    let fallback = match (&item.kind, &item.payload) {
        (Kind::Image, Payload::File { path, .. }) => Some(path.as_path()),
        _ => None,
    };
    decode_thumb_buffer(preview, fallback, max_side).map(Image::from_rgba8)
}

fn decode_thumb_buffer(
    preview: Option<&Path>,
    fallback: Option<&Path>,
    max_side: u32,
) -> Option<SharedPixelBuffer<Rgba8Pixel>> {
    let max_side = max_side.clamp(16, MAX_THUMBNAIL_DIMENSION);
    let path = preview.or(fallback)?;
    if !path.is_file() {
        return None;
    }
    if preview.is_some()
        && path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("png"))
    {
        if let Some(buf) = load_small_png_buffer(path, max_side) {
            return Some(buf);
        }
    }
    let thumb = cloudwind_shelf_core::thumbs::decode_bounded_image(path, max_side, max_side).ok()?;
    Some(SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(
        thumb.as_raw(),
        thumb.width(),
        thumb.height(),
    ))
}

fn load_small_png_buffer(path: &Path, max_side: u32) -> Option<SharedPixelBuffer<Rgba8Pixel>> {
    let file = File::open(path).ok()?;
    if file.metadata().ok()?.len() > MAX_PREVIEW_PNG_BYTES as u64 {
        return None;
    }
    decode_png_reader(BufReader::new(file), max_side)
}

/// Decode in-memory PNG bytes into a `slint::Image`.
pub fn decode_png_image(bytes: &[u8]) -> Option<Image> {
    if bytes.len() > MAX_PREVIEW_PNG_BYTES {
        return None;
    }
    decode_png_reader(Cursor::new(bytes), MAX_THUMBNAIL_DIMENSION).map(Image::from_rgba8)
}

/// Stream-decode a PNG directly into a `SharedPixelBuffer<Rgba8Pixel>` with no full-frame
/// intermediate `Vec<u8>`. If the PNG is larger than `max_side` (and non-interlaced), samples
/// rows on the fly into the target size.
fn decode_png_reader<R: BufRead + Seek>(
    reader: R,
    max_side: u32,
) -> Option<SharedPixelBuffer<Rgba8Pixel>> {
    let mut decoder = png::Decoder::new(reader);
    let header = decoder.read_header_info().ok()?;
    let (src_w, src_h, interlaced) = (header.width, header.height, header.interlaced);
    if src_w == 0 || src_h == 0 || src_w.max(src_h) > MAX_THUMBNAIL_DIMENSION {
        return None;
    }
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut png_reader = decoder.read_info().ok()?;
    let (color_type, _) = png_reader.output_color_type();
    let channels = match color_type {
        png::ColorType::Rgba => 4usize,
        png::ColorType::Rgb => 3,
        png::ColorType::GrayscaleAlpha => 2,
        png::ColorType::Grayscale => 1,
        png::ColorType::Indexed => return None,
    };

    let needs_downscale = src_w > max_side || src_h > max_side;
    if interlaced {
        // Interlaced PNGs must decode a full frame first.
        let mut buf = vec![0u8; png_reader.output_buffer_size()?];
        let info = png_reader.next_frame(&mut buf).ok()?;
        let data = &buf[..info.buffer_size()];
        if needs_downscale {
            return None;
        }
        let mut pixel_buf = SharedPixelBuffer::<Rgba8Pixel>::new(info.width, info.height);
        copy_packed_to_rgba(data, channels, pixel_buf.make_mut_bytes());
        return Some(pixel_buf);
    }

    if !needs_downscale {
        let mut pixel_buf = SharedPixelBuffer::<Rgba8Pixel>::new(src_w, src_h);
        let dst = pixel_buf.make_mut_bytes();
        let row_dst_bytes = (src_w as usize) * 4;
        for y in 0..src_h as usize {
            let row = png_reader.next_row().ok()??;
            let dst_row = &mut dst[y * row_dst_bytes..(y + 1) * row_dst_bytes];
            copy_packed_to_rgba(row.data(), channels, dst_row);
        }
        return Some(pixel_buf);
    }

    // Streaming row-sampled downscale directly into target-sized SharedPixelBuffer.
    let round_scale = |side: u32, bound: u32, div: u32| ((side * bound + div / 2) / div).max(1);
    let (out_w, out_h) = if src_w >= src_h {
        (max_side, round_scale(src_h, max_side, src_w))
    } else {
        (round_scale(src_w, max_side, src_h), max_side)
    };
    let mut pixel_buf = SharedPixelBuffer::<Rgba8Pixel>::new(out_w, out_h);
    let dst = pixel_buf.make_mut_bytes();
    let sample = |pos: u32, input: u32, output: u32| ((pos * input + input / 2) / output) as usize;
    let mut dst_y = 0u32;
    for src_y in 0..src_h as usize {
        let row = png_reader.next_row().ok()??;
        if dst_y >= out_h || src_y != sample(dst_y, src_h, out_h) {
            continue;
        }
        let row_data = row.data();
        let row_out = (dst_y * out_w * 4) as usize;
        for dst_x in 0..out_w {
            let start = sample(dst_x, src_w, out_w) * channels;
            let o = row_out + (dst_x as usize) * 4;
            match &row_data[start..start + channels] {
                [g] => {
                    dst[o] = *g;
                    dst[o + 1] = *g;
                    dst[o + 2] = *g;
                    dst[o + 3] = 255;
                }
                [g, a] => {
                    dst[o] = *g;
                    dst[o + 1] = *g;
                    dst[o + 2] = *g;
                    dst[o + 3] = *a;
                }
                [r, g, b] => {
                    dst[o] = *r;
                    dst[o + 1] = *g;
                    dst[o + 2] = *b;
                    dst[o + 3] = 255;
                }
                [r, g, b, a] => {
                    dst[o] = *r;
                    dst[o + 1] = *g;
                    dst[o + 2] = *b;
                    dst[o + 3] = *a;
                }
                _ => unreachable!("PNG channel count"),
            }
        }
        dst_y += 1;
    }
    Some(pixel_buf)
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
    let mut buffer = SharedPixelBuffer::<Rgba8Pixel>::new(THUMB_W, THUMB_H);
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
                    let ridge1 = 0.60
                        + 0.09 * (nx * 5.2 + 0.4).sin()
                        + 0.045 * (nx * 11.0).cos();
                    if ny > ridge1 {
                        rgb = lerp3(rgb, [22.0, 24.0, 42.0], 0.58);
                    }
                    // Foreground ridge
                    let ridge2 = 0.74
                        + 0.065 * (nx * 4.1 + 2.1).sin()
                        + 0.03 * (nx * 9.3).cos();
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

            let idx = ((y * THUMB_W + x) * 4) as usize;
            pixels[idx] = rgb[0].round().clamp(0.0, 255.0) as u8;
            pixels[idx + 1] = rgb[1].round().clamp(0.0, 255.0) as u8;
            pixels[idx + 2] = rgb[2].round().clamp(0.0, 255.0) as u8;
            pixels[idx + 3] = 255;
        }
    }

    Image::from_rgba8(buffer)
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
        assert!(load_small_png_buffer(&original, MAX_THUMBNAIL_DIMENSION).is_none());
        let fitted = cloudwind_shelf_core::thumbs::decode_bounded_image(&original, 256, 90).unwrap();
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
    fn dpi_scaling_and_byte_budget_bound_thumbnail_cache() {
        let dir = tempfile::tempdir().unwrap();
        let mut cache = ThumbnailCache::new();
        // Default card (188px) at 1.0x DPI -> 188px target (downscales 256x256 PNGs on the fly).
        cache.set_display_metrics(188.0, 1.0);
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
        assert_eq!((img.width(), img.height()), (188, 188));
        assert_eq!(cache.cached_thumb_bytes(), 188 * 188 * 4);
    }
}
