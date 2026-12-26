//! USB 3 Host-Controller-Treiber (xHCI) fuer Tastaturen und Maeuse.
//!
//! - Uebernahme vom BIOS/UEFI, Reset, Befehls- und Ereignis-Ring
//! - Erkennt Geraete an den Root-Ports (USB 1/2/3), auch beim Einstecken
//! - HID-Boot-Protokoll: Tastatur- und Mausberichte werden in die bestehende
//!   Eingabe eingespeist (gleiches deutsches Layout wie bei PS/2)
//! Noch nicht: USB-Hubs, Gamepads, USB-Sticks.

extern crate alloc;

use crate::memory;
use crate::pci::Device;
use alloc::string::String;
use alloc::vec::Vec;
use alloc::format;
use core::ptr::{read_volatile, write_volatile};

const RING_TRBS: usize = 256;

// TRB-Typen
const TRB_NORMAL: u32 = 1;
const TRB_SETUP: u32 = 2;
const TRB_DATA: u32 = 3;
const TRB_STATUS: u32 = 4;
const TRB_LINK: u32 = 6;
const TRB_ENABLE_SLOT: u32 = 9;
const TRB_ADDRESS_DEVICE: u32 = 11;
const TRB_CONFIGURE_EP: u32 = 12;
const TRB_EVALUATE_CTX: u32 = 13;
const EV_TRANSFER: u32 = 32;
const EV_CMD_COMPLETE: u32 = 33;
const EV_PORT_CHANGE: u32 = 34;

#[inline] unsafe fn r32(a: u64) -> u32 { read_volatile(a as *const u32) }
#[inline] unsafe fn w32(a: u64, v: u32) { write_volatile(a as *mut u32, v) }
#[inline] unsafe fn w64(a: u64, v: u64) { w32(a, v as u32); w32(a + 4, (v >> 32) as u32); }

fn page() -> Option<u64> {
    let p = memory::alloc_pages(0)?;
    unsafe { crate::mem::memset(p as *mut u8, 0, 4096) };
    Some(p)
}

fn spin(n: u64) {
    for _ in 0..n { core::hint::spin_loop(); }
}

/// Ein TRB-Ring (Befehle oder Transfers) mit Link-TRB am Ende
struct Ring {
    base: u64,
    idx: usize,
    cycle: u32,
}

impl Ring {
    fn new() -> Option<Ring> {
        let base = page()?;
        unsafe {
            let link = base + ((RING_TRBS - 1) * 16) as u64;
            w64(link, base);
            w32(link + 8, 0);
            w32(link + 12, (TRB_LINK << 10) | 2); // Toggle Cycle
        }
        Some(Ring { base, idx: 0, cycle: 1 })
    }

    /// TRB einreihen, gibt seine Adresse zurueck
    fn push(&mut self, param: u64, status: u32, control: u32) -> u64 {
        let a = self.base + (self.idx * 16) as u64;
        unsafe {
            w64(a, param);
            w32(a + 8, status);
            w32(a + 12, control | self.cycle);
        }
        self.idx += 1;
        if self.idx == RING_TRBS - 1 {
            unsafe {
                let link = self.base + ((RING_TRBS - 1) * 16) as u64;
                let c = r32(link + 12);
                w32(link + 12, (c & !1) | self.cycle);
            }
            self.idx = 0;
            self.cycle ^= 1;
        }
        a
    }
}

#[derive(Clone, Copy, PartialEq)]
pub enum Kind {
    Keyboard,
    Mouse,
}

struct Dev {
    slot: u8,
    port: u8,
    kind: Kind,
    dci: u8,
    ring: Ring,
    buf: u64,
    mps: u16,
    prev: [u8; 8],
    // Tastenwiederholung
    repeat_key: u8,
    repeat_at: u64,
}

struct Event {
    ty: u32,
    param: u64,
    status: u32,
    control: u32,
}

pub struct Xhci {
    op: u64,
    rt: u64,
    db: u64,
    ports: u32,
    ctx_size: u64,
    dcbaa: u64,
    cmd: Ring,
    ev_base: u64,
    ev_idx: usize,
    ev_cycle: u32,
    devs: Vec<Dev>,
    ep0: Vec<(u8, Ring)>, // Steuer-Ringe pro Slot
    pending: Vec<Event>,
    pub info: Vec<String>,
    port_seen: [bool; 64],
    /// USB-Speicher (Sticks, Festplatten): Bulk-Only-Transport mit SCSI-Befehlen
    msc: Vec<Msc>,
}

struct Msc {
    slot: u8,
    port: u8,
    out_dci: u8,
    in_dci: u8,
    out_ring: Ring,
    in_ring: Ring,
    /// Seite fuer CBW (Offset 0) und CSW (Offset 512)
    cmd: u64,
    /// 64-KiB-Puffer fuer Daten (an 64 KiB ausgerichtet, wie xHCI es verlangt)
    data: u64,
    tag: u32,
    gone: bool,
}

const MSC_CHUNK: usize = 64 * 1024;

