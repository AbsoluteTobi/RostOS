//! Gemeinsame Bausteine fuer den futuristischen Look:
//! Glas-Panels mit Neon-Rand, Icons, Buttons, Regler, Mauszeiger.

use crate::gfx::{blend, Font, Screen};

pub const BG_GLASS: u32 = 0x0A0E1C;
pub const TEXT: u32 = 0xE8F0FF;
pub const TEXT_DIM: u32 = 0x8A96B4;
pub const DANGER: u32 = 0xFF3B6B;

pub const ACCENTS: [(u32, &str); 6] = [
    (0x00E5FF, "Cyan"),
    (0xFF2E88, "Magenta"),
    (0xF74C00, "Rost"),
    (0x39FF88, "Grün"),
    (0x9D6BFF, "Violett"),
    (0xFFD23F, "Gold"),
];

/// Glas-Panel: Schatten, halbtransparente Flaeche, Lichtkante, Neon-Rand
pub fn glass(s: &mut Screen, x: i32, y: i32, w: i32, h: i32, r: i32, accent: u32, strong: bool) {
    glass_a(s, x, y, w, h, r, accent, strong, 200);
}

/// Milchglas-Panel: weicher Schatten, verschwommener Hintergrund, feine Lichtkante.
/// `strong` = hervorgehoben (aktives Fenster, Menue): Akzent-Leuchtkante oben und leichter Schein.
pub fn glass_a(s: &mut Screen, x: i32, y: i32, w: i32, h: i32, r: i32, accent: u32, strong: bool, alpha: u32) {
    s.soft_shadow(x, y, w, h, r, if strong { 18 } else { 10 }, if strong { 8 } else { 4 }, if strong { 90 } else { 55 });
    // alpha (Einstellung "Fenster-Deckkraft") steuert, wie stark der Farbton das Glas abdeckt
    let ta = (alpha.saturating_sub(40)).clamp(60, 245);
    s.frost(x, y, w, h, r, BG_GLASS, ta);
    // feiner heller Rand + Licht von oben
    s.round_outline(x, y, w, h, r, 0xFFFFFF, if strong { 46 } else { 30 });
    s.round_gradient(x + 1, y + 1, w - 2, (h / 3).min(60), r - 1, 0xFFFFFF, BG_GLASS, 10);
    if strong {
        // Akzentlinie an der Oberkante, zur Seite hin ausgeblendet
        let lw = w - 2 * r;
        for i in 0..lw {
            let d = (i - lw / 2).abs() as u32 * 255 / (lw / 2).max(1) as u32;
            let a = 230u32.saturating_sub(d * 230 / 255);
            s.pixel_a(x + r + i, y, accent, a);
            s.pixel_a(x + r + i, y + 1, accent, a / 4);
        }
        s.round_outline(x - 1, y - 1, w + 2, h + 2, r + 1, accent, 34);
    }
}

/// Farbverlauf-Kachel fuer App-Symbole: (oben, unten) je Symbol
pub fn tile_colors(ic: Icon, accent: u32) -> (u32, u32) {
    match ic {
        Icon::Launcher => (blend(accent, 0xFFFFFF, 60), blend(accent, 0x000000, 120)),
        Icon::Terminal => (0x3A4458, 0x121722),
        Icon::Studio => (0xFF6FB1, 0x8A2BE2),
        Icon::Tasks => (0x4ADE80, 0x0E7A4A),
        Icon::Settings => (0x9AA6BF, 0x46506A),
        Icon::Widgets => (0xA78BFA, 0x5B3FD0),
        Icon::About => (0x60A5FA, 0x1E4FC2),
        Icon::Snake => (0x34D399, 0x065F46),
        Icon::Pong => (0xF472B6, 0x9D174D),
        Icon::Breakout => (0xFBBF24, 0xB45309),
        Icon::Power => (0xFB7185, 0xB4233C),
        Icon::Lock => (0x94A3B8, 0x334155),
        Icon::Memory => (0x2DD4BF, 0x0F766E),
        Icon::Cube => (0x818CF8, 0x3730A3),
        Icon::Folder => (0xFCD34D, 0xD97706),
        Icon::Install => (0x38BDF8, 0x0369A1),
        Icon::Globe => (0x22D3EE, 0x2563EB),
        Icon::Nodes => (0xF97316, 0xBE123C),
    }
}

