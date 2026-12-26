//! Benutzer-Einstellungen, die ueberall im Desktop gelesen werden.
//! Werden in /system/desktop.cfg gespeichert (siehe persist.rs).

extern crate alloc;

use alloc::string::String;
use core::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, Ordering::Relaxed};

pub const VERSION: &str = "RostOS 0.9.44";

/// Uhr oben mit Sekunden
pub static CLOCK_SECONDS: AtomicBool = AtomicBool::new(false);
/// Datum oben anzeigen
pub static SHOW_DATE: AtomicBool = AtomicBool::new(true);
/// Dock-Groesse: 0 klein, 1 mittel, 2 gross
pub static DOCK_SIZE: AtomicU32 = AtomicU32::new(1);
/// Dock automatisch ausblenden
pub static DOCK_AUTOHIDE: AtomicBool = AtomicBool::new(false);
/// Deckkraft der Fenster (180..255)
pub static WIN_ALPHA: AtomicU32 = AtomicU32::new(246);
/// Nachtlicht: 0 aus, 1 an, 2 automatisch (20:00 - 7:00)
pub static NIGHT_MODE: AtomicU32 = AtomicU32::new(0);
/// Staerke des Nachtlichts 1..10
pub static NIGHT_STRENGTH: AtomicU32 = AtomicU32::new(5);
/// Bildschirmschoner nach Minuten (0 = aus)
pub static SAVER_MIN: AtomicU32 = AtomicU32::new(10);
/// Zeitverschiebung in Stunden gegenueber der Hardware-Uhr
pub static TIME_OFFSET: AtomicI32 = AtomicI32::new(0);
/// Fenster beim Ziehen am oberen Rand maximieren usw. (vorbereitet)
pub static SNAP: AtomicBool = AtomicBool::new(true);

static mut PIN: Option<String> = None;

pub fn pin() -> Option<String> { unsafe { (*core::ptr::addr_of!(PIN)).clone() } }
pub fn set_pin(p: Option<String>) { unsafe { *core::ptr::addr_of_mut!(PIN) = p; } }

pub fn dock_icon() -> i32 {
    match DOCK_SIZE.load(Relaxed) { 0 => 36, 2 => 56, _ => 44 }
}

pub const SAVER_STEPS: [u32; 6] = [0, 1, 5, 10, 30, 60];

pub fn saver_label(m: u32) -> String {
    match m {
        0 => String::from("Nie"),
        60 => String::from("1 Stunde"),
        1 => String::from("1 Minute"),
        n => alloc::format!("{} Minuten", n),
    }
}

/// Ist das Nachtlicht gerade aktiv? (Stunde nach Zeitverschiebung)
pub fn night_active(hour: u8) -> bool {
    match NIGHT_MODE.load(Relaxed) {
        1 => true,
        2 => hour >= 20 || hour < 7,
        _ => false,
    }
}

/// Uhrzeit mit Verschiebung (Stunde, Tag-Korrektur ignoriert fuer die Anzeige)
pub fn shift_hour(h: u8) -> u8 {
    ((h as i32 + TIME_OFFSET.load(Relaxed)).rem_euclid(24)) as u8
}

pub fn serialize(s: &mut String) {
    use alloc::format;
    s.push_str(&format!("uhr_sekunden={}\n", CLOCK_SECONDS.load(Relaxed) as u8));
    s.push_str(&format!("datum={}\n", SHOW_DATE.load(Relaxed) as u8));
    s.push_str(&format!("dock_groesse={}\n", DOCK_SIZE.load(Relaxed)));
    s.push_str(&format!("dock_ausblenden={}\n", DOCK_AUTOHIDE.load(Relaxed) as u8));
    s.push_str(&format!("fenster_deckkraft={}\n", WIN_ALPHA.load(Relaxed)));
    s.push_str(&format!("nachtlicht={}\n", NIGHT_MODE.load(Relaxed)));
    s.push_str(&format!("nachtlicht_staerke={}\n", NIGHT_STRENGTH.load(Relaxed)));
    s.push_str(&format!("schoner={}\n", SAVER_MIN.load(Relaxed)));
    s.push_str(&format!("zeitverschiebung={}\n", TIME_OFFSET.load(Relaxed)));
    s.push_str(&format!("maus={}\n", crate::mouse::speed()));
    if let Some(l) = pin_line() {
        s.push_str(&format!("sperre={}\n", l));
    }
}

/// Eine Zeile aus der Konfiguration; true wenn erkannt
pub fn load(key: &str, val: &str) -> bool {
    let n = val.trim().parse::<i64>().ok();
    match key {
        "uhr_sekunden" => CLOCK_SECONDS.store(val == "1", Relaxed),
        "datum" => SHOW_DATE.store(val == "1", Relaxed),
        "dock_groesse" => DOCK_SIZE.store(n.unwrap_or(1).clamp(0, 2) as u32, Relaxed),
        "dock_ausblenden" => DOCK_AUTOHIDE.store(val == "1", Relaxed),
        "fenster_deckkraft" => WIN_ALPHA.store(n.unwrap_or(246).clamp(170, 255) as u32, Relaxed),
        "nachtlicht" => NIGHT_MODE.store(n.unwrap_or(0).clamp(0, 2) as u32, Relaxed),
        "nachtlicht_staerke" => NIGHT_STRENGTH.store(n.unwrap_or(5).clamp(1, 10) as u32, Relaxed),
        "schoner" => SAVER_MIN.store(n.unwrap_or(10).clamp(0, 60) as u32, Relaxed),
        "zeitverschiebung" => TIME_OFFSET.store(n.unwrap_or(0).clamp(-12, 12) as i32, Relaxed),
        "maus" => crate::mouse::set_speed(n.unwrap_or(5).clamp(1, 10) as u32),
        "sperre" => set_pin_hash(val.trim()),
        _ => return false,
    }
    true
}

