//! Die Speicherfunktionen, die der Rust-Compiler erwartet.
//! Mit `rep movsb`/`rep stosb` geschrieben, damit LLVM sie nicht
//! in Aufrufe an sich selbst umwandelt.

use core::arch::asm;

#[no_mangle]
pub unsafe extern "C" fn memcpy(dest: *mut u8, src: *const u8, n: usize) -> *mut u8 {
    // Grosse, ausgerichtete Bloecke in 8-Byte-Schritten (schneller auf aelteren CPUs)
    if n >= 64 && (dest as usize | src as usize) & 7 == 0 {
        let q = n / 8;
        asm!("rep movsq",
            inout("rcx") q => _, inout("rdi") dest => _, inout("rsi") src => _,
            options(nostack, preserves_flags));
        let done = q * 8;
        if done == n { return dest; }
        asm!("rep movsb",
            inout("rcx") n - done => _, inout("rdi") dest.add(done) => _, inout("rsi") src.add(done) => _,
            options(nostack, preserves_flags));
        return dest;
    }
    asm!("rep movsb",
        inout("rcx") n => _, inout("rdi") dest => _, inout("rsi") src => _,
        options(nostack, preserves_flags));
    dest
}

#[no_mangle]
pub unsafe extern "C" fn memset(dest: *mut u8, c: i32, n: usize) -> *mut u8 {
    asm!("rep stosb",
        inout("rcx") n => _, inout("rdi") dest => _, in("al") c as u8,
        options(nostack, preserves_flags));
    dest
}

#[no_mangle]
pub unsafe extern "C" fn memmove(dest: *mut u8, src: *const u8, n: usize) -> *mut u8 {
    if (dest as usize) <= (src as usize) || (dest as usize) >= (src as usize) + n {
        memcpy(dest, src, n)
    } else {
        // rueckwaerts kopieren
        asm!("std", "rep movsb", "cld",
            inout("rcx") n => _,
            inout("rdi") dest.add(n - 1) => _,
            inout("rsi") src.add(n - 1) => _,
            options(nostack));
        dest
    }
}

#[no_mangle]
pub unsafe extern "C" fn memcmp(a: *const u8, b: *const u8, n: usize) -> i32 {
    let mut i = 0;
    while i < n {
        let x = core::ptr::read_volatile(a.add(i));
        let y = core::ptr::read_volatile(b.add(i));
        if x != y {
            return x as i32 - y as i32;
        }
        i += 1;
    }
    0
}

#[no_mangle]
pub unsafe extern "C" fn bcmp(a: *const u8, b: *const u8, n: usize) -> i32 {
    memcmp(a, b, n)
}

/// Wird von der vorkompilierten Standardbibliothek referenziert, aber bei
/// `panic = "abort"` nie aufgerufen.
#[no_mangle]
pub extern "C" fn _Unwind_Resume() -> ! {
    crate::arch::halt_forever()
}