pub fn init(devs: &[Device]) -> Option<Xhci> {
    let d = devs.iter().find(|d| d.class == 0x0C && d.subclass == 0x03 && d.prog_if == 0x30)?;
    d.enable_dma();
    let bar0 = d.bar(0);
    let mut base = (bar0 & !0xF) as u64;
    if bar0 & 0x6 == 0x4 {
        base |= (d.bar(1) as u64) << 32; // 64-Bit-BAR
    }
    if base == 0 { return None; }
    memory::map_mmio(base, 0x10000);
    unsafe {
        let caplen = (r32(base) & 0xFF) as u64;
        let hcs1 = r32(base + 4);
        let hcs2 = r32(base + 8);
        let hcc1 = r32(base + 0x10);
        let op = base + caplen;
        let db = base + (r32(base + 0x14) & !3) as u64;
        let rt = base + (r32(base + 0x18) & !0x1F) as u64;
        let max_slots = (hcs1 & 0xFF).min(32);
        let ports = (hcs1 >> 24) & 0xFF;
        let ctx_size = if hcc1 & 4 != 0 { 64 } else { 32 };

        // Uebernahme vom BIOS (USB Legacy Support)
        let mut ext = ((hcc1 >> 16) & 0xFFFF) as u64 * 4;
        while ext != 0 {
            let cap = base + ext;
            let v = r32(cap);
            if v & 0xFF == 1 {
                w32(cap, v | (1 << 24)); // OS-Besitz anfordern
                for _ in 0..2_000_000 {
                    if r32(cap) & (1 << 16) == 0 { break; }
                    spin(10);
                }
                w32(cap + 4, r32(cap + 4) & 0xFFFF_0000 & !0x1F); // SMI aus
            }
            let next = ((v >> 8) & 0xFF) as u64 * 4;
            if next == 0 { break; }
            ext += next;
        }

        // Anhalten und zuruecksetzen
        w32(op, r32(op) & !1);
        for _ in 0..1_000_000 { if r32(op + 4) & 1 != 0 { break; } spin(10); }
        w32(op, r32(op) | 2);
        for _ in 0..2_000_000 { if r32(op) & 2 == 0 && r32(op + 4) & (1 << 11) == 0 { break; } spin(10); }
        spin(100_000);

        w32(op + 0x38, max_slots);
        let dcbaa = page()?;
        // Scratchpad-Seiten fuer den Controller
        let sp = (((hcs2 >> 21) & 0x1F) << 5) | ((hcs2 >> 27) & 0x1F);
        if sp > 0 {
            let arr = page()?;
            for i in 0..sp.min(512) as u64 {
                w64(arr + i * 8, page()?);
            }
            w64(dcbaa, arr);
        }
        w64(op + 0x30, dcbaa);
        let cmd = Ring::new()?;
        w64(op + 0x18, cmd.base | 1);
        // Ereignis-Ring (Interrupter 0)
        let ev_base = page()?;
        let erst = page()?;
        w64(erst, ev_base);
        w32(erst + 8, RING_TRBS as u32);
        let ir0 = rt + 0x20;
        w32(ir0 + 8, 1);
        w64(ir0 + 0x18, ev_base);
        w64(ir0 + 0x10, erst);
        // Starten
        w32(op, r32(op) | 1);
        for _ in 0..1_000_000 { if r32(op + 4) & 1 == 0 { break; } spin(10); }

        let mut x = Xhci {
            op, rt, db, ports, ctx_size, dcbaa, cmd,
            ev_base, ev_idx: 0, ev_cycle: 1,
            devs: Vec::new(), ep0: Vec::new(), pending: Vec::new(), info: Vec::new(),
            port_seen: [false; 64], msc: Vec::new(),
        };
        // Ports mit Strom versorgen
        for p in 0..ports as u64 {
            let pa = op + 0x400 + p * 0x10;
            let sc = r32(pa);
            if sc & (1 << 9) == 0 {
                w32(pa, (sc & !0x00FE_0002 & !(1 << 16)) | (1 << 9));
            }
        }
        spin(2_000_000);
        x.scan_ports();
        Some(x)
    }
}

impl Xhci {
    fn portsc(&self, p: u32) -> u64 { self.op + 0x400 + p as u64 * 0x10 }

    fn ring_db(&self, slot: u8, target: u32) {
        unsafe { w32(self.db + slot as u64 * 4, target) }
    }

    /// Ein Ereignis abholen (oder None)
    fn next_event(&mut self) -> Option<Event> {
        unsafe {
            let a = self.ev_base + (self.ev_idx * 16) as u64;
            let control = r32(a + 12);
            if control & 1 != self.ev_cycle { return None; }
            let ev = Event {
                ty: (control >> 10) & 0x3F,
                param: r32(a) as u64 | (r32(a + 4) as u64) << 32,
                status: r32(a + 8),
                control,
            };
            self.ev_idx += 1;
            if self.ev_idx == RING_TRBS {
                self.ev_idx = 0;
                self.ev_cycle ^= 1;
            }
            let next = self.ev_base + (self.ev_idx * 16) as u64;
            w64(self.rt + 0x20 + 0x18, next | 8);
            Some(ev)
        }
    }

