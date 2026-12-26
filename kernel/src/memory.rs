//! Speicherverwaltung von RostOS
//!
//! 1. Speicherkarte vom BIOS (E820) auswerten
//! 2. Buddy-Allocator fuer physische Seiten: Bloecke von 4 KiB bis 16 MiB,
//!    freie Nachbarn ("Buddies") werden automatisch wieder zusammengefuegt.
//! 3. Eigene Seitentabellen: der gesamte RAM ist 1:1 abgebildet ("Direct Map").
//! 4. Slab-Allocator fuer kleine Kernel-Objekte (16 B bis 1 KiB).
//!    Groessere Objekte kommen direkt vom Buddy-Allocator.
//!    -> Kein fester Heap mehr: RAM wird nur belegt, solange er gebraucht wird.
//! 5. Task-Stacks mit Demand Paging: jeder Task bekommt 2 MiB virtuellen Stack,
//!    aber echte Seiten erst beim ersten Zugriff. Die unterste Seite ist eine
//!    Schutzseite -> ein Stack-Ueberlauf wird erkannt statt Speicher zu zerstoeren.

use crate::sync::SpinLock;
use core::alloc::{GlobalAlloc, Layout};
use core::ptr::{addr_of, addr_of_mut, null_mut};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};

pub const PAGE: u64 = 4096;
const MIB: u64 = 1024 * 1024;
const GIB: u64 = 1024 * MIB;
const ALLOC_START: u64 = LOW_WINDOW; // darunter: Kernel (1-8 MiB), Grafikpuffer (8-46 MiB)
/// Kernel-Fenster: Kernel (1-8 MiB) + Bildpuffer (8-46 MiB, bis 3840x2400)
pub const LOW_WINDOW: u64 = 46 * MIB;
pub const SYSTEM_RESERVED: u64 = ALLOC_START;
pub const MAX_ORDER: usize = 18; // 2^18 Seiten = 1 GiB (grosse Dateien, z. B. LLVM fuer OpenGL)

const PRESENT: u64 = 1;
const WRITABLE: u64 = 2;
const HUGE: u64 = 0x80;
const ADDR_MASK: u64 = 0x000F_FFFF_FFFF_F000;

fn entries() -> &'static [crate::MemRegion] {
    crate::memory_map()
}

fn align_up(x: u64, a: u64) -> u64 { (x + a - 1) & !(a - 1) }
fn align_down(x: u64, a: u64) -> u64 { x & !(a - 1) }

#[inline]
fn invlpg(addr: u64) {
    unsafe { core::arch::asm!("invlpg [{}]", in(reg) addr, options(nostack, preserves_flags)) };
}

// =============================================================== Buddy-Allocator

struct Buddy {
    meta: *mut u8,              // pro Seite: Ordnung, wenn Kopf eines freien Blocks, sonst 0xFF
    n: u64,                     // Anzahl Seiten bis RAM-Ende
    heads: [u64; MAX_ORDER + 1], // Freilisten (physische Adresse, 0 = leer)
    counts: [u64; MAX_ORDER + 1],
    free: u64,                  // freie Seiten
    total: u64,                 // verwaltete Seiten
}

static mut BUDDY: Buddy = Buddy {
    meta: null_mut(), n: 0, heads: [0; MAX_ORDER + 1], counts: [0; MAX_ORDER + 1], free: 0, total: 0,
};

unsafe fn bd() -> &'static mut Buddy { &mut *addr_of_mut!(BUDDY) }

// Sperren fuer mehrere CPU-Kerne
static BUDDY_LOCK: SpinLock = SpinLock::new();
static SLAB_LOCK: SpinLock = SpinLock::new();
static STACK_LOCK: SpinLock = SpinLock::new();
static PAGING_LOCK: SpinLock = SpinLock::new();
/// Wird bei jeder Stack-Freigabe erhoeht; Kerne leeren dann beim Taskwechsel ihren TLB
pub static TLB_GEN: AtomicU64 = AtomicU64::new(0);

/// Freier Block: die ersten 16 Bytes speichern next/prev der Freiliste
unsafe fn node(p: u64) -> &'static mut [u64; 2] { &mut *(p as *mut [u64; 2]) }

unsafe fn push(f: u64, o: usize) {
    let b = bd();
    let p = f * PAGE;
    let n = node(p);
    n[0] = b.heads[o];
    n[1] = 0;
    if b.heads[o] != 0 { node(b.heads[o])[1] = p; }
    b.heads[o] = p;
    *b.meta.add(f as usize) = o as u8;
    b.counts[o] += 1;
    b.free += 1 << o;
}

unsafe fn remove(f: u64, o: usize) {
    let b = bd();
    let p = f * PAGE;
    let [next, prev] = *node(p);
    if prev != 0 { node(prev)[0] = next; } else { b.heads[o] = next; }
    if next != 0 { node(next)[1] = prev; }
    *b.meta.add(f as usize) = 0xFF;
    b.counts[o] -= 1;
    b.free -= 1 << o;
}

/// 2^order zusammenhaengende Seiten holen
pub fn alloc_pages(order: usize) -> Option<u64> {
    if order > MAX_ORDER { return None; }
    let _g = BUDDY_LOCK.lock();
    unsafe {
        let b = bd();
        let mut result = None;
        for o in order..=MAX_ORDER {
            if b.heads[o] != 0 {
                let f = b.heads[o] / PAGE;
                remove(f, o);
                // Rest aufteilen und zurueck in die Freilisten
                let mut o = o;
                while o > order {
                    o -= 1;
                    push(f + (1 << o), o);
                }
                result = Some(f * PAGE);
                break;
            }
        }
        result
    }
}

/// Block zurueckgeben; freie Buddies werden zusammengefuegt
pub fn free_pages(phys: u64, order: usize) {
    let _g = BUDDY_LOCK.lock();
    unsafe {
        let b = bd();
        let mut f = phys / PAGE;
        let mut o = order;
        while o < MAX_ORDER {
            let buddy = f ^ (1 << o);
            if buddy >= b.n || *b.meta.add(buddy as usize) != o as u8 { break; }
            remove(buddy, o);
            f = f.min(buddy);
            o += 1;
        }
        push(f, o);
    }
}

unsafe fn add_region(start: u64, end: u64) {
    let f = align_up(start, PAGE) / PAGE;
    let e = align_down(end, PAGE) / PAGE;
    if f < e { bd().total += e - f; }
    free_range(f, e);
}

/// Seiten [f, e) in moeglichst grossen, ausgerichteten Bloecken freigeben
fn free_range(mut f: u64, e: u64) {
    while f < e {
        let mut o = MAX_ORDER;
        while o > 0 && (f & ((1 << o) - 1) != 0 || f + (1 << o) > e) { o -= 1; }
        free_pages(f * PAGE, o);
        f += 1 << o;
    }
}

/// Genau n zusammenhaengende Seiten: der ungenutzte Rest des Buddy-Blocks geht sofort
/// zurueck (sonst wuerde z. B. eine 143-MiB-Datei 256 MiB belegen)
fn alloc_exact(n: u64) -> Option<u64> {
    let o = order_for((n * PAGE) as usize);
    let p = alloc_pages(o)?;
    free_range(p / PAGE + n, p / PAGE + (1 << o));
    Some(p)
}

// =============================================================== Notvorrat
//
// Der Kernel darf nie ohne Speicher dastehen, nur weil ein Programm alles belegt hat (eine
// fehlgeschlagene Anforderung im Kernel haelt den Rechner an). Darum liegen einige grosse,
// zusammenhaengende Bloecke beiseite. Sie werden erst angebrochen, wenn sonst nichts mehr da ist,
// und wieder aufgefuellt, sobald genug frei ist.

