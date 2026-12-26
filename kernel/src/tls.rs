//! TLS (HTTPS-Verschluesselung) mit rustls.
//!
//! Server-Zertifikate werden gegen die Mozilla-Stammzertifikate geprueft
//! (dieselbe Liste wie in Firefox, Paket webpki-roots). Eigene, zusaetzliche
//! Stammzertifikate (DER-Dateien) liest RostOS aus /system/zertifikate.

extern crate alloc;

use crate::net::{Ip, TcpConn};
use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};
use rustls::client::UnbufferedClientConnection;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::unbuffered::{ConnectionState, EncodeError, EncryptError, UnbufferedStatus};

pub const CERT_DIR: &str = "/system/zertifikate";

#[derive(Debug)]
struct RtcClock;

impl rustls::time_provider::TimeProvider for RtcClock {
    fn current_time(&self) -> Option<UnixTime> {
        let t = crate::rtc::read();
        if t.year < 2024 { return None; } // Uhr offensichtlich falsch gestellt
        Some(UnixTime::since_unix_epoch(core::time::Duration::from_secs(unix_seconds(&t))))
    }
}

/// Echtzeituhr -> Sekunden seit 1970 (die Uhr laeuft auf Ortszeit; ein paar
/// Stunden Abweichung spielen fuer die Zertifikatspruefung keine Rolle)
pub fn unix_seconds(t: &crate::rtc::DateTime) -> u64 {
    let (y, m, d) = (t.year as i64, t.month.max(1) as i64, t.day.max(1) as i64);
    let y2 = if m <= 2 { y - 1 } else { y };
    let era = y2.div_euclid(400);
    let yoe = y2 - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    (days * 86_400 + t.hour as i64 * 3600 + t.min as i64 * 60 + t.sec as i64).max(0) as u64
}

static LOCK: AtomicBool = AtomicBool::new(false);
static mut CONFIG: Option<Arc<rustls::ClientConfig>> = None;
static mut EXTRA_CERTS: usize = 0;

/// Einstellungen (Stammzertifikate usw.) einmal aufbauen und dann wiederverwenden
fn config() -> Result<Arc<rustls::ClientConfig>, String> {
    while LOCK.compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed).is_err() {
        crate::sched::yield_now();
    }
    let r = (|| unsafe {
        if let Some(c) = (*core::ptr::addr_of!(CONFIG)).as_ref() { return Ok(c.clone()); }
        let mut roots = rustls::RootCertStore::empty();
        roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        // eigene Stammzertifikate
        let mut extra = 0;
        if let Ok(list) = crate::fs::list(CERT_DIR) {
            for e in list.iter().filter(|e| !e.dir) {
                if let Ok(der) = crate::fs::read(&format!("{}/{}", CERT_DIR, e.name)) {
                    if roots.add(CertificateDer::from(der)).is_ok() { extra += 1; }
                }
            }
        }
        EXTRA_CERTS = extra;
        let mut cfg = rustls::ClientConfig::builder_with_details(Arc::new(rustls_rustcrypto::provider()), Arc::new(RtcClock))
            .with_safe_default_protocol_versions()
            .map_err(|e| format!("TLS-Einstellungen: {:?}", e))?
            .with_root_certificates(roots)
            .with_no_client_auth();
        cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
        let c = Arc::new(cfg);
        *core::ptr::addr_of_mut!(CONFIG) = Some(c.clone());
        Ok(c)
    })();
    LOCK.store(false, Ordering::Release);
    r
}

/// Nach dem Hinzufuegen eigener Zertifikate neu laden
pub fn reload_config() {
    unsafe { *core::ptr::addr_of_mut!(CONFIG) = None };
}

pub fn root_count() -> (usize, usize) {
    (webpki_roots::TLS_SERVER_ROOTS.len(), unsafe { EXTRA_CERTS })
}

fn tls_err(e: rustls::Error) -> String {
    use rustls::{CertificateError, Error};
    match e {
        Error::InvalidCertificate(CertificateError::UnknownIssuer) =>
            String::from("Zertifikat nicht vertrauenswürdig (unbekannter Aussteller)"),
        Error::InvalidCertificate(CertificateError::Expired) => String::from("Zertifikat abgelaufen (oder Uhrzeit falsch)"),
        Error::InvalidCertificate(CertificateError::NotValidYet) => String::from("Zertifikat noch nicht gültig (oder Uhrzeit falsch)"),
        Error::InvalidCertificate(CertificateError::NotValidForName) => String::from("Zertifikat gehört zu einer anderen Adresse"),
        Error::InvalidCertificate(c) => format!("Ungültiges Zertifikat: {:?}", c),
        other => format!("TLS-Fehler: {:?}", other),
    }
}

enum Step {
    Ready,
    Closed,
}

/// Verschluesselte Verbindung
pub struct TlsStream {
    tcp: TcpConn,
    conn: UnbufferedClientConnection,
    inc: Vec<u8>,
    inlen: usize,
    out: Vec<u8>,
    outlen: usize,
    plain: Vec<u8>,
    closed: bool,
    eof: bool,
}

