//! Test des Update-Wegs auf dem Entwicklungsrechner: bindet den ECHTEN Quelltext kernel/src/update.rs
//! ein und spielt Angriffe durch. "GitHub" ist hier ein Ordner, die Laufwerke liegen im Speicher.
//! Aufruf nur ueber test.sh (legt Wegwerf-Schluessel und Pakete an).
#![allow(dead_code, static_mut_refs)]
extern crate alloc;

#[path = "../../../kernel/src/update.rs"]
mod update;

pub mod sched {
    pub const PRIO_BACKGROUND: u8 = 0;
    pub fn sleep_ms(_: u64) {}
    // Auftraege sofort ausfuehren
    pub fn spawn_ex(_: &'static str, f: fn(), _: bool, _: u8) { f() }
}
pub mod arch { pub fn without_interrupts<R>(f: impl FnOnce() -> R) -> R { f() } }
pub mod klog { pub fn log(_: &str) {} pub fn placeholder() -> Vec<u8> { vec![b' '; 1024] } }
pub mod net { pub fn has_ip() -> bool { true } }
pub mod desktop { pub fn notify(_: String) {} }
pub mod fs {
    pub fn read(_: &str) -> Result<Vec<u8>, &'static str> { Err("") }
    pub fn write(_: &str, _: &[u8]) -> Result<(), &'static str> { Ok(()) }
    pub fn exists(_: &str) -> bool { true }
    pub fn mkdir(_: &str) -> Result<(), &'static str> { Ok(()) }
}
pub mod install {
    pub const ESP_START: u64 = 16384;
    pub const ESP_SECTORS: u64 = 98304;
    /// Der Inhalt zaehlt hier nicht, nur ob ueberhaupt geschrieben wird
    pub fn build_fat32(f: &[(&str, &[u8])]) -> Vec<u8> { let mut v = f[1].1.to_vec(); v.resize(4096 * 64, 0); v }
}
pub mod http {
    pub struct R { pub status: u16, pub status_line: String, pub body: Vec<u8> }
    pub static mut DIR: String = String::new();
    pub fn fetch(u: &str) -> Result<R, String> {
        let p = unsafe { DIR.clone() } + "/" + u.rsplit('/').next().unwrap();
        Ok(match std::fs::read(p) { Ok(b) => R { status: 200, status_line: "200".into(), body: b }, Err(_) => R { status: 404, status_line: "404".into(), body: vec![] } })
    }
}
pub mod blk {
    pub const PART_ROSTFS: u8 = 0x7F;
    pub struct Info { pub kind: &'static str, pub model: String, pub sectors: u64 }
    pub struct Dev { pub data: Vec<u8>, pub writes: Vec<(u64, u64)> }
    pub static mut DEV: Vec<Dev> = Vec::new();
    impl Dev {
        pub fn read(&mut self, l: u64, b: &mut [u8]) -> Result<(), &'static str> { let o = l as usize * 512; b.copy_from_slice(self.data.get(o..o + b.len()).ok_or("Ende")?); Ok(()) }
        pub fn write(&mut self, l: u64, b: &[u8]) -> Result<(), &'static str> {
            assert!(b.len() % 512 == 0);
            let o = l as usize * 512; self.writes.push((l, b.len() as u64 / 512));
            self.data.get_mut(o..o + b.len()).ok_or("Ende")?.copy_from_slice(b); Ok(())
        }
        pub fn flush(&mut self) -> Result<(), &'static str> { Ok(()) }
    }
    pub fn info(i: usize) -> Option<Info> { with(i, |d| Info { kind: "USB", model: "Test".into(), sectors: d.data.len() as u64 / 512 }) }
    pub fn all() -> Vec<Info> { (0..unsafe { DEV.len() }).filter_map(info).collect() }
    pub fn with<R>(i: usize, f: impl FnOnce(&mut Dev) -> R) -> Option<R> { unsafe { DEV.get_mut(i) }.map(f) }
}

const DATEN: u64 = 16384 + 98304; // Beginn der Datenpartition

/// Laufwerk 0: RostOS-Installation mit Daten. Laufwerk 1: fremde Platte (Windows)
fn platten() {
    let mut d = vec![0u8; 80 << 20];
    d[510] = 0x55; d[511] = 0xAA; d[4088..4092].copy_from_slice(b"RKSC");
    let mut part = |k: usize, kind: u8, start: u64, n: u64| { let e = 446 + k * 16; d[e + 4] = kind; d[e + 8..e + 12].copy_from_slice(&(start as u32).to_le_bytes()); d[e + 12..e + 16].copy_from_slice(&(n as u32).to_le_bytes()); };
    part(0, 0xEF, 16384, 98304); part(1, 0x7F, DATEN, 40000);
    for (i, b) in d[DATEN as usize * 512..].iter_mut().enumerate() { *b = (i % 251) as u8; }
    let mut w = vec![0x57u8; 4 << 20]; w[510] = 0x55; w[511] = 0xAA;
    unsafe { blk::DEV = vec![blk::Dev { data: d, writes: vec![] }, blk::Dev { data: w, writes: vec![] }]; }
}

fn main() {
    let basis = std::env::args().nth(1).expect("Ordner");
    let mut fehler = 0;
    // (Ordner, soll installiert werden?)
    let faelle = [("gut", true), ("unsigniert", false), ("falscher-schluessel", false), ("text-geaendert", false), ("build-hochgesetzt", false),
        ("paket-geaendert", false), ("paket-alt-text-neu", false), ("aelter", false), ("sig-kaputt", false), ("sig-doppelt", false), ("leer", false), ("muell", false)];
    println!("System nimmt nur signierte Updates an: {}", update::signed_only());
    if !update::signed_only() { println!("[FEHLER] kein Schluessel eingebaut"); std::process::exit(1); }
    for (name, soll) in faelle {
        unsafe { http::DIR = format!("{basis}/{name}"); }
        platten();
        let vorher: Vec<u8> = unsafe { blk::DEV[0].data[DATEN as usize * 512..].to_vec() };
        update::start_check();
        let m1 = update::message();
        update::start_install();
        let (st, m2) = (update::state(), update::message());
        let (w0, w1) = unsafe { (blk::DEV[0].writes.len(), blk::DEV[1].writes.len()) };
        let ist = st == update::DONE && w0 > 0;
        let daten = unsafe { blk::DEV[0].data[DATEN as usize * 512..] == vorher[..] };
        let ok = ist == soll && (soll || w0 == 0) && w1 == 0 && daten;
        if !ok { fehler += 1; }
        println!("{} {:<22} {} | {}", if ok { "[ok]    " } else { "[FEHLER]" }, name, m1, if m1 == m2 { "" } else { &m2 });
    }
    println!("{}", if fehler == 0 { "Alle Angriffe abgewehrt, Datenpartition und fremde Platte unberuehrt.".to_string() } else { format!("{fehler} Fehler") });
    std::process::exit((fehler != 0) as i32);
}
