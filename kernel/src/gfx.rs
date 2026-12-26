//! Grafik: Double Buffering, Zeichenbereiche (fuer Fenster), Transparenz,
//! abgerundete Formen, Linien, Bitmap- und geglaettete Schrift.

extern crate alloc;
use crate::BootInfo;
use core::fmt;
use font8x8::legacy::BASIC_LEGACY;
use noto_sans_mono_bitmap::{get_raster, get_raster_width, FontWeight, RasterHeight};

use core::sync::atomic::{AtomicU32, Ordering as AO};

/// Gewuenschte Skalierung: 0 = automatisch (200 % ab 3000 Pixel Breite), sonst 1 oder 2
static SCALE_WANT: AtomicU32 = AtomicU32::new(0);
/// Tatsaechlich benutzte Skalierung (wird beim Anlegen des Bildschirms festgelegt)
static SCALE_ACTIVE: AtomicU32 = AtomicU32::new(1);

pub fn set_scale_wanted(s: u32) { SCALE_WANT.store(s.min(2), AO::Relaxed); }
pub fn scale_wanted() -> u32 { SCALE_WANT.load(AO::Relaxed) }
pub fn scale_active() -> u32 { SCALE_ACTIVE.load(AO::Relaxed) }

/// Skalierung festlegen und logische Groesse berechnen
fn screen_size_for(info: &BootInfo) -> (i32, i32) {
    let (pw, ph) = (info.width as i32, info.height as i32);
    let mut s = match SCALE_WANT.load(AO::Relaxed) { 0 => if pw >= 3000 { 2 } else { 1 }, n => n as i32 };
    if pw / s < 640 || ph / s < 480 { s = 1; }
    SCALE_ACTIVE.store(s as u32, AO::Relaxed);
    (pw / s, ph / s)
}

pub struct Screen {
    lfb: *mut u8,
    pitch: usize,
    pub w: i32,
    pub h: i32,
    /// Skalierung: 1 = jedes Pixel einzeln, 2 = logische Pixel werden 2x2 dargestellt
    pub scale: i32,
    back: *mut u32,
    swap_rb: bool,
    /// Kopie dessen, was gerade auf dem Bildschirm steht (nur Aenderungen werden uebertragen)
    shadow: *mut u32,
    shadow_valid: bool,
    /// Statistik: zuletzt uebertragene Zeilen
    pub last_rows: u32,
    // aktueller Zeichenbereich (absolut) + Ursprung
    ox: i32,
    oy: i32,
    cx0: i32,
    cy0: i32,
    cx1: i32,
    cy1: i32,
}

pub const fn rgb(r: u8, g: u8, b: u8) -> u32 {
    ((r as u32) << 16) | ((g as u32) << 8) | b as u32
}

/// Mischt a und b; t = 0..256
pub fn blend(a: u32, b: u32, t: u32) -> u32 {
    let t = t.min(256);
    let rb = (((a & 0xFF00FF) * (256 - t) + (b & 0xFF00FF) * t) >> 8) & 0xFF00FF;
    let g = (((a & 0x00FF00) * (256 - t) + (b & 0x00FF00) * t) >> 8) & 0x00FF00;
    rb | g
}

pub fn scale(c: u32, f: u32) -> u32 {
    blend(0, c, f)
}

#[derive(Clone, Copy, PartialEq)]
pub enum Font {
    Small,  // 16 px
    Normal, // 20 px
    Big,    // 24 px fett
    Huge,   // 32 px fett
}

impl Font {
    fn spec(self) -> (FontWeight, RasterHeight) {
        match self {
            Font::Small => (FontWeight::Regular, RasterHeight::Size16),
            Font::Normal => (FontWeight::Regular, RasterHeight::Size20),
            Font::Big => (FontWeight::Bold, RasterHeight::Size24),
            Font::Huge => (FontWeight::Bold, RasterHeight::Size32),
        }
    }
    pub fn width(self) -> i32 {
        let (w, h) = self.spec();
        get_raster_width(w, h) as i32
    }
    pub fn height(self) -> i32 {
        self.spec().1 as i32
    }
    /// Inter: (Groesse, fett, Verschiebung nach unten) passend zur alten Zeilenhoehe
    fn ui(self) -> (u16, bool, i32) {
        match self {
            Font::Small => (15, false, -1),
            Font::Normal => (18, false, -1),
            Font::Big => (22, true, -2),
            Font::Huge => (30, true, -3),
        }
    }
}

/// Weichgezeichneter Hintergrund fuer Milchglas
struct Glass {
    buf: alloc::vec::Vec<u32>, w: u32, h: u32, shift: i32,
    /// fertig eingefaerbte Vollbild-Kopien je (Farbton, Deckkraft): Milchglas ist dann nur noch Kopieren
    tinted: alloc::vec::Vec<(u32, u32, alloc::vec::Vec<u32>)>,
}
static mut GLASS: Glass = Glass { buf: alloc::vec::Vec::new(), w: 0, h: 0, shift: 3, tinted: alloc::vec::Vec::new() };

