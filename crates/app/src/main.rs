//! Cup-string-Cup desktop entry point: logging, window options, and the
//! eframe run loop.

use std::io::Write as _;
use std::path::PathBuf;

use eframe::egui;

fn write_log(message: &str) {
    let dir = std::env::var_os("RUSTCORD_DATA_DIR")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("APPDATA")
                .map(PathBuf::from)
                .map(|base| base.join("rustcord"))
        })
        .unwrap_or_else(|| PathBuf::from("."));
    let _ = std::fs::create_dir_all(&dir);
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("startup.log"))
    {
        let _ = writeln!(file, "{message}");
    }
}

fn main() -> eframe::Result<()> {
    std::panic::set_hook(Box::new(|info| {
        write_log(&format!("PANIC: {info}"));
    }));
    write_log("--- Cup-string-Cup starting ---");

    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    tracing_subscriber::fmt().with_env_filter(filter).init();

    let icon = eframe::icon_data::from_png_bytes(include_bytes!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../assets/icon.png"
    )))
    .unwrap_or_default();

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1280.0, 820.0])
            .with_min_inner_size([900.0, 600.0])
            .with_icon(icon),
        ..Default::default()
    };
    let result = eframe::run_native(
        "Cup-string-Cup",
        options,
        Box::new(|cc| Ok(Box::new(rustcord_ui::ChatApp::new(cc)))),
    );
    if let Err(err) = &result {
        write_log(&format!("run_native failed: {err}"));
    } else {
        write_log("window closed normally");
    }
    result
}
