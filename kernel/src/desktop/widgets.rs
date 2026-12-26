//! Desktop-Widgets: frei verschiebbar, hinzufuegen ueber die Galerie, entfernen per X.

extern crate alloc;

use super::ui::{self, TEXT, TEXT_DIM};
use super::Sys;
use crate::gfx::{blend, Font, Screen};
use crate::rtc;
use crate::sfmt;
use alloc::string::String;
use libm::{cosf, sinf};

#[derive(Clone, Copy, PartialEq)]
pub enum Kind {
    Clock,
    Calendar,
    System,
    Note,
}

pub const ALL: [(Kind, &str, &str); 4] = [
    (Kind::Clock, "Neon-Uhr", "Analoge Uhr mit Datum"),
    (Kind::Calendar, "Kalender", "Aktueller Monat"),
    (Kind::System, "Systemstatus", "CPU-Verlauf, RAM, Tasks"),
    (Kind::Note, "Notiz", "Klicken und lostippen"),
];

pub struct Widget {
    pub kind: Kind,
    pub x: i32,
    pub y: i32,
    pub text: String,
}

impl Widget {
    pub fn new(kind: Kind, x: i32, y: i32) -> Self {
        let text = if kind == Kind::Note {
            String::from("Willkommen in RostOS!\nZieh mich herum oder tipp hier etwas.")
        } else {
            String::new()
        };
        Widget { kind, x, y, text }
    }

    pub fn size(&self) -> (i32, i32) {
        match self.kind {
            Kind::Clock => (200, 222),
            Kind::Calendar => (232, 214),
            Kind::System => (240, 172),
            Kind::Note => (232, 170),
        }
    }

    /// Position des Entfernen-Knopfs
    pub fn close_rect(&self) -> (i32, i32, i32, i32) {
        let (w, _) = self.size();
        (self.x + w - 24, self.y + 6, 18, 18)
    }

    pub fn draw(&self, s: &mut Screen, sys: &Sys, hover: bool, focused: bool) {
        let (w, h) = self.size();
        let acc = sys.accent;
        ui::glass(s, self.x, self.y, w, h, 14, acc, focused);
        s.set_view(self.x, self.y, w, h);
        match self.kind {
            Kind::Clock => clock(s, sys, w),
            Kind::Calendar => calendar(s, sys, w),
            Kind::System => system(s, sys, w),
            Kind::Note => note(s, self, sys, w, h, focused),
        }
        s.reset_view();
        if hover {
            let (cx, cy, cw, ch) = self.close_rect();
            s.circle_a(cx + cw / 2, cy + ch / 2, 9, ui::DANGER, 200);
            s.line(cx + 5, cy + 5, cx + cw - 6, cy + ch - 6, 0xFFFFFF);
            s.line(cx + cw - 6, cy + 5, cx + 5, cy + ch - 6, 0xFFFFFF);
        }
    }
}

fn clock(s: &mut Screen, sys: &Sys, w: i32) {
    let acc = sys.accent;
    let t = &sys.time;
    let cx = w / 2;
    let cy = 92;
    let r = 70;
    s.circle_a(cx, cy, r + 6, acc, 18);
    s.ring(cx, cy, r, acc, 200);
    s.ring(cx, cy, r - 1, acc, 90);
    for i in 0..60 {
        let ang = (i as f32 * 6.0 - 90.0).to_radians();
        let (len, a) = if i % 5 == 0 { (10.0, 230) } else { (4.0, 110) };
        let x0 = cx as f32 + cosf(ang) * (r as f32 - 4.0);
        let y0 = cy as f32 + sinf(ang) * (r as f32 - 4.0);
        let x1 = cx as f32 + cosf(ang) * (r as f32 - 4.0 - len);
        let y1 = cy as f32 + sinf(ang) * (r as f32 - 4.0 - len);
        s.line_a(x0 as i32, y0 as i32, x1 as i32, y1 as i32, TEXT, a);
    }
    let frac = sys.sub_second;
    let sec = t.sec as f32 + frac;
    let min = t.min as f32 + sec / 60.0;
    let hour = (t.hour % 12) as f32 + min / 60.0;
    let hand = |s: &mut Screen, val: f32, len: f32, c: u32, thick: i32| {
        let ang = (val * 360.0 - 90.0).to_radians();
        let x1 = cx + (cosf(ang) * len) as i32;
        let y1 = cy + (sinf(ang) * len) as i32;
        for d in 0..thick {
            s.line_a(cx + d / 2, cy + d - thick / 2, x1 + d / 2, y1 + d - thick / 2, c, 255);
        }
    };
    hand(s, hour / 12.0, 38.0, TEXT, 3);
    hand(s, min / 60.0, 54.0, TEXT, 2);
    hand(s, sec / 60.0, 60.0, acc, 1);
    s.circle(cx, cy, 4, acc);
    let ts = sfmt!("{:02}:{:02}:{:02}", t.hour, t.min, t.sec);
    s.ttext_center(0, 172, w, ts.as_str(), Font::Big, TEXT);
    let wd = rtc::weekday(t.year, t.month.max(1), t.day.max(1));
    let ds = sfmt!("{} {}. {}", rtc::WEEKDAYS[wd as usize], t.day, rtc::MONTHS[(t.month.max(1) - 1) as usize % 12]);
    s.ttext_center(0, 198, w, ds.as_str(), Font::Small, TEXT_DIM);
}

