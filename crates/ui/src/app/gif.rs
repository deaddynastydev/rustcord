//! Tenor GIF picker: search, previews, and attachment download.
//!
//! All network work happens on detached threads; the UI thread only polls the
//! result channels once per frame, so the picker never blocks rendering.

use std::sync::mpsc as std_mpsc;
use std::thread;

use rustcord_media::TenorClient;
use rustcord_media::http::http_get;

use super::ChatApp;
use crate::helpers;

/// A search result with its decoded preview texture.
pub(crate) struct GifItem {
    pub title: String,
    pub gif_url: String,
    pub texture: Option<egui::TextureHandle>,
}

/// What a search thread sends back before textures exist.
pub(crate) struct GifItemData {
    pub title: String,
    pub gif_url: String,
    pub preview: Vec<u8>,
}

impl ChatApp {
    /// Opens the picker, running a trending search on first use.
    pub(crate) fn open_gif_picker(&mut self) {
        self.gif_open = true;
        self.gif_error = None;
        if self.gif_key_input.trim().is_empty() {
            self.gif_key_input = self.cfg.tenor_key.clone().unwrap_or_default();
        }
        if self.gif_items.is_empty() && !self.gif_busy {
            self.start_gif_search();
        }
    }

    /// Refreshes the open modal and drains finished network work.
    pub(crate) fn poll_gif(&mut self, ctx: &egui::Context) {
        if let Some(rx) = self.gif_rx.take() {
            match rx.try_recv() {
                Ok(Ok(items)) => {
                    self.gif_busy = false;
                    self.gif_items = items
                        .into_iter()
                        .map(|data| GifItem {
                            texture: texture_from_bytes(ctx, &data.gif_url, &data.preview),
                            title: data.title,
                            gif_url: data.gif_url,
                        })
                        .collect();
                }
                Ok(Err(err)) => {
                    self.gif_busy = false;
                    self.gif_error = Some(err);
                }
                Err(std_mpsc::TryRecvError::Empty) => {
                    self.gif_rx = Some(rx);
                }
                Err(std_mpsc::TryRecvError::Disconnected) => {
                    self.gif_busy = false;
                    self.gif_error = Some("Поиск GIF прерван".to_owned());
                }
            }
        }

        if let Some(rx) = self.gif_download_rx.take() {
            match rx.try_recv() {
                Ok(Ok(bytes)) => {
                    self.push_attachment("tenor.gif", "image/gif", bytes);
                    self.gif_open = false;
                    self.toast_info("GIF добавлен — отправьте сообщение");
                }
                Ok(Err(err)) => self.gif_error = Some(err),
                Err(std_mpsc::TryRecvError::Empty) => {
                    self.gif_download_rx = Some(rx);
                }
                Err(std_mpsc::TryRecvError::Disconnected) => {
                    self.gif_error = Some("Не удалось загрузить GIF".to_owned());
                }
            }
        }
    }

