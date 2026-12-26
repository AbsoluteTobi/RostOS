//! Fenster eines Wayland-Programms (Linux). Der Wayland-Task im Kernel legt fertige Bilder
//! ab; dieses Fenster zeigt sie an und leitet Maus und Tastatur an das Programm weiter.

extern crate alloc;

use super::apps::{App, AppKind, Ev, WinReq};
use super::Sys;
use crate::gfx::{Font, Screen};
use crate::wayland::{self, Rect, WlInput};
use alloc::string::String;
use alloc::vec::Vec;

pub struct WlWin {
    key: u64,
    w: i32,
    h: i32,
    title: String,
    px: Vec<u32>,
    frame: u64,
    hover: bool,
    last: (i32, i32),
    gone: bool,
    focused: bool,
    /// gehaltene Tasten (Linux-Codes) und Feststelltaste
    held: Vec<u32>,
    caps: bool,
}

impl WlWin {
    pub fn new(key: u64) -> Self {
        let mut w = WlWin { key, w: 320, h: 200, title: String::from("Linux-Programm"), px: Vec::new(), frame: 0, hover: false, last: (-1, -1), gone: false, focused: false, held: Vec::new(), caps: false };
        w.pull();
        w
    }

    /// neues Bild und Titel holen
    fn pull(&mut self) {
        let key = self.key;
        let frame = self.frame;
        let px = &mut self.px;
        let got = wayland::with(|ws, _| ws.iter_mut().find(|x| x.key == key).map(|x| {
            if x.frame != frame {
                if px.len() != x.pixels.len() { px.clear(); px.extend_from_slice(&x.pixels); }
                else {
                    // nur den geaenderten Bereich abholen
                    let q = x.dirty;
                    for y in q.1..q.3 { let (a, b) = ((y * x.w + q.0) as usize, (y * x.w + q.2) as usize); px[a..b].copy_from_slice(&x.pixels[a..b]); }
                }
                x.dirty = Rect::EMPTY;
            }
            (x.w, x.h, if x.title != self.title { Some(x.title.clone()) } else { None }, x.frame, x.gone)
        }));
        match got {
            Some((w, h, t, f, gone)) => {
                if w > 0 && h > 0 { self.w = w; self.h = h; }
                if let Some(t) = t { self.title = t; }
                self.frame = f;
                self.gone = gone;
            }
            None => self.gone = true,
        }
    }

    fn point(&mut self, x: i32, y: i32) {
        if !self.hover { self.hover = true; self.send(WlInput::Enter(x, y)); self.last = (x, y); }
        else if (x, y) != self.last { self.last = (x, y); self.send(WlInput::Motion(x, y)); }
    }

    /// Umschalttasten (xkb): 1 Shift, 4 Strg, 8 Alt, 0x40 Super, 0x80 AltGr; eingerastet: 2 Feststell, 0x10 Num
    fn send_mods(&self) {
        let m = self.held.iter().fold(0, |m, k| m | match k { 42 | 54 => 1, 29 | 97 => 4, 56 => 8, 125 | 126 => 0x40, 100 => 0x80, _ => 0 });
        self.send(WlInput::Mods(m, 0x10 | if self.caps { 2 } else { 0 }));
    }

    fn send(&self, i: WlInput) {
        let key = self.key;
        wayland::with(|ws, _| if let Some(x) = ws.iter_mut().find(|x| x.key == key) { if x.input.len() < 256 { x.input.push_back(i); } });
    }
}

impl Drop for WlWin {
    fn drop(&mut self) {
        let key = self.key;
        // Programm bitten, das Fenster zu schliessen; Eintrag weg, wenn es schon fort ist
        wayland::with(|ws, _| {
            if let Some(x) = ws.iter_mut().find(|x| x.key == key) { x.close_req = true; }
            ws.retain(|x| !(x.key == key && x.gone));
        });
    }
}

