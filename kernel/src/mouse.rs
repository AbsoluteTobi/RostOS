//! PS/2-Maus (IRQ12): Bewegung und Tasten.

use crate::arch::{inb, outb};
use core::sync::atomic::{AtomicI32, AtomicU8, Ordering};

static DX: AtomicI32 = AtomicI32::new(0);
static DY: AtomicI32 = AtomicI32::new(0);
static BUTTONS: AtomicU8 = AtomicU8::new(0);
/// Tasten, die seit dem letzten Frame gedrueckt wurden (kurze Klicks gehen so nicht verloren)
static PRESSED: AtomicU8 = AtomicU8::new(0);

static CLICK_T: [core::sync::atomic::AtomicU64; 8] = [const { core::sync::atomic::AtomicU64::new(0) }; 8];
static CLICK_HEAD: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
static CLICK_TAIL: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
/// Anzahl Linksklicks seit dem letzten Frame (schneller Doppelklick in einem Frame)
static LEFT_CLICKS: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

fn set_buttons(b: u8) {
    let old = BUTTONS.swap(b, Ordering::Relaxed);
    PRESSED.fetch_or(b & !old & !1, Ordering::Relaxed);
    if b & 1 != 0 && old & 1 == 0 { LEFT_CLICKS.fetch_add(1, Ordering::Relaxed); }
    if b & 1 != 0 && old & 1 == 0 {
        // Zeitpunkt des Klicks merken (der Desktop verarbeitet ihn evtl. erst spaeter)
        let i = CLICK_HEAD.fetch_add(1, Ordering::Relaxed) as usize % 8;
        CLICK_T[i].store(crate::idt::ticks(), Ordering::Relaxed);
    }
}
static mut PACKET: [u8; 4] = [0; 4];
static mut CYCLE: usize = 0;
/// Paketlaenge: 3 (Standard) oder 4 (IntelliMouse mit Mausrad)
static mut PKT_LEN: usize = 3;
/// Mausrad: Summe seit dem letzten Frame (positiv = nach unten scrollen)
static WHEEL: AtomicI32 = AtomicI32::new(0);

/// Zaehler fuer Mausrad-Bewegungen (Anzeige in den Einstellungen)
pub static WHEEL_EVENTS: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

pub static WHEEL_SEEN: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
/// Hat die PS/2-Maus ein Mausrad gemeldet?
pub fn has_wheel() -> bool { unsafe { PKT_LEN == 4 } }

/// Mausrad-Bewegung einspeisen (z. B. von der USB-Maus); positiv = nach unten
pub fn inject_wheel(d: i32) { WHEEL.fetch_add(d, Ordering::Relaxed); WHEEL_EVENTS.fetch_add(1, Ordering::Relaxed); }

fn wait_write() {
    for _ in 0..100_000 {
        if unsafe { inb(0x64) } & 2 == 0 { return; }
    }
}

fn wait_read() -> bool {
    for _ in 0..100_000 {
        if unsafe { inb(0x64) } & 1 != 0 { return true; }
    }
    false
}

fn write_mouse(b: u8) {
    unsafe {
        wait_write();
        outb(0x64, 0xD4);
        wait_write();
        outb(0x60, b);
        if wait_read() { inb(0x60); } // ACK
    }
}

/// Maus einschalten (vor dem Aktivieren der Interrupts aufrufen)
pub unsafe fn init() {
    wait_write();
    outb(0x64, 0xA8); // zweiten PS/2-Port aktivieren
    wait_write();
    outb(0x64, 0x20); // Konfiguration lesen
    let mut cfg = if wait_read() { inb(0x60) } else { 0x47 };
    cfg |= 0x02; // IRQ12 an
    cfg &= !0x20; // Maus-Takt an
    wait_write();
    outb(0x64, 0x60);
    wait_write();
    outb(0x60, cfg);
    write_mouse(0xF6); // Standardwerte
    // IntelliMouse-Erkennung: Abtastrate 200, 100, 80 setzen, dann Kennung abfragen.
    // Antwortet die Maus mit 3, schickt sie 4-Byte-Pakete mit Mausrad.
    for r in [200u8, 100, 80] { write_mouse(0xF3); write_mouse(r); }
    write_mouse(0xF2);
    let id = if wait_read() { inb(0x60) } else { 0 };
    if id == 3 || id == 4 { PKT_LEN = 4; }
    write_mouse(0xF3); write_mouse(100); // normale Abtastrate
    write_mouse(0xF4); // Datenstrom an
}

