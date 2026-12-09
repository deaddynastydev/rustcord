//! `rustcord-media` — the media pipeline for rustcord (ARCHITECTURE.md §5):
//!
//! * image sniffing / classification / normalization / thumbnails
//!   ([`sniff_mime`], [`classify`], [`normalize_image`], [`thumbnail`])
//! * clipboard access ([`Clipboard`], desktop only)
//! * screen capture ([`Screenshot`], desktop only)
//! * Tenor GIF search over a pure-Rust HTTPS stack ([`TenorClient`],
//!   [`rustcord_media::http`])
//!
//! Everything is pure Rust: the HTTPS client uses `rustls` with the
//! `rustls-rustcrypto` provider and `webpki-roots`, so no C compiler is
//! required to build (e.g. for `x86_64-pc-windows-gnu`).
//!
//! On mobile targets (`android` / `ios`) [`Clipboard`] and [`Screenshot`]
//! remain available but return [`MediaError::Unsupported`].

#![allow(
    clippy::module_name_repetitions,
    clippy::must_use_candidate,
    clippy::missing_errors_doc,
    clippy::missing_panics_doc,
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss,
    clippy::multiple_crate_versions
)]

mod clipboard;
mod error;
pub mod http;
mod imaging;
mod screenshot;
mod tenor;

#[cfg(any(target_os = "android", target_os = "ios"))]
#[path = "clipboard_mobile.rs"]
mod clipboard;

#[cfg(any(target_os = "android", target_os = "ios"))]
#[path = "screenshot_mobile.rs"]
mod screenshot;

pub use clipboard::Clipboard;
pub use error::{MediaError, Result};
pub use imaging::{ImageData, classify, normalize_image, sniff_mime, thumbnail};
pub use screenshot::{MonitorInfo, Screenshot};
pub use tenor::{GifPage, GifResult, TenorClient, build_query_path, parse_page, percent_encode};