const VAULT_ORDER: usize = 12; // 16 MiB
const VAULT_MAX: usize = 16;
static VAULT_LOCK: SpinLock = SpinLock::new();
static mut VAULT: [u64; VAULT_MAX] = [0; VAULT_MAX];
static VAULT_N: AtomicU64 = AtomicU64::new(0);
/// Groesse der letzten Anforderung, die nicht erfuellt werden konnte (fuer die Absturzmeldung)
pub static FAILED: AtomicU64 = AtomicU64::new(0);

/// Einen Block an die normale Verwaltung geben. false = Vorrat leer
fn vault_open() -> bool {
    let b = {
        let _g = VAULT_LOCK.lock();
        let n = VAULT_N.load(Ordering::Relaxed) as usize;
        if n == 0 { return false; }
        VAULT_N.store(n as u64 - 1, Ordering::Relaxed);
        unsafe { (*addr_of!(VAULT))[n - 1] }
    };
    free_pages(b, VAULT_ORDER);
    true
}

/// Vorrat auffuellen (1/32 des Speichers, 32 bis 256 MiB), solange danach noch genug frei ist
pub fn vault_fill() {
    if VAULT_LOCK.held_by_me() { return; }
    let want = unsafe { ((USABLE / 32) >> (12 + VAULT_ORDER)).clamp(2, VAULT_MAX as u64) };
    while VAULT_N.load(Ordering::Relaxed) < want {
        if unsafe { (*addr_of!(BUDDY)).free } as u64 <= 4 << VAULT_ORDER { return; }
        let Some(b) = alloc_pages(VAULT_ORDER) else { return };
        let _g = VAULT_LOCK.lock();
        let n = VAULT_N.load(Ordering::Relaxed) as usize;
        if n >= VAULT_MAX { drop(_g); free_pages(b, VAULT_ORDER); return; }
        unsafe { (*addr_of_mut!(VAULT))[n] = b; }
        VAULT_N.store(n as u64 + 1, Ordering::Relaxed);
    }
}

// =============================================================== Statistik

pub static PAGE_TABLES: AtomicU64 = AtomicU64::new(0);
pub static SLAB_PAGES: AtomicU64 = AtomicU64::new(0);
pub static LARGE_PAGES: AtomicU64 = AtomicU64::new(0);
pub static STACK_PAGES_TOTAL: AtomicU64 = AtomicU64::new(0);
pub static SLAB_BYTES_USED: AtomicU64 = AtomicU64::new(0);
pub static LARGE_BYTES_USED: AtomicU64 = AtomicU64::new(0);
pub static ALLOCS: AtomicU64 = AtomicU64::new(0);

static mut USABLE: u64 = 0;
static mut RAM_TOP: u64 = 0;
static mut REGIONS: u32 = 0;
static mut META_BYTES: u64 = 0;
static mut MAPPED_TOP: u64 = 4 * GIB;
static mut PML4: u64 = 0;

pub struct Stats {
    pub usable_bytes: u64,
    pub ram_top: u64,
    pub regions: u32,
    pub frames_total: u64,
    pub frames_free: u64,
    pub mapped_top: u64,
    pub page_tables: u64,
    pub meta_bytes: u64,
    pub slab_pages: u64,
    pub large_pages: u64,
    pub stack_pages: u64,
    pub free_blocks: [u64; MAX_ORDER + 1],
}

pub fn stats() -> Stats {
    let _g = BUDDY_LOCK.lock();
    unsafe {
        let b = &*addr_of!(BUDDY);
        Stats {
            usable_bytes: USABLE,
            ram_top: RAM_TOP,
            regions: REGIONS,
            // der Notvorrat zaehlt nicht als belegt
            frames_total: b.total - (VAULT_N.load(Ordering::Relaxed) << VAULT_ORDER),
            frames_free: b.free,
            mapped_top: MAPPED_TOP,
            page_tables: PAGE_TABLES.load(Ordering::Relaxed),
            meta_bytes: META_BYTES,
            slab_pages: SLAB_PAGES.load(Ordering::Relaxed),
            large_pages: LARGE_PAGES.load(Ordering::Relaxed),
            stack_pages: STACK_PAGES_TOTAL.load(Ordering::Relaxed),
            free_blocks: b.counts,
        }
    }
}

/// Tatsaechlich genutzte Bytes in Kernel-Objekten
pub fn heap_used() -> usize {
    (SLAB_BYTES_USED.load(Ordering::Relaxed) + LARGE_BYTES_USED.load(Ordering::Relaxed)) as usize
}

// =============================================================== Initialisierung

/// RAM erkennen, Buddy-Allocator mit dem Speicher unter 4 GiB fuellen
pub unsafe fn init_frames() -> Result<(), &'static str> {
    let mut top = 0u64;
    let mut usable = 0u64;
    for e in entries() {
        let (base, len, kind) = (e.base, e.len, e.kind);
        REGIONS += 1;
        if kind == 1 && len > 0 {
            top = top.max(base + len);
            usable += len;
        }
    }
    if usable == 0 {
        return Err("BIOS lieferte keine Speicherkarte (E820)");
    }
    let n = top / PAGE;
    let meta_bytes = align_up(n, PAGE);
    let mut meta = 0u64;
    for e in entries() {
        let (base, len, kind) = (e.base, e.len, e.kind);
        if kind != 1 { continue; }
        let s = align_up(base.max(ALLOC_START), PAGE);
        let end = (base + len).min(4 * GIB);
        if end > s && end - s >= meta_bytes { meta = s; break; }
    }
    if meta == 0 {
        return Err("Zu wenig RAM (mind. 64 MiB noetig)");
    }
    let b = bd();
    b.meta = meta as *mut u8;
    b.n = n;
    crate::mem::memset(b.meta, 0xFF, meta_bytes as usize);
    USABLE = usable;
    RAM_TOP = top;
    META_BYTES = meta_bytes;

    // Nutzbare Bereiche unter 4 GiB eintragen (ohne die Metadaten selbst)
    for e in entries() {
        let (base, len, kind) = (e.base, e.len, e.kind);
        if kind != 1 { continue; }
        let s = base.max(ALLOC_START);
        let end = (base + len).min(4 * GIB);
        if end <= s { continue; }
        if meta < end && meta + meta_bytes > s {
            if meta > s { add_region_excl(s, meta); }
            if meta + meta_bytes < end { add_region_excl(meta + meta_bytes, end); }
        } else {
            add_region_excl(s, end);
        }
    }
    Ok(())
}

/// Bereich eintragen, aber das vom Loader geladene Paket aussparen
unsafe fn add_region_excl(s: u64, e: u64) {
    let bi = crate::boot_info();
    let (ps, pe) = (bi.paket & !(PAGE - 1), align_up(bi.paket + bi.paket_len, PAGE));
    if bi.paket == 0 || pe <= s || ps >= e { add_region(s, e); return; }
    if ps > s { add_region(s, ps); }
    if pe < e { add_region(pe, e); }
}

unsafe fn new_table() -> u64 {
    let f = alloc_pages(0).expect("kein Speicher fuer Seitentabelle");
    crate::mem::memset(f as *mut u8, 0, PAGE as usize);
    PAGE_TABLES.fetch_add(1, Ordering::Relaxed);
    f
}

unsafe fn next_level(table: u64, idx: u64) -> u64 {
    let e = (table as *mut u64).add(idx as usize);
    if *e & PRESENT == 0 {
        *e = new_table() | PRESENT | WRITABLE;
    }
    *e & ADDR_MASK
}

unsafe fn map_2m(pml4: u64, virt: u64, phys: u64) {
    let pdpt = next_level(pml4, (virt >> 39) & 511);
    let pd = next_level(pdpt, (virt >> 30) & 511);
    // Daten sind auch fuer den Kernel nie ausfuehrbar; sein eigener Code bekommt eigene Seiten (protect_kernel)
    *(pd as *mut u64).add(((virt >> 21) & 511) as usize) = phys | PRESENT | WRITABLE | HUGE | nx();
}

fn nx() -> u64 { if NX_ON.load(Ordering::Relaxed) { NX_BIT } else { 0 } }

