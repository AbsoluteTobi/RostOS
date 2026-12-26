//! Installer: schreibt RostOS auf eine Platte (SATA oder NVMe).
//!
//! Aufbau der Platte (wie das USB-Image, plus Datenpartition):
//!   Sektor 0          MBR: BIOS-Bootcode + Partitionstabelle
//!   Sektor 1-7        BIOS-Stage-2 (mit eingetragener Kernelgroesse)
//!   ab Sektor 8       Kernel fuer den BIOS-Start
//!   ab 8 MiB          Partition 1: EFI-Systempartition (FAT32, 48 MiB)
//!                       \EFI\BOOT\BOOTX64.EFI   UEFI-Loader
//!                       \EFI\BOOT\ROSTOS.BIN    Kernel fuer den UEFI-Start
//!   ab 56 MiB         Partition 2: RostFS (Typ 0x7F) bis zum Plattenende
//!
//! Der Kernel kann sich selbst schreiben: .text/.rodata aendern sich nie, und
//! den Anfangszustand von .data sichert _start, bevor irgendetwas ihn veraendert.

extern crate alloc;

use crate::{blk, fs};
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

static BOOT_BIN: &[u8] = include_bytes!("../../build/boot.bin");
static EFI_LOADER: &[u8] = include_bytes!("../../build/BOOTX64.EFI");

const KERNEL_LBA: u64 = 8;
const KERNEL_MAX_SECTORS: u64 = 14000;
pub const ESP_START: u64 = 16384; // 8 MiB
pub const ESP_SECTORS: u64 = 98304; // 48 MiB
pub const DATA_START: u64 = ESP_START + ESP_SECTORS; // 56 MiB
pub const MIN_SECTORS: u64 = 512 * 1024; // 256 MiB

extern "C" {
    static __data_start: u8;
    static __data_end: u8;
}

const DATA_MAX: usize = 32 * 1024;
static mut DATA_COPY: [u8; DATA_MAX] = [0; DATA_MAX];
static mut DATA_LEN: usize = 0;

/// Ganz am Anfang von _start aufrufen (nach dem Nullen von .bss)
pub unsafe fn save_pristine() {
    let s = core::ptr::addr_of!(__data_start) as usize;
    let e = core::ptr::addr_of!(__data_end) as usize;
    let n = e - s;
    if n <= DATA_MAX {
        core::ptr::copy_nonoverlapping(s as *const u8, core::ptr::addr_of_mut!(DATA_COPY) as *mut u8, n);
        DATA_LEN = n;
    }
}

/// Unveraendertes Kernel-Abbild, genau wie build/kernel.bin (auf Sektoren aufgerundet)
pub fn kernel_image() -> Result<Vec<u8>, &'static str> {
    unsafe {
        let base = 0x10_0000usize;
        let ds = core::ptr::addr_of!(__data_start) as usize;
        let de = core::ptr::addr_of!(__data_end) as usize;
        if de - ds > DATA_MAX || DATA_LEN != de - ds { return Err("Kernel-Abbild nicht verfügbar"); }
        let len = de - base;
        let mut img = vec![0u8; (len + 511) / 512 * 512];
        core::ptr::copy_nonoverlapping(base as *const u8, img.as_mut_ptr(), ds - base);
        core::ptr::copy_nonoverlapping(core::ptr::addr_of!(DATA_COPY) as *const u8, img.as_mut_ptr().add(ds - base), DATA_LEN);
        if img.len() as u64 / 512 > KERNEL_MAX_SECTORS { return Err("Kernel zu groß"); }
        Ok(img)
    }
}

// ------------------------------------------------------------------ Fortschritt

pub static RUNNING: AtomicBool = AtomicBool::new(false);
pub static PROGRESS: AtomicU32 = AtomicU32::new(0); // 0..1000
static mut STATUS: String = String::new();
static mut RESULT: Option<Result<(), &'static str>> = None;
static mut TARGET: usize = 0;

fn set_status(s: &str, permille: u32) {
    unsafe { *core::ptr::addr_of_mut!(STATUS) = String::from(s) };
    PROGRESS.store(permille, Ordering::Relaxed);
}

pub fn status() -> String {
    crate::arch::without_interrupts(|| unsafe { (*core::ptr::addr_of!(STATUS)).clone() })
}

pub fn result() -> Option<Result<(), &'static str>> {
    unsafe { *core::ptr::addr_of!(RESULT) }
}

