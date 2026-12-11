//! Startup splash: two white glasses, a wavy string, alternating shake.

#![allow(deprecated)] // egui 0.38 deprecates `Id::new`; it is still the stable layer id.

use std::f32::consts::{PI, TAU};
use std::time::{Duration, Instant};

use egui::{Align2, Color32, FontId, Painter, Pos2, Shape, Stroke, Vec2};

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

        let with_alpha = |value: f32| (value * alpha).clamp(0.0, 1.0);
        let white = Color32::from_rgba_unmultiplied(255, 255, 255, (255.0 * alpha) as u8);
        let glass_fill =
            Color32::from_rgba_unmultiplied(255, 255, 255, (34.0 * alpha) as u8);
        let highlight =
            Color32::from_rgba_unmultiplied(255, 255, 255, (120.0 * alpha) as u8);
        let string = Color32::from_rgba_unmultiplied(
            theme.muted().r(),
            theme.muted().g(),
            theme.muted().b(),
            (190.0 * alpha) as u8,
        );

        painter.rect_filled(
            rect,
            0.0,
            Color32::from_rgba_unmultiplied(
                theme.bg().r(),
                theme.bg().g(),
                theme.bg().b(),
                (255.0 * alpha) as u8,
            ),
        );

        let center = rect.center();
        let glass_w = (rect.width() * 0.042).clamp(34.0, 58.0);
        let glass_h = glass_w * 1.55;
        let gap = (rect.width() * 0.15).clamp(140.0, 240.0);

        // Alternate the shake: left glass on even seconds, right on odd ones.
        let phase = time as u64;
        let left_active = phase.is_multiple_of(2);
        let tilt_base = 0.20;
        let left_tilt = -tilt_base
            + if left_active {
                (time * 55.0).sin() * 0.035
            } else {
                0.0
            };
        let right_tilt = tilt_base
            + if left_active {
                0.0
            } else {
                (time * 55.0).sin() * 0.035
            };
        let left_jitter = if left_active {
            Vec2::new((time * 62.0).sin() * 2.6, (time * 41.0).cos() * 1.2)
        } else {
            Vec2::ZERO
        };
        let right_jitter = if left_active {
            Vec2::ZERO
        } else {
            Vec2::new((time * 62.0).sin() * 2.6, (time * 41.0).cos() * 1.2)
        };

        let left_center = Pos2::new(center.x - gap, center.y) + left_jitter;
        let right_center = Pos2::new(center.x + gap, center.y) + right_jitter;

        let left_rim = base_point(left_center, glass_h, left_tilt);
        let right_rim = base_point(right_center, glass_h, right_tilt);

        // String between the rims, waving while the app starts.
        let mut points = Vec::with_capacity(65);
        for index in 0..=64 {
            let t = index as f32 / 64.0;
            let envelope = (PI * t).sin();
            let wave = (t * TAU * 1.6 + time * 3.4).sin() * 14.0 * envelope;
            points.push(Pos2::new(
                left_rim.x + (right_rim.x - left_rim.x) * t,
                left_rim.y + (right_rim.y - left_rim.y) * t + wave * with_alpha(1.0),
            ));
        }
        painter.add(Shape::line(points, Stroke::new(2.5, string)));

        draw_glass(
            &painter,
            left_center,
            glass_w,
            glass_h,
            left_tilt,
            white,
            glass_fill,
            highlight,
        );
        draw_glass(
            &painter,
            right_center,
            glass_w,
            glass_h,
            right_tilt,
            white,
            glass_fill,
            highlight,
        );

        painter.text(
            Pos2::new(center.x, center.y + glass_h * 1.9 + 46.0),
            Align2::CENTER_CENTER,
            "Cup-string-Cup",
            FontId::proportional(30.0),
            white,
        );
        let dots = ".".repeat(1 + (time * 2.5) as usize % 3);
        painter.text(
            Pos2::new(center.x, center.y + glass_h * 1.9 + 82.0),
            Align2::CENTER_CENTER,
            format!("запуск{dots}"),
            FontId::proportional(15.0),
            Color32::from_rgba_unmultiplied(
                theme.muted().r(),
                theme.muted().g(),
                theme.muted().b(),
                (255.0 * alpha) as u8,
            ),
        );

        ctx.request_repaint_after(Duration::from_millis(16));
        false
    }
}

fn rotate(vector: Vec2, angle: f32) -> Vec2 {
    Vec2::new(
        vector.x * angle.cos() - vector.y * angle.sin(),
        vector.x * angle.sin() + vector.y * angle.cos(),
    )
}

fn base_point(center: Pos2, height: f32, tilt: f32) -> Pos2 {
    center + rotate(Vec2::new(0.0, height * 0.5), tilt)
}

#[allow(clippy::too_many_arguments)]
fn draw_glass(
    painter: &Painter,
    center: Pos2,
    width: f32,
    height: f32,
    tilt: f32,
    line: Color32,
    fill: Color32,
    highlight: Color32,
) {
    let point = |x: f32, y: f32| center + rotate(Vec2::new(x, y), tilt);
    let outline = vec![
        point(-width * 0.5, -height * 0.5),
        point(width * 0.5, -height * 0.5),
        point(width * 0.36, height * 0.5),
        point(-width * 0.36, height * 0.5),
    ];
    painter.add(Shape::convex_polygon(
        outline,
        fill,
        Stroke::new(2.0, line),
    ));

    // Open rim (ellipse) so the glass reads as empty and open.
    let rim: Vec<Pos2> = (0..=40)
        .map(|index| {
            let angle = TAU * index as f32 / 40.0;
            point(
                angle.cos() * width * 0.5,
                -height * 0.5 + angle.sin() * height * 0.055,
            )
        })
        .collect();
    painter.add(Shape::line(rim, Stroke::new(2.0, line)));

    // Bottom curve and a glass highlight.
    let bottom: Vec<Pos2> = (0..=24)
        .map(|index| {
            let angle = PI * index as f32 / 24.0;
            point(
                angle.cos() * width * 0.36,
                height * 0.5 + angle.sin() * height * 0.035,
            )
        })
        .collect();
    painter.add(Shape::line(bottom, Stroke::new(1.5, line)));

    painter.line_segment(
        [
            point(-width * 0.26, -height * 0.34),
            point(-width * 0.18, height * 0.34),
        ],
        Stroke::new(2.0, highlight),
    );
}
