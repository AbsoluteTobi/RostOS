//! Fenster eines Programms (.rapp). Das Programm zeichnet selbst in seinen
//! Pixelpuffer; der Desktop zeigt ihn an und leitet Tastatur und Maus weiter.
//! Wird das Fenster geschlossen, wird das Programm beendet.

extern crate alloc;

use super::apps::{App, AppKind, Ev};
use super::Sys;
use crate::gfx::{Font, Screen};
use crate::proc;
use alloc::string::String;

pub struct ProgWin {
    pub win: u32,
    pid: u32,
    w: i32,
    h: i32,
    title: String,
}

impl ProgWin {
    pub fn new(win: u32) -> Option<Self> {
        proc::with_window(win, |p| ProgWin { win, pid: p.pid, w: p.w as i32, h: p.h as i32, title: p.title.clone() })
    }
}

impl Drop for ProgWin {
    fn drop(&mut self) {
        proc::kill(self.pid);
    }
}

impl App for ProgWin {
    fn kind(&self) -> AppKind { AppKind::Program }
    fn size(&self) -> (i32, i32) { (self.w, self.h) }
    fn title(&self) -> Option<&str> { Some(&self.title) }
    fn finished(&self) -> bool { proc::with_window(self.win, |_| ()).is_none() }

    fn draw(&mut self, s: &mut Screen, _sys: &mut Sys, _mx: i32, _my: i32) {
        let (w, h) = (self.w, self.h);
        let shown = proc::with_window(self.win, |p| s.blit(0, 0, w, h, &p.px));
        if shown.is_none() {
            s.rect(0, 0, w, h, 0x101018);
            s.ttext_center(0, h / 2 - 10, w, "Programm beendet", Font::Small, 0x8890A8);
        }
    }

    fn event(&mut self, ev: Ev, _sys: &mut Sys) {
        let e = match ev {
            Ev::Char(c) => [1, c as u32, 0, 0],
            Ev::Key(k) => [2, k as u32, 0, 0],
            Ev::Down(x, y) => [3, 0, x as u32, y as u32],
            _ => return,
        };
        proc::with_window(self.win, |p| p.push_event(e));
    }
}
