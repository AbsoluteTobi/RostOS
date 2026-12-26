//! RostOS – ein Betriebssystem, komplett in Rust.
//! Kein Linux, kein DOS: eigener Bootloader, eigener Kernel.

#![no_std]
#![no_main]

extern crate alloc;

mod acpi;
mod ahci;
mod blk;
mod install;
mod update;
mod klog;
mod nvme;
mod arch;
mod e1000;
mod nic;
mod rtl8168;
mod net;
mod http;
mod web;
mod font;
mod tls;
mod libc_shim;
mod sound;
mod fs;
mod pci;
mod proc;
mod gdt;
mod gfx;
mod gfx3d;
mod idt;
mod input;
mod mem;
mod memory;
mod desktop;
mod mouse;
mod rtc;
mod sched;
mod security;
mod services;
mod smp;
mod sync;
mod xhci;
mod games;
mod nodes;
mod linux;
mod wayland;
mod paket;

use core::panic::PanicInfo;
use core::sync::atomic::{AtomicU64, Ordering};
use gfx::{rgb, Screen};
use input::Keyboard;

/// Vom Bootloader uebergeben (BIOS-Loader oder UEFI-Loader)
#[repr(C)]
#[derive(Clone, Copy)]
pub struct BootInfo {
    pub fb_addr: u32,
    pub pitch: u32,
    pub width: u32,
    pub height: u32,
    pub magic: u32,
    pub fb_hi: u32,
    pub mmap: u64,
    pub mmap_count: u32,
    pub flags: u32, // Bit 0: Pixel als RGB statt BGR, Bit 1: per UEFI gestartet
    pub kernel_base: u64, // 0 oder physische Basis, an der die ersten 46 MiB eingeblendet sind
    pub rsdp: u64,        // ACPI-Tabellen (vom UEFI-Loader; beim BIOS sucht der Kernel selbst)
    pub paket: u64,       // RostOS-Paket im Speicher (Linux-Bibliotheken/-Programme), 0 = keins
    pub paket_len: u64,
}

impl BootInfo {
    pub fn fb(&self) -> u64 {
        self.fb_addr as u64 | (self.fb_hi as u64) << 32
    }
    pub fn uefi(&self) -> bool {
        self.flags & 2 != 0
    }
}

/// Speicherkarte im E820-Format
#[repr(C, packed)]
#[derive(Clone, Copy)]
pub struct MemRegion {
    pub base: u64,
    pub len: u64,
    pub kind: u32,
    pub acpi: u32,
}

static mut BOOT: BootInfo = BootInfo { fb_addr: 0, pitch: 0, width: 0, height: 0, magic: 0, fb_hi: 0, mmap: 0, mmap_count: 0, flags: 0, kernel_base: 0, rsdp: 0, paket: 0, paket_len: 0 };
static mut MMAP: [MemRegion; 128] = [MemRegion { base: 0, len: 0, kind: 0, acpi: 0 }; 128];

pub fn boot_info() -> &'static BootInfo {
    unsafe { &*core::ptr::addr_of!(BOOT) }
}

pub fn memory_map() -> &'static [MemRegion] {
    unsafe {
        let n = (BOOT.mmap_count as usize).min(128);
        let all: &'static [MemRegion; 128] = &*core::ptr::addr_of!(MMAP);
        &all[..n]
    }
}

/// Anzeige-Einstellungen (wirken beim naechsten Start)
pub const DISPLAY_CFG: &str = "/system/anzeige.cfg";
pub const BACKBUFFER_ADDR: usize = 0x80_0000; // 8 MiB: Grafikpuffer bis 46 MiB (bis 3840x2400), Kernel 1-8 MiB
pub const RUST: u32 = rgb(0xF7, 0x4C, 0x00);

extern "C" {
    static mut __bss_start: u8;
    static mut __bss_end: u8;
}

/// Alles, was ein Spiel braucht
pub struct Ctx {
    pub scr: Screen,
    pub keys: Keyboard,
    pub clock: arch::Clock,
    pub rng: arch::Rng,
}

impl Ctx {
    /// Bild anzeigen, auf naechsten Frame (60 FPS) warten, Tasten lesen
    pub fn frame(&mut self) {
        self.scr.present();
        self.keys.end_frame();
        self.clock.wait_next_frame();
        self.keys.poll();
    }
}

#[no_mangle]
#[link_section = ".text.start"]
pub unsafe extern "C" fn _start(info: *const BootInfo) -> ! {
    let start = core::ptr::addr_of_mut!(__bss_start);
    let end = core::ptr::addr_of_mut!(__bss_end);
    mem::memset(start, 0, end as usize - start as usize);
    // Anfangszustand von .data sichern (fuer den Installer), bevor ihn etwas aendert
    install::save_pristine();
    // Boot-Infos und Speicherkarte in den Kernel kopieren
    let bi = *info;
    BOOT = bi;
    let n = (bi.mmap_count as usize).min(128);
    for i in 0..n {
        MMAP[i] = *((bi.mmap as usize + i * 24) as *const MemRegion);
    }
    BOOT.mmap_count = n as u32;
    sync::init_cpu(0);
    kmain(boot_info())
}