/// Aus dem IRQ12-Handler
pub fn irq() {
    // Nur lesen, wenn wirklich ein Maus-Byte bereitliegt (sonst: Geister-Interrupt)
    let st = unsafe { inb(0x64) };
    if st & 0x21 != 0x21 {
        return;
    }
    let b = unsafe { inb(0x60) };
    unsafe {
        let c = &mut *core::ptr::addr_of_mut!(CYCLE);
        let p = &mut *core::ptr::addr_of_mut!(PACKET);
        if *c == 0 && b & 0x08 == 0 {
            return; // nicht synchron, Byte verwerfen
        }
        p[*c] = b;
        *c += 1;
        if *c == PKT_LEN {
            *c = 0;
            if PKT_LEN == 4 {
                // 4. Byte: Rad (bei Kennung 4 nur die unteren 4 Bit, mit Vorzeichen)
                let z = (((p[3] & 0x0F) as i8) << 4) >> 4;
                if z != 0 { WHEEL.fetch_add(z as i32, Ordering::Relaxed); WHEEL_EVENTS.fetch_add(1, Ordering::Relaxed); }
            }
            let f = p[0];
            if f & 0xC0 != 0 || f & 0x08 == 0 { return; } // Ueberlauf / kaputtes Paket
            let dx = p[1] as i32 - if f & 0x10 != 0 { 256 } else { 0 };
            let dy = p[2] as i32 - if f & 0x20 != 0 { 256 } else { 0 };
            DX.fetch_add(dx, Ordering::Relaxed);
            DY.fetch_add(dy, Ordering::Relaxed);
            set_buttons(f & 7);
        }
    }
}

pub struct Mouse {
    pub x: i32,
    pub y: i32,
    pub buttons: u8,
    prev: u8,
    /// Zeitpunkt (ms), zu dem der aktuelle Linksklick wirklich passiert ist
    pub press_time: u64,
    /// Mausrad seit dem letzten Frame (positiv = nach unten)
    pub wheel: i32,
    w: i32,
    h: i32,
}

/// Mausgeschwindigkeit 1..10 (5 = normal)
static SPEED: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(5);
pub fn speed() -> u32 { SPEED.load(Ordering::Relaxed) }
pub fn set_speed(v: u32) { SPEED.store(v.clamp(1, 10), Ordering::Relaxed); }
/// Faktor in Achteln: 1 -> 3/8 ... 5 -> 8/8 ... 10 -> 20/8
fn factor8() -> i32 { [3, 4, 5, 6, 8, 10, 12, 14, 17, 20][(speed() - 1) as usize] }
static mut REM: (i32, i32) = (0, 0);

impl Mouse {
    pub fn new(w: i32, h: i32) -> Self {
        Mouse { x: w / 2, y: h / 2, buttons: 0, prev: 0, press_time: 0, wheel: 0, w, h }
    }
    /// Einmal pro Frame aufrufen
    pub fn update(&mut self) {
        let f = factor8();
        let (rx, ry) = unsafe { REM };
        let tx = DX.swap(0, Ordering::Relaxed) * f + rx;
        let ty = DY.swap(0, Ordering::Relaxed) * f + ry;
        let (dx, dy) = (tx.div_euclid(8), ty.div_euclid(8));
        unsafe { REM = (tx.rem_euclid(8), ty.rem_euclid(8)); }
        self.x = (self.x + dx).clamp(0, self.w - 1);
        self.y = (self.y - dy).clamp(0, self.h - 1);
        self.prev = self.buttons;
        self.wheel = WHEEL.swap(0, Ordering::Relaxed);
        // Klick zwischen zwei Frames: einen Frame lang als gedrueckt melden.
        // War die Taste im letzten Frame schon unten (schneller Doppelklick), erst einen
        // Frame "losgelassen" melden, damit der zweite Klick als eigener Klick ankommt.
        let latched = PRESSED.swap(0, Ordering::Relaxed);
        let now = BUTTONS.load(Ordering::Relaxed);
        let mut b = (now & !1) | latched;
        // Linke Taste: jeder Klick wird ein eigener Druck-Frame (mit Loslass-Frame dazwischen)
        let clicks = LEFT_CLICKS.load(Ordering::Relaxed);
        if clicks > 0 {
            if self.prev & 1 == 0 {
                LEFT_CLICKS.fetch_sub(1, Ordering::Relaxed);
                b |= 1;
                let t = CLICK_TAIL.load(Ordering::Relaxed);
                if t != CLICK_HEAD.load(Ordering::Relaxed) {
                    self.press_time = CLICK_T[t as usize % 8].load(Ordering::Relaxed);
                    CLICK_TAIL.store(t.wrapping_add(1), Ordering::Relaxed);
                } else { self.press_time = crate::idt::ticks(); }
            } // sonst: diesen Frame losgelassen melden
        } else {
            b |= now & 1;
        }
        self.buttons = b;
    }
    pub fn left(&self) -> bool { self.buttons & 1 != 0 }
    pub fn left_pressed(&self) -> bool { self.buttons & 1 != 0 && self.prev & 1 == 0 }
    pub fn left_released(&self) -> bool { self.buttons & 1 == 0 && self.prev & 1 != 0 }
    /// Taste n (0 links, 1 rechts, 2 Mitte) gerade gedrueckt (true) bzw. losgelassen (false)?
    pub fn changed(&self, n: u8) -> Option<bool> { if (self.buttons ^ self.prev) >> n & 1 != 0 { Some(self.buttons >> n & 1 != 0) } else { None } }
    pub fn right_pressed(&self) -> bool { self.buttons & 2 != 0 && self.prev & 2 == 0 }
}

/// Bewegung von einer anderen Quelle (z. B. USB-Maus) einspeisen
pub fn inject(dx: i32, dy: i32, buttons: u8) {
    DX.fetch_add(dx, Ordering::Relaxed);
    DY.fetch_add(dy, Ordering::Relaxed);
    set_buttons(buttons);
}
