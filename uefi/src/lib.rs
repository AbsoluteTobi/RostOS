//! RostOS UEFI-Bootloader (wird zu \EFI\BOOT\BOOTX64.EFI)
//!
//! Ablauf:
//!  1. Grafikmodus ueber GOP waehlen (native Aufloesung bis 3840x2400)
//!  2. Speicher 1-46 MiB reservieren und \EFI\BOOT\ROSTOS.BIN von der
//!     EFI-Partition nach 1 MiB laden (der Loader enthaelt den Kernel nicht selbst,
//!     damit der Installer in RostOS Loader und Kernel getrennt schreiben kann)
//!  3. Speicherkarte von UEFI holen und ins E820-Format umwandeln
//!  4. UEFI-Dienste beenden (ExitBootServices)
//!  5. Eigener Stack, Sprung in den Kernel - derselbe Kernel wie beim BIOS-Start

#![no_std]

use core::arch::asm;
use core::ffi::c_void;

const KERNEL_ADDR: u64 = 0x10_0000; // 1 MiB
const RESERVE_END: u64 = 0x2E0_0000; // 46 MiB (Kernel + Grafikpuffer bis 3840x2400)
const MAX_MMAP: usize = 128;

type Status = usize;
const EFI_SUCCESS: Status = 0;

#[repr(C)]
struct Guid(u32, u16, u16, [u8; 8]);

const LOADED_IMAGE_GUID: Guid = Guid(0x5b1b_31a1, 0x9562, 0x11d2, [0x8e, 0x3f, 0x00, 0xa0, 0xc9, 0x69, 0x72, 0x3b]);
const SFS_GUID: Guid = Guid(0x964e_5b22, 0x6459, 0x11d2, [0x8e, 0x39, 0x00, 0xa0, 0xc9, 0x69, 0x72, 0x3b]);
const KERNEL_MAX: u64 = 0x70_0000; // 7 MiB (ab 8 MiB liegt der Bildpuffer)
const EDID_ACTIVE_GUID: Guid = Guid(0xbd8c_1056, 0x9f36, 0x44ec, [0x92, 0xa8, 0xa6, 0x33, 0x7f, 0x81, 0x79, 0x86]);
const EDID_DISCOVERED_GUID: Guid = Guid(0x1c0c_34f6, 0xd380, 0x41fa, [0xa0, 0x49, 0x8a, 0xd0, 0x6c, 0x1a, 0x66, 0xaa]);
const GOP_GUID: Guid = Guid(0x9042_a9de, 0x23dc, 0x4a38, [0x96, 0xfb, 0x7a, 0xde, 0xd0, 0x80, 0x51, 0x6a]);