pub fn hit(mx: i32, my: i32, x: i32, y: i32, w: i32, h: i32) -> bool {
    mx >= x && my >= y && mx < x + w && my < y + h
}

/// Button; gibt true zurueck, wenn die Maus darueber ist
pub fn button(s: &mut Screen, x: i32, y: i32, w: i32, h: i32, label: &str, accent: u32, hover: bool, primary: bool) {
    let r = (h / 2).min(10);
    if primary {
        if hover { s.round_rect_a(x - 2, y - 2, w + 4, h + 4, r + 2, accent, 50); }
        s.round_gradient(x, y, w, h, r, blend(accent, 0xFFFFFF, 50), accent, 255);
    } else {
        s.round_rect_a(x, y, w, h, r, 0xFFFFFF, if hover { 34 } else { 16 });
        s.round_outline(x, y, w, h, r, if hover { accent } else { 0xFFFFFF }, if hover { 200 } else { 40 });
    }
    let tc = if primary { 0x05060A } else { TEXT };
    s.ttext_center(x, y + (h - 16) / 2 - 1, w, label, Font::Small, tc);
}

/// Schieberegler 1..10
pub fn slider(s: &mut Screen, x: i32, y: i32, w: i32, value: u8, accent: u32) {
    s.round_rect_a(x, y + 6, w, 6, 3, 0x2A3350, 255);
    let fw = (w * (value as i32 - 1)) / 9;
    s.round_rect_a(x, y + 6, fw.max(6), 6, 3, accent, 255);
    let kx = x + fw;
    s.circle_a(kx, y + 9, 11, accent, 50);
    s.circle(kx, y + 9, 7, 0xFFFFFF);
    s.circle(kx, y + 9, 4, accent);
}

pub fn slider_value(mx: i32, x: i32, w: i32) -> u8 {
    (1 + ((mx - x) * 9 + w / 2) / w.max(1)).clamp(1, 10) as u8
}

/// Farbfeld
pub fn swatch(s: &mut Screen, x: i32, y: i32, size: i32, c: u32, selected: bool) {
    if selected {
        s.round_outline(x - 3, y - 3, size + 6, size + 6, 6, 0xFFFFFF, 230);
    }
    s.round_rect(x, y, size, size, 4, c);
    s.round_outline(x, y, size, size, 4, 0xFFFFFF, 50);
}

pub fn toggle(s: &mut Screen, x: i32, y: i32, on: bool, accent: u32) {
    s.round_rect_a(x, y, 40, 22, 11, if on { accent } else { 0x2A3350 }, 255);
    let kx = if on { x + 29 } else { x + 11 };
    s.circle(kx, y + 11, 8, 0xFFFFFF);
}

pub fn checkbox(s: &mut Screen, x: i32, y: i32, on: bool, accent: u32) {
    s.round_rect_a(x, y, 18, 18, 4, if on { accent } else { 0x1A2238 }, 255);
    s.round_outline(x, y, 18, 18, 4, accent, 160);
    if on {
        s.line(x + 4, y + 9, x + 7, y + 13, 0x05060A);
        s.line(x + 7, y + 13, x + 14, y + 5, 0x05060A);
        s.line(x + 4, y + 10, x + 7, y + 14, 0x05060A);
        s.line(x + 7, y + 14, x + 14, y + 6, 0x05060A);
    }
}

/// Sechseck (RostOS-Logo)
pub fn hexagon(s: &mut Screen, cx: i32, cy: i32, r: i32, c: u32, a: u32) {
    let mut prev = (0, 0);
    for v in 0..=6 {
        let ang = (v as f32 * 60.0 - 90.0).to_radians();
        let p = (cx + (libm::cosf(ang) * r as f32) as i32, cy + (libm::sinf(ang) * r as f32) as i32);
        if v > 0 {
            s.line_a(prev.0, prev.1, p.0, p.1, c, a);
        }
        prev = p;
    }
}

