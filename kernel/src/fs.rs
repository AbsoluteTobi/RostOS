//! RostFS – das Dateisystem von RostOS
//!
//! Aufbau (Bloecke zu 4 KiB):
//!   Block 0      frei (bleibt leer)
//!   Block 1, 2   Superblock A und B (abwechselnd beschrieben)
//!   ab Block 3   Daten und Katalog
//!
//! Eigenschaften:
//! - Copy-on-Write: Daten werden nie ueberschrieben, sondern neu geschrieben.
//!   Erst wenn alles sicher auf dem Laufwerk ist, zeigt der jeweils andere
//!   Superblock auf den neuen Stand. Stromausfall -> alter ODER neuer Stand,
//!   nie ein kaputter.
//! - Extents: Dateien liegen moeglichst am Stueck (schnell, wenig Fragmentierung).
//! - Kleine Dateien (bis 2 KiB) liegen direkt im Katalog, ohne eigenen Block.
//! - LZ4-Kompression, wenn sie sich lohnt (mind. 10 % kleiner).
//! - CRC32-Pruefsummen fuer Superblock, Katalog und jede Datei.
//! - TRIM: freigewordene Bloecke werden der SSD gemeldet.
//! - Datei-Cache im freien RAM, wird bei Speicherknappheit automatisch geleert.

extern crate alloc;

use crate::blk;
use crate::arch::without_interrupts;
use alloc::collections::BTreeMap;
use alloc::string::{String, ToString};
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};

const BS: usize = 4096;
const SPB: u64 = 8; // Sektoren pro Block
const MAGIC: &[u8; 8] = b"ROSTFS01";
const VERSION: u32 = 1;
const DATA_START: u64 = 3;
const INLINE_MAX: usize = 2048;
const F_COMP: u8 = 1;
const F_INLINE: u8 = 2;
/// Aenderungen werden gebuendelt und spaetestens nach dieser Zeit (ms) dauerhaft gemacht
const COMMIT_MS: u64 = 1000;

// ------------------------------------------------------------------ CRC32

const fn crc_table() -> [u32; 256] {
    let mut t = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut c = i as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
            k += 1;
        }
        t[i] = c;
        i += 1;
    }
    t
}
static CRC: [u32; 256] = crc_table();

pub fn crc32(data: &[u8]) -> u32 {
    let mut c = 0xFFFF_FFFFu32;
    for &b in data {
        c = CRC[((c ^ b as u32) & 0xFF) as usize] ^ (c >> 8);
    }
    !c
}

// ------------------------------------------------------------------ Datentypen

#[derive(Clone)]
struct Entry {
    path: String,
    dir: bool,
    flags: u8,
    size: u64,   // echte Groesse
    stored: u64, // gespeicherte Groesse (ggf. komprimiert)
    crc: u32,
    mtime: u32,
    extents: Vec<(u64, u32)>,
    inline: Vec<u8>,
}

pub struct DirEntry {
    pub name: String,
    pub dir: bool,
    pub size: u64,
    pub stored: u64,
    pub compressed: bool,
    pub mtime: u32,
}

pub struct Info {
    pub label: String,
    pub model: String,
    pub blocks: u64,
    pub free_blocks: u64,
    pub files: usize,
    pub dirs: usize,
    pub generation: u64,
    pub cache_bytes: u64,
    pub cache_hits: u64,
    pub cache_misses: u64,
    pub trim: bool,
    pub bytes_logical: u64,
    pub bytes_stored: u64,
}

struct CacheEntry {
    data: Arc<Vec<u8>>,
    last: u64,
}

struct Fs {
    blocks: u64,
    generation: u64,
    slot: u64, // Block des aktuellen Superblocks (1 oder 2)
    label: String,
    entries: BTreeMap<String, Entry>,
    bitmap: Vec<u64>,
    free: u64,
    catalog: (u64, u32),
    pending: Vec<(u64, u32)>, // erst nach dem Commit frei
    cache: BTreeMap<String, CacheEntry>,
    cache_bytes: u64,
    hits: u64,
    misses: u64,
    /// noch nicht dauerhaft gemachte Aenderungen, letzter Commit (Tick), Start der Blocksuche
    dirty: bool,
    last_commit: u64,
    hint: u64,
}

static LOCK: AtomicBool = AtomicBool::new(false);
static mut FS: Option<Fs> = None;

fn with<R>(f: impl FnOnce(&mut Option<Fs>) -> R) -> R {
    while LOCK.compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed).is_err() {
        crate::sched::yield_now();
    }
    let r = unsafe { f(&mut *core::ptr::addr_of_mut!(FS)) };
    LOCK.store(false, Ordering::Release);
    r
}

pub fn mounted() -> bool {
    with(|f| f.is_some())
}

// ------------------------------------------------------------------ Hilfen

fn now_stamp() -> u32 {
    let t = crate::rtc::read();
    ((t.year.saturating_sub(2000) as u32) << 26) | ((t.month as u32) << 22) | ((t.day as u32) << 17)
        | ((t.hour as u32) << 12) | ((t.min as u32) << 6) | t.sec as u32
}

