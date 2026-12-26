//! Tastatur (Scancode-Set 1, per IRQ1) mit deutschem Layout (QWERTZ).

use core::sync::atomic::{AtomicU8, AtomicUsize, Ordering};

// Ringpuffer: der Tastatur-Interrupt schreibt, die Oberflaeche liest
static RING: [AtomicU8; 256] = [const { AtomicU8::new(0) }; 256];
static HEAD: AtomicUsize = AtomicUsize::new(0);
static TAIL: AtomicUsize = AtomicUsize::new(0);

/// Wird vom Tastatur-Interrupt (IRQ1) aufgerufen
pub fn irq_push(sc: u8) {
    let h = HEAD.load(Ordering::Relaxed);
    let next = (h + 1) % 256;
    if next != TAIL.load(Ordering::Acquire) {
        RING[h].store(sc, Ordering::Relaxed);
        HEAD.store(next, Ordering::Release);
    }
}

fn pop() -> Option<u8> {
    let t = TAIL.load(Ordering::Relaxed);
    if t == HEAD.load(Ordering::Acquire) {
        return None;
    }
    let sc = RING[t].load(Ordering::Relaxed);
    TAIL.store((t + 1) % 256, Ordering::Release);
    Some(sc)
}

pub const ESC: u8 = 0x01;
pub const BACKSPACE: u8 = 0x0E;
pub const TAB: u8 = 0x0F;
pub const ENTER: u8 = 0x1C;
pub const SPACE: u8 = 0x39;
pub const W: u8 = 0x11;
pub const A: u8 = 0x1E;
pub const S: u8 = 0x1F;
pub const D: u8 = 0x20;
pub const P: u8 = 0x19;
pub const UP: u8 = 0x48;
pub const DOWN: u8 = 0x50;
pub const LEFT: u8 = 0x4B;
pub const RIGHT: u8 = 0x4D;
pub const HOME: u8 = 0x47;
pub const PGUP: u8 = 0x49;
pub const END: u8 = 0x4F;
pub const PGDN: u8 = 0x51;
pub const DELETE: u8 = 0x53;
pub const F5: u8 = 0x3F;
const LSHIFT: u8 = 0x2A;
const RSHIFT: u8 = 0x36;
pub const ALT: u8 = 0x38;
pub const CTRL: u8 = 0x1D;

// Deutsches Layout: Index = Scancode
const NORMAL: &str = "\0\x1b1234567890ß´\x08\tqwertzuiopü+\n\0asdfghjklöä^\0#yxcvbnm,.-\0*\0 ";
const SHIFTED: &str = "\0\x1b!\"§$%&/()=?`\x08\tQWERTZUIOPÜ*\n\0ASDFGHJKLÖÄ°\0'YXCVBNM;:_\0*\0 ";

fn layout_char(table: &str, sc: u8) -> Option<char> {
    let c = table.chars().nth(sc as usize)?;
    if c == '\0' { None } else { Some(c) }
}

fn altgr_char(sc: u8) -> Option<char> {
    Some(match sc {
        0x10 => '@',
        0x08 => '{',
        0x09 => '[',
        0x0A => ']',
        0x0B => '}',
        0x0C => '\\',
        0x1B => '~',
        0x56 => '|',
        _ => return None,
    })
}

/// Scancode (Satz 1) -> Linux-Tastencode. Ohne E0 sind beide gleich.
fn evdev(code: u8, e0: bool) -> Option<u8> {
    if !e0 { return if (1..=88).contains(&code) { Some(code) } else { None }; }
    Some(match code {
        0x1C => 96, 0x1D => 97, 0x35 => 98, 0x37 => 99, 0x38 => 100,
        0x47 => 102, 0x48 => 103, 0x49 => 104, 0x4B => 105, 0x4D => 106, 0x4F => 107,
        0x50 => 108, 0x51 => 109, 0x52 => 110, 0x53 => 111, 0x5B => 125, 0x5C => 126, 0x5D => 127,
        _ => return None,
    })
}

pub struct Keyboard {
    down: [bool; 128],
    pressed: [bool; 128],
    e0: bool,
    altgr: bool,
    typed: [char; 64],
    ntyped: usize,
    /// Tasten dieses Frames als Linux-Code (evdev): (Code, gedrueckt)
    raw: [(u8, bool); 64],
    nraw: usize,
    /// noch zu ueberspringende Codes (Pause-Taste: E1 1D 45)
    skip: u8,
    combo: Option<(u8, bool)>, // Taste, die mit Strg+Alt gedrueckt wurde (+ Umschalt?)
}