    /// Wartet auf das Ereignis zu einem bestimmten TRB
    fn wait_for(&mut self, trb: u64, ty: u32) -> Option<Event> {
        for _ in 0..3_000_000u64 {
            if let Some(i) = self.pending.iter().position(|e| e.ty == ty && e.param == trb) {
                return Some(self.pending.remove(i));
            }
            match self.next_event() {
                Some(e) if e.ty == ty && e.param == trb => return Some(e),
                Some(e) => {
                    if self.pending.len() < 64 { self.pending.push(e); }
                }
                None => spin(50),
            }
        }
        None
    }

    fn command(&mut self, param: u64, control: u32) -> Option<(u8, u8)> {
        let trb = self.cmd.push(param, 0, control);
        self.ring_db(0, 0);
        let e = self.wait_for(trb, EV_CMD_COMPLETE)?;
        let cc = (e.status >> 24) as u8;
        let slot = (e.control >> 24) as u8;
        Some((cc, slot))
    }

    fn ep0_ring(&mut self, slot: u8) -> &mut Ring {
        let i = self.ep0.iter().position(|(s, _)| *s == slot).unwrap();
        &mut self.ep0[i].1
    }

    /// Steuer-Transfer ueber Endpunkt 0
    fn control(&mut self, slot: u8, req_type: u8, req: u8, value: u16, index: u16, len: u16, buf: u64) -> bool {
        let setup = req_type as u64 | (req as u64) << 8 | (value as u64) << 16 | (index as u64) << 32 | (len as u64) << 48;
        let input = req_type & 0x80 != 0;
        let trt = if len == 0 { 0 } else if input { 3 } else { 2 };
        let ring = self.ep0_ring(slot);
        ring.push(setup, 8, (TRB_SETUP << 10) | (1 << 6) | (trt << 16));
        if len > 0 {
            ring.push(buf, len as u32, (TRB_DATA << 10) | if input { 1 << 16 } else { 0 });
        }
        let status_in = len == 0 || !input;
        let trb = ring.push(0, 0, (TRB_STATUS << 10) | (1 << 5) | if status_in { 1 << 16 } else { 0 });
        self.ring_db(slot, 1);
        match self.wait_for(trb, EV_TRANSFER) {
            Some(e) => matches!(e.status >> 24, 1 | 13),
            None => false,
        }
    }

    fn scan_ports(&mut self) {
        for p in 0..self.ports.min(64) {
            let sc = unsafe { r32(self.portsc(p)) };
            let connected = sc & 1 != 0;
            if connected && !self.port_seen[p as usize] {
                self.port_seen[p as usize] = true;
                if let Err(e) = self.enumerate(p) {
                    self.info.push(format!("Port {}: {}", p + 1, e));
                }
            } else if !connected && self.port_seen[p as usize] {
                self.port_seen[p as usize] = false;
                self.devs.retain(|d| d.port != p as u8);
                for m in self.msc.iter_mut() { if m.port == p as u8 { m.gone = true; } }
                self.info.retain(|s| !s.starts_with(&format!("Port {}:", p + 1)));
            }
            // Statusaenderungen quittieren
            unsafe {
                let sc = r32(self.portsc(p));
                w32(self.portsc(p), (sc & !0x00FE_0002 & !(1 << 16)) | (sc & 0x00FE_0000));
            }
        }
    }

    fn enumerate(&mut self, p: u32) -> Result<(), &'static str> {
        let pa = self.portsc(p);
        unsafe {
            // Port zuruecksetzen
            let sc = r32(pa);
            w32(pa, (sc & !0x00FE_0002 & !(1 << 16)) | (1 << 4));
            let mut ok = false;
            for _ in 0..2_000_000 {
                if r32(pa) & (1 << 21) != 0 { ok = true; break; }
                spin(20);
            }
            let sc = r32(pa);
            w32(pa, (sc & !0x00FE_0002 & !(1 << 16)) | (1 << 21));
            if !ok || r32(pa) & 2 == 0 { return Err("Port-Reset fehlgeschlagen"); }
        }
        spin(500_000);
        let speed = unsafe { (r32(pa) >> 10) & 0xF };
        let mps0: u32 = match speed { 3 => 64, 4 | 5 => 512, _ => 8 };

        let (cc, slot) = self.command(0, TRB_ENABLE_SLOT << 10).ok_or("Controller antwortet nicht")?;
        if cc != 1 || slot == 0 { return Err("Kein freier Slot"); }
        let out_ctx = page().ok_or("Kein Speicher")?;
        unsafe { w64(self.dcbaa + slot as u64 * 8, out_ctx); }
        let ring0 = Ring::new().ok_or("Kein Speicher")?;
        let ring0_base = ring0.base;
        self.ep0.push((slot, ring0));

