//! Echtzeituhr (CMOS-RTC): Datum und Uhrzeit.

use crate::arch::{inb, outb};

#[derive(Clone, Copy, Default)]
pub struct DateTime {
    pub sec: u8,
    pub min: u8,
    pub hour: u8,
    pub day: u8,
    pub month: u8,
    pub year: u16,
}

fn cmos(reg: u8) -> u8 {
    unsafe {
        outb(0x70, reg);
        inb(0x71)
    }
}

fn raw() -> [u8; 6] {
    for _ in 0..100_000 {
        if cmos(0x0A) & 0x80 == 0 { break; }
    }
    [cmos(0x00), cmos(0x02), cmos(0x04), cmos(0x07), cmos(0x08), cmos(0x09)]
}

pub fn read() -> DateTime {
    let mut a = raw();
    loop {
        let b = raw();
        if a == b { break; }
        a = b;
    }
    let status_b = cmos(0x0B);
    let bcd = |v: u8| if status_b & 0x04 == 0 { (v & 0x0F) + (v >> 4) * 10 } else { v };
    let pm = a[2] & 0x80 != 0;
    let mut hour = bcd(a[2] & 0x7F);
    if status_b & 0x02 == 0 {
        // 12-Stunden-Modus
        hour %= 12;
        if pm { hour += 12; }
    }
    DateTime {
        sec: bcd(a[0]),
        min: bcd(a[1]),
        hour,
        day: bcd(a[3]),
        month: bcd(a[4]),
        year: 2000 + bcd(a[5]) as u16,
    }
}

/// 0 = Montag ... 6 = Sonntag
pub fn weekday(y: u16, m: u8, d: u8) -> u8 {
    const T: [i32; 12] = [0, 3, 2, 5, 0, 3, 5, 1, 4, 6, 2, 4];
    let mut y = y as i32;
    if m < 3 { y -= 1; }
    let w = (y + y / 4 - y / 100 + y / 400 + T[(m as usize - 1) % 12] + d as i32) % 7; // 0 = Sonntag
    ((w + 6) % 7) as u8
}

pub fn days_in_month(y: u16, m: u8) -> u8 {
    match m {
        2 => if (y % 4 == 0 && y % 100 != 0) || y % 400 == 0 { 29 } else { 28 },
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

pub const WEEKDAYS: [&str; 7] = ["Mo", "Di", "Mi", "Do", "Fr", "Sa", "So"];
pub const WEEKDAYS_LONG: [&str; 7] = ["Montag", "Dienstag", "Mittwoch", "Donnerstag", "Freitag", "Samstag", "Sonntag"];
pub const MONTHS: [&str; 12] = [
    "Jänner", "Februar", "März", "April", "Mai", "Juni", "Juli", "August",
    "September", "Oktober", "November", "Dezember",
];