/// Meldungen beim Hochfahren
struct BootLog {
    lines: [gfx::StrBuf<96>; 24],
    n: usize,
}

impl BootLog {
    fn add(&mut self, b: gfx::StrBuf<96>) {
        if self.n < self.lines.len() {
            self.lines[self.n] = b;
            self.n += 1;
        }
    }
}

fn early_error(info: &BootInfo, msg: &str) -> ! {
    let mut s = unsafe { Screen::new(info, BACKBUFFER_ADDR) };
    s.clear(rgb(0x5A, 0x14, 0x00));
    s.text(30, 30, "RostOS kann nicht starten", 3, 0xFFFFFF);
    s.text(30, 90, msg, 2, 0xFFD0A0);
    s.present();
    arch::halt_forever()
}

fn kmain(info: &BootInfo) -> ! {
    if info.magic != u32::from_le_bytes(*b"ROST") {
        arch::halt_forever();
    }
    let mut log = BootLog { lines: [const { gfx::StrBuf::new() }; 24], n: 0 };

    unsafe { gdt::init() };
    log.add(sfmt!("[OK] Start über {}, Grafik {}x{}", if info.uefi() { "UEFI" } else { "BIOS" }, info.width, info.height));
    log.add(sfmt!("[OK] GDT + TSS, Interrupt-Stacks pro Kern"));
    unsafe { idt::init() };
    log.add(sfmt!("[OK] IDT: 32 Exceptions, 16 IRQs, Taskwechsel"));

    if let Err(e) = unsafe { memory::init_frames() } {
        early_error(info, e);
    }
    let m = memory::stats();
    log.add(sfmt!("[OK] RAM erkannt: {} MiB ({} Bereiche)", m.usable_bytes >> 20, m.regions));
    unsafe { memory::init_paging() };
    let m = memory::stats();
    log.add(sfmt!("[OK] Paging: {} GiB, eigene Seitentabellen", m.mapped_top >> 30));
    log.add(sfmt!("[OK] Buddy-Allocator: {} MiB frei, Slab bereit", (m.frames_free * 4) >> 10));

    // Heap-Selbsttest
    {
        let v: alloc::vec::Vec<u32> = (0..10_000).collect();
        let sum: u64 = v.iter().map(|&x| x as u64).sum();
        if sum != 49_995_000 {
            early_error(info, "Heap-Selbsttest fehlgeschlagen");
        }
        log.add(sfmt!("[OK] Speicher-Selbsttest (10000 Eintraege)"));
    }

    // Geraete und Laufwerk
    let devs = pci::scan();
    log.add(sfmt!("[OK] PCI: {} Geräte gefunden", devs.len()));
    for d in ahci::init(&devs) {
        log.add(sfmt!("[OK] SATA: {} ({} MiB){}", d.model, d.sectors / 2048, if d.trim { ", TRIM" } else { "" }));
        blk::add(blk::Dev::Ahci(d));
    }
    for d in nvme::init(&devs) {
        log.add(sfmt!("[OK] NVMe: {} ({} MiB){}", d.model, d.sectors / 2048, if d.trim { ", TRIM" } else { "" }));
        blk::add(blk::Dev::Nvme(d));
    }
    log.add(sfmt!("{}", fs::auto_mount()));
    let _ = fs::mkdir("/tmp");
    let n = fs::clear_tmp();
    if n > 0 { log.add(sfmt!("/tmp geleert ({} Einträge)", n)); }
    let n = proc::install_bundled();
    if n > 0 { log.add(sfmt!("[OK] {} Programme nach /programme kopiert", n)); }
    let (pn, pt) = paket::install();
    if pt > 0 { log.add(sfmt!("[OK] Paket: {} Dateien (Linux-Schicht), {} neu", pt, pn)); }

    let usb = xhci::init(&devs);
    match &usb {
        Some(x) if x.device_count() + x.storage_count() > 0 => log.add(sfmt!("[OK] USB (xHCI): {} Eingabegerät(e), {} Speicher", x.device_count(), x.storage_count())),
        Some(_) => log.add(sfmt!("[OK] USB (xHCI) bereit, keine Geräte")),
        None => log.add(sfmt!("[--] Kein USB-3-Controller (xHCI) gefunden")),
    }
    let have_usb = usb.is_some();
    let nics = nic::Nic::init_all(&devs);
    let have_net = !nics.is_empty();
    for n in nics.iter() {
        let m = n.mac();
        log.add(sfmt!("[OK] Netzwerk: {} ({:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x})", n.model(), m[0], m[1], m[2], m[3], m[4], m[5]));
    }
    if nics.is_empty() {
        log.add(sfmt!("[--] Keine unterstützte Netzwerkkarte"));
    } else {
        net::install_all(nics);
    }
    // WLAN-Karte erkennen (Treiber folgt): Intel Wi-Fi (z. B. AX211/AX210 auf Z790-Mainboards)
    for d in devs.iter().filter(|d| d.class == 0x02 && d.subclass == 0x80) {
        let name = match (d.vendor, d.device) {
            (0x8086, 0x7A70) | (0x8086, 0x7AF0) | (0x8086, 0x51F0) | (0x8086, 0x51F1) | (0x8086, 0x54F0) => "Intel Wi-Fi 6E AX211 (CNVi)",
            (0x8086, 0x2725) => "Intel Wi-Fi 6E AX210",
            (0x8086, 0x2723) => "Intel Wi-Fi 6 AX200",
            (0x8086, 0x272B) => "Intel Wi-Fi 7 BE200",
            (0x8086, _) => "Intel WLAN",
            (0x10EC, _) => "Realtek WLAN",
            (0x14C3, _) => "MediaTek WLAN",
            _ => "WLAN-Karte",
        };
        log.add(sfmt!("[--] WLAN: {} ({:04x}:{:04x}) erkannt, Treiber folgt", name, d.vendor, d.device));
        crate::klog::log(&alloc::format!("Netz: WLAN-Karte {} ({:04x}:{:04x}) gefunden, noch ohne Treiber", name, d.vendor, d.device));
    }
    let hda = sound::Hda::init(&devs);
    let have_sound = hda.as_ref().map_or(false, |h| !h.info.is_empty());
    match hda {
        Some(h) => {
            let ok = h.info.iter().any(|i| i.starts_with("Ausgabe"));
            if ok {
                log.add(sfmt!("[OK] Sound: Intel HDA, {}", h.info.last().map(|s| s.as_str()).unwrap_or("")));
            } else {
                log.add(sfmt!("[--] Sound: kein Ausgabeweg gefunden"));
            }
            sound::install(h);
        }
        None => log.add(sfmt!("[--] Keine Soundkarte (Intel HDA)")),
    }
    if let Some(x) = usb { xhci::install(x); }

    let tpms = arch::calibrate_tsc();
    TPMS.store(tpms, Ordering::Relaxed);

    sched::init();
    sched::spawn_ex("primzahlen", services::primes, false, sched::PRIO_BACKGROUND);
    sched::spawn_ex("speichertest", services::memtest, false, sched::PRIO_NORMAL);
    proc::start_service();
    sched::spawn_ex("protokoll", klog::task, true, sched::PRIO_BACKGROUND);
    sched::spawn_ex("dateisystem", fs::sync_task, false, sched::PRIO_NORMAL);
    sched::spawn_ex("wayland", wayland::task, false, sched::PRIO_NORMAL);
    if have_usb {
        sched::spawn_ex("usb", xhci::task, false, sched::PRIO_UI);
    }
    if have_net {
        sched::spawn_ex("netzwerk", net::task, false, sched::PRIO_NORMAL);
        sched::spawn_ex("update-auto", update::auto_check_task, true, sched::PRIO_BACKGROUND);
    }
    if have_sound {
        sched::spawn_ex("audio", sound::task, false, sched::PRIO_UI);
    }
    unsafe { idt::init_hardware() };
    let cores = smp::init(tpms);
    let timer = if smp::BSP_LAPIC_TIMER.load(core::sync::atomic::Ordering::Relaxed) { "APIC-Timer" } else { "PIT" };
    log.add(sfmt!("[OK] Takt: {} MHz (gemessen per {}), 1000 Hz per {}", tpms / 1000, unsafe { arch::TSC_SOURCE }, timer));
    if cores > 1 {
        log.add(sfmt!("[OK] Mehrkern: {} CPU-Kerne aktiv", cores));
    } else {
        log.add(sfmt!("[--] Mehrkern: nur 1 CPU-Kern gefunden"));
    }
    if memory::PAT_WC.load(core::sync::atomic::Ordering::Relaxed) {
        log.add(sfmt!("[OK] Maus: PS/2{}", if mouse::has_wheel() { " mit Mausrad" } else { " (ohne Mausrad-Kennung)" }));
        log.add(sfmt!("[OK] Grafik: {}x{}, Write-Combining, nur Änderungen werden übertragen", info.width, info.height));
    }
    let t = rtc::read();
    log.add(sfmt!("[OK] Echtzeituhr: {:02}.{:02}.{} {:02}:{:02}", t.day, t.month, t.year, t.hour, t.min));
    log.add(sfmt!("[OK] Desktop wird gestartet"));
    unsafe { *core::ptr::addr_of_mut!(BOOT_LOG) = Some(log) };
    sched::spawn_ex("desktop", desktop_main, false, sched::PRIO_UI);
    arch::enable_interrupts();

    // Der Kernel-Task wird zum Leerlauf-Task: CPU schlafen legen, bis etwas passiert
    loop {
        unsafe { core::arch::asm!("sti", "hlt", options(nomem, nostack)) };
    }
}