pub fn logo(s: &mut Screen, cx: i32, cy: i32, r: i32, accent: u32) {
    hexagon(s, cx, cy, r + 2, accent, 70);
    hexagon(s, cx, cy, r, accent, 255);
    hexagon(s, cx, cy, r - 1, accent, 160);
    let size: u16 = if r >= 20 { 26 } else { (r as u16 * 5 / 4).max(10) };
    let tw = crate::font::width("R", size, true);
    let (asc, _) = crate::font::line_metrics(size);
    crate::font::draw(s, cx - tw / 2, cy - asc * 3 / 5 - 1, "R", size, true, accent);
}

#[derive(Clone, Copy, PartialEq)]
pub enum Icon {
    Launcher,
    Terminal,
    Studio,
    Tasks,
    Settings,
    Widgets,
    About,
    Snake,
    Pong,
    Breakout,
    Power,
    Lock,
    Memory,
    Cube,
    Folder,
    Install,
    Globe,
    Nodes,
}

/// Icon in einer runden Kachel (size x size)
pub fn icon(s: &mut Screen, ic: Icon, x: i32, y: i32, size: i32, accent: u32, hover: bool) {
    let (c1, c2) = tile_colors(ic, accent);
    let r = size * 2 / 9 + 1;
    if hover { s.round_rect_a(x - 3, y - 3, size + 6, size + 6, r + 3, c1, 60); }
    s.round_gradient(x, y, size, size, r, c1, c2, 255);
    // Glanz oben + feiner Rand
    s.round_gradient(x + 1, y + 1, size - 2, size / 2, r - 1, 0xFFFFFF, c1, 40);
    s.round_outline(x, y, size, size, r, 0xFFFFFF, if hover { 90 } else { 45 });
    let tile = blend(c1, c2, 128);
    // Symbole in Weiss auf der farbigen Kachel
    let accent = 0xFFFFFF;
    let cx = x + size / 2;
    let cy = y + size / 2;
    let u = size / 10;
    match ic {
        Icon::Launcher => logo(s, cx, cy, size / 3, accent),
        Icon::Terminal => {
            s.line(cx - 3 * u, cy - 2 * u, cx - u, cy, accent);
            s.line(cx - 3 * u, cy + 2 * u, cx - u, cy, accent);
            s.line(cx - 3 * u, cy - 2 * u + 1, cx - u, cy + 1, accent);
            s.line(cx - 3 * u, cy + 2 * u + 1, cx - u, cy + 1, accent);
            s.rect(cx, cy + 2 * u, 3 * u, 2, TEXT);
        }
        Icon::Studio => {
            s.circle_a(cx - u, cy - u, 2 * u, 0xFF2E88, 220);
            s.circle_a(cx + u + 1, cy - u, 2 * u, 0x00E5FF, 200);
            s.circle_a(cx, cy + u + 1, 2 * u, 0xFFD23F, 190);
        }
        Icon::Tasks => {
            for i in 0..4 {
                let hgt = [3, 6, 4, 7][i as usize] * u / 2;
                s.rect(cx - 3 * u + i * 2 * u, cy + 3 * u - hgt, u + 1, hgt, accent);
            }
        }
        Icon::Settings => {
            for i in 0..8 {
                let ang = (i as f32 * 45.0).to_radians();
                let px = cx + (libm::cosf(ang) * 3.0 * u as f32) as i32;
                let py = cy + (libm::sinf(ang) * 3.0 * u as f32) as i32;
                s.circle(px, py, u.max(2) - 1, accent);
            }
            s.circle(cx, cy, 3 * u - 1, accent);
            s.circle(cx, cy, u + 1, tile);
        }
        Icon::Widgets => {
            s.round_rect(cx - 3 * u, cy - 3 * u, 2 * u + 2, 2 * u + 2, 2, accent);
            s.round_rect(cx + u - 2, cy - 3 * u, 2 * u + 2, 2 * u + 2, 2, accent);
            s.round_rect(cx - 3 * u, cy + u - 2, 2 * u + 2, 2 * u + 2, 2, accent);
            s.rect(cx + 2 * u - 1, cy + u - 2, 2, 2 * u + 2, TEXT);
            s.rect(cx + u - 2, cy + 2 * u - 1, 2 * u + 2, 2, TEXT);
        }
        Icon::About => {
            s.ring(cx, cy, 3 * u, accent, 255);
            s.rect(cx - 1, cy - u / 2, 3, 2 * u, TEXT);
            s.rect(cx - 1, cy - 2 * u, 3, 3, TEXT);
        }
        Icon::Snake => {
            for i in 0..4 {
                s.rect(cx - 3 * u + i * (u + 2), cy, u + 1, u + 1, 0x39FF88);
            }
            s.rect(cx + 2 * u, cy - u - 2, u + 1, u + 1, 0x39FF88);
            s.circle(cx + 2 * u, cy - 3 * u, u / 2 + 1, DANGER);
        }
        Icon::Pong => {
            s.rect(cx - 3 * u, cy - 2 * u, u, 4 * u, accent);
            s.rect(cx + 2 * u, cy - u, u, 4 * u, TEXT);
            s.rect(cx - 1, cy - 1, u, u, TEXT);
        }
        Icon::Breakout => {
            let cols = [0xFF4040, 0xFFD21A, 0x3FA7FF];
            for r in 0..3 {
                for c in 0..3 {
                    s.rect(cx - 3 * u + c * 2 * u, cy - 3 * u + r * u + r, 2 * u - 2, u - 1, cols[r as usize]);
                }
            }
            s.rect(cx - 2 * u, cy + 3 * u, 4 * u, 2, TEXT);
            s.circle(cx + u, cy + u, u / 2 + 1, TEXT);
        }
        Icon::Nodes => {
            // zwei Nodes mit geschwungener Leitung
            let a = if hover { 255 } else { 210 };
            s.round_rect_a(cx - 5 * u, cy - 4 * u, 4 * u, 3 * u, u / 2 + 1, accent, a);
            s.round_rect_a(cx + u, cy + u, 4 * u, 3 * u, u / 2 + 1, accent, a);
            let (x0, y0, x1, y1) = (cx - u, cy - 5 * u / 2, cx + u, cy + 5 * u / 2);
            let mut prev = (x0, y0);
            for k in 1..=12 {
                let t = k as f32 / 12.0;
                let x = x0 as f32 + (x1 - x0) as f32 * t;
                let y = y0 as f32 + (y1 - y0) as f32 * (3.0 * t * t - 2.0 * t * t * t);
                s.line_a(prev.0, prev.1, x as i32, y as i32, accent, 255);
                prev = (x as i32, y as i32);
            }
        }
        Icon::Globe => {
            // Weltkugel: Kreis, Aequator, Laengengrad-Ellipse
            let r = 4 * u;
            s.circle_a(cx, cy, r, accent, if hover { 110 } else { 60 });
            for k in 0..64 {
                let a = k as f32 * core::f32::consts::TAU / 64.0;
                let (sn, cs) = (libm::sinf(a), libm::cosf(a));
                s.pixel_a(cx + (cs * r as f32) as i32, cy + (sn * r as f32) as i32, accent, 255);
                s.pixel_a(cx + (cs * r as f32 * 0.45) as i32, cy + (sn * r as f32) as i32, accent, 220);
            }
            s.rect_a(cx - r, cy, 2 * r, 1, accent, 220);
            s.rect_a(cx - r + u, cy - 2 * u, 2 * r - 2 * u, 1, accent, 150);
            s.rect_a(cx - r + u, cy + 2 * u, 2 * r - 2 * u, 1, accent, 150);
            s.rect_a(cx, cy - r, 1, 2 * r, accent, 200);
        }
        Icon::Install => {
            // Pfeil nach unten auf eine Platte
            let x0 = cx - 4 * u;
            s.round_rect_a(x0, cy + u, 8 * u, 3 * u, u / 2 + 1, accent, if hover { 120 } else { 70 });
            s.round_outline(x0, cy + u, 8 * u, 3 * u, u / 2 + 1, accent, 255);
            s.rect_a(cx - u / 2, cy - 4 * u, u.max(2), 4 * u, accent, 255);
            for i in 0..(2 * u) {
                s.rect_a(cx - 2 * u + i, cy - 2 * u + i, 4 * u - 2 * i, 1, accent, 255);
            }
        }
        Icon::Folder => {
            let x0 = cx - 4 * u;
            let y0 = cy - 3 * u;
            s.round_rect_a(x0, y0, 3 * u, 2 * u, u / 2 + 1, accent, 200);
            s.round_rect_a(x0, y0 + u, 8 * u, 6 * u, u / 2 + 1, accent, if hover { 120 } else { 70 });
            s.round_outline(x0, y0 + u, 8 * u, 6 * u, u / 2 + 1, accent, 255);
            s.rect_a(x0 + u, y0 + 3 * u, 6 * u, 1, accent, 160);
        }
        Icon::Cube => {
            let d = 3 * u;
            let o = u + 1;
            let fr = [(cx - d, cy - d + o), (cx + d - o, cy - d + o), (cx + d - o, cy + d), (cx - d, cy + d)];
            let bk = [(cx - d + o, cy - d), (cx + d, cy - d), (cx + d, cy + d - o), (cx - d + o, cy + d - o)];
            for i in 0..4 {
                let j = (i + 1) % 4;
                s.line(fr[i].0, fr[i].1, fr[j].0, fr[j].1, accent);
                s.line_a(bk[i].0, bk[i].1, bk[j].0, bk[j].1, accent, 150);
                s.line_a(fr[i].0, fr[i].1, bk[i].0, bk[i].1, accent, 150);
            }
        }
        Icon::Memory => {
            s.round_rect(cx - 3 * u, cy - 3 * u, 6 * u, 6 * u, 3, accent);
            s.round_rect(cx - 2 * u, cy - 2 * u, 4 * u, 4 * u, 2, tile);
            s.rect(cx - u, cy - u, 2 * u, 2 * u, TEXT);
            for i in 0..3 {
                let o = -2 * u + i * 2 * u;
                s.rect(cx + o, cy - 4 * u, 2, u, accent);
                s.rect(cx + o, cy + 3 * u, 2, u, accent);
                s.rect(cx - 4 * u, cy + o, u, 2, accent);
                s.rect(cx + 3 * u, cy + o, u, 2, accent);
            }
        }
        Icon::Lock => {
            // Vorhaengeschloss
            s.round_rect(cx - 3 * u, cy - u / 2, 6 * u, 4 * u + u / 2, u / 2 + 1, accent);
            s.ring(cx, cy - u, 2 * u, accent, 255);
            s.rect(cx - 2 * u + 2, cy - u, 4 * u - 4, u / 2 + 1, tile);
            s.rect(cx - 1, cy + u, 3, u + 1, tile);
        }
        Icon::Power => {
            s.ring(cx, cy + 1, 3 * u, DANGER, 255);
            s.rect(cx - 3 * u / 2, cy - 4 * u, 3 * u, 3 * u, tile);
            s.rect(cx - 1, cy - 4 * u, 3, 3 * u + 1, DANGER);
        }
    }
}

