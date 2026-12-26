//! NVMe-Treiber (M.2-/PCIe-SSDs). Abfragebetrieb (Polling), eine I/O-Warteschlange
//! pro Laufwerk, 64-KiB-Transfers ueber einen festen DMA-Puffer.

extern crate alloc;

use crate::memory;
use crate::pci::Device;
use alloc::string::String;
use alloc::vec::Vec;
use core::ptr::{read_volatile, write_volatile};

const QSIZE: u16 = 64;
const DMA_BYTES: usize = 64 * 1024;

pub struct Disk {
    regs: u64,
    dstrd: u64,
    io_sq: u64,
    io_cq: u64,
    sq_tail: u16,
    cq_head: u16,
    phase: u16,
    cid: u16,
    dma: u64,
    prp_list: u64,
    pub nsid: u32,
    pub sectors: u64,
    pub model: String,
    pub trim: bool,
}

unsafe fn r32(b: u64, o: u64) -> u32 { read_volatile((b + o) as *const u32) }
unsafe fn w32(b: u64, o: u64, v: u32) { write_volatile((b + o) as *mut u32, v) }
unsafe fn r64(b: u64, o: u64) -> u64 { r32(b, o) as u64 | (r32(b, o + 4) as u64) << 32 }
unsafe fn w64(b: u64, o: u64, v: u64) { w32(b, o, v as u32); w32(b, o + 4, (v >> 32) as u32); }

fn zeroed_page() -> Option<u64> {
    let p = memory::alloc_pages(0)?;
    unsafe { crate::mem::memset(p as *mut u8, 0, 4096) };
    Some(p)
}

/// Eine Warteschlange (Admin oder I/O) im Abfragebetrieb
struct Queue {
    sq: u64,
    cq: u64,
    tail: u16,
    head: u16,
    phase: u16,
    qid: u64,
}

impl Queue {
    /// Befehl abschicken und auf das Ergebnis warten. Liefert (Status, DW0).
    unsafe fn run(&mut self, regs: u64, dstrd: u64, cmd: &[u32; 16]) -> Result<u32, &'static str> {
        let slot = (self.sq + self.tail as u64 * 64) as *mut u32;
        for (i, &v) in cmd.iter().enumerate() { write_volatile(slot.add(i), v); }
        self.tail = (self.tail + 1) % QSIZE;
        w32(regs, 0x1000 + (2 * self.qid) * (4 << dstrd), self.tail as u32);
        let cqe = (self.cq + self.head as u64 * 16) as *const u32;
        let mut spins = 0u64;
        loop {
            let st = read_volatile(cqe.add(3));
            if (st >> 16) as u16 & 1 == self.phase {
                let dw0 = read_volatile(cqe);
                self.head += 1;
                if self.head == QSIZE { self.head = 0; self.phase ^= 1; }
                w32(regs, 0x1000 + (2 * self.qid + 1) * (4 << dstrd), self.head as u32);
                let status = (st >> 17) & 0x7FFF;
                return if status == 0 { Ok(dw0) } else { Err("NVMe-Befehl fehlgeschlagen") };
            }
            spins += 1;
            if spins > 200_000_000 { return Err("NVMe antwortet nicht"); }
            core::hint::spin_loop();
        }
    }
}

pub fn init(devs: &[Device]) -> Vec<Disk> {
    let mut out = Vec::new();
    for d in devs.iter().filter(|d| d.class == 0x01 && d.subclass == 0x08 && d.prog_if == 0x02) {
        if let Some(disk) = unsafe { init_ctrl(d) } { out.push(disk); }
    }
    out
}

/// Warten auf CSTS.RDY. Beim Hochfahren laeuft noch kein Timer, darum zaehlen
/// wir Warteschleifen (grob 20-100 Mikrosekunden pro Durchlauf).
unsafe fn wait_ready(regs: u64, ready: bool, timeout_ms: u64) -> bool {
    for _ in 0..timeout_ms * 50 {
        if (r32(regs, 0x1C) & 1 != 0) == ready { return true; }
        if r32(regs, 0x1C) & 2 != 0 { return false; } // fataler Controllerfehler
        for _ in 0..2000 { core::hint::spin_loop(); }
    }
    false
}