/// Eintrag der 4-KiB-Seite im Kernel-Bereich; eine 2-MiB-Seite wird dafuer aufgeteilt
unsafe fn kernel_pte(pml4: u64, virt: u64) -> *mut u64 {
    let pdpt = next_level(pml4, (virt >> 39) & 511);
    let pd = next_level(pdpt, (virt >> 30) & 511);
    let e = (pd as *mut u64).add(((virt >> 21) & 511) as usize);
    if *e & HUGE != 0 {
        let old = *e;
        let pt = new_table() as *mut u64;
        for i in 0..512u64 { *pt.add(i as usize) = (old & !HUGE) + i * PAGE; }
        *e = pt as u64 | PRESENT | WRITABLE;
    }
    ((*e & ADDR_MASK) as *mut u64).add(((virt >> 12) & 511) as usize)
}

extern "C" {
    static __rodata_start: u8;
    static __data_start: u8;
}

/// Kernel gegen sich selbst schuetzen (vor dem Einschalten der Tabellen aufrufen):
/// Code nur lesen + ausfuehren, Konstanten und IDT nur lesen, alles andere nie ausfuehren.
/// Das gilt auch fuer die zweite Einblendung desselben Speichers. Seite 0 fehlt: Zugriffe
/// ueber einen Nullzeiger fallen sofort auf.
unsafe fn protect_kernel(pml4: u64, kernel_base: u64) {
    const TEXT: u64 = 0x10_0000;
    let (ro, data) = (addr_of!(__rodata_start) as u64, addr_of!(__data_start) as u64);
    let idt = crate::idt::table_addr();
    // wo derselbe Speicher noch einmal zu sehen ist
    let alias = if kernel_base == 0 { LOW_ALIAS } else { kernel_base };
    let mut v = TEXT;
    while v < data {
        let e = kernel_pte(pml4, v);
        *e &= !WRITABLE;
        if v < ro { *e &= !NX_BIT; }
        *kernel_pte(pml4, alias + v) &= !WRITABLE;
        v += PAGE;
    }
    *kernel_pte(pml4, idt) &= !WRITABLE;
    *kernel_pte(pml4, alias + idt) &= !WRITABLE;
    *kernel_pte(pml4, 0) = 0;
}

/// Startseite der weiteren Kerne (unter 1 MiB) kurz ausfuehrbar machen
pub fn low_page_exec(va: u64, on: bool) {
    if va >= MIB { return; }
    let _g = PAGING_LOCK.lock();
    unsafe {
        let e = kernel_pte(PML4, va);
        if on { *e &= !NX_BIT; } else { *e |= nx(); }
    }
    invlpg(va);
}

/// PAT-Eintrag 1 auf Write-Combining stellen (auf JEDEM Kern gleich aufrufen).
/// Standard ist WB, WT, UC-, UC; wir machen aus WT (Index 1) WC.
/// Seiten mit PWT=1, PCD=0 werden dann write-combined geschrieben.
pub unsafe fn init_pat() {
    // CPUID.1:EDX Bit 16 = PAT vorhanden
    let edx: u32;
    core::arch::asm!("push rbx", "cpuid", "pop rbx", inout("eax") 1u32 => _, out("ecx") _, out("edx") edx, options(nostack));
    if edx & (1 << 16) == 0 { return; }
    let (lo, hi): (u32, u32);
    core::arch::asm!("rdmsr", in("ecx") 0x277u32, out("eax") lo, out("edx") hi, options(nostack));
    let lo = (lo & !0xFF00) | (0x01 << 8);
    core::arch::asm!("wbinvd", "wrmsr", in("ecx") 0x277u32, in("eax") lo, in("edx") hi, options(nostack));
    PAT_WC.store(true, Ordering::Relaxed);
}

pub static PAT_WC: AtomicBool = AtomicBool::new(false);
const PWT: u64 = 1 << 3;

/// Eigene Seitentabellen bauen und aktivieren, dann RAM ueber 4 GiB freigeben
pub unsafe fn init_paging() {
    let map_top = (4 * GIB).max(align_up(RAM_TOP, 2 * MIB));
    let pml4 = new_table();
    let mut a = 0;
    while a < map_top {
        map_2m(pml4, a, a);
        a += 2 * MIB;
    }
    let bi = crate::boot_info();
    // Wurde der Kernel vom UEFI-Loader woanders hingeladen, die ersten 46 MiB dorthin abbilden
    if bi.kernel_base != 0 {
        let mut v = 0;
        while v < LOW_WINDOW {
            map_2m(pml4, v, bi.kernel_base + v);
            v += 2 * MIB;
        }
    }
    // Echter physischer Speicher 0-46 MiB zusaetzlich bei LOW_ALIAS
    let mut v = 0;
    while v < LOW_WINDOW {
        map_2m(pml4, LOW_ALIAS + v, v);
        v += 2 * MIB;
    }
    // Grafikspeicher kann oberhalb liegen (z. B. bei UEFI ueber 4 GiB)
    let fb = bi.fb();
    let fb_end = fb + bi.pitch as u64 * bi.height as u64;
    if fb_end > map_top {
        let mut a = align_down(fb, 2 * MIB);
        while a < fb_end {
            map_2m(pml4, a, a);
            a += 2 * MIB;
        }
    }
    // Grafikspeicher write-combined: ganze Zeilen werden gebuendelt uebertragen
    // statt Pixel fuer Pixel (auf echter Hardware 10-50x schnellerer Bildaufbau)
    init_pat();
    if PAT_WC.load(Ordering::Relaxed) {
        let mut a = align_down(fb, 2 * MIB);
        while a < fb_end {
            let pdpt = next_level(pml4, (a >> 39) & 511);
            let pd = next_level(pdpt, (a >> 30) & 511);
            *(pd as *mut u64).add(((a >> 21) & 511) as usize) |= PWT;
            a += 2 * MIB;
        }
    }
    protect_kernel(pml4, bi.kernel_base);
    core::arch::asm!("mov cr3, {}", "wbinvd", in(reg) pml4, options(nostack));
    // Schreibschutz gilt auch fuer den Kernel (WP)
    core::arch::asm!("mov {t}, cr0", "or {t}, 0x10000", "mov cr0, {t}", t = out(reg) _, options(nostack));
    PML4 = pml4;
    MAPPED_TOP = map_top;
    for e in entries() {
        let (base, len, kind) = (e.base, e.len, e.kind);
        if kind != 1 || base + len <= 4 * GIB { continue; }
        add_region(base.max(4 * GIB), base + len);
    }
    refill_reserve();
}

// ------------------------------------------------------------- Adressraeume fuer Programme
//
// Jedes Programm bekommt eine eigene PML4. Alle Kernel-Eintraege werden
// uebernommen (ohne User-Bit, also aus Ring 3 unerreichbar); nur Eintrag 32
// (ab USER_BASE, 512 GiB Platz) gehoert dem Programm allein.

pub const USER_BASE: u64 = 0x0000_1000_0000_0000;
pub const USER_SIZE: u64 = 1 << 36; // 64 GiB Adressraum pro Programm (Seiten erst bei Bedarf)
const USER_PML4_IDX: usize = 32;
const USER_BIT: u64 = 1 << 2;

pub fn kernel_pml4() -> u64 {
    unsafe { PML4 }
}

/// Notvorrat (32 MiB) fuer den Kernel: Programme bekommen ihn nie. Geht der Speicher aus, endet das
/// Programm, das zu viel will, und nicht RostOS.
const KERNEL_KEEP: u64 = 8192;
fn user_zero_page() -> Option<u64> {
    if unsafe { (*addr_of!(BUDDY)).free } as u64 <= KERNEL_KEEP { return None; }
    zero_page()
}

// Zugriffsrechte einer Programmseite. Sie stehen zusaetzlich in freien Bits des Eintrags, damit sie
// auch fuer erst reservierte Seiten gelten: RO_BIT = nur lesen, NONE_BIT = gar kein Zugriff.
const RO_BIT: u64 = 1 << 52;
const NONE_BIT: u64 = 1 << 53;
const PROT_BITS: u64 = RO_BIT | NONE_BIT | NX_BIT;

