//! Systemprotokoll: Meldungen aus allen Teilen des Kernels (Start, Netzwerk, Updates,
//! Abstuerze). Wird regelmaessig als ROSTOS.TXT auf die EFI-Partition des Startmediums
//! geschrieben, damit man es unter Windows oder am Handy lesen kann.
//!
//! Die Datei ist beim Bauen als zusammenhaengender 1-MiB-Platzhalter angelegt; RostOS
//! ueberschreibt nur deren Sektoren, das Dateisystem selbst wird nie veraendert.

extern crate alloc;

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};

const MAX_LINES: usize = 3000;
pub const FILE_BYTES: usize = 1024 * 1024;

static mut LINES: Vec<String> = Vec::new();
static CHANGES: AtomicU64 = AtomicU64::new(0);
static LOCK: crate::sync::SpinLock = crate::sync::SpinLock::new();

pub fn log(s: &str) {
    let t = crate::idt::ticks();
    let line = format!("[{:4}:{:02}.{:03}] {}", t / 60_000, t / 1000 % 60, t % 1000, s);
    if crate::linux::NTRACE { crate::linux::dbg(&line); crate::linux::dbg("\n"); }
    crate::arch::without_interrupts(|| {
        let _g = LOCK.lock();
        let v = unsafe { &mut *core::ptr::addr_of_mut!(LINES) };
        if v.len() >= MAX_LINES { v.drain(..MAX_LINES / 10); }
        v.push(line);
    });
    CHANGES.fetch_add(1, Ordering::Relaxed);
}

/// Die letzten `n` Zeilen, die mit `prefix` beginnen (nach dem Zeitstempel)
pub fn tail(prefix: &str, n: usize) -> Vec<String> {
    crate::arch::without_interrupts(|| {
        let _g = LOCK.lock();
        let v = unsafe { &*core::ptr::addr_of!(LINES) };
        let mut out: Vec<String> = v.iter().rev().filter(|l| l.get(14..).map_or(false, |r| r.starts_with(prefix))).take(n).cloned().collect();
        out.reverse();
        out
    })
}

pub fn all() -> Vec<String> {
    crate::arch::without_interrupts(|| { let _g = LOCK.lock(); unsafe { (*core::ptr::addr_of!(LINES)).clone() } })
}

/// Platzhalter fuer die EFI-Partition (beim Installieren/Aktualisieren)
pub fn placeholder() -> Vec<u8> {
    let mut v = Vec::with_capacity(FILE_BYTES);
    v.extend_from_slice("RostOS-Protokoll\r\nWird beim nächsten Start von RostOS geschrieben.\r\n".as_bytes());
    while v.len() < FILE_BYTES - 2 { v.push(b' '); }
    v.extend_from_slice(b"\r\n");
    v
}

// ------------------------------------------------------------------ Datei schreiben

/// Ort von ROSTOS.TXT: (Laufwerk, erster Sektor, Groesse)
fn locate() -> Vec<(usize, u64, usize)> {
    let mut out = Vec::new();
    for i in 0..crate::blk::count() {
        let mut h = alloc::vec![0u8; 4096];
        if crate::blk::with(i, |d| d.read(0, &mut h)).map_or(true, |r| r.is_err()) { continue; }
        if h[510] != 0x55 || h[511] != 0xAA || &h[4088..4092] != b"RKSC" { continue; }
        let Some(esp) = (0..4).map(|k| &h[446 + k * 16..462 + k * 16]).find(|e| e[4] == 0xEF)
            .map(|e| u32::from_le_bytes(e[8..12].try_into().unwrap()) as u64) else { continue };
        let mut bs = alloc::vec![0u8; 512];
        if crate::blk::with(i, |d| d.read(esp, &mut bs)).map_or(true, |r| r.is_err()) { continue; }
        if u16::from_le_bytes([bs[11], bs[12]]) != 512 || &bs[82..87] != b"FAT32" { continue; }
        let spc = bs[13] as u64;
        let reserved = u16::from_le_bytes([bs[14], bs[15]]) as u64;
        let nfats = bs[16] as u64;
        let fatsz = u32::from_le_bytes(bs[36..40].try_into().unwrap()) as u64;
        let root_cl = u32::from_le_bytes(bs[44..48].try_into().unwrap()) as u64;
        let data = esp + reserved + nfats * fatsz;
        let cl_lba = |c: u64| data + (c - 2) * spc;
        // nur der erste Cluster der Wurzel (dort liegt die Datei beim Bauen)
        let mut root = alloc::vec![0u8; (spc * 512) as usize];
        if crate::blk::with(i, |d| d.read(cl_lba(root_cl), &mut root)).map_or(true, |r| r.is_err()) { continue; }
        for e in root.chunks(32) {
            if e[0] == 0 { break; }
            if &e[0..11] != b"ROSTOS  TXT" || e[11] & 0x18 != 0 { continue; }
            let first = (u16::from_le_bytes([e[20], e[21]]) as u64) << 16 | u16::from_le_bytes([e[26], e[27]]) as u64;
            let size = u32::from_le_bytes(e[28..32].try_into().unwrap()) as usize;
            if first < 2 || size < 4096 { break; }
            // Kette pruefen: muss zusammenhaengend sein, sonst nicht schreiben
            let clusters = (size as u64).div_ceil(spc * 512);
            let mut ok = true;
            let mut fat_sec = u64::MAX;
            let mut fs = alloc::vec![0u8; 512];
            for c in first..first + clusters {
                let sec = esp + reserved + c * 4 / 512;
                if sec != fat_sec {
                    if crate::blk::with(i, |d| d.read(sec, &mut fs)).map_or(true, |r| r.is_err()) { ok = false; break; }
                    fat_sec = sec;
                }
                let o = (c * 4 % 512) as usize;
                let next = u32::from_le_bytes(fs[o..o + 4].try_into().unwrap()) & 0x0FFF_FFFF;
                let want_end = c == first + clusters - 1;
                if (want_end && next < 0x0FFF_FFF8) || (!want_end && next as u64 != c + 1) { ok = false; break; }
            }
            if ok { out.push((i, cl_lba(first), size)); }
            break;
        }
    }
    out
}