/// Mauszeiger: weisser Pfeil mit dunklem Rand, weichem Schatten und feinem Akzent-Schein
pub fn cursor(s: &mut Screen, x: i32, y: i32, accent: u32) {
    const ART: [&str; 19] = [
        "X",
        "XX",
        "X.X",
        "X..X",
        "X...X",
        "X....X",
        "X.....X",
        "X......X",
        "X.......X",
        "X........X",
        "X.........X",
        "X..........X",
        "X......XXXXXX",
        "X...X..X",
        "X..XX..X",
        "X.X  X..X",
        "XX   X..X",
        "      X..X",
        "       XX",
    ];
    // Schatten
    for (ry, row) in ART.iter().enumerate() {
        for (rx, ch) in row.bytes().enumerate() {
            if ch != b' ' { s.pixel_a(x + rx as i32 + 2, y + ry as i32 + 3, 0x000000, 60); }
        }
    }
    for (ry, row) in ART.iter().enumerate() {
        for (rx, ch) in row.bytes().enumerate() {
            let c = match ch {
                b'X' => 0x0A0E1C,
                b'.' => if ry > 9 && rx > 2 { blend(0xFFFFFF, accent, 70) } else { 0xFFFFFF },
                _ => continue,
            };
            s.pixel(x + rx as i32, y + ry as i32, c);
        }
    }
}
