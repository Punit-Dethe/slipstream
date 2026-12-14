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
    codecs::png::PngEncoder, metadata::Orientation, DynamicImage, ImageDecoder, ImageEncoder,
    ImageFormat, ImageReader, Limits,
};

use crate::{ItemId, Kind};

/// Straight RGBA8 pixels, compatible with the platform thumbnail output.
pub use image::RgbaImage as Thumbnail;

/// Fits the shelf's roughly 130×100 logical-pixel cards at up to 200% scaling.
pub const MAX_THUMBNAIL_DIMENSION: u32 = 256;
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
        let mut fitted = fit_image(image, max_width, max_height);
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
    let needs_resize = width > max_width || height > max_height;
    if mode != DecodeMode::Preview && (header.interlaced || !needs_resize) {
        return Ok(None);
    }

    let (out_width, out_height) = fitted_size(width, height, max_width, max_height);
    if u64::from(out_width) * u64::from(out_height) * 4 > MAX_DECODE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "PNG output exceeds fallback allocation limit",
        ));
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
    if info.interlaced || info.animation_control.is_some() || !needs_resize {
        return Ok(None);
    }
    let orientation = info
        .exif_metadata
        .as_deref()
        .and_then(Orientation::from_exif_chunk);
    let (color, _) = reader.output_color_type();
    let channels = color.samples();
    if mode == DecodeMode::Preview {
        let orientation = orientation.unwrap_or(Orientation::NoTransforms);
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

/// Area-averaging (box filter) downscaler fed one source row at a time.
///
/// Each output pixel is the mean of the source rectangle it covers, with colour weighted by
/// alpha so transparent pixels don't bleed. It keeps one output row of sums besides the output.
/// Both output sides must be in `1..=` the source side.
struct AreaScaler {
    src_height: u32,
    /// Output size before orientation.
    out_width: u32,
    out_height: u32,
    /// Applied while writing each row, so a rotated image needs no second raster.
    orientation: Orientation,
    transform: Option<SrgbTransform>,
    /// One output row of RGBA before and after colour conversion.
    row: Vec<u8>,
    converted: Vec<u8>,
    out: Thumbnail,
    /// Exclusive source column end for each output column.
    ends: Vec<usize>,
    sums: Vec<[u64; 4]>,
    /// Source rows pushed so far and the output row they contribute to.
    src_y: u32,
    out_y: u32,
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
        let ends = (1..=u64::from(out_width))
            .map(|x| (x * u64::from(src_width) / u64::from(out_width)) as usize)
            .collect();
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
            src_height,
            out_width,
            out_height,
            orientation,
            converted: if transform.is_some() { vec![0; row_bytes] } else { Vec::new() },
            transform,
            row: vec![0; row_bytes],
            out: Thumbnail::new(width, height),
            ends,
            sums: vec![[0; 4]; out_width as usize],
            src_y: 0,
            out_y: 0,
        }
    }

    /// One source row of 1 (grey), 2 (grey, alpha), 3 (RGB) or 4 (RGBA) 8-bit channels.
    fn push_row(&mut self, row: &[u8], channels: usize) {
        match channels {
            1 => self.accumulate::<1>(row),
            2 => self.accumulate::<2>(row),
            3 => self.accumulate::<3>(row),
            4 => self.accumulate::<4>(row),
            _ => unreachable!("channel count"),
        }
        self.src_y += 1;
        let (out_height, height) = (u64::from(self.out_height), u64::from(self.src_height));
        let band_start = u64::from(self.out_y) * height / out_height;
        let band_end = (u64::from(self.out_y) + 1) * height / out_height;
        if u64::from(self.src_y) == band_end {
            self.emit(band_end - band_start, channels % 2 == 0);
        }
    }

    fn accumulate<const CHANNELS: usize>(&mut self, row: &[u8]) {
        let mut start = 0;
        for (&end, sum) in self.ends.iter().zip(&mut self.sums) {
            for pixel in row[start * CHANNELS..end * CHANNELS].chunks_exact(CHANNELS) {
                let [r, g, b, a] = png_rgba(pixel).map(u64::from);
                if CHANNELS % 2 == 0 {
                    sum[0] += r * a;
                    sum[1] += g * a;
                    sum[2] += b * a;
                    sum[3] += a;
                } else {
                    sum[0] += r;
                    sum[1] += g;
                    sum[2] += b;
                }
            }
            start = end;
        }
    }

    fn emit(&mut self, rows: u64, alpha: bool) {
        let mut start = 0;
        for ((&end, sum), pixel) in self
            .ends
            .iter()
            .zip(&mut self.sums)
            .zip(self.row.chunks_exact_mut(4))
        {
            let [r, g, b, a] = std::mem::take(sum);
            let count = rows * (end - start) as u64;
            let (weight, alpha) = if alpha {
                (a.max(1), ((a + count / 2) / count) as u8)
            } else {
                (count, 255)
            };
            let colour = |sum| ((sum + weight / 2) / weight) as u8;
            pixel.copy_from_slice(&[colour(r), colour(g), colour(b), alpha]);
            start = end;
        }
        let row = match &self.transform {
            // moxcms only fails on mismatched lengths, which the row buffers rule out.
            Some(transform) if transform.transform(&self.row, &mut self.converted).is_ok() => {
                &self.converted
            }
            _ => &self.row,
        };
        let (w, h, y) = (self.out_width, self.out_height, self.out_y);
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
        self.out_y += 1;
    }

    fn finish(self) -> io::Result<Thumbnail> {
        if self.out_y != self.out_height {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "image ended before its last row",
            ));
        }
        Ok(self.out)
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
    let (out_width, out_height) = fitted_size(width, height, max_width, max_height);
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
    let orientation = decoder
        .exif_data()
        .and_then(Orientation::from_exif_chunk)
        .unwrap_or(Orientation::NoTransforms);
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

    /// Queue a file-backed item. A full queue can be retried later. IDs must be nonempty ASCII
    /// letters, digits, dashes or underscores so they can be used as cache file names.
    pub fn request(&self, item_id: ItemId, source_path: PathBuf, kind: Kind) -> RequestStatus {
        if self.state.stopping.load(Ordering::Acquire) {
            return RequestStatus::Closed;
        }
        if !kind.is_file_backed()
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
                Ok(Thumbnail::new(512, 256))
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
            request(&cache, "../escape", "unused", Kind::File),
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
                (256, 128)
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
            assert_eq!(request(&cache, id, path, Kind::File), RequestStatus::Queued);
        }
        assert_eq!(ready_rx.recv_timeout(TIMEOUT).unwrap(), "ready");
        for id in ["retry", "panic", "removed"] {
            assert!(!dir.path().join(format!("{id}.png")).exists());
        }
        assert_eq!(
            request(&cache, "retry", "valid", Kind::File),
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
}
