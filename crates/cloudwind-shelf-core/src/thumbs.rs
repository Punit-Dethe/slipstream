//! Bounded thumbnail generation and portable image decoding for the shelf.

use std::{
    collections::HashSet,
    fs::{self, File},
    io::{self, BufReader, Seek},
    panic::{catch_unwind, AssertUnwindSafe},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, SyncSender, TrySendError},
        Arc, Mutex,
    },
    thread::{self, JoinHandle},
};

use image::{
    codecs::{jpeg::JpegEncoder, png::PngEncoder},
    metadata::Orientation,
    DynamicImage, ImageDecoder, ImageEncoder, ImageFormat, ImageReader, Limits,
};

use crate::{ItemId, Kind};

/// Straight RGBA8 pixels, compatible with the platform thumbnail output.
pub use image::RgbaImage as Thumbnail;

/// Fits the shelf's roughly 130×100 logical-pixel cards at up to 200% scaling.
pub const MAX_THUMBNAIL_DIMENSION: u32 = 512;

/// Width and height of a picture, from its first bytes.
pub fn picture_size(path: &Path) -> Option<(u32, u32)> {
    let size = match crate::locked_picture(path) {
        Some(bytes) => image::ImageReader::new(io::Cursor::new(bytes.as_slice()))
            .with_guessed_format()
            .ok()?
            .into_dimensions(),
        None => image::ImageReader::open(path).ok()?.with_guessed_format().ok()?.into_dimensions(),
    };
    size.ok().filter(|(width, height)| *width > 0 && *height > 0)
}
/// What thumbnails had until 0.1.7: too small for wide pictures and high-DPI screens.
const OLD_THUMBNAIL_DIMENSION: u32 = 256;
/// Where the small copies for the backup and for locked collections start.
const COMPACT_DIMENSION: u32 = 384;
const QUEUE_CAPACITY: usize = 32;
const MAX_SOURCE_BYTES: u64 = 32 * 1024 * 1024;
const MAX_DECODE_BYTES: u64 = 128 * 1024 * 1024;

/// Decode a PNG, JPEG, WebP, GIF, BMP or ICO file, fitting it within `max` pixels per side.
/// The fallback has file-size and decode limits. GIFs use the first frame.
pub fn decode_thumbnail(path: &Path, max: u32) -> io::Result<Thumbnail> {
    decode_image(path, max, max, DecodeMode::Thumbnail)
}

/// Decode an image to fit within the given bounds without upscaling.
/// Non-interlaced still PNGs are sampled by row to avoid a full-size raster.
/// Other supported formats use the allocation-limited general decoder.
pub fn decode_bounded_image(path: &Path, max_width: u32, max_height: u32) -> io::Result<Thumbnail> {
    decode_image(path, max_width, max_height, DecodeMode::Sampled)
}

/// Decode a common preview format in straight sRGB RGBA8 at the requested size.
/// Files requiring a system colour profile or an unsupported codec can use the OS fallback.
pub fn decode_preview_image(path: &Path, max: u32) -> io::Result<Thumbnail> {
    decode_image(path, max, max, DecodeMode::Preview)
}

/// Decode a common preview format in straight sRGB RGBA8 fitted directly within
/// `max_width` × `max_height` physical pixels without upscaling.
pub fn decode_preview_image_box(
    path: &Path,
    max_width: u32,
    max_height: u32,
) -> io::Result<Thumbnail> {
    decode_image(path, max_width, max_height, DecodeMode::Preview)
}

/// Whether `thumb` was made at the old size although `source` has more to show. Reads only headers.
pub fn is_old_thumbnail(thumb: &Path, source: &Path) -> bool {
    let side = |path| image::image_dimensions(path).map_or(0, |(width, height)| width.max(height));
    side(thumb) == OLD_THUMBNAIL_DIMENSION && side(source) > OLD_THUMBNAIL_DIMENSION
}

/// Decode a small PNG or JPEG that is only in memory, at most `max` pixels per side.
pub fn decode_picture_bytes(bytes: &[u8], max: u32) -> io::Result<Thumbnail> {
    let mut reader = ImageReader::new(io::Cursor::new(bytes)).with_guessed_format()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(max);
    limits.max_image_height = Some(max);
    limits.max_alloc = Some(MAX_DECODE_BYTES);
    reader.limits(limits);
    Ok(reader.decode().map_err(io::Error::other)?.into_rgba8())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DecodeMode {
    Thumbnail,
    Sampled,
    Preview,
}

fn decode_image(
    path: &Path,
    max_width: u32,
    max_height: u32,
    mode: DecodeMode,
) -> io::Result<Thumbnail> {
    if max_width == 0 || max_height == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "zero thumbnail size",
        ));
    }
    if !fs::metadata(path)?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected a regular image file",
        ));
    }
    let file = File::open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.len() > MAX_SOURCE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "thumbnail fallback requires a regular file of at most 32 MiB",
        ));
    }

    let mut source = BufReader::new(file);
    let mut reader = ImageReader::new(&mut source).with_guessed_format()?;
    if mode == DecodeMode::Preview && reader.format() == Some(ImageFormat::Jpeg) {
        source.rewind()?;
        return decode_jpeg_preview(source, max_width, max_height, limits_for_preview());
    }
    if mode != DecodeMode::Thumbnail && reader.format() == Some(ImageFormat::Png) {
        if let Some(thumb) = decode_png_rows(&mut source, max_width, max_height, mode)? {
            return Ok(thumb);
        }
        // Interlaced and animated PNGs use the allocation-limited general decoder.
        source.rewind()?;
        reader = ImageReader::with_format(&mut source, ImageFormat::Png);
    }
    if reader.format() == Some(ImageFormat::Ico) {
        source.rewind()?;
        return decode_best_ico(&mut source, max_width, max_height);
    }
    if !matches!(
        reader.format(),
        Some(
            ImageFormat::Png
                | ImageFormat::Jpeg
                | ImageFormat::WebP
                | ImageFormat::Gif
                | ImageFormat::Bmp
                | ImageFormat::Ico
        )
    ) {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "unsupported image format",
        ));
    }
    let mut limits = Limits::default();
    limits.max_alloc = Some(MAX_DECODE_BYTES);
    limits.max_image_width = Some(16_384);
    limits.max_image_height = Some(16_384);
    if mode == DecodeMode::Preview {
        reader.limits(limits.clone());
        let mut decoder = reader.into_decoder().map_err(invalid_image)?;
        let icc = decoder.icc_profile().map_err(invalid_image)?;
        let orientation = decoder.orientation().map_err(invalid_image)?;
        limits
            .reserve(decoder.total_bytes())
            .map_err(invalid_image)?;
        decoder.set_limits(limits).map_err(invalid_image)?;
        let image = DynamicImage::from_decoder(decoder).map_err(invalid_image)?;
        let (fit_w, fit_h) = pre_orientation_bounds(orientation, max_width, max_height);
        let mut fitted = fit_preview_image(image, fit_w, fit_h);
        if let Some(icc) = icc {
            to_srgb(&mut fitted, &icc)?;
        }
        return Ok(orient(fitted, orientation));
    }
    reader.limits(limits);
    let image = reader.decode().map_err(invalid_image)?;
    Ok(fit_image(image, max_width, max_height))
}

