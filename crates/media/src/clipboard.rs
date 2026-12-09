//! System clipboard access (desktop targets, ARCHITECTURE.md §5.1).
//!
//! Images are exchanged as PNG at the crate boundary; the raw RGBA
//! round-trip with `arboard` happens here.

use crate::error::{MediaError, Result};

/// Handle to the system clipboard.
pub struct Clipboard {
    inner: arboard::Clipboard,
}

impl Clipboard {
    /// Open the clipboard.
    ///
    /// # Errors
    /// Platform clipboard initialization failures.
    pub fn new() -> Result<Self> {
        Ok(Self {
            inner: arboard::Clipboard::new()?,
        })
    }

    /// Read an image from the clipboard, encoded as PNG.
    /// [`Ok(None)`] when the clipboard holds no image.
    ///
    /// # Errors
    /// Clipboard access failures.
    pub fn read_image_png(&mut self) -> Result<Option<Vec<u8>>> {
        let Some(data) = content_or_none(self.inner.get_image())? else {
            return Ok(None);
        };
        let width = u32::try_from(data.width)
            .map_err(|_| MediaError::Other("clipboard image too wide".into()))?;
        let height = u32::try_from(data.height)
            .map_err(|_| MediaError::Other("clipboard image too tall".into()))?;
        let image = image::RgbaImage::from_raw(width, height, data.bytes.into_owned())
            .ok_or_else(|| MediaError::Other("clipboard image buffer size mismatch".into()))?;
        let mut png = Vec::new();
        image::DynamicImage::ImageRgba8(image)
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)?;
        Ok(Some(png))
    }

    /// Read text from the clipboard.
    /// [`Ok(None)`] when the clipboard holds no text.
    ///
    /// # Errors
    /// Clipboard access failures.
    pub fn read_text(&mut self) -> Result<Option<String>> {
        content_or_none(self.inner.get_text())
    }

    /// Write text to the clipboard.
    ///
    /// # Errors
    /// Clipboard access failures.
    pub fn write_text(&mut self, text: &str) -> Result<()> {
        self.inner.set_text(text.to_string())?;
        Ok(())
    }

    /// Write a PNG image to the clipboard.
    ///
    /// # Errors
    /// PNG decoding or clipboard access failures.
    pub fn write_image_png(&mut self, png: &[u8]) -> Result<()> {
        let img = image::load_from_memory(png)?;
        let rgba = img.to_rgba8();
        let (width, height) = rgba.dimensions();
        let data = arboard::ImageData {
            width: width as usize,
            height: height as usize,
            bytes: rgba.into_raw().into(),
        };
        self.inner.set_image(data)?;
        Ok(())
    }
}

/// Map arboard's `ContentNotAvailable` (empty clipboard) to [`None`].
fn content_or_none<T>(result: std::result::Result<T, arboard::Error>) -> Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(arboard::Error::ContentNotAvailable) => Ok(None),
        Err(err) => Err(MediaError::from(err)),
    }
}