impl TlsStream {
    pub fn connect(host: &str, ip: Ip, port: u16) -> Result<TlsStream, String> {
        let cfg = config()?;
        let name = ServerName::try_from(String::from(host)).map_err(|_| String::from("Ungültiger Servername"))?;
        let conn = UnbufferedClientConnection::new(cfg, name).map_err(tls_err)?;
        let tcp = TcpConn::connect(ip, port).map_err(String::from)?;
        let mut s = TlsStream { tcp, conn, inc: vec![0; 32 * 1024], inlen: 0, out: vec![0; 4096], outlen: 0, plain: Vec::new(), closed: false, eof: false };
        match s.step(None, 15_000)? {
            Step::Ready => Ok(s),
            Step::Closed => Err(String::from("Server hat die Verbindung beendet")),
        }
    }

    /// Mehr Rohdaten vom Server holen
    fn fill(&mut self, ms: u64) -> Result<(), String> {
        if self.inc.len() - self.inlen < 16 * 1024 { self.inc.resize(self.inlen + 32 * 1024, 0); }
        let inlen = self.inlen;
        match self.tcp.read(&mut self.inc[inlen..], ms) {
            Ok(0) => { self.eof = true; Ok(()) }
            Ok(n) => { self.inlen += n; Ok(()) }
            Err(e) => Err(String::from(if e == "timeout" { "Zeitüberschreitung (Server antwortet nicht)" } else { e })),
        }
    }

    /// TLS-Zustandsmaschine voranbringen; `send` wird verschluesselt gesendet,
    /// sobald das moeglich ist
    fn step(&mut self, mut send: Option<&[u8]>, ms: u64) -> Result<Step, String> {
        loop {
            let mut need_read = false;
            let mut result = None;
            let UnbufferedStatus { mut discard, state } = self.conn.process_tls_records(&mut self.inc[..self.inlen]);
            match state.map_err(tls_err)? {
                ConnectionState::ReadTraffic(mut r) => {
                    while let Some(rec) = r.next_record() {
                        let rec = rec.map_err(tls_err)?;
                        discard += rec.discard;
                        self.plain.extend_from_slice(rec.payload);
                    }
                }
                ConnectionState::EncodeTlsData(mut e) => loop {
                    match e.encode(&mut self.out[self.outlen..]) {
                        Ok(n) => { self.outlen += n; break; }
                        Err(EncodeError::InsufficientSize(sz)) => { let need = self.outlen + sz.required_size; self.out.resize(need, 0); }
                        Err(e) => return Err(format!("TLS: {:?}", e)),
                    }
                },
                ConnectionState::TransmitTlsData(t) => {
                    self.tcp.write_all(&self.out[..self.outlen]).map_err(String::from)?;
                    self.outlen = 0;
                    t.done();
                }
                ConnectionState::BlockedHandshake => need_read = true,
                ConnectionState::WriteTraffic(mut w) => {
                    if let Some(data) = send.take() {
                        for chunk in data.chunks(8192) {
                            let mut buf = vec![0u8; chunk.len() + 1024];
                            let n = loop {
                                match w.encrypt(chunk, &mut buf) {
                                    Ok(n) => break n,
                                    Err(EncryptError::InsufficientSize(sz)) => buf.resize(sz.required_size, 0),
                                    Err(e) => return Err(format!("TLS: {:?}", e)),
                                }
                            };
                            self.tcp.write_all(&buf[..n]).map_err(String::from)?;
                        }
                    }
                    result = Some(Step::Ready);
                }
                ConnectionState::PeerClosed | ConnectionState::Closed => { self.closed = true; result = Some(Step::Closed); }
                _ => result = Some(Step::Ready),
            }
            if discard > 0 {
                self.inc.copy_within(discard..self.inlen, 0);
                self.inlen -= discard;
            }
            if need_read {
                if self.eof { return Err(String::from("Verbindung während des Handshakes beendet")); }
                self.fill(ms)?;
                continue;
            }
            if let Some(r) = result { return Ok(r); }
        }
    }

    pub fn write_all(&mut self, data: &[u8]) -> Result<(), String> {
        match self.step(Some(data), 15_000)? {
            Step::Ready => Ok(()),
            Step::Closed => Err(String::from("Verbindung beendet")),
        }
    }

    /// Entschluesselte Daten lesen. Ok(0) = Ende.
    pub fn read(&mut self, buf: &mut [u8], ms: u64) -> Result<usize, String> {
        loop {
            if !self.plain.is_empty() {
                let n = self.plain.len().min(buf.len());
                buf[..n].copy_from_slice(&self.plain[..n]);
                self.plain.drain(..n);
                return Ok(n);
            }
            if self.closed || self.eof { return Ok(0); }
            match self.step(None, ms)? {
                Step::Closed => continue,
                Step::Ready => {
                    if self.plain.is_empty() {
                        self.fill(ms)?;
                    }
                }
            }
        }
    }
}
