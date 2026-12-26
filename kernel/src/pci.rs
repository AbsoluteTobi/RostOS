//! PCI-Bus: alle Geraete finden (Konfigurationsraum ueber Ports 0xCF8/0xCFC).

extern crate alloc;

use crate::sync::SpinLock;

static LOCK: SpinLock = SpinLock::new();
use alloc::vec::Vec;
use core::arch::asm;

unsafe fn outl(port: u16, v: u32) {
    asm!("out dx, eax", in("dx") port, in("eax") v, options(nomem, nostack, preserves_flags));
}

unsafe fn inl(port: u16) -> u32 {
    let v: u32;
    asm!("in eax, dx", out("eax") v, in("dx") port, options(nomem, nostack, preserves_flags));
    v
}

fn addr(bus: u8, dev: u8, func: u8, off: u8) -> u32 {
    0x8000_0000 | (bus as u32) << 16 | (dev as u32) << 11 | (func as u32) << 8 | (off as u32 & 0xFC)
}

pub fn read32(bus: u8, dev: u8, func: u8, off: u8) -> u32 {
    let _g = LOCK.lock();
    unsafe {
        outl(0xCF8, addr(bus, dev, func, off));
        inl(0xCFC)
    }
}

pub fn write32(bus: u8, dev: u8, func: u8, off: u8, v: u32) {
    let _g = LOCK.lock();
    unsafe {
        outl(0xCF8, addr(bus, dev, func, off));
        outl(0xCFC, v);
    }
}

#[derive(Clone, Copy)]
pub struct Device {
    pub bus: u8,
    pub dev: u8,
    pub func: u8,
    pub vendor: u16,
    pub device: u16,
    pub class: u8,
    pub subclass: u8,
    pub prog_if: u8,
}

impl Device {
    pub fn bar(&self, i: u8) -> u32 {
        read32(self.bus, self.dev, self.func, 0x10 + i * 4)
    }
    /// Speicherzugriff + Bus-Master (DMA) erlauben
    pub fn enable_dma(&self) {
        let cmd = read32(self.bus, self.dev, self.func, 0x04);
        write32(self.bus, self.dev, self.func, 0x04, cmd | 0x06);
    }
    pub fn kind(&self) -> &'static str {
        match (self.class, self.subclass) {
            (0x01, 0x01) => "IDE-Controller",
            (0x01, 0x06) => "SATA-Controller (AHCI)",
            (0x01, 0x08) => "NVMe-SSD",
            (0x01, _) => "Speicher-Controller",
            (0x02, _) => "Netzwerkkarte",
            (0x03, _) => "Grafikkarte",
            (0x04, 0x03) => "Soundkarte (HDA)",
            (0x04, _) => "Multimedia",
            (0x06, 0x00) => "Host-Bridge",
            (0x06, 0x01) => "ISA-Bridge",
            (0x06, 0x04) => "PCI-Bridge",
            (0x06, _) => "Bridge",
            (0x0C, 0x03) => "USB-Controller",
            (0x0C, 0x05) => "SMBus",
            _ => "Gerät",
        }
    }
}

pub fn scan() -> Vec<Device> {
    let mut out = Vec::new();
    for bus in 0..=255u16 {
        for dev in 0..32u8 {
            for func in 0..8u8 {
                let id = read32(bus as u8, dev, func, 0);
                if id & 0xFFFF == 0xFFFF {
                    if func == 0 { break; }
                    continue;
                }
                let cls = read32(bus as u8, dev, func, 0x08);
                out.push(Device {
                    bus: bus as u8,
                    dev,
                    func,
                    vendor: id as u16,
                    device: (id >> 16) as u16,
                    class: (cls >> 24) as u8,
                    subclass: (cls >> 16) as u8,
                    prog_if: (cls >> 8) as u8,
                });
                // Einzelfunktions-Geraet?
                if func == 0 && (read32(bus as u8, dev, 0, 0x0C) >> 16) & 0x80 == 0 {
                    break;
                }
            }
        }
    }
    out
}