fn render(size: usize) -> Vec<u8> {
    let mut head = String::new();
    head.push_str("RostOS-Protokoll\r\n================\r\n");
    head.push_str(&format!("{}  (Build {})\r\n", crate::desktop::prefs::VERSION, crate::update::build()));
    let t = crate::rtc::read();
    head.push_str(&format!("Geschrieben: {:02}.{:02}.{} {:02}:{:02}:{:02}, Laufzeit {} s\r\n", t.day, t.month, t.year, t.hour, t.min, t.sec, crate::idt::ticks() / 1000));
    if let Some(s) = crate::net::status() {
        let m = s.mac;
        head.push_str(&format!("Netzwerk: {}  MAC {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}  Kabel {}  IP {}  Pakete gesendet {} empfangen {}\r\n",
            s.model, m[0], m[1], m[2], m[3], m[4], m[5], if s.link { "ja" } else { "nein" }, crate::net::ip_str(s.ip), s.sent, s.received));
    } else {
        head.push_str("Netzwerk: keine unterstützte Netzwerkkarte gefunden\r\n");
    }
    for d in crate::pci::scan() {
        if d.class == 2 || d.class == 3 || (d.class == 0x0C && d.subclass == 3) || d.class == 1 {
            head.push_str(&format!("PCI {:02x}:{:02x}.{}  {:04x}:{:04x}  Klasse {:02x}.{:02x}\r\n", d.bus, d.dev, d.func, d.vendor, d.device, d.class, d.subclass));
        }
    }
    head.push_str("\r\n");
    let lines = all();
    let budget = size.saturating_sub(head.len() + 64);
    // von hinten so viele Zeilen nehmen, wie passen
    let mut take = 0usize;
    let mut bytes = 0usize;
    for l in lines.iter().rev() {
        if bytes + l.len() + 2 > budget { break; }
        bytes += l.len() + 2;
        take += 1;
    }
    let mut out = head.into_bytes();
    for l in &lines[lines.len() - take..] {
        out.extend_from_slice(l.as_bytes());
        out.extend_from_slice(b"\r\n");
    }
    while out.len() < size - 2 { out.push(b' '); }
    out.truncate(size - 2);
    out.extend_from_slice(b"\r\n");
    out
}

static WRITTEN: AtomicU64 = AtomicU64::new(u64::MAX);
static COMPLAINED: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// Protokoll jetzt auf alle Startmedien schreiben; liefert die Zahl der Laufwerke
pub fn flush_now() -> usize {
    let targets = locate();
    let mut good = 0;
    let mut problem: Option<&'static str> = None;
    if targets.is_empty() { problem = Some(if crate::blk::all().iter().any(|d| d.kind == "USB") { "kein Laufwerk mit ROSTOS.TXT gefunden" } else { "der USB-Stick wurde nicht erkannt" }); }
    for &(disk, lba, size) in &targets {
        let mut data = render(size);
        data.resize(size.div_ceil(512) * 512, b' ');
        // danach zuruecklesen: manche Sticks melden Erfolg, ohne zu schreiben
        let r = crate::blk::with(disk, |d| {
            d.write(lba, &data)?;
            let _ = d.flush();
            let mut back = alloc::vec![0u8; 4096];
            d.read(lba, &mut back)?;
            if back[..] == data[..4096] { Ok(()) } else { Err("der Stick hat die Daten nicht übernommen") }
        }).unwrap_or(Err("Laufwerk verschwunden"));
        match r { Ok(()) => good += 1, Err(e) => problem = Some(e) }
    }
    if good == 0 {
        if let Some(e) = problem {
            // einmal sichtbar melden, sonst sucht man auf dem Stick vergeblich
            if !COMPLAINED.swap(true, Ordering::Relaxed) {
                log(&format!("Protokoll: nicht geschrieben: {}", e));
                crate::desktop::notify(format!("ROSTOS.TXT nicht geschrieben: {}", e));
            }
        }
    }
    WRITTEN.store(CHANGES.load(Ordering::Relaxed), Ordering::Relaxed);
    good
}

/// Hintergrund-Task: schreibt bald nach dem Start (falls danach etwas schiefgeht), nach 8 Sekunden
/// und dann alle 20 Sekunden, wenn es Neues gibt
pub fn task() {
    crate::sched::sleep_ms(1500);
    flush_now();
    crate::sched::sleep_ms(6500);
    loop {
        if CHANGES.load(Ordering::Relaxed) != WRITTEN.load(Ordering::Relaxed) { flush_now(); }
        crate::sched::sleep_ms(20_000);
    }
}