/// Installation im Hintergrund starten
pub fn start(disk: usize) {
    if RUNNING.swap(true, Ordering::AcqRel) { return; }
    unsafe {
        TARGET = disk;
        *core::ptr::addr_of_mut!(RESULT) = None;
    }
    set_status("Vorbereiten ...", 0);
    crate::sched::spawn_ex("installer", task, false, crate::sched::PRIO_NORMAL);
}

fn task() {
    let r = install(unsafe { TARGET });
    unsafe { *core::ptr::addr_of_mut!(RESULT) = Some(r) };
    match r {
        Ok(()) => set_status("Fertig! RostOS ist installiert.", 1000),
        Err(e) => set_status(e, PROGRESS.load(Ordering::Relaxed)),
    }
    RUNNING.store(false, Ordering::Release);
    crate::sched::exit();
}

// ------------------------------------------------------------------ Schreiben

fn write(disk: usize, lba: u64, data: &[u8]) -> Result<(), &'static str> {
    blk::with(disk, |d| d.write(lba, data)).unwrap_or(Err("Laufwerk verschwunden"))
}

/// In 64-KiB-Stuecken schreiben und dabei den Fortschritt (von..bis) melden
fn write_progress(disk: usize, lba: u64, data: &[u8], msg: &str, from: u32, to: u32) -> Result<(), &'static str> {
    let chunk = 64 * 1024;
    let n = (data.len() + chunk - 1) / chunk;
    for (i, c) in data.chunks(chunk).enumerate() {
        write(disk, lba + (i * chunk / 512) as u64, c)?;
        set_status(msg, from + (to - from) * (i as u32 + 1) / n.max(1) as u32);
    }
    Ok(())
}

fn install(disk: usize) -> Result<(), &'static str> {
    let info = blk::info(disk).ok_or("Laufwerk nicht gefunden")?;
    if info.sectors < MIN_SECTORS { return Err("Platte zu klein (mindestens 256 MiB)"); }

    set_status("Kernel-Abbild erstellen ...", 20);
    let kernel = kernel_image()?;
    let ksec = kernel.len() as u64 / 512;
    if BOOT_BIN.len() != 4096 || &BOOT_BIN[4088..4092] != b"RKSC" { return Err("BIOS-Bootloader fehlt im Kernel"); }

    // Einstellungen mitnehmen und das bisherige Dateisystem aushaengen
    let cfg = fs::read(crate::desktop::CONFIG_PATH).ok();
    fs::unmount();

    // 1. MBR + Stage 2
    set_status("Bootsektor schreiben ...", 60);
    let mut head = vec![0u8; 4096];
    head[..440].copy_from_slice(&BOOT_BIN[..440]);
    let sig = (crate::arch::rdtsc() as u32) | 1;
    head[440..444].copy_from_slice(&sig.to_le_bytes());
    let data_sectors = (info.sectors - DATA_START).min(0xFFFF_FFFF);
    put_part(&mut head, 0, 0x80, 0xEF, ESP_START, ESP_SECTORS);
    put_part(&mut head, 1, 0x00, blk::PART_ROSTFS, DATA_START, data_sectors);
    head[510] = 0x55;
    head[511] = 0xAA;
    head[512..].copy_from_slice(&BOOT_BIN[512..]);
    head[4092..4096].copy_from_slice(&(ksec as u32).to_le_bytes());
    // eventuelle alte GPT-Sicherung am Plattenende entfernen
    write(disk, info.sectors - 64, &vec![0u8; 64 * 512])?;

    // 2. Kernel (BIOS)
    write_progress(disk, KERNEL_LBA, &kernel, "Kernel schreiben (BIOS) ...", 80, 350)?;

    // 3. EFI-Systempartition
    set_status("EFI-Partition anlegen ...", 360);
    // Paket (Linux-Bibliotheken) mitnehmen, damit die Installation es beim UEFI-Start auch hat
    let pk = crate::paket::bytes();
    let logf = crate::klog::placeholder();
    let esp = if pk.is_empty() { build_fat32(&[("BOOTX64 EFI", EFI_LOADER), ("ROSTOS  BIN", &kernel), ("/ROSTOS  TXT", &logf)]) }
        else { build_fat32(&[("BOOTX64 EFI", EFI_LOADER), ("ROSTOS  BIN", &kernel), ("PAKET   BIN", pk), ("/ROSTOS  TXT", &logf)]) };
    write_progress(disk, ESP_START, &esp, "EFI-Partition schreiben ...", 370, 800)?;

    // 4. RostFS-Partition
    set_status("Datenpartition formatieren ...", 820);
    write(disk, DATA_START, &vec![0u8; 64 * 1024])?;
    fs::set_volume(Some(fs::Volume { disk, base: DATA_START, sectors: data_sectors }));
    fs::format("RostOS")?;
    let _ = fs::mkdir("/system");
    if let Some(c) = cfg { let _ = fs::write(crate::desktop::CONFIG_PATH, &c); }

    // MBR zuletzt: erst wenn alles andere drauf ist, ist die Platte "bootfaehig"
    set_status("Bootsektor abschließen ...", 950);
    write(disk, 0, &head)?;
    blk::with(disk, |d| d.flush()).unwrap_or(Ok(()))?;
    Ok(())
}