/// Kastenfilter in einer Richtung (lines Zeilen der Laenge len; step = Abstand der Nachbarn)
fn box_pass(src: &[u32], dst: &mut [u32], len: usize, lines: usize, step: usize, line_step: usize, r: usize) {
    for l in 0..lines {
        let base = l * line_step;
        for i in 0..len {
            let (mut rr, mut gg, mut bb, mut n) = (0u32, 0u32, 0u32, 0u32);
            let a = i.saturating_sub(r);
            let b = (i + r).min(len - 1);
            for j in a..=b {
                let p = src[base + j * step];
                rr += (p >> 16) & 255; gg += (p >> 8) & 255; bb += p & 255; n += 1;
            }
            dst[base + i * step] = ((rr / n) << 16) | ((gg / n) << 8) | (bb / n);
        }
    }
}

impl Screen {
    pub unsafe fn new(info: &BootInfo, back_addr: usize) -> Self {
        let (w, h) = screen_size_for(info);
        let scale = SCALE_ACTIVE.load(core::sync::atomic::Ordering::Relaxed) as i32;
        Screen {
            scale,
            lfb: info.fb() as usize as *mut u8,
            swap_rb: info.flags & 1 != 0,
            pitch: info.pitch as usize,
            w,
            h,
            back: back_addr as *mut u32,
            shadow: core::ptr::null_mut(),
            shadow_valid: false,
            last_rows: 0,
            ox: 0,
            oy: 0,
            cx0: 0,
            cy0: 0,
            cx1: w,
            cy1: h,
        }
    }

    /// Direkter Zugriff auf den Bildpuffer (fuer die 3D-Engine)
    pub fn raw_back(&mut self) -> *mut u32 {
        self.back
    }

    // ------------------------------------------------ Zeichenbereich

    /// Ab jetzt relativ zu (x,y) zeichnen, nur innerhalb w x h
    pub fn set_view(&mut self, x: i32, y: i32, w: i32, h: i32) {
        self.ox = x;
        self.oy = y;
        self.cx0 = x.max(0);
        self.cy0 = y.max(0);
        self.cx1 = (x + w).min(self.w);
        self.cy1 = (y + h).min(self.h);
    }

    /// Aktuellen Zeichenbereich merken (fuer clip_to / clip_restore)
    pub fn clip_save(&self) -> (i32, i32, i32, i32) {
        (self.cx0, self.cy0, self.cx1, self.cy1)
    }

    /// Zeichenbereich zusaetzlich auf ein Rechteck (in lokalen Koordinaten) begrenzen
    pub fn clip_to(&mut self, x: i32, y: i32, w: i32, h: i32) {
        let (ax, ay) = (x + self.ox, y + self.oy);
        self.cx0 = self.cx0.max(ax);
        self.cy0 = self.cy0.max(ay);
        self.cx1 = self.cx1.min(ax + w).max(self.cx0);
        self.cy1 = self.cy1.min(ay + h).max(self.cy0);
    }

    pub fn clip_restore(&mut self, c: (i32, i32, i32, i32)) {
        (self.cx0, self.cy0, self.cx1, self.cy1) = c;
    }

    pub fn reset_view(&mut self) {
        self.ox = 0;
        self.oy = 0;
        self.cx0 = 0;
        self.cy0 = 0;
        self.cx1 = self.w;
        self.cy1 = self.h;
    }

    #[inline]
    fn buf(&mut self) -> &mut [u32] {
        unsafe { core::slice::from_raw_parts_mut(self.back, (self.w * self.h) as usize) }
    }

    pub fn clear(&mut self, c: u32) {
        let (x0, y0, x1, y1) = (self.cx0, self.cy0, self.cx1, self.cy1);
        self.rect(x0 - self.ox, y0 - self.oy, x1 - x0, y1 - y0, c);
    }

    pub fn gradient(&mut self, top: u32, bottom: u32) {
        let h = self.cy1 - self.cy0;
        for y in 0..h {
            let c = blend(top, bottom, (y * 256 / h.max(1)) as u32);
            self.rect(self.cx0 - self.ox, self.cy0 - self.oy + y, self.cx1 - self.cx0, 1, c);
        }
    }

    pub fn pixel(&mut self, x: i32, y: i32, c: u32) {
        let (x, y) = (x + self.ox, y + self.oy);
        if x >= self.cx0 && y >= self.cy0 && x < self.cx1 && y < self.cy1 {
            let w = self.w;
            self.buf()[(y * w + x) as usize] = c;
        }
    }

    /// Pixel mit Deckkraft a (0..255)
    #[inline]
    pub fn pixel_a(&mut self, x: i32, y: i32, c: u32, a: u32) {
        let (x, y) = (x + self.ox, y + self.oy);
        if x >= self.cx0 && y >= self.cy0 && x < self.cx1 && y < self.cy1 {
            let w = self.w;
            let p = &mut self.buf()[(y * w + x) as usize];
            *p = blend(*p, c, a + (a >> 7));
        }
    }

