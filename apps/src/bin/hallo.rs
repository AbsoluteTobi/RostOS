//! hallo.rapp – zeigt, was ein RostOS-Programm kann:
//! Text ausgeben, Dateien schreiben und lesen, rechnen, schlafen.
#![no_std]
#![no_main]

use rapp::*;

fn is_prime(n: u32) -> bool {
    if n < 2 { return false; }
    let mut d = 2;
    while d * d <= n {
        if n % d == 0 { return false; }
        d += 1;
    }
    true
}

#[no_mangle]
pub extern "C" fn _start() -> ! {
    println!("Hallo aus einem echten RostOS-Programm!");
    println!("Ich laufe in Ring 3 mit eigenem Adressraum.");
    println!("RostOS läuft seit {} Sekunden.", time_ms() / 1000);

    let text = "Diese Datei hat hallo.rapp geschrieben.\n";
    if file_write("/hallo.txt", text.as_bytes()) {
        println!("Datei /hallo.txt geschrieben.");
    }
    let mut buf = [0u8; 128];
    if let Some(n) = file_read("/hallo.txt", &mut buf) {
        println!("Wieder gelesen: {}", core::str::from_utf8(&buf[..n]).unwrap_or("?").trim_end());
    }

    let t = time_ms();
    let count = (2..50_000u32).filter(|&n| is_prime(n)).count();
    println!("Primzahlen unter 50000: {} (in {} ms)", count, time_ms() - t);

    for i in (1..=3).rev() {
        println!("Ende in {} ...", i);
        sleep(400);
    }
    println!("Tschüss!");
    exit(0)
}
