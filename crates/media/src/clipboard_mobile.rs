//! Clipboard stub for mobile targets (`android` / `ios`): every operation
//! returns [`MediaError::Unsupported`] so the crate stays
//! cross-compilable without `arboard`.

use crate::error::{MediaError, Result};

/// Handle to the system clipboard (stub on mobile).
pub struct Clipboard;

impl Clipboard {
    /// Always [`MediaError::Unsupported`] on mobile.
    pub fn new() -> Result<Self> {
        Err(MediaError::Unsupported)
    }

    /// Always [`MediaError::Unsupported`] on mobile.
    pub fn read_image_png(&mut self) -> Result<Option<Vec<u8>>> {
        Err(MediaError::Unsupported)
    }

    /// Always [`MediaError::Unsupported`] on mobile.
    pub fn read_text(&mut self) -> Result<Option<String>> {
        Err(MediaError::Unsupported)
    }

    /// Always [`MediaError::Unsupported`] on mobile.
    pub fn write_text(&mut self, _text: &str) -> Result<()> {
        Err(MediaError::Unsupported)
    }

    /// Always [`MediaError::Unsupported`] on mobile.
    pub fn write_image_png(&mut self, _png: &[u8]) -> Result<()> {
        Err(MediaError::Unsupported)
    }
}
