//! Synchronisation fuer mehrere CPU-Kerne: Spinlocks und Per-CPU-Daten.

use core::arch::asm;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

pub const MAX_CPUS: usize = 16;

/// Daten, die jeder Kern fuer sich hat. Das GS-Register zeigt auf den Eintrag des Kerns.
#[repr(C)]
pub struct PerCpu {
    pub id: u32,
    pub apic_id: u32,
    pub ticks: u64,    // eigene Timer-Ticks (fuer Zeitscheiben)
    pub tlb_gen: u64,  // zuletzt gesehener Stand der Stack-Freigaben
}

pub static mut PERCPU: [PerCpu; MAX_CPUS] = [const { PerCpu { id: 0, apic_id: 0, ticks: 0, tlb_gen: 0 } }; MAX_CPUS];

/// GS-Basis dieses Kerns auf seinen Per-CPU-Eintrag setzen
pub unsafe fn init_cpu(cpu: usize) {
    let p = core::ptr::addr_of_mut!(PERCPU[cpu]);
    (*p).id = cpu as u32;
    let a = p as u64;
    asm!("wrmsr", in("ecx") 0xC000_0101u32, in("eax") a as u32, in("edx") (a >> 32) as u32, options(nostack));
    // GS-Basis fuer Programme (wird beim Wechsel nach Ring 3 per swapgs getauscht)
    asm!("wrmsr", in("ecx") 0xC000_0102u32, in("eax") 0u32, in("edx") 0u32, options(nostack));
    // Ausfuehrungsschutz (NX) einschalten, wenn der Prozessor ihn kann
    let r = core::arch::x86_64::__cpuid(0x8000_0001);
    if r.edx & (1 << 20) != 0 {
        let (lo, hi): (u32, u32);
        asm!("rdmsr", in("ecx") 0xC000_0080u32, out("eax") lo, out("edx") hi, options(nostack));
        asm!("wrmsr", in("ecx") 0xC000_0080u32, in("eax") lo | (1 << 11), in("edx") hi, options(nostack));
        if cpu == 0 { crate::memory::NX_ON.store(true, core::sync::atomic::Ordering::Relaxed); }
    }
    crate::security::init_cpu(cpu);
}

/// Nummer des Kerns, auf dem dieser Code gerade laeuft
#[inline]
pub fn cpu_id() -> usize {
    let id: u32;
    unsafe { asm!("mov {:e}, gs:[0]", out(reg) id, options(nostack, readonly, preserves_flags)) };
    id as usize
}

pub fn percpu() -> &'static mut PerCpu {
    unsafe { &mut *core::ptr::addr_of_mut!(PERCPU[cpu_id()]) }
}

/// Spinlock: sperrt Interrupts auf diesem Kern und wartet aktiv auf die Sperre.
pub struct SpinLock {
    locked: AtomicBool,
    owner: AtomicU32,
}

pub struct Guard<'a> {
    lock: &'a SpinLock,
    irq: bool,
}

impl SpinLock {
    pub const fn new() -> Self {
        SpinLock { locked: AtomicBool::new(false), owner: AtomicU32::new(u32::MAX) }
    }

    pub fn lock(&self) -> Guard<'_> {
        let flags: u64;
        unsafe { asm!("pushfq", "pop {}", "cli", out(reg) flags) };
        while self.locked.compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed).is_err() {
            while self.locked.load(Ordering::Relaxed) {
                core::hint::spin_loop();
            }
        }
        self.owner.store(cpu_id() as u32, Ordering::Relaxed);
        Guard { lock: self, irq: flags & 0x200 != 0 }
    }

    /// Haelt dieser Kern die Sperre gerade?
    pub fn held_by_me(&self) -> bool {
        self.locked.load(Ordering::Relaxed) && self.owner.load(Ordering::Relaxed) == cpu_id() as u32
    }
}

impl Drop for Guard<'_> {
    fn drop(&mut self) {
        self.lock.owner.store(u32::MAX, Ordering::Relaxed);
        self.lock.locked.store(false, Ordering::Release);
        if self.irq {
            unsafe { asm!("sti", options(nomem, nostack)) };
        }
    }
}