fn put_part(mbr: &mut [u8], i: usize, status: u8, kind: u8, start: u64, n: u64) {
    let e = &mut mbr[446 + i * 16..462 + i * 16];
    e[0] = status;
    e[1..4].copy_from_slice(&[0xFE, 0xFF, 0xFF]); // CHS ungueltig -> LBA benutzen
    e[4] = kind;
    e[5..8].copy_from_slice(&[0xFE, 0xFF, 0xFF]);
    e[8..12].copy_from_slice(&(start as u32).to_le_bytes());
    e[12..16].copy_from_slice(&(n as u32).to_le_bytes());
}

// ------------------------------------------------------------------ FAT32

fn fat_datetime() -> (u16, u16) {
    let t = crate::rtc::read();
    let date = ((t.year.saturating_sub(1980) as u16) << 9) | ((t.month as u16) << 5) | t.day as u16;
    let time = ((t.hour as u16) << 11) | ((t.min as u16) << 5) | (t.sec as u16 / 2);
    (date, time)
}

fn dirent(name: &[u8; 11], attr: u8, cluster: u32, size: u32, dt: (u16, u16)) -> [u8; 32] {
    let mut e = [0u8; 32];
    e[..11].copy_from_slice(name);
    e[11] = attr;
    e[14..16].copy_from_slice(&dt.1.to_le_bytes());
    e[16..18].copy_from_slice(&dt.0.to_le_bytes());
    e[18..20].copy_from_slice(&dt.0.to_le_bytes());
    e[20..22].copy_from_slice(&((cluster >> 16) as u16).to_le_bytes());
    e[22..24].copy_from_slice(&dt.1.to_le_bytes());
    e[24..26].copy_from_slice(&dt.0.to_le_bytes());
    e[26..28].copy_from_slice(&(cluster as u16).to_le_bytes());
    e[28..32].copy_from_slice(&size.to_le_bytes());
    e
}

fn name11(s: &str) -> [u8; 11] {
    let mut n = [b' '; 11];
    n.copy_from_slice(&s.as_bytes()[..11]);
    n
}

