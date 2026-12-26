pub mod breakout;
pub mod demo3d;
pub mod pong;
pub mod snake;

use crate::gfx::Screen;

/// Abgedunkeltes Overlay mit Titel und Hinweis
pub fn overlay(s: &mut Screen, title: &str, color: u32, hint: &str) {
    s.dim();
    let cy = s.h / 2;
    s.text_center(cy - 50, title, 6, color);
    s.text_center(cy + 30, hint, 2, 0xE0E0E0);
}

pub fn absf(x: f32) -> f32 {
    if x < 0.0 { -x } else { x }
}

pub fn clampf(x: f32, lo: f32, hi: f32) -> f32 {
    if x < lo { lo } else if x > hi { hi } else { x }
}
