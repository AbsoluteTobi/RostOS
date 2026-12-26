//! HTTP/1.1-Client fuer Browser und Terminal: http:// und https://,
//! Weiterleitungen, Chunked-Uebertragung, gzip/deflate, Cookies, GET und POST.

extern crate alloc;

use crate::net::{self, TcpConn};
use crate::tls::TlsStream;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};

pub const USER_AGENT: &str = "Mozilla/5.0 (X11; RostOS x86_64; rv:0.5) RostBrowser/0.5";
/// Groesste Antwort: ein Viertel des freien Speichers (64 MiB bis 1 GiB). Fest 16 MiB waren zu
/// wenig fuer das Update-Paket (31 MB) und fuer groessere Downloads.
fn max_body() -> usize { ((crate::memory::stats().frames_free * 4096 / 4) as usize).clamp(64 << 20, 1 << 30) }

pub struct Response {
    pub status: u16,
    pub status_line: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    /// Adresse nach allen Weiterleitungen
    pub url: String,
}

impl Response {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }
    pub fn content_type(&self) -> String {
        self.header("content-type").unwrap_or("").split(';').next().unwrap_or("").trim().to_ascii_lowercase()
    }
}

// ------------------------------------------------------------------ Adressen

#[derive(Clone)]
pub struct Url {
    pub https: bool,
    pub host: String,
    pub port: u16,
    pub path: String, // inkl. ?query, ohne #fragment
}

impl Url {
    pub fn parse(s: &str) -> Option<Url> {
        let s = s.trim();
        let (https, rest) = if let Some(r) = s.strip_prefix("https://") { (true, r) }
            else if let Some(r) = s.strip_prefix("http://") { (false, r) }
            else { return None };
        let rest = rest.split('#').next().unwrap_or("");
        let (hostport, path) = match rest.find(|c| c == '/' || c == '?') {
            Some(i) => (&rest[..i], &rest[i..]),
            None => (rest, "/"),
        };
        let hostport = hostport.rsplit('@').next().unwrap_or(hostport);
        let (host, port) = match hostport.rsplit_once(':') {
            Some((h, p)) if !h.is_empty() && p.chars().all(|c| c.is_ascii_digit()) => (h, p.parse().ok()?),
            _ => (hostport, if https { 443 } else { 80 }),
        };
        if host.is_empty() { return None; }
        // Zeilenumbrueche oder Leerzeichen koennten eigene Kopfzeilen in die Anfrage schmuggeln
        if host.bytes().chain(path.bytes()).any(|b| b <= b' ' || b == 0x7F) { return None; }
        let path = if path.starts_with('?') { format!("/{}", path) } else { String::from(path) };
        Some(Url { https, host: host.to_ascii_lowercase(), port, path })
    }

    pub fn origin(&self) -> String {
        let def = if self.https { 443 } else { 80 };
        if self.port == def { format!("{}://{}", if self.https { "https" } else { "http" }, self.host) }
        else { format!("{}://{}:{}", if self.https { "https" } else { "http" }, self.host, self.port) }
    }

    pub fn to_string(&self) -> String {
        format!("{}{}", self.origin(), self.path)
    }

    /// Relative Adresse (Link, Bild) aufloesen
    pub fn join(&self, href: &str) -> Option<String> {
        let h = href.trim();
        if h.is_empty() { return Some(self.to_string()); }
        if h.starts_with("http://") || h.starts_with("https://") { return Some(String::from(h)); }
        if let Some(r) = h.strip_prefix("//") { return Some(format!("{}://{}", if self.https { "https" } else { "http" }, r)); }
        if h.contains(':') && !h.starts_with('/') && !h.starts_with('?') && !h.starts_with('#') {
            let scheme = h.split(':').next().unwrap_or("");
            if scheme.chars().all(|c| c.is_ascii_alphanumeric() || c == '+' || c == '-' || c == '.') { return None; } // mailto:, javascript: ...
        }
        if h.starts_with('#') {
            return Some(format!("{}{}", self.to_string(), h));
        }
        if h.starts_with('/') { return Some(format!("{}{}", self.origin(), normalize(h))); }
        let base_path = self.path.split('?').next().unwrap_or("/");
        if h.starts_with('?') { return Some(format!("{}{}{}", self.origin(), base_path, h)); }
        let dir = match base_path.rfind('/') { Some(i) => &base_path[..=i], None => "/" };
        Some(format!("{}{}", self.origin(), normalize(&format!("{}{}", dir, h))))
    }
}

