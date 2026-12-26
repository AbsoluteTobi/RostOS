//! ACPI: Tabellen der Firmware lesen. Wir brauchen die MADT, die alle CPU-Kerne
//! und die Adresse des Local APIC auflistet.

extern crate alloc;

use crate::memory::phys_ptr;
use alloc::vec::Vec;

pub struct Madt {
    pub lapic_addr: u64,
    pub cpus: Vec<u8>, // APIC-IDs aller aktiven Kerne
}

unsafe fn rd8(p: u64) -> u8 { core::ptr::read_volatile(phys_ptr(p)) }
unsafe fn rd32(p: u64) -> u32 { core::ptr::read_unaligned(phys_ptr(p) as *const u32) }
unsafe fn rd64(p: u64) -> u64 { core::ptr::read_unaligned(phys_ptr(p) as *const u64) }

unsafe fn checksum_ok(p: u64, len: usize) -> bool {
    let mut s: u8 = 0;
    for i in 0..len as u64 { s = s.wrapping_add(rd8(p + i)); }
    s == 0
}

unsafe fn sig(p: u64, s: &[u8]) -> bool {
    s.iter().enumerate().all(|(i, &b)| rd8(p + i as u64) == b)
}

/// RSDP suchen: vom UEFI-Loader uebergeben oder im BIOS-Bereich
unsafe fn find_rsdp() -> Option<u64> {
    let bi = crate::boot_info();
    if bi.rsdp != 0 { return Some(bi.rsdp); }
    let ebda = (rd8(0x40E) as u64 | (rd8(0x40F) as u64) << 8) << 4;
    let mut ranges = Vec::new();
    if ebda >= 0x80000 && ebda < 0xA0000 { ranges.push((ebda, ebda + 1024)); }
    ranges.push((0xE0000, 0x100000));
    for (start, end) in ranges {
        let mut p = start;
        while p < end {
            if sig(p, b"RSD PTR ") && checksum_ok(p, 20) { return Some(p); }
            p += 16;
        }
    }
    None
}

/// ACPI-Tabelle mit dieser Signatur suchen (z. B. b"APIC", b"FACP")
pub fn find_table(want: &[u8; 4]) -> Option<u64> {
    unsafe {
        let rsdp = find_rsdp()?;
        let rev = rd8(rsdp + 15);
        let (root, entry_size) = if rev >= 2 && rd64(rsdp + 24) != 0 {
            (rd64(rsdp + 24), 8)
        } else {
            (rd32(rsdp + 16) as u64, 4)
        };
        let len = rd32(root + 4) as u64;
        let n = (len.saturating_sub(36)) / entry_size;
        for i in 0..n.min(64) {
            let t = if entry_size == 8 { rd64(root + 36 + i * 8) } else { rd32(root + 36 + i * 4) as u64 };
            if t != 0 && sig(t, want) { return Some(t); }
        }
        None
    }
}

/// I/O-Port des ACPI-PM-Timers (3,579545 MHz) und ob er 32 Bit breit ist
pub fn pm_timer() -> Option<(u16, bool)> {
    let t = find_table(b"FACP")?;
    unsafe {
        let len = rd32(t + 4);
        let flags = if len >= 116 { rd32(t + 112) } else { 0 };
        let wide = flags & (1 << 8) != 0;
        let mut port = if len >= 80 { rd32(t + 76) as u64 } else { 0 };
        if port == 0 && len >= 220 && rd8(t + 208) == 1 { port = rd64(t + 212); }
        if port == 0 || port > 0xFFFF { return None; }
        Some((port as u16, wide))
    }
}

pub fn madt() -> Option<Madt> {
    unsafe {
        for _ in 0..1 {
            let Some(t) = find_table(b"APIC") else { continue };
            let tlen = rd32(t + 4) as u64;
            let mut m = Madt { lapic_addr: rd32(t + 36) as u64, cpus: Vec::new() };
            let mut p = t + 44;
            while p + 2 <= t + tlen {
                let ty = rd8(p);
                let l = rd8(p + 1) as u64;
                if l < 2 { break; }
                match ty {
                    0 => {
                        let apic_id = rd8(p + 3);
                        let flags = rd32(p + 4);
                        if flags & 1 != 0 { m.cpus.push(apic_id); }
                    }
                    5 => m.lapic_addr = rd64(p + 4),
                    _ => {}
                }
                p += l;
            }
            return Some(m);
        }
        None
    }
}