impl App for WlWin {
    fn kind(&self) -> AppKind { AppKind::Program }
    fn size(&self) -> (i32, i32) { (self.w, self.h) }
    fn title(&self) -> Option<&str> { Some(&self.title) }
    fn finished(&self) -> bool { self.gone }
    fn resizable(&self) -> bool { true }
    fn raw_input(&self) -> bool { true }
    fn set_focused(&mut self, on: bool) {
        if on == self.focused { return; }
        self.focused = on;
        if !on {
            // gehaltene Tasten loslassen, sonst wiederholt das Programm sie endlos
            for k in core::mem::take(&mut self.held) { self.send(WlInput::Key(k, false)); }
            self.send_mods();
        }
        self.send(WlInput::Focus(on));
    }
    fn set_maximized(&mut self, on: bool) {
        let key = self.key;
        wayland::with(|ws, _| if let Some(x) = ws.iter_mut().find(|x| x.key == key) { x.maxed = on; });
    }
    fn take_request(&mut self) -> Option<WinReq> {
        let key = self.key;
        let r = wayland::with(|ws, _| ws.iter_mut().find(|x| x.key == key).map(|x| core::mem::replace(&mut x.req, 0))).unwrap_or(0);
        match r { r if r & 16 != 0 => Some(WinReq::Resize(r & 8 != 0, r & 2 != 0)), 1 => Some(WinReq::Move), 2 => Some(WinReq::Maximize), 3 => Some(WinReq::Unmaximize), 4 => Some(WinReq::Minimize), _ => None }
    }
    fn resize(&mut self, w: i32, h: i32) {
        let key = self.key;
        wayland::with(|ws, _| if let Some(x) = ws.iter_mut().find(|x| x.key == key) { x.want = (w.max(100), h.max(80)); });
    }

    fn draw(&mut self, s: &mut Screen, _sys: &mut Sys, mx: i32, my: i32) {
        self.pull();
        let (w, h) = (self.w, self.h);
        if self.px.len() == (w * h) as usize {
            // ARGB: durchsichtige Stellen zeigen den Fensterhintergrund (deckende werden kopiert)
            s.blit_premul(0, 0, w, h, &self.px);
        } else {
            s.rect(0, 0, w, h, 0x0B1020);
            s.ttext_center(0, h / 2 - 10, w, "Warte auf das erste Bild …", Font::Small, 0x8890A8);
        }
        // Maus: betreten / bewegen / verlassen
        let inside = mx >= 0 && my >= 0 && mx < w && my < h;
        if inside && !self.hover { self.hover = true; self.send(WlInput::Enter(mx, my)); self.last = (mx, my); }
        else if !inside && self.hover { self.hover = false; self.send(WlInput::Leave); }
        else if inside && (mx, my) != self.last { self.last = (mx, my); self.send(WlInput::Motion(mx, my)); }
    }

    fn event(&mut self, ev: Ev, _sys: &mut Sys) {
        match ev {
            Ev::Down(x, y) => {
                // erst die Position melden, sonst haelt das Programm den Klick fuer Ziehen
                self.point(x, y);
                self.send(WlInput::Button(0x110, true));
            }
            Ev::Drag(x, y) => self.point(x, y),
            Ev::Up => self.send(WlInput::Button(0x110, false)),
            Ev::Button(n, down, x, y) => { self.point(x, y); self.send(WlInput::Button(0x110 + n as u32, down)); }
            Ev::Scroll(d, _, _) => self.send(WlInput::Scroll(d)),
            // Tasten so, wie sie gedrueckt werden: Zeichen macht das Programm selbst daraus
            Ev::Raw(code, down) => {
                if down { if self.held.contains(&code) { return; } self.held.push(code); if code == 58 { self.caps = !self.caps; } }
                else if !self.held.contains(&code) { return; } else { self.held.retain(|&k| k != code); }
                self.send(WlInput::Key(code, down));
                if matches!(code, 42 | 54 | 29 | 97 | 56 | 100 | 125 | 126 | 58) { self.send_mods(); }
            }
            _ => {}
        }
    }
}
