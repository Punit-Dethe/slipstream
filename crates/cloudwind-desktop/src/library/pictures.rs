//! Pictures of the Library: decoding, cutting to the size they are shown at, and a bounded cache.
//! The renderer leaves out pixels when it shrinks a picture, so every one is made at its exact size.

use std::{collections::HashMap, io::Cursor};

use image::{imageops, DynamicImage, RgbaImage};
use slint::{Image, Rgba8Pixel, SharedPixelBuffer};

pub(crate) type Pixels = SharedPixelBuffer<Rgba8Pixel>;

/// Decoded card pictures kept in memory, those on the screen included.
const CACHE_BYTES: usize = 40 * 1024 * 1024;

pub(crate) fn decode(bytes: &[u8]) -> anyhow::Result<DynamicImage> {
    let mut reader = image::ImageReader::new(Cursor::new(bytes)).with_guessed_format()?;
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(256 * 1024 * 1024);
    reader.limits(limits);
    Ok(reader.decode()?)
}

fn pixels(picture: &RgbaImage) -> Pixels {
    Pixels::clone_from_slice(picture.as_raw(), picture.width(), picture.height())
}

/// Shrinks in two steps: quick to twice the size, then smooth.
fn resize(picture: &DynamicImage, w: u32, h: u32) -> RgbaImage {
    if picture.width() > w * 3 && picture.height() > h * 3 {
        let half = picture.thumbnail_exact(w * 2, h * 2);
        return imageops::resize(&half.into_rgba8(), w, h, imageops::FilterType::Triangle);
    }
    if (picture.width(), picture.height()) == (w, h) {
        return picture.to_rgba8();
    }
    picture.resize_exact(w, h, imageops::FilterType::CatmullRom).into_rgba8()
}

/// Shrink to fit into (or, with `cover`, to cover) the box. Never enlarges.
pub(crate) fn decode_fit(bytes: &[u8], max_w: u32, max_h: u32, cover: bool) -> anyhow::Result<Pixels> {
    let picture = decode(bytes)?;
    let (w, h) = (picture.width().max(1) as f32, picture.height().max(1) as f32);
    let (fx, fy) = (max_w as f32 / w, max_h as f32 / h);
    let f = if cover { fx.max(fy) } else { fx.min(fy) }.min(1.0);
    let size = |v: f32| ((v * f).round() as u32).max(1);
    Ok(pixels(&resize(&picture, size(w), size(h))))
}

/// A site's 4:3 picture of a wide video, without the black bars above and below it.
fn without_bars(picture: DynamicImage) -> DynamicImage {
    let (w, h) = (picture.width(), picture.height());
    let bar = h / 8;
    if w * 3 != h * 4 || bar < 4 {
        return picture;
    }
    let rgb = picture.to_rgb8();
    let black = |y: u32| (0..w).step_by(4).all(|x| rgb.get_pixel(x, y).0.iter().all(|c| *c < 28));
    if !(0..bar - 2).step_by(3).all(|y| black(y) && black(h - 1 - y)) {
        return picture;
    }
    picture.crop_imm(0, bar, w, h - 2 * bar)
}

/// Fit into the box; a smaller picture grows up to `grow` times. `link`: it is the picture of a page.
pub(crate) fn decode_grown(
    bytes: &[u8],
    (max_w, max_h): (u32, u32),
    grow: f32,
    radius: f32,
    link: bool,
) -> anyhow::Result<Pixels> {
    let mut picture = decode(bytes)?;
    if link {
        picture = without_bars(picture);
    }
    let (w, h) = (picture.width().max(1) as f32, picture.height().max(1) as f32);
    let f = (max_w as f32 / w).min(max_h as f32 / h).min(grow);
    let size = |v: f32| ((v * f).round() as u32).max(1);
    let mut shown = resize(&picture, size(w), size(h));
    round_corners(&mut shown, radius, Corners::All);
    Ok(pixels(&shown))
}

