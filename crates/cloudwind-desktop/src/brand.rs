//! The star of the logo at exactly the size it is shown. The picture has one pixel per square;
//! the renderer would blur or skip them.

use image::imageops::{resize, FilterType};
use slint::{ComponentHandle, Image, Rgba8Pixel, SharedPixelBuffer};

use crate::{DesktopTheme, MainWindow};

pub fn attach(window: &MainWindow) {
    window.global::<DesktopTheme>().on_logo(|pixels| {
        let logo = include_bytes!("../../../assets/brand/slipstream-star-12.png");
        let Ok(mut logo) = image::load_from_memory(logo).map(|logo| logo.into_rgba8()) else {
            return Image::default();
        };
        for pixel in logo.pixels_mut() {
            let [r, g, b, a] = pixel.0;
            let mix = |c: u8| (u16::from(c) * u16::from(a) / 255) as u8;
            pixel.0 = [mix(r), mix(g), mix(b), a];
        }
        let size = (pixels.round() as u32).clamp(1, 1024);
        let whole = size.next_multiple_of(logo.width());
        let logo = resize(&logo, whole, whole, FilterType::Nearest);
        let logo = resize(&logo, size, size, FilterType::Triangle);
        Image::from_rgba8_premultiplied(SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(
            &logo, size, size,
        ))
    });
}
