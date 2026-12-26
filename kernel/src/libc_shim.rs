//! Kleine Anpassungsschicht fuer Bibliotheken, die fuer Linux uebersetzt werden
//! (wir bauen mit dem linux-gnu-Ziel, aber ohne Linux).
//!
//! Wichtig ist nur eines: Zufallszahlen fuer die Verschluesselung. Die Krypto-
//! Bibliotheken holen sie ueber `getrandom` -> Linux-Systemaufruf 318. Den
//! beantworten wir hier mit echten Zufallszahlen aus dem Prozessor (RDSEED/RDRAND).
//! Alles andere (Dateien, Threads) wird nie gebraucht und meldet nur "geht nicht".

use core::sync::atomic::{AtomicU64, Ordering};

static mut ERRNO: i32 = 0;
const ENOSYS: i32 = 38;
const SYS_GETRANDOM: i64 = 318;

fn cpuid(leaf: u32, sub: u32) -> (u32, u32, u32, u32) {
    let (a, b, c, d): (u32, u32, u32, u32);
    unsafe {
        core::arch::asm!("push rbx", "cpuid", "mov {0:e}, ebx", "pop rbx",
            out(reg) b, inout("eax") leaf => a, inout("ecx") sub => c, out("edx") d, options(nostack));
    }
    (a, b, c, d)
}

fn has_rdrand() -> bool { cpuid(1, 0).2 & (1 << 30) != 0 }
fn has_rdseed() -> bool { cpuid(0, 0).0 >= 7 && cpuid(7, 0).1 & (1 << 18) != 0 }

fn rdseed() -> Option<u64> {
    for _ in 0..64 {
        let (v, ok): (u64, u8);
        unsafe { core::arch::asm!("rdseed {0}", "setc {1}", out(reg) v, out(reg_byte) ok, options(nomem, nostack)) };
        if ok != 0 { return Some(v); }
        core::hint::spin_loop();
    }
    None
}

fn rdrand() -> Option<u64> {
    for _ in 0..16 {
        let (v, ok): (u64, u8);
        unsafe { core::arch::asm!("rdrand {0}", "setc {1}", out(reg) v, out(reg_byte) ok, options(nomem, nostack)) };
        if ok != 0 { return Some(v); }
    }
    None
}

/// Notloesung ohne RDRAND (sehr alte CPUs, manche Emulatoren): Zeitmess-Rauschen
/// mehrerer TSC-Lesungen, durch eine starke Mischfunktion gezogen.
static MIX: AtomicU64 = AtomicU64::new(0x6A09_E667_F3BC_C908);

fn jitter() -> u64 {
    let mut acc = MIX.load(Ordering::Relaxed);
    for _ in 0..32 {
        let a = crate::arch::rdtsc();
        for _ in 0..((a & 7) + 1) { core::hint::spin_loop(); }
        let b = crate::arch::rdtsc();
        acc ^= b.wrapping_sub(a).rotate_left((b & 63) as u32) ^ b;
        // splitmix64-Schritt
        acc = acc.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = acc;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        acc = z ^ (z >> 31);
    }
    MIX.store(acc, Ordering::Relaxed);
    acc
}

/// ChaCha20-Block (RFC 8439)
fn chacha_block(key: &[u32; 8], ctr: u32, nonce: &[u32; 3]) -> [u8; 64] {
    let mut s = [0u32; 16];
    s[..4].copy_from_slice(&[0x6170_7865, 0x3320_646e, 0x7962_2d32, 0x6b20_6574]);
    s[4..12].copy_from_slice(key);
    s[12] = ctr;
    s[13..].copy_from_slice(nonce);
    let start = s;
    fn q(s: &mut [u32; 16], a: usize, b: usize, c: usize, d: usize) {
        s[a] = s[a].wrapping_add(s[b]); s[d] = (s[d] ^ s[a]).rotate_left(16);
        s[c] = s[c].wrapping_add(s[d]); s[b] = (s[b] ^ s[c]).rotate_left(12);
        s[a] = s[a].wrapping_add(s[b]); s[d] = (s[d] ^ s[a]).rotate_left(8);
        s[c] = s[c].wrapping_add(s[d]); s[b] = (s[b] ^ s[c]).rotate_left(7);
    }
    for _ in 0..10 {
        q(&mut s, 0, 4, 8, 12); q(&mut s, 1, 5, 9, 13); q(&mut s, 2, 6, 10, 14); q(&mut s, 3, 7, 11, 15);
        q(&mut s, 0, 5, 10, 15); q(&mut s, 1, 6, 11, 12); q(&mut s, 2, 7, 8, 13); q(&mut s, 3, 4, 9, 14);
    }
    let mut o = [0u8; 64];
    for k in 0..16 { o[k * 4..k * 4 + 4].copy_from_slice(&s[k].wrapping_add(start[k]).to_le_bytes()); }
    o
}

