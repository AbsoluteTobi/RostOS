//! Interrupts: IDT, PIC, PIT-Timer (1000 Hz), Tastatur-IRQ, Exceptions.

use crate::arch::{inb, outb};
use crate::gdt::Dtr;
use core::arch::asm;
use core::ptr::{addr_of, addr_of_mut};
use core::sync::atomic::{AtomicU64, Ordering};

/// Alles, was beim Interrupt gesichert wird (Layout passt exakt zu isr.asm).
#[repr(C, align(16))]
#[derive(Clone, Copy)]
pub struct Frame {
    pub fx: [u8; 512],
    pub r15: u64, pub r14: u64, pub r13: u64, pub r12: u64,
    pub r11: u64, pub r10: u64, pub r9: u64, pub r8: u64,
    pub rbp: u64, pub rdi: u64, pub rsi: u64, pub rdx: u64,
    pub rcx: u64, pub rbx: u64, pub rax: u64,
    pub vector: u64, pub error: u64,
    pub rip: u64, pub cs: u64, pub rflags: u64, pub rsp: u64, pub ss: u64,
}

impl Frame {
    pub fn zeroed() -> Self {
        unsafe { core::mem::zeroed() }
    }
    /// Letzte Kontrolle vor der Rueckkehr in ein Programm. Signal-Rahmen, Signal-Handler, Startadressen
    /// und Threads liefern Werte, die das Programm frei waehlt. Unzulaessige Werte wuerden erst beim
    /// `fxrstor`/`iretq` im Kernel auffallen und den Rechner anhalten.
    pub fn make_safe(&mut self) {
        if self.rip >= 1 << 47 { self.rip = 0; } // dort ist nie etwas: das Programm stuerzt sauber ab
        self.rflags = (self.rflags & !0x3000) | 0x202; // nie Ein-/Ausgaberechte (IOPL), Interrupts immer an
        self.fx[26] = 0; // MXCSR: reservierte Bits
        self.fx[27] = 0;
    }
    /// Gueltigen FPU/SSE-Startzustand setzen
    pub fn init_fpu(&mut self) {
        self.fx[0..2].copy_from_slice(&0x037Fu16.to_le_bytes()); // FCW
        self.fx[24..28].copy_from_slice(&0x1F80u32.to_le_bytes()); // MXCSR
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Gate {
    off_lo: u16,
    sel: u16,
    ist: u8,
    attr: u8,
    off_mid: u16,
    off_hi: u32,
    _zero: u32,
}

const MISSING: Gate = Gate { off_lo: 0, sel: 0, ist: 0, attr: 0, off_mid: 0, off_hi: 0, _zero: 0 };
/// Eigene Seite: wird nach dem Start schreibgeschuetzt (memory::protect_kernel)
#[repr(C, align(4096))]
struct IdtPage([Gate; 256]);
static mut IDT: IdtPage = IdtPage([MISSING; 256]);
pub fn table_addr() -> u64 { addr_of!(IDT) as u64 }

extern "C" {
    static isr_table: [u64; 52];
}

pub const YIELD_VECTOR: u8 = 0x81;
pub const SYSCALL_VECTOR: u8 = 0x80;
pub const TIMER_HZ: u64 = 1000;

pub static TICKS: AtomicU64 = AtomicU64::new(0);
pub static TIMER_IRQS: AtomicU64 = AtomicU64::new(0);
pub static KBD_IRQS: AtomicU64 = AtomicU64::new(0);
pub static MOUSE_IRQS: AtomicU64 = AtomicU64::new(0);

pub fn ticks() -> u64 {
    TICKS.load(Ordering::Relaxed)
}

unsafe fn set_gate(v: usize, handler: u64, ist: u8) {
    set_gate_dpl(v, handler, ist, 0x8E);
}

unsafe fn set_gate_dpl(v: usize, handler: u64, ist: u8, attr: u8) {
    let g = Gate {
        off_lo: handler as u16,
        sel: crate::gdt::KERNEL_CS,
        ist,
        attr, // 0x8E = Ring 0, 0xEE = auch aus Ring 3 aufrufbar
        off_mid: (handler >> 16) as u16,
        off_hi: (handler >> 32) as u32,
        _zero: 0,
    };
    (*addr_of_mut!(IDT)).0[v] = g;
}

pub unsafe fn init() {
    let table = &*addr_of!(isr_table);
    for v in 0..48 {
        let ist = if v < 32 { 1 } else { 2 };
        set_gate(v, table[v], ist);
    }
    set_gate(8, table[8], 3); // Double Fault eigener Stack
    set_gate(YIELD_VECTOR as usize, table[48], 2);
    set_gate(crate::smp::TIMER_VECTOR as usize, table[49], 2); // Timer der weiteren Kerne
    set_gate(0xFF, table[50], 2); // Spurious-Interrupt des APIC
    set_gate_dpl(SYSCALL_VECTOR as usize, table[51], 2, 0xEE); // Systemaufrufe der Programme
    load();
}

/// IDT auf diesem Kern laden (alle Kerne teilen sich eine IDT)
pub unsafe fn load() {
    let dtr = Dtr { limit: (256 * 16 - 1) as u16, base: addr_of!(IDT) as u64 };
    asm!("lidt [{}]", in(reg) &dtr);
}

fn io_wait() {
    unsafe { outb(0x80, 0) }
}

/// PIC auf Vektoren 32-47 umlegen, Timer auf 1000 Hz, nur IRQ0+1 aktiv
pub unsafe fn init_hardware() {
    outb(0x20, 0x11); io_wait();
    outb(0xA0, 0x11); io_wait();
    outb(0x21, 0x20); io_wait();
    outb(0xA1, 0x28); io_wait();
    outb(0x21, 4); io_wait();
    outb(0xA1, 2); io_wait();
    outb(0x21, 1); io_wait();
    outb(0xA1, 1); io_wait();
    crate::mouse::init();
    outb(0x21, 0b1111_1000); // IRQ0 Timer, IRQ1 Tastatur, IRQ2 Kaskade
    outb(0xA1, 0b1110_1111); // IRQ12 Maus

    let div: u16 = (1_193_182 / TIMER_HZ) as u16;
    outb(0x43, 0x34);
    outb(0x40, div as u8);
    outb(0x40, (div >> 8) as u8);

    // alte Tastaturdaten verwerfen
    let mut n = 0;
    while inb(0x64) & 1 != 0 && n < 256 {
        inb(0x60);
        n += 1;
    }
}

fn eoi(irq: u64) {
    unsafe {
        if irq >= 8 {
            outb(0xA0, 0x20);
        }
        outb(0x20, 0x20);
    }
}

#[no_mangle]
pub extern "C" fn isr_dispatch(f: &mut Frame) {
    match f.vector {
        32 => {
            TICKS.fetch_add(1, Ordering::Relaxed);
            TIMER_IRQS.fetch_add(1, Ordering::Relaxed);
            eoi(0);
            crate::sched::on_timer(f);
        }
        33 => {
            let st = unsafe { inb(0x64) };
            if st & 0x01 != 0 && st & 0x20 == 0 {
                let sc = unsafe { inb(0x60) };
                crate::input::irq_push(sc);
            }
            KBD_IRQS.fetch_add(1, Ordering::Relaxed);
            eoi(1);
        }
        44 => {
            crate::mouse::irq();
            MOUSE_IRQS.fetch_add(1, Ordering::Relaxed);
            eoi(12);
        }
        39 => {} // Spurious IRQ7, kein EOI
        47 => unsafe { outb(0x20, 0x20) }, // Spurious IRQ15
        34..=46 => eoi(f.vector - 32),
        0x81 => crate::sched::schedule(f, true),
        0x80 if f.cs & 3 == 3 => crate::proc::syscall(f),
        0x40 => {
            crate::smp::eoi();
            if crate::sync::cpu_id() == 0 {
                TICKS.fetch_add(1, Ordering::Relaxed);
                TIMER_IRQS.fetch_add(1, Ordering::Relaxed);
            }
            crate::sched::on_timer(f);
        }
        0xFF => {} // Spurious
        0..=31 => crate::sched::on_exception(f),
        _ => {}
    }
    if f.cs & 3 == 3 { f.make_safe(); }
}

pub const EXCEPTION_NAMES: [&str; 32] = [
    "Division durch Null", "Debug", "NMI", "Breakpoint", "Overflow", "Bound Range",
    "Ungueltiger Befehl", "Kein FPU", "Double Fault", "Coprocessor Segment",
    "Ungueltiges TSS", "Segment fehlt", "Stack-Fehler", "General Protection Fault",
    "Page Fault", "Reserviert", "FPU-Fehler", "Alignment Check", "Machine Check",
    "SIMD-Fehler", "Virtualisierung", "Control Protection", "Reserviert", "Reserviert",
    "Reserviert", "Reserviert", "Reserviert", "Reserviert", "Hypervisor", "VMM",
    "Security", "Reserviert",
];

pub fn read_cr2() -> u64 {
    let v: u64;
    unsafe { asm!("mov {}, cr2", out(reg) v, options(nomem, nostack)) };
    v
}

/// Unrettbarer Fehler im Kernel: Bluescreen (bei uns: Rostscreen)
pub fn fatal(f: &Frame) -> ! {
    unsafe { asm!("cli", options(nomem, nostack)) };
    use crate::gfx::{rgb, Screen};
    use crate::sfmt;
    let mut s = unsafe { Screen::new(crate::boot_info(), crate::BACKBUFFER_ADDR) };
    s.clear(rgb(0x5A, 0x14, 0x00));
    s.text(30, 30, "RostOS ist abgestuerzt", 4, 0xFFFFFF);
    let name = EXCEPTION_NAMES[(f.vector & 31) as usize];
    let l1 = sfmt!("Exception {}: {}", f.vector, name);
    let l2 = sfmt!("Fehlercode: {:#x}", f.error);
    let l3 = sfmt!("RIP: {:#018x}   RSP: {:#018x}", f.rip, f.rsp);
    let l4 = sfmt!("CR2: {:#018x}", read_cr2());
    s.text(30, 110, l1.as_str(), 2, 0xFFD0A0);
    s.text(30, 145, l2.as_str(), 2, 0xFFFFFF);
    s.text(30, 175, l3.as_str(), 2, 0xFFFFFF);
    s.text(30, 205, l4.as_str(), 2, 0xFFFFFF);
    s.text(30, 260, "Bitte neu starten.", 2, 0xC0C0C0);
    s.present();
    crate::arch::halt_forever()
}
