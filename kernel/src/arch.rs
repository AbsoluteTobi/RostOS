//! Hardwarenahe Funktionen: Ports, Zeitmessung, Zufall, Neustart.

use core::arch::asm;

#[inline]
pub unsafe fn inb(port: u16) -> u8 {
    let v: u8;
    asm!("in al, dx", out("al") v, in("dx") port, options(nomem, nostack, preserves_flags));
    v
}

#[inline]
pub unsafe fn outb(port: u16, v: u8) {
    asm!("out dx, al", in("dx") port, in("al") v, options(nomem, nostack, preserves_flags));
}

#[inline]
pub fn rdtsc() -> u64 {
    unsafe { core::arch::x86_64::_rdtsc() }
}

pub fn halt_forever() -> ! {
    loop {
        unsafe { asm!("cli", "hlt", options(nomem, nostack)) }
    }
}

/// Startet den PC neu (ueber den Tastatur-Controller).
pub fn reboot() -> ! {
    crate::fs::sync();
    unsafe {
        while inb(0x64) & 0x02 != 0 {}
        outb(0x64, 0xFE);
    }
    halt_forever()
}

/// Womit der TSC gemessen wurde (fuer das Boot-Protokoll)
pub static mut TSC_SOURCE: &str = "?";

/// TSC-Ticks pro Millisekunde bestimmen. Ausweichkette, weil viele neuere PCs
/// den alten PIT-Zeitgeber zum Stromsparen abschalten:
///   1. PIT (Kanal 2), 2. CPUID (Takt laut Prozessor), 3. ACPI-PM-Timer
pub fn calibrate_tsc() -> u64 {
    let ok = |t: u64| (100_000..=10_000_000).contains(&t); // 100 MHz .. 10 GHz
    let (t, src) = if let Some(t) = pit_tsc().filter(|&t| ok(t)) {
        (t, "PIT")
    } else if let Some(t) = cpuid_tsc().filter(|&t| ok(t)) {
        (t, "CPUID")
    } else if let Some(t) = pm_timer_tsc().filter(|&t| ok(t)) {
        (t, "ACPI-PM-Timer")
    } else {
        (2_000_000, "geschätzt (2 GHz)")
    };
    unsafe { TSC_SOURCE = src };
    t
}

/// PIT Kanal 2: ~10 ms abwarten. None, wenn der PIT nicht laeuft.
fn pit_tsc() -> Option<u64> {
    unsafe {
        let v = inb(0x61);
        outb(0x61, (v & 0xFD) | 0x01); // Gate an, Lautsprecher aus
        outb(0x43, 0b1011_0000); // Kanal 2, lo/hi, Modus 0
        let count: u16 = 11932; // 1.193182 MHz * 10 ms
        outb(0x42, count as u8);
        outb(0x42, (count >> 8) as u8);
        let v = inb(0x61);
        outb(0x61, v & 0xFE);
        outb(0x61, v | 0x01);
        let t0 = rdtsc();
        let mut guard: u64 = 0;
        while inb(0x61) & 0x20 == 0 {
            guard += 1;
            if guard > 3_000_000 { return None; } // PIT abgeschaltet
        }
        let ticks = (rdtsc() - t0) / 10;
        if ticks == 0 { None } else { Some(ticks) }
    }
}

fn cpuid(leaf: u32) -> (u32, u32, u32, u32) {
    let (a, b, c, d): (u32, u32, u32, u32);
    unsafe {
        core::arch::asm!("push rbx", "cpuid", "mov {0:e}, ebx", "pop rbx",
            out(reg) b, inout("eax") leaf => a, inout("ecx") 0u32 => c, out("edx") d, options(nostack));
    }
    (a, b, c, d)
}

/// Intel: TSC-Takt aus CPUID 0x15 (Quarz * Verhaeltnis) bzw. 0x16 (Grundtakt)
fn cpuid_tsc() -> Option<u64> {
    let max = cpuid(0).0;
    if max >= 0x15 {
        let (den, num, crystal, _) = cpuid(0x15);
        if den != 0 && num != 0 && crystal != 0 {
            return Some(crystal as u64 * num as u64 / den as u64 / 1000);
        }
    }
    if max >= 0x16 {
        let base_mhz = cpuid(0x16).0 & 0xFFFF;
        if base_mhz != 0 { return Some(base_mhz as u64 * 1000); }
    }
    None
}