    fn clip(&self, x: i32, y: i32, w: i32, h: i32) -> Option<(i32, i32, i32, i32)> {
        let x0 = (x + self.ox).max(self.cx0);
        let y0 = (y + self.oy).max(self.cy0);
        let x1 = (x + self.ox + w).min(self.cx1);
        let y1 = (y + self.oy + h).min(self.cy1);
        if x0 >= x1 || y0 >= y1 { None } else { Some((x0, y0, x1, y1)) }
    }

    pub fn rect(&mut self, x: i32, y: i32, w: i32, h: i32, c: u32) {
        let Some((x0, y0, x1, y1)) = self.clip(x, y, w, h) else { return };
        let sw = self.w;
        let buf = self.buf();
        for yy in y0..y1 {
            let row = (yy * sw) as usize;
            buf[row + x0 as usize..row + x1 as usize].fill(c);
        }
    }

    /// Pixelblock (w x h, Zeile fuer Zeile) an (x, y) kopieren
    pub fn blit(&mut self, x: i32, y: i32, w: i32, h: i32, src: &[u32]) {
        let Some((x0, y0, x1, y1)) = self.clip(x, y, w, h) else { return };
        if src.len() < (w * h) as usize { return; }
        let sw = self.w;
        let (bx, by) = (x + self.ox, y + self.oy);
        let buf = self.buf();
        for yy in y0..y1 {
            let srow = ((yy - by) * w + (x0 - bx)) as usize;
            let drow = (yy * sw) as usize;
            buf[drow + x0 as usize..drow + x1 as usize].copy_from_slice(&src[srow..srow + (x1 - x0) as usize]);
        }
    }

    /// Halbtransparentes Rechteck
    pub fn rect_a(&mut self, x: i32, y: i32, w: i32, h: i32, c: u32, a: u32) {
        if a >= 255 {
            return self.rect(x, y, w, h, c);
        }
        if a == 0 { return; }
        let Some((x0, y0, x1, y1)) = self.clip(x, y, w, h) else { return };
        let sw = self.w;
        let t = a + (a >> 7);
        let buf = self.buf();
        for yy in y0..y1 {
            let row = (yy * sw) as usize;
            for p in buf[row + x0 as usize..row + x1 as usize].iter_mut() {
                *p = blend(*p, c, t);
            }
        }
    }

    /// Graustufen-Maske (z. B. Glyphe, 0..255 Deckung) in Farbe `c` einmischen
    pub fn mask(&mut self, x: i32, y: i32, w: i32, h: i32, cov: &[u8], c: u32) {
        let Some((x0, y0, x1, y1)) = self.clip(x, y, w, h) else { return };
        if cov.len() < (w * h) as usize { return; }
        let sw = self.w;
        let (bx, by) = (x + self.ox, y + self.oy);
        let buf = self.buf();
        for yy in y0..y1 {
            let srow = ((yy - by) * w) as usize;
            let drow = (yy * sw) as usize;
            for xx in x0..x1 {
                let a = cov[srow + (xx - bx) as usize] as u32;
                if a == 0 { continue; }
                let p = &mut buf[drow + xx as usize];
                *p = if a >= 255 { c } else { blend(*p, c, a + (a >> 7)) };
            }
        }
    }

    /// Bild mit Alphakanal (0xAARRGGBB) einmischen
    pub fn blit_alpha(&mut self, x: i32, y: i32, w: i32, h: i32, src: &[u32]) {
        let Some((x0, y0, x1, y1)) = self.clip(x, y, w, h) else { return };
        if src.len() < (w * h) as usize { return; }
        let sw = self.w;
        let (bx, by) = (x + self.ox, y + self.oy);
        let buf = self.buf();
        for yy in y0..y1 {
            let srow = ((yy - by) * w) as usize;
            let drow = (yy * sw) as usize;
            for xx in x0..x1 {
                let s = src[srow + (xx - bx) as usize];
                let a = s >> 24;
                if a == 0 { continue; }
                let p = &mut buf[drow + xx as usize];
                *p = if a >= 255 { s & 0xFFFFFF } else { blend(*p, s & 0xFFFFFF, a + (a >> 7)) };
            }
        }
    }

    /// wie blit_alpha, aber Farben sind schon mit Alpha multipliziert (Wayland)
    pub fn blit_premul(&mut self, x: i32, y: i32, w: i32, h: i32, src: &[u32]) {
        let Some((x0, y0, x1, y1)) = self.clip(x, y, w, h) else { return };
        if src.len() < (w * h) as usize { return; }
        let sw = self.w;
        let (bx, by) = (x + self.ox, y + self.oy);
        let buf = self.buf();
        for yy in y0..y1 {
            let srow = ((yy - by) * w) as usize;
            let drow = (yy * sw) as usize;
            for xx in x0..x1 {
                let s = src[srow + (xx - bx) as usize];
                let a = s >> 24;
                if a == 0 { continue; }
                let p = &mut buf[drow + xx as usize];
                *p = if a >= 255 { s & 0xFFFFFF } else { (s & 0xFFFFFF).wrapping_add(blend(*p, 0, a + (a >> 7))) };
            }
        }
    }

