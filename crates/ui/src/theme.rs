//! Visual theme for Cup-string-Cup: preset palettes plus per-block overrides.

use egui::{Color32, CornerRadius, Stroke, Vec2};
use serde::{Deserialize, Serialize};

/// Online presence dot.
pub const ONLINE: Color32 = Color32::from_rgb(0x3b, 0xa5, 0x5e);

fn rgb(value: [u8; 3]) -> Color32 {
    Color32::from_rgb(value[0], value[1], value[2])
}

/// Per-block theme configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThemeConfig {
    /// Preset name: `dark`, `light`, `midnight`, `cup`.
    #[serde(default = "default_preset")]
    pub preset: String,
    /// Chat background.
    #[serde(default = "default_bg")]
    pub bg: [u8; 3],
    /// Rail.
    #[serde(default = "default_rail")]
    pub rail: [u8; 3],
    /// Channels / members panels and windows.
    #[serde(default = "default_panel")]
    pub panel: [u8; 3],
    /// Top chat header.
    #[serde(default = "default_panel")]
    pub header: [u8; 3],
    /// Composer background.
    #[serde(default = "default_input")]
    pub composer: [u8; 3],
    /// Members panel background.
    #[serde(default = "default_panel")]
    pub members: [u8; 3],
    /// Inputs.
    #[serde(default = "default_input")]
    pub input: [u8; 3],
    /// Message bubbles / rows.
    #[serde(default = "default_own_row")]
    pub bubble: [u8; 3],
    /// Primary text.
    #[serde(default = "default_text")]
    pub text: [u8; 3],
    /// Secondary text.
    #[serde(default = "default_muted")]
    pub muted: [u8; 3],
    /// Accent.
    #[serde(default = "default_accent")]
    pub accent: [u8; 3],
    /// Danger / error.
    #[serde(default = "default_danger")]
    pub danger: [u8; 3],
    /// Hover fill.
    #[serde(default = "default_hover")]
    pub hover: [u8; 3],
    /// Own message row.
    #[serde(default = "default_own_row")]
    pub own_row: [u8; 3],
}

fn default_preset() -> String {
    "dark".to_owned()
}
fn default_bg() -> [u8; 3] {
    [0x0f, 0x11, 0x15]
}
fn default_rail() -> [u8; 3] {
    [0x11, 0x13, 0x18]
}
fn default_panel() -> [u8; 3] {
    [0x17, 0x1a, 0x21]
}
fn default_input() -> [u8; 3] {
    [0x1e, 0x22, 0x2b]
}
fn default_text() -> [u8; 3] {
    [0xe6, 0xe9, 0xef]
}
fn default_muted() -> [u8; 3] {
    [0x8b, 0x93, 0xa7]
}
fn default_accent() -> [u8; 3] {
    [0x58, 0x65, 0xf2]
}
fn default_danger() -> [u8; 3] {
    [0xed, 0x42, 0x45]
}
fn default_hover() -> [u8; 3] {
    [0x20, 0x24, 0x2f]
}
fn default_own_row() -> [u8; 3] {
    [0x1a, 0x1e, 0x2a]
}

impl Default for ThemeConfig {
    fn default() -> Self {
        Self::preset("dark")
    }
}

impl ThemeConfig {
    /// Palette for a named preset.
    #[must_use]
    pub fn preset(name: &str) -> Self {
        let mut theme = Self {
            preset: name.to_owned(),
            bg: default_bg(),
            rail: default_rail(),
            panel: default_panel(),
            header: default_panel(),
            composer: default_input(),
            members: default_panel(),
            input: default_input(),
            bubble: default_own_row(),
            text: default_text(),
            muted: default_muted(),
            accent: default_accent(),
            danger: default_danger(),
            hover: default_hover(),
            own_row: default_own_row(),
        };
        match name {
            "light" => {
                theme.bg = [0xf5, 0xf6, 0xf8];
                theme.rail = [0xe7, 0xe9, 0xee];
                theme.panel = [0xff, 0xff, 0xff];
                theme.header = [0xff, 0xff, 0xff];
                theme.composer = [0xff, 0xff, 0xff];
                theme.members = [0xfa, 0xfa, 0xfc];
                theme.input = [0xee, 0xf0, 0xf4];
                theme.bubble = [0xf2, 0xf4, 0xf8];
                theme.text = [0x1b, 0x1f, 0x27];
                theme.muted = [0x5f, 0x68, 0x7a];
                theme.accent = [0x3d, 0x5a, 0xd6];
                theme.hover = [0xe9, 0xec, 0xf3];
                theme.own_row = [0xe8, 0xef, 0xff];
            }
            "midnight" => {
                theme.bg = [0x07, 0x0b, 0x17];
                theme.rail = [0x0a, 0x10, 0x20];
                theme.panel = [0x0d, 0x14, 0x26];
                theme.header = [0x0d, 0x14, 0x26];
                theme.composer = [0x11, 0x1a, 0x2e];
                theme.members = [0x0d, 0x14, 0x26];
                theme.input = [0x12, 0x1c, 0x33];
                theme.bubble = [0x10, 0x1a, 0x30];
                theme.text = [0xdf, 0xe7, 0xff];
                theme.muted = [0x7c, 0x8b, 0xb0];
                theme.accent = [0x4f, 0x8c, 0xff];
                theme.hover = [0x15, 0x22, 0x3d];
                theme.own_row = [0x12, 0x20, 0x3a];
            }
            "cup" => {
                theme.bg = [0xf7, 0xf1, 0xe6];
                theme.rail = [0x2f, 0x24, 0x1b];
                theme.panel = [0xff, 0xfb, 0xf3];
                theme.header = [0xff, 0xfb, 0xf3];
                theme.composer = [0xff, 0xff, 0xff];
                theme.members = [0xff, 0xf7, 0xe9];
                theme.input = [0xf1, 0xe6, 0xd3];
                theme.bubble = [0xfb, 0xf0, 0xde];
                theme.text = [0x2b, 0x21, 0x18];
                theme.muted = [0x7a, 0x66, 0x52];
                theme.accent = [0x0f, 0x76, 0x6e];
                theme.hover = [0xef, 0xe1, 0xcb];
                theme.own_row = [0xe6, 0xf4, 0xf1];
            }
            _ => {}
        }
        theme
    }