        // Eingabe-Kontext: Slot + Endpunkt 0
        let cs = self.ctx_size;
        let input = page().ok_or("Kein Speicher")?;
        unsafe {
            w32(input + 4, 0b11);
            let slot_ctx = input + cs;
            w32(slot_ctx, (1 << 27) | (speed << 20));
            w32(slot_ctx + 4, (p + 1) << 16);
            let ep0 = input + 2 * cs;
            w32(ep0 + 4, (3 << 1) | (4 << 3) | (mps0 << 16));
            w64(ep0 + 8, ring0_base | 1);
            w32(ep0 + 16, 8);
        }
        let (cc, _) = self.command(input, (TRB_ADDRESS_DEVICE << 10) | (slot as u32) << 24).ok_or("Timeout")?;
        if cc != 1 { return Err("Adressierung fehlgeschlagen"); }

        let buf = page().ok_or("Kein Speicher")?;
        // Erste 8 Bytes des Geraete-Deskriptors -> echte Paketgroesse fuer EP0
        if !self.control(slot, 0x80, 6, 0x0100, 0, 8, buf) { return Err("Deskriptor nicht lesbar"); }
        let real_mps = unsafe { *((buf + 7) as *const u8) } as u32;
        if speed < 3 && real_mps != 0 && real_mps != mps0 {
            unsafe {
                crate::mem::memset(input as *mut u8, 0, 4096);
                w32(input + 4, 0b10);
                let ep0 = input + 2 * cs;
                w32(ep0 + 4, (3 << 1) | (4 << 3) | (real_mps << 16));
                w64(ep0 + 8, ring0_base | 1);
                w32(ep0 + 16, 8);
            }
            self.command(input, (TRB_EVALUATE_CTX << 10) | (slot as u32) << 24);
        }
        // Konfigurations-Deskriptor
        if !self.control(slot, 0x80, 6, 0x0200, 0, 9, buf) { return Err("Konfiguration nicht lesbar"); }
        let total = unsafe { *((buf + 2) as *const u16) }.min(1024);
        if !self.control(slot, 0x80, 6, 0x0200, 0, total, buf) { return Err("Konfiguration nicht lesbar"); }
        let cfg = unsafe { core::slice::from_raw_parts(buf as *const u8, total as usize) };
        let config_value = cfg[5];
        // HID-Interface mit Boot-Protokoll suchen
        let mut found: Option<(Kind, u8, u8, u16, u8)> = None; // Art, Interface, EP, MPS, Intervall
        let mut cur_iface: Option<(Kind, u8)> = None;
        // USB-Speicher: Klasse 8, Unterklasse 6 (SCSI), Protokoll 0x50 (Bulk-Only)
        let mut msc_iface = false;
        let mut msc_found = false;
        let (mut bulk_in, mut bulk_out): (Option<(u8, u16)>, Option<(u8, u16)>) = (None, None);
        let mut i = 0usize;
        while i + 1 < cfg.len() {
            let len = cfg[i] as usize;
            if len < 2 || i + len > cfg.len() { break; }
            match cfg[i + 1] {
                4 => {
                    msc_iface = cfg[i + 5] == 8 && cfg[i + 6] == 6 && cfg[i + 7] == 0x50 && !msc_found;
                    if msc_iface { msc_found = true; }
                    // Interface: Klasse 3 (HID), Unterklasse 1 (Boot), Protokoll 1/2
                    cur_iface = if cfg[i + 5] == 3 && cfg[i + 6] == 1 {
                        match cfg[i + 7] {
                            1 => Some((Kind::Keyboard, cfg[i + 2])),
                            2 => Some((Kind::Mouse, cfg[i + 2])),
                            _ => None,
                        }
                    } else { None };
                }
                5 => {
                    if msc_iface && cfg[i + 3] & 3 == 2 {
                        let addr = cfg[i + 2];
                        let mps = u16::from_le_bytes([cfg[i + 4], cfg[i + 5]]) & 0x7FF;
                        if addr & 0x80 != 0 { if bulk_in.is_none() { bulk_in = Some((addr & 0xF, mps)); } }
                        else if bulk_out.is_none() { bulk_out = Some((addr & 0xF, mps)); }
                    }
                    if let (Some((k, ifn)), None) = (cur_iface, found) {
                        let addr = cfg[i + 2];
                        let attr = cfg[i + 3];
                        if addr & 0x80 != 0 && attr & 3 == 3 {
                            let mps = u16::from_le_bytes([cfg[i + 4], cfg[i + 5]]) & 0x7FF;
                            found = Some((k, ifn, addr & 0xF, mps, cfg[i + 6]));
                        }
                    }
                }
                _ => {}
            }
            i += len;
        }
        if found.is_none() {
            if let (Some(bi), Some(bo)) = (bulk_in, bulk_out) {
                return self.setup_msc(slot, p, speed, config_value, input, bi, bo);
            }
        }
        let (kind, iface, epn, mps, interval) = found.ok_or("Kein unterstütztes Gerät (Tastatur, Maus, Speicher)")?;
        if !self.control(slot, 0x00, 9, config_value as u16, 0, 0, 0) { return Err("SET_CONFIGURATION fehlgeschlagen"); }
        self.control(slot, 0x21, 0x0B, 0, iface as u16, 0, 0); // SET_PROTOCOL: Boot
        self.control(slot, 0x21, 0x0A, 0, iface as u16, 0, 0); // SET_IDLE