    pub fn frame_rect(&mut self, x: i32, y: i32, w: i32, h: i32, t: i32, c: u32) {
        self.rect(x, y, w, t, c);
        self.rect(x, y + h - t, w, t, c);
        self.rect(x, y, t, h, c);
        self.rect(x + w - t, y, t, h, c);
    }

    fn corner_inset(r: i32, row: i32) -> i32 {
        // row: 0..r (0 = aeusserste Zeile)
        let dy = r as f32 - row as f32 - 0.5;
        let dx = libm::sqrtf((r * r) as f32 - dy * dy);
        r - dx as i32
    }

    /// Abgerundetes, optional transparentes Rechteck (Ecken kantengeglaettet)
    pub fn round_rect_a(&mut self, x: i32, y: i32, w: i32, h: i32, r: i32, c: u32, a: u32) {
        let r = r.min(w / 2).min(h / 2).max(0);
        if r == 0 { return self.rect_a(x, y, w, h, c, a); }
        // Mittelteil
        self.rect_a(x, y + r, w, h - 2 * r, c, a);
        let rf = r as f32;
        for row in 0..r {
            // Abstand der Pixelmitte zur Kreismitte (vertikal)
            let dy = rf - row as f32 - 0.5;
            let half = libm::sqrtf((rf * rf - dy * dy).max(0.0));
            let full = libm::floorf(half - 0.5).max(0.0) as i32; // ganz bedeckte Pixel (vom Kreismittelpunkt aus)
            let inset = r - full;
            for (yy, _) in [(y + row, 0), (y + h - 1 - row, 1)] {
                self.rect_a(x + inset, yy, w - 2 * inset, 1, c, a);
                // Randpixel mit Teilbedeckung
                for k in 0..inset {
                    let px = (r - k) as f32 - 0.5; // horizontaler Abstand zur Mitte
                    let d = libm::sqrtf(px * px + dy * dy);
                    let cov = (rf - d + 0.5).clamp(0.0, 1.0);
                    if cov <= 0.0 { continue; }
                    let aa = ((a as f32) * cov) as u32;
                    if aa == 0 { continue; }
                    self.pixel_a(x + k, yy, c, aa);
                    self.pixel_a(x + w - 1 - k, yy, c, aa);
                }
            }
        }
    }

    pub fn round_rect(&mut self, x: i32, y: i32, w: i32, h: i32, r: i32, c: u32) {
        self.round_rect_a(x, y, w, h, r, c, 255);
    }

    /// Rahmen eines abgerundeten Rechtecks (1 px, kantengeglaettet)
    pub fn round_outline(&mut self, x: i32, y: i32, w: i32, h: i32, r: i32, c: u32, a: u32) {
        let r = r.min(w / 2).min(h / 2).max(1);
        self.rect_a(x + r, y, w - 2 * r, 1, c, a);
        self.rect_a(x + r, y + h - 1, w - 2 * r, 1, c, a);
        self.rect_a(x, y + r, 1, h - 2 * r, c, a);
        self.rect_a(x + w - 1, y + r, 1, h - 2 * r, c, a);
        let rf = r as f32;
        for row in 0..r {
            let dy = rf - row as f32 - 0.5;
            for k in 0..r {
                let px = (r - k) as f32 - 0.5;
                let d = libm::sqrtf(px * px + dy * dy);
                // Linie liegt auf Radius r - 0.5
                let cov = 1.0 - (d - (rf - 0.5)).abs();
                if cov <= 0.0 { continue; }
                let aa = ((a as f32) * cov.min(1.0)) as u32;
                if aa == 0 { continue; }
                self.pixel_a(x + k, y + row, c, aa);
                self.pixel_a(x + w - 1 - k, y + row, c, aa);
                self.pixel_a(x + k, y + h - 1 - row, c, aa);
                self.pixel_a(x + w - 1 - k, y + h - 1 - row, c, aa);
            }
        }
    }

    /// Weicher Schatten um ein abgerundetes Rechteck (nur der Rand wird gezeichnet)
    pub fn soft_shadow(&mut self, x: i32, y: i32, w: i32, h: i32, r: i32, size: i32, dy: i32, strength: u32) {
        for k in 1..=size {
            let t = (size - k + 1) as u32;
            let a = strength * t * t / ((size * size) as u32).max(1);
            if a == 0 { continue; }
            self.round_outline(x - k, y - k + dy, w + 2 * k, h + 2 * k, r + k, 0x000000, a);
        }
    }

