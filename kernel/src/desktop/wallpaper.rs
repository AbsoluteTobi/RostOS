//! Animierte Wallpapers aus bis zu 4 Ebenen.
//! Jede Ebene ist ein Effekt mit zwei Farben, Tempo und Dichte.
//! Alle Effekte sind reine Funktionen der Zeit -> beliebig skalierbar
//! (Vollbild oder kleine Vorschau) und ohne gespeicherten Zustand.

extern crate alloc;

use crate::gfx::{blend, Screen};
use alloc::string::String;
use libm::{cosf, sinf, sqrtf};

#[derive(Clone, Copy, PartialEq)]
pub enum Fx {
    Gradient,
    Plasma,
    Aurora,
    Stars,
    Grid,
    Sun,
    Particles,
    Waves,
    Rain,
    Rings,
    Hex,
}

pub const ALL_FX: [Fx; 11] = [
    Fx::Gradient, Fx::Plasma, Fx::Aurora, Fx::Stars, Fx::Grid, Fx::Sun,
    Fx::Particles, Fx::Waves, Fx::Rain, Fx::Rings, Fx::Hex,
];

impl Fx {
    pub fn name(self) -> &'static str {
        match self {
            Fx::Gradient => "Farbverlauf",
            Fx::Plasma => "Plasma",
            Fx::Aurora => "Polarlicht",
            Fx::Stars => "Sterne",
            Fx::Grid => "Neon-Gitter",
            Fx::Sun => "Retro-Sonne",
            Fx::Particles => "Netzwerk",
            Fx::Waves => "Wellen",
            Fx::Rain => "Datenregen",
            Fx::Rings => "Pulsringe",
            Fx::Hex => "Hexagone",
        }
    }
    pub fn index(self) -> usize {
        ALL_FX.iter().position(|&f| f == self).unwrap_or(0)
    }
}

#[derive(Clone, Copy)]
pub struct Layer {
    pub fx: Fx,
    pub c1: u32,
    pub c2: u32,
    pub speed: u8,   // 1..10
    pub density: u8, // 1..10
    pub on: bool,
}

impl Layer {
    pub const fn new(fx: Fx, c1: u32, c2: u32, speed: u8, density: u8) -> Self {
        Layer { fx, c1, c2, speed, density, on: true }
    }
    pub const fn off() -> Self {
        Layer { fx: Fx::Stars, c1: 0xFFFFFF, c2: 0x00E5FF, speed: 5, density: 5, on: false }
    }
}

#[derive(Clone)]
pub struct Wallpaper {
    pub name: String,
    pub layers: [Layer; 4],
    pub custom: bool,
}

pub fn presets() -> alloc::vec::Vec<Wallpaper> {
    let wp = |name: &str, layers: [Layer; 4]| Wallpaper { name: String::from(name), layers, custom: false };
    alloc::vec![
        wp("Neon Horizon", [
            Layer::new(Fx::Gradient, 0x07001A, 0x3A0B4A, 3, 5),
            Layer::new(Fx::Stars, 0xFFFFFF, 0x9AD8FF, 2, 4),
            Layer::new(Fx::Sun, 0xFFD23F, 0xFF2E88, 4, 5),
            Layer::new(Fx::Grid, 0x00E5FF, 0xFF2E88, 5, 5),
        ]),
        wp("Polarlicht", [
            Layer::new(Fx::Gradient, 0x020814, 0x0A1F2E, 2, 5),
            Layer::new(Fx::Stars, 0xFFFFFF, 0xB0FFE0, 2, 6),
            Layer::new(Fx::Aurora, 0x00FFA3, 0x00B3FF, 4, 5),
            Layer::off(),
        ]),
        wp("Plasma Core", [
            Layer::new(Fx::Plasma, 0x0B0033, 0xC000FF, 4, 5),
            Layer::new(Fx::Rings, 0x00E5FF, 0xFF2E88, 3, 4),
            Layer::off(),
            Layer::off(),
        ]),
        wp("Datenstrom", [
            Layer::new(Fx::Gradient, 0x000000, 0x001A0D, 2, 5),
            Layer::new(Fx::Rain, 0x00FF66, 0xCCFFDD, 5, 6),
            Layer::off(),
            Layer::off(),
        ]),
        wp("Synapsen", [
            Layer::new(Fx::Gradient, 0x020617, 0x0B1A3A, 2, 5),
            Layer::new(Fx::Hex, 0x4F8BFF, 0x00E5FF, 3, 4),
            Layer::new(Fx::Particles, 0x00E5FF, 0x4F8BFF, 3, 6),
            Layer::off(),
        ]),
        wp("Tiefsee", [
            Layer::new(Fx::Gradient, 0x001028, 0x00040C, 2, 5),
            Layer::new(Fx::Particles, 0x66CCFF, 0x2255AA, 2, 3),
            Layer::new(Fx::Waves, 0x00C8FF, 0x7B5CFF, 4, 6),
            Layer::off(),
        ]),
    ]
}

