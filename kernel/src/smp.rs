//! Mehrkern-Unterstuetzung: Local APIC, weitere Kerne starten (INIT-SIPI-SIPI),
//! Timer pro Kern.

extern crate alloc;

use crate::arch::rdtsc;
use crate::sync::{self, MAX_CPUS};
use alloc::boxed::Box;
use alloc::vec;
use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

static TRAMPOLINE: &[u8] = include_bytes!("../../build/ap.bin");

pub static CPU_COUNT: AtomicU32 = AtomicU32::new(1);
static ONLINE: AtomicU32 = AtomicU32::new(1);
static LAPIC: AtomicU64 = AtomicU64::new(0);
static TIMER_PER_MS: AtomicU32 = AtomicU32::new(0);
static TPMS: AtomicU64 = AtomicU64::new(1);

pub const TIMER_VECTOR: u8 = 0x40;
/// true = Kern 0 zaehlt die Systemzeit ueber seinen APIC-Timer (nicht ueber den PIT)
pub static BSP_LAPIC_TIMER: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

const ID: u64 = 0x20;
const TPR: u64 = 0x80;
const EOI: u64 = 0xB0;
const SVR: u64 = 0xF0;
const ICR_LO: u64 = 0x300;
const ICR_HI: u64 = 0x310;
const LVT_TIMER: u64 = 0x320;
const LVT_LINT0: u64 = 0x350;
const LVT_LINT1: u64 = 0x360;
const LVT_ERR: u64 = 0x370;
const TIMER_INIT: u64 = 0x380;
const TIMER_CUR: u64 = 0x390;
const TIMER_DIV: u64 = 0x3E0;

fn r(reg: u64) -> u32 { unsafe { read_volatile((LAPIC.load(Ordering::Relaxed) + reg) as *const u32) } }
fn w(reg: u64, v: u32) { unsafe { write_volatile((LAPIC.load(Ordering::Relaxed) + reg) as *mut u32, v) } }

pub fn active() -> bool { LAPIC.load(Ordering::Relaxed) != 0 }

pub fn eoi() {
    if active() { w(EOI, 0); }
}

fn delay_us(us: u64) {
    let end = rdtsc() + TPMS.load(Ordering::Relaxed) * us / 1000;
    while rdtsc() < end { core::hint::spin_loop(); }
}

