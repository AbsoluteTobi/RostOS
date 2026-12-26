//! Treiber fuer Intel-Gigabit-Netzwerkkarten (e1000-Familie: 82540EM, 82545, 82574 ...).
//! Senden und Empfangen ueber Deskriptor-Ringe per DMA, abgefragt statt per Interrupt.

use crate::memory;
use crate::pci::Device;
use core::ptr::{read_volatile, write_volatile};

const RX_N: usize = 256;
const TX_N: usize = 32;
const BUF: usize = 2048;

const CTRL: u64 = 0x0000;
const STATUS: u64 = 0x0008;
const EERD: u64 = 0x0014;
const IMC: u64 = 0x00D8;
const RCTL: u64 = 0x0100;
const TCTL: u64 = 0x0400;
const TIPG: u64 = 0x0410;
const RDBAL: u64 = 0x2800;
const RDBAH: u64 = 0x2804;
const RDLEN: u64 = 0x2808;
const RDH: u64 = 0x2810;
const RDT: u64 = 0x2818;
const TDBAL: u64 = 0x3800;
const TDBAH: u64 = 0x3804;
const TDLEN: u64 = 0x3808;
const TDH: u64 = 0x3810;
const TDT: u64 = 0x3818;
const MTA: u64 = 0x5200;
const RAL: u64 = 0x5400;
const RAH: u64 = 0x5404;

pub struct E1000 {
    mmio: u64,
    rx: u64,      // Empfangs-Deskriptoren
    tx: u64,      // Sende-Deskriptoren
    rx_buf: u64,  // RX_N * 2048 Bytes
    tx_buf: u64,  // TX_N * 2048 Bytes
    rx_cur: usize,
    tx_cur: usize,
    pub mac: [u8; 6],
    pub model: &'static str,
    pub sent: u64,
    pub received: u64,
}

// Neuere Onboard-Chips (I217/I219) und Realtek brauchen eigene Treiber
const SUPPORTED: [(u16, &str); 4] = [
    (0x100E, "Intel 82540EM"),
    (0x100F, "Intel 82545EM"),
    (0x1004, "Intel 82543GC"),
    (0x10D3, "Intel 82574L"),
];

impl E1000 {
    fn r(&self, reg: u64) -> u32 { unsafe { read_volatile((self.mmio + reg) as *const u32) } }
    fn w(&self, reg: u64, v: u32) { unsafe { write_volatile((self.mmio + reg) as *mut u32, v) } }