unsafe fn init_ctrl(dev: &Device) -> Option<Disk> {
    dev.enable_dma();
    let lo = dev.bar(0) as u64;
    let regs = if lo & 0x6 == 0x4 { (lo & !0xF) | (dev.bar(1) as u64) << 32 } else { lo & !0xF };
    if regs == 0 { return None; }
    memory::map_mmio(regs, 0x2000);
    let cap = r64(regs, 0x00);
    let dstrd = (cap >> 32) & 0xF;
    let to_ms = (((cap >> 24) & 0xFF) * 500).max(500).min(30_000);
    let mqes = (cap & 0xFFFF) as u16 + 1;
    if mqes < QSIZE { return None; }
    if (cap >> 37) & 1 == 0 { return None; } // NVM-Befehlssatz fehlt

    // Controller abschalten und neu aufsetzen
    w32(regs, 0x14, r32(regs, 0x14) & !1);
    if !wait_ready(regs, false, to_ms) { return None; }
    let asq = zeroed_page()?;
    let acq = zeroed_page()?;
    w32(regs, 0x24, ((QSIZE as u32 - 1) << 16) | (QSIZE as u32 - 1));
    w64(regs, 0x28, asq);
    w64(regs, 0x30, acq);
    w32(regs, 0x14, (6 << 16) | (4 << 20) | 1); // IOSQES=64 B, IOCQES=16 B, 4-KiB-Seiten, an
    if !wait_ready(regs, true, to_ms) { return None; }
    let mut admin = Queue { sq: asq, cq: acq, tail: 0, head: 0, phase: 1, qid: 0 };

    // Controller identifizieren
    let id = zeroed_page()?;
    let mut c = [0u32; 16];
    c[0] = 0x06 | (1 << 16);
    c[6] = id as u32;
    c[7] = (id >> 32) as u32;
    c[10] = 1;
    admin.run(regs, dstrd, &c).ok()?;
    let idb = core::slice::from_raw_parts(id as *const u8, 4096);
    let model = String::from_utf8_lossy(&idb[24..64]).trim().into();
    let oncs = u16::from_le_bytes([idb[520], idb[521]]);
    let trim = oncs & (1 << 2) != 0;

    // Namespace 1
    crate::mem::memset(id as *mut u8, 0, 4096);
    let mut c = [0u32; 16];
    c[0] = 0x06 | (2 << 16);
    c[1] = 1;
    c[6] = id as u32;
    c[7] = (id >> 32) as u32;
    c[10] = 0;
    admin.run(regs, dstrd, &c).ok()?;
    let idb = core::slice::from_raw_parts(id as *const u8, 4096);
    let nsze = u64::from_le_bytes(idb[0..8].try_into().ok()?);
    let flbas = (idb[26] & 0xF) as usize;
    let lbads = idb[128 + flbas * 4 + 2];
    memory::free_pages(id, 0);
    if nsze == 0 || lbads != 9 { return None; } // nur 512-Byte-Sektoren (Standard bei fast allen SSDs)

    // I/O-Warteschlangen anlegen (erst Completion, dann Submission)
    let io_cq = zeroed_page()?;
    let io_sq = zeroed_page()?;
    let mut c = [0u32; 16];
    c[0] = 0x05 | (3 << 16);
    c[6] = io_cq as u32;
    c[7] = (io_cq >> 32) as u32;
    c[10] = ((QSIZE as u32 - 1) << 16) | 1;
    c[11] = 1; // physisch zusammenhaengend, keine Interrupts
    admin.run(regs, dstrd, &c).ok()?;
    let mut c = [0u32; 16];
    c[0] = 0x01 | (4 << 16);
    c[6] = io_sq as u32;
    c[7] = (io_sq >> 32) as u32;
    c[10] = ((QSIZE as u32 - 1) << 16) | 1;
    c[11] = (1 << 16) | 1;
    admin.run(regs, dstrd, &c).ok()?;

    let dma = memory::alloc_pages(4)?; // 16 Seiten = 64 KiB am Stueck
    let prp_list = zeroed_page()?;
    for i in 1..16u64 {
        write_volatile((prp_list as *mut u64).add(i as usize - 1), dma + i * 4096);
    }
    Some(Disk {
        regs, dstrd, io_sq, io_cq, sq_tail: 0, cq_head: 0, phase: 1, cid: 0, dma, prp_list,
        nsid: 1, sectors: nsze, model, trim,
    })
}