    /// Draws the picker window when open.
    pub(crate) fn gif_modal(&mut self, ctx: &egui::Context) {
        if !self.gif_open {
            return;
        }
        let mut open = true;
        egui::Window::new("GIF · Tenor")
            .open(&mut open)
            .resizable(true)
            .default_size([780.0, 620.0])
            .min_width(520.0)
            .show(ctx, |ui| {
                let has_key = self
                    .cfg
                    .tenor_key
                    .as_deref()
                    .is_some_and(|key| !key.trim().is_empty());
                if !has_key {
                    ui.label(
                        egui::RichText::new(
                            "Нужен бесплатный ключ Tenor (developers.google.com/tenor) — вставьте его сюда:",
                        )
                        .color(self.theme.muted()),
                    );
                    ui.horizontal(|ui| {
                        ui.add(
                            egui::TextEdit::singleline(&mut self.gif_key_input)
                                .hint_text("Ключ Tenor")
                                .desired_width(380.0),
                        );
                        if ui.button("Сохранить ключ").clicked() {
                            let key = self.gif_key_input.trim().to_owned();
                            if key.is_empty() {
                                self.gif_error = Some("Ключ пуст".to_owned());
                            } else {
                                self.cfg.tenor_key = Some(key);
                                match self.cfg.save(&self.data_dir) {
                                    Ok(()) => {
                                        self.gif_error = None;
                                        self.start_gif_search();
                                    }
                                    Err(err) => self.gif_error = Some(err),
                                }
                            }
                        }
                    });
                    ui.separator();
                }

                ui.horizontal(|ui| {
                    let response = ui.add(
                        egui::TextEdit::singleline(&mut self.gif_query)
                            .hint_text("Найти GIF…")
                            .desired_width(360.0),
                    );
                    let enter =
                        response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                    if ui.button("Найти").clicked() || enter {
                        self.start_gif_search();
                    }
                    if self.gif_busy {
                        ui.spinner();
                    }
                    if ui.button("Тренды").clicked() {
                        self.gif_query.clear();
                        self.start_gif_search();
                    }
                });

                if let Some(err) = self.gif_error.clone() {
                    ui.colored_label(self.theme.danger(), err);
                }
                ui.separator();

                egui::ScrollArea::vertical()
                    .max_height(470.0)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        if self.gif_items.is_empty() && !self.gif_busy {
                            ui.label(egui::RichText::new("Ничего не найдено").color(self.theme.muted()));
                        }
                        let mut clicked = None;
                        ui.horizontal_wrapped(|ui| {
                            for item in &self.gif_items {
                                let response = if let Some(texture) = &item.texture {
                                    ui.add(
                                        egui::Image::from_texture(texture)
                                            .fit_to_exact_size(egui::vec2(170.0, 170.0))
                                            .corner_radius(6)
                                            .sense(egui::Sense::click()),
                                    )
                                    .on_hover_text(item.title.clone())
                                } else {
                                    ui.add(
                                        egui::Button::new("GIF")
                                            .min_size(egui::vec2(170.0, 170.0)),
                                    )
                                };
                                if response.clicked() {
                                    clicked = Some(item.gif_url.clone());
                                }
                            }
                        });
                        if let Some(url) = clicked {
                            self.start_gif_download(url);
                        }
                    });

                ui.separator();
                ui.label(
                    egui::RichText::new("Powered by Tenor")
                        .small()
                        .color(self.theme.muted()),
                );
            });
        self.gif_open = open;
    }

    fn start_gif_search(&mut self) {
        let Some(key) = self
            .cfg
            .tenor_key
            .clone()
            .filter(|key| !key.trim().is_empty())
        else {
            self.gif_error = Some("Добавьте ключ Tenor в настройках".to_owned());
            self.gif_open = true;
            return;
        };
        let query = self.gif_query.trim().to_owned();
        let (tx, rx) = std_mpsc::channel();
        self.gif_rx = Some(rx);
        self.gif_busy = true;
        self.gif_error = None;
        thread::spawn(move || {
            let _ = tx.send(search_gifs(&key, &query));
        });
    }

    fn start_gif_download(&mut self, url: String) {
        let (tx, rx) = std_mpsc::channel();
        self.gif_download_rx = Some(rx);
        thread::spawn(move || {
            let _ = tx.send(download_https(&url));
        });
    }
}

fn search_gifs(key: &str, query: &str) -> Result<Vec<GifItemData>, String> {
    let client = TenorClient::new(key).map_err(|err| err.to_string())?;
    let page = if query.is_empty() {
        client.trending(8, None)
    } else {
        client.search(query, 8, None)
    }
    .map_err(|err| err.to_string())?;

    let mut items = Vec::new();
    for gif in page.results {
        let preview = download_https(&gif.preview_url).unwrap_or_default();
        items.push(GifItemData {
            title: gif.title,
            gif_url: gif.gif_url,
            preview,
        });
    }
    Ok(items)
}

fn download_https(url: &str) -> Result<Vec<u8>, String> {
    let (host, path) =
        helpers::split_https_url(url).ok_or_else(|| format!("Небезопасный адрес: {url}"))?;
    http_get(host, path).map_err(|err| err.to_string())
}

fn texture_from_bytes(ctx: &egui::Context, key: &str, bytes: &[u8]) -> Option<egui::TextureHandle> {
    if bytes.is_empty() {
        return None;
    }
    let decoded = image::load_from_memory(bytes).ok()?.to_rgba8();
    let size = [
        usize::try_from(decoded.width()).ok()?,
        usize::try_from(decoded.height()).ok()?,
    ];
    let color = egui::ColorImage::from_rgba_unmultiplied(size, decoded.as_raw());
    Some(ctx.load_texture(format!("tenor-{key}"), color, egui::TextureOptions::LINEAR))
}