/// Sample large non-interlaced PNGs without allocating a full raster.
fn decode_png_rows(
    source: &mut BufReader<File>,
    max_width: u32,
    max_height: u32,
    mode: DecodeMode,
) -> io::Result<Option<Thumbnail>> {
    let png_error = |err| io::Error::new(io::ErrorKind::InvalidData, err);
    let mut decoder = png::Decoder::new(source);
    let header = decoder.read_header_info().map_err(png_error)?;
    let (width, height) = (header.width, header.height);
    let longest = width.max(height);
    if longest > 16_384 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "PNG dimensions exceed fallback limits",
        ));
    }
    if mode != DecodeMode::Preview && (header.interlaced || (width <= max_width && height <= max_height)) {
        return Ok(None);
    }

    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().map_err(png_error)?;
    let info = reader.info();
    // An sRGB chunk overrides the others. Without one, CICP and a bare gAMA/cHRM need the OS.
    if mode == DecodeMode::Preview
        && info.srgb.is_none()
        && (info.coding_independent_code_points.is_some()
            || (info.icc_profile.is_none()
                && (info.gama_chunk.is_some() || info.chrm_chunk.is_some())))
    {
        return Err(profile_required());
    }
    let icc = match mode {
        DecodeMode::Preview if info.srgb.is_none() => {
            info.icc_profile.as_deref().map(<[u8]>::to_vec)
        }
        _ => None,
    };
    let orientation = info
        .exif_metadata
        .as_deref()
        .and_then(Orientation::from_exif_chunk)
        .unwrap_or(Orientation::NoTransforms);
    let (fit_w, fit_h) = if mode == DecodeMode::Preview {
        pre_orientation_bounds(orientation, max_width, max_height)
    } else {
        (max_width, max_height)
    };
    let needs_resize = width > fit_w || height > fit_h;
    if info.interlaced || info.animation_control.is_some() || !needs_resize {
        return Ok(None);
    }
    let (out_width, out_height) = fitted_size(width, height, fit_w, fit_h);
    if u64::from(out_width) * u64::from(out_height) * 4 > MAX_DECODE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "PNG output exceeds fallback allocation limit",
        ));
    }
    let (color, _) = reader.output_color_type();
    let channels = color.samples();
    if mode == DecodeMode::Preview {
        let transform = icc.as_deref().map(srgb_transform).transpose()?.flatten();
        let mut scaler =
            AreaScaler::new(width, height, out_width, out_height, orientation, transform);
        for _ in 0..height {
            let row = reader
                .next_row()
                .map_err(png_error)?
                .ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "missing PNG row"))?;
            scaler.push_row(row.data(), channels);
        }
        reader.finish().map_err(png_error)?;
        return scaler.finish().map(Some);
    }
    let mut thumb = Thumbnail::new(out_width, out_height);
    let sample = |pos: u32, input: u32, output: u32| ((pos * input + input / 2) / output) as usize;
    let mut y = 0;
    for src_y in 0..height as usize {
        let row = reader
            .next_row()
            .map_err(png_error)?
            .ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "missing PNG row"))?;
        if y >= thumb.height() || src_y != sample(y, height, thumb.height()) {
            continue;
        }
        for x in 0..thumb.width() {
            let start = sample(x, width, thumb.width()) * channels;
            thumb.put_pixel(
                x,
                y,
                image::Rgba(png_rgba(&row.data()[start..start + channels])),
            );
        }
        y += 1;
    }
    reader.finish().map_err(png_error)?;
    Ok(Some(thumb))
}

#[inline]
fn catmull_rom(x: f32) -> f32 {
    let ax = x.abs();
    if ax < 1.0 {
        (1.5 * ax - 2.5) * ax * ax + 1.0
    } else if ax < 2.0 {
        ((-0.5 * ax + 2.5) * ax - 4.0) * ax + 2.0
    } else {
        0.0
    }
}

struct AxisTap {
    /// Inclusive start and exclusive end in source indices for the Catmull-Rom kernel.
    start: usize,
    end: usize,
    /// Offset into the flat weights vector (`len = end - start`).
    weight_offset: usize,
    /// Exact fractional-area bounds `[a_left, a_right]` in source coordinates.
    a_start: usize,
    a_end: usize,
    a_left: f32,
    a_right: f32,
}

struct AxisPlan {
    taps: Vec<AxisTap>,
    weights: Vec<f32>,
    ratio: f32,
}

impl AxisPlan {
    fn new(src_len: u32, out_len: u32) -> Self {
        let ratio = out_len as f32 / src_len as f32;
        let inv_ratio = src_len as f32 / out_len as f32;
        let support = 2.0 * inv_ratio;
        let mut taps = Vec::with_capacity(out_len as usize);
        let mut weights = Vec::with_capacity((out_len as usize) * ((4.0 * inv_ratio).ceil() as usize + 2));
        let mut local = Vec::with_capacity((4.0 * inv_ratio).ceil() as usize + 4);

        for i in 0..out_len {
            let center = (i as f32 + 0.5) * inv_ratio;
            let raw_start = ((center - support).floor() as i64).clamp(0, src_len as i64 - 1) as usize;
            let raw_end = ((center + support).ceil() as i64).clamp(raw_start as i64 + 1, src_len as i64) as usize;

            local.clear();
            local.extend(
                (raw_start..raw_end).map(|s| catmull_rom(((s as f32 + 0.5) - center) * ratio)),
            );
            let mut trim_l = 0usize;
            while trim_l + 1 < local.len() && local[trim_l].abs() <= 1e-7 {
                trim_l += 1;
            }
            let mut trim_r = local.len();
            while trim_r > trim_l + 1 && local[trim_r - 1].abs() <= 1e-7 {
                trim_r -= 1;
            }
            let slice = &mut local[trim_l..trim_r];
            let sum: f32 = slice.iter().sum();
            if sum.abs() > 1e-7 {
                let inv_sum = 1.0 / sum;
                for w in slice.iter_mut() {
                    *w *= inv_sum;
                }
            } else {
                let fallback = 1.0 / slice.len() as f32;
                for w in slice.iter_mut() {
                    *w = fallback;
                }
            }
            let weight_offset = weights.len();
            weights.extend_from_slice(slice);

            let a_left = i as f32 * inv_ratio;
            let a_right = (i as f32 + 1.0) * inv_ratio;
            let a_start = (a_left.floor() as usize).min(src_len as usize - 1);
            let a_end = (a_right.ceil() as usize).clamp(a_start + 1, src_len as usize);

            taps.push(AxisTap {
                start: raw_start + trim_l,
                end: raw_start + trim_r,
                weight_offset,
                a_start,
                a_end,
                a_left,
                a_right,
            });
        }
        Self { taps, weights, ratio }
    }
}

struct ActiveRow {
    oy: u32,
    end: usize,
    /// True if any source row contributing to this output row had alpha < 255.
    has_transparency: bool,
    /// `[r, g, b, a_cr, a_area]` per output column.
    acc: Vec<[f32; 5]>,
}

/// Streaming separable Catmull-Rom downscaler fed one source row at a time.
///
/// Resamples RGB with Catmull-Rom bicubic filtering (sharp UI text and photo detail with minimal
/// ringing) weighted by alpha so transparent pixels never bleed, while resampling alpha with exact
/// fractional-area coverage (monotonic, zero haloing). Keeps only the active vertical support rows
/// (~5 output rows) in memory besides the final output image.
/// Both output sides must be in `1..=` the source side.
struct AreaScaler {
    /// Output size before orientation.
    out_width: u32,
    out_height: u32,
    /// Applied while writing each row, so a rotated image needs no second raster.
    orientation: Orientation,
    transform: Option<SrgbTransform>,
    x_plan: AxisPlan,
    y_plan: AxisPlan,
    /// Single reusable horizontal output row `[r, g, b, a_cr, a_area]`.
    h_row: Vec<[f32; 5]>,
    /// Active output rows whose vertical support overlaps `src_y` (at most ~5 rows).
    active: std::collections::VecDeque<ActiveRow>,
    /// Recycled accumulator buffers so steady-state streaming does zero allocations.
    free_bufs: Vec<Vec<[f32; 5]>>,
    next_open_oy: u32,
    /// One output row of RGBA before and after colour conversion.
    row: Vec<u8>,
    converted: Vec<u8>,
    out: Thumbnail,
    /// Source rows pushed so far and output rows emitted so far.
    src_y: u32,
    emitted_rows: u32,
}

impl AreaScaler {
    fn new(
        src_width: u32,
        src_height: u32,
        out_width: u32,
        out_height: u32,
        orientation: Orientation,
        transform: Option<SrgbTransform>,
    ) -> Self {
        debug_assert!((1..=src_width).contains(&out_width));
        debug_assert!((1..=src_height).contains(&out_height));
        let transposed = matches!(
            orientation,
            Orientation::Rotate90
                | Orientation::Rotate270
                | Orientation::Rotate90FlipH
                | Orientation::Rotate270FlipH
        );
        let (width, height) = if transposed {
            (out_height, out_width)
        } else {
            (out_width, out_height)
        };
        let row_bytes = out_width as usize * 4;
        Self {
            out_width,
            out_height,
            orientation,
            converted: if transform.is_some() { vec![0; row_bytes] } else { Vec::new() },
            transform,
            x_plan: AxisPlan::new(src_width, out_width),
            y_plan: AxisPlan::new(src_height, out_height),
            h_row: vec![[0.0; 5]; out_width as usize],
            active: std::collections::VecDeque::with_capacity(6),
            free_bufs: Vec::with_capacity(6),
            next_open_oy: 0,
            row: vec![0; row_bytes],
            out: Thumbnail::new(width, height),
            src_y: 0,
            emitted_rows: 0,
        }
    }