/// "/a/b/../c/./d" -> "/a/c/d"
fn normalize(p: &str) -> String {
    let (path, query) = match p.find('?') { Some(i) => (&p[..i], &p[i..]), None => (p, "") };
    let mut out: Vec<&str> = Vec::new();
    for seg in path.split('/') {
        match seg {
            "" | "." => {}
            ".." => { out.pop(); }
            s => out.push(s),
        }
    }
    let mut r = String::from("/");
    r.push_str(&out.join("/"));
    if path.ends_with('/') && !out.is_empty() { r.push('/'); }
    r.push_str(query);
    r
}

/// Text fuer eine URL kodieren (Formulare)
pub fn url_encode(s: &str) -> String {
    let mut o = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => o.push(b as char),
            b' ' => o.push('+'),
            _ => o.push_str(&format!("%{:02X}", b)),
        }
    }
    o
}

// ------------------------------------------------------------------ Cookies

static CLOCK: AtomicBool = AtomicBool::new(false);
/// (Host, Name, Wert, nur verschluesselt, gilt auch fuer Unterseiten wie www.)
type Cookie = (String, String, String, bool, bool);
static mut COOKIES: Vec<Cookie> = Vec::new();

fn with_cookies<R>(f: impl FnOnce(&mut Vec<Cookie>) -> R) -> R {
    while CLOCK.compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed).is_err() { crate::sched::yield_now(); }
    let r = f(unsafe { &mut *core::ptr::addr_of_mut!(COOKIES) });
    CLOCK.store(false, Ordering::Release);
    r
}

fn cookie_header(host: &str, https: bool) -> Option<String> {
    with_cookies(|c| {
        let v: Vec<String> = c.iter()
            .filter(|(h, _, _, sec, sub)| (https || !sec) && (host == h || *sub && host.ends_with(&format!(".{}", h))))
            .map(|(_, n, v, _, _)| format!("{}={}", n, v)).collect();
        if v.is_empty() { None } else { Some(v.join("; ")) }
    })
}

fn store_cookie(host: &str, https: bool, set: &str) {
    let mut parts = set.split(';');
    let Some((name, value)) = parts.next().and_then(|p| p.split_once('=')) else { return };
    if set.len() > 8192 || set.bytes().any(|b| b < b' ') { return; }
    let mut domain = String::from(host);
    let (mut secure, mut sub) = (false, false);
    for p in parts {
        if p.trim().eq_ignore_ascii_case("secure") { secure = true; }
        if let Some((k, v)) = p.trim().split_once('=') {
            if k.eq_ignore_ascii_case("domain") {
                let d = v.trim().trim_start_matches('.').to_ascii_lowercase();
                // nie fuer eine ganze Endung ("de", "co.uk"): sonst saehen fremde Seiten die Cookies
                let tld = !d.contains('.') || (d.len() <= 6 && d.matches('.').count() == 1 && d.split('.').next().map_or(false, |x| x.len() <= 3) && d.rsplit('.').next().map_or(false, |x| x.len() == 2));
                if host == d || (!tld && host.ends_with(&format!(".{}", d))) { domain = d; sub = !tld; }
            }
        }
    }
    let (name, value) = (String::from(name.trim()), String::from(value.trim()));
    if secure && !https { return; }
    with_cookies(|c| {
        // eine unverschluesselte Seite darf ein geschuetztes Cookie nicht ersetzen
        if !https && c.iter().any(|(h, n, _, s, _)| *s && h == &domain && n == &name) { return; }
        c.retain(|(h, n, _, _, _)| !(h == &domain && n == &name));
        if c.len() < 500 && !value.is_empty() { c.push((domain, name, value, secure, sub)); }
    });
}

pub fn clear_cookies() {
    with_cookies(|c| c.clear());
}

// ------------------------------------------------------------------ Verbindung

enum Stream {
    Plain(TcpConn),
    Tls(TlsStream),
}

impl Stream {
    fn write_all(&mut self, d: &[u8]) -> Result<(), String> {
        match self { Stream::Plain(t) => t.write_all(d).map_err(String::from), Stream::Tls(t) => t.write_all(d) }
    }
    fn read(&mut self, buf: &mut [u8], ms: u64) -> Result<usize, String> {
        match self {
            Stream::Plain(t) => t.read(buf, ms).map_err(|e| String::from(if e == "timeout" { "Zeitüberschreitung" } else { e })),
            Stream::Tls(t) => t.read(buf, ms),
        }
    }
}

