//! Screen capture stub for mobile targets (`android` / `ios`): every
//! operation returns [`MediaError::Unsupported`] so the crate stays
//! cross-compilable without `xcap`.

use crate::ImageData;
use crate::error::{MediaError, Result};

/// Metadata about a connected monitor (stub on mobile).
#[derive(Debug, Clone, PartialEq)]
pub struct MonitorInfo {
    /// Monitor id.
    pub id: u32,
    /// Monitor name.
    pub name: String,
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// DPI scale factor.
    pub scale: f32,
}

/// Screen capture API (stub on mobile).
pub struct Screenshot;

impl Screenshot {
    /// Always [`MediaError::Unsupported`] on mobile.
    pub fn monitors() -> Result<Vec<MonitorInfo>> {
        Err(MediaError::Unsupported)
    }

    /// Always [`MediaError::Unsupported`] on mobile.
    pub fn capture_monitor(_id: u32) -> Result<ImageData> {
        Err(MediaError::Unsupported)
    }

    /// Always [`MediaError::Unsupported`] on mobile.
    pub fn capture_region(_id: u32, _x: i32, _y: i32, _w: u32, _h: u32) -> Result<ImageData> {
        Err(MediaError::Unsupported)
    }
}