    /// One source row of 1 (grey), 2 (grey, alpha), 3 (RGB) or 4 (RGBA) 8-bit channels.
    fn push_row(&mut self, row: &[u8], channels: usize) {
        let row_has_transparency = match channels {
            1 => {
                self.resample_horizontal_opaque::<1>(row);
                false
            }
            3 => {
                self.resample_horizontal_opaque::<3>(row);
                false
            }
            2 => {
                if row.chunks_exact(2).all(|px| px[1] == 255) {
                    self.resample_horizontal_opaque::<2>(row);
                    false
                } else {
                    self.resample_horizontal_alpha::<2>(row);
                    true
                }
            }
            4 => {
                // Most screenshots are 4-channel RGBA PNGs with every alpha == 255; skip the
                // premultiply/area-alpha pass when the row is completely opaque.
                if row.chunks_exact(4).all(|px| px[3] == 255) {
                    self.resample_horizontal_opaque::<4>(row);
                    false
                } else {
                    self.resample_horizontal_alpha::<4>(row);
                    true
                }
            }
            _ => unreachable!("channel count"),
        };

        let sy = self.src_y as usize;
        while (self.next_open_oy as usize) < self.y_plan.taps.len()
            && self.y_plan.taps[self.next_open_oy as usize].start <= sy
        {
            let oy = self.next_open_oy;
            let tap = &self.y_plan.taps[oy as usize];
            let mut acc = self
                .free_bufs
                .pop()
                .unwrap_or_else(|| vec![[0.0; 5]; self.out_width as usize]);
            acc.fill([0.0; 5]);
            self.active.push_back(ActiveRow {
                oy,
                end: tap.end,
                has_transparency: false,
                acc,
            });
            self.next_open_oy += 1;
        }

        let sy_f = sy as f32;
        let y_ratio = self.y_plan.ratio;
        let src_has_alpha_channel = channels % 2 == 0;
        for ar in &mut self.active {
            let tap = &self.y_plan.taps[ar.oy as usize];
            if sy >= tap.start && sy < tap.end {
                let wy_cr = self.y_plan.weights[tap.weight_offset + (sy - tap.start)];
                if src_has_alpha_channel {
                    if row_has_transparency {
                        ar.has_transparency = true;
                    }
                    let wy_area = if sy >= tap.a_start && sy < tap.a_end {
                        ((sy_f + 1.0).min(tap.a_right) - sy_f.max(tap.a_left)) * y_ratio
                    } else {
                        0.0
                    };
                    if ar.has_transparency {
                        for (dst, src) in ar.acc.iter_mut().zip(&self.h_row) {
                            dst[0] += wy_cr * src[0];
                            dst[1] += wy_cr * src[1];
                            dst[2] += wy_cr * src[2];
                            dst[3] += wy_cr * src[3];
                            if wy_area > 0.0 {
                                dst[4] += wy_area * src[4];
                            }
                        }
                    } else {
                        // Track alpha weights cheaply in case a later row in this tap has alpha < 255.
                        for (dst, src) in ar.acc.iter_mut().zip(&self.h_row) {
                            dst[0] += wy_cr * src[0];
                            dst[1] += wy_cr * src[1];
                            dst[2] += wy_cr * src[2];
                            dst[3] += wy_cr;
                            dst[4] += wy_area;
                        }
                    }
                } else {
                    for (dst, src) in ar.acc.iter_mut().zip(&self.h_row) {
                        dst[0] += wy_cr * src[0];
                        dst[1] += wy_cr * src[1];
                        dst[2] += wy_cr * src[2];
                    }
                }
            }
        }

        self.src_y += 1;
        while self
            .active
            .front()
            .is_some_and(|ar| ar.end <= self.src_y as usize)
        {
            if let Some(ar) = self.active.pop_front() {
                self.emit_row(ar.oy, &ar.acc, ar.has_transparency);
                self.free_bufs.push(ar.acc);
            }
        }
    }

    fn resample_horizontal_opaque<const CHANNELS: usize>(&mut self, row: &[u8]) {
        for (tap, out_px) in self.x_plan.taps.iter().zip(&mut self.h_row) {
            let weights = &self.x_plan.weights[tap.weight_offset..tap.weight_offset + (tap.end - tap.start)];
            let slice = &row[tap.start * CHANNELS..tap.end * CHANNELS];
            let mut r = 0.0f32;
            let mut g = 0.0f32;
            let mut b = 0.0f32;
            if CHANNELS >= 3 {
                for (px, &w) in slice.chunks_exact(CHANNELS).zip(weights) {
                    r += f32::from(px[0]) * w;
                    g += f32::from(px[1]) * w;
                    b += f32::from(px[2]) * w;
                }
            } else {
                for (px, &w) in slice.chunks_exact(CHANNELS).zip(weights) {
                    r += f32::from(px[0]) * w;
                }
                g = r;
                b = r;
            }
            *out_px = [r, g, b, 1.0, 1.0];
        }
    }

    fn resample_horizontal_alpha<const CHANNELS: usize>(&mut self, row: &[u8]) {
        let x_ratio = self.x_plan.ratio;
        for (tap, out_px) in self.x_plan.taps.iter().zip(&mut self.h_row) {
            let weights = &self.x_plan.weights[tap.weight_offset..tap.weight_offset + (tap.end - tap.start)];
            let slice = &row[tap.start * CHANNELS..tap.end * CHANNELS];
            let mut r = 0.0f32;
            let mut g = 0.0f32;
            let mut b = 0.0f32;
            let mut a_cr = 0.0f32;
            if CHANNELS == 4 {
                for (px, &w) in slice.chunks_exact(4).zip(weights) {
                    let af = f32::from(px[3]) * (1.0 / 255.0);
                    let wa = w * af;
                    r += f32::from(px[0]) * wa;
                    g += f32::from(px[1]) * wa;
                    b += f32::from(px[2]) * wa;
                    a_cr += wa;
                }
                let mut a_area = 0.0f32;
                for sx in tap.a_start..tap.a_end {
                    let sx_f = sx as f32;
                    let w_area = ((sx_f + 1.0).min(tap.a_right) - sx_f.max(tap.a_left)) * x_ratio;
                    a_area += w_area * (f32::from(row[sx * 4 + 3]) * (1.0 / 255.0));
                }
                *out_px = [r, g, b, a_cr, a_area];
            } else {
                for (px, &w) in slice.chunks_exact(2).zip(weights) {
                    let af = f32::from(px[1]) * (1.0 / 255.0);
                    let wa = w * af;
                    r += f32::from(px[0]) * wa;
                    a_cr += wa;
                }
                let mut a_area = 0.0f32;
                for sx in tap.a_start..tap.a_end {
                    let sx_f = sx as f32;
                    let w_area = ((sx_f + 1.0).min(tap.a_right) - sx_f.max(tap.a_left)) * x_ratio;
                    a_area += w_area * (f32::from(row[sx * 2 + 1]) * (1.0 / 255.0));
                }
                *out_px = [r, r, r, a_cr, a_area];
            }
        }
    }

    fn emit_row(&mut self, y: u32, acc: &[[f32; 5]], has_alpha: bool) {
        for (vals, pixel) in acc.iter().zip(self.row.chunks_exact_mut(4)) {
            if has_alpha {
                let alpha = (vals[4].clamp(0.0, 1.0) * 255.0).round() as u8;
                if alpha == 0 {
                    pixel.copy_from_slice(&[0, 0, 0, 0]);
                } else if vals[3] > 1e-4 {
                    let inv = 1.0 / vals[3];
                    pixel.copy_from_slice(&[
                        (vals[0] * inv).clamp(0.0, 255.0).round() as u8,
                        (vals[1] * inv).clamp(0.0, 255.0).round() as u8,
                        (vals[2] * inv).clamp(0.0, 255.0).round() as u8,
                        alpha,
                    ]);
                } else {
                    let inv = 1.0 / vals[4].max(1e-4);
                    pixel.copy_from_slice(&[
                        (vals[0] * inv).clamp(0.0, 255.0).round() as u8,
                        (vals[1] * inv).clamp(0.0, 255.0).round() as u8,
                        (vals[2] * inv).clamp(0.0, 255.0).round() as u8,
                        alpha,
                    ]);
                }
            } else {
                pixel.copy_from_slice(&[
                    vals[0].clamp(0.0, 255.0).round() as u8,
                    vals[1].clamp(0.0, 255.0).round() as u8,
                    vals[2].clamp(0.0, 255.0).round() as u8,
                    255,
                ]);
            }
        }
        let row = match &self.transform {
            // moxcms only fails on mismatched lengths, which the row buffers rule out.
            Some(transform) if transform.transform(&self.row, &mut self.converted).is_ok() => {
                &self.converted
            }
            _ => &self.row,
        };
        let (w, h) = (self.out_width, self.out_height);
        for (x, pixel) in (0..w).zip(row.chunks_exact(4)) {
            let (dx, dy) = match self.orientation {
                Orientation::NoTransforms => (x, y),
                Orientation::FlipHorizontal => (w - 1 - x, y),
                Orientation::Rotate180 => (w - 1 - x, h - 1 - y),
                Orientation::FlipVertical => (x, h - 1 - y),
                Orientation::Rotate90 => (h - 1 - y, x),
                Orientation::Rotate270 => (y, w - 1 - x),
                Orientation::Rotate90FlipH => (y, x),
                Orientation::Rotate270FlipH => (h - 1 - y, w - 1 - x),
            };
            self.out
                .put_pixel(dx, dy, image::Rgba([pixel[0], pixel[1], pixel[2], pixel[3]]));
        }
        self.emitted_rows += 1;
    }