impl Keyboard {
    pub fn new() -> Self {
        Keyboard { down: [false; 128], pressed: [false; 128], e0: false, altgr: false, typed: ['\0'; 64], ntyped: 0, raw: [(0, false); 64], nraw: 0, skip: 0, combo: None }
    }

    /// Verarbeitet alle Scancodes aus dem Interrupt-Puffer
    pub fn poll(&mut self) {
        while let Some(sc) = pop() {
            if sc == 0xE1 { self.skip = 2; continue; }
            if self.skip > 0 { self.skip -= 1; continue; }
            if sc == 0xE0 {
                self.e0 = true;
                continue;
            }
            let e0 = core::mem::replace(&mut self.e0, false);
            let make = sc & 0x80 == 0;
            let code = sc & 0x7F;
            if let Some(c) = evdev(code, e0) { if self.nraw < self.raw.len() { self.raw[self.nraw] = (c, make); self.nraw += 1; } }
            if e0 && code == ALT {
                self.altgr = make;
                continue;
            }
            if make && !self.down[code as usize] {
                self.pressed[code as usize] = true;
                // Kombination im Moment des Drueckens merken (die Zusatztasten
                // koennen bis zur Auswertung schon wieder losgelassen sein)
                if self.down[CTRL as usize] && (self.down[ALT as usize] || self.altgr) {
                    self.combo = Some((code, self.shift()));
                }
            }
            if make && !e0 {
                self.translate(code);
            }
            self.down[code as usize] = make;
        }
    }

    fn translate(&mut self, code: u8) {
        // Strg+C: Steuerzeichen 0x03 (Terminal: laufendes Programm unterbrechen)
        if self.down[CTRL as usize] && !self.down[ALT as usize] && code == 0x2E {
            if self.ntyped < self.typed.len() { self.typed[self.ntyped] = '\x03'; self.ntyped += 1; }
            return;
        }
        // Strg+D: 0x04 (Eingabeende im Terminal)
        if self.down[CTRL as usize] && !self.down[ALT as usize] && code == 0x20 {
            if self.ntyped < self.typed.len() { self.typed[self.ntyped] = '\x04'; self.ntyped += 1; }
            return;
        }
        if self.down[CTRL as usize] || (self.down[ALT as usize] && !self.altgr) {
            return;
        }
        let c = if self.altgr {
            altgr_char(code)
        } else if code == 0x56 {
            Some(if self.shift() { '>' } else { '<' })
        } else if self.shift() {
            layout_char(SHIFTED, code)
        } else {
            layout_char(NORMAL, code)
        };
        // Enter und Ruecktaste in der richtigen Reihenfolge mitliefern
        let c = match code {
            ENTER => Some('\n'),
            BACKSPACE => Some('\x08'),
            _ => c,
        };
        if let Some(c) = c {
            if ((c as u32) >= 32 || c == '\n' || c == '\x08') && self.ntyped < self.typed.len() {
                self.typed[self.ntyped] = c;
                self.ntyped += 1;
            }
        }
    }

    /// Mit Strg+Alt gedrueckte Taste in diesem Frame: (Tastencode, Umschalt gehalten)
    pub fn combo(&self) -> Option<(u8, bool)> {
        self.combo
    }

    pub fn shift(&self) -> bool {
        self.down[LSHIFT as usize] || self.down[RSHIFT as usize]
    }

    /// Wird am Ende jedes Frames aufgerufen.
    pub fn end_frame(&mut self) {
        self.pressed = [false; 128];
        self.combo = None;
        self.ntyped = 0;
        self.nraw = 0;
    }

    /// Gedrueckte und losgelassene Tasten dieses Frames (Linux-Codes)
    pub fn raw(&self) -> &[(u8, bool)] {
        &self.raw[..self.nraw]
    }

    /// Taste wird gerade gehalten
    pub fn held(&self, k: u8) -> bool {
        self.down[k as usize]
    }

    /// Taste wurde in diesem Frame neu gedrueckt
    pub fn hit(&self, k: u8) -> bool {
        self.pressed[k as usize]
    }

    /// In diesem Frame getippte Zeichen
    pub fn typed(&self) -> &[char] {
        &self.typed[..self.ntyped]
    }
}