    pub fn init(devs: &[Device]) -> Option<E1000> {
        let (d, model) = devs.iter().find_map(|d| {
            if d.vendor != 0x8086 || d.class != 0x02 { return None; }
            SUPPORTED.iter().find(|(id, _)| *id == d.device).map(|(_, m)| (d, *m))
        })?;
        d.enable_dma();
        let mmio = (d.bar(0) & !0xF) as u64;
        if mmio == 0 { return None; }
        memory::map_mmio(mmio, 0x20000);
        let page = |order| -> Option<u64> {
            let p = memory::alloc_pages(order)?;
            unsafe { crate::mem::memset(p as *mut u8, 0, 4096 << order) };
            Some(p)
        };
        let mut n = E1000 {
            mmio,
            rx: page(0)?,
            tx: page(0)?,
            rx_buf: page(7)?, // 512 KiB
            tx_buf: page(4)?,
            rx_cur: 0,
            tx_cur: 0,
            mac: [0; 6],
            model,
            sent: 0,
            received: 0,
        };
        // Zuruecksetzen
        n.w(IMC, 0xFFFF_FFFF);
        n.w(CTRL, n.r(CTRL) | (1 << 26));
        for _ in 0..1_000_000 { if n.r(CTRL) & (1 << 26) == 0 { break; } core::hint::spin_loop(); }
        for _ in 0..200_000 { core::hint::spin_loop(); }
        n.w(IMC, 0xFFFF_FFFF);
        n.w(CTRL, (n.r(CTRL) | (1 << 6) | (1 << 5)) & !(1 << 3) & !(1 << 31)); // Link an, automatische Geschwindigkeit
        // MAC-Adresse
        let ral = n.r(RAL);
        let rah = n.r(RAH);
        if ral != 0 || rah & 0xFFFF != 0 {
            n.mac = [ral as u8, (ral >> 8) as u8, (ral >> 16) as u8, (ral >> 24) as u8, rah as u8, (rah >> 8) as u8];
        } else {
            for i in 0..3u32 {
                n.w(EERD, (i << 8) | 1);
                let mut v = 0;
                for _ in 0..100_000 { v = n.r(EERD); if v & 0x10 != 0 { break; } }
                n.mac[(i * 2) as usize] = (v >> 16) as u8;
                n.mac[(i * 2 + 1) as usize] = (v >> 24) as u8;
            }
            let m = n.mac;
            n.w(RAL, u32::from_le_bytes([m[0], m[1], m[2], m[3]]));
            n.w(RAH, u16::from_le_bytes([m[4], m[5]]) as u32 | (1 << 31));
        }
        for i in 0..128 { n.w(MTA + i * 4, 0); }
        // Empfang
        for i in 0..RX_N as u64 {
            unsafe { write_volatile((n.rx + i * 16) as *mut u64, n.rx_buf + i * BUF as u64) };
        }
        n.w(RDBAL, n.rx as u32);
        n.w(RDBAH, (n.rx >> 32) as u32);
        n.w(RDLEN, (RX_N * 16) as u32);
        n.w(RDH, 0);
        n.w(RDT, (RX_N - 1) as u32);
        n.w(RCTL, (1 << 1) | (1 << 15) | (1 << 26)); // an, Broadcast, CRC entfernen, 2 KiB
        // Senden
        n.w(TDBAL, n.tx as u32);
        n.w(TDBAH, (n.tx >> 32) as u32);
        n.w(TDLEN, (TX_N * 16) as u32);
        n.w(TDH, 0);
        n.w(TDT, 0);
        n.w(TCTL, (1 << 1) | (1 << 3) | (0x10 << 4) | (0x40 << 12));
        n.w(TIPG, 0x0060_200A);
        Some(n)
    }

    pub fn link_up(&self) -> bool {
        self.r(STATUS) & 2 != 0
    }

    pub fn speed(&self) -> u32 {
        match (self.r(STATUS) >> 6) & 3 { 0 => 10, 1 => 100, _ => 1000 }
    }

    /// Ethernet-Frame senden (ohne CRC, die haengt die Karte an)
    pub fn send(&mut self, frame: &[u8]) {
        let len = frame.len().min(BUF);
        let i = self.tx_cur;
        let desc = self.tx + (i * 16) as u64;
        unsafe {
            // Warten, bis der Platz frei ist
            for _ in 0..100_000 {
                let st = read_volatile((desc + 12) as *const u8);
                let used = read_volatile((desc + 8) as *const u16);
                if used == 0 || st & 1 != 0 { break; }
                core::hint::spin_loop();
            }
            let buf = self.tx_buf + (i * BUF) as u64;
            core::ptr::copy_nonoverlapping(frame.as_ptr(), buf as *mut u8, len);
            write_volatile(desc as *mut u64, buf);
            write_volatile((desc + 8) as *mut u16, len.max(60) as u16);
            write_volatile((desc + 11) as *mut u8, 0b1011); // EOP, CRC einfuegen, Status melden
            write_volatile((desc + 12) as *mut u8, 0);
        }
        self.tx_cur = (i + 1) % TX_N;
        self.w(TDT, self.tx_cur as u32);
        self.sent += 1;
    }

    /// Ein empfangenes Frame abholen
    pub fn recv(&mut self, out: &mut [u8; BUF]) -> Option<usize> {
        let desc = self.rx + (self.rx_cur * 16) as u64;
        unsafe {
            let st = read_volatile((desc + 12) as *const u8);
            if st & 1 == 0 { return None; }
            let len = (read_volatile((desc + 8) as *const u16) as usize).min(BUF);
            let buf = self.rx_buf + (self.rx_cur * BUF) as u64;
            core::ptr::copy_nonoverlapping(buf as *const u8, out.as_mut_ptr(), len);
            write_volatile((desc + 12) as *mut u8, 0);
            let old = self.rx_cur;
            self.rx_cur = (self.rx_cur + 1) % RX_N;
            self.w(RDT, old as u32);
            self.received += 1;
            Some(len)
        }
    }
}

pub const FRAME_BUF: usize = BUF;