    fn finish(self) -> io::Result<Thumbnail> {
        if self.emitted_rows != self.out_height {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "image ended before its last row",
            ));
        }
        Ok(self.out)
    }
}

/// Convert post-orientation `(max_width, max_height)` bounds into pre-orientation bounds.
fn pre_orientation_bounds(orientation: Orientation, max_width: u32, max_height: u32) -> (u32, u32) {
    match orientation {
        Orientation::Rotate90
        | Orientation::Rotate270
        | Orientation::Rotate90FlipH
        | Orientation::Rotate270FlipH => (max_height, max_width),
        _ => (max_width, max_height),
    }
}

/// Fit `width`×`height` within the bounds without upscaling, rounding to the nearest pixel.
fn fitted_size(width: u32, height: u32, max_width: u32, max_height: u32) -> (u32, u32) {
    let (max_width, max_height) = (max_width.min(width), max_height.min(height));
    let round_scale = |side: u32, bound: u32, divisor: u32| {
        ((u64::from(side) * u64::from(bound) + u64::from(divisor / 2)) / u64::from(divisor))
            .max(1) as u32
    };
    if u64::from(max_width) * u64::from(height) <= u64::from(max_height) * u64::from(width) {
        (max_width, round_scale(height, max_width, width))
    } else {
        (round_scale(width, max_height, height), max_height)
    }
}

/// Decode a JPEG with a reduced-size IDCT (1/8, 1/4, 1/2 or full) at the smallest scale that
/// covers the target, then area-average to it. A 24 MP photo shown at 1200 px decodes at 1/4
/// instead of allocating a 72 MiB full-size raster. CMYK and 16-bit JPEGs use the OS fallback.
fn decode_jpeg_preview(
    mut source: BufReader<File>,
    max_width: u32,
    max_height: u32,
    limits: Limits,
) -> io::Result<Thumbnail> {
    let jpeg_error = |err| io::Error::new(io::ErrorKind::InvalidData, err);
    let mut decoder = jpeg_decoder::Decoder::new(&mut source);
    decoder.set_max_decoding_buffer_size(MAX_DECODE_BYTES as usize);
    decoder.read_info().map_err(jpeg_error)?;
    let info = decoder
        .info()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing JPEG header"))?;
    let channels = match info.pixel_format {
        jpeg_decoder::PixelFormat::L8 => 1,
        jpeg_decoder::PixelFormat::RGB24 => 3,
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "JPEG pixel format needs the OS decoder",
            ))
        }
    };
    let (width, height) = (u32::from(info.width), u32::from(info.height));
    if width == 0 || height == 0 || width.max(height) > 16_384 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "JPEG dimensions exceed fallback limits",
        ));
    }
    let orientation = decoder
        .exif_data()
        .and_then(Orientation::from_exif_chunk)
        .unwrap_or(Orientation::NoTransforms);
    let (fit_w, fit_h) = pre_orientation_bounds(orientation, max_width, max_height);
    let (out_width, out_height) = fitted_size(width, height, fit_w, fit_h);
    // Both fit in u16: they are at most the JPEG's own size.
    let (mut scaled_width, mut scaled_height) = decoder
        .scale(out_width as u16, out_height as u16)
        .map_err(jpeg_error)?;
    // The decoder's scale covers one side. Rounding could leave the other a pixel short.
    if u32::from(scaled_width) < out_width || u32::from(scaled_height) < out_height {
        (scaled_width, scaled_height) = decoder.scale(info.width, info.height).map_err(jpeg_error)?;
    }
    if (scaled_width, scaled_height) == (info.width, info.height) {
        // No reduced IDCT applies. jpeg-decoder would hold full-size component planes beside
        // its RGB output (a 12 MP zoom peaked at +70 MiB); image's zune-jpeg writes one raster.
        drop(decoder);
        source.rewind()?;
        return decode_full_jpeg(source, width, height, out_width, out_height, limits);
    }
    let transform = decoder
        .icc_profile()
        .as_deref()
        .map(srgb_transform)
        .transpose()?
        .flatten();
    let pixels = decoder.decode().map_err(jpeg_error)?;
    let (scaled_width, scaled_height) = (u32::from(scaled_width), u32::from(scaled_height));
    let stride = scaled_width as usize * channels;
    let mut scaler = AreaScaler::new(
        scaled_width,
        scaled_height,
        out_width,
        out_height,
        orientation,
        transform,
    );
    for row in pixels.chunks_exact(stride).take(scaled_height as usize) {
        scaler.push_row(row, channels);
    }
    drop(pixels);
    scaler.finish()
}

type SrgbTransform = std::sync::Arc<moxcms::Transform8BitExecutor>;

/// An RGBA transform from an embedded ICC profile to sRGB, as the Windows photo thumbnail
/// provider applies. `None` for grey profiles: grey sources were expanded to RGB, and a grey
/// tone curve keeps neutrals neutral. Profiles this can't parse use the OS fallback.
fn srgb_transform(icc: &[u8]) -> io::Result<Option<SrgbTransform>> {
    use moxcms::{ColorProfile, DataColorSpace, Layout, TransformOptions};

    let profile = ColorProfile::new_from_slice(icc).map_err(|_| profile_required())?;
    match profile.color_space {
        DataColorSpace::Rgb => {}
        DataColorSpace::Gray => return Ok(None),
        _ => return Err(profile_required()),
    }
    profile
        .create_transform_8bit(
            Layout::Rgba,
            &ColorProfile::new_srgb(),
            Layout::Rgba,
            TransformOptions::default(),
        )
        .map(Some)
        .map_err(|_| profile_required())
}

/// The preview decoder's allocation limits.
fn limits_for_preview() -> Limits {
    let mut limits = Limits::default();
    limits.max_alloc = Some(MAX_DECODE_BYTES);
    limits.max_image_width = Some(16_384);
    limits.max_image_height = Some(16_384);
    limits
}

/// A full-size JPEG decode with image's decoder, area-averaged, oriented and converted while
/// scaling. Peak is the one decoded raster plus the output.
fn decode_full_jpeg(
    source: BufReader<File>,
    width: u32,
    height: u32,
    out_width: u32,
    out_height: u32,
    mut limits: Limits,
) -> io::Result<Thumbnail> {
    let mut decoder = image::codecs::jpeg::JpegDecoder::new(source).map_err(invalid_image)?;
    if decoder.dimensions() != (width, height) {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "JPEG size mismatch"));
    }
    let transform = decoder
        .icc_profile()
        .map_err(invalid_image)?
        .as_deref()
        .map(srgb_transform)
        .transpose()?
        .flatten();
    let orientation = decoder.orientation().map_err(invalid_image)?;
    let channels = match decoder.color_type() {
        image::ColorType::L8 => 1,
        image::ColorType::Rgb8 => 3,
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "JPEG pixel format needs the OS decoder",
            ))
        }
    };
    limits.reserve(decoder.total_bytes()).map_err(invalid_image)?;
    decoder.set_limits(limits).map_err(invalid_image)?;
    let mut pixels = vec![0u8; decoder.total_bytes() as usize];
    decoder.read_image(&mut pixels).map_err(invalid_image)?;
    let mut scaler = AreaScaler::new(width, height, out_width, out_height, orientation, transform);
    for row in pixels.chunks_exact(width as usize * channels) {
        scaler.push_row(row, channels);
    }
    drop(pixels);
    scaler.finish()
}

/// Convert a whole raster to sRGB, one row at a time.
fn to_srgb(image: &mut Thumbnail, icc: &[u8]) -> io::Result<()> {
    let Some(transform) = srgb_transform(icc)? else {
        return Ok(());
    };
    let stride = image.width() as usize * 4;
    let mut source = vec![0u8; stride];
    for row in image.chunks_exact_mut(stride) {
        source.copy_from_slice(row);
        transform
            .transform(&source, row)
            .map_err(|_| profile_required())?;
    }
    Ok(())
}