#[repr(C)]
struct BootInfo {
    fb_addr: u32,
    pitch: u32,
    width: u32,
    height: u32,
    magic: u32,
    fb_hi: u32,
    mmap: u64,
    mmap_count: u32,
    flags: u32,
    kernel_base: u64, // 0 = Kernel liegt wirklich bei 1 MiB, sonst physische Basis des 16-MiB-Fensters
    rsdp: u64,        // ACPI-Tabellen
    paket: u64,       // RostOS-Paket (Linux-Bibliotheken und -Programme) im Speicher, 0 = keins
    paket_len: u64,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct E820 {
    base: u64,
    len: u64,
    kind: u32,
    acpi: u32,
}

#[repr(C)]
struct GopModeInfo {
    version: u32,
    hres: u32,
    vres: u32,
    format: u32, // 0 = RGBX, 1 = BGRX, 2 = Bitmaske, 3 = nur Blt
    masks: [u32; 4],
    stride: u32, // Pixel pro Zeile
}

#[repr(C)]
struct GopMode {
    max_mode: u32,
    mode: u32,
    info: *const GopModeInfo,
    info_size: usize,
    fb_base: u64,
    fb_size: usize,
}

#[repr(C)]
struct Gop {
    query_mode: extern "efiapi" fn(*mut Gop, u32, *mut usize, *mut *const GopModeInfo) -> Status,
    set_mode: extern "efiapi" fn(*mut Gop, u32) -> Status,
    blt: usize,
    mode: *const GopMode,
}

// Funktionszeiger aus einer UEFI-Tabelle lesen
unsafe fn fnptr(table: *const u8, off: usize) -> usize {
    *(table.add(off) as *const usize)
}

struct Efi {
    st: *const u8,
    bs: *const u8,
}

impl Efi {
    fn print(&self, s: &str) {
        unsafe {
            let con = *(self.st.add(64) as *const *mut c_void);
            let out: extern "efiapi" fn(*mut c_void, *const u16) -> Status = core::mem::transmute(fnptr(con as *const u8, 8));
            let mut buf = [0u16; 128];
            let mut n = 0;
            for c in s.chars() {
                if c == '\n' {
                    buf[n] = '\r' as u16;
                    n += 1;
                }
                buf[n] = if (c as u32) < 0x10000 { c as u16 } else { '?' as u16 };
                n += 1;
                if n >= 120 {
                    buf[n] = 0;
                    out(con, buf.as_ptr());
                    n = 0;
                }
            }
            buf[n] = 0;
            out(con, buf.as_ptr());
        }
    }

    fn halt(&self, msg: &str) -> ! {
        self.print("\nFEHLER: ");
        self.print(msg);
        self.print("\nRostOS kann nicht starten.\n");
        loop {
            unsafe { asm!("hlt") }
        }
    }

    /// AllocatePages(type, EfiLoaderData, pages, &addr)
    /// Protokoll eines Handles holen (HandleProtocol)
    fn protocol(&self, handle: *mut c_void, guid: &Guid) -> *const u8 {
        unsafe {
            let f: extern "efiapi" fn(*mut c_void, *const Guid, *mut *const u8) -> Status = core::mem::transmute(fnptr(self.bs, 152));
            let mut p: *const u8 = core::ptr::null();
            if f(handle, guid, &mut p) != EFI_SUCCESS { return core::ptr::null(); }
            p
        }
    }

    /// Datei vom Laufwerk lesen, von dem dieser Loader gestartet wurde.
    /// Liefert die Groesse in Bytes.
    fn load_file(&self, image: *mut c_void, path: &str, dst: u64, max: u64) -> u64 {
        unsafe {
            let li = self.protocol(image, &LOADED_IMAGE_GUID);
            if li.is_null() { self.halt("LoadedImage-Protokoll fehlt"); }
            let dev = *(li.add(24) as *const *mut c_void);
            let sfs = self.protocol(dev, &SFS_GUID);
            if sfs.is_null() { self.halt("Dateisystem der EFI-Partition nicht lesbar"); }
            let open_volume: extern "efiapi" fn(*const u8, *mut *const u8) -> Status = core::mem::transmute(fnptr(sfs, 8));
            let mut root: *const u8 = core::ptr::null();
            if open_volume(sfs, &mut root) != EFI_SUCCESS { self.halt("EFI-Partition kann nicht geoeffnet werden"); }
            let mut name = [0u16; 64];
            for (i, c) in path.chars().enumerate().take(63) { name[i] = c as u16; }
            type OpenFn = extern "efiapi" fn(*const u8, *mut *const u8, *const u16, u64, u64) -> Status;
            let open: OpenFn = core::mem::transmute(fnptr(root, 8));
            let mut file: *const u8 = core::ptr::null();
            if open(root, &mut file, name.as_ptr(), 1, 0) != EFI_SUCCESS {
                self.halt("\\EFI\\BOOT\\ROSTOS.BIN nicht gefunden");
            }
            // Groesse: ans Ende springen, Position lesen, zurueck an den Anfang
            let get_pos: extern "efiapi" fn(*const u8, *mut u64) -> Status = core::mem::transmute(fnptr(file, 48));
            let set_pos: extern "efiapi" fn(*const u8, u64) -> Status = core::mem::transmute(fnptr(file, 56));
            let mut size = 0u64;
            set_pos(file, u64::MAX);
            get_pos(file, &mut size);
            set_pos(file, 0);
            if size == 0 || size > max { self.halt("Kernel-Datei hat eine ungueltige Groesse"); }
            let read: extern "efiapi" fn(*const u8, *mut usize, *mut u8) -> Status = core::mem::transmute(fnptr(file, 32));
            let mut done = 0u64;
            while done < size {
                let mut n = (size - done) as usize;
                if read(file, &mut n, (dst + done) as *mut u8) != EFI_SUCCESS || n == 0 {
                    self.halt("Lesefehler beim Laden des Kernels");
                }
                done += n as u64;
            }
            let close: extern "efiapi" fn(*const u8) -> Status = core::mem::transmute(fnptr(file, 16));
            close(file);
            size
        }
    }