        // Interrupt-Endpunkt einrichten
        let dci = epn * 2 + 1;
        let ring = Ring::new().ok_or("Kein Speicher")?;
        let ival: u32 = if speed >= 3 {
            (interval.clamp(1, 16) - 1) as u32
        } else {
            // Frames (1 ms) -> 2^n * 125 µs
            let us = (interval.max(1) as u32) * 8;
            (31 - us.leading_zeros()).clamp(3, 10)
        };
        unsafe {
            crate::mem::memset(input as *mut u8, 0, 4096);
            w32(input + 4, 1 | (1 << dci));
            let slot_ctx = input + cs;
            w32(slot_ctx, ((dci as u32) << 27) | (speed << 20));
            w32(slot_ctx + 4, (p + 1) << 16);
            let ep = input + (1 + dci as u64) * cs;
            w32(ep, ival << 16);
            w32(ep + 4, (3 << 1) | (7 << 3) | ((mps as u32) << 16));
            w64(ep + 8, ring.base | 1);
            w32(ep + 16, mps as u32 | ((mps as u32) << 16));
        }
        let (cc, _) = self.command(input, (TRB_CONFIGURE_EP << 10) | (slot as u32) << 24).ok_or("Timeout")?;
        if cc != 1 { return Err("Endpunkt-Konfiguration fehlgeschlagen"); }