fn png_rgba(pixel: &[u8]) -> [u8; 4] {
    match pixel {
        [g] => [*g, *g, *g, 255],
        [g, a] => [*g, *g, *g, *a],
        [r, g, b] => [*r, *g, *b, 255],
        [r, g, b, a] => [*r, *g, *b, *a],
        _ => unreachable!("PNG channel count"),
    }
}

fn orient(thumbnail: Thumbnail, orientation: Orientation) -> Thumbnail {
    let mut image = DynamicImage::ImageRgba8(thumbnail);
    image.apply_orientation(orientation);
    image.into_rgba8()
}

fn profile_required() -> io::Error {
    io::Error::new(
        io::ErrorKind::Unsupported,
        "image requires system colour management",
    )
}

/// Fit RGBA pixels within `max` pixels per side, preserving the aspect ratio without upscaling.
pub fn fit_thumbnail(image: Thumbnail, max: u32) -> io::Result<Thumbnail> {
    let (width, height) = (image.width(), image.height());
    if max == 0 || width == 0 || height == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "zero thumbnail dimension",
        ));
    }
    Ok(fit_image(DynamicImage::ImageRgba8(image), max, max))
}

fn fit_image(image: DynamicImage, max_width: u32, max_height: u32) -> Thumbnail {
    let fitted = if image.width() > max_width || image.height() > max_height {
        image.thumbnail(max_width, max_height)
    } else {
        image
    };
    fitted.into_rgba8()
}

fn fit_preview_image(image: DynamicImage, max_width: u32, max_height: u32) -> Thumbnail {
    let fitted = if image.width() > max_width || image.height() > max_height {
        let (out_w, out_h) = fitted_size(image.width(), image.height(), max_width, max_height);
        image.resize_exact(out_w, out_h, image::imageops::FilterType::CatmullRom)
    } else {
        image
    };
    fitted.into_rgba8()
}

fn invalid_image(error: image::ImageError) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, error)
}

/// Decode the highest-resolution frame from a multi-size `.ico` container.
///
/// The `image` crate's `IcoDecoder` decodes only the first directory entry (usually 16×16),
/// discarding 32×32, 48×48, 64×64, and 256×256 PNG/BMP frames packed into the same file.
/// This parser inspects all ICO directory entries, ranks them by pixel area + bit depth, and
/// decodes the sharpest valid frame.
fn decode_best_ico(
    source: &mut BufReader<File>,
    max_width: u32,
    max_height: u32,
) -> io::Result<Thumbnail> {
    use std::io::Read;

    const MAX_ICO_BYTES: u64 = 4 * 1024 * 1024;
    let mut bytes = Vec::new();
    source.take(MAX_ICO_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_ICO_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "ICO file exceeds size limit",
        ));
    }

    if bytes.len() >= 22 && &bytes[0..4] == [0, 0, 1, 0] {
        let count = usize::from(u16::from_le_bytes([bytes[4], bytes[5]])).min(64);
        let mut entries: Vec<(u32, u16, u8, usize, usize, usize)> = Vec::with_capacity(count);
        for i in 0..count {
            let entry_off = 6 + i * 16;
            if entry_off + 16 > bytes.len() {
                break;
            }
            let e = &bytes[entry_off..entry_off + 16];
            let mut w = if e[0] == 0 { 256u32 } else { u32::from(e[0]) };
            let mut h = if e[1] == 0 { 256u32 } else { u32::from(e[1]) };
            let bpp = u16::from_le_bytes([e[6], e[7]]);
            let size = u32::from_le_bytes([e[8], e[9], e[10], e[11]]) as usize;
            let data_off = u32::from_le_bytes([e[12], e[13], e[14], e[15]]) as usize;
            if size < 16 || data_off.saturating_add(size) > bytes.len() {
                continue;
            }
            let payload = &bytes[data_off..data_off + size];
            let is_png = payload.starts_with(b"\x89PNG\r\n\x1a\n");
            if is_png && payload.len() >= 24 {
                let pw = u32::from_be_bytes([payload[16], payload[17], payload[18], payload[19]]);
                let ph = u32::from_be_bytes([payload[20], payload[21], payload[22], payload[23]]);
                if pw > 0 && ph > 0 && pw <= 1024 && ph <= 1024 {
                    w = pw;
                    h = ph;
                }
            }
            entries.push((w.saturating_mul(h), bpp, u8::from(is_png), entry_off, data_off, size));
        }
        // Largest pixel area first, then highest bit-depth, then PNG over BMP.
        entries.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)).then_with(|| b.2.cmp(&a.2)));

        for &(_, _, is_png, entry_off, data_off, size) in &entries {
            let payload = &bytes[data_off..data_off + size];
            let decoded = if is_png != 0 {
                image::load_from_memory_with_format(payload, ImageFormat::Png)
            } else {
                // Repack this single entry into a valid 1-image ICO so `image`'s BMP+AND-mask
                // decoder decodes THIS entry rather than `entry[0]`.
                let mut single = Vec::with_capacity(22 + size);
                single.extend_from_slice(&[0, 0, 1, 0, 1, 0]);
                single.extend_from_slice(&bytes[entry_off..entry_off + 12]);
                single.extend_from_slice(&22u32.to_le_bytes());
                single.extend_from_slice(payload);
                image::load_from_memory_with_format(&single, ImageFormat::Ico)
            };
            if let Ok(img) = decoded {
                return Ok(fit_image(img, max_width, max_height));
            }
        }
    }

    // Fallback to default `image` decoder if header was non-standard.
    let img = image::load_from_memory_with_format(&bytes, ImageFormat::Ico).map_err(invalid_image)?;
    Ok(fit_image(img, max_width, max_height))
}

/// The immediate outcome of a nonblocking thumbnail request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequestStatus {
    Queued,
    InFlight,
    Skipped,
    Full,
    Closed,
}

struct Job {
    item_id: ItemId,
    source_path: PathBuf,
}

#[derive(Default)]
struct WorkerState {
    pending: Mutex<HashSet<ItemId>>,
    stopping: AtomicBool,
    cancelled: AtomicBool,
}

/// One FIFO thumbnail worker with space for 32 waiting items. Create one per thumbnails directory.
/// Dropping the cache discards queued work and waits for the current job, if any.
pub struct ThumbCache {
    sender: Option<SyncSender<Job>>,
    state: Arc<WorkerState>,
    worker: Option<JoinHandle<()>>,
}

impl ThumbCache {
    /// Start the worker. `thumbnailer` receives the source path and the maximum pixel dimension.
    /// `on_ready` runs after the PNG is published and should update the item's thumbnail path in
    /// the store so subscribers receive its change event. If the callback returns `false`, the
    /// worker removes the PNG. This handles items deleted while thumbnailing.
    /// Generation errors leave the item's placeholder in place and allow a later request.
    pub fn new(
        thumbs_dir: PathBuf,
        mut thumbnailer: impl FnMut(&Path, u32) -> anyhow::Result<Thumbnail> + Send + 'static,
        mut on_ready: impl FnMut(&ItemId, &Path) -> bool + Send + 'static,
    ) -> io::Result<Self> {
        fs::create_dir_all(&thumbs_dir)?;
        let (sender, receiver) = mpsc::sync_channel::<Job>(QUEUE_CAPACITY);
        let state = Arc::new(WorkerState::default());
        let worker_state = Arc::clone(&state);
        let worker = thread::Builder::new()
            .name("shelf-thumbnails".into())
            .spawn(move || {
                while let Ok(job) = receiver.recv() {
                    if worker_state.stopping.load(Ordering::Acquire) {
                        break;
                    }
                    let _ = catch_unwind(AssertUnwindSafe(|| {
                        let thumbnail = thumbnailer(&job.source_path, MAX_THUMBNAIL_DIMENSION)?;
                        let thumbnail = fit_thumbnail(thumbnail, MAX_THUMBNAIL_DIMENSION)?;
                        if worker_state.cancelled.load(Ordering::Acquire) {
                            return Ok(());
                        }
                        let path = write_thumbnail(&thumbs_dir, &job.item_id, &thumbnail)?;
                        if !on_ready(&job.item_id, &path) {
                            let _ = fs::remove_file(path);
                        }
                        Ok::<(), anyhow::Error>(())
                    }));
                    let mut pending = worker_state
                        .pending
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    pending.remove(&job.item_id);
                }
            })?;
        Ok(Self {
            sender: Some(sender),
            state,
            worker: Some(worker),
        })
    }