/// Eintrag fuer eine eigene Seite mit den Rechten aus `prot` (Bits RO, NONE, NX)
fn private_pte(phys: u64, prot: u64) -> u64 {
    phys | PRESENT | (prot & PROT_BITS) | if prot & RO_BIT == 0 { WRITABLE } else { 0 } | if prot & NONE_BIT == 0 { USER_BIT } else { 0 }
}

/// mprotect: Rechte (1 lesen, 2 schreiben, 4 ausfuehren) fuer alle Seiten im Bereich setzen
pub fn set_user_prot(pml4: u64, va: u64, len: u64, prot: u64) {
    let nx_on = NX_ON.load(Ordering::Relaxed);
    let bits = if prot & 2 == 0 { RO_BIT } else { 0 } | if prot & 7 == 0 { NONE_BIT } else { 0 } | if prot & 4 == 0 && nx_on { NX_BIT } else { 0 };
    let (mut page, end) = user_span(va, len);
    let mut less = false;
    let _g = LAZY_LOCK.lock();
    while page < end {
        let Some(e) = user_pte_any(pml4, page) else { page = next_table(page); continue };
        unsafe {
            let old = *e;
            if old & (PRESENT | LAZY_BIT) != 0 {
                let mut new = (old & !(PROT_BITS | WRITABLE | USER_BIT)) | bits;
                if old & PRESENT != 0 {
                    // Seiten aus dem Bibliotheks-Cache werden nie beschreibbar
                    if bits & RO_BIT == 0 && old & CACHE_BIT == 0 { new |= WRITABLE; }
                    if bits & NONE_BIT == 0 { new |= USER_BIT; }
                }
                if new != old {
                    *e = new;
                    if old & PRESENT != 0 {
                        core::arch::asm!("invlpg [{}]", in(reg) page, options(nostack));
                        less |= (old & (WRITABLE | USER_BIT)) & !new != 0 || new & NX_BIT & !old != 0;
                    }
                }
            }
        }
        page += PAGE;
    }
    // weniger Rechte: auch die anderen Kerne muessen das bald merken
    if less { TLB_GEN.fetch_add(1, Ordering::Release); }
}

/// Rechte der Seite bei va wie bei mprotect
pub fn user_prot(pml4: u64, va: u64) -> u64 {
    user_pte_any(pml4, va).map_or(0, |e| {
        let v = unsafe { *e };
        if v & NONE_BIT != 0 { 0 } else { 1 | if v & RO_BIT == 0 { 2 } else { 0 } | if v & NX_BIT == 0 { 4 } else { 0 } }
    })
}

/// Waere dieser Zugriff (Fehlercode des Seitenfehlers) laut Seitentabelle erlaubt?
pub fn user_access_ok(pml4: u64, va: u64, error: u64) -> bool {
    user_pte_any(pml4, va).map_or(false, |e| {
        let v = unsafe { *e };
        v & PRESENT != 0 && v & USER_BIT != 0 && (error & 2 == 0 || v & WRITABLE != 0) && (error & 0x10 == 0 || v & NX_BIT == 0)
    })
}

/// Seiten geteilten Speichers freigeben, sobald sicher kein Kern sie mehr im TLB hat
pub fn free_later(pages: &[u64]) {
    let t = crate::idt::ticks() + 30;
    let _g = LAZY_LOCK.lock();
    unsafe { (*addr_of_mut!(QUARANTINE)).extend(pages.iter().map(|&p| (p, t))); }
    TLB_GEN.fetch_add(1, Ordering::Release);
}

/// Abgelaufene Wartezeiten: Seiten zurueckgeben
pub fn quarantine_sweep() {
    let now = crate::idt::ticks();
    let _g = LAZY_LOCK.lock();
    unsafe { (*addr_of_mut!(QUARANTINE)).retain(|&(p, t)| if t <= now { free_pages(p, 0); false } else { true }); }
}

fn zero_page() -> Option<u64> {
    let p = alloc_pages(0)?;
    unsafe { crate::mem::memset(p as *mut u8, 0, PAGE as usize) };
    Some(p)
}

/// Neuen Adressraum anlegen; alle belegten Seiten landen in `frames`
pub fn new_address_space(frames: &mut Vec<u64>) -> Option<u64> {
    let pml4 = zero_page()?;
    frames.push(pml4);
    let _g = PAGING_LOCK.lock();
    unsafe {
        let src = PML4 as *const u64;
        let dst = pml4 as *mut u64;
        for i in 0..512 {
            if i != USER_PML4_IDX { *dst.add(i) = *src.add(i); }
        }
    }
    Some(pml4)
}

unsafe fn user_level(table: u64, idx: u64, frames: &mut Vec<u64>) -> Option<u64> {
    let e = (table as *mut u64).add(idx as usize);
    if *e & PRESENT == 0 {
        let t = user_zero_page()?;
        frames.push(t);
        *e = t | PRESENT | WRITABLE | USER_BIT;
    }
    Some(*e & ADDR_MASK)
}

/// Eine neue, genullte 4-KiB-Seite bei `va` (im Programmbereich) einblenden.
/// Liefert die physische Adresse.
pub fn map_user_page(pml4: u64, va: u64, frames: &mut Vec<u64>) -> Option<u64> {
    if va < USER_BASE || va >= USER_BASE + USER_SIZE { return None; }
    unsafe {
        let pdpt = user_level(pml4, (va >> 39) & 511, frames)?;
        let pd = user_level(pdpt, (va >> 30) & 511, frames)?;
        let pt = user_level(pd, (va >> 21) & 511, frames)?;
        let e = (pt as *mut u64).add(((va >> 12) & 511) as usize);
        if *e & PRESENT != 0 { return Some(*e & ADDR_MASK); }
        let page = user_zero_page()?;
        frames.push(page);
        *e = page | PRESENT | WRITABLE | USER_BIT;
        Some(page)
    }
}

/// Seite gehoert zu geteiltem Speicher (memfd mit MAP_SHARED): nicht kopieren, nicht freigeben
pub const SHARED_BIT: u64 = 1 << 9;

// ------------------------------------------------------------ Seiten bei Bedarf (lazy)
//
// Reservierte, aber noch nie benutzte Seiten stehen nur als Markierung in der Seitentabelle
// (nicht vorhanden + LAZY_BIT, NX-Bit gibt den spaeteren Ausfuehrungsschutz an). Beim ersten
// Zugriff (Seitenfehler oder Kernel-Zugriff ueber user_page_phys) wird eine genullte Seite
// angelegt. Diese Seiten werden je Adressraum gemerkt und mit ihm freigegeben.

const LAZY_BIT: u64 = 1 << 10;
static LAZY_LOCK: SpinLock = SpinLock::new();
static mut LAZY: alloc::collections::BTreeMap<u64, alloc::collections::BTreeSet<u64>> = alloc::collections::BTreeMap::new();
/// freigegebene Seiten warten kurz, bis alle Kerne ihren TLB geleert haben: (Seite, frei ab Tick)
static mut QUARANTINE: Vec<(u64, u64)> = Vec::new();

fn lazy_map() -> &'static mut alloc::collections::BTreeMap<u64, alloc::collections::BTreeSet<u64>> { unsafe { &mut *addr_of_mut!(LAZY) } }

/// Seitentabellen-Eintrag fuer va (Tabellen werden bei Bedarf angelegt, landen in `frames`)
unsafe fn user_pte_make(pml4: u64, va: u64, frames: &mut Vec<u64>) -> Option<*mut u64> {
    if va < USER_BASE || va >= USER_BASE + USER_SIZE { return None; }
    let pdpt = user_level(pml4, (va >> 39) & 511, frames)?;
    let pd = user_level(pdpt, (va >> 30) & 511, frames)?;
    let pt = user_level(pd, (va >> 21) & 511, frames)?;
    Some((pt as *mut u64).add(((va >> 12) & 511) as usize))
}

