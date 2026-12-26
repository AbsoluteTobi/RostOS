//! rapp – Laufzeitbibliothek fuer RostOS-Programme (.rapp)
//!
//! Ein Programm ist ein #![no_std]-Rust-Programm mit `_start`. Alles, was es vom
//! System will, geht ueber Systemaufrufe (`int 0x80`). Beispiel:
//!
//! ```ignore
//! #![no_std]
//! #![no_main]
//! use rapp::*;
//! #[no_mangle]
//! pub extern "C" fn _start() -> ! {
//!     println!("Hallo RostOS!");
//!     exit(0)
//! }
//! ```

#![no_std]

use core::arch::asm;
use core::fmt;

#[inline]
pub fn sys(n: u64, a: u64, b: u64, c: u64, d: u64) -> u64 {
    let r: u64;
    unsafe {
        asm!("int 0x80", inlateout("rax") n => r, in("rdi") a, in("rsi") b, in("rdx") c, in("r10") d, options(nostack));
    }
    r
}

pub const FEHLER: u64 = u64::MAX;

/// Programm beenden
pub fn exit(code: i32) -> ! {
    sys(0, code as i64 as u64, 0, 0, 0);
    loop {}
}

/// Text ausgeben (erscheint im Terminal, das das Programm gestartet hat)
pub fn print(s: &str) {
    sys(1, s.as_ptr() as u64, s.len() as u64, 0, 0);
}

/// Schlafen (Millisekunden); andere Programme laufen in der Zeit weiter
pub fn sleep(ms: u64) {
    sys(2, ms, 0, 0, 0);
}

/// Millisekunden seit dem Start von RostOS
pub fn time_ms() -> u64 {
    sys(3, 0, 0, 0, 0)
}

/// Zufallszahl
pub fn random() -> u64 {
    sys(10, 0, 0, 0, 0)
}

/// Rechenzeit freiwillig abgeben
pub fn yield_now() {
    sys(11, 0, 0, 0, 0);
}

/// Mehr Speicher anfordern; liefert die Startadresse des neuen Bereichs
pub fn more_memory(bytes: usize) -> Option<*mut u8> {
    let r = sys(4, bytes as u64, 0, 0, 0);
    if r == FEHLER { None } else { Some(r as *mut u8) }
}

/// Datei lesen (in RostFS); liefert die Anzahl gelesener Bytes
pub fn file_read(path: &str, buf: &mut [u8]) -> Option<usize> {
    let r = sys(5, path.as_ptr() as u64, path.len() as u64, buf.as_mut_ptr() as u64, buf.len() as u64);
    if r == FEHLER { None } else { Some(r as usize) }
}

/// Datei schreiben (legt sie an oder ersetzt sie)
pub fn file_write(path: &str, data: &[u8]) -> bool {
    sys(6, path.as_ptr() as u64, path.len() as u64, data.as_ptr() as u64, data.len() as u64) != FEHLER
}

pub struct Out;

impl fmt::Write for Out {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        print(s);
        Ok(())
    }
}

#[macro_export]
macro_rules! println {
    () => { $crate::print("\n") };
    ($($t:tt)*) => {{
        use core::fmt::Write;
        let _ = write!($crate::Out, $($t)*);
        $crate::print("\n");
    }};
}

// ------------------------------------------------------------------ Fenster

pub enum Event {
    /// Zeichen getippt
    Char(char),
    /// Taste gedrueckt (RostOS-Tastencode, z. B. 0x01 = Esc)
    Key(u8),
    /// Mausklick im Fenster
    Click(i32, i32),
}

pub const KEY_ESC: u8 = 0x01;

pub struct Window {
    id: u64,
    pub w: u32,
    pub h: u32,
}

impl Window {
    /// Eigenes Fenster auf dem Desktop oeffnen (Pixel im Format 0xRRGGBB)
    pub fn open(w: u32, h: u32, title: &str) -> Option<Window> {
        let id = sys(7, w as u64, h as u64, title.as_ptr() as u64, title.len() as u64);
        if id == FEHLER { None } else { Some(Window { id, w, h }) }
    }

    /// Fertiges Bild anzeigen (w*h Pixel)
    pub fn present(&self, pixels: &[u32]) {
        if pixels.len() >= (self.w * self.h) as usize {
            sys(8, self.id, pixels.as_ptr() as u64, 0, 0);
        }
    }

    /// Naechstes Ereignis (Tastatur/Maus), falls eins da ist
    pub fn event(&self) -> Option<Event> {
        let mut e = [0u32; 4];
        if sys(9, self.id, e.as_mut_ptr() as u64, 0, 0) != 1 { return None; }
        match e[0] {
            1 => char::from_u32(e[1]).map(Event::Char),
            2 => Some(Event::Key(e[1] as u8)),
            3 => Some(Event::Click(e[2] as i32, e[3] as i32)),
            _ => None,
        }
    }
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    println!("Programmfehler (panic): {}", info);
    exit(101)
}
