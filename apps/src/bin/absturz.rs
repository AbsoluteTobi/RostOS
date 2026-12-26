//! absturz.rapp – stuerzt absichtlich ab. RostOS beendet nur dieses
//! Programm, alles andere laeuft weiter.
#![no_std]
#![no_main]

use rapp::*;

#[no_mangle]
pub extern "C" fn _start() -> ! {
    println!("Ich bin ein fehlerhaftes Programm.");
    println!("Ich versuche jetzt, in den Speicher des Kernels zu schreiben ...");
    sleep(500);
    unsafe { core::ptr::write_volatile(0x10_0000 as *mut u64, 0xDEAD_BEEF) };
    println!("Das hätte nicht klappen dürfen!");
    exit(1)
}
