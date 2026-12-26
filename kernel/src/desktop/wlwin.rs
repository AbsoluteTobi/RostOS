//! Fenster eines Wayland-Programms (Linux). Der Wayland-Task im Kernel legt fertige Bilder
//! ab; dieses Fenster zeigt sie an und leitet Maus und Tastatur an das Programm weiter.

extern crate alloc;

use super::apps::{App, AppKind, Ev, WinReq};
use super::Sys;
use crate::gfx::{Font, Screen};
use crate::wayland::{self, WlInput};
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
}

impl WlWin {
    pub fn new(key: u64) -> Self {
        let mut w = WlWin { key, w: 320, h: 200, title: String::from("Linux-Programm"), px: Vec::new(), frame: 0, hover: false, last: (-1, -1), gone: false };
        w.pull();
        // Fokus fuer die Tastatur
        wayland::with(|ws, _| if let Some(x) = ws.iter_mut().find(|x| x.key == key) { x.input.push_back(WlInput::Focus(true)); });
        w
    }

    /// neues Bild und Titel holen
    fn pull(&mut self) {
        let key = self.key;
        let frame = self.frame;
        let got = wayland::with(|ws, _| ws.iter().find(|x| x.key == key).map(|x| {
            let px = if x.frame != frame { Some(x.pixels.clone()) } else { None };
            (x.w, x.h, x.title.clone(), x.frame, px, x.gone)
        }));
        match got {
            Some((w, h, t, f, px, gone)) => {
                if w > 0 && h > 0 { self.w = w; self.h = h; }
                self.title = t;
                if let Some(p) = px { self.px = p; self.frame = f; }
                self.gone = gone;
            }
            None => self.gone = true,
        }
    }

    fn point(&mut self, x: i32, y: i32) {
        if !self.hover { self.hover = true; self.send(WlInput::Enter(x, y)); self.last = (x, y); }
        else if (x, y) != self.last { self.last = (x, y); self.send(WlInput::Motion(x, y)); }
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

/// Linux-Tastencode (evdev) fuer ein Zeichen
fn keycode(c: char) -> Option<u32> {
    const ROW1: &str = "qwertzuiop";
    const ROW2: &str = "asdfghjkl";
    const ROW3: &str = "yxcvbnm";
    let l = c.to_ascii_lowercase();
    if let Some(i) = ROW1.find(l) { return Some([16, 17, 18, 19, 20, 44, 22, 23, 24, 25][i]); }
    if let Some(i) = ROW2.find(l) { return Some(30 + i as u32); }
    if let Some(i) = ROW3.find(l) { return Some([21, 45, 46, 47, 48, 49, 50][i]); }
    match c {
        '1'..='9' => Some(2 + (c as u32 - '1' as u32)),
        '0' => Some(11),
        ' ' => Some(57),
        '\n' => Some(28),
        '\x08' => Some(14),
        '\x1b' => Some(1),
        '\t' => Some(15),
        _ => None,
    }
}

impl App for WlWin {
    fn kind(&self) -> AppKind { AppKind::Program }
    fn size(&self) -> (i32, i32) { (self.w, self.h) }
    fn title(&self) -> Option<&str> { Some(&self.title) }
    fn finished(&self) -> bool { self.gone }
    fn resizable(&self) -> bool { true }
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
            s.blit_alpha(0, 0, w, h, &self.px);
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
                self.send(WlInput::Button(true));
            }
            Ev::Drag(x, y) => self.point(x, y),
            Ev::Up => self.send(WlInput::Button(false)),
            Ev::Scroll(d, _, _) => self.send(WlInput::Scroll(d)),
            Ev::Char(c) => {
                // Deutsche Tastatur: Taste (Linux-Code) + Umschalt (1) bzw. AltGr (0x80 = Mod5)
                let (code, mods): (Option<u32>, u32) = match c {
                    'A'..='Z' => (keycode(c.to_ascii_lowercase()), 1),
                    '!' => (Some(2), 1), '"' => (Some(3), 1), '§' => (Some(4), 1), '$' => (Some(5), 1), '%' => (Some(6), 1),
                    '&' => (Some(7), 1), '/' => (Some(8), 1), '(' => (Some(9), 1), ')' => (Some(10), 1), '=' => (Some(11), 1),
                    '?' => (Some(12), 1), '`' => (Some(13), 1), '°' => (Some(41), 1),
                    '_' => (Some(53), 1), ':' => (Some(52), 1), ';' => (Some(51), 1), '*' => (Some(27), 1),
                    '\'' => (Some(43), 1), '>' => (Some(86), 1), 'Ä' => (Some(40), 1), 'Ö' => (Some(39), 1), 'Ü' => (Some(26), 1),
                    '-' => (Some(53), 0), '.' => (Some(52), 0), ',' => (Some(51), 0), '+' => (Some(27), 0), '#' => (Some(43), 0),
                    '<' => (Some(86), 0), 'ä' => (Some(40), 0), 'ö' => (Some(39), 0), 'ü' => (Some(26), 0), 'ß' => (Some(12), 0),
                    '^' => (Some(41), 0), '´' => (Some(13), 0),
                    // AltGr
                    '@' => (Some(16), 0x80), '€' => (Some(18), 0x80), '{' => (Some(8), 0x80), '[' => (Some(9), 0x80),
                    ']' => (Some(10), 0x80), '}' => (Some(11), 0x80), '\\' => (Some(12), 0x80), '~' => (Some(27), 0x80),
                    '|' => (Some(86), 0x80), '²' => (Some(3), 0x80), '³' => (Some(4), 0x80), 'µ' => (Some(50), 0x80),
                    // Strg+Buchstabe (Steuerzeichen 1..26): Taste mit Control (4)
                    '\x01'..='\x1a' if !matches!(c, '\x08' | '\x09' | '\x0a' | '\x0d') => (keycode((b'a' + c as u8 - 1) as char), 4),
                    _ => (keycode(c), 0),
                };
                if let Some(k) = code {
                    if mods != 0 { self.send(WlInput::Mods(mods)); }
                    self.send(WlInput::Key(k, true));
                    self.send(WlInput::Key(k, false));
                    if mods != 0 { self.send(WlInput::Mods(0)); }
                }
            }
            Ev::Key(k) => {
                let code = match k { crate::input::UP => 103, crate::input::DOWN => 108, crate::input::LEFT => 105, crate::input::RIGHT => 106, crate::input::ESC => 1, crate::input::ENTER => 28, crate::input::BACKSPACE => 14, _ => 0 };
                if code != 0 { self.send(WlInput::Key(code, true)); self.send(WlInput::Key(code, false)); }
            }
            _ => {}
        }
    }
}
