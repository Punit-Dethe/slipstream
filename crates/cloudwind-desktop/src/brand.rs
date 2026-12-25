//! The logo at exactly the size it is shown. The renderer leaves out pixels when it shrinks a
//! picture, which makes round edges jagged.

use slint::{ComponentHandle, Image, Rgba8Pixel, SharedPixelBuffer};

use crate::{DesktopTheme, MainWindow};

pub fn attach(window: &MainWindow) {
    window.global::<DesktopTheme>().on_logo(|pixels| {
        let logo = include_bytes!("../../../assets/brand/slipstream-icon-192.png");
        let Ok(logo) = image::load_from_memory(logo) else {
            return Image::default();
        };
        let size = (pixels.round() as u32).clamp(1, logo.width());
        let logo = logo
            .resize_exact(size, size, image::imageops::FilterType::Triangle)
            .into_rgba8();
        Image::from_rgba8(SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(
            &logo, size, size,
        ))
    });
}
