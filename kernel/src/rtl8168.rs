//! Treiber fuer Realtek-Netzwerkchips: Gigabit (RTL8111/8168/8169/810x) und
//! 2,5 Gigabit (RTL8125, z. B. auf MSI-Z790-Mainboards) – in sehr vielen Laptops und
//! Mainboards verbaut. Beim RTL8125 liegen einige Register woanders (Interrupts, Sende-Anstoss).
//! Deskriptor-Ringe per DMA, abgefragt statt per Interrupt.
//!
//! Hinweis: QEMU bildet diesen Chip nicht nach; der Treiber ist nur auf
//! echter Hardware pruefbar. Jede Warteschleife hat ein Zeitlimit, damit ein
//! unerwartetes Verhalten nie den Start von RostOS blockiert.

use crate::memory;
use crate::pci::Device;
use core::ptr::{read_volatile, write_volatile};

const N: usize = 32;
/// Empfangsring: gross genug fuer ein ganzes TCP-Fenster (sonst gehen Pakete verloren)
const RXN: usize = 256;
const BUF: usize = 2048;

const IDR0: u64 = 0x00;
const MAR0: u64 = 0x08;
const TNPDS: u64 = 0x20;
const CHIPCMD: u64 = 0x37;
const TXPOLL: u64 = 0x38;
const INTRMASK: u64 = 0x3C;
const INTRSTATUS: u64 = 0x3E;
const TXCONFIG: u64 = 0x40;
const RXCONFIG: u64 = 0x44;
const CFG9346: u64 = 0x50;
const PHYSTATUS: u64 = 0x6C;
const RXMAXSIZE: u64 = 0xDA;
const CPLUSCMD: u64 = 0xE0;
const RDSAR: u64 = 0xE4;
const MAXTXSIZE: u64 = 0xEC;
const MISC: u64 = 0xF0;
const OCPDR: u64 = 0xB0;
// nur RTL8125
const INTRMASK_8125: u64 = 0x38;
const INTRSTATUS_8125: u64 = 0x3C;
const INT_CFG0_8125: u64 = 0x34;
const INT_CFG1_8125: u64 = 0x7A;
const TXPOLL_8125: u64 = 0x90;

const OWN: u32 = 1 << 31;
const EOR: u32 = 1 << 30;
const FS: u32 = 1 << 29;
const LS: u32 = 1 << 28;

pub struct Rtl8168 {
    mmio: u64,
    rx: u64,
    tx: u64,
    rx_buf: u64,
    tx_buf: u64,
    rx_cur: usize,
    tx_cur: usize,
    pub mac: [u8; 6],
    pub model: &'static str,
    pub sent: u64,
    pub received: u64,
    is8125: bool,
}

const SUPPORTED: [(u16, &str); 9] = [
    (0x8125, "Realtek RTL8125 (2,5 Gbit/s)"),
    (0x3000, "Killer E3000 (Realtek RTL8125)"),
    (0x8126, "Realtek RTL8126 (5 Gbit/s)"),
    (0x8168, "Realtek RTL8111/8168"),
    (0x8161, "Realtek RTL8111/8168"),
    (0x8169, "Realtek RTL8169"),
    (0x8136, "Realtek RTL810x"),
    (0x2502, "Realtek RTL8111 (Killer)"),
    (0x2600, "Killer E2600 (Realtek)"),
];

impl Rtl8168 {
    fn r8(&self, o: u64) -> u8 { unsafe { read_volatile((self.mmio + o) as *const u8) } }
    fn w8(&self, o: u64, v: u8) { unsafe { write_volatile((self.mmio + o) as *mut u8, v) } }
    fn w16(&self, o: u64, v: u16) { unsafe { write_volatile((self.mmio + o) as *mut u16, v) } }
    fn r32(&self, o: u64) -> u32 { unsafe { read_volatile((self.mmio + o) as *const u32) } }
    fn w32(&self, o: u64, v: u32) { unsafe { write_volatile((self.mmio + o) as *mut u32, v) } }

    fn r16(&self, o: u64) -> u16 { unsafe { read_volatile((self.mmio + o) as *const u16) } }

    /// MAC-interne Register (OCP) lesen/schreiben
    fn mac_ocp_read(&self, reg: u32) -> u16 {
        self.w32(OCPDR, (reg >> 1) << 16);
        (self.r32(OCPDR) & 0xFFFF) as u16
    }
    fn mac_ocp_write(&self, reg: u32, v: u16) {
        self.w32(OCPDR, (1 << 31) | ((reg >> 1) << 16) | v as u32);
    }