/// ACPI-PM-Timer (3,579545 MHz): 10 ms abwarten
fn pm_timer_tsc() -> Option<u64> {
    let (port, wide) = crate::acpi::pm_timer()?;
    let mask: u32 = if wide { u32::MAX } else { 0x00FF_FFFF };
    let read = || unsafe {
        let v: u32;
        core::arch::asm!("in eax, dx", out("eax") v, in("dx") port, options(nomem, nostack));
        v & mask
    };
    let start = read();
    let t0 = rdtsc();
    let mut guard = 0u64;
    loop {
        let now = read();
        let elapsed = now.wrapping_sub(start) & mask;
        if elapsed >= 35_795 { break; }
        guard += 1;
        if guard > 20_000_000 { return None; }
    }
    Some((rdtsc() - t0) / 10)
}

/// Bildrate-Steuerung auf Basis des TSC.
pub struct Clock {
    tpms: u64,
    frame_ticks: u64,
    next: u64,
    pub frames: u64,
    /// Ende des letzten Wartens (= Beginn der Arbeit am naechsten Bild)
    work_start: u64,
}

impl Clock {
    pub fn new(tpms: u64, fps: u64) -> Self {
        let frame_ticks = tpms * 1000 / fps;
        Clock { tpms, frame_ticks, next: rdtsc() + frame_ticks, frames: 0, work_start: rdtsc() }
    }

    /// Bildrate aendern (z. B. weniger Bilder im Leerlauf)
    pub fn set_fps(&mut self, fps: u64) {
        let ft = self.tpms * 1000 / fps.max(1);
        if ft != self.frame_ticks { self.frame_ticks = ft; self.next = rdtsc() + ft; }
    }

    pub fn wait_next_frame(&mut self) {
        // Ist der Rechner zu langsam fuer die Bildrate (z. B. ein Kern in einer VM), wuerde die
        // Oberflaeche (hoechste Prioritaet) alles andere aushungern. Dann bekommen Programme,
        // die rechnen wollen, mindestens ein Drittel der Zeit.
        let start = rdtsc();
        if start >= self.next && crate::sched::normal_waiting() {
            let work_ms = (start - self.work_start) / self.tpms.max(1);
            crate::sched::sleep_ms((work_ms / 2).clamp(1, 50));
        }
        // Waehrend wir warten, duerfen Hintergrund-Tasks rechnen
        loop {
            let now = rdtsc();
            if now >= self.next {
                break;
            }
            if (self.next - now) > self.tpms + self.tpms / 4 {
                crate::sched::sleep_ms(1); // CPU abgeben bis zum naechsten Timer-Tick
            } else {
                core::hint::spin_loop(); // letzte Millisekunde exakt abwarten
            }
        }
        self.next += self.frame_ticks;
        let now = rdtsc();
        if now > self.next + self.frame_ticks * 4 {
            self.next = now + self.frame_ticks; // nicht "aufholen", wenn wir hinterherhinken
        }
        self.frames += 1;
        self.work_start = rdtsc();
    }

    pub fn tpms(&self) -> u64 {
        self.tpms
    }

    pub fn mhz(&self) -> u64 {
        self.tpms / 1000
    }
}

/// Xorshift-Zufallsgenerator.
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Rng(seed | 1)
    }
    pub fn next_u32(&mut self) -> u32 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        (x >> 32) as u32
    }
    /// Zufallszahl in 0..n
    pub fn range(&mut self, n: u32) -> u32 {
        if n == 0 { 0 } else { self.next_u32() % n }
    }
}

/// Code ohne Unterbrechung ausfuehren (Interrupts kurz aus, danach wie vorher)
#[inline]
pub fn without_interrupts<R>(f: impl FnOnce() -> R) -> R {
    let flags: u64;
    unsafe { asm!("pushfq", "pop {}", "cli", out(reg) flags) };
    let r = f();
    if flags & 0x200 != 0 {
        unsafe { asm!("sti", options(nomem, nostack)) };
    }
    r
}

pub fn enable_interrupts() {
    unsafe { asm!("sti", options(nomem, nostack)) };
}