static POOL_LOCK: crate::sync::SpinLock = crate::sync::SpinLock::new();
/// Geheimer Zustand: jeder Aufruf mischt frischen Hardware-Zufall dazu und ersetzt ihn danach.
/// Fruehere Ausgaben lassen sich so auch mit dem jetzigen Zustand nicht zurueckrechnen.
static mut POOL: [u32; 8] = [0; 8];

/// Puffer mit Zufallszahlen fuellen. Die Hardware liefert den Startwert (256 Bit je Aufruf), den
/// Rest ChaCha20: schnell genug, um auch grosse Puffer bei gesperrten Interrupts zu fuellen.
pub fn fill_random(buf: &mut [u8]) {
    let seed = has_rdseed();
    let rand = has_rdrand();
    let mut fresh = [0u32; 8];
    for w in fresh.chunks_mut(2) {
        let v = if seed { rdseed() } else { None }.or_else(|| if rand { rdrand() } else { None }).unwrap_or(0) ^ jitter();
        w.copy_from_slice(&[v as u32, (v >> 32) as u32]);
    }
    let mut key = [0u32; 8];
    {
        let _g = POOL_LOCK.lock();
        let pool = unsafe { &mut *core::ptr::addr_of_mut!(POOL) };
        for (p, f) in pool.iter_mut().zip(fresh) { *p ^= f; }
        let b = chacha_block(pool, 0, &[0x5254_534f, 0, 0]);
        let w = |k: usize| u32::from_le_bytes([b[k * 4], b[k * 4 + 1], b[k * 4 + 2], b[k * 4 + 3]]);
        for k in 0..8 { pool[k] = w(k); key[k] = w(k + 8); }
    }
    for (n, chunk) in buf.chunks_mut(64).enumerate() {
        let b = chacha_block(&key, n as u32, &[(n as u64 >> 32) as u32, 0, 0]);
        chunk.copy_from_slice(&b[..chunk.len()]);
    }
}

/// Woher die Zufallszahlen kommen (fuer das Boot-Protokoll)
pub fn random_source() -> &'static str {
    if has_rdseed() { "RDSEED" } else if has_rdrand() { "RDRAND" } else { "Zeitmess-Rauschen" }
}

#[no_mangle]
pub unsafe extern "C" fn syscall(n: i64, a: i64, b: i64, _c: i64, _d: i64, _e: i64, _f: i64) -> i64 {
    if n == SYS_GETRANDOM {
        let len = b as usize;
        if len > 0 { fill_random(core::slice::from_raw_parts_mut(a as *mut u8, len)); }
        return len as i64;
    }
    ERRNO = ENOSYS;
    -1
}

#[no_mangle]
pub unsafe extern "C" fn getrandom(buf: *mut u8, len: usize, _flags: u32) -> isize {
    if len > 0 { fill_random(core::slice::from_raw_parts_mut(buf, len)); }
    len as isize
}

#[no_mangle]
pub unsafe extern "C" fn __errno_location() -> *mut i32 { core::ptr::addr_of_mut!(ERRNO) }

#[no_mangle]
pub unsafe extern "C" fn open(_p: *const u8, _f: i32, _m: i32) -> i32 { ERRNO = ENOSYS; -1 }
#[no_mangle]
pub unsafe extern "C" fn read(_fd: i32, _b: *mut u8, _n: usize) -> isize { ERRNO = ENOSYS; -1 }
#[no_mangle]
pub unsafe extern "C" fn close(_fd: i32) -> i32 { 0 }
#[no_mangle]
pub unsafe extern "C" fn poll(_p: *mut u8, _n: u64, _t: i32) -> i32 { ERRNO = ENOSYS; -1 }
#[no_mangle]
pub unsafe extern "C" fn pthread_mutex_lock(_m: *mut u8) -> i32 { 0 }
#[no_mangle]
pub unsafe extern "C" fn pthread_mutex_unlock(_m: *mut u8) -> i32 { 0 }
#[no_mangle]
pub unsafe extern "C" fn __xpg_strerror_r(_e: i32, buf: *mut u8, len: usize) -> i32 {
    if len > 0 { *buf = 0; }
    0
}
#[no_mangle]
pub unsafe extern "C" fn strlen(s: *const u8) -> usize {
    let mut n = 0;
    while *s.add(n) != 0 { n += 1; }
    n
}
#[no_mangle]
pub extern "C" fn fma(a: f64, b: f64, c: f64) -> f64 { libm::fma(a, b, c) }
#[no_mangle]
pub extern "C" fn fmaf(a: f32, b: f32, c: f32) -> f32 { libm::fmaf(a, b, c) }
