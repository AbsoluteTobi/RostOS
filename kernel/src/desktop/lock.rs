//! Bildschirmschoner und Sperrbildschirm.
//!
//! Nach der eingestellten Leerlaufzeit (oder ueber "Sperren") zeigt RostOS das
//! Wallpaper bildschirmfuellend mit grosser Uhr. Ist eine PIN gesetzt, muss sie
//! zum Entsperren eingegeben werden.

extern crate alloc;

use super::prefs;
use super::ui::{TEXT, TEXT_DIM};
use super::{wallpaper, Sys};
use crate::font;
use crate::gfx::Screen;
use crate::idt::ticks;
use crate::rtc;
use alloc::format;
use alloc::string::String;

pub struct Lock {
    /// PIN-Eingabe sichtbar
    asking: bool,
    input: String,
    wrong_until: u64,
    last_act: u64,
    shake: u64,
}

/// Fehlversuche (bleiben ueber neue Sperrbildschirme hinweg erhalten) und Wartezeit danach
static FAILS: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
static BLOCKED_UNTIL: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

pub enum Res { Stay, Unlock }

impl Lock {
    pub fn new() -> Lock {
        Lock { asking: false, input: String::new(), wrong_until: 0, last_act: ticks(), shake: 0 }
    }

    /// Eingabe verarbeiten (Zeichen, Enter, Ruecktaste, Klick/Bewegung)
    pub fn input(&mut self, chars: &[char], activity: bool, esc: bool) -> Res {
        let now = ticks();
        if activity || !chars.is_empty() { self.last_act = now; }
        if !prefs::has_pin() {
            return if activity || !chars.is_empty() { Res::Unlock } else { Res::Stay };
        }
        if !self.asking {
            if activity || !chars.is_empty() {
                self.asking = true;
                // erste Taste schon als Ziffer werten
                for &c in chars { if c.is_ascii_digit() && self.input.len() < 8 { self.input.push(c); } }
            }
            return Res::Stay;
        }
        if esc { self.input.clear(); self.asking = false; return Res::Stay; }
        for &c in chars {
            match c {
                '\x08' => { self.input.pop(); }
                '\n' => {
                    use core::sync::atomic::Ordering::Relaxed;
                    if now < BLOCKED_UNTIL.load(Relaxed) { self.input.clear(); continue; }
                    if prefs::check_pin(&self.input) { FAILS.store(0, Relaxed); return Res::Unlock; }
                    // ab dem 3. Fehlversuch warten: 5 s, 10 s, 20 s ... hoechstens 5 Minuten
                    let n = FAILS.fetch_add(1, Relaxed) + 1;
                    if n >= 3 {
                        let wait = (5_000u64 << (n - 3).min(6)).min(300_000);
                        BLOCKED_UNTIL.store(ticks() + wait, Relaxed);
                    }
                    self.input.clear();
                    self.wrong_until = now + 1500;
                    self.shake = now;
                    crate::sound::sfx(crate::sound::Sfx::Die);
                }
                c if c.is_ascii_digit() && self.input.len() < 8 => self.input.push(c),
                _ => {}
            }
        }
        // nach 20 Sekunden ohne Eingabe wieder nur die Uhr zeigen
        if now - self.last_act > 20_000 { self.asking = false; self.input.clear(); }
        Res::Stay
    }

    pub fn draw(&self, s: &mut Screen, sys: &Sys) {
        let (w, h) = (sys.w, sys.h);
        wallpaper::render(s, &sys.wp, 0, 0, w, h, sys.t);
        // abdunkeln, damit die Uhr gut lesbar ist
        s.rect_a(0, 0, w, h, 0x000000, if self.asking { 150 } else { 70 });
        let acc = sys.accent;
        let t = &sys.time;
        let hour = prefs::shift_hour(t.hour);
        let time = format!("{:02}:{:02}", hour, t.min);
        let big = (h / 6).clamp(64, 200) as u16;
        let tw = font::width(&time, big, true);
        let cy = if self.asking { h / 2 - big as i32 - 40 } else { h / 2 - big as i32 / 2 - 30 };
        font::draw(s, (w - tw) / 2 + 3, cy + 4, &time, big, true, 0x000000);
        font::draw(s, (w - tw) / 2, cy, &time, big, true, TEXT);
        let wd = rtc::weekday(t.year, t.month.max(1), t.day.max(1));
        let date = format!("{}, {}. {}", rtc::WEEKDAYS_LONG[wd as usize], t.day, rtc::MONTHS[(t.month.max(1) - 1) as usize]);
        let ds = (big / 5).max(18);
        let dw = font::width(&date, ds, false);
        font::draw(s, (w - dw) / 2, cy + big as i32 + 10, &date, ds, false, TEXT);

        if self.asking {
            let now = ticks();
            let off = if now - self.shake < 400 { (((now - self.shake) / 40) as i32 % 2 * 2 - 1) * 10 } else { 0 };
            let by = h / 2 + 40;
            let blocked = BLOCKED_UNTIL.load(core::sync::atomic::Ordering::Relaxed);
            let wait_txt;
            let label = if now < blocked {
                wait_txt = format!("Zu viele Fehlversuche – bitte {} s warten", (blocked - now + 999) / 1000);
                wait_txt.as_str()
            } else if now < self.wrong_until { "Falsche PIN" } else { "PIN eingeben" };
            let lw = font::width(label, 18, false);
            font::draw(s, (w - lw) / 2, by, label, 18, false, if now < self.wrong_until || now < blocked { super::ui::DANGER } else { TEXT_DIM });
            let n = self.input.len().max(4) as i32;
            let total = n * 34;
            for i in 0..n {
                let x = (w - total) / 2 + i * 34 + 17 + off;
                if (i as usize) < self.input.len() { s.circle(x, by + 52, 9, acc); }
                else { s.ring(x, by + 52, 9, acc, 160); }
            }
            let hint = "Ziffern tippen, Enter zum Entsperren";
            let hw = font::width(hint, 14, false);
            font::draw(s, (w - hw) / 2, by + 86, hint, 14, false, TEXT_DIM);
        } else {
            let hint = if prefs::has_pin() { "Taste drücken zum Entsperren" } else { "Taste drücken oder Maus bewegen" };
            let hw = font::width(hint, 15, false);
            let a = (128.0 + 100.0 * libm::sinf(sys.t * 1.5)) as u32;
            font::draw(s, (w - hw) / 2, h - 80, hint, 15, false, crate::gfx::blend(0x000000, TEXT, a));
        }
    }
}