/// Eintrag fuer va, auch wenn die Seite selbst (noch) nicht vorhanden ist
fn user_pte_any(pml4: u64, va: u64) -> Option<*mut u64> {
    if va < USER_BASE || va >= USER_BASE + USER_SIZE { return None; }
    unsafe {
        let mut t = pml4;
        for shift in [39u64, 30, 21] {
            let e = *(t as *const u64).add(((va >> shift) & 511) as usize);
            if e & PRESENT == 0 || e & USER_BIT == 0 { return None; }
            t = e & ADDR_MASK;
        }
        Some((t as *mut u64).add(((va >> 12) & 511) as usize))
    }
}

/// Seite reservieren, ohne Speicher zu belegen. Ist sie schon da und `zero`, wird sie genullt.
pub fn reserve_user_page(pml4: u64, va: u64, frames: &mut Vec<u64>, zero: bool) -> bool {
    unsafe {
        let Some(e) = user_pte_make(pml4, va, frames) else { return false };
        if *e & PRESENT != 0 && *e & SHARED_BIT != 0 {
            // geteilte Seite (Bibliotheks-Cache, memfd) nie veraendern: nur austragen
            if zero {
                *e = LAZY_BIT | if NX_ON.load(Ordering::Relaxed) { NX_BIT } else { 0 };
                core::arch::asm!("invlpg [{}]", in(reg) va, options(nostack));
            }
        } else if *e & PRESENT != 0 {
            if zero {
                crate::mem::memset((*e & ADDR_MASK) as *mut u8, 0, PAGE as usize);
                // neue Einblendung an alter Stelle: alte Rechte gelten nicht mehr
                *e = private_pte(*e & ADDR_MASK, *e & NX_BIT);
                core::arch::asm!("invlpg [{}]", in(reg) va, options(nostack));
            }
        } else {
            *e = LAZY_BIT | if NX_ON.load(Ordering::Relaxed) { NX_BIT } else { 0 };
        }
        true
    }
}

/// Reservierte Seite jetzt anlegen. Liefert die physische Seite (oder None, wenn va nicht reserviert ist).
pub fn materialize(pml4: u64, va: u64) -> Option<u64> {
    let e = user_pte_any(pml4, va)?;
    let _g = LAZY_LOCK.lock();
    unsafe {
        if *e & PRESENT != 0 { return Some(*e & ADDR_MASK); } // ein anderer Kern war schneller
        if *e & LAZY_BIT == 0 { return None; }
        let page = user_zero_page()?;
        lazy_map().entry(pml4).or_default().insert(page);
        *e = private_pte(page, *e);
        Some(page)
    }
}

/// Seite aus dem gemeinsamen Datei-Cache (Bibliotheken): schreibgeschuetzt, wird nicht kopiert
/// und nicht freigegeben. Vor dem Schreiben bekommt das Programm eine eigene Kopie (cow_cache).
const CACHE_BIT: u64 = 1 << 11;

/// Cache-Seite schreibgeschuetzt bei va einblenden (nx = nicht ausfuehrbar)
pub fn map_cache_page(pml4: u64, va: u64, phys: u64, nx: bool, frames: &mut Vec<u64>) -> bool {
    unsafe {
        let Some(e) = user_pte_make(pml4, va, frames) else { return false };
        // eine vorher private Seite bleibt in ihrer Liste (wird mit dem Programm frei)
        let nxb = if nx && NX_ON.load(Ordering::Relaxed) { NX_BIT } else { 0 };
        *e = (phys & ADDR_MASK) | PRESENT | USER_BIT | SHARED_BIT | CACHE_BIT | RO_BIT | nxb;
        core::arch::asm!("invlpg [{}]", in(reg) va, options(nostack));
        true
    }
}

/// Cache-Seiten im Bereich durch eigene Kopien ersetzen. false = kein Speicher
pub fn cow_cache(pml4: u64, va: u64, len: u64) -> bool {
    let (mut page, end) = user_span(va, len);
    while page < end {
        let Some(e) = user_pte_any(pml4, page) else { page = next_table(page); continue };
        {
            unsafe {
                if *e & PRESENT != 0 && *e & CACHE_BIT != 0 {
                    let _g = LAZY_LOCK.lock();
                    if *e & CACHE_BIT != 0 {
                        let Some(np) = user_zero_page() else { return false };
                        {
                            core::ptr::copy_nonoverlapping((*e & ADDR_MASK) as *const u8, np as *mut u8, PAGE as usize);
                            lazy_map().entry(pml4).or_default().insert(np);
                            *e = private_pte(np, *e);
                            core::arch::asm!("invlpg [{}]", in(reg) page, options(nostack));
                        }
                    }
                }
            }
        }
        page += PAGE;
    }
    true
}

/// Bei Bedarf angelegte Seiten eines Adressraums abholen (zum Freigeben mit dessen Seiten)
pub fn lazy_take(pml4: u64) -> Vec<u64> {
    let _g = LAZY_LOCK.lock();
    lazy_map().remove(&pml4).map(|s| s.into_iter().collect()).unwrap_or_default()
}

/// Bereich auf den Adressraum eines Programms begrenzen. Laengen kommen ungeprueft vom Programm: ohne
/// Grenze liefe eine Schleife darueber (bei gesperrten Interrupts) praktisch ewig, und der Rechner stuende.
fn user_span(va: u64, len: u64) -> (u64, u64) {
    let end = va.saturating_add(len).min(USER_BASE + USER_SIZE);
    ((va & !(PAGE - 1)).max(USER_BASE), end)
}

/// Seitentabelle fehlt ganz: weiter zur naechsten (spart bei riesigen Bereichen viel Zeit)
fn next_table(va: u64) -> u64 { (va | (2 * MIB - 1)) + 1 }

/// madvise(DONTNEED): Inhalt wegwerfen, Bereich bleibt reserviert und liest sich wieder als Null
pub fn discard_user(pml4: u64, va: u64, len: u64) {
    let now = crate::idt::ticks();
    let (mut page, end) = user_span(va, len);
    let mut any = false;
    let _g = LAZY_LOCK.lock();
    let quar = unsafe { &mut *addr_of_mut!(QUARANTINE) };
    while page < end {
        let Some(e) = user_pte_any(pml4, page) else { page = next_table(page); continue };
        unsafe {
            let v = *e;
            if v & PRESENT != 0 && v & SHARED_BIT == 0 {
                let phys = v & ADDR_MASK;
                if lazy_map().get_mut(&pml4).map_or(false, |s| s.remove(&phys)) {
                    *e = LAZY_BIT | (v & PROT_BITS);
                    core::arch::asm!("invlpg [{}]", in(reg) page, options(nostack));
                    quar.push((phys, now + 30));
                    any = true;
                } else { crate::mem::memset(phys as *mut u8, 0, PAGE as usize); }
            }
        }
        page += PAGE;
    }
    if any { TLB_GEN.fetch_add(1, Ordering::Release); }
    quar.retain(|&(p, t)| if t <= now { free_pages(p, 0); false } else { true });
}

/// munmap: Bereich austragen. Bei Bedarf angelegte Seiten werden (nach kurzer Wartezeit)
/// freigegeben; geteilte Seiten nur ausgetragen; fruehere feste Seiten bleiben bis zum Ende belegt.
pub fn unmap_user(pml4: u64, va: u64, len: u64) {
    let now = crate::idt::ticks();
    let (mut page, end) = user_span(va, len);
    let mut any = false;
    let _g = LAZY_LOCK.lock();
    let quar = unsafe { &mut *addr_of_mut!(QUARANTINE) };
    while page < end {
        let Some(e) = user_pte_any(pml4, page) else { page = next_table(page); continue };
        {
            unsafe {
                let v = *e;
                if v & PRESENT != 0 {
                    let phys = v & ADDR_MASK;
                    if v & SHARED_BIT == 0 && lazy_map().get_mut(&pml4).map_or(false, |s| s.remove(&phys)) {
                        quar.push((phys, now + 30));
                    }
                    *e = 0;
                    core::arch::asm!("invlpg [{}]", in(reg) page, options(nostack));
                    any = true;
                } else if v & LAZY_BIT != 0 {
                    *e = 0;
                }
            }
        }
        page += PAGE;
    }
    if any { TLB_GEN.fetch_add(1, Ordering::Release); }
    // abgelaufene Wartezeiten: Seiten zurueckgeben
    quar.retain(|&(p, t)| if t <= now { free_pages(p, 0); false } else { true });
}

