//! Desktop-Zustand dauerhaft in RostFS speichern.
//!
//! Datei: /system/desktop.cfg (Klartext, eine Einstellung pro Zeile).
//! Der Desktop baut den Text alle 2 Sekunden neu; nur wenn er sich geaendert
//! hat, wird geschrieben. RostFS schreibt per Copy-on-Write, ein Absturz
//! mitten im Speichern hinterlaesst also immer die alte oder die neue Fassung.

extern crate alloc;

use super::wallpaper::{Layer, Wallpaper, ALL_FX};
use super::widgets::{Kind, Widget};
use super::{ui, Desktop};
use crate::fs;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::Ordering;

pub const PATH: &str = "/system/desktop.cfg";

fn kind_name(k: Kind) -> &'static str {
    match k {
        Kind::Clock => "uhr",
        Kind::Calendar => "kalender",
        Kind::System => "system",
        Kind::Note => "notiz",
    }
}

fn kind_from(s: &str) -> Option<Kind> {
    Some(match s {
        "uhr" => Kind::Clock,
        "kalender" => Kind::Calendar,
        "system" => Kind::System,
        "notiz" => Kind::Note,
        _ => return None,
    })
}

fn escape(s: &str) -> String {
    let mut o = String::new();
    for c in s.chars() {
        match c {
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            '|' => o.push_str("\\p"),
            c => o.push(c),
        }
    }
    o
}

fn unescape(s: &str) -> String {
    let mut o = String::new();
    let mut it = s.chars();
    while let Some(c) = it.next() {
        if c == '\\' {
            match it.next() {
                Some('n') => o.push('\n'),
                Some('p') => o.push('|'),
                Some(x) => o.push(x),
                None => {}
            }
        } else {
            o.push(c);
        }
    }
    o
}

fn wp_line(w: &Wallpaper) -> String {
    let mut s = escape(&w.name);
    for l in w.layers.iter() {
        s.push_str(&format!("|{},{:06X},{:06X},{},{},{}", l.fx.index(), l.c1, l.c2, l.speed, l.density, l.on as u8));
    }
    s
}

fn wp_parse(s: &str, custom: bool) -> Option<Wallpaper> {
    let mut parts = s.split('|');
    let name = unescape(parts.next()?);
    let mut layers = [Layer::off(); 4];
    for l in layers.iter_mut() {
        let p: Vec<&str> = parts.next()?.split(',').collect();
        if p.len() != 6 { return None; }
        let fx = *ALL_FX.get(p[0].parse::<usize>().ok()?)?;
        *l = Layer {
            fx,
            c1: u32::from_str_radix(p[1], 16).ok()? & 0xFFFFFF,
            c2: u32::from_str_radix(p[2], 16).ok()? & 0xFFFFFF,
            speed: p[3].parse::<u8>().ok()?.clamp(1, 10),
            density: p[4].parse::<u8>().ok()?.clamp(1, 10),
            on: p[5] == "1",
        };
    }
    Some(Wallpaper { name, layers, custom })
}

impl Desktop {
    /// Aktuellen Zustand als Text
    pub(super) fn serialize(&self) -> String {
        let mut s = String::from("# RostOS Desktop-Einstellungen (wird automatisch geschrieben)\n");
        s.push_str(&format!("akzent={:06X}\n", self.sys.accent));
        s.push_str(&format!("animation={}\n", self.sys.animate as u8));
        s.push_str(&format!("lautstaerke={}\n", crate::sound::volume()));
        s.push_str(&format!("effekte={}\n", crate::sound::EFFECTS.load(Ordering::Relaxed) as u8));
        for w in self.sys.wallpapers.iter().filter(|w| w.custom) {
            s.push_str(&format!("eigenes={}\n", wp_line(w)));
        }
        s.push_str(&format!("wallpaper={}\n", wp_line(&self.sys.wp)));
        s.push_str(&format!("bildschirm={},{}\n", self.sys.w, self.sys.h));
        super::prefs::serialize(&mut s);
        for wd in self.widgets.iter() {
            s.push_str(&format!("widget={},{},{}", kind_name(wd.kind), wd.x, wd.y));
            if wd.kind == Kind::Note {
                s.push_str(&format!(",{}", escape(&wd.text)));
            }
            s.push('\n');
        }
        s
    }

