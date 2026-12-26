//! Schutzfunktionen des Prozessors einschalten und nachpruefen.
//!
//! - SMEP: der Kernel fuehrt nie Code aus dem Speicher eines Programms aus
//! - SMAP: der Kernel greift nie versehentlich auf den Speicher eines Programms zu
//! - UMIP: Programme koennen die Adressen der Kernel-Tabellen nicht auslesen
//! - IBRS: Sprungvorhersage des Kernels ist von Programmen nicht beeinflussbar (Spectre v2)
//! Den Schreib-/Ausfuehrungsschutz des Kernels selbst setzt memory::protect_kernel.

extern crate alloc;

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::arch::asm;
use core::sync::atomic::{AtomicU32, Ordering};

const UMIP: u64 = 1 << 11;
const SMEP: u64 = 1 << 20;
const SMAP: u64 = 1 << 21;
/// Auf Kern 0 eingeschaltet: Bit 0 SMEP, 1 SMAP, 2 UMIP, 3 IBRS
static ON: AtomicU32 = AtomicU32::new(0);

/// Auf jedem Kern beim Start
pub unsafe fn init_cpu(cpu: usize) {
    let id = |l, s| core::arch::x86_64::__cpuid_count(l, s);
    if id(0, 0).eax < 7 { return; }
    let f = id(7, 0);
    let mut bits = 0;
    let mut on = 0;
    if f.ebx & (1 << 7) != 0 { bits |= SMEP; on |= 1; }
    if f.ebx & (1 << 20) != 0 { bits |= SMAP; on |= 2; }
    if f.ecx & (1 << 2) != 0 { bits |= UMIP; on |= 4; }
    let mut cr4: u64;
    asm!("mov {}, cr4", out(reg) cr4, options(nostack));
    cr4 |= bits;
    asm!("mov cr4, {}", in(reg) cr4, options(nostack));
    // Nur die dauerhafte Variante (Enhanced IBRS, seit 2019): die alte waere bei jedem Aufruf teuer
    if f.edx & (1 << 26) != 0 && f.edx & (1 << 29) != 0 {
        let cap: u32;
        asm!("rdmsr", in("ecx") 0x10Au32, out("eax") cap, out("edx") _, options(nostack));
        if cap & 2 != 0 {
            asm!("wrmsr", in("ecx") 0x48u32, in("eax") 1u32, in("edx") 0u32, options(nostack));
            on |= 8;
        }
    }
    if cpu == 0 { ON.store(on, Ordering::Relaxed); }
}

// ------------------------------------------------------------------ Selbsttest
// Jeder Versuch laeuft in einem eigenen Task. Greift der Schutz, wird dieser Task beendet
// und RostOS laeuft weiter; sonst meldet er sich in SURVIVED.

static SURVIVED: AtomicU32 = AtomicU32::new(0);

fn t_text() {
    let p = t_text as *const () as *mut u8;
    unsafe { let b = core::ptr::read_volatile(p); core::ptr::write_volatile(p, b); }
    SURVIVED.fetch_or(1, Ordering::SeqCst);
}
fn t_rodata() {
    static R: [u64; 2] = [0x526F_7374, 0x4F53];
    let p = R.as_ptr() as *mut u64;
    unsafe { core::ptr::write_volatile(p, core::ptr::read_volatile(p)); }
    SURVIVED.fetch_or(2, Ordering::SeqCst);
}
fn t_idt() {
    let p = crate::idt::table_addr() as *mut u8;
    unsafe { let b = core::ptr::read_volatile(p); core::ptr::write_volatile(p, b); }
    SURVIVED.fetch_or(4, Ordering::SeqCst);
}
fn t_exec() {
    // "ret" im Datenspeicher des Kernels ausfuehren
    let code = alloc::vec![0xC3u8; 64];
    let f: extern "C" fn() = unsafe { core::mem::transmute(core::hint::black_box(code.as_ptr())) };
    f();
    SURVIVED.fetch_or(8, Ordering::SeqCst);
}
fn t_null() {
    let p = core::hint::black_box(8usize) as *const u64;
    unsafe { core::ptr::read_volatile(p); }
    SURVIVED.fetch_or(16, Ordering::SeqCst);
}
fn t_alias() {
    let bi = crate::boot_info();
    let base = if bi.kernel_base == 0 { crate::memory::LOW_ALIAS } else { bi.kernel_base };
    let p = (base + t_text as *const () as u64) as *mut u8;
    unsafe { let b = core::ptr::read_volatile(p); core::ptr::write_volatile(p, b); }
    SURVIVED.fetch_or(32, Ordering::SeqCst);
}

const TESTS: [(&str, fn()); 6] = [
    ("Kernel-Code überschreiben", t_text),
    ("Konstanten des Kernels überschreiben", t_rodata),
    ("Interrupt-Tabelle überschreiben", t_idt),
    ("Daten als Code ausführen", t_exec),
    ("Nullzeiger benutzen", t_null),
    ("Kernel-Code über die zweite Adresse überschreiben", t_alias),
];

/// Terminal-Befehl `sicherheit`: Zustand aller Schutzfunktionen, mit Probe aufs Exempel
pub fn report() -> Vec<String> {
    let on = ON.load(Ordering::Relaxed);
    let yes = |b: bool| if b { "[an] " } else { "[--] " };
    let mut v = Vec::new();
    v.push(format!("{}Ausführungsschutz (NX)", yes(crate::memory::NX_ON.load(Ordering::Relaxed))));
    for (i, t) in ["SMEP: Kernel führt keinen Programm-Code aus", "SMAP: Kernel fasst Programm-Speicher nicht direkt an",
        "UMIP: Kernel-Adressen bleiben geheim", "IBRS: Schutz vor Spectre v2"].iter().enumerate() {
        v.push(format!("{}{}{}", yes(on & (1 << i) != 0), t, if on & (1 << i) == 0 { " (kann dieser Prozessor nicht)" } else { "" }));
    }
    v.push(String::new());
    v.push(String::from("Angriffsversuche auf den Kernel:"));
    SURVIVED.store(0, Ordering::SeqCst);
    let before = crate::sched::CRASHES.load(Ordering::Relaxed);
    for (n, (_, f)) in TESTS.iter().enumerate() {
        crate::sched::spawn_ex("angriffstest", *f, true, crate::sched::PRIO_NORMAL);
        // warten, bis genau dieser Versuch beendet wurde oder durchkam
        for _ in 0..1000 {
            if crate::sched::CRASHES.load(Ordering::Relaxed) > before + n as u64 || SURVIVED.load(Ordering::SeqCst) & (1 << n) != 0 { break; }
            crate::sched::sleep_ms(2);
        }
    }
    let s = SURVIVED.load(Ordering::SeqCst);
    let stopped = crate::sched::CRASHES.load(Ordering::Relaxed) - before;
    for (i, (name, _)) in TESTS.iter().enumerate() {
        v.push(format!("{}{}", if s & (1 << i) == 0 { "[abgewehrt]  " } else { "[NICHT ABGEWEHRT]  " }, name));
    }
    v.push(format!("{} von {} Versuchen gestoppt", stopped, TESTS.len()));
    v
}