    /// Senkrechter Farbverlauf in einem abgerundeten Rechteck
    pub fn round_gradient(&mut self, x: i32, y: i32, w: i32, h: i32, r: i32, top: u32, bottom: u32, a: u32) {
        let r = r.min(w / 2).min(h / 2).max(0);
        let rf = r as f32;
        for row in 0..h {
            let c = blend(top, bottom, (row * 256 / h.max(1)) as u32);
            let edge = if row < r { Some(rf - row as f32 - 0.5) } else if row >= h - r { Some(rf - (h - 1 - row) as f32 - 0.5) } else { None };
            match edge {
                None => self.rect_a(x, y + row, w, 1, c, a),
                Some(dy) => {
                    let half = libm::sqrtf((rf * rf - dy * dy).max(0.0));
                    let full = libm::floorf(half - 0.5).max(0.0) as i32;
                    let inset = r - full;
                    self.rect_a(x + inset, y + row, w - 2 * inset, 1, c, a);
                    for k in 0..inset {
                        let px = (r - k) as f32 - 0.5;
                        let cov = (rf - libm::sqrtf(px * px + dy * dy) + 0.5).clamp(0.0, 1.0);
                        let aa = ((a as f32) * cov) as u32;
                        if aa == 0 { continue; }
                        self.pixel_a(x + k, y + row, c, aa);
                        self.pixel_a(x + w - 1 - k, y + row, c, aa);
                    }
                }
            }
        }
    }

    /// Eingefaerbtes, auf Vollbild vergroessertes Milchglas holen (einmal berechnen, dann wiederverwenden)
    fn glass_layer(&self, tint: u32, ta: u32) -> Option<*const u32> {
        let g = unsafe { &mut *core::ptr::addr_of_mut!(GLASS) };
        if g.buf.is_empty() { return None; }
        let _ = (tint, ta);
        if let Some(e) = g.tinted.first() { return Some(e.2.as_ptr()); }
        let (w, h) = (self.w as usize, self.h as usize);
        let mut v: alloc::vec::Vec<u32> = alloc::vec::Vec::new();
        if v.try_reserve_exact(w * h).is_err() { return None; }
        let (gw, gh) = (g.w as i32, g.h as i32);
        let sh = g.shift;
        for yy in 0..h as i32 {
            let fy = ((yy << 8) >> sh) - 128;
            let y0 = (fy >> 8).clamp(0, gh - 1);
            let y1 = (y0 + 1).min(gh - 1);
            let wy = (fy & 255).max(0) as u32;
            let (r0, r1) = ((y0 * gw) as usize, (y1 * gw) as usize);
            for xx in 0..w as i32 {
                let fx = ((xx << 8) >> sh) - 128;
                let x0 = (fx >> 8).clamp(0, gw - 1);
                let x1 = (x0 + 1).min(gw - 1);
                let wx = (fx & 255).max(0) as u32;
                let top = blend(g.buf[r0 + x0 as usize], g.buf[r0 + x1 as usize], wx);
                let bot = blend(g.buf[r1 + x0 as usize], g.buf[r1 + x1 as usize], wx);
                v.push(blend(top, bot, wy));
            }
        }
        g.tinted.clear();
        g.tinted.push((0, 0, v));
        Some(g.tinted.last().unwrap().2.as_ptr())
    }

    /// Milchglas: verschwommener Hintergrund (siehe set_glass_source) mit Farbton `tint`
    pub fn frost(&mut self, x: i32, y: i32, w: i32, h: i32, r: i32, tint: u32, ta: u32) {
        let Some(layer) = self.glass_layer(tint, ta) else { return self.round_rect_a(x, y, w, h, r, tint, (ta + 60).min(255)); };
        let r = r.min(w / 2).min(h / 2).max(0);
        let rf = r as f32;
        let sw = self.w;
        for row in 0..h {
            let yy = y + row + self.oy;
            if yy < self.cy0 || yy >= self.cy1 { continue; }
            let dyo = if row < r { Some(rf - row as f32 - 0.5) } else if row >= h - r { Some(rf - (h - 1 - row) as f32 - 0.5) } else { None };
            let inset = match dyo { Some(dy) => r - libm::floorf(libm::sqrtf((rf * rf - dy * dy).max(0.0)) - 0.5).max(0.0) as i32, None => 0 };
            let bx = x + self.ox;
            // voll bedeckter Mittelteil: einfach kopieren
            let x0 = (bx + inset).max(self.cx0);
            let x1 = (bx + w - inset).min(self.cx1);
            let t = ta + (ta >> 7);
            if x1 > x0 {
                let o = (yy * sw + x0) as usize;
                let n = (x1 - x0) as usize;
                unsafe {
                    let src = core::slice::from_raw_parts(layer.add(o), n);
                    let dst = core::slice::from_raw_parts_mut(self.back.add(o), n);
                    for (d, &p) in dst.iter_mut().zip(src) { *d = blend(p, tint, t); }
                }
            }
            // kantengeglaettete Ecken
            if let Some(dy) = dyo {
                for k in 0..inset {
                    let px = (r - k) as f32 - 0.5;
                    let c = (rf - libm::sqrtf(px * px + dy * dy) + 0.5).clamp(0.0, 1.0);
                    if c <= 0.0 { continue; }
                    let cov = (c * 256.0) as u32;
                    for xx in [bx + k, bx + w - 1 - k] {
                        if xx < self.cx0 || xx >= self.cx1 { continue; }
                        let o = (yy * sw + xx) as usize;
                        unsafe {
                            let src = blend(*layer.add(o), tint, t);
                            let p = &mut *self.back.add(o);
                            *p = blend(*p, src, cov);
                        }
                    }
                }
            }
        }
    }