    /// Gespeicherten Zustand laden. Gibt true zurueck, wenn eine Datei da war.
    pub(super) fn load_state(&mut self) -> bool {
        if !fs::mounted() { return false; }
        let Ok(data) = fs::read(PATH) else { return false };
        let Ok(text) = core::str::from_utf8(&data) else { return false };
        let (w, h) = (self.sys.w, self.sys.h);
        let (mut ow, mut oh) = (w, h);
        let mut widgets: Vec<Widget> = Vec::new();
        let mut any_widget_line = false;
        for line in text.lines() {
            let Some((key, val)) = line.split_once('=') else { continue };
            match key {
                "akzent" => {
                    if let Ok(c) = u32::from_str_radix(val, 16) {
                        // nur bekannte Akzentfarben zulassen
                        if ui::ACCENTS.iter().any(|(a, _)| *a == c) { self.sys.accent = c; }
                    }
                }
                "animation" => self.sys.animate = val == "1",
                "lautstaerke" => {
                    if let Ok(v) = val.parse::<u32>() { crate::sound::set_volume(v.min(10)); }
                }
                "effekte" => crate::sound::EFFECTS.store(val == "1", Ordering::Relaxed),
                "eigenes" => {
                    if let Some(wp) = wp_parse(val, true) {
                        if !self.sys.wallpapers.iter().any(|x| x.name == wp.name) {
                            self.sys.wallpapers.push(wp);
                        }
                    }
                }
                "wallpaper" => {
                    if let Some(mut wp) = wp_parse(val, false) {
                        wp.custom = self.sys.wallpapers.iter().any(|x| x.custom && x.name == wp.name);
                        self.sys.wp = wp;
                    }
                }
                "bildschirm" => {
                    if let Some((a, b)) = val.split_once(',') {
                        ow = a.parse().unwrap_or(w).max(1);
                        oh = b.parse().unwrap_or(h).max(1);
                    }
                }
                "widget" => {
                    any_widget_line = true;
                    let mut p = val.splitn(4, ',');
                    let (Some(k), Some(x), Some(y)) = (p.next(), p.next(), p.next()) else { continue };
                    let Some(kind) = kind_from(k) else { continue };
                    let (Ok(mut x), Ok(mut y)) = (x.parse::<i32>(), y.parse::<i32>()) else { continue };
                    let mut wd = Widget::new(kind, 0, 0);
                    let (ww, wh) = wd.size();
                    // andere Aufloesung (z. B. BIOS 800x600 -> UEFI 1024x768): rechts/unten verankert halten
                    if ow != w && x + ww / 2 > ow / 2 { x += w - ow; }
                    if oh != h && y + wh / 2 > oh / 2 { y += h - oh; }
                    wd.x = x.clamp(0, (w - ww).max(0));
                    wd.y = y.clamp(32, (h - wh - 70).max(32));
                    if kind == Kind::Note {
                        wd.text = p.next().map(unescape).unwrap_or_default();
                    }
                    widgets.push(wd);
                }
                k => { super::prefs::load(k, val); }
            }
        }
        if any_widget_line { self.widgets = widgets; }
        self.saved_cfg = self.serialize();
        true
    }

    /// Alle 2 Sekunden aufrufen: schreibt nur bei Aenderungen
    pub(super) fn autosave(&mut self) {
        if !fs::mounted() { return; }
        let now = self.serialize();
        if now == self.saved_cfg { return; }
        if !fs::is_dir("/system") { let _ = fs::mkdir("/system"); }
        match fs::write(PATH, now.as_bytes()) {
            Ok(()) => { self.saved_cfg = now; self.save_count += 1; }
            Err(e) => {
                // nicht jede 2 Sekunden erneut melden
                if !self.save_failed {
                    self.sys.toast(&format!("Speichern fehlgeschlagen: {}", e));
                    self.save_failed = true;
                }
                self.saved_cfg = now;
            }
        }
    }
}