/// Ist die Seite eingeblendet oder reserviert?
pub fn user_reserved(pml4: u64, va: u64) -> bool {
    user_pte_any(pml4, va).map_or(false, |e| unsafe { *e & (PRESENT | LAZY_BIT) != 0 })
}

/// mremap: Seiten von `from` nach `to` umhaengen (ohne zu kopieren). `to` muss frei sein.
pub fn move_user(pml4: u64, from: u64, to: u64, len: u64, frames: &mut Vec<u64>) -> bool {
    let mut o = 0;
    while o < len {
        let Some(d) = (unsafe { user_pte_make(pml4, to + o, frames) }) else { return false };
        let _g = LAZY_LOCK.lock();
        if let Some(e) = user_pte_any(pml4, from + o) {
            unsafe {
                *d = *e;
                *e = 0;
                core::arch::asm!("invlpg [{}]", in(reg) from + o, options(nostack));
            }
        }
        o += PAGE;
    }
    TLB_GEN.fetch_add(1, Ordering::Release);
    true
}

/// Belegter Speicher durch bei Bedarf angelegte Seiten (KiB)
pub fn lazy_kib(pml4: u64) -> u64 {
    let _g = LAZY_LOCK.lock();
    lazy_map().get(&pml4).map_or(0, |v| v.len() as u64 * 4)
}

/// Bestimmte physische Seite (geteilter Speicher) an va einblenden
pub fn map_user_shared(pml4: u64, va: u64, phys: u64, frames: &mut Vec<u64>) -> bool {
    if va < USER_BASE || va >= USER_BASE + USER_SIZE { return false; }
    unsafe {
        let Some(pdpt) = user_level(pml4, (va >> 39) & 511, frames) else { return false };
        let Some(pd) = user_level(pdpt, (va >> 30) & 511, frames) else { return false };
        let Some(pt) = user_level(pd, (va >> 21) & 511, frames) else { return false };
        let e = (pt as *mut u64).add(((va >> 12) & 511) as usize);
        // eine vorher private Seite bleibt in der Frame-Liste (wird beim Beenden frei)
        *e = (phys & ADDR_MASK) | PRESENT | WRITABLE | USER_BIT | SHARED_BIT;
        core::arch::asm!("invlpg [{}]", in(reg) va, options(nostack));
        true
    }
}

/// Neue, genullte Seite fuer geteilten Speicher (gehoert keinem Programm)
pub fn shared_page() -> Option<u64> { user_zero_page() }

/// Ausfuehrungsschutz (NX-Bit) vom Prozessor unterstuetzt und eingeschaltet?
pub static NX_ON: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
const NX_BIT: u64 = 1 << 63;

/// Seiten eines Programms als nicht ausfuehrbar (nx = true) oder ausfuehrbar markieren.
/// Nur bereits eingeblendete Seiten; der TLB des aktuellen Kerns wird fuer sie geleert.
pub fn set_user_nx(pml4: u64, va: u64, len: u64, nx: bool) {
    if !NX_ON.load(core::sync::atomic::Ordering::Relaxed) { return; }
    let (mut page, end) = user_span(va, len);
    while page < end {
        if user_pte_any(pml4, page).is_none() { page = next_table(page); continue; }
        if let Some(e) = user_pte_any(pml4, page).filter(|&e| unsafe { *e & (PRESENT | LAZY_BIT) != 0 }) {
            unsafe {
                let old = *e;
                let new = if nx { old | NX_BIT } else { old & !NX_BIT };
                if new != old {
                    *e = new;
                    core::arch::asm!("invlpg [{}]", in(reg) page, options(nostack));
                }
            }
        }
        page += PAGE;
    }
}

fn user_pte(pml4: u64, va: u64) -> Option<*mut u64> {
    if va < USER_BASE || va >= USER_BASE + USER_SIZE { return None; }
    unsafe {
        let mut t = pml4;
        for shift in [39u64, 30, 21] {
            let e = *(t as *const u64).add(((va >> shift) & 511) as usize);
            if e & PRESENT == 0 || e & USER_BIT == 0 { return None; }
            t = e & ADDR_MASK;
        }
        let e = (t as *mut u64).add(((va >> 12) & 511) as usize);
        if *e & PRESENT == 0 { return None; }
        Some(e)
    }
}

/// Physische Adresse einer eingeblendeten Programmseite (ohne neu anzulegen)
pub fn user_page_phys(pml4: u64, va: u64) -> Option<u64> {
    if va < USER_BASE || va >= USER_BASE + USER_SIZE { return None; }
    unsafe {
        let mut t = pml4;
        for shift in [39u64, 30, 21] {
            let e = *(t as *const u64).add(((va >> shift) & 511) as usize);
            if e & PRESENT == 0 || e & USER_BIT == 0 { return None; }
            t = e & ADDR_MASK;
        }
        let e = *(t as *const u64).add(((va >> 12) & 511) as usize);
        if e & PRESENT == 0 {
            // reserviert, aber noch nie benutzt: jetzt anlegen (z. B. read in einen frischen Puffer)
            if e & LAZY_BIT != 0 { return materialize(pml4, va & !(PAGE - 1)).map(|p| p + (va & 0xFFF)); }
            return None;
        }
        Some((e & ADDR_MASK) + (va & 0xFFF))
    }
}

/// Ist [va, va+len) komplett im Programm eingeblendet?
pub fn user_range_mapped(pml4: u64, va: u64, len: u64) -> bool {
    let Some(end) = va.checked_add(len) else { return false };
    if len != 0 && (va < USER_BASE || end > USER_BASE + USER_SIZE) { return false; }
    if len == 0 { return va >= USER_BASE && va <= USER_BASE + USER_SIZE; }
    let mut p = va & !(PAGE - 1);
    while p < end {
        // reserviert genuegt: angelegt wird erst, was wirklich beschrieben wird
        if !user_reserved(pml4, p) { return false; }
        p += PAGE;
    }
    true
}

/// Bytes aus dem Speicher eines Programms lesen (ueber die physischen Seiten)
pub fn read_user(pml4: u64, va: u64, out: &mut [u8]) -> bool {
    let mut done = 0usize;
    while done < out.len() {
        let a = va + done as u64;
        let Some(phys) = user_page_phys(pml4, a) else { return false };
        let n = ((PAGE - (a & 0xFFF)) as usize).min(out.len() - done);
        unsafe { core::ptr::copy_nonoverlapping(phys as *const u8, out.as_mut_ptr().add(done), n) };
        done += n;
    }
    true
}

/// Bytes in den Speicher eines Programms schreiben (ueber die physischen Seiten)
pub fn write_user(pml4: u64, va: u64, data: &[u8]) -> bool {
    let mut done = 0usize;
    while done < data.len() {
        let a = va + done as u64;
        if user_page_phys(pml4, a).is_none() { return false; }
        // Nur wohin das Programm selbst schreiben darf: sonst koennte es ueber den Kernel (z. B. mit
        // read) schreibgeschuetzte oder mit anderen Programmen geteilte Seiten veraendern
        let Some(e) = user_pte(pml4, a).map(|e| unsafe { *e }) else { return false };
        if e & PRESENT == 0 || e & WRITABLE == 0 { return false; }
        let phys = (e & ADDR_MASK) + (a & 0xFFF);
        let n = ((PAGE - (a & 0xFFF)) as usize).min(data.len() - done);
        unsafe { core::ptr::copy_nonoverlapping(data.as_ptr().add(done), phys as *mut u8, n) };
        done += n;
    }
    true
}