/// Pfad vereinheitlichen: "/a/b", Wurzel = "/"
pub fn normalize(p: &str) -> Result<String, &'static str> {
    let mut out = String::new();
    for part in p.split('/') {
        if part.is_empty() || part == "." { continue; }
        if part == ".." {
            while let Some(c) = out.pop() { if c == '/' { break; } }
            continue;
        }
        if part.len() > 255 { return Err("Name zu lang"); }
        out.push('/');
        out.push_str(part);
    }
    if out.is_empty() { out.push('/'); }
    Ok(out)
}

fn parent(p: &str) -> String {
    match p.rfind('/') {
        Some(0) | None => String::from("/"),
        Some(i) => String::from(&p[..i]),
    }
}

// ------------------------------------------------------------- Volume
// RostFS liegt auf einem "Volume": ganze Platte oder eine Partition davon.

#[derive(Clone, Copy)]
pub struct Volume {
    pub disk: usize,
    pub base: u64,    // erster Sektor
    pub sectors: u64, // Groesse in Sektoren
}

static mut VOL: Option<Volume> = None;

pub fn volume() -> Option<Volume> {
    unsafe { *core::ptr::addr_of!(VOL) }
}

/// Volume waehlen, auf dem mount()/format() arbeiten
pub fn set_volume(v: Option<Volume>) {
    unsafe { *core::ptr::addr_of_mut!(VOL) = v }
}

fn vol() -> Result<Volume, &'static str> {
    volume().ok_or("Kein Laufwerk")
}

fn disk_read(block: u64, out: &mut [u8]) -> Result<(), &'static str> {
    let v = vol()?;
    if (block * SPB) + (out.len() as u64 / 512) > v.sectors { return Err("Außerhalb des Laufwerks"); }
    blk::with(v.disk, |d| d.read(v.base + block * SPB, out)).unwrap_or(Err("Kein Laufwerk"))
}

fn disk_write(block: u64, data: &[u8]) -> Result<(), &'static str> {
    let v = vol()?;
    if (block * SPB) + (data.len() as u64 / 512) > v.sectors { return Err("Außerhalb des Laufwerks"); }
    blk::with(v.disk, |d| d.write(v.base + block * SPB, data)).unwrap_or(Err("Kein Laufwerk"))
}

fn disk_flush() -> Result<(), &'static str> {
    let v = vol()?;
    blk::with(v.disk, |d| d.flush()).unwrap_or(Err("Kein Laufwerk"))
}

fn disk_trim(ranges: &[(u64, u64)]) {
    let Ok(v) = vol() else { return };
    let r: Vec<(u64, u64)> = ranges.iter().map(|&(s, n)| (v.base + s, n)).collect();
    let _ = blk::with(v.disk, |d| d.trim(&r));
}

/// Liegt in diesen Bytes (Anfang eines Volumes) ein RostFS?
pub fn looks_like_rostfs(first: &[u8]) -> bool {
    [BS, 2 * BS].iter().any(|&o| first.len() >= o + BS && parse_sb(&first[o..o + BS]).is_some())
}

/// Beim Start passendes Volume suchen und einhaengen. Reihenfolge:
///  1. RostFS-Partition einer Installation (MBR-Typ 0x7F)
///  2. ganze Platte mit RostFS (Datenlaufwerk)
///  3. komplett LEERE Platte -> mit RostFS formatieren
/// Platten mit fremden Daten (Windows, Linux ...) werden nie angetastet.
pub fn auto_mount() -> String {
    let n = blk::count();
    for i in 0..n {
        if let Some(p) = blk::partitions(i).into_iter().find(|p| p.kind == blk::PART_ROSTFS) {
            set_volume(Some(Volume { disk: i, base: p.start, sectors: p.sectors }));
            match mount() {
                Ok(c) => return alloc::format!("[OK] RostFS (Installation, Platte {}): {} Einträge", i + 1, c),
                Err(_) if disk_is_blank() => {
                    if format("RostOS").is_ok() { return alloc::format!("[OK] RostFS-Partition auf Platte {} formatiert", i + 1); }
                }
                Err(_) => {}
            }
            set_volume(None);
        }
    }
    for i in 0..n {
        if blk::content(i) == blk::Content::RostFSWhole {
            let sectors = blk::info(i).map_or(0, |x| x.sectors);
            set_volume(Some(Volume { disk: i, base: 0, sectors }));
            if let Ok(c) = mount() { return alloc::format!("[OK] RostFS eingehängt (Platte {}): {} Einträge", i + 1, c); }
            set_volume(None);
        }
    }
    for i in 0..n {
        if blk::content(i) == blk::Content::Blank {
            let sectors = blk::info(i).map_or(0, |x| x.sectors);
            set_volume(Some(Volume { disk: i, base: 0, sectors }));
            match format("RostOS-Daten") {
                Ok(()) => return alloc::format!("[OK] Leere Platte {} mit RostFS formatiert", i + 1),
                Err(e) => { set_volume(None); return alloc::format!("[!!] Formatieren fehlgeschlagen: {}", e); }
            }
        }
    }
    // Keine freie Platte: Dateisystem im Arbeitsspeicher (alles laeuft, ist aber nach
    // dem Ausschalten weg). Groesse: hoechstens die Haelfte des freien RAMs; belegt wird nur,
    // was wirklich beschrieben ist.
    let free = crate::memory::stats().frames_free * 4096;
    let size = ((free / 2).clamp(32 << 20, 16 << 30) as usize) & !(1024 * 1024 - 1);
    {
        blk::add(blk::new_ram(size >> 20));
        let i = blk::count() - 1;
        set_volume(Some(Volume { disk: i, base: 0, sectors: (size / 512) as u64 }));
        if format("RAM-Dateien").is_ok() {
            let why = if n == 0 { "kein Laufwerk gefunden" } else { "Platten mit fremden Daten nicht angetastet" };
            return alloc::format!("[OK] RAM-Dateisystem ({} MiB, {})", size >> 20, why);
        }
        set_volume(None);
    }
    if n == 0 { String::from("[--] Kein Laufwerk gefunden") }
    else { String::from("[--] Laufwerk(e) mit fremden Daten: nicht angetastet") }
}