    /// Cancel pending work. Dropping after cancellation detaches an in-flight OS provider call.
    pub fn cancel_pending(&self) {
        self.state.cancelled.store(true, Ordering::Release);
        self.state.stopping.store(true, Ordering::Release);
    }

    /// Queue an image or a video. A full queue can be retried later. IDs must be nonempty ASCII
    /// letters, digits, dashes or underscores so they can be used as cache file names.
    pub fn request(&self, item_id: ItemId, source_path: PathBuf, kind: Kind) -> RequestStatus {
        if self.state.stopping.load(Ordering::Acquire) {
            return RequestStatus::Closed;
        }
        if !kind.has_picture()
            || source_path.as_os_str().len() > 128 * 1024
            || !crate::model::valid_thumbnail_id(&item_id.0)
        {
            return RequestStatus::Skipped;
        }
        let Some(sender) = &self.sender else {
            return RequestStatus::Closed;
        };
        let mut pending = self.state.pending.lock().unwrap_or_else(|e| e.into_inner());
        if !pending.insert(item_id.clone()) {
            return RequestStatus::InFlight;
        }
        let status = match sender.try_send(Job {
            item_id: item_id.clone(),
            source_path,
        }) {
            Ok(()) => return RequestStatus::Queued,
            Err(TrySendError::Full(_)) => RequestStatus::Full,
            Err(TrySendError::Disconnected(_)) => RequestStatus::Closed,
        };
        pending.remove(&item_id);
        status
    }
}

impl Drop for ThumbCache {
    fn drop(&mut self) {
        self.state.stopping.store(true, Ordering::Release);
        let cancelled = self.state.cancelled.load(Ordering::Acquire);
        drop(self.sender.take());
        if let Some(worker) = self.worker.take() {
            if !cancelled && worker.thread().id() != thread::current().id() {
                let _ = worker.join();
            }
        }
    }
}

/// The bytes of a stored thumbnail, at most `limit` long, as the backup keeps them. A larger one
/// is made again as a JPEG, smaller until it fits. Transparent parts turn black, as on phones.
pub fn compact_thumbnail(path: &Path, limit: usize) -> io::Result<Vec<u8>> {
    if fs::metadata(path)?.len() <= limit as u64 {
        let data = fs::read(path)?;
        if data.len() <= limit {
            return Ok(data);
        }
    }
    let image = decode_thumbnail(path, COMPACT_DIMENSION)?;
    let mut rgb = image::RgbImage::new(image.width(), image.height());
    for (out, px) in rgb.pixels_mut().zip(image.pixels()) {
        let alpha = u16::from(px[3]);
        *out = image::Rgb([0, 1, 2].map(|i| (u16::from(px[i]) * alpha / 255) as u8));
    }
    drop(image);
    let mut out = Vec::with_capacity(limit);
    loop {
        for quality in [80, 65, 50] {
            out.clear();
            JpegEncoder::new_with_quality(&mut out, quality)
                .write_image(rgb.as_raw(), rgb.width(), rgb.height(), image::ExtendedColorType::Rgb8)
                .map_err(invalid_image)?;
            if out.len() <= limit {
                return Ok(out);
            }
        }
        let side = rgb.width().max(rgb.height()) * 3 / 4;
        if side < 64 {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "thumbnail does not fit"));
        }
        rgb = DynamicImage::ImageRgb8(rgb).thumbnail(side, side).into_rgb8();
    }
}

