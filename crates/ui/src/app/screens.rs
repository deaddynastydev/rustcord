//! Private rendering module of [`ChatApp`]: the egui `App` entry point, the
//! three screens (setup, invite, chat), panels, composer, and toasts.

#![allow(deprecated)] // egui 0.38 deprecates `Id::new`; it remains the stable panel/area naming API here.

use std::time::Instant;

use eframe::egui;
use rustcord_media::Clipboard;
use rustcord_proto::{BlobId, BlobKind, ChannelId, ChannelKind, Message, NodeId, PresenceStatus};

use super::{ChatApp, REPAINT_AFTER, Screen, TOAST_TTL};
use crate::{helpers, icons, sound, theme};

impl eframe::App for ChatApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.pump_events();
        if self.splash.active() {
            self.splash.draw(ui.ctx(), &self.theme);
            // Always keep the loop alive: the final splash frame must schedule
            // one more repaint so the chat gets drawn even without input.
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(16));
            return;
        }
        if matches!(self.screen, Screen::Chat)
            && !self.show_settings
            && ui
                .ctx()
                .input(|input| input.modifiers.command && input.key_pressed(egui::Key::Comma))
        {
            self.open_settings();
        }
        self.handle_dropped_files(ui.ctx());
        self.poll_gif(ui.ctx());
        self.poll_screen(ui.ctx());
        if self.last_members_refresh.elapsed() >= std::time::Duration::from_secs(2) {
            self.last_members_refresh = Instant::now();
            self.refresh_members();
            if let Some(client) = self.client.clone() {
                self.voice_room = self.block_on(client.voice_room()).flatten();
                self.screen_sharing = self.block_on(client.screen_sharing()).unwrap_or(false);
                self.call_webrtc = self.block_on(client.webrtc_active()).unwrap_or(false);
            }
        }
        match self.screen {
            Screen::Setup => self.setup_screen(ui),
            Screen::Invite => self.invite_screen(ui),
            Screen::Chat => self.chat_screen(ui),
        }
        self.show_toasts(ui.ctx());
        if self.show_settings {
            self.settings_window(ui.ctx());
        }
        self.gif_modal(ui.ctx());
        self.call_widgets(ui.ctx());
        self.diagnostics_window(ui.ctx());
        self.network_dialogs(ui.ctx());
        ui.ctx().request_repaint_after(if self.screen_viewer {
            std::time::Duration::from_millis(16)
        } else {
            REPAINT_AFTER
        });
    }
}

impl ChatApp {
    /// Files dragged onto the window become pending attachments.
    fn handle_dropped_files(&mut self, ctx: &egui::Context) {
        let dropped = ctx.input(|input| input.raw.dropped_files.clone());
        for file in dropped {
            let path = file.path().to_path_buf();
            let Some(name) = path.file_name().map(|os| os.to_string_lossy().into_owned()) else {
                continue;
            };
            let bytes = match file.bytes() {
                Ok(bytes) => bytes,
                Err(_) => match std::fs::read(&path) {
                    Ok(bytes) => bytes,
                    Err(_) => continue,
                },
            };
            let mime = helpers::mime_for_name(&name).to_string();
            self.push_attachment(name, mime, bytes);
        }
    }