    /// Den aktuellen Bildschirminhalt (Hintergrund) verkleinern und weichzeichnen:
    /// daraus entsteht das Milchglas der Fenster und Leisten
    pub fn set_glass_source(&mut self) {
        let sh = 3u32; // 1/8 Groesse
        let (w, h) = (self.w as usize, self.h as usize);
        let (gw, gh) = (w >> sh, h >> sh);
        if gw == 0 || gh == 0 { return; }
        let n = 1usize << sh;
        let src = unsafe { core::slice::from_raw_parts(self.back, w * h) };
        let mut small = alloc::vec![0u32; gw * gh];
        for gy in 0..gh {
            for gx in 0..gw {
                let (mut r, mut gg, mut b) = (0u32, 0u32, 0u32);
                // jedes zweite Pixel reicht fuer den Mittelwert
                for yy in (0..n).step_by(2) {
                    let row = (gy * n + yy) * w + gx * n;
                    for xx in (0..n).step_by(2) {
                        let p = src[row + xx];
                        r += (p >> 16) & 255; gg += (p >> 8) & 255; b += p & 255;
                    }
                }
                let c = ((n / 2) * (n / 2)) as u32;
                small[gy * gw + gx] = ((r / c) << 16) | ((gg / c) << 8) | (b / c);
            }
        }
        // zweimal waagrecht und senkrecht weichzeichnen (Kastenfilter, Radius 2)
        let mut tmp = alloc::vec![0u32; gw * gh];
        for _ in 0..2 {
            box_pass(&small, &mut tmp, gw, gh, 1, gw, 2);
            box_pass(&tmp, &mut small, gh, gw, gw, 1, 2);
        }
        // etwas abdunkeln und entsaettigen: Text auf Glas bleibt lesbar
        for p in small.iter_mut() {
            let (r, g, b) = ((*p >> 16) & 255, (*p >> 8) & 255, *p & 255);
            let l = (r * 3 + g * 6 + b) / 10;
            let mix = |c: u32| (c * 7 + l * 3) / 10 * 3 / 4;
            *p = (mix(r) << 16) | (mix(g) << 8) | mix(b);
        }
        unsafe { *core::ptr::addr_of_mut!(GLASS) = Glass { buf: small, w: gw as u32, h: gh as u32, shift: sh as i32, tinted: alloc::vec::Vec::new() }; }
    }

    pub fn circle(&mut self, cx: i32, cy: i32, r: i32, c: u32) {
        self.circle_a(cx, cy, r, c, 255);
    }

    pub fn circle_a(&mut self, cx: i32, cy: i32, r: i32, c: u32, a: u32) {
        let rf = r as f32 + 0.5;
        for dy in -r..=r {
            let half = libm::sqrtf((rf * rf - (dy * dy) as f32).max(0.0));
            let full = libm::floorf(half - 0.5) as i32; // Pixel |dx| <= full ganz innen
            if full >= 0 { self.rect_a(cx - full, cy + dy, full * 2 + 1, 1, c, a); }
            let edge = full + 1;
            let cov = (half - (edge as f32 - 0.5)).clamp(0.0, 1.0);
            let aa = (a as f32 * cov) as u32;
            if aa > 0 {
                self.pixel_a(cx - edge, cy + dy, c, aa);
                self.pixel_a(cx + edge, cy + dy, c, aa);
            }
        }
    }

    pub fn ring(&mut self, cx: i32, cy: i32, r: i32, c: u32, a: u32) {
        let steps = (r * 7).max(16);
        for i in 0..steps {
            let ang = i as f32 * core::f32::consts::TAU / steps as f32;
            let x = cx + (libm::cosf(ang) * r as f32) as i32;
            let y = cy + (libm::sinf(ang) * r as f32) as i32;
            self.pixel_a(x, y, c, a);
        }
    }

    /// Linie (Bresenham) mit Deckkraft
    pub fn line_a(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, c: u32, a: u32) {
        let (mut x, mut y) = (x0, y0);
        let dx = (x1 - x0).abs();
        let dy = -(y1 - y0).abs();
        let sx = if x0 < x1 { 1 } else { -1 };
        let sy = if y0 < y1 { 1 } else { -1 };
        let mut err = dx + dy;
        let mut guard = 0;
        loop {
            self.pixel_a(x, y, c, a);
            if (x == x1 && y == y1) || guard > 4000 { break; }
            guard += 1;
            let e2 = 2 * err;
            if e2 >= dy { err += dy; x += sx; }
            if e2 <= dx { err += dx; y += sy; }
        }
    }