// ------------------------------------------------------------------ PIN
// Die PIN wird nie im Klartext gespeichert, sondern als PBKDF2-HMAC-SHA256 mit zufaelligem
// Salz und vielen Durchlaeufen: Durchprobieren aller PINs aus der Datei dauert so lange.
// (Aeltere Versionen hatten nur einen schnellen FNV-Pruefwert; der wird beim naechsten
// richtigen Entsperren automatisch ersetzt.)

#[derive(Clone, Copy)]
enum PinHash { Old(u64), Kdf { iters: u32, salt: [u8; 16], hash: [u8; 32] } }

static mut PIN_HASH: Option<PinHash> = None;
const PIN_ITERS: u32 = 60_000;

fn old_hash(p: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in "RostOS-Sperre:".bytes().chain(p.bytes()) {
        h ^= b as u64;
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

fn hmac_sha256(key: &[u8], msg: &[u8]) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    let mut k = [0u8; 64];
    if key.len() > 64 { k[..32].copy_from_slice(&Sha256::digest(key)); } else { k[..key.len()].copy_from_slice(key); }
    let mut ipad = [0x36u8; 64];
    let mut opad = [0x5cu8; 64];
    for i in 0..64 { ipad[i] ^= k[i]; opad[i] ^= k[i]; }
    let mut h = Sha256::new(); h.update(ipad); h.update(msg);
    let inner = h.finalize();
    let mut h = Sha256::new(); h.update(opad); h.update(inner);
    h.finalize().into()
}

/// PBKDF2-HMAC-SHA256, ein Block (32 Byte)
fn pbkdf2(pin: &str, salt: &[u8; 16], iters: u32) -> [u8; 32] {
    let mut m = [0u8; 20];
    m[..16].copy_from_slice(salt);
    m[16..].copy_from_slice(&1u32.to_be_bytes());
    let mut u = hmac_sha256(pin.as_bytes(), &m);
    let mut out = u;
    for _ in 1..iters {
        u = hmac_sha256(pin.as_bytes(), &u);
        for i in 0..32 { out[i] ^= u[i]; }
    }
    out
}

fn hex(b: &[u8]) -> String { b.iter().map(|x| alloc::format!("{:02x}", x)).collect() }
fn unhex<const N: usize>(s: &str) -> Option<[u8; N]> {
    if s.len() != N * 2 { return None; }
    let mut o = [0u8; N];
    for i in 0..N { o[i] = u8::from_str_radix(s.get(i * 2..i * 2 + 2)?, 16).ok()?; }
    Some(o)
}

fn pin_line() -> Option<String> {
    match unsafe { *core::ptr::addr_of!(PIN_HASH) }? {
        PinHash::Old(v) => Some(alloc::format!("{:016x}", v)),
        PinHash::Kdf { iters, salt, hash } => Some(alloc::format!("k1${}${}${}", iters, hex(&salt), hex(&hash))),
    }
}

fn set_pin_hash(h: &str) {
    let parsed = if let Some(rest) = h.strip_prefix("k1$") {
        let mut it = rest.split('$');
        match (it.next().and_then(|x| x.parse::<u32>().ok()), it.next().and_then(unhex::<16>), it.next().and_then(unhex::<32>)) {
            (Some(iters), Some(salt), Some(hash)) => Some(PinHash::Kdf { iters: iters.clamp(1000, 10_000_000), salt, hash }),
            _ => None,
        }
    } else {
        u64::from_str_radix(h, 16).ok().map(PinHash::Old)
    };
    if let Some(p) = parsed {
        unsafe { *core::ptr::addr_of_mut!(PIN_HASH) = Some(p); }
        // Klartext ist nach dem Neustart unbekannt; Markierung, dass eine PIN existiert
        set_pin(Some(String::new()));
    }
}

pub fn has_pin() -> bool { pin().is_some() }

/// Vergleich ohne frueh abzubrechen (verraet nicht, wie viele Stellen stimmen)
fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |d, (x, y)| d | (x ^ y)) == 0
}

pub fn check_pin(input: &str) -> bool {
    match unsafe { *core::ptr::addr_of!(PIN_HASH) } {
        None => true,
        Some(PinHash::Kdf { iters, salt, hash }) => same(&pbkdf2(input, &salt, iters), &hash),
        Some(PinHash::Old(v)) => {
            let ok = old_hash(input) == v;
            if ok { store_pin(Some(input)); } // gleich auf das sichere Verfahren umstellen
            ok
        }
    }
}

pub fn store_pin(p: Option<&str>) {
    match p {
        Some(p) => {
            let mut salt = [0u8; 16];
            crate::libc_shim::fill_random(&mut salt);
            let hash = pbkdf2(p, &salt, PIN_ITERS);
            unsafe { *core::ptr::addr_of_mut!(PIN_HASH) = Some(PinHash::Kdf { iters: PIN_ITERS, salt, hash }); }
            set_pin(Some(String::from(p)));
        }
        None => {
            unsafe { *core::ptr::addr_of_mut!(PIN_HASH) = None; }
            set_pin(None);
        }
    }
}
