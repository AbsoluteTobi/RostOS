//! Blockgeraete: alle Laufwerke (SATA, spaeter NVMe) hinter einer Schnittstelle.
//! Jedes Laufwerk hat eine Sperre; Tasks, die warten, geben die CPU ab.

extern crate alloc;

use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};

pub enum Dev {
    Ahci(crate::ahci::Disk),
    Nvme(crate::nvme::Disk),
    /// USB-Stick oder USB-Festplatte
    Usb(crate::xhci::UsbDisk),
    /// Laufwerk im Arbeitsspeicher (wenn keine freie Platte da ist; weg nach dem Ausschalten)
    Ram(Vec<Vec<u8>>),
}

/// RAM-Laufwerk in Stuecken zu 1 MiB (grosse zusammenhaengende Bloecke gibt es nicht)
pub const RAM_CHUNK_SHIFT: usize = 20;

/// So viel Arbeitsspeicher laesst das RAM-Laufwerk immer fuer Programme uebrig
const RAM_KEEP: u64 = 128 << 20;

/// RAM-Laufwerk mit `mib` MiB anlegen. Belegt wird erst, was beschrieben ist (leeres Stueck = Nullen).
pub fn new_ram(mib: usize) -> Dev { Dev::Ram((0..mib).map(|_| Vec::new()).collect()) }

#[derive(Clone)]
pub struct Info {
    pub kind: &'static str,
    pub model: String,
    pub sectors: u64,
    pub trim: bool,
    pub port: u32,
}

impl Dev {
    pub fn read(&mut self, lba: u64, out: &mut [u8]) -> Result<(), &'static str> {
        match self {
            Dev::Ahci(d) => d.read(lba, out),
            Dev::Nvme(d) => d.read(lba, out),
            Dev::Usb(d) => d.read(lba, out),
            Dev::Ram(m) => {
                for (k, sec) in out.chunks_mut(512).enumerate() {
                    let o = (lba as usize + k) * 512;
                    let c = m.get(o >> RAM_CHUNK_SHIFT).ok_or("außerhalb des RAM-Laufwerks")?;
                    let i = o & ((1 << RAM_CHUNK_SHIFT) - 1);
                    if c.is_empty() { sec.fill(0); } else { sec.copy_from_slice(&c[i..i + sec.len()]); }
                }
                Ok(())
            }
        }
    }
    pub fn write(&mut self, lba: u64, data: &[u8]) -> Result<(), &'static str> {
        match self {
            Dev::Ahci(d) => d.write(lba, data),
            Dev::Nvme(d) => d.write(lba, data),
            Dev::Usb(d) => d.write(lba, data),
            Dev::Ram(m) => {
                for (k, sec) in data.chunks(512).enumerate() {
                    let o = (lba as usize + k) * 512;
                    let c = m.get_mut(o >> RAM_CHUNK_SHIFT).ok_or("außerhalb des RAM-Laufwerks")?;
                    let i = o & ((1 << RAM_CHUNK_SHIFT) - 1);
                    if c.is_empty() {
                        if sec.iter().all(|&b| b == 0) { continue; }
                        if crate::memory::stats().frames_free * 4096 < RAM_KEEP || c.try_reserve_exact(1 << RAM_CHUNK_SHIFT).is_err() { return Err("Arbeitsspeicher voll"); }
                        c.resize(1 << RAM_CHUNK_SHIFT, 0);
                    }
                    c[i..i + sec.len()].copy_from_slice(sec);
                }
                Ok(())
            }
        }
    }
    pub fn flush(&mut self) -> Result<(), &'static str> {
        match self { Dev::Ahci(d) => d.flush(), Dev::Nvme(d) => d.flush(), Dev::Usb(d) => d.flush(), Dev::Ram(_) => Ok(()) }
    }
    pub fn trim(&mut self, ranges: &[(u64, u64)]) -> Result<(), &'static str> {
        match self { Dev::Ahci(d) => d.trim(ranges), Dev::Nvme(d) => d.trim(ranges), Dev::Usb(_) => Ok(()),
            // ganz freie Stuecke zurueckgeben
            Dev::Ram(m) => {
                for &(start, n) in ranges {
                    let (a, b) = (start as usize * 512, (start + n) as usize * 512);
                    let one = (1 << RAM_CHUNK_SHIFT) - 1;
                    for c in (a + one) >> RAM_CHUNK_SHIFT..b >> RAM_CHUNK_SHIFT { if let Some(c) = m.get_mut(c) { *c = Vec::new(); } }
                }
                Ok(())
            }
        }
    }
    pub fn info(&self) -> Info {
        match self {
            Dev::Ahci(d) => Info { kind: "SATA", model: d.model.clone(), sectors: d.sectors, trim: d.trim, port: d.port_no },
            Dev::Nvme(d) => Info { kind: "NVMe", model: d.model.clone(), sectors: d.sectors, trim: d.trim, port: d.nsid },
            Dev::Usb(d) => Info { kind: "USB", model: d.model.clone(), sectors: d.sectors, trim: false, port: d.id as u32 },
            Dev::Ram(m) => Info { kind: "RAM", model: String::from("Arbeitsspeicher-Laufwerk"), sectors: ((m.len() as u64) << RAM_CHUNK_SHIFT) / 512, trim: true, port: 0 },
        }
    }
}