    /// Applies a preset, replacing every colour.
    pub fn set_preset(&mut self, name: &str) {
        *self = Self::preset(name);
    }

    #[must_use]
    pub fn bg(&self) -> Color32 {
        rgb(self.bg)
    }
    #[must_use]
    pub fn rail(&self) -> Color32 {
        rgb(self.rail)
    }
    #[must_use]
    pub fn panel(&self) -> Color32 {
        rgb(self.panel)
    }
    #[must_use]
    pub fn header(&self) -> Color32 {
        rgb(self.header)
    }
    #[must_use]
    pub fn composer(&self) -> Color32 {
        rgb(self.composer)
    }
    #[must_use]
    pub fn members(&self) -> Color32 {
        rgb(self.members)
    }
    #[must_use]
    pub fn input(&self) -> Color32 {
        rgb(self.input)
    }
    #[must_use]
    pub fn bubble(&self) -> Color32 {
        rgb(self.bubble)
    }
    #[must_use]
    pub fn text(&self) -> Color32 {
        rgb(self.text)
    }
    #[must_use]
    pub fn muted(&self) -> Color32 {
        rgb(self.muted)
    }
    #[must_use]
    pub fn accent(&self) -> Color32 {
        rgb(self.accent)
    }
    #[must_use]
    pub fn danger(&self) -> Color32 {
        rgb(self.danger)
    }
    #[must_use]
    pub fn hover(&self) -> Color32 {
        rgb(self.hover)
    }
    #[must_use]
    pub fn own_row(&self) -> Color32 {
        rgb(self.own_row)
    }

    /// Light or dark egui base.
    #[must_use]
    pub fn is_light(&self) -> bool {
        self.preset == "light" || self.preset == "cup"
    }
}

/// Applies a theme to `ctx`.
pub fn apply_theme(ctx: &egui::Context, theme: &ThemeConfig) {
    ctx.set_theme(if theme.is_light() {
        egui::Theme::Light
    } else {
        egui::Theme::Dark
    });
    let mut visuals = if theme.is_light() {
        egui::Visuals::light()
    } else {
        egui::Visuals::dark()
    };
    visuals.panel_fill = theme.panel();
    visuals.window_fill = theme.panel();
    visuals.extreme_bg_color = theme.input();
    visuals.override_text_color = Some(theme.text());
    visuals.faint_bg_color = theme.bubble();
    visuals.selection.bg_fill = theme.accent().gamma_multiply(0.4);
    visuals.selection.stroke = Stroke::new(1.0, theme.accent());
    visuals.hyperlink_color = theme.accent();
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0, theme.text());
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0, theme.text());
    visuals.widgets.inactive.bg_fill = theme.input();
    visuals.widgets.hovered.bg_fill = theme.hover();
    visuals.widgets.active.bg_fill = theme.accent().gamma_multiply(0.7);
    visuals.window_corner_radius = CornerRadius::same(8);
    visuals.menu_corner_radius = CornerRadius::same(8);
    ctx.set_visuals(visuals);
    ctx.all_styles_mut(|style| {
        style.spacing.item_spacing = Vec2::splat(6.0);
        style.spacing.button_padding = Vec2::new(8.0, 6.0);
        style.spacing.menu_margin = egui::Margin::same(6);
        style.visuals.window_corner_radius = CornerRadius::same(8);
        style.visuals.menu_corner_radius = CornerRadius::same(8);
    });
}