/// Pseudo-Zufall 0..1 aus Index (immer gleich fuer gleichen Index)
fn h(i: u32, salt: u32) -> f32 {
    let mut x = i.wrapping_mul(0x9E37_79B9) ^ salt.wrapping_mul(0x85EB_CA6B);
    x ^= x >> 15;
    x = x.wrapping_mul(0x2C1B_3C6D);
    x ^= x >> 12;
    x = x.wrapping_mul(0x297A_2D39);
    x ^= x >> 15;
    (x & 0xFFFF) as f32 / 65535.0
}

fn fract(x: f32) -> f32 {
    x - libm::floorf(x)
}

/// Wallpaper in den Bereich (x, y, w, h) zeichnen; t = Sekunden
pub fn render(s: &mut Screen, wp: &Wallpaper, x: i32, y: i32, w: i32, hh: i32, t: f32) {
    s.set_view(x, y, w, hh);
    // Grundfarbe, falls keine deckende Ebene aktiv ist
    s.rect(0, 0, w, hh, 0x05060A);
    for l in wp.layers.iter() {
        if l.on {
            layer(s, l, w, hh, t);
        }
    }
    s.reset_view();
}

fn layer(s: &mut Screen, l: &Layer, w: i32, hh: i32, t: f32) {
    let sp = l.speed.max(1) as f32 / 5.0;
    let dens = l.density.max(1) as f32 / 5.0;
    let wf = w as f32;
    let hf = hh as f32;
    let k = wf / 800.0; // Skalierung fuer Vorschaubilder
    let tt = t * sp;
    match l.fx {
        Fx::Gradient => {
            let shift = sinf(tt * 0.3) * 0.12;
            for yy in 0..hh {
                let f = (yy as f32 / hf + shift).clamp(0.0, 1.0);
                s.rect(0, yy, w, 1, blend(l.c1, l.c2, (f * 256.0) as u32));
            }
        }
        Fx::Plasma => {
            let cell = ((8.0 * k) as i32).max(3);
            let mut yy = 0;
            while yy < hh {
                let mut xx = 0;
                while xx < w {
                    let u = xx as f32 / k;
                    let v = yy as f32 / k;
                    let dx = u - 400.0 + sinf(tt * 0.4) * 150.0;
                    let dy = v - 300.0 + cosf(tt * 0.3) * 100.0;
                    let val = sinf(u * 0.012 * dens + tt)
                        + sinf(v * 0.015 * dens - tt * 1.3)
                        + sinf((u + v) * 0.008 * dens + tt * 0.7)
                        + sinf(sqrtf(dx * dx + dy * dy) * 0.02 * dens - tt);
                    let f = (val + 4.0) / 8.0;
                    let glow = (f * f * 256.0) as u32;
                    s.rect(xx, yy, cell, cell, blend(l.c1, l.c2, glow));
                    xx += cell;
                }
                yy += cell;
            }
        }
        Fx::Aurora => {
            let step = ((3.0 * k) as i32).max(1);
            for r in 0..3 {
                let rc = blend(l.c1, l.c2, r * 110);
                let mut xx = 0;
                while xx < w {
                    let u = xx as f32 / k;
                    let base = hf * (0.30 + 0.09 * r as f32);
                    let cy = base
                        + sinf(u * 0.006 + tt * 0.5 + r as f32 * 1.7) * hf * 0.10
                        + sinf(u * 0.017 - tt * 0.35) * hf * 0.04;
                    let thick = hf * (0.16 + 0.05 * dens) * (0.75 + 0.25 * sinf(u * 0.01 + tt + r as f32));
                    let bands = 10;
                    for b in 0..bands {
                        let f = (b + 1) as f32 / bands as f32;
                        let a = (f * f * 95.0) as u32;
                        let y0 = cy - thick + thick * b as f32 / bands as f32;
                        s.rect_a(xx, y0 as i32, step, (thick / bands as f32) as i32 + 1, rc, a);
                    }
                    // heller Saum unten
                    s.rect_a(xx, cy as i32, step, ((2.0 * k) as i32).max(1), 0xFFFFFF, 60);
                    xx += step;
                }
            }
        }
        Fx::Stars => {
            let n = (90.0 * dens * k * k).max(12.0) as u32;
            for i in 0..n {
                let depth = 0.3 + h(i, 3) * 0.7;
                let px = fract(h(i, 1) + tt * 0.004 * depth) * wf;
                let py = h(i, 2) * hf;
                let tw = 0.5 + 0.5 * sinf(t * (1.0 + h(i, 4) * 3.0) + i as f32);
                let c = if h(i, 5) > 0.8 { l.c2 } else { l.c1 };
                let a = (tw * 220.0 * depth) as u32;
                let size = if depth > 0.85 && k > 0.5 { 2 } else { 1 };
                s.rect_a(px as i32, py as i32, size, size, c, a);
            }
        }
        Fx::Grid => {
            let horizon = hf * 0.58;
            let lines = (10.0 + 8.0 * dens) as i32;
            let phase = fract(tt * 0.35);
            // Boden abdunkeln
            s.rect_a(0, horizon as i32, w, hh - horizon as i32, 0x000000, 90);
            for i in 0..lines {
                let p = (i as f32 + phase) / lines as f32;
                let yy = horizon + (hf - horizon) * p * p;
                let a = (40.0 + p * 200.0) as u32;
                s.rect_a(0, yy as i32, w, 1, l.c1, a);
                s.rect_a(0, yy as i32 + 1, w, 1, l.c1, a / 3);
            }
            let cols = (8.0 + 6.0 * dens) as i32;
            for j in -cols..=cols {
                let xb = wf / 2.0 + j as f32 * wf * 1.6 / cols as f32;
                let xt = wf / 2.0 + j as f32 * wf * 0.06 / cols as f32 * 4.0;
                s.line_a(xt as i32, horizon as i32, xb as i32, hh, l.c1, 150);
            }
            // Horizont-Glow
            for g in 0..6 {
                s.rect_a(0, horizon as i32 - g, w, 1, l.c2, 120 - g as u32 * 20);
            }
        }
        Fx::Sun => {
            let horizon = hf * 0.58;
            let r = hf * (0.16 + 0.03 * dens);
            let cx = wf / 2.0;
            let cy = horizon - r * 0.35;
            // Glow
            s.circle_a(cx as i32, cy as i32, (r * 1.35) as i32, l.c2, 28);
            s.circle_a(cx as i32, cy as i32, (r * 1.15) as i32, l.c2, 36);
            let ri = r as i32;
            for dy in -ri..=ri {
                let yy = cy + dy as f32;
                if yy >= horizon { break; }
                let f = (dy + ri) as f32 / (2.0 * r);
                // Streifen, die nach unten wandern und breiter werden
                if dy as f32 > -r * 0.25 {
                    let period = r * 0.2;
                    let gap = period * ((dy as f32 / r) + 0.25) * 0.75;
                    let pos = fract((dy as f32 - tt * 8.0 * k) / period) * period;
                    if pos < gap { continue; }
                }
                let hw = sqrtf(r * r - (dy * dy) as f32);
                s.rect((cx - hw) as i32, yy as i32, (hw * 2.0) as i32, 1, blend(l.c1, l.c2, (f * 256.0) as u32));
            }
        }
        Fx::Particles => {
            let n = (14.0 + 10.0 * dens) as u32;
            let maxd = 140.0 * k;
            let mut pts = [(0.0f32, 0.0f32); 64];
            let n = n.min(64) as usize;
            for i in 0..n {
                let vx = (h(i as u32, 7) - 0.5) * 0.06;
                let vy = (h(i as u32, 8) - 0.5) * 0.06;
                pts[i] = (
                    fract(h(i as u32, 9) + vx * tt) * wf,
                    fract(h(i as u32, 10) + vy * tt) * hf,
                );
            }
            for i in 0..n {
                for j in i + 1..n {
                    let dx = pts[i].0 - pts[j].0;
                    let dy = pts[i].1 - pts[j].1;
                    let d2 = dx * dx + dy * dy;
                    if d2 < maxd * maxd {
                        let a = ((1.0 - sqrtf(d2) / maxd) * 130.0) as u32;
                        s.line_a(pts[i].0 as i32, pts[i].1 as i32, pts[j].0 as i32, pts[j].1 as i32, l.c2, a);
                    }
                }
            }
            for i in 0..n {
                let r = ((2.5 * k) as i32).max(1);
                s.circle_a(pts[i].0 as i32, pts[i].1 as i32, r + 2, l.c1, 50);
                s.circle(pts[i].0 as i32, pts[i].1 as i32, r, l.c1);
            }
        }
        Fx::Waves => {
            let n = (2.0 + 2.0 * dens) as i32;
            for wv in 0..n {
                let c = blend(l.c1, l.c2, (wv * 256 / n.max(1)) as u32);
                let base = hf * (0.55 + 0.35 * wv as f32 / n as f32);
                let amp = hf * (0.03 + 0.02 * (wv % 3) as f32);
                let step = ((8.0 * k) as i32).max(2);
                let mut px = 0;
                let mut py = base as i32;
                let mut xx = 0;
                while xx <= w + step {
                    let u = xx as f32 / k;
                    let yy = base + sinf(u * 0.008 + tt * (0.8 + wv as f32 * 0.15) + wv as f32) * amp
                        + sinf(u * 0.021 - tt * 0.6) * amp * 0.4;
                    if xx > 0 {
                        s.line_a(px, py, xx, yy as i32, c, 200);
                        s.line_a(px, py + 1, xx, yy as i32 + 1, c, 90);
                        s.line_a(px, py - 2, xx, yy as i32 - 2, c, 40);
                    }
                    px = xx;
                    py = yy as i32;
                    xx += step;
                }
            }
        }
        Fx::Rain => {
            let cw = ((14.0 / dens.max(0.4)) * k).max(5.0);
            let cols = (wf / cw) as u32 + 1;
            let ch = cw;
            let trail = 14;
            const GLYPHS: &[u8] = b"01ABCDEF<>/\\|=+*#%$RUST";
            for c in 0..cols {
                let speed = 0.25 + h(c, 11) * 0.6;
                let total = hf + trail as f32 * ch;
                let head = fract(h(c, 12) + tt * speed * 0.25) * total;
                for i in 0..trail {
                    let yy = head - i as f32 * ch;
                    if yy < -ch || yy > hf { continue; }
                    let f = 1.0 - i as f32 / trail as f32;
                    let col = if i == 0 { l.c2 } else { l.c1 };
                    let a = (f * f * 230.0) as u32;
                    if k > 0.6 {
                        let gi = (h(c * 31 + i as u32, (t * 4.0) as u32 / 3) * GLYPHS.len() as f32) as usize % GLYPHS.len();
                        // Zeichen mit Transparenz
                        let glyph = font8x8::legacy::BASIC_LEGACY[GLYPHS[gi] as usize];
                        for (ry, bits) in glyph.iter().enumerate() {
                            for bx in 0..8 {
                                if bits & (1 << bx) != 0 {
                                    s.pixel_a((c as f32 * cw) as i32 + bx, yy as i32 + ry as i32, col, a);
                                }
                            }
                        }
                    } else {
                        s.rect_a((c as f32 * cw) as i32, yy as i32, (cw * 0.6) as i32, (ch * 0.7) as i32, col, a);
                    }
                }
            }
        }
        Fx::Rings => {
            let n = (3.0 + 3.0 * dens) as i32;
            let maxr = sqrtf(wf * wf + hf * hf) * 0.55;
            for i in 0..n {
                let p = fract(tt * 0.12 + i as f32 / n as f32);
                let r = p * maxr;
                let a = ((1.0 - p) * 170.0) as u32;
                let c = blend(l.c1, l.c2, (p * 256.0) as u32);
                s.ring((wf / 2.0) as i32, (hf / 2.0) as i32, r as i32, c, a);
                s.ring((wf / 2.0) as i32, (hf / 2.0) as i32, r as i32 + 1, c, a / 2);
            }
        }
        Fx::Hex => {
            let size = 46.0 * k / dens.max(0.4);
            let hstep = size * 1.732;
            let rows = (hf / (size * 1.5)) as i32 + 2;
            let cols = (wf / hstep) as i32 + 2;
            for ry in 0..rows {
                for cx in 0..cols {
                    let ox = if ry % 2 == 1 { hstep / 2.0 } else { 0.0 };
                    let px = cx as f32 * hstep + ox;
                    let py = ry as f32 * size * 1.5;
                    let id = (ry * 131 + cx) as u32;
                    let pulse = 0.5 + 0.5 * sinf(tt * 1.2 + h(id, 13) * 6.28 + px * 0.004 / k);
                    let a = (20.0 + pulse * pulse * 120.0) as u32;
                    let c = if h(id, 14) > 0.85 { l.c2 } else { l.c1 };
                    let mut prev = (0, 0);
                    for v in 0..=6 {
                        let ang = (v as f32 * 60.0 + 30.0).to_radians();
                        let vx = (px + cosf(ang) * size * 0.92) as i32;
                        let vy = (py + sinf(ang) * size * 0.92) as i32;
                        if v > 0 {
                            s.line_a(prev.0, prev.1, vx, vy, c, a);
                        }
                        prev = (vx, vy);
                    }
                }
            }
        }
    }
}
