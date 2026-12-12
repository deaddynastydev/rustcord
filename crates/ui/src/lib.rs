//! `rustcord-ui` — the visible product (ARCHITECTURE.md §7): the egui
//! front-end that renders setup, invites, and the Discord-like chat over the
//! encrypted UDP overlay built by `rustcord-client`.
//!
//! * [`ChatApp`] implements [`eframe::App`] and owns the tokio runtime, the
//!   client handle, and every screen/widget of the application.
//! * [`theme`] applies the dark/light palette once.
//! * [`helpers`] are pure, window-free functions covered by unit tests.
//! * [`config`] loads and stores `<data_dir>/config.json`.
//!
//! The crate never panics on bad configuration or network errors: failures
//! surface as on-screen toasts and the app stays alive.

#![forbid(unsafe_code)]
// UI code is long-form layout: these pedantic lints mostly fire on doc style,
// pixel math casts, and oversized render functions; the substance is covered
// by the unit tests in `helpers`.
#![allow(
    clippy::missing_errors_doc,
    clippy::missing_panics_doc,
    clippy::must_use_candidate,
    clippy::module_name_repetitions,
    clippy::doc_markdown,
    clippy::too_many_lines,
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss,
    clippy::items_after_statements,
    clippy::struct_excessive_bools,
    clippy::option_if_let_else
)]

mod app;
pub mod config;
pub mod helpers;
pub mod icons;
mod sound;
mod splash;
mod tester;
mod theme;

pub use app::ChatApp;
pub use config::{AppConfig, app_data_dir};