    /// Optionale Datei von der EFI-Partition in eigenen Speicher laden (z. B. das Paket)
    fn load_optional(&self, image: *mut c_void, path: &str, max: u64) -> Option<(u64, u64)> {
        unsafe {
            let li = self.protocol(image, &LOADED_IMAGE_GUID);
            if li.is_null() { return None; }
            let dev = *(li.add(24) as *const *mut c_void);
            let sfs = self.protocol(dev, &SFS_GUID);
            if sfs.is_null() { return None; }
            let open_volume: extern "efiapi" fn(*const u8, *mut *const u8) -> Status = core::mem::transmute(fnptr(sfs, 8));
            let mut root: *const u8 = core::ptr::null();
            if open_volume(sfs, &mut root) != EFI_SUCCESS { return None; }
            let mut name = [0u16; 64];
            for (i, c) in path.chars().enumerate().take(63) { name[i] = c as u16; }
            type OpenFn = extern "efiapi" fn(*const u8, *mut *const u8, *const u16, u64, u64) -> Status;
            let open: OpenFn = core::mem::transmute(fnptr(root, 8));
            let mut file: *const u8 = core::ptr::null();
            if open(root, &mut file, name.as_ptr(), 1, 0) != EFI_SUCCESS { return None; }
            let get_pos: extern "efiapi" fn(*const u8, *mut u64) -> Status = core::mem::transmute(fnptr(file, 48));
            let set_pos: extern "efiapi" fn(*const u8, u64) -> Status = core::mem::transmute(fnptr(file, 56));
            let close: extern "efiapi" fn(*const u8) -> Status = core::mem::transmute(fnptr(file, 16));
            let mut size = 0u64;
            set_pos(file, u64::MAX);
            get_pos(file, &mut size);
            set_pos(file, 0);
            if size == 0 || size > max { close(file); return None; }
            let dst = self.alloc_high(((size + 4095) / 4096) as usize, 2);
            let read: extern "efiapi" fn(*const u8, *mut usize, *mut u8) -> Status = core::mem::transmute(fnptr(file, 32));
            let mut done = 0u64;
            while done < size {
                let mut n = (size - done) as usize;
                if read(file, &mut n, (dst + done) as *mut u8) != EFI_SUCCESS || n == 0 { close(file); return None; }
                done += n as u64;
            }
            close(file);
            Some((dst, size))
        }
    }

    fn alloc_pages(&self, alloc_type: u32, pages: usize, addr: &mut u64) -> Status {
        self.alloc_pages_mem(alloc_type, 2, pages, addr)
    }

    fn alloc_pages_mem(&self, alloc_type: u32, mem: u32, pages: usize, addr: &mut u64) -> Status {
        unsafe {
            let f: extern "efiapi" fn(u32, u32, usize, *mut u64) -> Status = core::mem::transmute(fnptr(self.bs, 40));
            f(alloc_type, mem, pages, addr)
        }
    }

