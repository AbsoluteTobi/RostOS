//! AHCI-Treiber fuer SATA-Laufwerke (SSDs und Festplatten).
//! Ein Befehl gleichzeitig (Slot 0), Daten per DMA ueber einen 64-KiB-Puffer.

extern crate alloc;

use crate::memory;
use crate::pci::Device;
use alloc::string::String;
use alloc::vec::Vec;
use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{AtomicBool, Ordering};

const SECTOR: usize = 512;
const DMA_SECTORS: u64 = 128; // 64 KiB pro Befehl

pub struct Disk {
    port: u64, // MMIO-Basis des Ports
    cmd: u64,  // Seite mit Befehlsliste, FIS-Bereich, Befehlstabelle
    dma: u64,  // 64-KiB-DMA-Puffer
    pub sectors: u64,
    pub model: String,
    pub trim: bool,
    pub port_no: u32,
}

unsafe fn r(base: u64, off: u64) -> u32 { read_volatile((base + off) as *const u32) }
unsafe fn w(base: u64, off: u64, v: u32) { write_volatile((base + off) as *mut u32, v) }

const P_CLB: u64 = 0x00;
const P_FB: u64 = 0x08;
const P_IS: u64 = 0x10;
const P_CMD: u64 = 0x18;
const P_TFD: u64 = 0x20;
const P_SIG: u64 = 0x24;
const P_SSTS: u64 = 0x28;
const P_SCTL: u64 = 0x2C;
const P_SERR: u64 = 0x30;
const P_CI: u64 = 0x38;

const ATA_IDENTIFY: u8 = 0xEC;
const ATA_READ_DMA_EXT: u8 = 0x25;
const ATA_WRITE_DMA_EXT: u8 = 0x35;
const ATA_FLUSH_EXT: u8 = 0xEA;
const ATA_DSM: u8 = 0x06;

/// Verbindung zum Laufwerk steht (Geraet erkannt, Schnittstelle aktiv)
unsafe fn link_up(port: u64) -> bool {
    let s = r(port, P_SSTS);
    s & 0xF == 3 && matches!((s >> 8) & 0xF, 1 | 2 | 6)
}

/// Etwa `us` Mikrosekunden warten (Port 0x80: ein Zugriff dauert ca. 1 µs; der Takt ist
/// beim Start noch nicht vermessen)
fn io_delay(us: u32) {
    for _ in 0..us { unsafe { crate::arch::outb(0x80, 0); } }
}

/// Alle SATA-Laufwerke an allen AHCI-Controllern.
/// Intel-Controller im RAID/RST-Modus (Klasse 01:04) sprechen ebenfalls AHCI
/// und werden mitgenommen, solange einzelne Platten daran haengen.
pub fn init(devs: &[Device]) -> Vec<Disk> {
    let mut out = Vec::new();
    for ctrl in devs.iter().filter(|d| d.class == 0x01 && ((d.subclass == 0x06 && d.prog_if == 0x01) || (d.subclass == 0x04 && d.vendor == 0x8086))) {
        init_ctrl(ctrl, &mut out);
    }
    out
}