/// Alles zurueckschreiben und aushaengen (z. B. vor der Installation)
pub fn unmount() {
    sync();
    let _ = disk_flush();
    with(|f| *f = None);
    set_volume(None);
}

struct W(Vec<u8>);
impl W {
    fn u8(&mut self, v: u8) { self.0.push(v) }
    fn u16(&mut self, v: u16) { self.0.extend_from_slice(&v.to_le_bytes()) }
    fn u32(&mut self, v: u32) { self.0.extend_from_slice(&v.to_le_bytes()) }
    fn u64(&mut self, v: u64) { self.0.extend_from_slice(&v.to_le_bytes()) }
    fn bytes(&mut self, b: &[u8]) { self.0.extend_from_slice(b) }
}

struct R<'a>(&'a [u8], usize);
impl<'a> R<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let s = self.0.get(self.1..self.1 + n)?;
        self.1 += n;
        Some(s)
    }
    fn u8(&mut self) -> Option<u8> { Some(self.take(1)?[0]) }
    fn u16(&mut self) -> Option<u16> { Some(u16::from_le_bytes(self.take(2)?.try_into().ok()?)) }
    fn u32(&mut self) -> Option<u32> { Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?)) }
    fn u64(&mut self) -> Option<u64> { Some(u64::from_le_bytes(self.take(8)?.try_into().ok()?)) }
}

// ------------------------------------------------------------------ Blockverwaltung

impl Fs {
    fn used(&self, b: u64) -> bool { self.bitmap[(b / 64) as usize] & (1 << (b % 64)) != 0 }
    fn mark(&mut self, b: u64, used: bool) {
        let w = &mut self.bitmap[(b / 64) as usize];
        let bit = 1u64 << (b % 64);
        if used && *w & bit == 0 { *w |= bit; self.free -= 1; }
        if !used && *w & bit != 0 { *w &= !bit; self.free += 1; }
    }
    fn mark_ext(&mut self, e: (u64, u32), used: bool) {
        for b in e.0..e.0 + e.1 as u64 {
            if b < self.blocks { self.mark(b, used); }
        }
    }

    /// Freie Bloecke suchen: am liebsten ein zusammenhaengendes Stueck
    fn alloc(&mut self, n: u64, contiguous_only: bool) -> Option<Vec<(u64, u32)>> {
        if n == 0 { return Some(Vec::new()); }
        if n > self.free { return None; }
        // 1. Durchgang: ein Stueck, das komplett passt (ab der letzten Stelle, dann von vorn)
        let from = if self.hint < self.blocks { self.hint } else { DATA_START };
        for (lo, hi) in [(from, self.blocks), (DATA_START, (from + n).min(self.blocks))] {
            let mut run_start = 0;
            let mut run_len = 0;
            let mut b = lo;
            while b < hi {
                if b % 64 == 0 && self.bitmap[(b / 64) as usize] == u64::MAX { run_len = 0; b += 64; continue; }
                if self.used(b) { run_len = 0; b += 1; continue; }
                if run_len == 0 { run_start = b; }
                run_len += 1;
                b += 1;
                if run_len == n {
                    let e = (run_start, n as u32);
                    self.mark_ext(e, true);
                    self.hint = b;
                    return Some(vec![e]);
                }
            }
        }
        if contiguous_only { return None; }
        // 2. Durchgang: mehrere Stuecke
        let mut out = Vec::new();
        let mut need = n;
        let mut b = DATA_START;
        while b < self.blocks && need > 0 {
            if self.used(b) { b += 1; continue; }
            let start = b;
            while b < self.blocks && !self.used(b) && b - start < need && b - start < u32::MAX as u64 { b += 1; }
            let len = b - start;
            out.push((start, len as u32));
            need -= len;
        }
        if need > 0 { return None; }
        for &e in &out { self.mark_ext(e, true); }
        Some(out)
    }

    fn superblock(&self, generation: u64, cat: (u64, u32), cat_len: u64, raw_len: u64, cat_crc: u32) -> Vec<u8> {
        let mut w = W(Vec::with_capacity(BS));
        w.bytes(MAGIC);
        w.u32(VERSION);
        w.u64(generation);
        w.u64(self.blocks);
        w.u64(cat.0);
        w.u32(cat.1);
        w.u64(cat_len);
        w.u64(raw_len);
        w.u32(cat_crc);
        let mut label = [0u8; 32];
        for (i, b) in self.label.bytes().take(32).enumerate() { label[i] = b; }
        w.bytes(&label);
        let c = crc32(&w.0);
        w.u32(c);
        w.0.resize(BS, 0);
        w.0
    }

