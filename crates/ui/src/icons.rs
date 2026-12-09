//! Feather icons (MIT), embedded as SVG and tinted at draw time.

use egui::{Color32, Image, Vec2};

macro_rules! icon_bytes {
    ($name:literal) => {
        include_bytes!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../assets/icons/",
            $name,
            ".svg"
        ))
    };
}

/// Returns the embedded SVG bytes for an icon name.
#[must_use]
pub fn svg(name: &str) -> &'static [u8] {
    match name {
        "phone" => icon_bytes!("phone"),
        "monitor" => icon_bytes!("monitor"),
        "mic" => icon_bytes!("mic"),
        "mic-off" => icon_bytes!("mic-off"),
        "settings" => icon_bytes!("settings"),
        "plus" => icon_bytes!("plus"),
        "send" => icon_bytes!("send"),
        "users" => icon_bytes!("users"),
        "image" => icon_bytes!("image"),
        "camera" => icon_bytes!("camera"),
        "x" => icon_bytes!("x"),
        "wifi" => icon_bytes!("wifi"),
        "volume-2" => icon_bytes!("volume-2"),
        "message-square" => icon_bytes!("message-square"),
        _ => icon_bytes!("hash"),
    }
}

/// Builds a tinted icon of the requested size.
pub fn icon(name: &str, size: f32, tint: Color32) -> Image<'static> {
    Image::from_bytes(
        format!("bytes://{name}.svg"),
        egui::load::Bytes::from(svg(name).to_vec()),
    )
    .fit_to_exact_size(Vec2::splat(size))
    .tint(tint)
}
