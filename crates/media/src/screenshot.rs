//! Screen capture via `xcap` (desktop targets, ARCHITECTURE.md §5.1).

use crate::ImageData;
use crate::error::{MediaError, Result};

/// Metadata about a connected monitor.
#[derive(Debug, Clone, PartialEq)]
pub struct MonitorInfo {
    /// `xcap` monitor id, used by [`Screenshot::capture_monitor`].
    pub id: u32,
    /// Human-readable monitor name.
    pub name: String,
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// DPI scale factor (1.0 = 100%).
    pub scale: f32,
}

/// Screen capture API.
pub struct Screenshot;

impl Screenshot {
    /// List all connected monitors.
    ///
    /// # Errors
    /// Platform capture initialization failures.
    pub fn monitors() -> Result<Vec<MonitorInfo>> {
        xcap::Monitor::all()?.iter().map(monitor_info).collect()
    }

    /// Capture a whole monitor and return it as PNG [`ImageData`].
    ///
    /// # Errors
    /// Unknown monitor id or capture failure.
    pub fn capture_monitor(id: u32) -> Result<ImageData> {
        let monitor = find_monitor(id)?;
        rgba_to_png(monitor.capture_image()?)
    }

    /// Capture a sub-region of a monitor (coordinates relative to the
    /// monitor's top-left corner) and return it as PNG [`ImageData`].
    /// The region is clipped to the captured image; a fully
    /// out-of-bounds or empty region is an error.
    ///
    /// # Errors
    /// Unknown monitor id, empty/out-of-bounds region or capture failure.
    pub fn capture_region(id: u32, x: i32, y: i32, w: u32, h: u32) -> Result<ImageData> {
        if w == 0 || h == 0 {
            return Err(MediaError::Other("empty capture region".into()));
        }
        let monitor = find_monitor(id)?;
        let image = monitor.capture_image()?;
        let (iw, ih) = (i64::from(image.width()), i64::from(image.height()));
        let x0 = i64::from(x).clamp(0, iw);
        let y0 = i64::from(y).clamp(0, ih);
        let x1 = (i64::from(x) + i64::from(w)).clamp(0, iw);
        let y1 = (i64::from(y) + i64::from(h)).clamp(0, ih);
        if x1 <= x0 || y1 <= y0 {
            return Err(MediaError::Other("capture region outside monitor".into()));
        }
        let cropped = image::imageops::crop_imm(
            &image,
            usize::try_from(x0).unwrap_or_default() as u32,
            usize::try_from(y0).unwrap_or_default() as u32,
            usize::try_from(x1 - x0).unwrap_or_default() as u32,
            usize::try_from(y1 - y0).unwrap_or_default() as u32,
        );
        rgba_to_png(cropped.to_image())
    }

    /// Capture a monitor as JPEG, downscaled into `max_width`x`max_height`.
    ///
    /// # Errors
    /// Unknown monitor id, capture or JPEG encoding failure.
    pub fn capture_jpeg(id: u32, max_width: u32, max_height: u32, quality: u8) -> Result<Vec<u8>> {
        let monitor = find_monitor(id)?;
        let image = monitor.capture_image()?;
        let dynamic = image::DynamicImage::ImageRgba8(image);
        let scaled = if dynamic.width() > max_width || dynamic.height() > max_height {
            dynamic.resize(max_width, max_height, image::imageops::FilterType::Triangle)
        } else {
            dynamic
        };
        let rgb = scaled.to_rgb8();
        let mut out = Vec::new();
        let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, quality);
        encoder.encode_image(&image::DynamicImage::ImageRgb8(rgb))?;
        Ok(out)
    }
}

fn monitor_info(monitor: &xcap::Monitor) -> Result<MonitorInfo> {
    Ok(MonitorInfo {
        id: monitor.id()?,
        name: monitor.name()?,
        width: monitor.width()?,
        height: monitor.height()?,
        scale: monitor.scale_factor()?,
    })
}

fn find_monitor(id: u32) -> Result<xcap::Monitor> {
    xcap::Monitor::all()?
        .into_iter()
        .find(|monitor| monitor.id().is_ok_and(|found| found == id))
        .ok_or_else(|| MediaError::Other(format!("no monitor with id {id}")))
}

fn rgba_to_png(image: image::RgbaImage) -> Result<ImageData> {
    let (width, height) = image.dimensions();
    let mut png = Vec::new();
    image::DynamicImage::ImageRgba8(image)
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)?;
    Ok(ImageData {
        bytes: png,
        mime: "image/png".to_string(),
        width,
        height,
    })
}