    fn serialize(&self) -> Vec<u8> {
        let mut w = W(Vec::new());
        w.u32(self.entries.len() as u32);
        for e in self.entries.values() {
            w.u16(e.path.len() as u16);
            w.bytes(e.path.as_bytes());
            w.u8(e.dir as u8);
            w.u8(e.flags);
            w.u64(e.size);
            w.u64(e.stored);
            w.u32(e.crc);
            w.u32(e.mtime);
            w.u16(e.extents.len() as u16);
            for &(s, l) in &e.extents {
                w.u64(s);
                w.u32(l);
            }
            if e.flags & F_INLINE != 0 { w.bytes(&e.inline); }
        }
        w.0
    }

    /// Aenderung vormerken. Viele kleine Aenderungen kurz hintereinander (z. B. beim
    /// Installieren) werden zusammen geschrieben statt jedes Mal der ganze Katalog.
    fn touch(&mut self) -> Result<(), &'static str> {
        self.dirty = true;
        if crate::idt::ticks().saturating_sub(self.last_commit) >= COMMIT_MS { self.commit() } else { Ok(()) }
    }

    /// Bloecke holen; reicht der Platz nicht, erst vorgemerkte Freigaben wirksam machen
    fn alloc_or_commit(&mut self, n: u64) -> Option<Vec<(u64, u32)>> {
        if let Some(e) = self.alloc(n, false) { return Some(e); }
        if self.pending.is_empty() || self.commit().is_err() { return None; }
        self.alloc(n, false)
    }

    /// Neuen Stand dauerhaft machen (Copy-on-Write + Superblock-Wechsel)
    fn commit(&mut self) -> Result<(), &'static str> {
        let raw = self.serialize();
        let comp = lz4_flex::block::compress(&raw);
        let ccrc = crc32(&comp);
        let nb = ((comp.len() + BS - 1) / BS) as u64;
        let ext = self.alloc(nb.max(1), true).ok_or("Laufwerk voll")?[0];
        let mut buf = comp.clone();
        buf.resize(ext.1 as usize * BS, 0);
        disk_write(ext.0, &buf)?;
        disk_flush()?;
        let new_slot = if self.slot == 1 { 2 } else { 1 };
        let generation = self.generation + 1;
        let sb = self.superblock(generation, ext, comp.len() as u64, raw.len() as u64, ccrc);
        disk_write(new_slot, &sb)?;
        disk_flush()?;
        // Ab jetzt gilt der neue Stand: alte Bloecke freigeben
        let old_cat = self.catalog;
        if old_cat.1 > 0 { self.pending.push(old_cat); }
        self.catalog = ext;
        self.slot = new_slot;
        self.generation = generation;
        self.dirty = false;
        self.last_commit = crate::idt::ticks();
        let pending = core::mem::take(&mut self.pending);
        let mut ranges = Vec::new();
        for e in pending {
            self.mark_ext(e, false);
            ranges.push((e.0 * SPB, e.1 as u64 * SPB));
        }
        disk_trim(&ranges);
        Ok(())
    }

    fn cache_put(&mut self, path: &str, data: Arc<Vec<u8>>) {
        self.cache_drop(path);
        let free = crate::memory::stats().frames_free * 4096;
        if data.len() as u64 > (free / 8).max(16 << 20) { return; }
        self.cache_bytes += data.len() as u64;
        self.cache.insert(path.to_string(), CacheEntry { data, last: crate::idt::ticks() });
    }

    fn cache_drop(&mut self, path: &str) {
        if let Some(c) = self.cache.remove(path) {
            self.cache_bytes -= c.data.len() as u64;
        }
    }
}

// ------------------------------------------------------------------ Einhaengen / Formatieren

fn parse_sb(b: &[u8]) -> Option<(u64, u64, (u64, u32), u64, u64, u32, String)> {
    if &b[..8] != MAGIC { return None; }
    let mut r = R(b, 8);
    if r.u32()? != VERSION { return None; }
    let generation = r.u64()?;
    let blocks = r.u64()?;
    let cs = r.u64()?;
    let cl = r.u32()?;
    let clen = r.u64()?;
    let raw = r.u64()?;
    let ccrc = r.u32()?;
    let label = r.take(32)?;
    let end = r.1;
    let crc = r.u32()?;
    if crc != crc32(&b[..end]) { return None; }
    let label = String::from_utf8_lossy(label).trim_end_matches('\0').to_string();
    Some((generation, blocks, (cs, cl), clen, raw, ccrc, label))
}