impl Disk {
    fn io(&mut self, opcode: u32, lba: u64, count: u64, extra: &[(usize, u32)]) -> Result<u32, &'static str> {
        let mut q = Queue { sq: self.io_sq, cq: self.io_cq, tail: self.sq_tail, head: self.cq_head, phase: self.phase, qid: 1 };
        self.cid = self.cid.wrapping_add(1);
        let mut c = [0u32; 16];
        c[0] = opcode | (self.cid as u32) << 16;
        c[1] = self.nsid;
        if count > 0 {
            let bytes = count * 512;
            c[6] = self.dma as u32;
            c[7] = (self.dma >> 32) as u32;
            let p2 = if bytes <= 4096 { 0 } else if bytes <= 8192 { self.dma + 4096 } else { self.prp_list };
            c[8] = p2 as u32;
            c[9] = (p2 >> 32) as u32;
            c[10] = lba as u32;
            c[11] = (lba >> 32) as u32;
            c[12] = (count - 1) as u32;
        }
        for &(i, v) in extra { c[i] = v; }
        let r = unsafe { q.run(self.regs, self.dstrd, &c) };
        self.sq_tail = q.tail;
        self.cq_head = q.head;
        self.phase = q.phase;
        r
    }

    pub fn read(&mut self, lba: u64, out: &mut [u8]) -> Result<(), &'static str> {
        let mut done = 0usize;
        while done < out.len() {
            let n = (out.len() - done).min(DMA_BYTES);
            let secs = ((n + 511) / 512) as u64;
            self.io(0x02, lba + (done / 512) as u64, secs, &[])?;
            unsafe { core::ptr::copy_nonoverlapping(self.dma as *const u8, out.as_mut_ptr().add(done), n) };
            done += n;
        }
        Ok(())
    }

    pub fn write(&mut self, lba: u64, data: &[u8]) -> Result<(), &'static str> {
        let mut done = 0usize;
        while done < data.len() {
            let n = (data.len() - done).min(DMA_BYTES);
            let secs = ((n + 511) / 512) as u64;
            unsafe {
                core::ptr::copy_nonoverlapping(data.as_ptr().add(done), self.dma as *mut u8, n);
                if n % 512 != 0 { crate::mem::memset((self.dma + n as u64) as *mut u8, 0, 512 - n % 512); }
            }
            self.io(0x01, lba + (done / 512) as u64, secs, &[])?;
            done += n;
        }
        Ok(())
    }

    pub fn flush(&mut self) -> Result<(), &'static str> {
        self.io(0x00, 0, 0, &[]).map(|_| ())
    }

    /// Freie Bereiche melden (Dataset Management / Deallocate)
    pub fn trim(&mut self, ranges: &[(u64, u64)]) -> Result<(), &'static str> {
        if !self.trim { return Ok(()); }
        for chunk in ranges.chunks(256) {
            unsafe {
                crate::mem::memset(self.dma as *mut u8, 0, 4096);
                let p = self.dma as *mut u32;
                let mut n = 0;
                for &(start, len) in chunk {
                    let mut s = start;
                    let mut left = len;
                    while left > 0 && n < 256 {
                        let l = left.min(0xFFFF_FFFF);
                        write_volatile(p.add(n * 4 + 1), l as u32);
                        write_volatile(p.add(n * 4 + 2), s as u32);
                        write_volatile(p.add(n * 4 + 3), (s >> 32) as u32);
                        n += 1;
                        s += l;
                        left -= l;
                    }
                }
                if n == 0 { continue; }
                let mut c = [0u32; 16];
                self.cid = self.cid.wrapping_add(1);
                c[0] = 0x09 | (self.cid as u32) << 16;
                c[1] = self.nsid;
                c[6] = self.dma as u32;
                c[7] = (self.dma >> 32) as u32;
                c[10] = n as u32 - 1;
                c[11] = 1 << 2;
                let mut q = Queue { sq: self.io_sq, cq: self.io_cq, tail: self.sq_tail, head: self.cq_head, phase: self.phase, qid: 1 };
                let r = q.run(self.regs, self.dstrd, &c);
                self.sq_tail = q.tail;
                self.cq_head = q.head;
                self.phase = q.phase;
                r?;
            }
        }
        Ok(())
    }
}