    /// Welcome screen: pick a display name, create a network or join one.
    fn setup_screen(&mut self, ui: &mut egui::Ui) {
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(self.theme.bg()))
            .show(ui, |ui| {
                ui.vertical_centered(|ui| {
                    ui.add_space(64.0);
                    ui.heading("Cup-string-Cup");
                    ui.label(
                        egui::RichText::new("Приватный чат поверх шифрованной p2p-сети")
                            .color(self.theme.muted()),
                    );
                    ui.add_space(28.0);
                    ui.allocate_ui(egui::vec2(400.0, 320.0), |ui| {
                        ui.horizontal(|ui| {
                            ui.label("Ваше имя");
                            ui.add_space(8.0);
                            ui.add_sized(
                                [240.0, 26.0],
                                egui::TextEdit::singleline(&mut self.display_name),
                            );
                        });
                        ui.add_space(12.0);
                        if ui
                            .add_sized([360.0, 38.0], egui::Button::new("Создать сеть"))
                            .clicked()
                        {
                            self.create_network();
                        }
                        ui.add_space(10.0);
                        ui.label(
                            egui::RichText::new("— или войдите по приглашению —")
                                .small()
                                .color(self.theme.muted()),
                        );
                        ui.add_space(10.0);
                        ui.add_sized(
                            [360.0, 26.0],
                            egui::TextEdit::singleline(&mut self.invite_input)
                                .hint_text("rustcord://…"),
                        );
                        if ui
                            .add_sized([360.0, 38.0], egui::Button::new("Войти по инвайту"))
                            .clicked()
                        {
                            self.join_by_invite();
                        }
                    });
                });
            });
    }

    /// Shown right after creating a network: the shareable invite URI.
    fn invite_screen(&mut self, ui: &mut egui::Ui) {
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(self.theme.bg()))
            .show(ui, |ui| {
                ui.vertical_centered(|ui| {
                    ui.add_space(72.0);
                    ui.heading("Сеть создана");
                    ui.label(
                        egui::RichText::new("Передайте эту ссылку тем, кто должен подключиться:")
                            .color(self.theme.muted()),
                    );
                    ui.add_space(16.0);
                    let invite = self.invite_uri.clone().unwrap_or_default();
                    egui::Frame::NONE
                        .fill(self.theme.input())
                        .corner_radius(8)
                        .inner_margin(egui::Margin::same(12))
                        .show(ui, |ui| {
                            ui.set_max_width(640.0);
                            ui.label(egui::RichText::new(invite.clone()).monospace());
                        });
                    ui.add_space(16.0);
                    ui.horizontal(|ui| {
                        ui.add_space(((ui.available_width() - 210.0) / 2.0).max(0.0));
                        if ui.button("Копировать").clicked() {
                            match Clipboard::new()
                                .and_then(|mut clipboard| clipboard.write_text(&invite))
                            {
                                Ok(()) => self.toast_info("Ссылка скопирована в буфер обмена"),
                                Err(err) => {
                                    self.toast_error(format!("Буфер обмена недоступен: {err}"));
                                }
                            }
                        }
                        if ui.button("Продолжить").clicked() {
                            self.screen = Screen::Chat;
                        }
                    });
                });
            });
    }

    /// The Discord-like layout: rail, channels, members, chat, composer.
    fn chat_screen(&mut self, ui: &mut egui::Ui) {
        egui::Panel::left(egui::Id::new("rustcord_rail"))
            .exact_size(72.0)
            .show(ui, |ui| self.rail_panel(ui));
        egui::Panel::left(egui::Id::new("rustcord_channel_list"))
            .exact_size(240.0)
            .show(ui, |ui| self.channels_panel(ui));
        if self.show_members {
            egui::Panel::right(egui::Id::new("rustcord_members"))
                .exact_size(220.0)
                .show(ui, |ui| self.members_panel(ui));
        }
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(self.theme.bg()))
            .show(ui, |ui| self.chat_center(ui));
    }

    /// The 72 px guild rail: a guild circle and the settings gear.
    fn rail_panel(&mut self, ui: &mut egui::Ui) {
        egui::Frame::NONE
            .fill(self.theme.rail())
            .inner_margin(egui::Margin::same(10))
            .show(ui, |ui| {
                ui.with_layout(egui::Layout::top_down(egui::Align::Center), |ui| {
                    ui.add_space(4.0);
                    let networks = self.networks.clone();
                    let active = self.active_network.clone();
                    for network in &networks {
                        let selected = active.as_deref() == Some(network.id.as_str());
                        let (rect, response) =
                            ui.allocate_exact_size(egui::vec2(44.0, 44.0), egui::Sense::click());
                        let color = if selected {
                            self.theme.accent()
                        } else {
                            egui::Color32::from_rgb(
                                u8::try_from((network.color >> 16) & 0xff).unwrap_or(0x58),
                                u8::try_from((network.color >> 8) & 0xff).unwrap_or(0x65),
                                u8::try_from(network.color & 0xff).unwrap_or(0xf2),
                            )
                        };
                        let painter = ui.painter();
                        let center = rect.center();
                        painter.circle_filled(center, 22.0, color);
                        let initials: String = network
                            .name
                            .chars()
                            .filter(|ch| ch.is_alphanumeric())
                            .take(2)
                            .collect::<String>()
                            .to_uppercase();
                        painter.text(
                            center,
                            egui::Align2::CENTER_CENTER,
                            if initials.is_empty() {
                                "#".to_owned()
                            } else {
                                initials
                            },
                            egui::FontId::proportional(16.0),
                            egui::Color32::WHITE,
                        );
                        let response = response.on_hover_text(network.name.clone());
                        if response.clicked() && !selected {
                            self.switch_network(&network.id);
                        }
                        response.context_menu(|ui| {
                            if ui.button("Переименовать").clicked() {
                                self.network_rename_id = Some(network.id.clone());
                                self.network_rename_input.clone_from(&network.name);
                            }
                            if ui.button("Удалить сеть").clicked() {
                                self.network_delete_id = Some(network.id.clone());
                            }
                        });
                        ui.add_space(8.0);
                    }
                    if ui
                        .add(egui::Button::image(icons::icon(
                            "plus",
                            18.0,
                            self.theme.text(),
                        )))
                        .on_hover_text("Добавить сеть")
                        .clicked()
                    {
                        self.show_network_dialog = true;
                    }
                });
                ui.with_layout(egui::Layout::bottom_up(egui::Align::Center), |ui| {
                    if ui
                        .add(egui::Button::image(icons::icon(
                            "settings",
                            18.0,
                            self.theme.text(),
                        )))
                        .on_hover_text("Настройки")
                        .clicked()
                    {
                        self.open_settings();
                    }
                });
            });
    }

    /// The 240 px channel column with the inline create field and user card.
    fn channels_panel(&mut self, ui: &mut egui::Ui) {
        ui.vertical(|ui| {
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                ui.add_space(12.0);
                ui.strong("Cup-string-Cup");
            });
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                ui.add_space(12.0);
                ui.label(
                    egui::RichText::new("ТЕКСТОВЫЕ КАНАЛЫ")
                        .small()
                        .strong()
                        .color(self.theme.muted()),
                );
            });
            ui.add_space(4.0);
            egui::ScrollArea::vertical()
                .id_salt(egui::Id::new("rustcord_channels_scroll"))
                .auto_shrink(false)
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.add_space(8.0);
                        ui.vertical(|ui| {
                            let channels: Vec<_> = self
                                .channels
                                .iter()
                                .filter(|channel| channel.kind == ChannelKind::Text)
                                .cloned()
                                .collect();
                            for channel in &channels {
                                let selected = self.selected_channel == Some(channel.id);
                                let label = format!("# {}", channel.name);
                                if ui.selectable_label(selected, label).clicked() {
                                    self.select_channel(channel.id);
                                }
                            }
                            if self.new_channel_kind == ChannelKind::Text {
                                self.new_channel_field(ui);
                            }
                        });
                    });
                    ui.add_space(4.0);
                    if ui.button("+ Создать канал").clicked() {
                        self.new_channel_kind = ChannelKind::Text;
                        self.new_channel = Some(String::new());
                    }

                    ui.add_space(12.0);
                    ui.horizontal(|ui| {
                        ui.add_space(12.0);
                        ui.label(
                            egui::RichText::new("ГОЛОСОВЫЕ КАНАЛЫ")
                                .small()
                                .strong()
                                .color(self.theme.muted()),
                        );
                    });
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        ui.add_space(8.0);
                        ui.vertical(|ui| {
                            let voice: Vec<_> = self
                                .channels
                                .iter()
                                .filter(|channel| channel.kind == ChannelKind::Voice)
                                .cloned()
                                .collect();
                            for channel in &voice {
                                let joined = self
                                    .voice_room
                                    .as_ref()
                                    .is_some_and(|room| room.channel == channel.id);
                                let label = format!("🔊 {}", channel.name);
                                if ui.selectable_label(joined, label).clicked() {
                                    if joined {
                                        self.leave_voice();
                                    } else {
                                        self.join_voice(channel.id);
                                    }
                                }
                                if joined {
                                    let peers = self
                                        .voice_room
                                        .as_ref()
                                        .map(|room| room.peers.clone())
                                        .unwrap_or_default();
                                    for peer in peers {
                                        ui.horizontal(|ui| {
                                            ui.add_space(14.0);
                                            ui.label(
                                                egui::RichText::new(self.display_name_for(peer))
                                                    .small()
                                                    .color(self.theme.muted()),
                                            );
                                        });
                                    }
                                    if let Some(room) = self.voice_room.as_ref() {
                                        ui.horizontal(|ui| {
                                            ui.add_space(14.0);
                                            ui.label(
                                                egui::RichText::new(format!(
                                                    "{} · {} кбит/с",
                                                    room.codec, room.kbps
                                                ))
                                                .small()
                                                .color(self.theme.muted()),
                                            );
                                        });
                                    }
                                }
                            }
                            if self.voice_room.is_none() && ui.button("+ Голосовой").clicked()
                            {
                                self.new_channel_kind = ChannelKind::Voice;
                                self.new_channel = Some(String::new());
                            }
                            if self.new_channel_kind == ChannelKind::Voice {
                                self.new_channel_field(ui);
                            }
                        });
                    });
                });
            ui.add_space(8.0);
            ui.separator();
            self.user_card(ui);
        });
    }

    /// The inline `# name` field for creating a channel.
    fn new_channel_field(&mut self, ui: &mut egui::Ui) {
        if self.new_channel.is_none() {
            return;
        }
        ui.horizontal(|ui| {
            ui.label("#");
            let Some(name) = self.new_channel.as_mut() else {
                return;
            };
            let response = ui.add_sized(
                [140.0, 22.0],
                egui::TextEdit::singleline(name).hint_text("новый"),
            );
            let enter =
                response.has_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
            if ui.button("✓").clicked() || enter {
                self.create_channel_clicked();
            }
            if ui.button("×").clicked() {
                self.new_channel = None;
            }
        });
    }

    /// Creates a channel from the inline field (sanitized, via the client).
    fn create_channel_clicked(&mut self) {
        let Some(raw) = self.new_channel.take() else {
            return;
        };
        let name = helpers::sanitize_channel_name(&raw);
        if name.is_empty() {
            self.toast_error("Введите название канала");
            return;
        }
        let Some(client) = self.client.clone() else {
            return;
        };
        match self.new_channel_kind {
            ChannelKind::Text => match self.run_ok(client.create_channel(name)) {
                Ok(info) => {
                    self.refresh_channels();
                    self.select_channel(info.id);
                }
                Err(err) => self.toast_error(format!("Канал не создан: {err}")),
            },
            ChannelKind::Voice => match self.run_ok(client.create_voice_channel(name)) {
                Ok(_) => {
                    self.refresh_channels();
                }
                Err(err) => self.toast_error(format!("Канал не создан: {err}")),
            },
        }
    }

    /// Bottom card of the channel column: own avatar, name, online count.
    fn user_card(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.add_space(10.0);
            let key = self
                .own_node
                .map(|node| node.to_string())
                .unwrap_or_default();
            let name = self.display_name.clone();
            avatar_circle(ui, 32.0, &key, &name);
            ui.vertical(|ui| {
                ui.strong(self.display_name.clone());
                let online = self
                    .members
                    .iter()
                    .filter(|member| member.status != PresenceStatus::Offline)
                    .count();
                ui.label(
                    egui::RichText::new(format!("{online} в сети"))
                        .small()
                        .color(self.theme.muted()),
                );
            });
        });
        ui.add_space(6.0);
    }

    /// The optional 220 px member list.
    fn members_panel(&mut self, ui: &mut egui::Ui) {
        ui.vertical(|ui| {
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                ui.add_space(12.0);
                ui.label(
                    egui::RichText::new("УЧАСТНИКИ")
                        .small()
                        .strong()
                        .color(self.theme.muted()),
                );
            });
            ui.add_space(4.0);
            egui::ScrollArea::vertical()
                .id_salt(egui::Id::new("rustcord_members_scroll"))
                .auto_shrink(false)
                .show(ui, |ui| {
                    let members = self.members.clone();
                    for member in &members {
                        let key = member.node.to_string();
                        let name = member.name.clone();
                        let online = member.status != PresenceStatus::Offline;
                        ui.horizontal(|ui| {
                            ui.add_space(10.0);
                            avatar_circle(ui, 28.0, &key, &name);
                            let dot = if online {
                                theme::ONLINE
                            } else {
                                self.theme.muted()
                            };
                            ui.label(egui::RichText::new("●").color(dot).small());
                            let text = if online {
                                egui::RichText::new(name)
                            } else {
                                egui::RichText::new(name).color(self.theme.muted())
                            };
                            ui.label(text);
                            if ui
                                .add(
                                    egui::Button::image(icons::icon(
                                        "phone",
                                        14.0,
                                        self.theme.muted(),
                                    ))
                                    .small(),
                                )
                                .on_hover_text("Позвонить")
                                .clicked()
                            {
                                self.start_call(member.node);
                            }
                        });
                    }
                });
        });
    }

    /// Header, message list, and composer of the central column.
    fn chat_center(&mut self, ui: &mut egui::Ui) {
        ui.vertical(|ui| {
            self.chat_header(ui);
            let list_height = (ui.available_height() - 110.0).max(80.0);
            ui.allocate_ui_with_layout(
                egui::vec2(ui.available_width(), list_height),
                egui::Layout::top_down(egui::Align::Min),
                |ui| self.message_list(ui),
            );
            self.composer(ui);
            ui.add_space(8.0);
        });
    }

    /// Channel title plus the members-panel toggle.
    fn chat_header(&mut self, ui: &mut egui::Ui) {
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.add_space(12.0);
            let name = self.selected_channel_name();
            ui.strong(format!("# {name}"));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.add_space(12.0);
                let label = if self.show_members {
                    "Скрыть участников"
                } else {
                    "Участники"
                };
                if ui.button(label).clicked() {
                    self.show_members = !self.show_members;
                }
                if ui.button("VPN").clicked() {
                    self.toggle_vpn();
                }
                if ui
                    .add(egui::Button::image(icons::icon(
                        "monitor",
                        16.0,
                        self.theme.text(),
                    )))
                    .on_hover_text("Демонстрация экрана")
                    .clicked()
                {
                    self.toggle_screen_share();
                }
            });
        });
        ui.separator();
    }

    /// Name of the selected channel, or an ellipsis placeholder.
    fn selected_channel_name(&self) -> String {
        self.selected_channel
            .and_then(|id| self.channels.iter().find(|channel| channel.id == id))
            .map_or_else(|| "…".to_string(), |channel| channel.name.clone())
    }

    /// Chronological message list, grouped like Discord, bottom-stuck.
    fn message_list(&mut self, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical()
            .id_salt(egui::Id::new("rustcord_messages"))
            .stick_to_bottom(true)
            .auto_shrink(false)
            .show(ui, |ui| {
                ui.add_space(4.0);
                for index in 0..self.messages.len() {
                    let message = self.messages[index].clone();
                    let grouped =
                        index > 0 && helpers::should_group(self.messages.get(index - 1), &message);
                    self.message_row(ui, &message, grouped);
                }
            });
    }

    /// One message row: 40 px avatar, author, HH:MM, body, attachments.
    fn message_row(&mut self, ui: &mut egui::Ui, message: &Message, grouped: bool) {
        let own = self.own_node == Some(message.author);
        let author_key = message.author.to_string();
        let author_name = self.display_name_for(message.author);
        egui::Frame::NONE
            .fill(if own {
                self.theme.own_row()
            } else {
                egui::Color32::TRANSPARENT
            })
            .inner_margin(egui::Margin::symmetric(12, 4))
            .show(ui, |ui| {
                if grouped {
                    ui.horizontal(|ui| {
                        ui.add_space(52.0);
                        ui.vertical(|ui| {
                            self.message_body(ui, message);
                        });
                    });
                } else {
                    ui.horizontal_top(|ui| {
                        avatar_circle(ui, 40.0, &author_key, &author_name);
                        ui.vertical(|ui| {
                            ui.horizontal(|ui| {
                                ui.label(
                                    egui::RichText::new(author_name.clone())
                                        .strong()
                                        .color(helpers::avatar_color(&author_key)),
                                );
                                ui.label(
                                    egui::RichText::new(helpers::format_hhmm(message.ts_unix_ms))
                                        .small()
                                        .color(self.theme.muted()),
                                );
                            });
                            self.message_body(ui, message);
                        });
                    });
                }
            });
        ui.add_space(2.0);
    }

    /// Message text plus its attachment views.
    fn message_body(&mut self, ui: &mut egui::Ui, message: &Message) {
        if !message.body.is_empty() {
            ui.label(message.body.as_str());
        }
        for blob in &message.attachments {
            self.attachment_view(ui, *blob);
        }
    }

    /// Image thumbnails from the local blob cache, or a file chip.
    fn attachment_view(&mut self, ui: &mut egui::Ui, blob: BlobId) {
        if self
            .blob_meta
            .get(&blob)
            .is_some_and(|meta| meta.kind == BlobKind::File)
        {
            if let Some(meta) = self.blob_meta.get(&blob) {
                ui.label(format!(
                    "📎 {} · {}",
                    meta.name,
                    helpers::format_size(meta.size)
                ));
            } else {
                ui.label("📎 вложение");
            }
            return;
        }
        let path = self
            .client
            .as_ref()
            .and_then(|client| client.blob_path(&blob));
        let is_gif = self
            .blob_meta
            .get(&blob)
            .is_some_and(|meta| meta.kind == BlobKind::Gif);
        if is_gif && let Some(path) = path.as_ref() {
            let uri = format!("file:///{}", path.to_string_lossy().replace('\\', "/"));
            ui.add(egui::Image::new(uri).max_width(320.0));
            if let Some(meta) = self.blob_meta.get(&blob) {
                ui.label(
                    egui::RichText::new(format!(
                        "{} · {}",
                        meta.name,
                        helpers::format_size(meta.size)
                    ))
                    .small()
                    .color(self.theme.muted()),
                );
            }
            return;
        }
        let handle = self.texture_for(ui.ctx(), blob, path);
        if let Some(handle) = handle {
            ui.add(egui::Image::from_texture(&handle).max_width(320.0));
            if let Some(meta) = self.blob_meta.get(&blob) {
                ui.label(
                    egui::RichText::new(format!(
                        "{} · {}",
                        meta.name,
                        helpers::format_size(meta.size)
                    ))
                    .small()
                    .color(self.theme.muted()),
                );
            }
        } else if self.texture_failed.contains(&blob) {
            ui.label("📎 вложение (файл)");
        } else {
            ui.label(
                egui::RichText::new("Вложение загружается…")
                    .small()
                    .color(self.theme.muted()),
            );
            self.texture_missing.insert(blob);
        }
    }

    /// Attachment chips, buttons, and the multiline text input.
    fn composer(&mut self, ui: &mut egui::Ui) {
        self.composer_chips(ui);
        ui.add_space(4.0);
        ui.separator();
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            if ui
                .add(egui::Button::image(icons::icon(
                    "plus",
                    16.0,
                    self.theme.text(),
                )))
                .on_hover_text("Прикрепить файл")
                .clicked()
            {
                self.attach_files();
            }
            self.gif_button(ui);
            if ui
                .add(egui::Button::image(icons::icon(
                    "camera",
                    16.0,
                    self.theme.text(),
                )))
                .on_hover_text("Скриншот")
                .clicked()
            {
                self.attach_screenshot();
            }
            self.handle_paste(ui);
            let send_shortcut = self.composer_focus
                && ui.input_mut(|input| {
                    let plain_enter = input.key_pressed(egui::Key::Enter) && !input.modifiers.shift;
                    if plain_enter {
                        input.consume_key(egui::Modifiers::NONE, egui::Key::Enter);
                    }
                    plain_enter
                });
            let hint = self.composer_hint();
            let width = (ui.available_width() - 44.0).max(120.0);
            let response = ui.add_sized(
                [width, 36.0],
                egui::TextEdit::multiline(&mut self.draft)
                    .hint_text(hint)
                    .desired_rows(1),
            );
            self.composer_focus = response.has_focus();
            if response.changed() {
                self.note_typing();
            }
            if ui
                .add(egui::Button::image(icons::icon(
                    "send",
                    16.0,
                    self.theme.text(),
                )))
                .on_hover_text("Отправить")
                .clicked()
                || send_shortcut
            {
                self.send_draft();
            }
        });
    }

    /// Chips for queued attachments with a remove button each.
    fn composer_chips(&mut self, ui: &mut egui::Ui) {
        if self.pending.is_empty() {
            return;
        }
        let mut removed: Vec<usize> = Vec::new();
        let pending = self.pending.clone();
        for (index, attachment) in pending.into_iter().enumerate() {
            egui::Frame::NONE
                .fill(self.theme.input())
                .corner_radius(6)
                .inner_margin(egui::Margin::same(6))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new(format!(
                                "📎 {} · {}",
                                attachment.name,
                                helpers::format_size(attachment.bytes.len() as u64)
                            ))
                            .small(),
                        );
                        if ui.button("×").clicked() {
                            removed.push(index);
                        }
                    });
                });
            ui.add_space(4.0);
        }
        if !removed.is_empty() {
            let mut position = 0usize;
            self.pending.retain(|_| {
                let keep = !removed.contains(&position);
                position += 1;
                keep
            });
        }
    }

    /// Placeholder text of the composer, named after the channel.
    fn composer_hint(&self) -> String {
        let name = self.selected_channel_name();
        format!("Сообщение в #{name}")
    }

    /// GIF button: disabled without a Tenor key (modal comes later).
    fn gif_button(&mut self, ui: &mut egui::Ui) {
        if ui.button("GIF").clicked() {
            self.open_gif_picker();
        }
    }

    /// Ctrl+V with an image on the clipboard queues it as an attachment.
    fn handle_paste(&mut self, ui: &mut egui::Ui) {
        let paste = ui.input(|input| input.key_pressed(egui::Key::V) && input.modifiers.ctrl);
        if !paste {
            return;
        }
        match Clipboard::new().and_then(|mut clipboard| clipboard.read_image_png()) {
            Ok(Some(png)) => {
                let name = format!("вставленное-изображение-{}.png", helpers::now_ms());
                self.push_attachment(name, "image/png", png);
                // The same frame's text-paste event would also fill the draft.
                ui.input_mut(|input| input.events.clear());
            }
            Ok(None) => {}
            Err(err) => self.toast_error(format!("Буфер обмена недоступен: {err}")),
        }
    }

    /// Modal settings: display name, Tenor key, data dir, invite copy.
    /// Enables or disables the TUN tunnel (requires administrator rights).
    fn toggle_vpn(&mut self) {
        let Some(client) = self.client.clone() else {
            self.toast_error("Сначала подключитесь к сети");
            return;
        };
        let Some(runtime) = self.runtime.as_ref() else {
            self.toast_error("Сетевая среда недоступна");
            return;
        };
        let outcome = runtime.block_on(async {
            if client.vpn_active().await {
                client.disable_vpn().await;
                Ok::<bool, String>(false)
            } else {
                client
                    .enable_vpn()
                    .await
                    .map(|()| true)
                    .map_err(|err| err.to_string())
            }
        });
        match outcome {
            Ok(true) => {
                let firewall = client.configure_firewall();
                match firewall {
                    Ok(()) => {
                        self.toast_info("VPN включён, сеть Private, правила брандмауэра добавлены");
                    }
                    Err(err) => {
                        self.toast_error(format!("VPN включён, но брандмауэр не настроен: {err}"));
                    }
                }
            }
            Ok(false) => self.toast_info("VPN выключен"),
            Err(err) => self.toast_error(format!("VPN: {err} (нужны права администратора)")),
        }
    }

    /// Incoming-call dialog and the active-call bar.
    fn call_widgets(&mut self, ctx: &egui::Context) {
        if let Some(peer) = self.incoming_call {
            let name = self.display_name_for(peer);
            egui::Window::new("Входящий звонок")
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, [0.0, -120.0])
                .show(ctx, |ui| {
                    ui.label(format!("{name} звонит"));
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        if ui.button("Принять").clicked() {
                            self.accept_call();
                        }
                        if ui.button("Отклонить").clicked() {
                            self.decline_call();
                        }
                    });
                });
        }
        if let Some(room) = self.voice_room.clone() {
            let name = self
                .channels
                .iter()
                .find(|channel| channel.id == room.channel)
                .map_or_else(
                    || "голосовой канал".to_owned(),
                    |channel| channel.name.clone(),
                );
            egui::Area::new(egui::Id::new("rustcord_voice_bar"))
                .anchor(egui::Align2::CENTER_TOP, [0.0, 8.0])
                .show(ctx, |ui| {
                    egui::Frame::NONE
                        .fill(self.theme.panel())
                        .corner_radius(8)
                        .inner_margin(egui::Margin::same(8))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.label(format!("🔊 {name} · {}", room.peers.len() + 1));
                                ui.label(
                                    egui::RichText::new(format!(
                                        "{} · {} кбит/с",
                                        room.codec, room.kbps
                                    ))
                                    .small()
                                    .color(self.theme.muted()),
                                );
                                let mic = if self.voice_muted { "mic-off" } else { "mic" };
                                if ui
                                    .add(egui::Button::image(icons::icon(
                                        mic,
                                        16.0,
                                        self.theme.text(),
                                    )))
                                    .on_hover_text("Микрофон")
                                    .clicked()
                                {
                                    self.toggle_voice_mute();
                                }
                                if ui.button("Выйти").clicked() {
                                    self.leave_voice();
                                }
                            });
                        });
                });
        }
        if self.screen_viewer {
            let mut open = true;
            egui::Window::new("Демонстрация экрана")
                .open(&mut open)
                .default_size([960.0, 580.0])
                .resizable(true)
                .show(ctx, |ui| {
                    if let Some(texture) = &self.screen_texture {
                        let width = ui.available_width().min(1280.0);
                        ui.add(egui::Image::from_texture(texture).max_width(width));
                    } else {
                        ui.label("Ожидание кадров…");
                    }
                });
            self.screen_viewer = open;
        }
        if let Some(peer) = self.active_call {
            let name = self.display_name_for(peer);
            egui::Area::new(egui::Id::new("rustcord_call_bar"))
                .anchor(egui::Align2::CENTER_TOP, [0.0, 8.0])
                .show(ctx, |ui| {
                    egui::Frame::NONE
                        .fill(self.theme.panel())
                        .corner_radius(8)
                        .inner_margin(egui::Margin::same(8))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.add(icons::icon("phone", 16.0, self.theme.text()));
                                ui.label(name);
                                if self.call_webrtc {
                                    ui.label(
                                        egui::RichText::new("WebRTC")
                                            .small()
                                            .color(self.theme.accent()),
                                    );
                                }
                                let mic = if self.call_muted { "mic-off" } else { "mic" };
                                if ui
                                    .add(egui::Button::image(icons::icon(
                                        mic,
                                        16.0,
                                        self.theme.text(),
                                    )))
                                    .on_hover_text("Микрофон")
                                    .clicked()
                                {
                                    self.toggle_call_mute();
                                }
                                if ui.button("Завершить").clicked() {
                                    self.hangup_call();
                                }
                            });
                        });
                });
        }
    }

    fn join_voice(&mut self, channel: ChannelId) {
        let Some(client) = self.client.clone() else {
            return;
        };
        match self.run_ok(client.join_voice(channel)) {
            Ok(room) => {
                self.voice_room = Some(room);
                self.voice_muted = false;
                self.active_call = None;
                self.incoming_call = None;
            }
            Err(err) => self.toast_error(format!("Голос: {err}")),
        }
    }

    fn leave_voice(&mut self) {
        if let Some(client) = self.client.clone() {
            let _ = self.block_on(client.leave_voice());
        }
        self.voice_room = None;
        self.voice_muted = false;
    }

    fn toggle_voice_mute(&mut self) {
        let muted = !self.voice_muted;
        if let Some(client) = self.client.clone() {
            self.voice_muted = self
                .block_on(client.set_voice_muted(muted))
                .unwrap_or(muted);
        }
    }

    fn toggle_screen_share(&mut self) {
        let Some(client) = self.client.clone() else {
            return;
        };
        if self.screen_sharing {
            let _ = self.block_on(client.stop_screen_share());
            self.screen_sharing = false;
            self.toast_info("Демонстрация остановлена");
            return;
        }
        match self.run_ok(client.start_screen_share()) {
            Ok(()) => {
                self.screen_sharing = true;
                self.toast_info("Демонстрация экрана начата");
            }
            Err(err) => self.toast_error(format!("Экран: {err}")),
        }
    }

    fn poll_screen(&mut self, ctx: &egui::Context) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let Some((_from, seq, data)) = client.last_screen_frame() else {
            return;
        };
        if seq == self.screen_last_seq && self.screen_texture.is_some() {
            return;
        }
        let Ok(decoded) = image::load_from_memory(&data) else {
            return;
        };
        let rgba = decoded.to_rgba8();
        let size = [rgba.width() as usize, rgba.height() as usize];
        let color = egui::ColorImage::from_rgba_unmultiplied(size, rgba.as_raw());
        self.screen_texture =
            Some(ctx.load_texture(format!("screen-{seq}"), color, egui::TextureOptions::LINEAR));
        self.screen_last_seq = seq;
        self.screen_viewer = true;
    }

    fn start_call(&mut self, peer: NodeId) {
        self.leave_voice();
        self.call_outgoing = true;
        self.call_local_end = false;
        self.play_call_sound(sound::CallSound::Ringback);
        let Some(client) = self.client.clone() else {
            return;
        };
        match self.run_ok(client.call(peer)) {
            Ok(snapshot) => {
                self.active_call = Some(snapshot.peer);
                self.call_muted = snapshot.muted;
            }
            Err(err) => {
                self.stop_sounds();
                self.call_outgoing = false;
                self.toast_error(format!("Звонок: {err}"));
            }
        }
    }

    fn accept_call(&mut self) {
        let Some(client) = self.client.clone() else {
            return;
        };
        match self.run_ok(client.accept_call()) {
            Ok(()) => {
                self.stop_sounds();
                self.incoming_call = None;
                self.toast_info("Звонок принят");
            }
            Err(err) => self.toast_error(format!("Звонок: {err}")),
        }
    }

    fn decline_call(&mut self) {
        self.call_local_end = true;
        self.stop_sounds();
        if let Some(client) = self.client.clone() {
            let _ = self.block_on(client.decline_call());
        }
        self.incoming_call = None;
        self.active_call = None;
    }

    fn hangup_call(&mut self) {
        self.call_local_end = true;
        self.stop_sounds();
        if let Some(client) = self.client.clone() {
            let _ = self.block_on(client.hangup());
        }
        self.active_call = None;
        self.incoming_call = None;
    }

    fn toggle_call_mute(&mut self) {
        let muted = !self.call_muted;
        if let Some(client) = self.client.clone() {
            self.call_muted = self.block_on(client.set_call_muted(muted)).unwrap_or(muted);
        }
    }

    /// Network diagnostics: peers, RTT, protocol, reconnect.
    fn diagnostics_window(&mut self, ctx: &egui::Context) {
        if !self.show_diagnostics {
            return;
        }
        let mut open = true;
        egui::Window::new("Диагностика сети")
            .open(&mut open)
            .default_width(500.0)
            .show(ctx, |ui| {
                if let Some(diagnostics) = self.diagnostics.clone() {
                    ui.monospace(format!("VIP: {}", diagnostics.vip));
                    ui.monospace(format!("UDP: {}", diagnostics.local_addr));
                    ui.monospace(format!("Протокол: v{}", diagnostics.proto_version));
                    ui.monospace(format!("Пиров: {}", diagnostics.peers.len()));
                    if diagnostics.peers.is_empty() {
                        ui.colored_label(
                            self.theme.danger(),
                            "Пиров нет: разрешите rustcord-app.exe в брандмауэре Windows, \
                             проверьте, что оба устройства в одной сети, и нажмите «Переподключиться».",
                        );
                    }
                    for peer in &diagnostics.peers {
                        let rtt = peer
                            .rtt_ms
                            .map_or_else(|| "-".to_owned(), |rtt| format!("{rtt} мс"));
                        let path = if peer.via_relay { "релей" } else { "прямо" };
                        ui.label(format!(
                            "• {} · {} · {} · {} · {} мс назад",
                            peer.display_name, peer.vip, rtt, path, peer.last_seen_ms
                        ));
                    }
                    ui.monospace(format!(
                        "VPN: {}",
                        if diagnostics.vpn_active { "вкл" } else { "выкл" }
                    ));
                    ui.monospace(format!(
                        "Экран: {}",
                        if diagnostics.screen_sharing {
                            "делится"
                        } else {
                            "нет"
                        }
                    ));
                } else {
                    ui.label("Нет данных — нажмите «Обновить»");
                }
                if let Some(err) = self.last_error.clone() {
                    ui.colored_label(self.theme.danger(), err);
                }
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.button("Обновить").clicked()
                        && let Some(client) = self.client.clone()
                    {
                        self.diagnostics = self.block_on(client.diagnostics());
                    }
                    if ui.button("Измерить RTT").clicked()
                        && let Some(client) = self.client.clone()
                    {
                        self.diagnostics = self.block_on(async {
                            client.refresh_rtt().await;
                            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                            client.diagnostics().await
                        });
                    }
                    if ui.button("Переподключиться").clicked() {
                        if let Some(client) = self.client.clone() {
                            let _ = self.block_on(client.rediscover());
                        }
                        self.toast_info("Отправлен HELLO: мультикаст и bootstrap");
                    }
                });
                if let Some(invite) = self.invite_uri.clone() {
                    ui.add_space(6.0);
                    ui.label(
                        egui::RichText::new("Инвайт")
                            .small()
                            .color(self.theme.muted()),
                    );
                    ui.monospace(invite);
                }
            });
        self.show_diagnostics = open;
    }

    /// Network management dialogs: create/join, rename, delete.
    fn network_dialogs(&mut self, ctx: &egui::Context) {
        if self.show_network_dialog {
            let mut open = true;
            egui::Window::new("Сеть")
                .open(&mut open)
                .collapsible(false)
                .default_width(440.0)
                .show(ctx, |ui| {
                    ui.label("Название (необязательно)");
                    ui.text_edit_singleline(&mut self.network_name_input);
                    if ui.button("Создать сеть").clicked() {
                        let name = self.network_name_input.clone();
                        self.create_network_named(&name);
                        self.network_name_input.clear();
                        self.show_network_dialog = false;
                    }
                    ui.separator();
                    ui.label("Инвайт-ссылка");
                    ui.text_edit_singleline(&mut self.network_invite_input);
                    if ui.button("Войти по инвайту").clicked() {
                        let invite = self.network_invite_input.clone();
                        self.join_invite(&invite);
                        self.network_invite_input.clear();
                        self.show_network_dialog = false;
                    }
                });
            self.show_network_dialog = open;
        }

        if let Some(id) = self.network_rename_id.clone() {
            let mut open = true;
            egui::Window::new("Переименовать сеть")
                .open(&mut open)
                .collapsible(false)
                .show(ctx, |ui| {
                    ui.text_edit_singleline(&mut self.network_rename_input);
                    ui.horizontal(|ui| {
                        if ui.button("Сохранить").clicked() {
                            let name = self.network_rename_input.clone();
                            self.rename_network(&id, &name);
                            self.network_rename_id = None;
                        }
                        if ui.button("Отмена").clicked() {
                            self.network_rename_id = None;
                        }
                    });
                });
            if !open {
                self.network_rename_id = None;
            }
        }

        if let Some(id) = self.network_delete_id.clone() {
            let mut open = true;
            let name = self
                .networks
                .iter()
                .find(|network| network.id == id)
                .map(|network| network.name.clone())
                .unwrap_or_default();
            egui::Window::new("Удалить сеть?")
                .open(&mut open)
                .collapsible(false)
                .show(ctx, |ui| {
                    ui.label(format!("Удалить «{name}» и её локальные данные?"));
                    ui.horizontal(|ui| {
                        if ui.button("Удалить").clicked() {
                            self.delete_network(&id);
                            self.network_delete_id = None;
                        }
                        if ui.button("Отмена").clicked() {
                            self.network_delete_id = None;
                        }
                    });
                });
            if !open {
                self.network_delete_id = None;
            }
        }
    }

    fn settings_window(&mut self, ctx: &egui::Context) {
        let mut open = self.show_settings;
        egui::Window::new("Настройки")
            .open(&mut open)
            .resizable(true)
            .default_width(520.0)
            .default_height(760.0)
            .show(ctx, |ui| {
                egui::ScrollArea::vertical()
                    .max_height(700.0)
                    .show(ui, |ui| {
                ui.label("Отображаемое имя");
                ui.add_sized(
                    [320.0, 26.0],
                    egui::TextEdit::singleline(&mut self.settings_name),
                );
                ui.add_space(6.0);
                ui.label("Ключ Tenor для GIF-поиска");
                ui.add_sized(
                    [320.0, 26.0],
                    egui::TextEdit::singleline(&mut self.settings_tenor),
                );
                ui.add_space(6.0);
                ui.label("Тема");
                ui.horizontal(|ui| {
                    for (preset, label) in [
                        ("dark", "Тёмная"),
                        ("light", "Светлая"),
                        ("midnight", "Полночь"),
                        ("cup", "Кружка"),
                    ] {
                        if ui
                            .selectable_label(self.settings_theme.preset == preset, label)
                            .clicked()
                        {
                            self.settings_theme.set_preset(preset);
                        }
                    }
                });
                ui.collapsing("Настроить каждый блок", |ui| {
                    color_row(ui, "Фон чата", &mut self.settings_theme.bg);
                    color_row(ui, "Рейл сетей", &mut self.settings_theme.rail);
                    color_row(ui, "Панели", &mut self.settings_theme.panel);
                    color_row(ui, "Шапка чата", &mut self.settings_theme.header);
                    color_row(ui, "Композер", &mut self.settings_theme.composer);
                    color_row(ui, "Участники", &mut self.settings_theme.members);
                    color_row(ui, "Поля ввода", &mut self.settings_theme.input);
                    color_row(ui, "Сообщения", &mut self.settings_theme.bubble);
                    color_row(ui, "Свои сообщения", &mut self.settings_theme.own_row);
                    color_row(ui, "Текст", &mut self.settings_theme.text);
                    color_row(ui, "Вторичный текст", &mut self.settings_theme.muted);
                    color_row(ui, "Акцент", &mut self.settings_theme.accent);
                    color_row(ui, "Ошибки", &mut self.settings_theme.danger);
                    color_row(ui, "Наведение", &mut self.settings_theme.hover);
                });
                ui.horizontal(|ui| {
                    ui.label("Масштаб интерфейса");
                    ui.add(egui::Slider::new(&mut self.settings_scale, 80..=140).suffix("%"));
                });
                ui.add_space(6.0);
                ui.separator();
                ui.label("Устройства ввода/вывода");
                device_combo(
                    ui,
                    "Микрофон",
                    &mut self.settings_input,
                    &self.input_devices,
                );
                device_combo(
                    ui,
                    "Динамики",
                    &mut self.settings_output,
                    &self.output_devices,
                );
                if ui.button("Обновить список устройств").clicked() {
                    self.input_devices = rustcord_voice::input_devices();
                    self.output_devices = rustcord_voice::output_devices();
                }
                ui.add_space(4.0);
                ui.label("Проверка звука");
                ui.horizontal(|ui| {
                    if self.tester.is_some() {
                        if ui.button("Остановить проверку").clicked() {
                            self.stop_tester();
                        }
                    } else if ui.button("Проверить микрофон").clicked() {
                        self.start_tester();
                    }
                    if self.tester.is_none()
                        && (self.active_call.is_some()
                            || self.incoming_call.is_some()
                            || self.voice_room.is_some())
                    {
                        ui.label(
                            egui::RichText::new("идёт звонок — проверка недоступна")
                                .small()
                                .color(self.theme.muted()),
                        );
                    }
                    if ui
                        .button("Тон в звонки")
                        .on_hover_text("Динамики тем же выходом, что и звуки звонков")
                        .clicked()
                    {
                        self.test_ringtone_output();
                    }
                    if self.tester.is_some()
                        && ui.button("Тон в голос").clicked()
                        && let Some(tester) = self.tester.as_ref()
                    {
                        tester.tone(520.0, 900);
                    }
                });
                if let Some(err) = self.tester_error.clone() {
                    ui.label(egui::RichText::new(err).small().color(self.theme.danger()));
                }
                if let Some(tester) = self.tester.as_mut() {
                    let level = tester.level().clamp(0.0, 1.0);
                    let frames = tester.frames();
                    ui.add(
                        egui::ProgressBar::new(level)
                            .desired_width(300.0)
                            .text(format!("{:.0}%", level * 100.0)),
                    );
                    ui.label(
                        egui::RichText::new(format!("кадров микрофона: {frames}"))
                            .small()
                            .color(self.theme.muted()),
                    );
                    if frames > 50 && level < 0.01 {
                        ui.label(
                            egui::RichText::new(
                                "Микрофон молчит. Проверьте Windows → Параметры → Конфиденциальность → Микрофон, кнопку Mute на микрофоне и уровень в микшере.",
                            )
                            .small()
                            .color(self.theme.danger()),
                        );
                    }
                    ui.ctx().request_repaint();
                }
                ui.separator();
                ui.label("Сеть и брандмауэр");
                ui.label(
                    egui::RichText::new(
                        "Виртуальный адаптер Cup-string-Cup и правила Windows Firewall: приложение, UDP 47811, подсеть 10.144.0.0/16, ICMP. Нужен запуск от администратора.",
                    )
                    .small()
                    .color(self.theme.muted()),
                );
                if ui.button("Включить VPN и настроить брандмауэр").clicked() {
                    self.toggle_vpn();
                }
                ui.add_space(6.0);
                ui.separator();
                ui.label("Звуки звонков");
                if sound_row(ui, "Рингтон (входящий)", &mut self.settings_sound_ringtone) {
                    let value = self.settings_sound_ringtone.clone();
                    self.preview_sound(sound::CallSound::Ringtone, &value);
                }
                if sound_row(ui, "Гудки (исходящий)", &mut self.settings_sound_ringback) {
                    let value = self.settings_sound_ringback.clone();
                    self.preview_sound(sound::CallSound::Ringback, &value);
                }
                if sound_row(ui, "Звук принятия", &mut self.settings_sound_accept) {
                    let value = self.settings_sound_accept.clone();
                    self.preview_sound(sound::CallSound::Accept, &value);
                }
                if sound_row(ui, "Звук сброса", &mut self.settings_sound_hangup) {
                    let value = self.settings_sound_hangup.clone();
                    self.preview_sound(sound::CallSound::Hangup, &value);
                }
                ui.separator();
                ui.label("Звонки: STUN / TURN");
                ui.label(
                    egui::RichText::new(
                        "STUN помогает пройти NAT, TURN — запасной релей, если прямое соединение не устанавливается. Пустое поле TURN отключает релей.",
                    )
                    .small()
                    .color(self.theme.muted()),
                );
                ui.label(egui::RichText::new("STUN-серверы (по одному в строке)").small());
                ui.add(
                    egui::TextEdit::multiline(&mut self.settings_stun)
                        .desired_rows(2)
                        .desired_width(320.0)
                        .hint_text("stun:stun.l.google.com:19302"),
                );
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.label("TURN URL");
                    ui.add_sized(
                        [230.0, 24.0],
                        egui::TextEdit::singleline(&mut self.settings_turn_url)
                            .hint_text("turn:host:3478"),
                    );
                });
                ui.horizontal(|ui| {
                    ui.label("TURN логин");
                    ui.add_sized(
                        [200.0, 24.0],
                        egui::TextEdit::singleline(&mut self.settings_turn_user),
                    );
                });
                ui.horizontal(|ui| {
                    ui.label("TURN пароль");
                    ui.add_sized(
                        [200.0, 24.0],
                        egui::TextEdit::singleline(&mut self.settings_turn_pass).password(true),
                    );
                });

                ui.label(egui::RichText::new("Каталог данных").color(self.theme.muted()));
                ui.monospace(self.data_dir.display().to_string());
                ui.add_space(6.0);
                ui.label(egui::RichText::new("Пригласительная ссылка").color(self.theme.muted()));
                let invite = self.invite_uri.clone().unwrap_or_default();
                if invite.is_empty() {
                    ui.label(egui::RichText::new("— (сеть не запущена)").color(self.theme.muted()));
                } else {
                    ui.monospace(invite.clone());
                }
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if ui
                        .add_enabled(!invite.is_empty(), egui::Button::new("Копировать ссылку"))
                        .clicked()
                    {
                        match Clipboard::new()
                            .and_then(|mut clipboard| clipboard.write_text(&invite))
                        {
                            Ok(()) => self.toast_info("Ссылка скопирована"),
                            Err(err) => self.toast_error(format!("Буфер обмена недоступен: {err}")),
                        }
                    }
                    if ui.button("Диагностика").clicked() {
                        self.show_diagnostics = true;
                        if let Some(client) = self.client.clone() {
                            self.diagnostics = self.block_on(client.diagnostics());
                        }
                    }
                    if ui.button("Сохранить").clicked() {
                        self.save_settings(ui.ctx());
                    }
                });
                    });
            });
        self.show_settings = open;
        if !open {
            self.tester = None;
            self.tester_error = None;
        }
    }

    /// Persists the settings modal into the config file and applies the theme.
    fn save_settings(&mut self, ctx: &egui::Context) {
        self.cfg.display_name = self.settings_name.trim().to_string();
        if self.cfg.display_name.is_empty() {
            self.cfg.display_name = crate::config::default_display_name();
        }
        let key = self.settings_tenor.trim().to_string();
        self.cfg.tenor_key = if key.is_empty() { None } else { Some(key) };
        self.cfg.theme = self.settings_theme.clone();
        self.cfg.light_theme = self.settings_theme.is_light();
        self.theme = self.settings_theme.clone();
        self.cfg.ui_scale_percent = self.settings_scale.clamp(80, 140);
        self.cfg.audio_input = if self.settings_input.is_empty() {
            None
        } else {
            Some(self.settings_input.clone())
        };
        self.cfg.audio_output = if self.settings_output.is_empty() {
            None
        } else {
            Some(self.settings_output.clone())
        };
        self.cfg.stun_servers = self
            .settings_stun
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(str::to_owned)
            .collect();
        self.cfg.turn_url = none_if_empty(&self.settings_turn_url);
        self.cfg.turn_username = none_if_empty(&self.settings_turn_user);
        self.cfg.turn_password = none_if_empty(&self.settings_turn_pass);
        self.cfg.sound_ringtone = none_if_empty(&self.settings_sound_ringtone);
        self.cfg.sound_ringback = none_if_empty(&self.settings_sound_ringback);
        self.cfg.sound_accept = none_if_empty(&self.settings_sound_accept);
        self.cfg.sound_hangup = none_if_empty(&self.settings_sound_hangup);
        match self.cfg.save(&self.data_dir) {
            Ok(()) => {
                self.display_name = self.cfg.display_name.clone();
                theme::apply_theme(ctx, &self.cfg.theme);
                ctx.set_zoom_factor(
                    f32::from(u16::try_from(self.cfg.ui_scale_percent).unwrap_or(100)) / 100.0,
                );
                if let Some(client) = self.client.clone() {
                    client.set_audio_devices(
                        self.cfg.audio_input.clone(),
                        self.cfg.audio_output.clone(),
                    );
                    let ice = self.ice_config();
                    client.set_ice_servers(ice);
                    let _ = self.block_on(client.set_presence(PresenceStatus::Online));
                }
                self.refresh_members();
                self.toast_info("Настройки сохранены");
                self.show_settings = false;
            }
            Err(err) => self.toast_error(format!("Не удалось сохранить настройки: {err}")),
        }
    }

    /// Rounded notifications stacked in the bottom-right corner.
    fn show_toasts(&mut self, ctx: &egui::Context) {
        let now = Instant::now();
        self.toasts
            .retain(|toast| now.duration_since(toast.born) < TOAST_TTL);
        if self.toasts.is_empty() {
            return;
        }
        egui::Area::new(egui::Id::new("rustcord_toasts"))
            .anchor(egui::Align2::RIGHT_BOTTOM, egui::vec2(-16.0, -16.0))
            .show(ctx, |ui| {
                for toast in &self.toasts {
                    let border = if toast.error {
                        self.theme.danger()
                    } else {
                        self.theme.accent()
                    };
                    egui::Frame::NONE
                        .fill(self.theme.panel())
                        .stroke(egui::Stroke::new(1.0, border))
                        .corner_radius(8)
                        .inner_margin(egui::Margin::same(10))
                        .show(ui, |ui| {
                            ui.set_max_width(340.0);
                            let color = if toast.error {
                                self.theme.danger()
                            } else {
                                self.theme.text()
                            };
                            ui.label(egui::RichText::new(toast.text.clone()).color(color));
                        });
                    ui.add_space(6.0);
                }
            });
    }
}