/// FAT32-Abbild der EFI-Partition bauen: \EFI\BOOT\<dateien>.
/// Liefert nur den belegten Anfang (Rest der Partition bleibt ungenutzt).
pub fn build_fat32(files: &[(&str, &[u8])]) -> Vec<u8> {
    const R: u64 = 32; // reservierte Sektoren
    let total = ESP_SECTORS;
    let mut fat_sz = 1u64;
    loop {
        let clusters = total - R - 2 * fat_sz;
        let need = ((clusters + 2) * 4 + 511) / 512;
        if need <= fat_sz { break; }
        fat_sz = need;
    }
    let data_start = R + 2 * fat_sz;
    let clusters_total = (total - data_start) as u32;
    // Cluster: 2 = Wurzel, 3 = EFI, 4 = BOOT, ab 5 die Dateien (je 512 Byte)
    let mut next = 5u32;
    let mut placed = Vec::new();
    for (name, data) in files {
        let n = ((data.len() + 511) / 512).max(1) as u32;
        placed.push((*name, *data, next, n));
        next += n;
    }
    let used = next - 2;
    let mut img = vec![0u8; ((data_start + used as u64) * 512) as usize];
    let dt = fat_datetime();

    // Bootsektor
    let mut bs = [0u8; 512];
    bs[0..3].copy_from_slice(&[0xEB, 0x58, 0x90]);
    bs[3..11].copy_from_slice(b"ROSTOS  ");
    bs[11..13].copy_from_slice(&512u16.to_le_bytes());
    bs[13] = 1;
    bs[14..16].copy_from_slice(&(R as u16).to_le_bytes());
    bs[16] = 2;
    bs[21] = 0xF8;
    bs[24..26].copy_from_slice(&63u16.to_le_bytes());
    bs[26..28].copy_from_slice(&255u16.to_le_bytes());
    bs[28..32].copy_from_slice(&(ESP_START as u32).to_le_bytes());
    bs[32..36].copy_from_slice(&(total as u32).to_le_bytes());
    bs[36..40].copy_from_slice(&(fat_sz as u32).to_le_bytes());
    bs[44..48].copy_from_slice(&2u32.to_le_bytes());
    bs[48..50].copy_from_slice(&1u16.to_le_bytes());
    bs[50..52].copy_from_slice(&6u16.to_le_bytes());
    bs[64] = 0x80;
    bs[66] = 0x29;
    bs[67..71].copy_from_slice(&(crate::arch::rdtsc() as u32).to_le_bytes());
    bs[71..82].copy_from_slice(b"ROSTOS     ");
    bs[82..90].copy_from_slice(b"FAT32   ");
    bs[90..93].copy_from_slice(&[0xF4, 0xEB, 0xFD]); // hlt; jmp $-1 (nicht direkt bootbar)
    bs[510] = 0x55;
    bs[511] = 0xAA;
    // FSInfo
    let mut fi = [0u8; 512];
    fi[0..4].copy_from_slice(&0x4161_5252u32.to_le_bytes());
    fi[484..488].copy_from_slice(&0x6141_7272u32.to_le_bytes());
    fi[488..492].copy_from_slice(&(clusters_total - used).to_le_bytes());
    fi[492..496].copy_from_slice(&next.to_le_bytes());
    fi[508..512].copy_from_slice(&[0, 0, 0x55, 0xAA]);
    for (lba, sec) in [(0usize, &bs), (1, &fi), (6, &bs), (7, &fi)] {
        img[lba * 512..lba * 512 + 512].copy_from_slice(sec);
    }

    // FAT (beide Kopien)
    let mut fat = vec![0u32; (next as usize).max(5)];
    fat[0] = 0x0FFF_FFF8;
    fat[1] = 0x0FFF_FFFF;
    fat[2] = 0x0FFF_FFFF;
    fat[3] = 0x0FFF_FFFF;
    fat[4] = 0x0FFF_FFFF;
    for &(_, _, first, n) in &placed {
        for c in first..first + n {
            fat[c as usize] = if c == first + n - 1 { 0x0FFF_FFFF } else { c + 1 };
        }
    }
    for copy in 0..2u64 {
        let off = ((R + copy * fat_sz) * 512) as usize;
        for (i, v) in fat.iter().enumerate() {
            img[off + i * 4..off + i * 4 + 4].copy_from_slice(&v.to_le_bytes());
        }
    }

    let cl = |c: u32| ((data_start + (c as u64 - 2)) * 512) as usize;
    // Wurzel: Name des Datentraegers + EFI
    let root = cl(2);
    img[root..root + 32].copy_from_slice(&dirent(b"ROSTOS     ", 0x08, 0, 0, dt));
    img[root + 32..root + 64].copy_from_slice(&dirent(b"EFI        ", 0x10, 3, 0, dt));
    // \EFI
    let efi = cl(3);
    img[efi..efi + 32].copy_from_slice(&dirent(b".          ", 0x10, 3, 0, dt));
    img[efi + 32..efi + 64].copy_from_slice(&dirent(b"..         ", 0x10, 0, 0, dt));
    img[efi + 64..efi + 96].copy_from_slice(&dirent(b"BOOT       ", 0x10, 4, 0, dt));
    // \EFI\BOOT
    let boot = cl(4);
    img[boot..boot + 32].copy_from_slice(&dirent(b".          ", 0x10, 4, 0, dt));
    img[boot + 32..boot + 64].copy_from_slice(&dirent(b"..         ", 0x10, 3, 0, dt));
    // Dateien mit "/" vorne liegen in der Wurzel (z. B. das Protokoll ROSTOS.TXT)
    let mut root_i = 2;
    let mut boot_i = 0;
    for &(name, data, first, _) in placed.iter() {
        let o = if let Some(n) = name.strip_prefix('/') {
            let o = root + root_i * 32; root_i += 1;
            img[o..o + 32].copy_from_slice(&dirent(&name11(n), 0x20, first, data.len() as u32, dt));
            let d = cl(first);
            img[d..d + data.len()].copy_from_slice(data);
            continue;
        } else { let o = boot + 64 + boot_i * 32; boot_i += 1; o };
        img[o..o + 32].copy_from_slice(&dirent(&name11(name), 0x20, first, data.len() as u32, dt));
        let d = cl(first);
        img[d..d + data.len()].copy_from_slice(data);
    }
    img
}
