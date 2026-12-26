//! Proportionalschrift mit Kantenglaettung (Inter, SIL Open Font License).
//! Glyphen werden mit fontdue gerastert und pro Groesse zwischengespeichert.

extern crate alloc;

use crate::gfx::Screen;
use alloc::collections::BTreeMap;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};

static REGULAR: &[u8] = include_bytes!("../../fonts/Inter-Regular.otf");
static BOLD: &[u8] = include_bytes!("../../fonts/Inter-Bold.otf");

struct Glyph {
    w: i32,
    h: i32,
    xmin: i32,
    ymin: i32,
    adv: f32,
    cov: Vec<u8>,
}

struct Fonts {
    reg: fontdue::Font,
    bold: fontdue::Font,
    cache: BTreeMap<(u32, u16, bool), Glyph>,
}

static LOCK: AtomicBool = AtomicBool::new(false);
static mut FONTS: Option<Fonts> = None;

fn with<R>(f: impl FnOnce(&mut Fonts) -> R) -> R {
    while LOCK.compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed).is_err() {
        crate::sched::yield_now();
    }
    let fonts = unsafe { &mut *core::ptr::addr_of_mut!(FONTS) };
    if fonts.is_none() {
        let settings = fontdue::FontSettings { scale: 40.0, ..fontdue::FontSettings::default() };
        *fonts = Some(Fonts {
            reg: fontdue::Font::from_bytes(REGULAR, settings).expect("Schrift"),
            bold: fontdue::Font::from_bytes(BOLD, settings).expect("Schrift"),
            cache: BTreeMap::new(),
        });
    }
    let r = f(fonts.as_mut().unwrap());
    LOCK.store(false, Ordering::Release);
    r
}

impl Fonts {
    fn glyph(&mut self, c: char, size: u16, bold: bool) -> &Glyph {
        let key = (c as u32, size, bold);
        if !self.cache.contains_key(&key) {
            // nicht zu viel Speicher: bei Bedarf Cache leeren
            if self.cache.len() > 6000 { self.cache.clear(); }
            let font = if bold { &self.bold } else { &self.reg };
            let c2 = if font.lookup_glyph_index(c) == 0 && c != ' ' { '?' } else { c };
            let (m, cov) = font.rasterize(c2, size as f32);
            self.cache.insert(key, Glyph {
                w: m.width as i32, h: m.height as i32, xmin: m.xmin, ymin: m.ymin, adv: m.advance_width, cov,
            });
        }
        self.cache.get(&key).unwrap()
    }
}

/// Zeilenmasse fuer eine Schriftgroesse: (Oberlaenge, Gesamthoehe)
pub fn line_metrics(size: u16) -> (i32, i32) {
    with(|f| match f.reg.horizontal_line_metrics(size as f32) {
        Some(m) => (libm::ceilf(m.ascent) as i32, libm::ceilf(m.ascent - m.descent + m.line_gap) as i32),
        None => ((size as i32 * 4) / 5, size as i32 * 6 / 5),
    })
}

/// Breite eines Textes in Pixeln
pub fn width(s: &str, size: u16, bold: bool) -> i32 {
    with(|f| {
        let mut w = 0.0f32;
        for c in s.chars() { w += f.glyph(c, size, bold).adv; }
        libm::ceilf(w) as i32
    })
}

/// Breite eines Textes in Pixeln, ungerundet (fuer genaues Setzen)
pub fn width_f(s: &str, size: u16, bold: bool) -> f32 {
    with(|f| {
        let mut w = 0.0f32;
        for c in s.chars() { w += f.glyph(c, size, bold).adv; }
        w
    })
}

/// Breite jedes Zeichens (fuer Zeilenumbruch und Schreibmarke)
pub fn advances(s: &str, size: u16, bold: bool) -> Vec<f32> {
    with(|f| s.chars().map(|c| f.glyph(c, size, bold).adv).collect())
}

/// Text zeichnen; (x, y) = linke obere Ecke der Zeile
pub fn draw(s: &mut Screen, x: i32, y: i32, text: &str, size: u16, bold: bool, color: u32) -> i32 {
    let (asc, _) = line_metrics(size);
    let base = y + asc;
    with(|f| {
        let mut pen = x as f32;
        for c in text.chars() {
            let g = f.glyph(c, size, bold);
            if g.w > 0 && g.h > 0 {
                let gx = libm::roundf(pen) as i32 + g.xmin;
                let gy = base - g.h - g.ymin;
                s.mask(gx, gy, g.w, g.h, &g.cov, color);
            }
            pen += g.adv;
        }
        libm::ceilf(pen - x as f32) as i32
    })
}

/// Text mit Deckkraft a (0..255) zeichnen
pub fn draw_a(s: &mut Screen, x: i32, y: i32, text: &str, size: u16, bold: bool, color: u32, a: u32) -> i32 {
    let (asc, _) = line_metrics(size);
    let base = y + asc;
    with(|f| {
        let mut pen = x as f32;
        for c in text.chars() {
            let g = f.glyph(c, size, bold);
            if g.w > 0 && g.h > 0 {
                let gx = libm::roundf(pen) as i32 + g.xmin;
                let gy = base - g.h - g.ymin;
                let cov: Vec<u8> = g.cov.iter().map(|&v| ((v as u32 * a) / 255) as u8).collect();
                s.mask(gx, gy, g.w, g.h, &cov, color);
            }
            pen += g.adv;
        }
        libm::ceilf(pen - x as f32) as i32
    })
}