    pub fn line(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, c: u32) {
        self.line_a(x0, y0, x1, y1, c, 255);
    }

    // ------------------------------------------------ Bitmap-Schrift (Spiele)

    pub fn char(&mut self, x: i32, y: i32, ch: u8, scale: i32, c: u32) {
        let glyph = BASIC_LEGACY[(ch & 0x7F) as usize];
        for (row, bits) in glyph.iter().enumerate() {
            for col in 0..8 {
                if bits & (1 << col) != 0 {
                    self.rect(x + col * scale, y + row as i32 * scale, scale, scale, c);
                }
            }
        }
    }

    pub fn text(&mut self, x: i32, y: i32, s: &str, scale: i32, c: u32) {
        let mut cx = x;
        for b in s.bytes() {
            self.char(cx, y, b, scale, c);
            cx += 8 * scale;
        }
    }

    pub fn text_s(&mut self, x: i32, y: i32, s: &str, scale: i32, c: u32) {
        let o = (scale / 2).max(1);
        self.text(x + o, y + o, s, scale, 0x000000);
        self.text(x, y, s, scale, c);
    }

    pub fn text_width(s: &str, scale: i32) -> i32 {
        s.len() as i32 * 8 * scale
    }

    pub fn text_center(&mut self, y: i32, s: &str, scale: i32, c: u32) {
        let x = (self.w - Self::text_width(s, scale)) / 2;
        self.text_s(x, y, s, scale, c);
    }

    // ------------------------------------------------ Geglaettete Schrift

    /// Text in Noto Sans Mono (feste Breite, fuers Terminal). Gibt die Breite zurueck.
    pub fn mtext_a(&mut self, x: i32, y: i32, s: &str, f: Font, c: u32, a: u32) -> i32 {
        let (wt, ht) = f.spec();
        let cw = f.width();
        let mut cx = x;
        for ch in s.chars() {
            if let Some(r) = get_raster(ch, wt, ht).or_else(|| get_raster('?', wt, ht)) {
                for (ry, row) in r.rows().enumerate() {
                    for (rx, &i) in row.iter().enumerate() {
                        if i > 8 {
                            self.pixel_a(cx + rx as i32, y + ry as i32, c, (i as u32 * a) / 255);
                        }
                    }
                }
            }
            cx += cw;
        }
        cx - x
    }

    pub fn mtext(&mut self, x: i32, y: i32, s: &str, f: Font, c: u32) -> i32 {
        self.mtext_a(x, y, s, f, c, 255)
    }

    pub fn mwidth(s: &str, f: Font) -> i32 {
        s.chars().count() as i32 * f.width()
    }

    /// Oberflaechenschrift (Inter, proportional, kantengeglaettet). Gibt die Breite zurueck.
    pub fn ttext_a(&mut self, x: i32, y: i32, s: &str, f: Font, c: u32, a: u32) -> i32 {
        let (size, bold, dy) = f.ui();
        if a >= 255 { return crate::font::draw(self, x, y + dy, s, size, bold, c); }
        crate::font::draw_a(self, x, y + dy, s, size, bold, c, a)
    }

    pub fn ttext(&mut self, x: i32, y: i32, s: &str, f: Font, c: u32) -> i32 {
        self.ttext_a(x, y, s, f, c, 255)
    }

    pub fn twidth(s: &str, f: Font) -> i32 {
        let (size, bold, _) = f.ui();
        crate::font::width(s, size, bold)
    }

    /// Text zentriert in einer Box
    pub fn ttext_center(&mut self, x: i32, y: i32, w: i32, s: &str, f: Font, c: u32) {
        let tw = Self::twidth(s, f);
        self.ttext(x + (w - tw) / 2, y, s, f, c);
    }

    // ------------------------------------------------ Effekte

    pub fn dim(&mut self) {
        for p in self.buf().iter_mut() {
            *p = (*p >> 2) & 0x3F3F3F;
        }
    }

    /// Schattenpuffer anlegen: ab dann schreibt present() nur geaenderte Bereiche
    /// in den Grafikspeicher. Das ist der langsame Teil (PCIe/Grafikkarte), das
    /// Vergleichen im Arbeitsspeicher ist viel schneller.
    pub fn enable_shadow(&mut self) {
        if !self.shadow.is_null() { return; }
        let n = (self.w * self.h) as usize;
        let v = alloc::vec![0u32; n].into_boxed_slice();
        self.shadow = alloc::boxed::Box::leak(v).as_mut_ptr();
        self.shadow_valid = false;
    }

    /// Naechstes present() ueberträgt wieder alles (z. B. nach Spielen)
    pub fn invalidate(&mut self) { self.shadow_valid = false; }

