//! GDT mit einem TSS pro CPU-Kern. Jedes TSS enthaelt 3 eigene Interrupt-Stacks (IST),
//! damit Interrupts nie den Stack eines laufenden Tasks benutzen.

use crate::sync::MAX_CPUS;
use core::arch::asm;
use core::mem::size_of;
use core::ptr::{addr_of, addr_of_mut};

#[repr(C, packed(4))]
#[derive(Clone, Copy)]
struct Tss {
    _r0: u32,
    rsp: [u64; 3],
    _r1: u64,
    ist: [u64; 7],
    _r2: u64,
    _r3: u16,
    iomap: u16,
}

const EMPTY: Tss = Tss { _r0: 0, rsp: [0; 3], _r1: 0, ist: [0; 7], _r2: 0, _r3: 0, iomap: 0 };
const IST_SIZE: usize = 16 * 1024;

#[repr(C, align(16))]
struct Stack([u8; IST_SIZE]);

// Interrupt-Stacks fuer Kern 0 (weitere Kerne bekommen sie vom Heap)
static mut IST1: Stack = Stack([0; IST_SIZE]); // Exceptions
static mut IST2: Stack = Stack([0; IST_SIZE]); // Hardware-Interrupts + Taskwechsel
static mut IST3: Stack = Stack([0; IST_SIZE]); // Double Fault

static mut TSS: [Tss; MAX_CPUS] = [EMPTY; MAX_CPUS];
const GDT_LEN: usize = 5 + 2 * MAX_CPUS;
static mut GDT: [u64; GDT_LEN] = [0; GDT_LEN];

#[repr(C, packed)]
pub struct Dtr {
    pub limit: u16,
    pub base: u64,
}

pub const KERNEL_CS: u16 = 0x08;
pub const KERNEL_DS: u16 = 0x10;
/// Ring 3 (Programme): Daten 0x18, Code 0x20, jeweils mit RPL 3
pub const USER_DS: u16 = 0x18 | 3;
pub const USER_CS: u16 = 0x20 | 3;

/// TSS und GDT-Eintrag fuer einen Kern anlegen
pub unsafe fn setup_cpu(cpu: usize, ist: [u64; 3]) {
    let t = Tss { _r0: 0, rsp: [0; 3], _r1: 0, ist: [ist[0], ist[1], ist[2], 0, 0, 0, 0], _r2: 0, _r3: 0, iomap: size_of::<Tss>() as u16 };
    core::ptr::write(addr_of_mut!(TSS[cpu]), t);
    let base = addr_of!(TSS[cpu]) as u64;
    let limit = size_of::<Tss>() as u64 - 1;
    let lo = (limit & 0xFFFF)
        | ((base & 0xFF_FFFF) << 16)
        | (0x89u64 << 40)
        | (((limit >> 16) & 0xF) << 48)
        | (((base >> 24) & 0xFF) << 56);
    let g = &mut *addr_of_mut!(GDT);
    g[5 + 2 * cpu] = lo;
    g[6 + 2 * cpu] = base >> 32;
}

/// GDT laden, Segmente neu setzen, TSS dieses Kerns aktivieren
pub unsafe fn load_cpu(cpu: usize) {
    let dtr = Dtr { limit: (GDT_LEN * 8 - 1) as u16, base: addr_of!(GDT) as u64 };
    asm!("lgdt [{}]", in(reg) &dtr);
    asm!(
        "push 0x08",
        "lea {tmp}, [rip + 2f]",
        "push {tmp}",
        "retfq",
        "2:",
        "mov ax, 0x10",
        "mov ds, ax",
        "mov es, ax",
        "mov ss, ax",
        tmp = out(reg) _,
        out("ax") _,
    );
    asm!("ltr ax", in("ax") (0x28 + cpu * 16) as u16);
}

/// Fuer Kern 0 beim Start
pub unsafe fn init() {
    let top = |p: *const Stack| p as u64 + IST_SIZE as u64;
    let g = &mut *addr_of_mut!(GDT);
    g[0] = 0;
    g[1] = 0x00AF_9A00_0000_FFFF; // 64-Bit Code
    g[2] = 0x00CF_9200_0000_FFFF; // Daten
    g[3] = 0x00CF_F200_0000_FFFF; // Daten, Ring 3
    g[4] = 0x00AF_FA00_0000_FFFF; // 64-Bit Code, Ring 3
    setup_cpu(0, [top(addr_of!(IST1)), top(addr_of!(IST2)), top(addr_of!(IST3))]);
    load_cpu(0);
}