fn init_ctrl(ctrl: &Device, out: &mut Vec<Disk>) -> Option<()> {
    ctrl.enable_dma();
    let abar = (ctrl.bar(5) & !0xF) as u64;
    if abar == 0 { return None; }
    crate::memory::map_mmio(abar, 0x1100);
    unsafe {
        // BIOS/Firmware die Kontrolle abnehmen (BIOS/OS Handoff), falls unterstuetzt
        if r(abar, 0x24) & 1 != 0 {
            w(abar, 0x28, r(abar, 0x28) | 2);
            for _ in 0..2_000_000 { if r(abar, 0x28) & 1 == 0 { break; } core::hint::spin_loop(); }
        }
        w(abar, 0x04, r(abar, 0x04) | (1 << 31)); // AHCI-Modus an
        let pi = r(abar, 0x0C);
        for i in 0..32u32 {
            if pi & (1 << i) == 0 { continue; }
            let port = abar + 0x100 + i as u64 * 0x80;
            let cmd = memory::alloc_pages(0)?;
            crate::mem::memset(cmd as *mut u8, 0, 4096);
            let probe = Disk { port, cmd, dma: 0, sectors: 0, model: String::new(), trim: false, port_no: i };
            probe.stop();
            w(port, P_CLB, cmd as u32);
            w(port, P_CLB + 4, (cmd >> 32) as u32);
            w(port, P_FB, (cmd + 1024) as u32);
            w(port, P_FB + 4, ((cmd + 1024) >> 32) as u32);
            // FIS-Empfang an: nur so meldet das Laufwerk seine Kennung (Signatur)
            w(port, P_CMD, r(port, P_CMD) | (1 << 4));
            if !link_up(port) {
                // Startet RostOS z. B. vom USB-Stick, hat die Firmware die SATA-Ports oft gar
                // nicht eingeschaltet: Laufwerk hochfahren (Spin-Up), Strom an, Verbindung neu
                // aushandeln (COMRESET) und auf das Laufwerk warten.
                w(port, P_CMD, r(port, P_CMD) | (1 << 1) | (1 << 2));
                for _ in 0..10 { if link_up(port) { break; } io_delay(1000); }
                if !link_up(port) {
                    let sc = r(port, P_SCTL);
                    w(port, P_SCTL, (sc & !0xF) | 1);
                    io_delay(2000);
                    w(port, P_SCTL, sc & !0xF);
                    for _ in 0..60 { if link_up(port) { break; } io_delay(1000); }
                }
            }
            if !link_up(port) { probe.stop(); memory::free_frames(&[cmd]); continue; } // kein Geraet
            w(port, P_SERR, 0xFFFF_FFFF);
            // warten, bis das Laufwerk bereit ist (BSY/DRQ weg) und seine Signatur geschickt hat
            for _ in 0..2000 {
                if r(port, P_TFD) & 0x88 == 0 && r(port, P_SIG) != 0xFFFF_FFFF { break; }
                io_delay(1000);
            }
            if r(port, P_SIG) != 0x0000_0101 { probe.stop(); memory::free_frames(&[cmd]); continue; } // kein SATA-Laufwerk (z. B. ATAPI)
            let dma = memory::alloc_pages(4)?; // 16 Seiten = 64 KiB
            let mut d = Disk { port, cmd, dma, sectors: 0, model: String::new(), trim: false, port_no: i };
            d.stop();
            w(port, P_SERR, 0xFFFF_FFFF);
            w(port, P_IS, 0xFFFF_FFFF);
            d.start();
            if d.identify().is_ok() {
                out.push(d);
            }
        }
    }
    Some(())
}

impl Disk {
    unsafe fn stop(&self) {
        let c = r(self.port, P_CMD);
        w(self.port, P_CMD, c & !1); // ST aus
        for _ in 0..1_000_000 { if r(self.port, P_CMD) & (1 << 15) == 0 { break; } }
        let c = r(self.port, P_CMD);
        w(self.port, P_CMD, c & !(1 << 4)); // FRE aus
        for _ in 0..1_000_000 { if r(self.port, P_CMD) & (1 << 14) == 0 { break; } }
    }

    unsafe fn start(&self) {
        for _ in 0..1_000_000 { if r(self.port, P_CMD) & (1 << 15) == 0 { break; } }
        let c = r(self.port, P_CMD);
        w(self.port, P_CMD, c | (1 << 4) | 1);
    }