/// RostFS vom Laufwerk einhaengen
pub fn mount() -> Result<usize, &'static str> {
    let mut best = None;
    for slot in [1u64, 2] {
        let mut b = vec![0u8; BS];
        disk_read(slot, &mut b)?;
        if let Some(sb) = parse_sb(&b) {
            if best.as_ref().map_or(true, |(_, s): &(u64, (u64, u64, (u64, u32), u64, u64, u32, String))| sb.0 > s.0) {
                best = Some((slot, sb));
            }
        }
    }
    let (slot, (generation, blocks, cat, clen, raw_len, ccrc, label)) = best.ok_or("Kein RostFS")?;
    // Alle Angaben pruefen, bevor sie benutzt werden: der Datentraeger kann manipuliert sein
    let v = vol()?;
    let on_disk = |e: (u64, u32)| e.0 >= DATA_START && e.0.checked_add(e.1 as u64).map_or(false, |end| end <= blocks);
    if blocks < 64 || blocks > v.sectors / SPB || !on_disk(cat) { return Err("Superblock beschädigt"); }
    // LZ4 kann hoechstens auf das 255-fache wachsen
    if clen > cat.1 as u64 * BS as u64 || raw_len > clen * 255 + 64 || cat.1 as u64 * BS as u64 > 256 << 20 || raw_len > 1 << 30 { return Err("Katalog beschädigt (Größe)"); }
    let mut buf = vec![0u8; cat.1 as usize * BS];
    disk_read(cat.0, &mut buf)?;
    buf.truncate(clen as usize);
    if crc32(&buf) != ccrc { return Err("Katalog beschädigt (Prüfsumme)"); }
    let raw = lz4_flex::block::decompress(&buf, raw_len as usize).map_err(|_| "Katalog beschädigt")?;
    let mut fs = Fs {
        blocks,
        generation,
        slot,
        label,
        entries: BTreeMap::new(),
        bitmap: vec![0; ((blocks + 63) / 64) as usize],
        free: blocks,
        catalog: cat,
        pending: Vec::new(),
        cache: BTreeMap::new(),
        cache_bytes: 0,
        hits: 0,
        misses: 0,
        dirty: false,
        last_commit: crate::idt::ticks(),
        hint: DATA_START,
    };
    for b in 0..DATA_START { fs.mark(b, true); }
    fs.mark_ext(cat, true);
    let mut r = R(&raw, 0);
    let n = r.u32().ok_or("Katalog beschädigt")?;
    for _ in 0..n {
        let e = (|| -> Option<Entry> {
            let pl = r.u16()? as usize;
            let path = String::from_utf8(r.take(pl)?.to_vec()).ok()?;
            let dir = r.u8()? != 0;
            let flags = r.u8()?;
            let size = r.u64()?;
            let stored = r.u64()?;
            let crc = r.u32()?;
            let mtime = r.u32()?;
            let ne = r.u16()? as usize;
            let mut extents = Vec::new();
            for _ in 0..ne { extents.push((r.u64()?, r.u32()?)); }
            let inline = if flags & F_INLINE != 0 { r.take(stored as usize)?.to_vec() } else { Vec::new() };
            if !path.starts_with('/') || extents.iter().any(|&x| !on_disk(x)) { return None; }
            // Groesse muss zum belegten Platz passen (sonst reserviert ein Lesen beliebig viel Speicher)
            let room = if flags & F_INLINE != 0 { inline.len() as u64 } else { extents.iter().map(|x| x.1 as u64 * BS as u64).sum() };
            if stored > room || size > stored.saturating_mul(255) + 64 { return None; }
            Some(Entry { path, dir, flags, size, stored, crc, mtime, extents, inline })
        })().ok_or("Katalog beschädigt")?;
        for &x in &e.extents { fs.mark_ext(x, true); }
        fs.entries.insert(e.path.clone(), e);
    }
    let count = fs.entries.len();
    with(|f| *f = Some(fs));
    Ok(count)
}

/// Prueft, ob die ersten 32 KiB des Laufwerks leer sind
pub fn disk_is_blank() -> bool {
    let mut b = vec![0u8; 32 * 1024];
    disk_read(0, &mut b).is_ok() && b.iter().all(|&x| x == 0)
}

/// Laufwerk neu mit RostFS formatieren (loescht alles!)
pub fn format(label: &str) -> Result<(), &'static str> {
    let sectors = vol()?.sectors;
    let blocks = sectors / SPB;
    if blocks < 64 { return Err("Laufwerk zu klein"); }
    let zero = vec![0u8; BS * 3];
    disk_write(0, &zero)?;
    let mut fs = Fs {
        blocks,
        generation: 0,
        slot: 2,
        label: label.to_string(),
        entries: BTreeMap::new(),
        bitmap: vec![0; ((blocks + 63) / 64) as usize],
        free: blocks,
        catalog: (0, 0),
        pending: Vec::new(),
        cache: BTreeMap::new(),
        cache_bytes: 0,
        hits: 0,
        misses: 0,
        dirty: false,
        last_commit: crate::idt::ticks(),
        hint: DATA_START,
    };
    for b in 0..DATA_START { fs.mark(b, true); }
    fs.entries.insert(String::from("/"), Entry {
        path: String::from("/"), dir: true, flags: 0, size: 0, stored: 0, crc: 0,
        mtime: now_stamp(), extents: Vec::new(), inline: Vec::new(),
    });
    fs.commit()?;
    with(|f| *f = Some(fs));
    // Alles auf der SSD als frei melden
    disk_trim(&[(DATA_START * SPB + 64, sectors.saturating_sub(DATA_START * SPB + 64))]);
    Ok(())
}