fn write_thumbnail(dir: &Path, item_id: &ItemId, thumbnail: &Thumbnail) -> io::Result<PathBuf> {
    let path = dir.join(format!("{}.png", item_id.0));
    // SqliteStore's startup cleanup also recognizes this temporary-file suffix.
    let mut temp = tempfile::Builder::new()
        .prefix("thumb-")
        .suffix(".part")
        .tempfile_in(dir)?;
    PngEncoder::new(temp.as_file_mut())
        .write_image(
            thumbnail.as_raw(),
            thumbnail.width(),
            thumbnail.height(),
            image::ExtendedColorType::Rgba8,
        )
        .map_err(invalid_image)?;
    temp.as_file().sync_all()?;
    temp.persist(&path)?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    const TIMEOUT: Duration = Duration::from_secs(5);

    #[test]
    fn compacts_a_large_thumbnail_to_a_jpeg_within_the_limit() {
        let dir = tempfile::tempdir().unwrap();
        let noisy = Thumbnail::from_fn(256, 200, |x, y| {
            let n = x.wrapping_mul(7919) ^ y.wrapping_mul(104_729);
            let alpha = if x < 20 { 0 } else { 255 };
            image::Rgba([n as u8, (n >> 8) as u8, (n >> 16) as u8, alpha])
        });
        let path = write_thumbnail(dir.path(), &ItemId("big".into()), &noisy).unwrap();
        assert!(fs::metadata(&path).unwrap().len() > 30 * 1024);
        let bytes = compact_thumbnail(&path, 30 * 1024).unwrap();
        assert!(bytes.len() <= 30 * 1024);
        assert_eq!(image::guess_format(&bytes).unwrap(), ImageFormat::Jpeg);
        let decoded = image::load_from_memory(&bytes).unwrap();
        assert!(decoded.width() <= 256 && decoded.height() <= 200);

        let small = Thumbnail::from_pixel(8, 8, image::Rgba([1, 2, 3, 255]));
        let path = write_thumbnail(dir.path(), &ItemId("small".into()), &small).unwrap();
        assert_eq!(compact_thumbnail(&path, 30 * 1024).unwrap(), fs::read(&path).unwrap());
    }

    #[test]
    fn fits_aspect_ratio_without_upscaling_or_rounding_to_zero() {
        for (width, height, expected) in [
            (400, 200, (256, 128)),
            (200, 400, (128, 256)),
            (600, 1, (256, 1)),
            (10, 12, (10, 12)),
        ] {
            let thumbnail = fit_thumbnail(Thumbnail::new(width, height), 256).unwrap();
            assert_eq!(thumbnail.dimensions(), expected);
        }
    }

    #[test]
    fn decodes_image_by_contents_and_rejects_oversized_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("image.dat");
        Thumbnail::from_pixel(160, 80, image::Rgba([20, 40, 60, 128]))
            .save_with_format(&path, ImageFormat::Png)
            .unwrap();
        let thumb = decode_thumbnail(&path, 32).unwrap();
        assert_eq!(thumb.dimensions(), (32, 16));
        assert_eq!(thumb.get_pixel(0, 0).0, [20, 40, 60, 128]);

        fs::OpenOptions::new()
            .write(true)
            .open(&path)
            .unwrap()
            .set_len(MAX_SOURCE_BYTES + 1)
            .unwrap();
        assert_eq!(
            decode_thumbnail(&path, 32).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
    }

    #[test]
    fn preview_downscales_png_without_bleeding_transparent_colours() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("alpha.png");
        let image = Thumbnail::from_fn(4, 4, |x, _| {
            if x % 2 == 0 {
                image::Rgba([200, 120, 40, 255])
            } else {
                image::Rgba([0, 255, 0, 0])
            }
        });
        image.save(&path).unwrap();
        let preview = decode_preview_image(&path, 2).unwrap();
        assert_eq!(preview.dimensions(), (2, 2));
        assert!(preview.pixels().all(|px| px.0 == [200, 120, 40, 128]));
    }

    #[test]
    fn preview_applies_jpeg_exif_after_fitting() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rotated.jpg");
        let image = image::RgbImage::from_fn(40, 20, |x, _| {
            if x < 20 {
                image::Rgb([255, 0, 0])
            } else {
                image::Rgb([0, 0, 255])
            }
        });
        let mut encoder = image::codecs::jpeg::JpegEncoder::new(File::create(&path).unwrap());
        // TIFF little-endian IFD with one Orientation tag, value 6 (90 degrees clockwise).
        encoder
            .set_exif_metadata(vec![
                b'I', b'I', 42, 0, 8, 0, 0, 0, 1, 0, 0x12, 1, 3, 0, 1, 0, 0, 0, 6, 0, 0, 0, 0, 0,
                0, 0,
            ])
            .unwrap();
        encoder.encode_image(&image).unwrap();
        drop(encoder);

        let preview = decode_preview_image(&path, 16).unwrap();
        assert_eq!(preview.dimensions(), (8, 16));
        assert!(preview.get_pixel(4, 2).0[0] > 240);
        assert!(preview.get_pixel(4, 13).0[2] > 240);
        // 32 px is more than half the source: the full-size decoder takes over.
        let preview = decode_preview_image(&path, 32).unwrap();
        assert_eq!(preview.dimensions(), (16, 32));
        assert!(preview.get_pixel(8, 4).0[0] > 240);
        assert!(preview.get_pixel(8, 27).0[2] > 240);
    }

    #[test]
    fn preview_decodes_large_jpegs_at_a_reduced_scale() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("photo.jpg");
        // Left half orange, right half blue, 1/8 scale is 200x150, the target 160x120.
        image::RgbImage::from_fn(1600, 1200, |x, _| {
            if x < 800 {
                image::Rgb([230, 120, 30])
            } else {
                image::Rgb([20, 60, 220])
            }
        })
        .save(&path)
        .unwrap();
        let preview = decode_preview_image(&path, 160).unwrap();
        assert_eq!(preview.dimensions(), (160, 120));
        let close = |a: [u8; 4], b: [u8; 3]| a.iter().zip(b).all(|(&a, b)| a.abs_diff(b) <= 6);
        assert!(close(preview.get_pixel(20, 60).0, [230, 120, 30]));
        assert!(close(preview.get_pixel(140, 60).0, [20, 60, 220]));
        assert_eq!(preview.get_pixel(20, 60).0[3], 255);

        let grey = dir.path().join("grey.jpg");
        image::GrayImage::from_pixel(300, 100, image::Luma([90])).save(&grey).unwrap();
        let preview = decode_preview_image(&grey, 30).unwrap();
        assert_eq!(preview.dimensions(), (30, 10));
        assert!(close(preview.get_pixel(15, 5).0, [90, 90, 90]));
    }

    #[test]
    fn preview_converts_embedded_profiles_to_srgb() {
        let dir = tempfile::tempdir().unwrap();
        let encode = |name: &str, profile: Option<Vec<u8>>| {
            let path = dir.path().join(name);
            let pixels = Thumbnail::from_fn(8, 2, |x, _| {
                if x < 4 {
                    image::Rgba([200, 60, 40, 255])
                } else {
                    image::Rgba([128, 128, 128, 255])
                }
            });
            let mut encoder = PngEncoder::new(File::create(&path).unwrap());
            if let Some(profile) = profile {
                encoder.set_icc_profile(profile).unwrap();
            }
            encoder
                .write_image(pixels.as_raw(), 8, 2, image::ExtendedColorType::Rgba8)
                .unwrap();
            decode_preview_image(&path, 8).unwrap()
        };
        let p3 = moxcms::ColorProfile::new_display_p3().encode().unwrap();
        let plain = encode("plain.png", None);
        let tagged = encode("p3.png", Some(p3));
        assert_eq!(plain.get_pixel(0, 0).0, [200, 60, 40, 255]);
        // Display P3 red is more saturated than sRGB red, so its sRGB value moves outwards.
        let [r, g, b, a] = tagged.get_pixel(0, 0).0;
        assert!(r > 205 && g < 60 && b < 40 && a == 255, "{:?}", [r, g, b, a]);
        // Both spaces share the white point and transfer curve, so grey stays put.
        assert!(tagged.get_pixel(6, 1).0[..3].iter().all(|&c| c.abs_diff(128) <= 1));
    }

    #[test]
    fn scaler_orientation_matches_the_image_crate() {
        let source = Thumbnail::from_fn(6, 4, |x, y| image::Rgba([x as u8 * 40, y as u8 * 60, 7, 255]));
        let plain = {
            let mut scaler = AreaScaler::new(6, 4, 3, 2, Orientation::NoTransforms, None);
            for row in source.rows() {
                let bytes: Vec<u8> = row.flat_map(|p| p.0).collect();
                scaler.push_row(&bytes, 4);
            }
            scaler.finish().unwrap()
        };
        for exif in 1..=8 {
            let orientation = Orientation::from_exif(exif).unwrap();
            let mut scaler = AreaScaler::new(6, 4, 3, 2, orientation, None);
            for row in source.rows() {
                let bytes: Vec<u8> = row.flat_map(|p| p.0).collect();
                scaler.push_row(&bytes, 4);
            }
            assert_eq!(scaler.finish().unwrap(), orient(plain.clone(), orientation), "{exif}");
        }
    }

    #[test]
    fn preview_reads_the_first_gif_frame() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("animated.gif");
        let mut encoder = image::codecs::gif::GifEncoder::new(File::create(&path).unwrap());
        for colour in [[250, 5, 10, 255], [5, 10, 250, 255]] {
            encoder
                .encode_frame(image::Frame::new(Thumbnail::from_pixel(
                    8,
                    4,
                    image::Rgba(colour),
                )))
                .unwrap();
        }
        drop(encoder);

        let preview = decode_preview_image(&path, 4).unwrap();
        assert_eq!(preview.dimensions(), (4, 2));
        assert_eq!(preview.get_pixel(0, 0).0, [250, 5, 10, 255]);
    }

    #[test]
    fn preview_box_decode_respects_rectangular_bounds_and_exif_rotation() {
        let dir = tempfile::tempdir().unwrap();
        // 1920x1080 screenshot-like PNG fitted directly into a 818x460 box.
        let shot = dir.path().join("screen.png");
        let img = Thumbnail::from_fn(1920, 1080, |x, y| {
            let line = x % 24 == 0 || y % 24 == 0;
            let v = if line { 240 } else { 20 };
            image::Rgba([v, v, v, 255])
        });
        img.save(&shot).unwrap();
        let preview = decode_preview_image_box(&shot, 818, 460).unwrap();
        assert_eq!(preview.dimensions(), (818, 460));

        // EXIF Rotate90 (6) on a 400x200 landscape JPEG -> 200x400 portrait fitted into 300x160.
        let rot = dir.path().join("rot90.jpg");
        let rgb = image::RgbImage::from_pixel(400, 200, image::Rgb([180, 90, 40]));
        let mut encoder = image::codecs::jpeg::JpegEncoder::new(File::create(&rot).unwrap());
        encoder
            .set_exif_metadata(vec![
                b'I', b'I', 42, 0, 8, 0, 0, 0, 1, 0, 0x12, 1, 3, 0, 1, 0, 0, 0, 6, 0, 0, 0, 0, 0,
                0, 0,
            ])
            .unwrap();
        encoder.encode_image(&rgb).unwrap();
        drop(encoder);
        let preview = decode_preview_image_box(&rot, 300, 160).unwrap();
        assert_eq!(preview.dimensions(), (80, 160));
    }

    #[test]
    fn writes_pngs_in_order_and_deduplicates_running_and_queued_jobs() {
        let dir = tempfile::tempdir().unwrap();
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let (ready_tx, ready_rx) = mpsc::channel();
        let cache = ThumbCache::new(
            dir.path().into(),
            move |path, max| {
                assert_eq!(max, MAX_THUMBNAIL_DIMENSION);
                if path == Path::new("first") {
                    started_tx.send(()).unwrap();
                    release_rx.recv_timeout(TIMEOUT).unwrap();
                }
                Ok(Thumbnail::new(1024, 512))
            },
            move |id, path| {
                ready_tx.send((id.0.clone(), path.to_owned())).unwrap();
                true
            },
        )
        .unwrap();

        assert_eq!(
            request(&cache, "text", "unused", Kind::Text),
            RequestStatus::Skipped
        );
        assert_eq!(
            request(&cache, "../escape", "unused", Kind::Image),
            RequestStatus::Skipped
        );
        assert_eq!(
            request(&cache, "first", "first", Kind::Image),
            RequestStatus::Queued
        );
        started_rx.recv_timeout(TIMEOUT).unwrap();
        assert_eq!(
            request(&cache, "second", "second", Kind::Video),
            RequestStatus::Queued
        );
        for id in ["first", "second"] {
            assert_eq!(
                request(&cache, id, "duplicate", Kind::Image),
                RequestStatus::InFlight
            );
        }
        release_tx.send(()).unwrap();

        for id in ["first", "second"] {
            let (ready_id, path) = ready_rx.recv_timeout(TIMEOUT).unwrap();
            assert_eq!(ready_id, id);
            assert_eq!(path, dir.path().join(format!("{id}.png")));
            assert_eq!(
                image::open(path).unwrap().into_rgba8().dimensions(),
                (512, 256)
            );
        }
        drop(cache);
        assert_eq!(dir.path().read_dir().unwrap().count(), 2);
        assert!(ready_rx.try_recv().is_err());
    }

    #[test]
    fn errors_and_panics_leave_worker_available_and_jobs_can_be_retried() {
        let dir = tempfile::tempdir().unwrap();
        let (ready_tx, ready_rx) = mpsc::channel();
        let cache = ThumbCache::new(
            dir.path().into(),
            |path, _| match path.to_str() {
                Some("error") => Err(anyhow::anyhow!("decoder failed")),
                Some("panic") => panic!("decoder panicked"),
                _ => Ok(Thumbnail::new(1, 1)),
            },
            move |id, _| {
                match id.0.as_str() {
                    "callback-panic" => panic!("completion callback panicked"),
                    "removed" => return false,
                    _ => ready_tx.send(id.0.clone()).unwrap(),
                }
                true
            },
        )
        .unwrap();

        for (id, path) in [
            ("retry", "error"),
            ("panic", "panic"),
            ("callback-panic", "valid"),
            ("removed", "valid"),
            ("ready", "valid"),
        ] {
            assert_eq!(request(&cache, id, path, Kind::Image), RequestStatus::Queued);
        }
        assert_eq!(ready_rx.recv_timeout(TIMEOUT).unwrap(), "ready");
        for id in ["retry", "panic", "removed"] {
            assert!(!dir.path().join(format!("{id}.png")).exists());
        }
        assert_eq!(
            request(&cache, "retry", "valid", Kind::Image),
            RequestStatus::Queued
        );
        assert_eq!(ready_rx.recv_timeout(TIMEOUT).unwrap(), "retry");
        assert!(dir.path().join("retry.png").is_file());
    }

    #[test]
    fn bounds_the_queue_and_joins_the_worker_on_drop() {
        let dir = tempfile::tempdir().unwrap();
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let (ready_tx, ready_rx) = mpsc::channel();
        let cache = ThumbCache::new(
            dir.path().into(),
            move |path, _| {
                if path == Path::new("active") {
                    started_tx.send(()).unwrap();
                    release_rx.recv_timeout(TIMEOUT).unwrap();
                }
                Ok(Thumbnail::new(1, 1))
            },
            move |id, _| {
                ready_tx.send(id.0.clone()).unwrap();
                true
            },
        )
        .unwrap();

        assert_eq!(
            request(&cache, "active", "active", Kind::Image),
            RequestStatus::Queued
        );
        started_rx.recv_timeout(TIMEOUT).unwrap();
        for n in 0..QUEUE_CAPACITY {
            assert_eq!(
                request(&cache, &format!("queued-{n}"), "unused", Kind::Image),
                RequestStatus::Queued
            );
        }
        for _ in 0..2 {
            assert_eq!(
                request(&cache, "overflow", "unused", Kind::Image),
                RequestStatus::Full
            );
        }
        // Wait for drop to begin before unblocking the active job, so queued jobs are discarded.
        let state = Arc::clone(&cache.state);
        let release = thread::spawn(move || {
            let deadline = std::time::Instant::now() + TIMEOUT;
            while !state.stopping.load(Ordering::Acquire) {
                assert!(std::time::Instant::now() < deadline);
                thread::sleep(Duration::from_millis(1));
            }
            release_tx.send(()).unwrap();
        });
        drop(cache);
        release.join().unwrap();
        assert_eq!(ready_rx.try_recv().unwrap(), "active");
        assert!(matches!(
            ready_rx.try_recv(),
            Err(mpsc::TryRecvError::Disconnected)
        ));
    }

    #[test]
    fn cancelling_thumbnails_releases_shutdown_with_an_active_provider() {
        let dir = tempfile::tempdir().unwrap();
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let (ready_tx, ready_rx) = mpsc::channel();
        let cache = ThumbCache::new(
            dir.path().into(),
            move |_, _| {
                started_tx.send(()).unwrap();
                release_rx.recv_timeout(TIMEOUT).unwrap();
                Ok(Thumbnail::new(1, 1))
            },
            move |_, _| ready_tx.send(()).is_ok(),
        )
        .unwrap();
        assert_eq!(
            request(&cache, "active", "active", Kind::Image),
            RequestStatus::Queued
        );
        started_rx.recv_timeout(TIMEOUT).unwrap();
        let (dropped_tx, dropped_rx) = mpsc::channel();
        let dropper = thread::spawn(move || {
            cache.cancel_pending();
            drop(cache);
            dropped_tx.send(()).unwrap();
        });
        let dropped = dropped_rx.recv_timeout(TIMEOUT / 2);
        release_tx.send(()).unwrap();
        dropper.join().unwrap();
        dropped.unwrap();
        assert_eq!(
            ready_rx.recv_timeout(TIMEOUT),
            Err(mpsc::RecvTimeoutError::Disconnected)
        );
        assert!(!dir.path().join("active.png").exists());
    }

    fn request(cache: &ThumbCache, id: &str, path: &str, kind: Kind) -> RequestStatus {
        cache.request(ItemId(id.into()), path.into(), kind)
    }

    #[test]
    fn multi_size_ico_decodes_largest_frame_instead_of_first_16px_entry() {
        let dir = tempfile::tempdir().unwrap();
        let ico_path = dir.path().join("multi.ico");
        // Encode two PNG payloads: 16x16 red first, 48x48 blue second (typical web `.ico` layout).
        let encode_png = |dim: u32, rgba: [u8; 4]| -> Vec<u8> {
            let mut out = Vec::new();
            let img = image::RgbaImage::from_pixel(dim, dim, image::Rgba(rgba));
            PngEncoder::new(&mut out)
                .write_image(img.as_raw(), dim, dim, image::ExtendedColorType::Rgba8)
                .unwrap();
            out
        };
        let png16 = encode_png(16, [240, 20, 20, 255]);
        let png48 = encode_png(48, [20, 120, 240, 255]);
        let off0 = (6 + 2 * 16) as u32;
        let off1 = off0 + png16.len() as u32;
        let mut ico = Vec::new();
        ico.extend_from_slice(&[0, 0, 1, 0, 2, 0]);
        // Entry 0: 16x16
        ico.extend_from_slice(&[16, 16, 0, 0, 1, 0, 32, 0]);
        ico.extend_from_slice(&(png16.len() as u32).to_le_bytes());
        ico.extend_from_slice(&off0.to_le_bytes());
        // Entry 1: 48x48
        ico.extend_from_slice(&[48, 48, 0, 0, 1, 0, 32, 0]);
        ico.extend_from_slice(&(png48.len() as u32).to_le_bytes());
        ico.extend_from_slice(&off1.to_le_bytes());
        ico.extend_from_slice(&png16);
        ico.extend_from_slice(&png48);
        fs::write(&ico_path, ico).unwrap();

        let decoded = decode_thumbnail(&ico_path, 256).unwrap();
        assert_eq!(decoded.dimensions(), (48, 48), "must pick 48x48 frame, not 16x16 entry[0]");
        assert_eq!(decoded.get_pixel(24, 24), &image::Rgba([20, 120, 240, 255]));
    }

    #[test]
    fn preview_image_box_handles_opaque_rgba_and_mixed_alpha_pngs() {
        let dir = tempfile::tempdir().unwrap();

        // 1. Opaque 4-channel RGBA PNG (same format as Windows clipboard screenshots).
        let opaque_path = dir.path().join("opaque_rgba.png");
        let opaque = image::RgbaImage::from_fn(400, 200, |x, _y| {
            if x < 200 {
                image::Rgba([32, 160, 240, 255])
            } else {
                image::Rgba([240, 96, 48, 255])
            }
        });
        opaque.save(&opaque_path).unwrap();
        let out = decode_preview_image_box(&opaque_path, 160, 160).unwrap();
        assert_eq!(out.dimensions(), (160, 80));
        assert_eq!(out.get_pixel(20, 40), &image::Rgba([32, 160, 240, 255]));
        assert_eq!(out.get_pixel(140, 40), &image::Rgba([240, 96, 48, 255]));
        assert!(out.pixels().all(|p| p[3] == 255));

        // 2. Mixed-alpha RGBA PNG (opaque top rows + transparent bottom rows).
        let mixed_path = dir.path().join("mixed_alpha.png");
        let mixed = image::RgbaImage::from_fn(200, 200, |_x, y| {
            if y < 100 {
                image::Rgba([20, 200, 80, 255])
            } else {
                image::Rgba([0, 0, 0, 0])
            }
        });
        mixed.save(&mixed_path).unwrap();
        let out_mixed = decode_preview_image_box(&mixed_path, 80, 80).unwrap();
        assert_eq!(out_mixed.dimensions(), (80, 80));
        assert_eq!(out_mixed.get_pixel(40, 10), &image::Rgba([20, 200, 80, 255]));
        assert_eq!(out_mixed.get_pixel(40, 70)[3], 0);
    }
}
