//! Visual theme for Rustcord (ARCHITECTURE.md §7): a Discord-flavored dark
//! palette applied once through egui's visuals, plus a plain light variant.

use egui::{Color32, CornerRadius, Stroke, Vec2};

/// Chat background.
pub const BG: Color32 = Color32::from_rgb(0x0f, 0x11, 0x15);
/// Side panels and windows.
pub const PANEL: Color32 = Color32::from_rgb(0x17, 0x1a, 0x21);
/// The 72 px guild rail.
pub const RAIL: Color32 = Color32::from_rgb(0x11, 0x13, 0x18);
/// Text inputs and composer.
pub const INPUT: Color32 = Color32::from_rgb(0x1e, 0x22, 0x2b);
/// Primary text.
pub const TEXT: Color32 = Color32::from_rgb(0xe6, 0xe9, 0xef);
/// Secondary text.
pub const MUTED: Color32 = Color32::from_rgb(0x8b, 0x93, 0xa7);
/// Accent (selection, buttons, author names).
pub const ACCENT: Color32 = Color32::from_rgb(0x58, 0x65, 0xf2);
/// Destructive actions and error text.
pub const DANGER: Color32 = Color32::from_rgb(0xed, 0x42, 0x45);
/// Row hover fill.
pub const HOVER: Color32 = Color32::from_rgb(0x20, 0x24, 0x2f);
/// Highlight of one's own messages.
pub const OWN_ROW: Color32 = Color32::from_rgb(0x1a, 0x1e, 0x2a);
/// Online presence dot.
pub const ONLINE: Color32 = Color32::from_rgb(0x3b, 0xa5, 0x5e);

/// Applies the theme to `ctx`. Call again whenever the light/dark toggle
/// changes (the app guards this, so the cost is one style update).
pub fn apply(ctx: &egui::Context, dark: bool) {
    ctx.set_theme(if dark {
        egui::Theme::Dark
    } else {
        egui::Theme::Light
    });
    let mut visuals = if dark {
        dark_visuals()
    } else {
        egui::Visuals::light()
    };
    visuals.selection.bg_fill = ACCENT.gamma_multiply(0.4);
    visuals.selection.stroke = Stroke::new(1.0, ACCENT);
    visuals.hyperlink_color = ACCENT;
    ctx.set_visuals(visuals);
    ctx.all_styles_mut(|style| {
        style.spacing.item_spacing = Vec2::splat(6.0);
        style.spacing.button_padding = Vec2::new(8.0, 6.0);
        style.spacing.menu_margin = egui::Margin::same(6);
        style.visuals.window_corner_radius = CornerRadius::same(8);
        style.visuals.menu_corner_radius = CornerRadius::same(8);
    });
}

/// Dark visuals built from the Rustcord palette.
fn dark_visuals() -> egui::Visuals {
    let mut visuals = egui::Visuals::dark();
    visuals.panel_fill = PANEL;
    visuals.window_fill = PANEL;
    visuals.extreme_bg_color = INPUT;
    visuals.faint_bg_color = Color32::from_rgb(0x14, 0x17, 0x1e);
    visuals.override_text_color = Some(TEXT);
    visuals.window_stroke = Stroke::new(1.0, Color32::from_rgb(0x2a, 0x2f, 0x3a));
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0, TEXT);
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0, TEXT);
    visuals.widgets.inactive.bg_fill = Color32::from_rgb(0x24, 0x28, 0x33);
    visuals.widgets.hovered.bg_fill = HOVER;
    visuals.widgets.active.bg_fill = Color32::from_rgb(0x2c, 0x31, 0x3f);
    visuals
}