/// Local APIC auf dem ersten Kern einschalten, Timer kalibrieren, weitere Kerne starten.
/// Gibt die Anzahl laufender Kerne zurueck.
pub fn init(tpms: u64) -> u32 {
    TPMS.store(tpms, Ordering::Relaxed);
    let Some(madt) = crate::acpi::madt() else { return 1 };
    if madt.cpus.len() <= 1 && madt.lapic_addr == 0 { return 1; }
    crate::memory::map_mmio(madt.lapic_addr, 0x1000);
    LAPIC.store(madt.lapic_addr, Ordering::Relaxed);
    let bsp_apic = (r(ID) >> 24) as u8;
    unsafe { (*core::ptr::addr_of_mut!(sync::PERCPU[0])).apic_id = bsp_apic as u32; }

    // Erster Kern: APIC an, PIC-Interrupts weiter ueber LINT0 (ExtINT)
    w(SVR, 0x1FF);
    w(TPR, 0);
    w(LVT_LINT0, 0x700);
    w(LVT_LINT1, 0x400);
    w(LVT_ERR, 1 << 16);
    // APIC-Timer gegen den TSC messen (10 ms)
    w(TIMER_DIV, 0x3);
    w(LVT_TIMER, 1 << 16);
    w(TIMER_INIT, u32::MAX);
    delay_us(10_000);
    let cur = r(TIMER_CUR);
    w(TIMER_INIT, 0);
    TIMER_PER_MS.store(((u32::MAX - cur) / 10).max(1000), Ordering::Relaxed);
    // Auch der erste Kern bekommt seinen Takt vom eigenen APIC-Timer statt vom
    // alten PIT (den viele neuere PCs abschalten). IRQ0 im PIC wird stummgeschaltet.
    w(LVT_TIMER, TIMER_VECTOR as u32 | (1 << 17));
    w(TIMER_DIV, 0x3);
    w(TIMER_INIT, TIMER_PER_MS.load(Ordering::Relaxed));
    BSP_LAPIC_TIMER.store(true, Ordering::Release);
    unsafe { crate::arch::outb(0x21, crate::arch::inb(0x21) | 1) };

    // Trampolin vorbereiten: freie Seite unter 1 MiB
    let Some(base) = trampoline_page() else { return 1 };
    let cr3: u64;
    unsafe { core::arch::asm!("mov {}, cr3", out(reg) cr3) };
    let mut code = TRAMPOLINE.to_vec();
    let long_off = u64::from_le_bytes(code[40..48].try_into().unwrap());
    code[8..16].copy_from_slice(&cr3.to_le_bytes());
    code[24..32].copy_from_slice(&(ap_entry as *const () as u64).to_le_bytes());
    code[50..54].copy_from_slice(&((base + 64) as u32).to_le_bytes());
    code[56..60].copy_from_slice(&((base + long_off) as u32).to_le_bytes());

    // EFER fuer die anderen Kerne: ohne NX waeren unsere Seitentabellen dort ungueltig
    let efer: u16 = 0x100 | if crate::memory::NX_ON.load(Ordering::Relaxed) { 0x800 } else { 0 };
    code[62..64].copy_from_slice(&efer.to_le_bytes());
    crate::memory::low_page_exec(base, true); // nur fuer den Start der Kerne ausfuehrbar

    let mut next = 1usize;
    for &apic in madt.cpus.iter() {
        if apic == bsp_apic || next >= MAX_CPUS { continue; }
        let cpu = next;
        // Stacks fuer diesen Kern
        let stack = Box::leak(vec![0u8; 64 * 1024].into_boxed_slice());
        let top = (stack.as_ptr() as u64 + stack.len() as u64) & !0xF;
        let mut ist = [0u64; 3];
        for s in ist.iter_mut() {
            let st = Box::leak(vec![0u8; 16 * 1024].into_boxed_slice());
            *s = (st.as_ptr() as u64 + st.len() as u64) & !0xF;
        }
        unsafe {
            crate::gdt::setup_cpu(cpu, ist);
            (*core::ptr::addr_of_mut!(sync::PERCPU[cpu])).apic_id = apic as u32;
        }
        code[16..24].copy_from_slice(&top.to_le_bytes());
        code[32..40].copy_from_slice(&(cpu as u64).to_le_bytes());
        unsafe {
            // In den echten Speicher schreiben (und ggf. ins eingeblendete Kernel-Fenster)
            core::ptr::copy_nonoverlapping(code.as_ptr(), crate::memory::phys_ptr(base), code.len());
            if crate::boot_info().kernel_base != 0 {
                core::ptr::copy_nonoverlapping(code.as_ptr(), base as *mut u8, code.len());
            }
        }
        let before = ONLINE.load(Ordering::Acquire);
        // INIT, dann zweimal STARTUP mit der Seite des Trampolins
        send_ipi(apic, 0x4500);
        delay_us(10_000);
        for _ in 0..2 {
            send_ipi(apic, 0x4600 | (base >> 12) as u32);
            delay_us(300);
            if ONLINE.load(Ordering::Acquire) > before { break; }
        }
        let mut ok = false;
        for _ in 0..200 {
            if ONLINE.load(Ordering::Acquire) > before { ok = true; break; }
            delay_us(1000);
        }
        if ok { next += 1; }
    }
    crate::memory::low_page_exec(base, false);
    CPU_COUNT.store(next as u32, Ordering::Relaxed);
    next as u32
}

fn send_ipi(apic: u8, lo: u32) {
    w(ICR_HI, (apic as u32) << 24);
    w(ICR_LO, lo);
    for _ in 0..1_000_000 {
        if r(ICR_LO) & (1 << 12) == 0 { break; }
        core::hint::spin_loop();
    }
}

fn trampoline_page() -> Option<u64> {
    for cand in [0x8000u64, 0x7000, 0x6000, 0x10000, 0x20000, 0x30000, 0x40000, 0x50000, 0x60000, 0x70000] {
        let free = crate::memory_map().iter().any(|m| {
            let (b, l, k) = (m.base, m.len, m.kind);
            k == 1 && b <= cand && b + l >= cand + 0x1000
        });
        if free { return Some(cand); }
    }
    None
}

/// Einstieg der weiteren Kerne (aus dem Trampolin)
extern "C" fn ap_entry(cpu: u64) -> ! {
    let cpu = cpu as usize;
    unsafe {
        crate::gdt::load_cpu(cpu);
    // gleiche Speichertypen wie der Hauptkern (Pflicht fuer gemeinsame Seitentabellen)
    crate::memory::init_pat();
        crate::idt::load();
        sync::init_cpu(cpu);
    }
    w(SVR, 0x1FF);
    w(TPR, 0);
    w(LVT_LINT0, 1 << 16); // PIC-Interrupts nur auf Kern 0
    w(LVT_LINT1, 1 << 16);
    w(LVT_ERR, 1 << 16);
    crate::sched::register_idle(cpu);
    ONLINE.fetch_add(1, Ordering::Release);
    // Eigener Timer: 1000 Hz, periodisch
    w(TIMER_DIV, 0x3);
    w(LVT_TIMER, TIMER_VECTOR as u32 | (1 << 17));
    w(TIMER_INIT, TIMER_PER_MS.load(Ordering::Relaxed));
    loop {
        unsafe { core::arch::asm!("sti", "hlt", options(nomem, nostack)) };
    }
}