/// Adressraum eines Programms komplett kopieren (fuer fork). Neue Seiten landen in `frames`.
pub fn clone_user(src: u64, frames: &mut Vec<u64>) -> Option<u64> {
    let dst = new_address_space(frames)?;
    unsafe {
        let i4 = (USER_BASE >> 39) & 511;
        let e4 = *(src as *const u64).add(i4 as usize);
        if e4 & PRESENT == 0 { return Some(dst); }
        let pdpt = e4 & ADDR_MASK;
        for i3 in 0..512u64 {
            let e3 = *(pdpt as *const u64).add(i3 as usize);
            if e3 & PRESENT == 0 { continue; }
            let pd = e3 & ADDR_MASK;
            for i2 in 0..512u64 {
                let e2 = *(pd as *const u64).add(i2 as usize);
                if e2 & PRESENT == 0 { continue; }
                let pt = e2 & ADDR_MASK;
                for i1 in 0..512u64 {
                    let e1 = *(pt as *const u64).add(i1 as usize);
                    let va = (i4 << 39) | (i3 << 30) | (i2 << 21) | (i1 << 12);
                    if e1 & PRESENT == 0 {
                        // nur reserviert: im Kind ebenfalls nur reservieren
                        if e1 & LAZY_BIT != 0 {
                            let d = user_pte_make(dst, va, frames)?;
                            *d = e1;
                        }
                        continue;
                    }
                    // geteilter Speicher bleibt nach fork geteilt
                    if e1 & SHARED_BIT != 0 {
                        let d = user_pte_make(dst, va, frames)?;
                        *d = e1;
                        continue;
                    }
                    let np = map_user_page(dst, va, frames)?;
                    core::ptr::copy_nonoverlapping((e1 & ADDR_MASK) as *const u8, np as *mut u8, PAGE as usize);
                    // Rechte mit uebernehmen
                    if let Some(d) = user_pte(dst, va) { *d = private_pte(np, e1); }
                }
            }
        }
    }
    Some(dst)
}

/// Alle Seiten eines Programms freigeben
pub fn free_frames(frames: &[u64]) {
    for &f in frames { free_pages(f, 0); }
}

/// Geraetespeicher (MMIO) abbilden, falls er oberhalb des abgebildeten Bereichs liegt
pub fn map_mmio(phys: u64, size: u64) {
    let _g = PAGING_LOCK.lock();
    unsafe {
        if PML4 == 0 || phys + size <= MAPPED_TOP { return; }
        let mut a = align_down(phys, 2 * MIB);
        while a < phys + size {
            map_2m(PML4, a, a);
            invlpg(a);
            a += 2 * MIB;
        }
    }
}

/// Virtuelle Adresse fuer physischen Speicher. Die ersten 46 MiB sind zusaetzlich
/// bei LOW_ALIAS eingeblendet (noetig, wenn der UEFI-Loader den Kernel dort eingeblendet hat).
pub const LOW_ALIAS: u64 = 0x0000_6000_0000_0000;
pub fn phys_ptr(p: u64) -> *mut u8 {
    unsafe {
        if PML4 != 0 && p < LOW_WINDOW { (LOW_ALIAS + p) as *mut u8 } else { p as *mut u8 }
    }
}

// =============================================================== Slab-Allocator

const CLASSES: [usize; 7] = [16, 32, 64, 128, 256, 512, 1024];
const SLAB_MAGIC: u32 = 0x5AB5_1AB5;

#[repr(C)]
struct SlabHdr {
    magic: u32,
    class: u32,
    free: u32,
    total: u32,
    head: u64, // erstes freies Objekt
    next: u64,
    prev: u64,
}

#[derive(Clone, Copy)]
struct Cache {
    partial: u64, // Slabs mit freien Plaetzen (doppelt verkettet)
    slabs: u64,
    used: u64,
}

static mut CACHES: [Cache; 7] = [Cache { partial: 0, slabs: 0, used: 0 }; 7];

unsafe fn cache(ci: usize) -> &'static mut Cache { &mut (*addr_of_mut!(CACHES))[ci] }

unsafe fn list_push(c: &mut Cache, s: *mut SlabHdr) {
    (*s).prev = 0;
    (*s).next = c.partial;
    if c.partial != 0 { (*(c.partial as *mut SlabHdr)).prev = s as u64; }
    c.partial = s as u64;
}

unsafe fn list_remove(c: &mut Cache, s: *mut SlabHdr) {
    let (n, p) = ((*s).next, (*s).prev);
    if p != 0 { (*(p as *mut SlabHdr)).next = n; } else { c.partial = n; }
    if n != 0 { (*(n as *mut SlabHdr)).prev = p; }
    (*s).next = 0;
    (*s).prev = 0;
}

unsafe fn slab_alloc(ci: usize) -> *mut u8 {
    let c = cache(ci);
    if c.partial == 0 {
        let Some(page) = alloc_pages(0) else { return null_mut() };
        let class = CLASSES[ci] as u64;
        let start = align_up(core::mem::size_of::<SlabHdr>() as u64, class);
        let total = (PAGE - start) / class;
        let s = page as *mut SlabHdr;
        let mut head = 0u64;
        for i in (0..total).rev() {
            let obj = page + start + i * class;
            *(obj as *mut u64) = head;
            head = obj;
        }
        *s = SlabHdr { magic: SLAB_MAGIC, class: class as u32, free: total as u32, total: total as u32, head, next: 0, prev: 0 };
        list_push(c, s);
        c.slabs += 1;
        SLAB_PAGES.fetch_add(1, Ordering::Relaxed);
    }
    let s = c.partial as *mut SlabHdr;
    let obj = (*s).head;
    (*s).head = *(obj as *const u64);
    (*s).free -= 1;
    c.used += 1;
    if (*s).free == 0 {
        list_remove(c, s);
    }
    SLAB_BYTES_USED.fetch_add(CLASSES[ci] as u64, Ordering::Relaxed);
    obj as *mut u8
}

unsafe fn slab_free(ptr: *mut u8, ci: usize) {
    let c = cache(ci);
    let s = (ptr as u64 & !(PAGE - 1)) as *mut SlabHdr;
    if (*s).magic != SLAB_MAGIC {
        panic!("Slab: ungueltige Freigabe");
    }
    *(ptr as *mut u64) = (*s).head;
    (*s).head = ptr as u64;
    (*s).free += 1;
    c.used -= 1;
    SLAB_BYTES_USED.fetch_sub(CLASSES[ci] as u64, Ordering::Relaxed);
    if (*s).free == 1 {
        list_push(c, s);
    }
    // Leere Slabs zurueck an den Buddy-Allocator (einen als Reserve behalten)
    if (*s).free == (*s).total && c.slabs > 1 {
        list_remove(c, s);
        (*s).magic = 0;
        free_pages(s as u64, 0);
        c.slabs -= 1;
        SLAB_PAGES.fetch_sub(1, Ordering::Relaxed);
    }
}

#[derive(Clone, Copy)]
pub struct SlabInfo {
    pub class: usize,
    pub slabs: u64,
    pub used: u64,
    pub capacity: u64,
}

pub fn slab_info() -> [SlabInfo; 7] {
    let _g = SLAB_LOCK.lock();
    unsafe {
        let mut out = [SlabInfo { class: 0, slabs: 0, used: 0, capacity: 0 }; 7];
        for (i, c) in (*addr_of!(CACHES)).iter().enumerate() {
            let class = CLASSES[i] as u64;
            let per = (PAGE - align_up(core::mem::size_of::<SlabHdr>() as u64, class)) / class;
            out[i] = SlabInfo { class: CLASSES[i], slabs: c.slabs, used: c.used, capacity: c.slabs * per };
        }
        out
    }
}