pub fn fetch(url: &str) -> Result<Response, String> {
    request("GET", url, None)
}

/// Anfrage mit Weiterleitungen (bis 8). `body` = (Content-Type, Daten) fuer POST.
pub fn request(method: &str, url: &str, body: Option<(&str, &[u8])>) -> Result<Response, String> {
    let mut cur = String::from(url);
    let mut method = String::from(method);
    let mut body = body.map(|(t, b)| (String::from(t), b.to_vec()));
    for _ in 0..8 {
        let u = Url::parse(&cur).ok_or_else(|| format!("Ungültige Adresse: {}", cur))?;
        let mut r = once(&method, &u, body.as_ref().map(|(t, b)| (t.as_str(), b.as_slice())))?;
        if matches!(r.status, 301 | 302 | 303 | 307 | 308) {
            if let Some(loc) = r.header("location") {
                let next = u.join(loc).ok_or("Ungültige Weiterleitung")?;
                // Von verschluesselt nach unverschluesselt nie still weitergehen: dort koennte jeder mitlesen und aendern
                if u.https && !Url::parse(&next).map_or(false, |n| n.https) { return Err(String::from("Weiterleitung auf eine unverschlüsselte Adresse abgelehnt")); }
                // Formulardaten nicht an eine andere Seite weiterreichen
                if body.is_some() && Url::parse(&next).map_or(true, |n| n.host != u.host) { body = None; method = String::from("GET"); }
                if r.status == 303 || ((r.status == 301 || r.status == 302) && method == "POST") {
                    method = String::from("GET");
                    body = None;
                }
                cur = next;
                continue;
            }
        }
        r.url = cur;
        return Ok(r);
    }
    Err(String::from("Zu viele Weiterleitungen"))
}

fn once(method: &str, u: &Url, body: Option<(&str, &[u8])>) -> Result<Response, String> {
    let ip = net::dns(&u.host).map_err(|e| format!("{} ({})", e, u.host))?;
    let mut s = if u.https {
        Stream::Tls(TlsStream::connect(&u.host, ip, u.port)?)
    } else {
        Stream::Plain(TcpConn::connect(ip, u.port).map_err(String::from)?)
    };
    let mut req = format!(
        "{} {} HTTP/1.1\r\nHost: {}\r\nUser-Agent: {}\r\nAccept: text/html,application/xhtml+xml,image/png,image/jpeg,*/*;q=0.8\r\nAccept-Language: de-AT,de;q=0.9,en;q=0.7\r\nAccept-Encoding: gzip, deflate\r\nConnection: close\r\n",
        method, u.path, if (u.https && u.port == 443) || (!u.https && u.port == 80) { u.host.clone() } else { format!("{}:{}", u.host, u.port) }, USER_AGENT);
    if let Some(c) = cookie_header(&u.host, u.https) { req.push_str(&format!("Cookie: {}\r\n", c)); }
    if let Some((t, b)) = body { req.push_str(&format!("Content-Type: {}\r\nContent-Length: {}\r\n", t, b.len())); }
    req.push_str("\r\n");
    let mut out = req.into_bytes();
    if let Some((_, b)) = body { out.extend_from_slice(b); }
    s.write_all(&out)?;

    // Kopf lesen
    let mut data: Vec<u8> = Vec::new();
    let mut buf = alloc::vec![0u8; 16 * 1024];
    let head_end = loop {
        if let Some(i) = data.windows(4).position(|w| w == b"\r\n\r\n") { break i; }
        if data.len() > 64 * 1024 { return Err(String::from("HTTP-Kopf zu groß")); }
        let n = s.read(&mut buf, 15_000)?;
        if n == 0 { return Err(String::from("Server hat keine Antwort geschickt")); }
        data.extend_from_slice(&buf[..n]);
    };
    let head = String::from_utf8_lossy(&data[..head_end]).into_owned();
    let mut lines = head.split("\r\n");
    let status_line = String::from(lines.next().unwrap_or(""));
    let status: u16 = status_line.split_whitespace().nth(1).and_then(|c| c.parse().ok()).unwrap_or(0);
    let mut headers = Vec::new();
    for l in lines {
        if let Some((k, v)) = l.split_once(':') {
            let (k, v) = (k.trim().to_string(), v.trim().to_string());
            if k.eq_ignore_ascii_case("set-cookie") { store_cookie(&u.host, u.https, &v); }
            headers.push((k, v));
        }
    }
    let get = |name: &str| headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.clone());
    let chunked = get("transfer-encoding").map_or(false, |v| v.to_ascii_lowercase().contains("chunked"));
    let length: Option<usize> = get("content-length").and_then(|v| v.parse().ok());
    let mut rest = data.split_off(head_end + 4);
    let max = max_body();
    let no_body = method == "HEAD" || status == 204 || status == 304 || (100..200).contains(&status);

    // Inhalt lesen
    DL_TOTAL.store(length.unwrap_or(0), core::sync::atomic::Ordering::Relaxed);
    if !no_body {
        loop {
            DL_BYTES.store(rest.len(), core::sync::atomic::Ordering::Relaxed);
            if let Some(l) = length { if rest.len() >= l { rest.truncate(l); break; } }
            if chunked && chunked_complete(&rest) { break; }
            if rest.len() > max { return Err(format!("Zu groß (über {} MB)", max >> 20)); }
            let n = match s.read(&mut buf, 15_000) {
                Ok(n) => n,
                Err(e) if !rest.is_empty() && length.is_none() && !chunked => { let _ = e; 0 }
                Err(e) => return Err(e),
            };
            if n == 0 {
                // zu frueh zu Ende: nie eine halbe Datei als fertig ausgeben
                if length.map_or(false, |l| rest.len() < l) || chunked { return Err(String::from("Übertragung abgebrochen (unvollständig)")); }
                break;
            }
            rest.extend_from_slice(&buf[..n]);
        }
    } else {
        rest.clear();
    }
    let mut body = if chunked { dechunk(&rest) } else { rest };
    match get("content-encoding").map(|v| v.to_ascii_lowercase()).as_deref() {
        Some("gzip") | Some("x-gzip") => body = gunzip(&body, max).ok_or("gzip-Daten kaputt")?,
        Some("deflate") => {
            body = miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(&body, max)
                .or_else(|_| miniz_oxide::inflate::decompress_to_vec_with_limit(&body, max))
                .map_err(|_| String::from("deflate-Daten kaputt"))?
        }
        _ => {}
    }
    Ok(Response { status, status_line, headers, body, url: u.to_string() })
}