        let speed_name = match speed { 1 => "USB 1.1", 2 => "USB 1.0", 3 => "USB 2.0", _ => "USB 3" };
        self.info.push(format!("Port {}: {} ({})", p + 1, if kind == Kind::Keyboard { "Tastatur" } else { "Maus" }, speed_name));
        let mut dev = Dev { slot, port: p as u8, kind, dci, ring, buf: page().ok_or("Kein Speicher")?, mps, prev: [0; 8], repeat_key: 0, repeat_at: 0 };
        queue_dev(self.db, &mut dev);
        self.devs.push(dev);
        Ok(())
    }


    // ---------------------------------------------------------- USB-Speicher

    fn setup_msc(&mut self, slot: u8, p: u32, speed: u32, config_value: u8, input: u64, bi: (u8, u16), bo: (u8, u16)) -> Result<(), &'static str> {
        if !self.control(slot, 0x00, 9, config_value as u16, 0, 0, 0) { return Err("SET_CONFIGURATION fehlgeschlagen"); }
        let in_dci = bi.0 * 2 + 1;
        let out_dci = bo.0 * 2;
        let out_ring = Ring::new().ok_or("Kein Speicher")?;
        let in_ring = Ring::new().ok_or("Kein Speicher")?;
        let cs = self.ctx_size;
        let maxdci = in_dci.max(out_dci) as u32;
        unsafe {
            crate::mem::memset(input as *mut u8, 0, 4096);
            w32(input + 4, 1 | (1 << in_dci) | (1 << out_dci));
            let slot_ctx = input + cs;
            w32(slot_ctx, (maxdci << 27) | (speed << 20));
            w32(slot_ctx + 4, (p + 1) << 16);
            for (dci, ty, mps, base) in [(out_dci, 2u32, bo.1, out_ring.base), (in_dci, 6u32, bi.1, in_ring.base)] {
                let ep = input + (1 + dci as u64) * cs;
                w32(ep, 0);
                w32(ep + 4, (3 << 1) | (ty << 3) | ((mps as u32) << 16));
                w64(ep + 8, base | 1);
                w32(ep + 16, 3072);
            }
        }
        let (cc, _) = self.command(input, (TRB_CONFIGURE_EP << 10) | (slot as u32) << 24).ok_or("Timeout")?;
        if cc != 1 { return Err("Endpunkt-Konfiguration fehlgeschlagen"); }
        let cmd = page().ok_or("Kein Speicher")?;
        let data = memory::alloc_pages(4).ok_or("Kein Speicher")?; // 64 KiB
        self.msc.push(Msc { slot, port: p as u8, out_dci, in_dci, out_ring, in_ring, cmd, data, tag: 1, gone: false });
        let id = self.msc.len() - 1;
        // Geraet befragen: INQUIRY, bereit?, Kapazitaet
        let mut model = String::from("USB-Speicher");
        if self.scsi(id, &[0x12, 0, 0, 0, 36, 0], 36, true).is_ok() {
            let d = unsafe { core::slice::from_raw_parts(self.msc[id].data as *const u8, 36) };
            let t: String = d[8..32].iter().map(|&c| if (32..127).contains(&c) { c as char } else { ' ' }).collect();
            let t = t.split_whitespace().collect::<Vec<_>>().join(" ");
            if !t.is_empty() { model = t; }
        }
        let mut ready = false;
        for _ in 0..20 {
            if self.scsi(id, &[0x00, 0, 0, 0, 0, 0], 0, true).is_ok() { ready = true; break; }
            // Fehlerursache abholen (REQUEST SENSE), dann kurz warten
            let _ = self.scsi(id, &[0x03, 0, 0, 0, 18, 0], 18, true);
            spin(2_000_000);
        }
        if !ready { return Err("USB-Speicher meldet sich nicht bereit"); }
        self.scsi(id, &[0x25, 0, 0, 0, 0, 0, 0, 0, 0, 0], 8, true).map_err(|_| "Kapazität nicht lesbar")?;
        let d = unsafe { core::slice::from_raw_parts(self.msc[id].data as *const u8, 8) };
        let last = u32::from_be_bytes(d[0..4].try_into().unwrap()) as u64;
        let bs = u32::from_be_bytes(d[4..8].try_into().unwrap());
        if bs != 512 { return Err("USB-Speicher mit anderer Sektorgröße als 512 Byte"); }
        let sectors = last + 1;
        let speed_name = match speed { 1 => "USB 1.1", 2 => "USB 1.0", 3 => "USB 2.0", _ => "USB 3" };
        self.info.push(format!("Port {}: Speicher {} ({} MiB, {})", p + 1, model, sectors / 2048, speed_name));
        crate::blk::add(crate::blk::Dev::Usb(UsbDisk { id, sectors, model }));
        Ok(())
    }

    /// Ein Bulk-Transfer; liefert die uebertragenen Bytes
    fn bulk(&mut self, id: usize, out: bool, buf: u64, len: u32) -> Result<u32, &'static str> {
        let m = &mut self.msc[id];
        if m.gone { return Err("USB-Speicher wurde entfernt"); }
        let (slot, dci) = (m.slot, if out { m.out_dci } else { m.in_dci });
        let ring = if out { &mut m.out_ring } else { &mut m.in_ring };
        let trb = ring.push(buf, len, (TRB_NORMAL << 10) | (1 << 5) | (1 << 2));
        self.ring_db(slot, dci as u32);
        let end = crate::idt::ticks() + 10_000;
        loop {
            if let Some(i) = self.pending.iter().position(|e| e.ty == EV_TRANSFER && e.param == trb) {
                let e = self.pending.remove(i);
                return self.bulk_result(&e, len);
            }
            match self.next_event() {
                Some(e) if e.ty == EV_TRANSFER && e.param == trb => return self.bulk_result(&e, len),
                Some(e) => { if self.pending.len() < 64 { self.pending.push(e); } }
                None => {
                    if crate::idt::ticks() > end { return Err("USB-Speicher antwortet nicht"); }
                    spin(100);
                }
            }
        }
    }

    fn bulk_result(&self, e: &Event, len: u32) -> Result<u32, &'static str> {
        match e.status >> 24 {
            1 | 13 => Ok(len - (e.status & 0xFF_FFFF).min(len)),
            6 => Err("USB-Speicher: Endpunkt blockiert"),
            _ => Err("USB-Speicher: Übertragungsfehler"),
        }
    }

    /// SCSI-Befehl per Bulk-Only-Transport (CBW, Daten, CSW)
    fn scsi(&mut self, id: usize, cdb: &[u8], len: u32, dir_in: bool) -> Result<(), &'static str> {
        let (cmd, data) = (self.msc[id].cmd, self.msc[id].data);
        let tag = self.msc[id].tag;
        self.msc[id].tag = tag.wrapping_add(1);
        let mut cbw = [0u8; 31];
        cbw[0..4].copy_from_slice(&0x4342_5355u32.to_le_bytes());
        cbw[4..8].copy_from_slice(&tag.to_le_bytes());
        cbw[8..12].copy_from_slice(&len.to_le_bytes());
        cbw[12] = if dir_in { 0x80 } else { 0 };
        cbw[14] = cdb.len() as u8;
        cbw[15..15 + cdb.len()].copy_from_slice(cdb);
        unsafe { core::ptr::copy_nonoverlapping(cbw.as_ptr(), cmd as *mut u8, 31); }
        self.bulk(id, true, cmd, 31)?;
        if len > 0 { self.bulk(id, !dir_in, data, len)?; }
        self.bulk(id, false, cmd + 512, 13)?;
        let csw = unsafe { core::slice::from_raw_parts((cmd + 512) as *const u8, 13) };
        if u32::from_le_bytes(csw[0..4].try_into().unwrap()) != 0x5342_5355 { return Err("USB-Speicher: ungültige Antwort"); }
        if csw[12] != 0 { return Err("USB-Speicher meldet einen Fehler"); }
        Ok(())
    }

    fn msc_rw(&mut self, id: usize, lba: u64, buf: &mut [u8], write: bool) -> Result<(), &'static str> {
        let data = self.msc[id].data;
        let mut done = 0usize;
        while done < buf.len() {
            let n = (buf.len() - done).min(MSC_CHUNK);
            let secs = (n / 512) as u16;
            let l = (lba + (done / 512) as u64) as u32;
            let mut cdb = [0u8; 10];
            cdb[0] = if write { 0x2A } else { 0x28 };
            cdb[2..6].copy_from_slice(&l.to_be_bytes());
            cdb[7..9].copy_from_slice(&secs.to_be_bytes());
            if write { unsafe { core::ptr::copy_nonoverlapping(buf[done..].as_ptr(), data as *mut u8, n); } }
            let mut tries = 0;
            loop {
                match self.scsi(id, &cdb, n as u32, !write) {
                    Ok(()) => break,
                    Err(e) if tries < 2 && !self.msc[id].gone => { let _ = e; tries += 1; let _ = self.scsi(id, &[0x03, 0, 0, 0, 18, 0], 18, true); }
                    Err(e) => return Err(e),
                }
            }
            if !write { unsafe { core::ptr::copy_nonoverlapping(data as *const u8, buf[done..].as_mut_ptr(), n); } }
            done += n;
        }
        Ok(())
    }

    /// Regelmaessig aufrufen: Ereignisse verarbeiten, Berichte einspeisen
    pub fn poll(&mut self) {
        let mut port_change = false;
        let mut events: Vec<Event> = core::mem::take(&mut self.pending);
        while let Some(e) = self.next_event() {
            events.push(e);
            if events.len() > 128 { break; }
        }
        for e in events {
            match e.ty {
                EV_TRANSFER => {
                    let slot = (e.control >> 24) as u8;
                    let ep = ((e.control >> 16) & 0x1F) as u8;
                    let db = self.db;
                    if let Some(d) = self.devs.iter_mut().find(|d| d.slot == slot && d.dci == ep) {
                        if matches!(e.status >> 24, 1 | 13) {
                            let mut rep = [0u8; 8];
                            unsafe {
                                core::ptr::copy_nonoverlapping(d.buf as *const u8, rep.as_mut_ptr(), 8);
                                // Puffer leeren: kuerzere Berichte duerfen keine alten Bytes erben
                                core::ptr::write_bytes(d.buf as *mut u8, 0, 8);
                            }
                            let len = (d.mps.min(8) as usize).saturating_sub((e.status & 0xFF_FFFF) as usize);
                            if len < 4 { rep[3] = 0; }
                            match d.kind {
                                Kind::Keyboard => keyboard_report(d, &rep),
                                Kind::Mouse => mouse_report(&rep),
                            }
                        }
                        queue_dev(db, d);
                    }
                }
                EV_PORT_CHANGE => port_change = true,
                _ => {}
            }
        }
        if port_change {
            self.scan_ports();
        }
        // Tastenwiederholung (USB-Tastaturen wiederholen nicht selbst)
        let now = crate::idt::ticks();
        for d in self.devs.iter_mut() {
            if d.kind == Kind::Keyboard && d.repeat_key != 0 && now >= d.repeat_at {
                push_key(d.repeat_key, true);
                d.repeat_at = now + 33;
            }
        }
    }

    pub fn storage_count(&self) -> usize { self.msc.len() }

    pub fn device_count(&self) -> usize {
        self.devs.len()
    }
}