struct Slot {
    lock: AtomicBool,
    dev: Dev,
}

static mut DISKS: Vec<Slot> = Vec::new();

fn disks() -> &'static mut Vec<Slot> {
    unsafe { &mut *core::ptr::addr_of_mut!(DISKS) }
}

/// Nur beim Hochfahren (ein Kern, keine anderen Tasks)
pub fn add(d: Dev) {
    // Platz vorhalten: spaeter eingesteckte USB-Laufwerke duerfen die Liste nicht umziehen lassen
    if disks().capacity() < 32 { disks().reserve_exact(32 - disks().len()); }
    if disks().len() >= 32 { return; }
    disks().push(Slot { lock: AtomicBool::new(false), dev: d });
}

pub fn count() -> usize {
    disks().len()
}

pub fn info(i: usize) -> Option<Info> {
    with(i, |d| d.info())
}

pub fn all() -> Vec<Info> {
    (0..count()).filter_map(info).collect()
}

/// Exklusiver Zugriff auf Laufwerk `i`
pub fn with<R>(i: usize, f: impl FnOnce(&mut Dev) -> R) -> Option<R> {
    let slot = disks().get_mut(i)?;
    while slot.lock.compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed).is_err() {
        crate::sched::yield_now();
    }
    let r = f(&mut slot.dev);
    slot.lock.store(false, Ordering::Release);
    Some(r)
}

// ------------------------------------------------------------- Partitionen

pub const PART_ROSTFS: u8 = 0x7F; // MBR-Typ fuer die RostFS-Partition einer Installation

#[derive(Clone, Copy)]
pub struct Part {
    pub kind: u8,
    pub start: u64,
    pub sectors: u64,
}

/// MBR-Partitionstabelle lesen (leer, wenn keine gueltige MBR-Signatur da ist)
pub fn partitions(i: usize) -> Vec<Part> {
    let mut b = alloc::vec![0u8; 512];
    let mut out = Vec::new();
    if with(i, |d| d.read(0, &mut b)).unwrap_or(Err("")).is_err() { return out; }
    if b[510] != 0x55 || b[511] != 0xAA { return out; }
    for p in 0..4 {
        let e = &b[446 + p * 16..462 + p * 16];
        let kind = e[4];
        let start = u32::from_le_bytes([e[8], e[9], e[10], e[11]]) as u64;
        let n = u32::from_le_bytes([e[12], e[13], e[14], e[15]]) as u64;
        if kind != 0 && n > 0 { out.push(Part { kind, start, sectors: n }); }
    }
    out
}

/// Was liegt auf dem Laufwerk? (fuer Installer und Anzeige)
#[derive(Clone, Copy, PartialEq)]
pub enum Content {
    Blank,
    RostOS,      // fertige Installation (MBR mit RostFS-Partition)
    RostFSWhole, // ganze Platte als RostFS (Datenlaufwerk)
    Gpt,         // GPT (z. B. Windows/Linux)
    Mbr,         // MBR mit fremden Partitionen
    StartMedium, // RostOS-Startmedium (USB-Image)
    Unknown,
}

pub fn content(i: usize) -> Content {
    let mut b = alloc::vec![0u8; 32 * 1024];
    if with(i, |d| d.read(0, &mut b)).unwrap_or(Err("")).is_err() { return Content::Unknown; }
    if b.iter().all(|&x| x == 0) { return Content::Blank; }
    if &b[512..520] == b"EFI PART" { return Content::Gpt; }
    if crate::fs::looks_like_rostfs(&b) { return Content::RostFSWhole; }
    if b[510] == 0x55 && b[511] == 0xAA {
        if partitions(i).iter().any(|p| p.kind == PART_ROSTFS) { return Content::RostOS; }
        if &b[4088..4092] == b"RKSC" { return Content::StartMedium; }
        return Content::Mbr;
    }
    Content::Unknown
}

pub fn content_name(c: Content) -> &'static str {
    match c {
        Content::Blank => "leer",
        Content::RostOS => "RostOS installiert",
        Content::RostFSWhole => "RostFS-Datenlaufwerk",
        Content::Gpt => "enthält Daten (GPT, z. B. Windows)",
        Content::Mbr => "enthält Daten (MBR-Partitionen)",
        Content::StartMedium => "RostOS-Startmedium",
        Content::Unknown => "enthält Daten",
    }
}
