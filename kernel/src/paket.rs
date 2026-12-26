//! RostOS-Paket: zusaetzliche Dateien (Linux-Bibliotheken und -Programme), die der
//! Bootloader neben dem Kernel in den Speicher laedt (UEFI: \EFI\BOOT\PAKET.BIN,
//! BIOS: MBR-Partition vom Typ 0xDA). Damit muss der Kernel nicht immer groesser werden.
//!
//! Format: "RPAK", u32 Version (1), u32 Anzahl, dann je Datei:
//!   u16 Pfadlaenge, Pfad, u32 Originalgroesse, u32 gepackte Groesse, LZ4-Block

extern crate alloc;

use alloc::string::String;
use alloc::vec::Vec;

pub struct Entry {
    pub path: &'static str,
    pub size: usize,
    pub packed: &'static [u8],
}

/// Rohdaten des Pakets (leer, wenn keins geladen wurde)
pub fn bytes() -> &'static [u8] {
    let bi = crate::boot_info();
    if bi.paket == 0 || bi.paket_len < 12 { return &[]; }
    unsafe { core::slice::from_raw_parts(bi.paket as *const u8, bi.paket_len as usize) }
}

pub fn entries() -> Vec<Entry> {
    let b = bytes();
    let mut out = Vec::new();
    if b.len() < 12 || &b[0..4] != b"RPAK" { return out; }
    let count = u32::from_le_bytes(b[8..12].try_into().unwrap()) as usize;
    let mut o = 12;
    for _ in 0..count {
        let Some(pl) = b.get(o..o + 2).map(|x| u16::from_le_bytes([x[0], x[1]]) as usize) else { break };
        o += 2;
        let Some(path) = b.get(o..o + pl).and_then(|p| core::str::from_utf8(p).ok()) else { break };
        o += pl;
        let Some(h) = b.get(o..o + 8) else { break };
        let size = u32::from_le_bytes(h[0..4].try_into().unwrap()) as usize;
        let plen = u32::from_le_bytes(h[4..8].try_into().unwrap()) as usize;
        o += 8;
        let Some(packed) = b.get(o..o + plen) else { break };
        o += plen;
        out.push(Entry { path, size, packed });
    }
    out
}

fn mkdirs(dir: &str) {
    let mut cur = String::new();
    for part in dir.split('/').filter(|p| !p.is_empty()) {
        cur.push('/');
        cur.push_str(part);
        if !crate::fs::is_dir(&cur) { let _ = crate::fs::mkdir(&cur); }
    }
}

/// Dateien des Pakets ins Dateisystem schreiben (nur fehlende oder geaenderte)
pub fn install() -> (usize, usize) {
    if !crate::fs::mounted() { return (0, 0); }
    let list = entries();
    let total = list.len();
    if total == 0 { return (0, 0); }
    // Neues Paket (z. B. nach einem Update)? Dann alle Dateien neu schreiben, nicht nur
    // die mit anderer Groesse - geaenderte Programme haben oft dieselbe Groesse.
    const STAMP: &str = "/system/paket.stempel";
    let stamp = alloc::format!("{:08x}-{}", crate::fs::crc32(bytes()), bytes().len());
    let fresh = crate::fs::read(STAMP).ok().map_or(true, |d| d != stamp.as_bytes());
    let mut n = 0;
    for e in list {
        let (dir, name) = e.path.rsplit_once('/').unwrap_or(("/", e.path));
        let dir = if dir.is_empty() { "/" } else { dir };
        let same = !fresh && crate::fs::list(dir).ok().and_then(|l| l.into_iter().find(|x| x.name == name)).map_or(false, |x| x.size == e.size as u64);
        if same { continue; }
        let Ok(data) = lz4_flex::block::decompress(e.packed, e.size) else { continue };
        mkdirs(dir);
        if crate::fs::write(e.path, &data).is_ok() { n += 1; }
    }
    if fresh {
        if !crate::fs::exists("/system") { let _ = crate::fs::mkdir("/system"); }
        let _ = crate::fs::write(STAMP, stamp.as_bytes());
    }
    (n, total)
}
