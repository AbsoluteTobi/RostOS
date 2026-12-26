//! Sicherheitstest auf dem Entwicklungsrechner: bindet den ECHTEN Kernel-Quelltext (Netzwerk, HTTP,
//! Browser, RostFS) ein, ersetzt nur Hardware und Planer und fuettert ihn mit Angriffen und Datenmuell.
//! Ein Panic waere in RostOS ein stehender Rechner.
//!
//!   cd tools/fuzz && cargo run --release -- [Sekunden je Teil] [Startwert] [Teil]
#![allow(dead_code, static_mut_refs)]
extern crate alloc;

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

// ------------------------------------------------------------------ Ersatz fuer Kernel-Teile
pub mod idt { pub fn ticks() -> u64 { super::NOW.load(super::Relaxed) } }
static NOW: AtomicU64 = AtomicU64::new(5000);
pub mod sched {
    pub const PRIO_NORMAL: u8 = 0;
    pub fn yield_now() { super::NOW.fetch_add(1, super::Relaxed); }
    pub fn sleep_ms(n: u64) { super::NOW.fetch_add(n, super::Relaxed); }
    pub fn spawn_ex(_: &'static str, _: fn(), _: bool, _: u8) {}
}
pub mod klog { pub fn log(_: &str) {} }
pub mod desktop { pub fn notify(_: String) {} }
pub mod e1000 { pub const FRAME_BUF: usize = 2048; }
pub mod libc_shim {
    pub fn fill_random(b: &mut [u8]) { for x in b { *x = super::rnd(256) as u8; } }
}
pub mod memory {
    pub struct Stats { pub frames_free: u64 }
    pub fn stats() -> Stats { Stats { frames_free: 65536 } }
}
pub mod sync {
    pub struct SpinLock;
    impl SpinLock { pub const fn new() -> Self { SpinLock } pub fn lock(&self) {} }
}
pub mod arch { pub fn without_interrupts<R>(f: impl FnOnce() -> R) -> R { f() } }
pub mod rtc {
    pub struct DateTime { pub year: u16, pub month: u8, pub day: u8, pub hour: u8, pub min: u8, pub sec: u8 }
    pub fn read() -> DateTime { DateTime { year: 2026, month: 12, day: 26, hour: 1, min: 2, sec: 3 } }
}
pub mod font {
    pub fn width(s: &str, size: u16, _b: bool) -> i32 { s.chars().count() as i32 * size as i32 / 2 }
    pub fn width_f(s: &str, size: u16, _b: bool) -> f32 { s.chars().count() as f32 * size as f32 / 2.0 }
    pub fn line_metrics(size: u16) -> (i32, i32) { (size as i32, size as i32 * 5 / 4) }
    pub fn advances(s: &str, size: u16, _b: bool) -> Vec<f32> { s.chars().map(|_| size as f32 / 2.0).collect() }
}
pub mod tls {
    use crate::net::{Ip, TcpConn};
    pub struct TlsStream(TcpConn);
    impl TlsStream {
        pub fn connect(_: &str, ip: Ip, port: u16) -> Result<TlsStream, String> { TcpConn::connect(ip, port).map(TlsStream).map_err(String::from) }
        pub fn write_all(&mut self, d: &[u8]) -> Result<(), String> { self.0.write_all(d).map_err(String::from) }
        pub fn read(&mut self, b: &mut [u8], ms: u64) -> Result<usize, String> { self.0.read(b, ms).map_err(String::from) }
    }
}
pub mod blk {
    pub static mut RAM: Vec<u8> = Vec::new();
    #[derive(PartialEq)] pub enum Content { Blank, RostFSWhole, Other }
    pub const PART_ROSTFS: u8 = 0x7F;
    pub struct Info { pub model: String, pub sectors: u64, pub trim: bool }
    pub struct Part { pub kind: u8, pub start: u64, pub sectors: u64 }
    pub struct Dev;
    impl Dev {
        pub fn read(&mut self, l: u64, o: &mut [u8]) -> Result<(), &'static str> { let a = l as usize * 512; unsafe { o.copy_from_slice(RAM.get(a..a + o.len()).ok_or("aus")?); } Ok(()) }
        pub fn write(&mut self, l: u64, d: &[u8]) -> Result<(), &'static str> { let a = l as usize * 512; unsafe { RAM.get_mut(a..a + d.len()).ok_or("aus")?.copy_from_slice(d); } Ok(()) }
        pub fn flush(&mut self) -> Result<(), &'static str> { Ok(()) }
        pub fn trim(&mut self, _: &[(u64, u64)]) -> Result<(), &'static str> { Ok(()) }
    }
    pub fn with<R>(_: usize, f: impl FnOnce(&mut Dev) -> R) -> Option<R> { Some(f(&mut Dev)) }
    pub fn count() -> usize { 1 }
    pub fn info(_: usize) -> Option<Info> { Some(Info { model: String::new(), sectors: unsafe { RAM.len() as u64 / 512 }, trim: false }) }
    pub fn content(_: usize) -> Content { Content::Other }
    pub fn partitions(_: usize) -> Vec<Part> { Vec::new() }
    pub fn new_ram(_: usize) -> Dev { Dev }
    pub fn add(_: Dev) {}
}

#[path = "../../../kernel/src/net.rs"] pub mod net;
#[path = "../../../kernel/src/http.rs"] pub mod http;
#[path = "../../../kernel/src/fs.rs"] pub mod fs;
#[path = "../../../kernel/src/web/mod.rs"] pub mod web;

// ------------------------------------------------------------------ Zufall
static SEED: AtomicU64 = AtomicU64::new(1);
fn rnd(n: u64) -> u64 {
    let mut x = SEED.load(Relaxed);
    x ^= x << 13; x ^= x >> 7; x ^= x << 17;
    SEED.store(x, Relaxed);
    (x >> 16) % n
}
fn mutate(d: &mut Vec<u8>) {
    for _ in 0..1 + rnd(4) {
        if d.is_empty() { d.push(0); }
        let i = rnd(d.len() as u64) as usize;
        match rnd(7) {
            0 | 1 => d[i] = rnd(256) as u8,
            2 => d[i] ^= 1 << rnd(8),
            3 => d[i] = [0, 1, 0x7F, 0x80, 0xFF, 0xC0][rnd(6) as usize],
            4 => d.truncate(i),
            5 => { let c = d[i..].to_vec(); d.extend_from_slice(&c[..c.len().min(64)]); }
            _ => { let n = 1 + rnd(8); for _ in 0..n { d.insert(i, rnd(256) as u8); } }
        }
    }
}

// ------------------------------------------------------------------ Nachgebautes Netz
pub mod nic {
    use super::*;
    pub const GW: [u8; 4] = [10, 0, 2, 2];
    pub const ME: [u8; 4] = [10, 0, 2, 15];
    pub const WEB: [u8; 4] = [93, 184, 216, 34];
    const GWM: [u8; 6] = [2, 0, 0, 0, 0, 1];
    pub const MYM: [u8; 6] = [2, 0, 0, 0, 0, 9];
    pub static mut IN: Vec<Vec<u8>> = Vec::new();   // zum Kernel
    pub static mut OUT: Vec<Vec<u8>> = Vec::new();  // vom Kernel
    pub static mut BODY: Vec<u8> = Vec::new();      // Antwort des Webservers
    pub static mut DNS_BAD: bool = false;
    pub struct Nic;
    fn sum(d: &[u8], mut s: u32) -> u16 { for c in d.chunks(2) { s += (c[0] as u32) << 8 | *c.get(1).unwrap_or(&0) as u32; } while s >> 16 != 0 { s = (s & 0xFFFF) + (s >> 16); } !(s as u16) }
    pub fn ip(src: [u8; 4], dst: [u8; 4], proto: u8, pl: &[u8]) -> Vec<u8> {
        let mut pl = pl.to_vec();
        let mut ps = proto as u32 + pl.len() as u32;
        for a in [src, dst] { ps += (a[0] as u32) << 8 | a[1] as u32; ps += (a[2] as u32) << 8 | a[3] as u32; }
        let at = match proto { 6 => 16, 17 => 6, _ => 2 };
        if pl.len() >= at + 2 { pl[at] = 0; pl[at + 1] = 0; let c = sum(&pl, if proto == 1 { 0 } else { ps }); pl[at..at + 2].copy_from_slice(&c.to_be_bytes()); }
        let mut h = vec![0x45, 0, 0, 0, 0, 1, 0x40, 0, 64, proto, 0, 0];
        h.extend(src); h.extend(dst);
        let t = (20 + pl.len()) as u16; h[2..4].copy_from_slice(&t.to_be_bytes());
        let c = sum(&h, 0); h[10..12].copy_from_slice(&c.to_be_bytes());
        let mut f = MYM.to_vec(); f.extend(GWM); f.extend([8, 0]); f.extend(h); f.extend(pl); f
    }
    pub fn udp(src: [u8; 4], sp: u16, dst: [u8; 4], dp: u16, d: &[u8]) -> Vec<u8> {
        let mut u = Vec::new(); u.extend(sp.to_be_bytes()); u.extend(dp.to_be_bytes()); u.extend((8 + d.len() as u16).to_be_bytes()); u.extend([0, 0]); u.extend(d); ip(src, dst, 17, &u)
    }
    pub fn tcp(src: [u8; 4], sp: u16, dst: [u8; 4], dp: u16, seq: u32, ack: u32, fl: u8, d: &[u8]) -> Vec<u8> {
        let mut u = Vec::new(); u.extend(sp.to_be_bytes()); u.extend(dp.to_be_bytes()); u.extend(seq.to_be_bytes()); u.extend(ack.to_be_bytes()); u.extend([0x50, fl, 0xFF, 0xFF, 0, 0, 0, 0]); u.extend(d); ip(src, dst, 6, &u)
    }
    impl Nic {
        pub fn mac(&self) -> [u8; 6] { MYM } pub fn model(&self) -> &'static str { "test" }
        pub fn link_up(&self) -> bool { true } pub fn speed(&self) -> u32 { 1000 }
        pub fn sent(&self) -> u64 { 0 } pub fn received(&self) -> u64 { 0 }
        pub fn recv(&mut self, out: &mut [u8; 2048]) -> Option<usize> { unsafe { if IN.is_empty() { return None; } let f = IN.remove(0); let n = f.len().min(2048); out[..n].copy_from_slice(&f[..n]); Some(n) } }
        pub fn send(&mut self, f: &[u8]) { unsafe {
            OUT.push(f.to_vec()); if OUT.len() > 4000 { OUT.drain(..2000); }
            let p = &f[14..];
            if f[12..14] == [8, 6] { // ARP: Gateway antwortet
                if p[7] == 1 { let mut r = MYM.to_vec(); r.extend(GWM); r.extend([8, 6, 0, 1, 8, 0, 6, 4, 0, 2]); r.extend(GWM); r.extend(&p[24..28]); r.extend(MYM); r.extend(&p[14..18]); IN.push(r); }
                return;
            }
            let (src, dst): ([u8; 4], [u8; 4]) = (p[12..16].try_into().unwrap(), p[16..20].try_into().unwrap());
            let d = &p[20..]; let sp = u16::from_be_bytes([d[0], d[1]]); let dp = u16::from_be_bytes([d[2], d[3]]);
            if p[9] == 17 && dp == 67 {
                let q = &d[8..]; let kind = q[242]; let mut r = q[..240].to_vec(); r[0] = 2; r[16..20].copy_from_slice(&ME);
                r.extend([53, 1, if kind == 1 { 2 } else { 5 }, 1, 4, 255, 255, 255, 0, 3, 4]); r.extend(GW); r.extend([6, 4]); r.extend(GW); r.extend([54, 4]); r.extend(GW); r.push(255);
                IN.push(udp(GW, 67, [255; 4], 68, &r));
            } else if p[9] == 17 && dp == 53 {
                let q = &d[8..];
                let ans = |id: [u8; 2], a: [u8; 4]| { let mut r = q.to_vec(); r[0] = id[0]; r[1] = id[1]; r[2] = 0x81; r[7] = 1; r.extend([0xC0, 12, 0, 1, 0, 1, 0, 0, 0, 9, 0, 4]); r.extend(a); r };
                if DNS_BAD { // Faelscher ist schneller: falsche Kennung, falscher Absender, falscher Port
                    IN.push(udp(GW, 53, src, sp, &ans([q[0] ^ 1, q[1]], [6; 4])));
                    IN.push(udp([10, 0, 2, 77], 53, src, sp, &ans([q[0], q[1]], [6; 4])));
                    IN.push(udp(GW, 54, src, sp, &ans([q[0], q[1]], [6; 4])));
                }
                IN.push(udp(GW, 53, src, sp, &ans([q[0], q[1]], WEB)));
            } else if p[9] == 6 && dst == WEB {
                let seq = u32::from_be_bytes(d[4..8].try_into().unwrap()); let ack = u32::from_be_bytes(d[8..12].try_into().unwrap());
                let off = (d[12] >> 4) as usize * 4; let fl = d[13]; let n = (d.len() - off) as u32;
                if fl & 2 != 0 { IN.push(tcp(WEB, dp, src, sp, 1000, seq.wrapping_add(1), 0x12, &[])); }
                else if n > 0 {
                    let mut s = ack; let a = seq.wrapping_add(n);
                    for c in BODY.chunks(1400) { IN.push(tcp(WEB, dp, src, sp, s, a, 0x18, c)); s = s.wrapping_add(c.len() as u32); }
                    IN.push(tcp(WEB, dp, src, sp, s, a, 0x11, &[]));
                }
            }
        } }
    }
}

use nic::*;
fn put(f: Vec<u8>) { unsafe { IN.push(f) } net::pump(); }
fn sent() -> Vec<Vec<u8>> { unsafe { std::mem::take(&mut OUT) } }
fn seqs(f: &[u8]) -> (u16, u32, u32, u8) { let d = &f[34..]; (u16::from_be_bytes([d[0], d[1]]), u32::from_be_bytes(d[4..8].try_into().unwrap()), u32::from_be_bytes(d[8..12].try_into().unwrap()), d[13]) }
fn serve(head: &str, body: &[u8]) { unsafe { BODY = head.as_bytes().to_vec(); BODY.extend(body); } }

static mut FAILS: u32 = 0;
fn check(what: &str, ok: bool) { println!("{} {}", if ok { "[ok]    " } else { "[FEHLER]" }, what); if !ok { unsafe { FAILS += 1 } } }

fn attacks() {
    net::install(nic::Nic);
    check("DHCP", net::dhcp().is_ok() && net::local_ip() == ME);
    check("DNS", net::dns("example.com") == Ok(WEB));
    unsafe { DNS_BAD = true; }
    check("DNS: gefälschte Antworten (Kennung, Absender, Port) ignoriert", net::dns("example.com") == Ok(WEB));
    unsafe { DNS_BAD = false; }
    // Firewall
    net::sock_listen(80); sent();
    let syn = |s| tcp(s, 5555, ME, 80, 7, 0, 2, &[]);
    put(syn([10, 0, 2, 50]));
    check("Firewall: fremder Zugriff auf Port 80 bleibt unbeantwortet", sent().is_empty());
    put(syn([127, 0, 0, 1])); put(syn(ME));
    check("Gefälschter Absender 127.0.0.1 / eigene Adresse verworfen", sent().is_empty() && !net::listen_ready(80));
    net::set_port_open(80, true);
    put(tcp(GW, 5555, ME, 80, 7, 0, 2, &[]));
    let o = sent(); check("Freigegebener Port antwortet", o.len() == 1 && seqs(&o[0]).3 == 0x12);
    let isn = seqs(&o[0]).1; put(tcp(GW, 5555, ME, 80, 8, isn.wrapping_add(1), 0x10, &[]));
    check("Verbindung wird angenommen", net::sock_accept(80).is_some());
    // SYN-Flut: nach 10 s ist wieder Platz
    for i in 0..200 { put(tcp([10, 0, 2, 3], 6000 + i, ME, 80, 7, 0, 2, &[])); }
    NOW.fetch_add(12_000, Relaxed); sent();
    put(tcp(GW, 7777, ME, 80, 7, 0, 2, &[])); check("Nach einer SYN-Flut wieder erreichbar", sent().len() == 1);
    net::set_port_open(80, false); net::sock_unlisten(80);
    // Bestehende Verbindung angreifen
    let h = net::sock_connect(WEB, 443).unwrap(); let o = sent(); let last = o.last().unwrap(); let (lp, seq, ack, _) = seqs(last);
    let mut b = [0u8; 64];
    put(tcp(WEB, 443, ME, lp, ack.wrapping_add(5000), 0, 4, &[])); put(tcp(WEB, 443, ME, lp, ack ^ 0x4000_0000, 0, 4, &[]));
    check("Geratenes RST kappt die Verbindung nicht", net::sock_try_read(h, &mut b, true).is_none());
    put(tcp(WEB, 443, ME, lp, ack, seq.wrapping_add(0x5000_0000), 0x18, b"boese"));
    check("Eingeschleuste Daten mit falscher Bestätigung verworfen", net::sock_try_read(h, &mut b, true).is_none());
    let mut f = tcp(WEB, 443, ME, lp, ack, seq, 0x18, b"kaputt"); let n = f.len(); f[n - 1] ^= 1; put(f);
    check("Beschädigtes Paket (Prüfsumme) verworfen", net::sock_try_read(h, &mut b, true).is_none());
    let mut f = tcp(WEB, 443, ME, lp, ack, seq, 0x18, b"teil"); f[20] = 0x20; put(f);
    check("Bruchstück verworfen", net::sock_try_read(h, &mut b, true).is_none());
    put(tcp(WEB, 443, ME, lp, ack, seq, 0x18, b"echt"));
    check("Echte Daten kommen an", net::sock_try_read(h, &mut b, false) == Some(4) && &b[..4] == b"echt");
    put(tcp(WEB, 443, ME, lp, ack.wrapping_add(4), 0, 4, &[]));
    check("Echtes RST beendet die Verbindung", net::sock_try_read(h, &mut b, true) == Some(0));
    net::sock_close(h);
    // UDP
    put(udp([10, 0, 2, 50], 99, ME, 50123, b"hallo")); check("Unaufgefordertes UDP verworfen", net::udp_take(50123).is_none());
    net::udp_send(50123, WEB, 99, b"frage"); put(udp(WEB, 99, ME, 50123, b"antwort")); check("UDP-Antwort kommt an", net::udp_take(50123).is_some());
    // ARP: jemand gibt sich als wir aus / fremdes Netz
    let arp = |ip: [u8; 4]| { let mut r = MYM.to_vec(); r.extend([2, 6, 6, 6, 6, 6, 8, 6, 0, 1, 8, 0, 6, 4, 0, 1, 2, 6, 6, 6, 6, 6]); r.extend(ip); r.extend([0; 6]); r.extend(ME); r };
    sent(); put(arp(ME)); for i in 0..300u32 { put(arp([10, 9, (i >> 8) as u8, i as u8])); }
    net::ping(GW, 1); check("Gateway bleibt nach ARP-Flut bekannt", sent().iter().any(|f| f[12..14] == [8, 0] && f[0..6] == [2, 0, 0, 0, 0, 1]));
    // HTTP
    serve("HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\n", b"hallo"); check("HTTP normal", http::fetch("http://example.com/").map_or(false, |r| r.body == b"hallo"));
    serve("HTTP/1.1 200 OK\r\nContent-Length: 50\r\n\r\n", b"hal"); check("Abgeschnittener Download ist ein Fehler", http::fetch("http://example.com/").is_err());
    serve("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n", b"5\r\nhallo\r\n0\r\n\r\n"); check("HTTP chunked", http::fetch("http://example.com/").map_or(false, |r| r.body == b"hallo"));
    for b in [&b"ffffffffffffffff\r\nx"[..], b"fffffffffffffffd\r\nx\r\n", b"5\r\nhallo", b"3\r\nabc", b"\r\n\r\n", b"-1\r\n"] { serve("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n", b); let _ = http::fetch("http://example.com/"); }
    check("Kaputte Chunk-Längen halten den Kernel nicht an", true);
    serve("HTTP/1.1 302 Found\r\nLocation: http://example.com/x\r\n\r\n", b""); check("Umleitung https -> http abgelehnt", http::fetch("https://example.com/").is_err());
    check("Zeilenumbruch in der Adresse abgelehnt", http::fetch("http://example.com/a\r\nX: y").is_err());
    let z = miniz_oxide::deflate::compress_to_vec(&vec![0u8; 300 << 20], 6); let mut g = vec![0x1F, 0x8B, 8, 0, 0, 0, 0, 0, 0, 3]; g.extend(z); g.extend([0; 8]);
    serve(&format!("HTTP/1.1 200 OK\r\nContent-Encoding: gzip\r\nContent-Length: {}\r\n\r\n", g.len()), &g); check("Zip-Bombe abgelehnt", http::fetch("http://example.com/").is_err());
    serve("HTTP/1.1 200 OK\r\nSet-Cookie: g=1; Secure\r\nContent-Length: 0\r\n\r\n", b""); let _ = http::fetch("https://example.com/"); sent();
    let _ = http::fetch("http://example.com/"); check("Geschütztes Cookie geht nie unverschlüsselt raus", !sent().iter().any(|f| f.windows(7).any(|w| w == b"Cookie:")));
    let big = vec![7u8; 40 << 20]; serve(&format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", big.len()), &big); unsafe { BODY.truncate(2 << 20); } // Laenge zaehlt, nicht der Inhalt
    check("Große Dateien scheitern nicht an einer 16-MB-Grenze", http::fetch("http://example.com/").map_or_else(|e| !e.contains("groß"), |_| true));
}

fn fuzz(name: &str, secs: u64, mut f: impl FnMut()) {
    let t = std::time::Instant::now(); let mut n = 0u64;
    let mut worst = 0u128;
    while t.elapsed().as_secs() < secs {
        let s = SEED.load(Relaxed); let t1 = std::time::Instant::now();
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(&mut f)).is_err() { println!("[FEHLER] {name}: Panic bei Startwert {s} (Durchlauf {n})"); unsafe { FAILS += 1; } return; }
        worst = worst.max(t1.elapsed().as_millis()); n += 1;
    }
    println!("[ok]     {name}: {n} Durchläufe ohne Absturz, längster {worst} ms");
}

const PAGE: &str = r#"<!doctype html><html><head><title>Tä&szlig;t</title><style>body{margin:1em 2%;color:#fa0}.a,#b>p{width:50%;float:left;font:12px/1.4 x}@media(max-width:9px){a{b:c}}</style></head><body class=a><h1>Hallo</h1><p id=b>Text &amp; &#x41; <a href="/x?y=1">Link</a><img src=x.png width=10><table><tr><td colspan=2>1<td>2</table><ul><li>a<li>b</ul><form action=/s><input name=q value=1><select><option>1</select><textarea>x</textarea></form><pre> a
 b</pre><script>1<2</script></body></html>"#;

fn page(src: &str) {
    let dom = web::html::parse(src);
    let mut ua = web::css::Sheet::default(); ua.parse(web::css::UA_CSS, 800.0);
    let mut css = vec![ua];
    if let (Some(a), Some(b)) = (src.find("<style>"), src.find("</style>")) { if a + 7 <= b { let mut c = web::css::Sheet::default(); c.parse(&src[a + 7..b], 800.0); css.push(c); } }
    let refs: Vec<&web::css::Sheet> = css.iter().collect();
    let st = web::css::compute(&dom, &refs, 800.0, 600.0);
    let _ = web::layout::layout(&web::layout::Input { dom: &dom, styles: &st, width: 800, zoom: 1.0, image_size: &|_| Some((10, 10)), resolve: &|s| Some(s.to_string()), field_text: &|_| String::from("x") });
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let secs = a.get(1).and_then(|x| x.parse().ok()).unwrap_or(10);
    SEED.store(a.get(2).and_then(|x| x.parse().ok()).unwrap_or(0x5253_4F53_1234_567), Relaxed);
    // grosse Stapel wie im Kernel gibt es dort nicht (2 MiB): gleiche Groesse, damit Endlos-Rekursion auffaellt
    std::thread::Builder::new().stack_size(2 << 20).spawn(move || {
        // dritter Wert: nur diesen Teil (netz, http, seite, bild, platte); so laufen sie nebeneinander
        let only = std::env::args().nth(3).unwrap_or_default();
        let part = |p: &str| only.is_empty() || only == p;
        attacks();
        if part("netz") {
        net::sock_listen(80); net::set_port_open(80, true);
        let h = net::sock_connect(WEB, 443).unwrap(); let o = sent(); let (lp, seq, ack, _) = seqs(o.last().unwrap());
        fuzz("Netzwerkpakete", secs, || {
            let (mut fr, fix) = match rnd(6) {
                0 => (tcp(WEB, 443, ME, lp, ack.wrapping_add(rnd(3000) as u32), seq, rnd(64) as u8, &vec![1; rnd(1400) as usize]), true),
                1 => (tcp(GW, rnd(65536) as u16, ME, 80, rnd(1 << 32) as u32, rnd(1 << 32) as u32, rnd(64) as u8, &[]), true),
                2 => (udp(GW, 53, ME, rnd(65536) as u16, &vec![rnd(256) as u8; rnd(600) as usize]), true),
                3 => (udp(GW, 67, ME, 68, &vec![rnd(256) as u8; rnd(600) as usize]), true),
                4 => (ip(GW, ME, 1, &vec![8; rnd(100) as usize]), true),
                _ => { let mut r = MYM.to_vec(); r.extend([2, 0, 0, 0, 0, 1, 8, 6, 0, 1, 8, 0, 6, 4, 0, 1 + rnd(2) as u8, 2, 0, 0, 0, 0, 1]); r.extend([10, 0, 2, rnd(256) as u8]); r.extend(MYM); r.extend(ME); (r, false) }
            };
            if rnd(3) > 0 {
                // Inhalt veraendern, Pruefsummen danach wieder richtig machen: sonst kaeme nichts tief hinein
                if fix && fr.len() > 34 { let pr = fr[23]; let mut pl = fr[34..].to_vec(); mutate(&mut pl); fr = ip(GW, ME, pr, &pl); if rnd(4) == 0 { mutate(&mut fr); } } else { mutate(&mut fr); }
            }
            put(fr); NOW.fetch_add(rnd(20), Relaxed);
            let mut b = [0u8; 4096]; let _ = net::sock_try_read(h, &mut b, false);
            if let Some((c, _, _)) = net::sock_accept(80) { net::sock_close(c); }
            if rnd(50) == 0 { unsafe { OUT.clear() } }
        });
        }
        if part("http") { fuzz("HTTP-Antworten", secs, || {
            let heads = ["HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhallo\r\n10\r\n0123456789abcdef\r\n0\r\n\r\n", "HTTP/1.1 200 OK\r\nContent-Encoding: gzip\r\nSet-Cookie: a=b; Domain=.com\r\n\r\n\x1f", "HTTP/1.1 302 X\r\nLocation: //a:9/../..?x#y\r\n\r\n", "HTTP/1.1 200 OK\r\nContent-Encoding: deflate\r\nContent-Length: 9\r\n\r\n123456789"];
            let mut d = heads[rnd(4) as usize].as_bytes().to_vec(); mutate(&mut d); unsafe { BODY = d; } let _ = http::fetch("http://example.com/a/b?c");
        }); }
        if part("seite") {
            fuzz("HTML, CSS und Layout", secs, || { let mut d = PAGE.as_bytes().to_vec(); for _ in 0..rnd(5) { mutate(&mut d); } page(&String::from_utf8_lossy(&d)); });
            // tiefe Verschachtelung darf den Stapel nicht sprengen
            page(&"<div>".repeat(100_000)); page(&"<b><table><tr><td>".repeat(20_000)); println!("[ok]     100000-fach verschachtelte Seite");
        }
        if part("bild") { fuzz("Text-Kodierung und Bilder", secs, || {
            let png = [0x89u8, b'P', b'N', b'G', 13, 10, 26, 10, 0, 0, 0, 13, b'I', b'H', b'D', b'R', 0, 0, 0, 9, 0, 0, 0, 9, 8, 6, 0, 0, 0, 0xE1, 0x8A, 0x5E, 0x2B];
            let jpg = [0xFFu8, 0xD8, 0xFF, 0xDB, 0, 67, 0, 1, 1, 0xFF, 0xC0, 0, 17, 8, 0, 9, 0, 9, 3, 1, 34, 0, 2, 17, 1, 3, 17, 1];
            let gif = *b"GIF89a\x09\0\x09\0\x80\0\0\0\0\0\xff\xff\xff,\0\0\0\0\x09\0\x09\0\0\x02\x0a\x8c\x8f\xa9";
            let mut d = match rnd(3) { 0 => png.to_vec(), 1 => jpg.to_vec(), _ => gif.to_vec() }; mutate(&mut d); let _ = web::loader::decode_image(&d); let _ = web::loader::decode_text(&d);
        }); }
        if part("platte") {
        // Dateisystem: fremder USB-Stick mit manipuliertem RostFS
        unsafe { blk::RAM = vec![0; 4 << 20]; }
        fs::set_volume(Some(fs::Volume { disk: 0, base: 0, sectors: 8192 })); fs::format("test").unwrap();
        for i in 0..40 { fs::write(&format!("/ordner{}/datei{}", i % 5, i), &vec![i as u8; i * 700]).unwrap(); } fs::sync();
        let good = unsafe { blk::RAM.clone() };
        fuzz("RostFS mit manipuliertem Datenträger", secs, || {
            unsafe { blk::RAM.copy_from_slice(&good); }
            for _ in 0..1 + rnd(3) { evil_fs(); }
            if fs::mount().is_ok() { if let Ok(l) = fs::list("/ordner1") { for e in l { let _ = fs::read(&format!("/ordner1/{}", e.name)); } } let _ = fs::write("/neu", b"x"); let _ = fs::delete("/ordner2"); fs::sync(); }
        });
        }
        let f = unsafe { FAILS }; println!("{}", if f == 0 { "ALLES IN ORDNUNG".to_string() } else { format!("{f} FEHLER") }); std::process::exit(f.min(1) as i32);
    }).unwrap().join().unwrap();
}

/// Superblock oder Katalog veraendern und die Pruefsummen passend neu berechnen (wie ein Angreifer)
fn evil_fs() {
    const BS: usize = 4096;
    let r = unsafe { &mut blk::RAM };
    let g = |r: &Vec<u8>, s: usize| u64::from_le_bytes(r[s * BS + 12..s * BS + 20].try_into().unwrap());
    let s = if g(r, 1) >= g(r, 2) { 1 } else { 2 };
    let b = s * BS;
    let (cs, clen) = (u64::from_le_bytes(r[b + 28..b + 36].try_into().unwrap()) as usize, u64::from_le_bytes(r[b + 40..b + 48].try_into().unwrap()) as usize);
    let rawl = u64::from_le_bytes(r[b + 48..b + 56].try_into().unwrap()) as usize;
    if rnd(3) == 0 { let o = b + 20 + rnd(36) as usize; r[o] = rnd(256) as u8; if rnd(3) == 0 { r[o + 3] = 0xFF; } }
    else if cs < r.len() / BS && clen < r.len() && cs * BS + clen < r.len() && rawl < 1 << 24 {
        if let Ok(mut raw) = lz4_flex::block::decompress(&r[cs * BS..cs * BS + clen], rawl) {
            for _ in 0..1 + rnd(6) { let i = rnd(raw.len().max(1) as u64) as usize; if i < raw.len() { raw[i] = [0, 1, 0xFF, 0x80, rnd(256) as u8][rnd(5) as usize]; } }
            let c = lz4_flex::block::compress(&raw);
            if c.len() < 2 * BS && cs * BS + c.len() < r.len() {
                r[cs * BS..cs * BS + c.len()].copy_from_slice(&c);
                r[b + 40..b + 48].copy_from_slice(&(c.len() as u64).to_le_bytes()); r[b + 48..b + 56].copy_from_slice(&(raw.len() as u64).to_le_bytes());
                let k = fs::crc32(&c); r[b + 56..b + 60].copy_from_slice(&k.to_le_bytes());
            }
        }
    }
    let k = fs::crc32(&r[b..b + 92]); r[b + 92..b + 96].copy_from_slice(&k.to_le_bytes());
}