    /// Seiten unter 4 GiB, aber nicht im Kernel-Fenster 0-46 MiB
    fn alloc_high(&self, pages: usize, mem: u32) -> u64 {
        for _ in 0..8 {
            let mut a = 0xFFFF_FFFFu64;
            if self.alloc_pages_mem(1, mem, pages, &mut a) != EFI_SUCCESS {
                self.halt("Kein Speicher");
            }
            if a >= RESERVE_END { return a; }
        }
        self.halt("Kein Speicher oberhalb von 46 MiB");
    }
}

/// Grenze des Kernel-Bildpuffers (8-46 MiB): 38 MiB = bis 3840x2400 (4K)
const FB_MAX_BYTES: u64 = 38 * 1024 * 1024;
const MAX_W: u32 = 3840;
const MAX_H: u32 = 2400;

#[no_mangle]
pub extern "C" fn efi_main(image: *mut c_void, st: *const u8) -> Status {
    let bs = unsafe { *(st.add(96) as *const *const u8) };
    let efi = Efi { st, bs };
    unsafe {
        // Watchdog aus (sonst Neustart nach 5 Minuten)
        let wd: extern "efiapi" fn(usize, u64, usize, *const u16) -> Status = core::mem::transmute(fnptr(bs, 256));
        wd(0, 0, 0, core::ptr::null());
    }
    efi.print("RostOS UEFI-Loader\n");
    // ACPI-Tabellen in der UEFI-Konfigurationstabelle suchen (2.0 bevorzugt, sonst 1.0)
    let mut rsdp = 0u64;
    unsafe {
        let n = *(st.add(104) as *const usize);
        let tab = *(st.add(112) as *const *const u8);
        const ACPI20: [u8; 16] = [0x71, 0xe8, 0x68, 0x88, 0xf1, 0xe4, 0xd3, 0x11, 0xbc, 0x22, 0x00, 0x80, 0xc7, 0x3c, 0x88, 0x81];
        const ACPI10: [u8; 16] = [0x30, 0x2d, 0x9d, 0xeb, 0x88, 0x2d, 0xd3, 0x11, 0x9a, 0x16, 0x00, 0x90, 0x27, 0x3f, 0xc1, 0x4d];
        for i in 0..n {
            let e = tab.add(i * 24);
            let guid = core::slice::from_raw_parts(e, 16);
            let ptr = *(e.add(16) as *const u64);
            if guid == ACPI20 { rsdp = ptr; break; }
            if guid == ACPI10 && rsdp == 0 { rsdp = ptr; }
        }
    }

    // ---------------------------------------------------------- 1. Grafik
    let mut gop: *mut Gop = core::ptr::null_mut();
    unsafe {
        let locate: extern "efiapi" fn(*const Guid, *const c_void, *mut *mut Gop) -> Status = core::mem::transmute(fnptr(bs, 320));
        if locate(&GOP_GUID, core::ptr::null(), &mut gop) != EFI_SUCCESS || gop.is_null() {
            efi.halt("Keine Grafikausgabe (GOP) gefunden");
        }
        let max = (*(*gop).mode).max_mode;
        // Alle brauchbaren Modi sammeln (Breite, Hoehe, Modus, passt in den Puffer)
        let mut modes: [(u32, u32, u32, bool); 64] = [(0, 0, 0, false); 64];
        let mut n = 0usize;
        for i in 0..max {
            let mut size = 0usize;
            let mut info: *const GopModeInfo = core::ptr::null();
            if ((*gop).query_mode)(gop, i, &mut size, &mut info) != EFI_SUCCESS { continue; }
            let inf = &*info;
            if inf.format > 1 || inf.hres < 640 || inf.vres < 480 { continue; }
            let fits = inf.hres <= MAX_W && inf.vres <= MAX_H
                && (inf.stride as u64) * (inf.vres as u64) * 4 <= FB_MAX_BYTES;
            if n < modes.len() { modes[n] = (inf.hres, inf.vres, i, fits); n += 1; }
        }
        let modes = &modes[..n];
        // Native Aufloesung des Bildschirms aus seinem EDID (falls die Firmware es anbietet)
        let mut native: Option<(u32, u32)> = None;
        for g in [&EDID_ACTIVE_GUID, &EDID_DISCOVERED_GUID] {
            let mut p: *const u8 = core::ptr::null();
            if locate(g as *const Guid, core::ptr::null(), &mut p as *mut *const u8 as *mut *mut Gop) == EFI_SUCCESS && !p.is_null() {
                let size = *(p as *const u32);
                let e = *(p.add(8) as *const *const u8);
                if size >= 128 && !e.is_null() && *e.add(1) == 0xFF {
                    let w = *e.add(56) as u32 | ((*e.add(58) as u32 & 0xF0) << 4);
                    let h = *e.add(59) as u32 | ((*e.add(61) as u32 & 0xF0) << 4);
                    if w >= 640 && h >= 480 { native = Some((w, h)); break; }
                }
            }
        }
        let cur = (*(*gop).mode).mode;
        let cur_m = modes.iter().find(|m| m.2 == cur).copied();
        let mut best: Option<(u32, u32, u32)> = None; // (Rang, Pixel, Modus)
        if let Some((nw, nh)) = native {
            if let Some(m) = modes.iter().find(|m| m.3 && m.0 == nw && m.1 == nh) {
                best = Some((0, 0, m.2)); // native Aufloesung: scharfstes Bild
            } else if let Some(m) = modes.iter().find(|m| m.3 && m.0 * 2 == nw && m.1 * 2 == nh) {
                best = Some((0, 0, m.2)); // z. B. 8K-Bildschirm -> 4K, genau halbiert
            }
        }
        if best.is_none() {
            // Ohne EDID: den Modus der Firmware behalten (meist schon der native),
            // sonst den groessten bis Full HD (das kann fast jeder Bildschirm)
            if let Some(m) = cur_m.filter(|m| m.3 && m.0 >= 1024 && m.1 >= 768) { best = Some((0, 0, m.2)); }
        }
        if best.is_none() {
            for m in modes.iter().filter(|m| m.3 && m.0 <= 1920 && m.1 <= 1080) {
                let pixels = m.0 * m.1;
                if best.map_or(true, |(_, p, _)| pixels > p) { best = Some((0, pixels, m.2)); }
            }
        }
        match best {
            Some((_, _, m)) => {
                if ((*gop).set_mode)(gop, m) != EFI_SUCCESS {
                    efi.print("Hinweis: Grafikmodus konnte nicht gesetzt werden, nutze aktuellen.\n");
                }
            }
            None => efi.print("Hinweis: kein bevorzugter Grafikmodus, nutze aktuellen.\n"),
        }
    }
    let (fb, pitch, w, h, format) = unsafe {
        let m = &*(*gop).mode;
        let inf = &*m.info;
        (m.fb_base, inf.stride * 4, inf.hres, inf.vres, inf.format)
    };
    if format > 1 {
        efi.halt("Grafikmodus hat kein unterstuetztes Pixelformat");
    }

    // ---------------------------------------------------------- 2. Kernel laden
    // Wunsch: Kernel wirklich bei 1 MiB. Ist das belegt, laden wir ihn woanders hin
    // und blenden ihn per Paging bei 1 MiB ein.
    let mut kernel_base = 0u64;
    let mut addr = KERNEL_ADDR;
    let pages = ((RESERVE_END - KERNEL_ADDR) / 4096) as usize;
    if efi.alloc_pages(2, pages, &mut addr) != EFI_SUCCESS {
        let raw = efi.alloc_high((RESERVE_END / 4096) as usize + 512, 2);
        kernel_base = (raw + 0x1F_FFFF) & !0x1F_FFFF; // auf 2 MiB ausrichten
        efi.print("Bereich 1-46 MiB belegt: Kernel wird per Paging eingeblendet.\n");
    }
    let dst = if kernel_base == 0 { KERNEL_ADDR } else { kernel_base + KERNEL_ADDR };
    efi.load_file(image, "\\EFI\\BOOT\\ROSTOS.BIN", dst, KERNEL_MAX);
    // Optional: Paket mit Linux-Bibliotheken und -Programmen (bis 512 MiB)
    let (paket, paket_len) = efi.load_optional(image, "\\EFI\\BOOT\\PAKET.BIN", 512 << 20).unwrap_or((0, 0));
    if paket != 0 { efi.print("Paket geladen.\n"); }
    let stack = efi.alloc_high(16, 2);
    let info_page = efi.alloc_high(2, 2);
    let bi = info_page as *mut BootInfo;
    let mmap_out = (info_page + 256) as *mut E820;

    // Eigene Seitentabellen: 0-4 GiB 1:1, plus Kernel-Fenster und Grafikspeicher
    let pool = efi.alloc_high(16, 2);
    unsafe { core::ptr::write_bytes(pool as *mut u8, 0, 16 * 4096); }
    let mut next = 1u64;
    let pml4 = pool;
    let mut map2m = |virt: u64, phys: u64| unsafe {
        let mut table = pml4;
        for shift in [39u64, 30] {
            let e = (table as *mut u64).add(((virt >> shift) & 511) as usize);
            if *e & 1 == 0 {
                *e = (pool + next * 4096) | 3;
                next += 1;
            }
            table = *e & 0x000F_FFFF_FFFF_F000;
        }
        *(table as *mut u64).add(((virt >> 21) & 511) as usize) = phys | 0x83;
    };
    let mut a = 0u64;
    while a < 0x1_0000_0000 {
        map2m(a, a);
        a += 0x20_0000;
    }
    let mut f = fb & !0x1F_FFFF;
    while f < fb + pitch as u64 * h as u64 {
        if f >= 0x1_0000_0000 { map2m(f, f); }
        f += 0x20_0000;
    }
    if kernel_base != 0 {
        let mut v = 0u64;
        while v < RESERVE_END {
            map2m(v, kernel_base + v);
            v += 0x20_0000;
        }
    }
    // Trampolin: CR3 laden, Stack setzen, Kernel aufrufen (liegt ausserhalb des Fensters)
    let tramp = efi.alloc_high(1, 1);
    unsafe {
        let code: [u8; 18] = [
            0x0F, 0x22, 0xDF, // mov cr3, rdi
            0x48, 0x89, 0xF4, // mov rsp, rsi
            0x48, 0x89, 0xD7, // mov rdi, rdx
            0x31, 0xED,       // xor ebp, ebp
            0xFF, 0xD1,       // call rcx
            0xF4,             // hlt
            0xEB, 0xFD,       // jmp hlt
            0x90, 0x90,
        ];
        core::ptr::copy_nonoverlapping(code.as_ptr(), tramp as *mut u8, code.len());
    }
    efi.print("Kernel geladen, starte RostOS ...\n");

    // ---------------------------------------------------------- 3+4. Speicherkarte, UEFI beenden
    let get_map: extern "efiapi" fn(*mut usize, *mut u8, *mut usize, *mut usize, *mut u32) -> Status =
        unsafe { core::mem::transmute(fnptr(bs, 56)) };
    let exit_bs: extern "efiapi" fn(*mut c_void, usize) -> Status = unsafe { core::mem::transmute(fnptr(bs, 232)) };
    let map_pages = 16; // 64 KiB fuer die UEFI-Speicherkarte
    let map_buf = efi.alloc_high(map_pages, 2);
    let mut map_size;
    let mut key = 0usize;
    let mut desc_size = 0usize;
    let mut desc_ver = 0u32;
    let mut tries = 0;
    loop {
        map_size = map_pages * 4096;
        if get_map(&mut map_size, map_buf as *mut u8, &mut key, &mut desc_size, &mut desc_ver) != EFI_SUCCESS {
            efi.halt("Speicherkarte nicht lesbar");
        }
        if exit_bs(image, key) == EFI_SUCCESS { break; }
        tries += 1;
        if tries > 5 { efi.halt("ExitBootServices fehlgeschlagen"); }
    }
    // Ab hier keine UEFI-Dienste mehr!
    unsafe { asm!("cli", options(nomem, nostack)) };

    // UEFI-Typen -> E820 (1 = nutzbar, 2 = reserviert), benachbarte zusammenfassen
    let mut n = 0usize;
    let count = map_size / desc_size;
    for i in 0..count {
        unsafe {
            let d = (map_buf + (i * desc_size) as u64) as *const u8;
            let ty = *(d as *const u32);
            let base = *(d.add(8) as *const u64);
            let len = *(d.add(24) as *const u64) * 4096;
            // nutzbar: Loader-Code (1), Boot-Services (3, 4), frei (7)
            let kind = if matches!(ty, 1 | 3 | 4 | 7) { 1 } else { 2 };
            if n > 0 {
                let last = &mut *mmap_out.add(n - 1);
                if last.kind == kind && last.base + last.len == base {
                    last.len += len;
                    continue;
                }
            }
            if n < MAX_MMAP {
                *mmap_out.add(n) = E820 { base, len, kind, acpi: 1 };
                n += 1;
            }
        }
    }

    unsafe {
        *bi = BootInfo {
            fb_addr: fb as u32,
            pitch,
            width: w,
            height: h,
            magic: u32::from_le_bytes(*b"ROST"),
            fb_hi: (fb >> 32) as u32,
            mmap: mmap_out as u64,
            mmap_count: n as u32,
            flags: (if format == 0 { 1 } else { 0 }) | 2,
            kernel_base,
            paket,
            paket_len,
            rsdp,
        };
        // ---------------------------------------------------------- 5. Sprung in den Kernel
        let top = (stack + 16 * 4096) & !0xF;
        let jump: extern "sysv64" fn(u64, u64, u64, u64) -> ! = core::mem::transmute(tramp);
        jump(pml4, top, bi as u64, KERNEL_ADDR);
    }
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    loop {
        unsafe { asm!("hlt") }
    }
}

// Speicherfunktionen, die der Compiler erwartet
#[no_mangle]
pub unsafe extern "C" fn memcpy(d: *mut u8, s: *const u8, n: usize) -> *mut u8 {
    asm!("rep movsb", inout("rcx") n => _, inout("rdi") d => _, inout("rsi") s => _, options(nostack, preserves_flags));
    d
}
#[no_mangle]
pub unsafe extern "C" fn memset(d: *mut u8, c: i32, n: usize) -> *mut u8 {
    asm!("rep stosb", inout("rcx") n => _, inout("rdi") d => _, in("al") c as u8, options(nostack, preserves_flags));
    d
}
#[no_mangle]
pub unsafe extern "C" fn memmove(d: *mut u8, s: *const u8, n: usize) -> *mut u8 {
    if (d as usize) <= (s as usize) || (d as usize) >= (s as usize) + n {
        memcpy(d, s, n)
    } else {
        let mut i = n;
        while i > 0 {
            i -= 1;
            core::ptr::write_volatile(d.add(i), core::ptr::read_volatile(s.add(i)));
        }
        d
    }
}
#[no_mangle]
pub unsafe extern "C" fn memcmp(a: *const u8, b: *const u8, n: usize) -> i32 {
    for i in 0..n {
        let (x, y) = (core::ptr::read_volatile(a.add(i)), core::ptr::read_volatile(b.add(i)));
        if x != y { return x as i32 - y as i32; }
    }
    0
}
#[no_mangle]
pub unsafe extern "C" fn bcmp(a: *const u8, b: *const u8, n: usize) -> i32 {
    memcmp(a, b, n)
}
#[no_mangle]
pub extern "C" fn _Unwind_Resume() -> ! {
    loop {}
}