pub static TPMS: AtomicU64 = AtomicU64::new(1_000_000);
static mut BOOT_LOG: Option<BootLog> = None;

/// Meldungen vom Hochfahren (fuer den Terminal-Befehl "protokoll")
pub fn boot_log_lines() -> alloc::vec::Vec<alloc::string::String> {
    match unsafe { (*core::ptr::addr_of!(BOOT_LOG)).as_ref() } {
        Some(l) => l.lines[..l.n].iter().map(|b| alloc::string::String::from(b.as_str())).collect(),
        None => alloc::vec::Vec::new(),
    }
}

/// Einstieg des Desktop-Tasks
fn desktop_main() {
    // Startmeldungen ins Systemprotokoll uebernehmen (ab jetzt gibt es den Heap sicher)
    for l in boot_log_lines() { klog::log(&alloc::format!("Start: {}", l)); }
    let info = boot_info();
    let tpms = TPMS.load(Ordering::Relaxed);
    // Anzeige-Einstellungen (Skalierung) vor dem Anlegen des Bildschirms lesen
    desktop::settings::load_display_cfg();
    let mut scr = unsafe { Screen::new(info, BACKBUFFER_ADDR) };
    scr.enable_shadow();
    let mut ctx = Ctx {
        scr,
        keys: Keyboard::new(),
        clock: arch::Clock::new(tpms, 60),
        rng: arch::Rng::new(arch::rdtsc()),
    };
    if let Some(log) = unsafe { (*core::ptr::addr_of!(BOOT_LOG)).as_ref() } {
        boot_splash(&mut ctx, log);
    }
    sound::sfx(sound::Sfx::Startup);
    let mut d = desktop::Desktop::new(ctx.scr.w, ctx.scr.h, tpms / 1000);
    d.run(&mut ctx);
}