// ------------------------------------------------------------------ Dateien

fn ensure_dirs(fs: &mut Fs, path: &str) {
    let p = parent(path);
    if p != "/" && !fs.entries.contains_key(&p) {
        ensure_dirs(fs, &p);
    }
    if !fs.entries.contains_key(&p) {
        fs.entries.insert(p.clone(), Entry {
            path: p, dir: true, flags: 0, size: 0, stored: 0, crc: 0,
            mtime: now_stamp(), extents: Vec::new(), inline: Vec::new(),
        });
    }
}

/// Puffer anlegen, ohne bei Speichermangel den Kernel anzuhalten
fn buffer(len: usize) -> Result<Vec<u8>, &'static str> {
    let mut v = Vec::new();
    v.try_reserve_exact(len).map_err(|_| "Zu wenig Arbeitsspeicher")?;
    v.resize(len, 0);
    Ok(v)
}

pub fn write(path: &str, data: &[u8]) -> Result<(), &'static str> {
    let mut v = buffer(data.len())?;
    v.copy_from_slice(data);
    write_shared(path, Arc::new(v))
}

/// Wie write, die Daten wandern ohne weitere Kopie in den Datei-Cache
pub fn write_shared(path: &str, data: Arc<Vec<u8>>) -> Result<(), &'static str> {
    let path = normalize(path)?;
    if path == "/" { return Err("Ungültiger Name"); }
    // Kompression lohnt sich ab 10 % Ersparnis
    let mut stored = Vec::new();
    let mut flags = 0;
    if data.len() >= 64 {
        if let Ok(mut c) = buffer(lz4_flex::block::get_maximum_output_size(data.len())) {
            if let Ok(n) = lz4_flex::block::compress_into(&data, &mut c) {
                if n * 10 < data.len() * 9 {
                    c.truncate(n);
                    c.shrink_to_fit();
                    stored = c;
                    flags = F_COMP;
                }
            }
        }
    }
    let packed: &[u8] = if flags & F_COMP != 0 { &stored } else { &data };
    let crc = crc32(packed);
    with(|f| {
        let fs = f.as_mut().ok_or("Kein Dateisystem")?;
        if let Some(e) = fs.entries.get(&path) {
            if e.dir { return Err("Ist ein Ordner"); }
        }
        ensure_dirs(fs, &path);
        let mut e = Entry {
            path: path.clone(), dir: false, flags, size: data.len() as u64, stored: packed.len() as u64,
            crc, mtime: now_stamp(), extents: Vec::new(), inline: Vec::new(),
        };
        if packed.len() <= INLINE_MAX {
            e.flags |= F_INLINE;
            e.inline = packed.to_vec();
        } else {
            let nb = packed.len().div_ceil(BS) as u64;
            let exts = fs.alloc_or_commit(nb).ok_or("Laufwerk voll")?;
            let mut off = 0;
            for &(start, len) in &exts {
                let n = (packed.len() - off).min(len as usize * BS);
                let full = n / BS * BS;
                let mut res = if full > 0 { disk_write(start, &packed[off..off + full]) } else { Ok(()) };
                if res.is_ok() && n > full {
                    // letzter, angebrochener Block
                    let mut tail = vec![0u8; BS];
                    tail[..n - full].copy_from_slice(&packed[off + full..off + n]);
                    res = disk_write(start + (full / BS) as u64, &tail);
                }
                if let Err(er) = res {
                    for &x in &exts { fs.mark_ext(x, false); }
                    return Err(er);
                }
                off += n;
            }
            e.extents = exts;
        }
        if let Some(old) = fs.entries.insert(path.clone(), e) {
            fs.pending.extend(old.extents);
        }
        fs.cache_put(&path, data.clone());
        fs.touch()
    })
}

pub fn read(path: &str) -> Result<Vec<u8>, &'static str> {
    let d = read_shared(path)?;
    Arc::try_unwrap(d).or_else(|d| {
        let mut v = buffer(d.len())?;
        v.copy_from_slice(&d);
        Ok(v)
    })
}

/// Datei lesen, ohne den Inhalt zu kopieren, wenn er schon im Cache liegt
pub fn read_shared(path: &str) -> Result<Arc<Vec<u8>>, &'static str> {
    let path = normalize(path)?;
    with(|f| {
        let fs = f.as_mut().ok_or("Kein Dateisystem")?;
        if let Some(c) = fs.cache.get_mut(&path) {
            c.last = crate::idt::ticks();
            let d = c.data.clone();
            fs.hits += 1;
            return Ok(d);
        }
        fs.misses += 1;
        let e = fs.entries.get(&path).ok_or("Datei nicht gefunden")?.clone();
        if e.dir { return Err("Ist ein Ordner"); }
        let stored = if e.flags & F_INLINE != 0 {
            e.inline.clone()
        } else {
            let total: usize = e.extents.iter().map(|x| x.1 as usize * BS).sum();
            let mut buf = buffer(total)?;
            let mut off = 0;
            for &(s, l) in &e.extents {
                let n = l as usize * BS;
                disk_read(s, &mut buf[off..off + n])?;
                off += n;
            }
            buf.truncate(e.stored as usize);
            buf
        };
        if crc32(&stored) != e.crc { return Err("Datei beschädigt (Prüfsumme)"); }
        let data = Arc::new(if e.flags & F_COMP != 0 {
            let mut out = buffer(e.size as usize)?;
            let n = lz4_flex::block::decompress_into(&stored, &mut out).map_err(|_| "Datei beschädigt")?;
            if n != out.len() { return Err("Datei beschädigt"); }
            out
        } else {
            stored
        });
        fs.cache_put(&path, data.clone());
        Ok(data)
    })
}