    /// Alle unterstuetzten Realtek-Karten (manche Mainboards haben zwei: 2,5G + 1G)
    pub fn init_all(devs: &[Device]) -> alloc::vec::Vec<Rtl8168> {
        let mut v = alloc::vec::Vec::new();
        for d in devs.iter().filter(|d| d.vendor == 0x10EC) {
            if let Some((_, m)) = SUPPORTED.iter().find(|(id, _)| *id == d.device) {
                if let Some(n) = Self::init_dev(d, m, matches!(d.device, 0x8125 | 0x3000 | 0x8126)) { v.push(n); }
            }
        }
        v
    }

    fn init_dev(d: &Device, model: &'static str, is8125: bool) -> Option<Rtl8168> {
        d.enable_dma();
        // Speicher-BAR suchen (meist BAR2, 64 Bit); BAR0 ist I/O
        let mut mmio = 0u64;
        for b in [2u8, 1, 4] {
            let lo = d.bar(b) as u64;
            if lo & 1 == 0 && lo & !0xF != 0 {
                mmio = if lo & 0x6 == 0x4 { (lo & !0xF) | (d.bar(b + 1) as u64) << 32 } else { lo & !0xF };
                break;
            }
        }
        if mmio == 0 { return None; }
        memory::map_mmio(mmio, 0x1000);

        // Ringe: 256-Byte-ausgerichtet, Puffer 2 KiB
        let rx = memory::alloc_pages(0)?;
        let tx = memory::alloc_pages(0)?;
        let rx_buf = memory::alloc_pages(7)?; // 512 KiB = 256 x 2 KiB
        let tx_buf = memory::alloc_pages(4)?;
        unsafe {
            crate::mem::memset(rx as *mut u8, 0, 4096);
            crate::mem::memset(tx as *mut u8, 0, 4096);
        }
        let mut nic = Rtl8168 { mmio, rx, tx, rx_buf, tx_buf, rx_cur: 0, tx_cur: 0, mac: [0; 6], model, sent: 0, received: 0, is8125 };

        // Zuruecksetzen
        nic.w8(CHIPCMD, 0x10);
        let mut ok = false;
        for _ in 0..1_000_000 {
            if nic.r8(CHIPCMD) & 0x10 == 0 { ok = true; break; }
            core::hint::spin_loop();
        }
        if !ok { return None; }
        for i in 0..6 { nic.mac[i] = nic.r8(IDR0 + i as u64); }
        if nic.mac == [0; 6] || nic.mac == [0xFF; 6] { return None; }

        unsafe {
            for i in 0..RXN {
                let rd = (rx + i as u64 * 16) as *mut u32;
                let eor = if i == RXN - 1 { EOR } else { 0 };
                write_volatile(rd, OWN | eor | BUF as u32);
                write_volatile(rd.add(1), 0);
                let a = rx_buf + (i * BUF) as u64;
                write_volatile(rd.add(2), a as u32);
                write_volatile(rd.add(3), (a >> 32) as u32);
            }
            for i in 0..N {
                let td = (tx + i as u64 * 16) as *mut u32;
                write_volatile(td, if i == N - 1 { EOR } else { 0 });
                let a = tx_buf + (i * BUF) as u64;
                write_volatile(td.add(2), a as u32);
                write_volatile(td.add(3), (a >> 32) as u32);
            }
        }
        nic.w8(CFG9346, 0xC0); // Konfiguration entsperren
        nic.w16(CPLUSCMD, 0x0000);
        nic.w16(RXMAXSIZE, BUF as u16 - 8);
        nic.w8(MAXTXSIZE, 0x3B);
        nic.w32(TNPDS, tx as u32);
        nic.w32(TNPDS + 4, (tx >> 32) as u32);
        nic.w32(RDSAR, rx as u32);
        nic.w32(RDSAR + 4, (rx >> 32) as u32);
        let is_old = matches!(d.device, 0x8169 | 0x8136);
        if !is_old {
            // Empfangssperre (RXDV-Gate) loesen: manche BIOS lassen sie an -> es kommt nie ein Paket an
            let m = nic.r32(MISC);
            nic.w32(MISC, m & !(1 << 19));
        }
        if is8125 {
            // altes Sende-Deskriptor-Format benutzen, keine Interrupt-Buendelung, eine Warteschlange
            let v = nic.mac_ocp_read(0xEB58);
            nic.mac_ocp_write(0xEB58, v & !1);
            nic.w8(INT_CFG0_8125, 0);
            nic.w16(INT_CFG1_8125, 0);
        }
        nic.w8(CHIPCMD, 0x0C); // Empfangen + Senden an (vor der Rx/Tx-Konfiguration, noetig beim 8168)
        // Rx: alle Broadcast/Multicast/eigene Pakete, DMA unbegrenzt
        if is8125 {
            nic.w32(RXCONFIG, (8 << 27) | (7 << 8) | 0x0E);
        } else {
            nic.w32(RXCONFIG, (7 << 13) | (7 << 8) | 0x0E);
        }
        // RTL8125: automatischer Sende-FIFO wie im Linux-Treiber
        nic.w32(TXCONFIG, (3 << 24) | (7 << 8) | if is8125 { 1 << 7 } else { 0 });
        nic.w32(MAR0, 0xFFFF_FFFF);
        nic.w32(MAR0 + 4, 0xFFFF_FFFF);
        if is8125 {
            nic.w32(INTRMASK_8125, 0);
            nic.w32(INTRSTATUS_8125, 0xFFFF_FFFF);
        } else {
            nic.w16(INTRMASK, 0); // keine Interrupts, wir fragen ab
            nic.w16(INTRSTATUS, 0xFFFF);
        }
        nic.w8(CFG9346, 0x00);
        crate::klog::log(&alloc::format!("Netz: {} gefunden (PCI {:04x}:{:04x}, MISC {:08x})", model, d.vendor, d.device, nic.r32(MISC)));
        Some(nic)
    }