/// Paints a colored initials avatar of `size` pixels.
fn avatar_circle(ui: &mut egui::Ui, size: f32, id: &str, name: &str) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(size, size), egui::Sense::hover());
    let painter = ui.painter();
    let center = rect.center();
    painter.circle_filled(center, size * 0.5, helpers::avatar_color(id));
    painter.text(
        center,
        egui::Align2::CENTER_CENTER,
        helpers::initials(name),
        egui::FontId::proportional(size * 0.42),
        egui::Color32::WHITE,
    );
}

fn color_row(ui: &mut egui::Ui, label: &str, value: &mut [u8; 3]) {
    ui.horizontal(|ui| {
        ui.label(label);
        let mut color = egui::Color32::from_rgb(value[0], value[1], value[2]);
        if ui.color_edit_button_srgba(&mut color).changed() {
            *value = [color.r(), color.g(), color.b()];
        }
    });
}

fn device_combo(ui: &mut egui::Ui, label: &str, value: &mut String, devices: &[String]) {
    ui.horizontal(|ui| {
        egui::ComboBox::from_label(label)
            .selected_text(if value.is_empty() {
                "По умолчанию".to_owned()
            } else {
                value.clone()
            })
            .show_ui(ui, |ui| {
                if ui
                    .selectable_label(value.is_empty(), "По умолчанию")
                    .clicked()
                {
                    value.clear();
                }
                for device in devices {
                    if ui.selectable_label(value == device, device).clicked() {
                        device.clone_into(value);
                    }
                }
            });
    });
}

fn none_if_empty(value: &str) -> Option<String> {
    if value.trim().is_empty() {
        None
    } else {
        Some(value.to_owned())
    }
}

fn sound_row(ui: &mut egui::Ui, label: &str, value: &mut String) -> bool {
    let mut preview = false;
    ui.horizontal(|ui| {
        ui.label(label);
        let name = if value.is_empty() {
            "по умолчанию".to_owned()
        } else {
            std::path::Path::new(value)
                .file_name()
                .map_or_else(|| value.clone(), |name| name.to_string_lossy().into_owned())
        };
        ui.label(
            egui::RichText::new(name)
                .small()
                .color(ui.visuals().weak_text_color()),
        );
        if ui.small_button("Выбрать").clicked()
            && let Some(path) = rfd::FileDialog::new()
                .add_filter("Аудио", &["mp3", "wav", "ogg"])
                .pick_file()
        {
            path.display().to_string().clone_into(value);
        }
        if ui.small_button("▶").on_hover_text("Прослушать").clicked() {
            preview = true;
        }
        if !value.is_empty() && ui.small_button("×").clicked() {
            value.clear();
        }
    });
    preview
}