/// Vorgemerkte Aenderungen jetzt dauerhaft machen
pub fn sync() {
    with(|f| if let Some(fs) = f.as_mut() { if fs.dirty { let _ = fs.commit(); } });
}

/// Hintergrund-Task: vorgemerkte Aenderungen regelmaessig sichern
pub fn sync_task() {
    loop {
        crate::sched::sleep_ms(500);
        with(|f| if let Some(fs) = f.as_mut() {
            if fs.dirty && crate::idt::ticks().saturating_sub(fs.last_commit) >= COMMIT_MS { let _ = fs.commit(); }
        });
    }
}

/// Angaben zu einem einzelnen Pfad
pub fn stat(path: &str) -> Option<DirEntry> {
    let path = normalize(path).ok()?;
    with(|f| {
        let fs = f.as_ref()?;
        let e = fs.entries.get(&path)?;
        Some(dir_entry(e))
    })
}

fn dir_entry(e: &Entry) -> DirEntry {
    DirEntry {
        name: e.path.rsplit('/').next().unwrap_or("").to_string(), dir: e.dir, size: e.size, stored: e.stored,
        compressed: e.flags & F_COMP != 0, mtime: e.mtime,
    }
}

pub fn exists(path: &str) -> bool {
    let Ok(path) = normalize(path) else { return false };
    with(|f| f.as_ref().map_or(false, |fs| fs.entries.contains_key(&path)))
}

pub fn mkdir(path: &str) -> Result<(), &'static str> {
    let path = normalize(path)?;
    with(|f| {
        let fs = f.as_mut().ok_or("Kein Dateisystem")?;
        if fs.entries.contains_key(&path) { return Err("Existiert bereits"); }
        ensure_dirs(fs, &path);
        fs.entries.insert(path.clone(), Entry {
            path, dir: true, flags: 0, size: 0, stored: 0, crc: 0,
            mtime: now_stamp(), extents: Vec::new(), inline: Vec::new(),
        });
        fs.touch()
    })
}

pub fn delete(path: &str) -> Result<(), &'static str> {
    let path = normalize(path)?;
    if path == "/" { return Err("Wurzel kann nicht gelöscht werden"); }
    with(|f| {
        let fs = f.as_mut().ok_or("Kein Dateisystem")?;
        let e = fs.entries.get(&path).ok_or("Nicht gefunden")?;
        if e.dir {
            let prefix = alloc::format!("{}/", path);
            if fs.entries.range(prefix.clone()..).next().map_or(false, |(k, _)| k.starts_with(&prefix)) { return Err("Ordner ist nicht leer"); }
        }
        let e = fs.entries.remove(&path).unwrap();
        fs.pending.extend(e.extents);
        fs.cache_drop(&path);
        fs.touch()
    })
}

/// Inhalt von /tmp loeschen (beim Start, wie unter Linux): alte Sperrdateien und Sockets
/// wuerden sonst z. B. den naechsten Start von Xwayland verhindern. Liefert die Anzahl.
pub fn clear_tmp() -> usize {
    with(|f| {
        let Some(fs) = f.as_mut() else { return 0 };
        let keys: Vec<String> = fs.entries.keys().filter(|k| k.starts_with("/tmp/")).cloned().collect();
        if keys.is_empty() { return 0; }
        for k in &keys {
            if let Some(e) = fs.entries.remove(k) { fs.pending.extend(e.extents); }
            fs.cache_drop(k);
        }
        let _ = fs.commit();
        keys.len()
    })
}

/// Datei oder Ordner umbenennen bzw. verschieben (Ordner samt Inhalt).
/// Es werden nur Verzeichniseintraege geaendert, keine Daten kopiert.
pub fn rename(from: &str, to: &str) -> Result<(), &'static str> { rename_opt(from, to, false) }

/// Wie rename, ersetzt aber eine vorhandene Datei (oder einen leeren Ordner) in einem Schritt.
/// So speichern Linux-Programme: neu schreiben, dann ueber die alte Datei umbenennen.
pub fn rename_over(from: &str, to: &str) -> Result<(), &'static str> { rename_opt(from, to, true) }