/// Naechsten Bericht vom Interrupt-Endpunkt anfordern
fn queue_dev(db: u64, d: &mut Dev) {
    d.ring.push(d.buf, d.mps.min(8) as u32, (TRB_NORMAL << 10) | (1 << 5) | (1 << 2));
    unsafe { w32(db + d.slot as u64 * 4, d.dci as u32) }
}

// ------------------------------------------------------------------ HID -> Eingabe

/// HID-Tastencode -> PS/2-Scancode (Set 1); 0x80-Bit = E0-Praefix
fn hid_to_set1(u: u8) -> u16 {
    const LETTERS: [u8; 26] = [
        0x1E, 0x30, 0x2E, 0x20, 0x12, 0x21, 0x22, 0x23, 0x17, 0x24, 0x25, 0x26, 0x32,
        0x31, 0x18, 0x19, 0x10, 0x13, 0x1F, 0x14, 0x16, 0x2F, 0x11, 0x2D, 0x15, 0x2C,
    ];
    match u {
        0x04..=0x1D => LETTERS[(u - 0x04) as usize] as u16,
        0x1E..=0x27 => (u - 0x1E + 2) as u16,
        0x28 => 0x1C, 0x29 => 0x01, 0x2A => 0x0E, 0x2B => 0x0F, 0x2C => 0x39,
        0x2D => 0x0C, 0x2E => 0x0D, 0x2F => 0x1A, 0x30 => 0x1B, 0x31 => 0x2B,
        0x32 => 0x2B, 0x33 => 0x27, 0x34 => 0x28, 0x35 => 0x29, 0x36 => 0x33,
        0x37 => 0x34, 0x38 => 0x35, 0x39 => 0x3A,
        0x3A..=0x43 => (u - 0x3A + 0x3B) as u16,
        0x44 => 0x57, 0x45 => 0x58,
        0x49 => 0x152, 0x4A => 0x147, 0x4B => 0x149, 0x4C => 0x153, 0x4D => 0x14F, 0x4E => 0x151,
        0x4F => 0x14D, 0x50 => 0x14B, 0x51 => 0x150, 0x52 => 0x148,
        0x64 => 0x56,
        _ => 0,
    }
}