/// Fortschritt der laufenden Uebertragung (fuer Anzeigen wie den Updater)
pub static DL_BYTES: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);
pub static DL_TOTAL: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);

/// Ist die Chunked-Uebertragung vollstaendig (letzter Block mit Laenge 0)?
fn chunked_complete(d: &[u8]) -> bool {
    let mut i = 0;
    loop {
        let Some(e) = d.get(i..).and_then(|r| r.windows(2).position(|w| w == b"\r\n")) else { return false };
        let line = core::str::from_utf8(&d[i..i + e]).unwrap_or("");
        let Ok(n) = usize::from_str_radix(line.split(';').next().unwrap_or("").trim(), 16) else { return true };
        i += e + 2;
        if n == 0 { return true; }
        if n > d.len() || i + n + 2 > d.len() { return false; }
        i += n + 2;
    }
}

fn dechunk(d: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut i = 0;
    while let Some(e) = d.get(i..).and_then(|r| r.windows(2).position(|w| w == b"\r\n")) {
        let line = core::str::from_utf8(&d[i..i + e]).unwrap_or("");
        let Ok(n) = usize::from_str_radix(line.split(';').next().unwrap_or("").trim(), 16) else { break };
        i += e + 2;
        if n == 0 || n > d.len() || i + n > d.len() { break; }
        out.extend_from_slice(&d[i..i + n]);
        i += n + 2;
    }
    out
}

/// `max`: eine winzige Datei kann sich auf viele Gigabyte entpacken ("Zip-Bombe")
fn gunzip(d: &[u8], max: usize) -> Option<Vec<u8>> {
    if d.len() < 18 || d[0] != 0x1F || d[1] != 0x8B || d[2] != 8 { return None; }
    let flags = d[3];
    let mut i = 10;
    if flags & 4 != 0 { let x = u16::from_le_bytes([d[i], d[i + 1]]) as usize; i += 2 + x; }
    if flags & 8 != 0 { while *d.get(i)? != 0 { i += 1; } i += 1; }
    if flags & 16 != 0 { while *d.get(i)? != 0 { i += 1; } i += 1; }
    if flags & 2 != 0 { i += 2; }
    miniz_oxide::inflate::decompress_to_vec_with_limit(d.get(i..)?, max).ok()
}