    #[inline]
    unsafe fn write_span(&mut self, y: usize, x0: usize, x1: usize) {
        let w = self.w as usize;
        let src = core::slice::from_raw_parts(self.back.add(y * w + x0), x1 - x0);
        if self.scale == 2 {
            // jedes Pixel 2x2: zwei Bildschirmzeilen, jeweils doppelt breit
            for r in 0..2 {
                let dst = core::slice::from_raw_parts_mut(self.lfb.add((2 * y + r) * self.pitch + x0 * 8) as *mut u64, x1 - x0);
                if self.swap_rb {
                    for (d, &p) in dst.iter_mut().zip(src) {
                        let q = ((p & 0x00FF00) | ((p >> 16) & 0xFF) | ((p & 0xFF) << 16)) as u64;
                        *d = q | (q << 32);
                    }
                } else {
                    for (d, &p) in dst.iter_mut().zip(src) { *d = p as u64 | ((p as u64) << 32); }
                }
            }
            return;
        }
        let dst = self.lfb.add(y * self.pitch + x0 * 4) as *mut u32;
        if self.swap_rb {
            let d = core::slice::from_raw_parts_mut(dst, x1 - x0);
            for (d, &p) in d.iter_mut().zip(src) {
                *d = (p & 0x00FF00) | ((p >> 16) & 0xFF) | ((p & 0xFF) << 16);
            }
        } else {
            core::ptr::copy_nonoverlapping(src.as_ptr(), dst, x1 - x0);
        }
    }

    pub fn present(&mut self) {
        let w = self.w as usize;
        let h = self.h as usize;
        if self.shadow.is_null() || !self.shadow_valid {
            for y in 0..h { unsafe { self.write_span(y, 0, w); } }
            if !self.shadow.is_null() {
                unsafe { core::ptr::copy_nonoverlapping(self.back, self.shadow, w * h); }
                self.shadow_valid = true;
            }
            self.last_rows = h as u32;
            return;
        }
        // Zeilenweise vergleichen, nur den geaenderten Abschnitt schreiben
        const CH: usize = 16; // Vergleich in Bloecken zu 16 Pixeln (64 Byte)
        let mut rows = 0;
        for y in 0..h {
            unsafe {
                let b = core::slice::from_raw_parts(self.back.add(y * w), w);
                let sh = core::slice::from_raw_parts_mut(self.shadow.add(y * w), w);
                if b == &sh[..] { continue; }
                let mut x0 = 0;
                while x0 + CH <= w && b[x0..x0 + CH] == sh[x0..x0 + CH] { x0 += CH; }
                let mut x1 = w;
                while x1 >= x0 + CH && b[x1 - CH..x1] == sh[x1 - CH..x1] { x1 -= CH; }
                if x1 <= x0 { continue; }
                sh[x0..x1].copy_from_slice(&b[x0..x1]);
                self.write_span(y, x0, x1);
                rows += 1;
            }
        }
        self.last_rows = rows;
    }

    /// Nachtlicht: Blauanteil senken, Gruen leicht (staerke 1..10).
    /// Arbeitet mit Tabellen, deshalb schnell; unveraenderte Pixel bleiben gleich,
    /// die Uebertragung nur geaenderter Bereiche funktioniert also weiter.
    pub fn warm_filter(&mut self, strength: u32) {
        let k = strength.min(10) as u32;
        let gm = 256 - k * 9;   // Gruen bis ~65 %
        let bm = 256 - k * 20;  // Blau bis ~22 %
        let mut lg = [0u32; 256];
        let mut lb = [0u32; 256];
        for i in 0..256u32 { lg[i as usize] = (i * gm >> 8) << 8; lb[i as usize] = i * bm >> 8; }
        for p in self.buf().iter_mut() {
            let v = *p;
            *p = (v & 0xFF0000) | lg[((v >> 8) & 0xFF) as usize] | lb[(v & 0xFF) as usize];
        }
    }

    /// Kopie des Bildschirms (z. B. Wallpaper-Cache)
    pub fn snapshot_into(&mut self, dst: &mut [u32]) {
        let src = self.buf();
        let n = dst.len().min(src.len());
        dst[..n].copy_from_slice(&src[..n]);
    }

    pub fn restore_from(&mut self, src: &[u32]) {
        let dst = self.buf();
        let n = dst.len().min(src.len());
        dst[..n].copy_from_slice(&src[..n]);
    }
}

/// Kleiner Text-Puffer fuer format!-aehnliche Ausgaben ohne Heap
pub struct StrBuf<const N: usize> {
    buf: [u8; N],
    len: usize,
}

impl<const N: usize> StrBuf<N> {
    pub const fn new() -> Self {
        StrBuf { buf: [0; N], len: 0 }
    }
    pub fn as_str(&self) -> &str {
        core::str::from_utf8(&self.buf[..self.len]).unwrap_or("?")
    }
}

impl<const N: usize> fmt::Write for StrBuf<N> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for &b in s.as_bytes() {
            if self.len < N {
                self.buf[self.len] = b;
                self.len += 1;
            }
        }
        Ok(())
    }
}

#[macro_export]
macro_rules! sfmt {
    ($($arg:tt)*) => {{
        let mut b = $crate::gfx::StrBuf::<96>::new();
        let _ = core::fmt::Write::write_fmt(&mut b, format_args!($($arg)*));
        b
    }};
}