fn boot_splash(ctx: &mut Ctx, log: &BootLog) {
    let frames = 120;
    for f in 0..frames {
        let s = &mut ctx.scr;
        s.clear(0x05060A);
        desktop::ui::logo(s, s.w / 2, 62, 34, 0x00E5FF);
        s.ttext_center(0, 104, s.w, "RostOS startet", gfx::Font::Normal, 0xA8B4D0);
        let shown = ((f as usize * (log.n + 3)) / frames as usize).min(log.n);
        let lh = ((s.h - 190) / (log.n as i32).max(1)).clamp(16, 22);
        for i in 0..shown {
            let line = log.lines[i].as_str();
            let y = 128 + i as i32 * lh;
            let tag = &line[..4];
            let tc = if tag == "[OK]" { 0x39FF88 } else if tag == "[--]" { 0xFFD23F } else { 0xFF3B6B };
            s.ttext(60, y, tag, gfx::Font::Normal, tc);
            s.ttext(60 + 5 * 11, y, &line[5..], gfx::Font::Normal, 0xE0E8FF);
        }
        let bw = s.w / 2;
        let bx = (s.w - bw) / 2;
        let by = s.h - 50;
        s.round_outline(bx, by, bw, 16, 6, 0x00E5FF, 120);
        s.rect(bx + 4, by + 4, (bw - 8) * (f + 1) / frames, 8, 0x00E5FF);
        ctx.frame();
        if ctx.keys.hit(input::ENTER) || ctx.keys.hit(input::ESC) {
            break;
        }
    }
}

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    unsafe { core::arch::asm!("cli", options(nomem, nostack)) };
    let mut s = unsafe { Screen::new(boot_info(), BACKBUFFER_ADDR) };
    s.clear(rgb(0x80, 0, 0));
    s.text(20, 20, "KERNEL PANIC", 4, 0xFFFFFF);
    if let Some(loc) = info.location() {
        let m = sfmt!("{}:{}", loc.file(), loc.line());
        s.text(20, 80, m.as_str(), 2, 0xFFFFFF);
        if loc.file().ends_with("alloc/src/alloc.rs") {
            let m = sfmt!("Kein Speicher fuer {} Bytes", memory::FAILED.load(core::sync::atomic::Ordering::Relaxed));
            s.text(20, 110, m.as_str(), 2, 0xFFFFFF);
        }
    }
    s.present();
    arch::halt_forever()
}