fn push_key(sc: u8, make: bool) {
    let code = hid_to_set1(sc);
    if code == 0 { return; }
    if code & 0x100 != 0 { crate::input::irq_push(0xE0); }
    crate::input::irq_push((code as u8) | if make { 0 } else { 0x80 });
}

fn push_mod(bit: u8, make: bool) {
    // Strg, Shift, Alt, Win (links), dann rechts
    let (e0, sc): (bool, u8) = match bit {
        0 => (false, 0x1D), 1 => (false, 0x2A), 2 => (false, 0x38), 3 => (true, 0x5B),
        4 => (true, 0x1D), 5 => (false, 0x36), 6 => (true, 0x38), _ => (true, 0x5C),
    };
    if e0 { crate::input::irq_push(0xE0); }
    crate::input::irq_push(sc | if make { 0 } else { 0x80 });
}

fn keyboard_report(d: &mut Dev, rep: &[u8; 8]) {
    let (old, new) = (d.prev, *rep);
    for bit in 0..8 {
        let (a, b) = (old[0] & (1 << bit) != 0, new[0] & (1 << bit) != 0);
        if a != b { push_mod(bit, b); }
    }
    for &k in &old[2..8] {
        if k > 3 && !new[2..8].contains(&k) {
            push_key(k, false);
            if d.repeat_key == k { d.repeat_key = 0; }
        }
    }
    for &k in &new[2..8] {
        if k > 3 && !old[2..8].contains(&k) {
            push_key(k, true);
            d.repeat_key = k;
            d.repeat_at = crate::idt::ticks() + 500;
        }
    }
    d.prev = new;
}

fn mouse_report(rep: &[u8; 8]) {
    let buttons = rep[0] & 7;
    let dx = rep[1] as i8 as i32;
    let dy = rep[2] as i8 as i32;
    crate::mouse::inject(dx, -dy, buttons);
    // Viele Maeuse schicken auch im Boot-Protokoll das Rad als 4. Byte (positiv = nach oben)
    let wheel = rep[3] as i8 as i32;
    if wheel != 0 && wheel.abs() < 16 { crate::mouse::inject_wheel(-wheel); }
}

// ------------------------------------------------------------------ Globaler Treiber + Task

static mut XHCI: Option<Xhci> = None;
static LOCK: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

fn with<R>(f: impl FnOnce(&mut Option<Xhci>) -> R) -> R {
    use core::sync::atomic::Ordering;
    while LOCK.compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed).is_err() {
        crate::sched::yield_now();
    }
    let r = unsafe { f(&mut *core::ptr::addr_of_mut!(XHCI)) };
    LOCK.store(false, Ordering::Release);
    r
}

pub fn install(x: Xhci) {
    with(|g| *g = Some(x));
}

pub fn info() -> Vec<String> {
    with(|g| g.as_ref().map(|x| x.info.clone()).unwrap_or_default())
}

/// Laufwerk "USB-Speicher" fuer die Blockgeraete-Schicht
pub struct UsbDisk {
    pub id: usize,
    pub sectors: u64,
    pub model: String,
}

impl UsbDisk {
    pub fn read(&mut self, lba: u64, out: &mut [u8]) -> Result<(), &'static str> {
        if lba + (out.len() / 512) as u64 > self.sectors { return Err("außerhalb des USB-Speichers"); }
        with(|g| g.as_mut().ok_or("USB nicht bereit")?.msc_rw(self.id, lba, out, false))
    }
    pub fn write(&mut self, lba: u64, data: &[u8]) -> Result<(), &'static str> {
        if lba + (data.len() / 512) as u64 > self.sectors { return Err("außerhalb des USB-Speichers"); }
        let mut tmp = data.to_vec();
        with(|g| g.as_mut().ok_or("USB nicht bereit")?.msc_rw(self.id, lba, &mut tmp, true))
    }
    pub fn flush(&mut self) -> Result<(), &'static str> {
        // SYNCHRONIZE CACHE(10); manche Sticks kennen den Befehl nicht -> Fehler ignorieren
        with(|g| { if let Some(x) = g.as_mut() { let _ = x.scsi(self.id, &[0x35, 0, 0, 0, 0, 0, 0, 0, 0, 0], 0, false); } });
        Ok(())
    }
}

pub fn present() -> bool {
    unsafe { (*core::ptr::addr_of!(XHCI)).is_some() }
}

/// Eigener Task: fragt den Controller jede Millisekunde ab
pub fn task() {
    loop {
        with(|g| if let Some(x) = g.as_mut() { x.poll(); });
        crate::sched::sleep_ms(1);
    }
}