fn class_index(size: usize) -> Option<usize> {
    CLASSES.iter().position(|&c| c >= size)
}

fn order_for(size: usize) -> usize {
    let pages = (size as u64 + PAGE - 1) / PAGE;
    (64 - (pages - 1).leading_zeros()) as usize * (pages > 1) as usize
}

pub struct KernelAllocator;

#[global_allocator]
static ALLOCATOR: KernelAllocator = KernelAllocator;

unsafe impl GlobalAlloc for KernelAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let size = layout.size().max(layout.align()).max(16);
        ALLOCS.fetch_add(1, Ordering::Relaxed);
        if let Some(ci) = class_index(size) {
            loop {
                let p = { let _g = SLAB_LOCK.lock(); slab_alloc(ci) };
                if !p.is_null() || !vault_open() { if p.is_null() { FAILED.store(size as u64, Ordering::Relaxed); } return p; }
            }
        } else {
            let n = (size as u64).div_ceil(PAGE);
            match alloc_exact(n).or_else(|| { while vault_open() { if let Some(p) = alloc_exact(n) { return Some(p); } } None }) {
                Some(p) => {
                    LARGE_PAGES.fetch_add(n, Ordering::Relaxed);
                    LARGE_BYTES_USED.fetch_add(layout.size() as u64, Ordering::Relaxed);
                    p as *mut u8
                }
                None => { FAILED.store(size as u64, Ordering::Relaxed); null_mut() }
            }
        }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        let size = layout.size().max(layout.align()).max(16);
        if let Some(ci) = class_index(size) {
            let _g = SLAB_LOCK.lock();
            slab_free(ptr, ci)
        } else {
            let n = (size as u64).div_ceil(PAGE);
            free_range(ptr as u64 / PAGE, ptr as u64 / PAGE + n);
            LARGE_PAGES.fetch_sub(n, Ordering::Relaxed);
            LARGE_BYTES_USED.fetch_sub(layout.size() as u64, Ordering::Relaxed);
        }
    }
}

// =============================================================== Task-Stacks

const STACK_REGION: u64 = 0x0000_5000_0000_0000;
pub const STACK_SLOT: u64 = 2 * MIB;
pub const MAX_STACKS: usize = 1024; // 3D-Programme starten viele Threads

static mut STACK_USED: [bool; MAX_STACKS] = [false; MAX_STACKS];
static mut STACK_PT: [u64; MAX_STACKS] = [0; MAX_STACKS];
static STACK_PAGES: [AtomicU32; MAX_STACKS] = [const { AtomicU32::new(0) }; MAX_STACKS];

// Reserve an Seiten fuer den Page-Fault-Handler (der darf den Buddy-Allocator
// nicht benutzen, weil der Fehler mitten in dessen Arbeit passieren kann)
const RESERVE_MAX: usize = 64;
static mut RESERVE: [u64; RESERVE_MAX] = [0; RESERVE_MAX];
static RESERVE_N: AtomicUsize = AtomicUsize::new(0);

static RESERVE_LOCK: SpinLock = SpinLock::new();

pub fn refill_reserve() {
    if RESERVE_LOCK.held_by_me() { return; }
    let _g = RESERVE_LOCK.lock();
    loop {
        let n = RESERVE_N.load(Ordering::Acquire);
        if n >= RESERVE_MAX - 8 { return; }
        let Some(f) = alloc_pages(0) else { return };
        loop {
            let n = RESERVE_N.load(Ordering::Acquire);
            if n >= RESERVE_MAX { free_pages(f, 0); return; }
            unsafe { (*addr_of_mut!(RESERVE))[n] = f; }
            if RESERVE_N.compare_exchange(n, n + 1, Ordering::AcqRel, Ordering::Acquire).is_ok() { break; }
        }
    }
}

fn reserve_pop() -> Option<u64> {
    loop {
        let n = RESERVE_N.load(Ordering::Acquire);
        if n == 0 { return None; }
        let f = unsafe { (*addr_of!(RESERVE))[n - 1] };
        if RESERVE_N.compare_exchange(n, n - 1, Ordering::AcqRel, Ordering::Acquire).is_ok() {
            return Some(f);
        }
    }
}

fn slot_base(slot: usize) -> u64 {
    STACK_REGION + slot as u64 * STACK_SLOT
}

/// Stack-Bereich reservieren. Gibt (Slot, oberes Ende) zurueck. Noch kein RAM belegt.
pub fn stack_alloc() -> Option<(usize, u64)> {
    refill_reserve();
    let _g = STACK_LOCK.lock();
    let _p = PAGING_LOCK.lock();
    unsafe {
        let used = &mut *addr_of_mut!(STACK_USED);
        let slot = used.iter().position(|u| !u)?;
        let pts = &mut *addr_of_mut!(STACK_PT);
        if pts[slot] == 0 {
            let base = slot_base(slot);
            let pdpt = next_level(PML4, (base >> 39) & 511);
            let pd = next_level(pdpt, (base >> 30) & 511);
            let pt = new_table();
            *(pd as *mut u64).add(((base >> 21) & 511) as usize) = pt | PRESENT | WRITABLE;
            pts[slot] = pt;
        }
        used[slot] = true;
        STACK_PAGES[slot].store(0, Ordering::Relaxed);
        Some((slot, slot_base(slot) + STACK_SLOT))
    }
}

/// Stack freigeben: alle belegten Seiten zurueck an den Buddy-Allocator
pub fn stack_free(slot: usize) {
    let _g = STACK_LOCK.lock();
    unsafe {
        let pt = (*addr_of!(STACK_PT))[slot] as *mut u64;
        for i in 0..512 {
            let e = pt.add(i);
            if *e & PRESENT != 0 {
                free_pages(*e & ADDR_MASK, 0);
                *e = 0;
                invlpg(slot_base(slot) + i as u64 * PAGE);
                STACK_PAGES_TOTAL.fetch_sub(1, Ordering::Relaxed);
            }
        }
        STACK_PAGES[slot].store(0, Ordering::Relaxed);
        (*addr_of_mut!(STACK_USED))[slot] = false;
        TLB_GEN.fetch_add(1, Ordering::Release);
    }
}

pub fn stack_kib(slot: usize) -> u64 {
    STACK_PAGES[slot].load(Ordering::Relaxed) as u64 * 4
}

/// Aus dem Page-Fault-Handler: fehlende Stack-Seite nachliefern
pub fn handle_page_fault(addr: u64, error: u64) -> Result<(), &'static str> {
    if error & 1 != 0 {
        return Err("Schutzverletzung");
    }
    if addr < STACK_REGION || addr >= STACK_REGION + MAX_STACKS as u64 * STACK_SLOT {
        return Err("Zugriff auf ungültige Adresse");
    }
    let slot = ((addr - STACK_REGION) / STACK_SLOT) as usize;
    unsafe {
        if !(*addr_of!(STACK_USED))[slot] {
            return Err("Zugriff auf freigegebenen Stack");
        }
        let idx = ((addr - slot_base(slot)) / PAGE) as usize;
        if idx == 0 {
            return Err("Stack-Überlauf (Schutzseite)");
        }
        // Direkt vom Buddy-Allocator, ausser der Fehler kam mitten aus dessen Arbeit
        let direct = if BUDDY_LOCK.held_by_me() { None } else { alloc_pages(0) };
        let Some(f) = direct.or_else(reserve_pop) else { return Err("Kein freier Speicher") };
        crate::mem::memset(f as *mut u8, 0, PAGE as usize);
        let pt = (*addr_of!(STACK_PT))[slot] as *mut u64;
        *pt.add(idx) = f | PRESENT | WRITABLE | nx();
        invlpg(addr & !(PAGE - 1));
    }
    STACK_PAGES[slot].fetch_add(1, Ordering::Relaxed);
    STACK_PAGES_TOTAL.fetch_add(1, Ordering::Relaxed);
    Ok(())
}