/// Which corners of a card its picture reaches.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Corners {
    All,
    Top,
}

/// Exactly `w` x `h`: the middle of the picture, with the card's round corners cut out. A small
/// picture such as an icon stays small in the middle instead of being blown up.
pub(crate) fn decode_card(bytes: &[u8], w: u32, h: u32, radius: f32, corners: Corners) -> anyhow::Result<Pixels> {
    let picture = decode(bytes)?;
    let (pw, ph) = (picture.width().max(1), picture.height().max(1));
    let f = (w as f32 / pw as f32).max(h as f32 / ph as f32);
    let mut card = if f > 3.0 && pw < w && ph < h {
        let mut card = RgbaImage::new(w, h);
        imageops::overlay(&mut card, &picture.to_rgba8(), i64::from((w - pw) / 2), i64::from((h - ph) / 2));
        card
    } else {
        let cut = |room: u32, all: u32| ((room as f32 / f).round() as u32).clamp(1, all);
        let (cw, ch) = (cut(w, pw), cut(h, ph));
        resize(&picture.crop_imm((pw - cw) / 2, (ph - ch) / 2, cw, ch), w, h)
    };
    round_corners(&mut card, radius, corners);
    Ok(pixels(&card))
}

fn round_corners(card: &mut RgbaImage, radius: f32, corners: Corners) {
    let (w, h) = (card.width(), card.height());
    let r = radius.min(w as f32 / 2.0).min(h as f32 / 2.0);
    let n = r.ceil() as u32;
    for y in 0..n {
        for x in 0..n {
            let (dx, dy) = (r - x as f32 - 0.5, r - y as f32 - 0.5);
            let cover = (r - (dx * dx + dy * dy).sqrt() + 0.5).clamp(0.0, 1.0);
            if cover >= 1.0 || dx <= 0.0 || dy <= 0.0 {
                continue;
            }
            let mut cut = |x: u32, y: u32| {
                let alpha = &mut card.get_pixel_mut(x, y).0[3];
                *alpha = (f32::from(*alpha) * cover).round() as u8;
            };
            cut(x, y);
            cut(w - 1 - x, y);
            if corners == Corners::All {
                cut(x, h - 1 - y);
                cut(w - 1 - x, h - 1 - y);
            }
        }
    }
}

struct Entry {
    /// `None`: there is no picture.
    picture: Option<Image>,
    size: (u32, u32),
    used: u64,
}

/// Card pictures by item, the least recently shown leave first.
#[derive(Default)]
pub(crate) struct Cache {
    entries: HashMap<String, Entry>,
    bytes: usize,
    turn: u64,
}

impl Cache {
    fn weight(entry: &Entry) -> usize {
        entry.picture.as_ref().map_or(0, |_| entry.size.0 as usize * entry.size.1 as usize * 4)
    }

    /// The picture for a card of `size`, and whether it has to be made (again).
    pub fn get(&mut self, id: &str, size: (u32, u32)) -> (Option<Image>, bool) {
        self.turn += 1;
        match self.entries.get_mut(id) {
            Some(entry) => {
                entry.used = self.turn;
                (entry.picture.clone(), entry.size != size)
            }
            None => (None, true),
        }
    }

    pub fn has_picture(&self, id: &str) -> bool {
        self.entries.get(id).is_some_and(|entry| entry.picture.is_some())
    }

    pub fn put(&mut self, id: String, size: (u32, u32), picture: Option<Pixels>) {
        self.remove(&id);
        self.turn += 1;
        let entry = Entry { picture: picture.map(Image::from_rgba8), size, used: self.turn };
        self.bytes += Self::weight(&entry);
        self.entries.insert(id, entry);
    }

    pub fn remove(&mut self, id: &str) {
        if let Some(entry) = self.entries.remove(id) {
            self.bytes -= Self::weight(&entry);
        }
    }