    /// Einen ATA-Befehl ausfuehren (Daten liegen im DMA-Puffer)
    unsafe fn command(&mut self, ata: u8, lba: u64, count: u16, bytes: usize, write: bool, features: u16) -> Result<(), &'static str> {
        let hdr = self.cmd as *mut u32;
        let table = self.cmd + 2048;
        crate::mem::memset(table as *mut u8, 0, 256);
        // Befehlskopf: 5 DWORDs FIS, ggf. Schreiben, 1 PRDT-Eintrag
        let prdtl: u32 = if bytes > 0 { 1 } else { 0 };
        write_volatile(hdr, 5 | if write { 1 << 6 } else { 0 } | (prdtl << 16));
        write_volatile(hdr.add(1), 0);
        write_volatile(hdr.add(2), table as u32);
        write_volatile(hdr.add(3), (table >> 32) as u32);
        // FIS Host -> Geraet
        let fis = table as *mut u8;
        let f = |i: usize, v: u8| write_volatile(fis.add(i), v);
        f(0, 0x27);
        f(1, 0x80);
        f(2, ata);
        f(3, features as u8);
        f(4, lba as u8);
        f(5, (lba >> 8) as u8);
        f(6, (lba >> 16) as u8);
        f(7, 1 << 6); // LBA-Modus
        f(8, (lba >> 24) as u8);
        f(9, (lba >> 32) as u8);
        f(10, (lba >> 40) as u8);
        f(11, (features >> 8) as u8);
        f(12, count as u8);
        f(13, (count >> 8) as u8);
        if bytes > 0 {
            let prd = (table + 0x80) as *mut u32;
            write_volatile(prd, self.dma as u32);
            write_volatile(prd.add(1), (self.dma >> 32) as u32);
            write_volatile(prd.add(2), 0);
            write_volatile(prd.add(3), (bytes as u32 - 1) & 0x3F_FFFF);
        }
        for _ in 0..10_000_000 {
            if r(self.port, P_TFD) & 0x88 == 0 { break; }
        }
        w(self.port, P_IS, 0xFFFF_FFFF);
        w(self.port, P_CI, 1);
        for _ in 0..200_000_000u64 {
            if r(self.port, P_IS) & (1 << 30) != 0 {
                return Err("Laufwerksfehler");
            }
            if r(self.port, P_CI) & 1 == 0 {
                if r(self.port, P_TFD) & 1 != 0 { return Err("Laufwerksfehler"); }
                return Ok(());
            }
            core::hint::spin_loop();
        }
        Err("Laufwerk antwortet nicht")
    }

    unsafe fn identify(&mut self) -> Result<(), &'static str> {
        self.command(ATA_IDENTIFY, 0, 0, 512, false, 0)?;
        let id = core::slice::from_raw_parts(self.dma as *const u16, 256);
        self.sectors = id[100] as u64 | (id[101] as u64) << 16 | (id[102] as u64) << 32 | (id[103] as u64) << 48;
        if self.sectors == 0 {
            self.sectors = id[60] as u64 | (id[61] as u64) << 16;
        }
        let mut model = String::new();
        for &wd in &id[27..47] {
            for b in [(wd >> 8) as u8, wd as u8] {
                if (32..127).contains(&b) { model.push(b as char); }
            }
        }
        self.model = String::from(model.trim());
        self.trim = id[169] & 1 != 0;
        Ok(())
    }

    /// Sektoren lesen (512 Byte je Sektor)
    pub fn read(&mut self, lba: u64, out: &mut [u8]) -> Result<(), &'static str> {
        let mut done = 0;
        let total = out.len() / SECTOR;
        while done < total {
            let n = (total - done).min(DMA_SECTORS as usize);
            unsafe {
                self.command(ATA_READ_DMA_EXT, lba + done as u64, n as u16, n * SECTOR, false, 0)?;
                core::ptr::copy_nonoverlapping(self.dma as *const u8, out[done * SECTOR..].as_mut_ptr(), n * SECTOR);
            }
            done += n;
        }
        Ok(())
    }

    /// Sektoren schreiben
    pub fn write(&mut self, lba: u64, data: &[u8]) -> Result<(), &'static str> {
        let mut done = 0;
        let total = data.len() / SECTOR;
        while done < total {
            let n = (total - done).min(DMA_SECTORS as usize);
            unsafe {
                core::ptr::copy_nonoverlapping(data[done * SECTOR..].as_ptr(), self.dma as *mut u8, n * SECTOR);
                self.command(ATA_WRITE_DMA_EXT, lba + done as u64, n as u16, n * SECTOR, true, 0)?;
            }
            done += n;
        }
        Ok(())
    }

    /// Schreibcache des Laufwerks leeren (Daten wirklich auf dem Medium)
    pub fn flush(&mut self) -> Result<(), &'static str> {
        unsafe { self.command(ATA_FLUSH_EXT, 0, 0, 0, false, 0) }
    }

    /// SSD mitteilen, dass Sektoren nicht mehr gebraucht werden (TRIM)
    pub fn trim(&mut self, ranges: &[(u64, u64)]) -> Result<(), &'static str> {
        if !self.trim || ranges.is_empty() { return Ok(()); }
        for chunk in ranges.chunks(64) {
            let mut entries: Vec<u64> = Vec::new();
            for &(lba, mut count) in chunk {
                let mut l = lba;
                while count > 0 {
                    let c = count.min(0xFFFF);
                    entries.push(l | (c << 48));
                    l += c;
                    count -= c;
                }
            }
            entries.resize(64, 0); // ein 512-Byte-Block
            unsafe {
                core::ptr::copy_nonoverlapping(entries.as_ptr() as *const u8, self.dma as *mut u8, 512);
                self.command(ATA_DSM, 0, 1, 512, true, 1)?;
            }
        }
        Ok(())
    }
}
