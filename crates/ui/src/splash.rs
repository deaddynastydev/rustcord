//! Startup splash: two cups, a wavy string between them, then a fade.

#![allow(deprecated)] // egui 0.38 deprecates Id::new; it is still the stable layer id.

use std::f32::consts::{PI, TAU};
use std::time::{Duration, Instant};

use egui::{Align2, Color32, FontId, Pos2, Shape, Stroke};

use crate::theme::ThemeConfig;

/// The splash stays for at least this long.
const MIN_DURATION: Duration = Duration::from_secs(5);
/// Fade-out length.
const FADE: f32 = 0.9;

/// Splash animation state.
pub struct Splash {
    started: Instant,
    fade_started: Option<Instant>,
    done: bool,
}

impl Splash {
    /// Starts the timer on the first frame.
    #[must_use]
    pub fn new() -> Self {
        Self {
            started: Instant::now(),
            fade_started: None,
            done: false,
        }
    }

    /// Whether the splash still covers the app.
    #[must_use]
    pub fn active(&self) -> bool {
        !self.done
    }

    /// Draws one frame; returns `true` when the splash is finished.
    pub fn draw(&mut self, ctx: &egui::Context, theme: &ThemeConfig) -> bool {
        let now = Instant::now();
        let elapsed = now.duration_since(self.started);

        if self.fade_started.is_none() && elapsed >= MIN_DURATION {
            self.fade_started = Some(now);
        }
        let alpha = self.fade_started.map_or(1.0, |fade| {
            (1.0 - fade.elapsed().as_secs_f32() / FADE).clamp(0.0, 1.0)
        });
        if alpha <= 0.0 {
            self.done = true;
            return true;
        }

        let time = elapsed.as_secs_f32();
        let rect = ctx.content_rect();
        let painter = ctx.layer_painter(egui::LayerId::new(
            egui::Order::Background,
            egui::Id::new("cup_splash"),
        ));

        let tint = |color: Color32| {
            Color32::from_rgba_unmultiplied(
                color.r(),
                color.g(),
                color.b(),
                (f32::from(color.a()) * alpha) as u8,
            )
        };

        painter.rect_filled(rect, 0.0, tint(theme.bg()));

        let center = rect.center();
        let cup_w = (rect.width() * 0.045).clamp(38.0, 64.0);
        let cup_h = cup_w * 1.35;
        let gap = (rect.width() * 0.16).clamp(150.0, 260.0);
        let bob = (time * 1.6).sin() * 6.0;
        let left = Pos2::new(center.x - gap, center.y + bob);
        let right = Pos2::new(center.x + gap, center.y - bob);
        let body = tint(theme.accent());
        let rim = tint(theme.text());
        let string = tint(theme.muted());

        draw_cup(&painter, left, cup_w, cup_h, false, body, rim);
        draw_cup(&painter, right, cup_w, cup_h, true, body, rim);

        // Wavy string pinned to the rims.
        let start = Pos2::new(left.x + cup_w * 0.85, left.y - cup_h * 0.42);
        let end = Pos2::new(right.x - cup_w * 0.85, right.y - cup_h * 0.42);
        let mut points = Vec::with_capacity(65);
        for index in 0..=64 {
            let t = index as f32 / 64.0;
            let envelope = (PI * t).sin();
            let wave = (t * TAU * 1.6 + time * 3.4).sin() * 16.0 * envelope;
            points.push(Pos2::new(
                start.x + (end.x - start.x) * t,
                start.y + (end.y - start.y) * t + wave,
            ));
        }
        painter.add(Shape::line(points.clone(), Stroke::new(3.5, string)));
        painter.add(Shape::line(points, Stroke::new(1.0, tint(theme.accent()))));

        // Title and progress dots.
        painter.text(
            Pos2::new(center.x, center.y + cup_h * 2.0 + 42.0),
            Align2::CENTER_CENTER,
            "Cup-string-Cup",
            FontId::proportional(30.0),
            tint(theme.text()),
        );
        let dots = ".".repeat(1 + (time * 2.5) as usize % 3);
        painter.text(
            Pos2::new(center.x, center.y + cup_h * 2.0 + 78.0),
            Align2::CENTER_CENTER,
            format!("запуск{dots}"),
            FontId::proportional(15.0),
            tint(theme.muted()),
        );

        ctx.request_repaint_after(Duration::from_millis(16));
        false
    }
}

fn draw_cup(
    painter: &egui::Painter,
    center: Pos2,
    width: f32,
    height: f32,
    mirror: bool,
    body: Color32,
    rim: Color32,
) {
    let dir = if mirror { -1.0 } else { 1.0 };

    // Handle, drawn first so the body hides its inner half.
    painter.circle_stroke(
        Pos2::new(center.x + dir * width * 0.98, center.y),
        width * 0.36,
        Stroke::new(4.0, rim),
    );

    let top = center.y - height * 0.5;
    let bottom = center.y + height * 0.5;
    let points = vec![
        Pos2::new(center.x - width, top),
        Pos2::new(center.x + width, top),
        Pos2::new(center.x + width * 0.62, bottom),
        Pos2::new(center.x - width * 0.62, bottom),
    ];
    painter.add(Shape::convex_polygon(points, body, Stroke::new(2.0, rim)));

    // Coffee surface.
    let liquid = rim.gamma_multiply(0.55);
    let ellipse: Vec<Pos2> = (0..=24)
        .map(|index| {
            let angle = TAU * index as f32 / 24.0;
            Pos2::new(
                center.x + angle.cos() * width * 0.82,
                top + height * 0.12 + angle.sin() * height * 0.06,
            )
        })
        .collect();
    painter.add(Shape::convex_polygon(ellipse, liquid, Stroke::NONE));

    // Steam.
    for offset in [-0.35f32, 0.0, 0.35] {
        let x = center.x + width * offset;
        painter.add(Shape::line(
            vec![
                Pos2::new(x, top - height * 0.12),
                Pos2::new(x - 5.0, top - height * 0.32),
                Pos2::new(x + 4.0, top - height * 0.5),
            ],
            Stroke::new(2.0, rim.gamma_multiply(0.4)),
        ));
    }
}