    pub fn link_up(&self) -> bool {
        self.r8(PHYSTATUS) & 0x02 != 0
    }

    pub fn speed(&self) -> u32 {
        let s = self.r16(PHYSTATUS);
        if self.is8125 && s & 0x400 != 0 { return 2500; }
        if self.is8125 && s & 0x1000 != 0 { return 5000; }
        if s & 0x10 != 0 { 1000 } else if s & 0x08 != 0 { 100 } else if s & 0x04 != 0 { 10 } else { 0 }
    }

    pub fn send(&mut self, frame: &[u8]) {
        let len = frame.len().min(BUF - 4).max(60);
        let i = self.tx_cur;
        unsafe {
            let td = (self.tx + i as u64 * 16) as *mut u32;
            // warten, bis die Karte diesen Platz freigegeben hat
            for _ in 0..1_000_000 {
                if read_volatile(td) & OWN == 0 { break; }
                core::hint::spin_loop();
            }
            let dst = (self.tx_buf + (i * BUF) as u64) as *mut u8;
            core::ptr::copy_nonoverlapping(frame.as_ptr(), dst, frame.len().min(len));
            if frame.len() < len { crate::mem::memset(dst.add(frame.len()), 0, len - frame.len()); }
            let eor = if i == N - 1 { EOR } else { 0 };
            core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
            write_volatile(td, OWN | eor | FS | LS | len as u32);
        }
        if self.is8125 { self.w16(TXPOLL_8125, 1); } else { self.w8(TXPOLL, 0x40); }
        self.tx_cur = (i + 1) % N;
        self.sent += 1;
    }

    pub fn recv(&mut self, out: &mut [u8; BUF]) -> Option<usize> {
        // kaputte Pakete ueberspringen
        for _ in 0..RXN {
            match self.recv_one(out) {
                Some(0) => continue,
                r => return r,
            }
        }
        None
    }

    fn recv_one(&mut self, out: &mut [u8; BUF]) -> Option<usize> {
        let i = self.rx_cur;
        unsafe {
            let rd = (self.rx + i as u64 * 16) as *mut u32;
            let st = read_volatile(rd);
            if st & OWN != 0 { return None; }
            let total = (st & 0x3FFF) as usize;
            let good = st & (FS | LS) == (FS | LS) && st & (1 << 21) == 0 && total >= 4 + 14;
            let n = if good { (total - 4).min(BUF) } else { 0 };
            if n > 0 {
                core::ptr::copy_nonoverlapping((self.rx_buf + (i * BUF) as u64) as *const u8, out.as_mut_ptr(), n);
            }
            let eor = if i == RXN - 1 { EOR } else { 0 };
            core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
            write_volatile(rd, OWN | eor | BUF as u32);
            self.rx_cur = (i + 1) % RXN;
            if n == 0 { return Some(0); }
            self.received += 1;
            let _ = self.r32(RXCONFIG);
            Some(n)
        }
    }
}