fn calendar(s: &mut Screen, sys: &Sys, w: i32) {
    let acc = sys.accent;
    let t = &sys.time;
    let m = t.month.clamp(1, 12);
    let title = sfmt!("{} {}", rtc::MONTHS[(m - 1) as usize], t.year);
    s.ttext(16, 12, title.as_str(), Font::Normal, TEXT);
    let cw = 29;
    let x0 = 14;
    for (i, d) in rtc::WEEKDAYS.iter().enumerate() {
        let c = if i >= 5 { acc } else { TEXT_DIM };
        s.ttext(x0 + i as i32 * cw + 6, 44, d, Font::Small, c);
    }
    let first = rtc::weekday(t.year, m, 1) as i32;
    let days = rtc::days_in_month(t.year, m) as i32;
    for d in 1..=days {
        let idx = first + d - 1;
        let col = idx % 7;
        let row = idx / 7;
        let x = x0 + col * cw;
        let y = 68 + row * 23;
        let today = d == t.day as i32;
        if today {
            s.round_rect_a(x + 1, y - 2, cw - 3, 21, 6, acc, 230);
        }
        let ds = sfmt!("{:>2}", d);
        let c = if today { 0x05060A } else if col >= 5 { blend(TEXT, acc, 120) } else { TEXT };
        s.ttext(x + 5, y, ds.as_str(), Font::Small, c);
    }
}

fn system(s: &mut Screen, sys: &Sys, w: i32) {
    let acc = sys.accent;
    s.ttext(16, 12, "System", Font::Normal, TEXT);
    let cpu = sfmt!("CPU {:>3}%", sys.cpu_hist[sys.cpu_pos.wrapping_sub(1) % 60]);
    s.ttext(w - 16 - crate::gfx::Screen::twidth(cpu.as_str(), Font::Small), 15, cpu.as_str(), Font::Small, acc);
    // Verlaufsgrafik
    let gx = 16;
    let gy = 42;
    let gw = w - 32;
    let gh = 58;
    s.round_rect_a(gx, gy, gw, gh, 6, 0x000000, 90);
    for i in 1..4 {
        s.rect_a(gx, gy + gh * i / 4, gw, 1, TEXT_DIM, 40);
    }
    let mut prev = None;
    for i in 0..60 {
        let v = sys.cpu_hist[(sys.cpu_pos + i) % 60] as i32;
        let x = gx + 2 + (gw - 4) * i as i32 / 59;
        let y = gy + gh - 3 - (gh - 6) * v / 100;
        s.rect_a(x, y, 2, gy + gh - y - 2, acc, 40);
        if let Some((px, py)) = prev {
            s.line_a(px, py, x, y, acc, 255);
            s.line_a(px, py - 1, x, y - 1, acc, 90);
        }
        prev = Some((x, y));
    }
    let ram_pct = (100 - sys.frames_free * 100 / sys.frames_total.max(1)) as i32;
    s.ttext(16, 108, "RAM", Font::Small, TEXT_DIM);
    s.round_rect_a(80, 113, gw - 108, 7, 3, 0x2A3350, 255);
    s.round_rect_a(80, 113, ((gw - 108) * ram_pct / 100).max(4), 7, 3, acc, 255);
    s.ttext(w - 56, 108, sfmt!("{:>3}%", ram_pct).as_str(), Font::Small, TEXT);
    let kib = sys.heap_used >> 10;
    let k = if kib >= 10240 { sfmt!("Kernel belegt {} MiB", kib >> 10) } else { sfmt!("Kernel belegt {} KiB", kib) };
    s.ttext(16, 128, k.as_str(), Font::Small, TEXT_DIM);
    let info = sfmt!("{} Tasks  ·  {} Kerne", sys.task_count, sys.cores);
    s.ttext(16, 146, info.as_str(), Font::Small, TEXT_DIM);
    // Balken pro Kern
    let cores = sys.cores.clamp(1, 16) as i32;
    let bw = ((w - 32 - 150) / cores).clamp(3, 14);
    for c in 0..cores {
        let b = sys.core_busy[c as usize] as i32;
        let x = w - 16 - (cores - c) * (bw + 2);
        s.rect_a(x, 146, bw, 16, acc, 45);
        let hgt = (b * 16 / 100).max(1);
        s.rect(x, 162 - hgt, bw, hgt, acc);
    }
}

fn note(s: &mut Screen, wd: &Widget, sys: &Sys, w: i32, h: i32, focused: bool) {
    let acc = sys.accent;
    s.ttext(16, 12, "Notiz", Font::Normal, TEXT);
    s.rect_a(16, 40, w - 32, 1, acc, 120);
    // Zeilenumbruch
    let cw = Font::Small.width();
    let max_chars = ((w - 32) / cw) as usize;
    let mut y = 50;
    // Zeilenumbruch an Wortgrenzen
    let mut lines: alloc::vec::Vec<String> = alloc::vec::Vec::new();
    for para in wd.text.split('\n') {
        let mut line = String::new();
        for word in para.split(' ') {
            let need = line.chars().count() + word.chars().count() + if line.is_empty() { 0 } else { 1 };
            if need > max_chars && !line.is_empty() {
                lines.push(core::mem::take(&mut line));
            }
            if !line.is_empty() { line.push(' '); }
            line.push_str(word);
            while line.chars().count() > max_chars {
                let rest: String = line.chars().skip(max_chars).collect();
                line = line.chars().take(max_chars).collect();
                lines.push(core::mem::replace(&mut line, rest));
            }
        }
        lines.push(line);
    }
    let max_lines = ((h - 60) / 19) as usize;
    let start = lines.len().saturating_sub(max_lines);
    let last = lines.len() - 1;
    for (i, l) in lines.iter().enumerate().skip(start) {
        let tw = s.ttext(16, y, l, Font::Small, TEXT);
        if focused && i == last && (sys.frame / 30) % 2 == 0 {
            s.rect(16 + tw + 1, y + 1, 2, 16, acc);
        }
        y += 19;
    }
}