fn rename_opt(from: &str, to: &str, over: bool) -> Result<(), &'static str> {
    let from = normalize(from)?;
    let to = normalize(to)?;
    if from == "/" { return Err("Wurzel kann nicht umbenannt werden"); }
    if from == to { return Ok(()); }
    let from_prefix = alloc::format!("{}/", from);
    if to.starts_with(&from_prefix) { return Err("Ordner kann nicht in sich selbst verschoben werden"); }
    with(|f| {
        let fs = f.as_mut().ok_or("Kein Dateisystem")?;
        let dir = fs.entries.get(&from).ok_or("Nicht gefunden")?.dir;
        if let Some(old) = fs.entries.get(&to) {
            if !over { return Err("Name existiert bereits"); }
            if old.dir != dir { return Err("Datei und Ordner lassen sich nicht ersetzen"); }
            let inside = alloc::format!("{}/", to);
            if fs.entries.range(inside.clone()..).next().map_or(false, |(k, _)| k.starts_with(&inside)) { return Err("Ordner ist nicht leer"); }
        }
        match fs.entries.get(&parent(&to)) {
            Some(e) if e.dir => {}
            _ => return Err("Zielordner nicht gefunden"),
        }
        if let Some(e) = fs.entries.remove(&to) { fs.pending.extend(e.extents); fs.cache_drop(&to); }
        let keys: Vec<String> = fs.entries.keys()
            .filter(|k| **k == from || k.starts_with(&from_prefix))
            .cloned().collect();
        for k in keys {
            let mut e = fs.entries.remove(&k).unwrap();
            fs.cache_drop(&k);
            let nk = alloc::format!("{}{}", to, &k[from.len()..]);
            e.path = nk.clone();
            fs.entries.insert(nk, e);
        }
        fs.touch()
    })
}

/// Zeitstempel einer Datei als "TT.MM.JJJJ HH:MM"
pub fn stamp_str(t: u32) -> String {
    alloc::format!("{:02}.{:02}.{} {:02}:{:02}", (t >> 17) & 31, (t >> 22) & 15, 2000 + (t >> 26), (t >> 12) & 31, (t >> 6) & 63)
}

pub fn list(dir: &str) -> Result<Vec<DirEntry>, &'static str> {
    let dir = normalize(dir)?;
    with(|f| {
        let fs = f.as_ref().ok_or("Kein Dateisystem")?;
        match fs.entries.get(&dir) {
            Some(e) if e.dir => {}
            Some(_) => return Err("Kein Ordner"),
            None => return Err("Ordner nicht gefunden"),
        }
        let mut out = Vec::new();
        // nur den passenden Bereich des sortierten Katalogs ansehen, Unterordner ueberspringen
        let prefix = if dir == "/" { String::from("/") } else { alloc::format!("{}/", dir) };
        let mut key = prefix.clone();
        while let Some((k, e)) = fs.entries.range(key.clone()..).next() {
            if !k.starts_with(&prefix) { break; }
            let rest = &k[prefix.len()..];
            match rest.find('/') {
                // Inhalt eines Unterordners: hinter diesen springen ('0' folgt auf '/')
                Some(i) => { key = alloc::format!("{}{}0", prefix, &rest[..i]); continue; }
                None => {}
            }
            key = alloc::format!("{}\0", k);
            if rest.is_empty() { continue; }
            out.push(dir_entry(e));
        }
        out.sort_by(|a, b| b.dir.cmp(&a.dir).then(a.name.cmp(&b.name)));
        Ok(out)
    })
}

pub fn is_dir(path: &str) -> bool {
    let Ok(path) = normalize(path) else { return false };
    with(|f| f.as_ref().and_then(|fs| fs.entries.get(&path)).map_or(false, |e| e.dir))
}

pub fn info() -> Option<Info> {
    let model = volume().and_then(|v| blk::info(v.disk)).map(|i| (i.model, i.trim)).unwrap_or((String::new(), false));
    with(|f| {
        let fs = f.as_ref()?;
        let files = fs.entries.values().filter(|e| !e.dir).count();
        Some(Info {
            label: fs.label.clone(),
            model: model.0,
            blocks: fs.blocks,
            free_blocks: fs.free,
            files,
            dirs: fs.entries.len() - files,
            generation: fs.generation,
            cache_bytes: fs.cache_bytes,
            cache_hits: fs.hits,
            cache_misses: fs.misses,
            trim: model.1,
            bytes_logical: fs.entries.values().map(|e| e.size).sum(),
            bytes_stored: fs.entries.values().map(|e| e.stored).sum(),
        })
    })
}

pub fn cache_clear() {
    with(|f| if let Some(fs) = f.as_mut() {
        fs.cache.clear();
        fs.cache_bytes = 0;
    });
}

/// Regelmaessig aufrufen: Cache verkleinern, wenn RAM knapp wird.
/// Der Cache darf hoechstens die Haelfte des freien RAMs belegen.
pub fn maintain() {
    let free = without_interrupts(|| crate::memory::stats().frames_free) * 4096;
    with(|f| {
        let Some(fs) = f.as_mut() else { return };
        let limit = (free + fs.cache_bytes) / 2;
        while fs.cache_bytes > limit || (free < 32 * 1024 * 1024 && fs.cache_bytes > 0) {
            let oldest = fs.cache.iter().min_by_key(|(_, c)| c.last).map(|(k, _)| k.clone());
            match oldest {
                Some(k) => fs.cache_drop(&k),
                None => break,
            }
            if free >= 32 * 1024 * 1024 && fs.cache_bytes <= limit { break; }
        }
    });
}