    /// Back under the limit, without what is `wanted` on the screen.
    pub fn trim(&mut self, wanted: impl Fn(&str) -> bool) {
        if self.bytes <= CACHE_BYTES && self.entries.len() <= 2_000 {
            return;
        }
        let mut by_age: Vec<(u64, String)> = self
            .entries
            .iter()
            .filter(|(id, _)| !wanted(id))
            .map(|(id, entry)| (entry.used, id.clone()))
            .collect();
        by_age.sort();
        for (_, id) in by_age {
            if self.bytes <= CACHE_BYTES * 3 / 4 && self.entries.len() <= 1_500 {
                break;
            }
            self.remove(&id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png(w: u32, h: u32) -> Vec<u8> {
        let mut out = Vec::new();
        DynamicImage::ImageRgba8(RgbaImage::from_pixel(w, h, image::Rgba([200, 10, 10, 255])))
            .write_to(&mut Cursor::new(&mut out), image::ImageFormat::Png)
            .unwrap();
        out
    }

    #[test]
    fn a_card_picture_has_the_size_of_the_card_and_its_corners() {
        for (w, h) in [(900, 300), (300, 900), (512, 384), (200, 150), (2400, 1800)] {
            let card = decode_card(&png(w, h), 240, 180, 14.0, Corners::All).unwrap();
            assert_eq!((card.width(), card.height()), (240, 180));
            let alpha = |x: usize, y: usize| card.as_slice()[y * 240 + x].a;
            assert_eq!((alpha(0, 0), alpha(239, 179), alpha(120, 90), alpha(120, 0)), (0, 0, 255, 255));
        }
        let link = decode_card(&png(500, 500), 240, 120, 14.0, Corners::Top).unwrap();
        let alpha = |x: usize, y: usize| link.as_slice()[y * 240 + x].a;
        assert_eq!((alpha(0, 0), alpha(0, 119)), (0, 255));
    }

    #[test]
    fn the_picture_of_a_video_page_has_no_black_bars() {
        let mut thumb = RgbaImage::from_pixel(480, 360, image::Rgba([12, 14, 10, 255]));
        let size = |picture: &RgbaImage| {
            let shown = without_bars(DynamicImage::ImageRgba8(picture.clone()));
            (shown.width(), shown.height())
        };
        for y in 45..315 {
            (0..480).for_each(|x| thumb.put_pixel(x, y, image::Rgba([90, 120, 200, 255])));
        }
        assert_eq!(size(&thumb), (480, 270));
        thumb.put_pixel(240, 12, image::Rgba([255, 255, 255, 255]));
        assert_eq!(size(&thumb), (480, 360), "something is written on the bar");
    }

    #[test]
    fn a_small_picture_stays_small() {
        let card = decode_card(&png(16, 16), 240, 180, 14.0, Corners::All).unwrap();
        let alpha = |x: usize, y: usize| card.as_slice()[y * 240 + x].a;
        assert_eq!((alpha(120, 90), alpha(120, 60), alpha(60, 90)), (255, 0, 0));
        let fit = decode_fit(&png(16, 16), 400, 400, false).unwrap();
        assert_eq!((fit.width(), fit.height()), (16, 16));
    }

    #[test]
    fn the_cache_forgets_what_was_shown_longest_ago() {
        let mut cache = Cache::default();
        let size = (1024, 1024); // 4 MB
        for i in 0..11 {
            cache.put(format!("{i}"), size, Some(Pixels::new(1, 1)));
        }
        cache.get("0", size);
        cache.trim(|id| id == "1");
        assert!(cache.bytes <= CACHE_BYTES);
        assert!(cache.has_picture("0") && cache.has_picture("1") && !cache.has_picture("2"));
        assert_eq!(cache.get("0", (5, 5)).1, true, "another size is made again");
        assert_eq!(cache.get("0", size).1, false);
    }
}
