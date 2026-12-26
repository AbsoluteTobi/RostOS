//! Hintergrund-Tasks, die zeigen, dass Multitasking funktioniert.

extern crate alloc;

use crate::sched;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};

pub static PRIMES_FOUND: AtomicU64 = AtomicU64::new(0);
pub static LARGEST_PRIME: AtomicU64 = AtomicU64::new(0);
pub static MEMTESTS_OK: AtomicU64 = AtomicU64::new(0);
pub static MEMTESTS_FAIL: AtomicU64 = AtomicU64::new(0);

/// Rechnet ununterbrochen Primzahlen aus (nutzt freie CPU-Zeit)
pub fn primes() {
    let mut n: u64 = 2;
    loop {
        let mut prime = n >= 2;
        let mut d = 2;
        while d * d <= n {
            if n % d == 0 { prime = false; break; }
            d += 1;
        }
        if prime {
            PRIMES_FOUND.fetch_add(1, Ordering::Relaxed);
            LARGEST_PRIME.store(n, Ordering::Relaxed);
        }
        n += 1;
    }
}

/// Testet den Heap unter Taskwechseln: reservieren, beschreiben, pruefen, freigeben
pub fn memtest() {
    let mut seed: u64 = 0x1234_5678;
    loop {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        let len = 1024 + (seed % (256 * 1024)) as usize;
        let pattern = (seed >> 24) as u8;
        let mut v: Vec<u8> = Vec::with_capacity(len);
        for i in 0..len {
            v.push(pattern.wrapping_add(i as u8));
        }
        sched::yield_now(); // absichtlich unterbrechen lassen
        let ok = v.iter().enumerate().all(|(i, &b)| b == pattern.wrapping_add(i as u8));
        if ok {
            MEMTESTS_OK.fetch_add(1, Ordering::Relaxed);
        } else {
            MEMTESTS_FAIL.fetch_add(1, Ordering::Relaxed);
        }
        drop(v);
        sched::sleep_ms(20);
    }
}

/// Arbeits-Task (per Taste N im Monitor startbar): verbraucht CPU-Zeit
pub fn worker() {
    let mut x: u64 = 0;
    loop {
        for _ in 0..10_000 {
            x = core::hint::black_box(x.wrapping_mul(6364136223846793005).wrapping_add(1));
        }
    }
}

/// Absichtlicher Absturz: liest von einer nicht vorhandenen Adresse
pub fn crasher() {
    sched::sleep_ms(300);
    unsafe {
        core::ptr::read_volatile(0x0000_7000_DEAD_0000 as *const u64);
    }
}

/// Absichtlicher Stack-Ueberlauf: endlose Rekursion mit grossen lokalen Daten.
/// Die Schutzseite am Stack-Ende faengt das ab, nur dieser Task wird beendet.
pub fn stack_hog() {
    fn recurse(depth: u64) -> u64 {
        let mut buf = [0u8; 4096];
        buf[(depth % 4096) as usize] = depth as u8;
        let b = core::hint::black_box(&mut buf);
        recurse(depth + 1) + b[0] as u64
    }
    sched::sleep_ms(200);
    core::hint::black_box(recurse(0));
}
