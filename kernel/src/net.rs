//! Netzwerk-Stack von RostOS: Ethernet, ARP, IPv4, ICMP (Ping), UDP, DHCP, DNS,
//! ein einfacher TCP-Client und HTTP/1.0.

extern crate alloc;

use crate::e1000::FRAME_BUF;
use crate::nic::Nic;
use crate::idt::ticks;
use crate::sched;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use alloc::format;
use core::sync::atomic::{AtomicBool, Ordering};

pub type Ip = [u8; 4];
const BROADCAST_MAC: [u8; 6] = [0xFF; 6];

pub fn ip_str(ip: Ip) -> String {
    format!("{}.{}.{}.{}", ip[0], ip[1], ip[2], ip[3])
}

pub fn parse_ip(s: &str) -> Option<Ip> {
    let mut out = [0u8; 4];
    let mut parts = s.split('.');
    for o in out.iter_mut() {
        *o = parts.next()?.parse().ok()?;
    }
    if parts.next().is_some() { return None; }
    Some(out)
}

fn checksum(data: &[u8], initial: u32) -> u16 {
    let mut sum = initial;
    let mut it = data.chunks_exact(2);
    for c in &mut it { sum += u16::from_be_bytes([c[0], c[1]]) as u32; }
    if let [b] = it.remainder() { sum += (*b as u32) << 8; }
    while sum >> 16 != 0 { sum = (sum & 0xFFFF) + (sum >> 16); }
    !(sum as u16)
}

fn random_u32() -> u32 {
    let mut b = [0u8; 4];
    crate::libc_shim::fill_random(&mut b);
    u32::from_le_bytes(b)
}

fn pseudo_sum(src: Ip, dst: Ip, proto: u8, len: usize) -> u32 {
    let mut s = 0u32;
    s += u16::from_be_bytes([src[0], src[1]]) as u32 + u16::from_be_bytes([src[2], src[3]]) as u32;
    s += u16::from_be_bytes([dst[0], dst[1]]) as u32 + u16::from_be_bytes([dst[2], dst[3]]) as u32;
    s += proto as u32 + len as u32;
    s
}

#[derive(Clone, Copy, PartialEq)]
enum TcpState { SynSent, SynRecv, Established, Closed }

/// Eine TCP-Verbindung (es koennen mehrere gleichzeitig offen sein)
struct Tcp {
    /// Kennung fuer Aufrufer: bei eigenen Verbindungen der lokale Port, bei angenommenen eine eigene Nummer
    handle: u16,
    state: TcpState,
    local_port: u16,
    remote: Ip,
    remote_port: u16,
    snd_nxt: u32,
    snd_una: u32,
    rcv_nxt: u32,
    rx: alloc::collections::VecDeque<u8>, // empfangen, noch nicht abgeholt
    ooo: Vec<(u32, Vec<u8>)>,   // zu frueh angekommene Stuecke
    peer_closed: bool,          // Gegenseite hat FIN geschickt
    reset: bool,
    fin_sent: bool,             // wir haben schon FIN geschickt (shutdown)
    born: u64,                  // Beginn (halb offene Verbindungen verfallen)
}

const RX_CAP: usize = 8 * 1024 * 1024;
const FLOWS_MAX: usize = 512;
const FLOW_MS: u64 = 180_000;

/// Firewall: von aussen erreichbar sind nur Ports, die der Besitzer freigegeben hat (Terminal:
/// `freigabe`). Programme duerfen weiter auf Ports hoeren, erreichbar sind sie dann nur vom
/// eigenen Rechner. Gilt bis zum Neustart.
static OPEN_PORTS: crate::sync::SpinLock = crate::sync::SpinLock::new();
static mut OPEN: Vec<u16> = Vec::new();
/// abgewiesene Pakete (Firewall, gefaelschte Absender, kaputte Pruefsummen)
pub static BLOCKED: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
pub static BAD_SUM: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
pub static SPOOFED: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

pub fn open_ports() -> Vec<u16> { let _g = OPEN_PORTS.lock(); unsafe { (*core::ptr::addr_of!(OPEN)).clone() } }
pub fn port_open(p: u16) -> bool { let _g = OPEN_PORTS.lock(); unsafe { (*core::ptr::addr_of!(OPEN)).contains(&p) } }
pub fn set_port_open(p: u16, on: bool) {
    let _g = OPEN_PORTS.lock();
    let v = unsafe { &mut *core::ptr::addr_of_mut!(OPEN) };
    v.retain(|&x| x != p);
    if on && v.len() < 64 { v.push(p); }
}
fn count(c: &core::sync::atomic::AtomicU64) { c.fetch_add(1, Ordering::Relaxed); }

pub struct Net {
    nic: Nic,
    /// weitere Netzwerkkarten (z. B. 2,5G + 1G auf einem Mainboard): genutzt wird die mit Kabel
    spare: Vec<Nic>,
    pub ip: Ip,
    pub mask: Ip,
    pub gateway: Ip,
    pub dns: Ip,
    arp: Vec<(Ip, [u8; 6])>,
    udp_in: Vec<(u16, Ip, u16, Vec<u8>)>,
    ping_reply: Option<(u16, u64)>,
    tcps: Vec<Tcp>,
    /// Server: Port -> fertig aufgebaute, noch nicht angenommene Verbindungen (Kennungen)
    listeners: Vec<(u16, alloc::collections::VecDeque<u16>)>,
    next_handle: u16,
    /// TCP-Segmente an den eigenen Rechner (127.0.0.1 / eigene IP), werden in poll zugestellt
    lo: alloc::collections::VecDeque<(Ip, Vec<u8>)>,
    frame: [u8; FRAME_BUF],
    ip_id: u16,
    /// UDP: wen haben wir angesprochen? Nur von dort kommen Antworten herein. (Port, Ziel, Zielport, zuletzt)
    flows: Vec<(u16, Ip, u16, u64)>,
    /// Begrenzung fuer Ping-Antworten und Rueckfragen: (Sekunde, Anzahl)
    rate: (u64, u32),
    last_clean: u64,
}

static LOCK: AtomicBool = AtomicBool::new(false);
/// zaehlt nach jedem verarbeiteten TCP-/UDP-Paket hoch (EPOLLET: gibt es Neues?)
pub static RX_SEQ: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
static mut NET: Option<Net> = None;

fn with<R>(f: impl FnOnce(&mut Net) -> R) -> Option<R> {
    while LOCK.compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed).is_err() {
        sched::yield_now();
    }
    let r = unsafe { (*core::ptr::addr_of_mut!(NET)).as_mut().map(f) };
    LOCK.store(false, Ordering::Release);
    r
}

pub fn install_all(mut nics: Vec<Nic>) {
    if nics.is_empty() { return; }
    // bevorzugt die Karte, an der schon ein Kabel steckt
    let first = nics.iter().position(|n| n.link_up()).unwrap_or(0);
    let nic = nics.remove(first);
    install(nic);
    with(|n| n.spare = nics);
}

pub fn install(nic: Nic) {
    unsafe {
        *core::ptr::addr_of_mut!(NET) = Some(Net {
            nic, spare: Vec::new(),
            ip: [0; 4], mask: [0; 4], gateway: [0; 4], dns: [0; 4],
            arp: Vec::new(), udp_in: Vec::new(), ping_reply: None, tcps: Vec::new(), listeners: Vec::new(), next_handle: 40000, lo: alloc::collections::VecDeque::new(),
            frame: [0; FRAME_BUF], ip_id: random_u32() as u16, flows: Vec::new(), rate: (0, 0), last_clean: 0,
        });
    }
}

pub fn present() -> bool {
    unsafe { (*core::ptr::addr_of!(NET)).is_some() }
}

pub struct Status {
    pub model: &'static str,
    pub mac: [u8; 6],
    pub link: bool,
    pub speed: u32,
    pub ip: Ip,
    pub mask: Ip,
    pub gateway: Ip,
    pub dns: Ip,
    pub sent: u64,
    pub received: u64,
}

pub fn status() -> Option<Status> {
    with(|n| Status {
        model: n.nic.model(), mac: n.nic.mac(), link: n.nic.link_up(), speed: n.nic.speed(),
        ip: n.ip, mask: n.mask, gateway: n.gateway, dns: n.dns,
        sent: n.nic.sent(), received: n.nic.received(),
    })
}

/// Weitere (gerade nicht benutzte) Netzwerkkarten, mit Kabel-Hinweis
pub fn other_nics() -> Vec<String> {
    with(|n| n.spare.iter().map(|s| format!("{}{}", s.model(), if s.link_up() { " mit Kabel" } else { "" })).collect()).unwrap_or_default()
}

pub fn has_ip() -> bool {
    with(|n| n.ip != [0; 4]).unwrap_or(false)
}

// ======================================================================= Senden

impl Net {
    fn eth_send(&mut self, dst: [u8; 6], ethertype: u16, payload: &[u8]) {
        let mut f = Vec::with_capacity(14 + payload.len());
        f.extend_from_slice(&dst);
        f.extend_from_slice(&self.nic.mac());
        f.extend_from_slice(&ethertype.to_be_bytes());
        f.extend_from_slice(payload);
        self.nic.send(&f);
    }

    fn arp_send(&mut self, op: u16, target_mac: [u8; 6], target_ip: Ip) {
        let mut p = Vec::with_capacity(28);
        p.extend_from_slice(&[0, 1, 8, 0, 6, 4]);
        p.extend_from_slice(&op.to_be_bytes());
        p.extend_from_slice(&self.nic.mac());
        p.extend_from_slice(&self.ip);
        p.extend_from_slice(&target_mac);
        p.extend_from_slice(&target_ip);
        let dst = if op == 1 { BROADCAST_MAC } else { target_mac };
        self.eth_send(dst, 0x0806, &p);
    }

    fn arp_lookup(&self, ip: Ip) -> Option<[u8; 6]> {
        if ip == [255; 4] { return Some(BROADCAST_MAC); }
        self.arp.iter().find(|(i, _)| *i == ip).map(|(_, m)| *m)
    }

    /// Naechster Hop: im eigenen Netz direkt, sonst ueber das Gateway
    fn next_hop(&self, dst: Ip) -> Ip {
        if dst == [255; 4] { return dst; }
        let local = (0..4).all(|i| dst[i] & self.mask[i] == self.ip[i] & self.mask[i]);
        if local { dst } else { self.gateway }
    }

    fn ip_send_to(&mut self, mac: [u8; 6], dst: Ip, proto: u8, payload: &[u8]) {
        let mut h = vec![0u8; 20];
        h[0] = 0x45;
        let total = (20 + payload.len()) as u16;
        h[2..4].copy_from_slice(&total.to_be_bytes());
        h[4..6].copy_from_slice(&self.ip_id.to_be_bytes());
        self.ip_id = self.ip_id.wrapping_add(1);
        h[6] = 0x40; // nicht fragmentieren
        h[8] = 64;
        h[9] = proto;
        h[12..16].copy_from_slice(&self.ip);
        h[16..20].copy_from_slice(&dst);
        let c = checksum(&h, 0);
        h[10..12].copy_from_slice(&c.to_be_bytes());
        h.extend_from_slice(payload);
        self.eth_send(mac, 0x0800, &h);
    }

    fn udp_packet(&self, src_port: u16, dst: Ip, dst_port: u16, data: &[u8]) -> Vec<u8> {
        let len = 8 + data.len();
        let mut u = Vec::with_capacity(len);
        u.extend_from_slice(&src_port.to_be_bytes());
        u.extend_from_slice(&dst_port.to_be_bytes());
        u.extend_from_slice(&(len as u16).to_be_bytes());
        u.extend_from_slice(&[0, 0]);
        u.extend_from_slice(data);
        let c = checksum(&u, pseudo_sum(self.ip, dst, 17, len));
        u[6..8].copy_from_slice(&(if c == 0 { 0xFFFF } else { c }).to_be_bytes());
        u
    }

    fn tcp_find(&self, handle: u16) -> Option<usize> {
        self.tcps.iter().position(|t| t.handle == handle)
    }

    /// Neue Kennung fuer eine angenommene Verbindung (40000..48999, getrennt von eigenen Ports)
    fn new_handle(&mut self) -> u16 {
        loop {
            let h = self.next_handle;
            self.next_handle = if h >= 48999 { 40000 } else { h + 1 };
            if self.tcp_find(h).is_none() { return h; }
        }
    }

    /// Segment senden; `seq` = None heisst ab snd_nxt (und snd_nxt weiterzaehlen)
    fn tcp_send(&mut self, i: usize, flags: u8, data: &[u8], seq: Option<u32>) {
        let Some(t) = self.tcps.get(i) else { return };
        let (lp, rp, remote, ack) = (t.local_port, t.remote_port, t.remote, t.rcv_nxt);
        let sq = seq.unwrap_or(t.snd_nxt);
        let window = (RX_CAP.saturating_sub(t.rx.len())).min(65535) as u16;
        let syn = flags & 0x02 != 0;
        let hl = if syn { 24 } else { 20 };
        let mut s = vec![0u8; hl];
        s[0..2].copy_from_slice(&lp.to_be_bytes());
        s[2..4].copy_from_slice(&rp.to_be_bytes());
        s[4..8].copy_from_slice(&sq.to_be_bytes());
        s[8..12].copy_from_slice(&ack.to_be_bytes());
        s[12] = ((hl / 4) as u8) << 4;
        s[13] = flags;
        s[14..16].copy_from_slice(&window.to_be_bytes());
        if syn { s[20..24].copy_from_slice(&[2, 4, 0x05, 0xB4]); } // MSS 1460
        s.extend_from_slice(data);
        let c = checksum(&s, pseudo_sum(self.ip, remote, 6, s.len()));
        s[16..18].copy_from_slice(&c.to_be_bytes());
        if self.is_local(remote) {
            // an uns selbst: nicht ueber die Netzwerkkarte, sondern direkt zustellen
            if self.lo.len() < 4096 { self.lo.push_back((remote, s)); }
        } else {
            let hop = self.next_hop(remote);
            if let Some(mac) = self.arp_lookup(hop) {
                self.ip_send_to(mac, remote, 6, &s);
            }
        }
        if seq.is_none() {
            let t = &mut self.tcps[i];
            t.snd_nxt = t.snd_nxt.wrapping_add(data.len() as u32 + if syn || flags & 1 != 0 { 1 } else { 0 });
        }
    }

    // ===================================================================== Empfangen

    /// Alle wartenden Frames verarbeiten
    /// Empfangene Pakete nach Art (fuer das Protokoll): ARP, IPv4, DHCP-Antworten, Sonstige
    pub fn rx_counts(&self) -> [u64; 4] { unsafe { RX_COUNTS } }

    /// Hoechstens 100 unaufgeforderte Antworten pro Sekunde (sonst waeren wir ein Verstaerker)
    fn may_answer(&mut self) -> bool {
        let s = ticks() / 1000;
        if self.rate.0 != s { self.rate = (s, 0); }
        self.rate.1 += 1;
        self.rate.1 <= 100
    }

    /// Ausgehendes UDP merken, damit die Antwort durch die Firewall darf
    fn note_flow(&mut self, lport: u16, ip: Ip, rport: u16) {
        let now = ticks();
        if let Some(f) = self.flows.iter_mut().find(|f| f.0 == lport && f.1 == ip && f.2 == rport) { f.3 = now; return; }
        if self.flows.len() >= FLOWS_MAX {
            if let Some(k) = (0..self.flows.len()).min_by_key(|&k| self.flows[k].3) { self.flows.swap_remove(k); }
        }
        self.flows.push((lport, ip, rport, now));
    }

    /// Einmal pro Sekunde: halb offene Verbindungen und alte UDP-Merker verwerfen
    fn cleanup(&mut self) {
        let now = ticks();
        if now < self.last_clean + 1000 { return; }
        self.last_clean = now;
        self.tcps.retain(|t| t.state != TcpState::SynRecv || now < t.born + 10_000);
        self.flows.retain(|f| now < f.3 + FLOW_MS);
    }

    fn is_local(&self, ip: Ip) -> bool { ip[0] == 127 || (ip == self.ip && ip != [0; 4]) }

    pub fn poll(&mut self) {
        self.cleanup();
        // Verbindungen zum eigenen Rechner
        for _ in 0..512 {
            let Some((src, seg)) = self.lo.pop_front() else { break };
            if seg.len() >= 20 { self.tcp_in(src, &seg); }
        }
        let mut buf = [0u8; FRAME_BUF];
        for _ in 0..256 {
            let Some(len) = self.nic.recv(&mut buf) else { break };
            self.frame[..len].copy_from_slice(&buf[..len]);
            self.handle(len);
        }
    }

    fn handle(&mut self, len: usize) {
        if len < 14 { return; }
        let f = self.frame;
        let f = &f[..len];
        let et = u16::from_be_bytes([f[12], f[13]]);
        let p = &f[14..];
        unsafe {
            match et {
                0x0806 => RX_COUNTS[0] += 1,
                0x0800 => {
                    RX_COUNTS[1] += 1;
                    // UDP an Port 68 = Antwort eines DHCP-Servers
                    if p.len() >= 24 && p[9] == 17 { let ihl = ((p[0] & 15) as usize) * 4; if p.len() >= ihl + 4 && u16::from_be_bytes([p[ihl + 2], p[ihl + 3]]) == 68 { RX_COUNTS[2] += 1; } }
                }
                _ => RX_COUNTS[3] += 1,
            }
        }
        match et {
            0x0806 if p.len() >= 28 => {
                let op = u16::from_be_bytes([p[6], p[7]]);
                let smac: [u8; 6] = p[8..14].try_into().unwrap();
                let sip: Ip = p[14..18].try_into().unwrap();
                let tip: Ip = p[24..28].try_into().unwrap();
                if p[0..6] != [0, 1, 8, 0, 6, 4] || smac[0] & 1 != 0 { return; }
                // Nur Nachbarn aus dem eigenen Netz, und nur, wenn die Meldung uns betrifft.
                // Niemand darf behaupten, er sei wir.
                let near = self.ip != [0; 4] && (0..4).all(|i| sip[i] & self.mask[i] == self.ip[i] & self.mask[i]);
                if near && sip != self.ip && tip == self.ip {
                    if let Some(e) = self.arp.iter_mut().find(|(i, _)| *i == sip) { e.1 = smac; }
                    else {
                        // Tabelle voll: aeltesten Eintrag ersetzen, aber nie das Gateway
                        if self.arp.len() >= 256 {
                            let gw = self.gateway;
                            if let Some(k) = self.arp.iter().position(|e| e.0 != gw) { self.arp.remove(k); }
                        }
                        self.arp.push((sip, smac));
                    }
                }
                if op == 1 && tip == self.ip && self.ip != [0; 4] && self.may_answer() {
                    self.arp_send(2, smac, sip);
                }
            }
            0x0800 if p.len() >= 20 => {
                let ihl = ((p[0] & 0xF) as usize) * 4;
                let total = (u16::from_be_bytes([p[2], p[3]]) as usize).min(p.len());
                if p[0] >> 4 != 4 || ihl < 20 || total < ihl { return; }
                if checksum(&p[..ihl], 0) != 0 { count(&BAD_SUM); return; }
                // Bruchstuecke setzen wir nicht zusammen: ein Teil darf nie als ganzes Paket gelten
                if u16::from_be_bytes([p[6], p[7]]) & 0x3FFF != 0 { return; }
                let proto = p[9];
                let src: Ip = p[12..16].try_into().unwrap();
                let smac: [u8; 6] = f[6..12].try_into().unwrap();
                let data = &p[ihl..total];
                let dst: Ip = p[16..20].try_into().unwrap();
                // Von aussen kann nichts kommen, was angeblich von uns selbst stammt
                if self.is_local(src) || src[0] >= 224 { count(&SPOOFED); return; }
                let me = self.ip != [0; 4] && dst == self.ip;
                let sum_ok = |n: usize| checksum(&data[..n], pseudo_sum(src, dst, proto, n)) == 0;
                match proto {
                    1 if data.len() >= 8 => {
                        if !me || checksum(data, 0) != 0 { return; }
                        if data[0] == 8 {
                            if !self.may_answer() { return; }
                            // Ping beantworten
                            let mut r = data.to_vec();
                            r[0] = 0;
                            r[2] = 0;
                            r[3] = 0;
                            let c = checksum(&r, 0);
                            r[2..4].copy_from_slice(&c.to_be_bytes());
                            self.ip_send_to(smac, src, 1, &r);
                        } else if data[0] == 0 {
                            let seq = u16::from_be_bytes([data[6], data[7]]);
                            self.ping_reply = Some((seq, ticks()));
                        }
                    }
                    17 if data.len() >= 8 => {
                        let sp = u16::from_be_bytes([data[0], data[1]]);
                        let dp = u16::from_be_bytes([data[2], data[3]]);
                        let ul = (u16::from_be_bytes([data[4], data[5]]) as usize).min(data.len());
                        if ul < 8 { return; }
                        if data[6..8] != [0, 0] && !sum_ok(ul) { count(&BAD_SUM); return; }
                        // Nur Antworten auf eigene Anfragen (oder freigegebene Ports); DHCP prueft selbst
                        let known = me && self.flows.iter().any(|f| f.0 == dp && f.1 == src && f.2 == sp);
                        if !known && dp != 68 && !(me && port_open(dp)) { count(&BLOCKED); return; }
                        // Rauschen im LAN (mDNS, SSDP, NetBIOS, LLMNR, WS-Discovery) gar nicht erst
                        // aufheben; bei voller Warteschlange die aelteste Meldung verwerfen, damit
                        // Antworten (DHCP, DNS) nie verloren gehen.
                        if ul >= 8 && !matches!(dp, 5353 | 1900 | 137 | 138 | 5355 | 3702 | 17500) {
                            if self.udp_in.len() >= 32 { self.udp_in.remove(0); }
                            self.udp_in.push((dp, src, sp, data[8..ul].to_vec()));
                            RX_SEQ.fetch_add(1, Ordering::Release);
                        }
                    }
                    6 if data.len() >= 20 && me => {
                        if !sum_ok(data.len()) { count(&BAD_SUM); return; }
                        self.tcp_in(src, data)
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    fn tcp_in(&mut self, src: Ip, s: &[u8]) {
        self.tcp_seg(src, s);
        RX_SEQ.fetch_add(1, Ordering::Release);
    }

    fn tcp_seg(&mut self, src: Ip, s: &[u8]) {
        let sp = u16::from_be_bytes([s[0], s[1]]);
        let dp = u16::from_be_bytes([s[2], s[3]]);
        let seq = u32::from_be_bytes([s[4], s[5], s[6], s[7]]);
        let ack = u32::from_be_bytes([s[8], s[9], s[10], s[11]]);
        let off = ((s[12] >> 4) as usize) * 4;
        let flags = s[13];
        if off < 20 || off > s.len() { return; }
        let payload = &s[off..];
        let Some(i) = self.tcps.iter().position(|t| t.local_port == dp && t.remote_port == sp && t.remote == src) else {
            // neue Verbindung zu einem Server-Port: SYN annehmen, SYN-ACK schicken
            if flags & 0x17 == 0x02 && self.listeners.iter().any(|l| l.0 == dp) {
                // Firewall: von aussen nur auf freigegebene Ports
                if !self.is_local(src) && !port_open(dp) { count(&BLOCKED); return; }
                let pending = self.tcps.iter().filter(|t| t.local_port == dp && t.state == TcpState::SynRecv).count();
                if pending >= 64 || self.tcps.len() >= 1024 { return; }
                let h = self.new_handle();
                let isn = random_u32(); // nicht vorhersagbar: sonst liessen sich Verbindungen faelschen
                self.tcps.push(Tcp {
                    handle: h, state: TcpState::SynRecv, local_port: dp, remote: src, remote_port: sp,
                    snd_nxt: isn, snd_una: isn, rcv_nxt: seq.wrapping_add(1), rx: alloc::collections::VecDeque::new(),
                    ooo: Vec::new(), peer_closed: false, reset: false, fin_sent: false, born: ticks(),
                });
                let k = self.tcps.len() - 1;
                self.tcp_send(k, 0x12, &[], None);
            } else if flags & 0x04 == 0 && self.is_local(src) {
                // niemand hoert auf dem Port (eigener Rechner): Gegenseite sofort ablehnen
                let me = self.ip;
                if let Some(t) = self.tcps.iter_mut().find(|t| t.local_port == sp && t.remote_port == dp && (t.remote[0] == 127 || t.remote == me)) {
                    t.reset = true;
                    t.state = TcpState::Closed;
                }
            }
            return;
        };
        let t = &mut self.tcps[i];
        if flags & 0x04 != 0 {
            // Abbruch nur mit genau passender Nummer glauben (RFC 5961), sonst koennte jeder mit
            // geratenen Paketen fremde Verbindungen kappen
            let ok = match t.state {
                TcpState::SynSent => flags & 0x10 != 0 && ack == t.snd_nxt,
                _ => seq == t.rcv_nxt,
            };
            if ok {
                t.reset = true;
                t.state = TcpState::Closed;
            } else if t.state == TcpState::Established && seq.wrapping_sub(t.rcv_nxt) < RX_CAP as u32 && self.may_answer() {
                self.tcp_send(i, 0x10, &[], None); // echte Gegenstelle antwortet darauf mit der richtigen Nummer
            }
            return;
        }
        if t.state == TcpState::Closed { return; }
        if t.state == TcpState::SynRecv {
            if flags & 0x02 != 0 {
                // SYN wiederholt: SYN-ACK noch einmal
                let sq = t.snd_nxt.wrapping_sub(1);
                self.tcp_send(i, 0x12, &[], Some(sq));
                return;
            }
            if flags & 0x10 == 0 || ack != t.snd_nxt { return; }
            t.snd_una = ack;
            t.state = TcpState::Established;
            let (h, lp) = (t.handle, t.local_port);
            if let Some(l) = self.listeners.iter_mut().find(|l| l.0 == lp) { l.1.push_back(h); }
        }
        let t = &mut self.tcps[i];
        let mut need_ack = false;
        if t.state == TcpState::SynSent {
            if flags & 0x12 == 0x12 && ack == t.snd_nxt {
                t.rcv_nxt = seq.wrapping_add(1);
                t.snd_una = ack;
                t.state = TcpState::Established;
                need_ack = true;
            }
        } else {
            // Ohne glaubwuerdige Bestaetigungsnummer keine Daten annehmen (blindes Einschleusen, RFC 5961)
            if flags & 0x12 != 0x10 || t.snd_nxt.wrapping_sub(ack) as i32 > 1 << 24 || (ack.wrapping_sub(t.snd_nxt) as i32) > 0 {
                if flags & 0x02 != 0 && self.may_answer() { self.tcp_send(i, 0x10, &[], None); }
                return;
            }
            if ack.wrapping_sub(t.snd_una) as i32 > 0 && t.snd_nxt.wrapping_sub(ack) as i32 >= 0 {
                t.snd_una = ack;
            }
            let fin = flags & 0x01 != 0;
            if !payload.is_empty() || fin {
                need_ack = true;
                let mut data = payload;
                let mut sq = seq;
                // Schon (teilweise) erhalten? Nur den neuen Rest nehmen
                let behind = t.rcv_nxt.wrapping_sub(sq) as i32;
                if behind > 0 {
                    if behind as usize >= data.len() && !(fin && behind as usize == data.len()) { data = &[]; }
                    else { data = &data[(behind as usize).min(data.len())..]; }
                    sq = t.rcv_nxt;
                }
                if sq == t.rcv_nxt {
                    if t.rx.len() + data.len() <= RX_CAP {
                        t.rx.extend(data.iter().copied());
                        t.rcv_nxt = t.rcv_nxt.wrapping_add(data.len() as u32);
                        if fin && !t.peer_closed {
                            t.rcv_nxt = t.rcv_nxt.wrapping_add(1);
                            t.peer_closed = true;
                        }
                        // passende, frueher angekommene Stuecke anhaengen
                        loop {
                            let nxt = t.rcv_nxt;
                            let Some(k) = t.ooo.iter().position(|(q, _)| *q == nxt) else { break };
                            let (_, d) = t.ooo.swap_remove(k);
                            t.rx.extend(d.iter().copied());
                            t.rcv_nxt = t.rcv_nxt.wrapping_add(d.len() as u32);
                        }
                        let r = t.rcv_nxt;
                        t.ooo.retain(|(q, _)| q.wrapping_sub(r) as i32 > 0);
                    }
                } else if sq.wrapping_sub(t.rcv_nxt) < RX_CAP as u32 && !data.is_empty() && t.ooo.len() < 128 {
                    if !t.ooo.iter().any(|(q, _)| *q == sq) { t.ooo.push((sq, data.to_vec())); }
                }
            }
        }
        if need_ack {
            self.tcp_send(i, 0x10, &[], None);
        }
    }
}

// ======================================================================= Hilfen fuer Aufrufer

/// Wartet (bis `ms`), bis `check` etwas liefert; verarbeitet dabei Pakete
fn wait<R>(ms: u64, mut check: impl FnMut(&mut Net) -> Option<R>) -> Option<R> {
    let end = ticks() + ms;
    while ticks() < end {
        if let Some(Some(r)) = with(|n| { n.poll(); check(n) }) {
            return Some(r);
        }
        sched::sleep_ms(1);
    }
    None
}

/// MAC-Adresse zu einer IP herausfinden
fn resolve(ip: Ip) -> Option<[u8; 6]> {
    let hop = with(|n| n.next_hop(ip))?;
    for _ in 0..3 {
        if let Some(Some(m)) = with(|n| n.arp_lookup(hop)) { return Some(m); }
        with(|n| n.arp_send(1, [0; 6], hop));
        if let Some(m) = wait(500, |n| n.arp_lookup(hop)) { return Some(m); }
    }
    None
}

pub fn udp_send(src_port: u16, dst: Ip, dst_port: u16, data: &[u8]) -> bool {
    let Some(mac) = resolve(dst) else { return false };
    with(|n| {
        n.note_flow(src_port, dst, dst_port);
        let pkt = n.udp_packet(src_port, dst, dst_port, data);
        n.ip_send_to(mac, dst, 17, &pkt);
    });
    true
}

/// Antwort abwarten, die `ok` (Absender, dessen Port, Inhalt) akzeptiert; alles andere auf dem Port verwerfen
fn udp_recv(port: u16, ms: u64, ok: impl Fn(Ip, u16, &[u8]) -> bool) -> Option<Vec<u8>> {
    wait(ms, |n| {
        while let Some(i) = n.udp_in.iter().position(|p| p.0 == port) {
            let (_, ip, sp, d) = n.udp_in.remove(i);
            if ok(ip, sp, &d) { return Some(d); }
        }
        None
    })
}

static mut RX_COUNTS: [u64; 4] = [0; 4];

fn nlog(s: String) { crate::klog::log(&alloc::format!("Netz: {}", s)); }

// ======================================================================= DHCP

pub fn dhcp() -> Result<u32, &'static str> {
    let mac = with(|n| n.nic.mac()).ok_or("Keine Netzwerkkarte")?;
    let xid = random_u32();
    let build = |kind: u8, req: Option<(Ip, Ip)>| -> Vec<u8> {
        let mut m = vec![0u8; 240];
        m[0] = 1; m[1] = 1; m[2] = 6;
        m[4..8].copy_from_slice(&xid.to_be_bytes());
        m[10] = 0x80; // Antwort als Broadcast
        m[28..34].copy_from_slice(&mac);
        m[236..240].copy_from_slice(&[99, 130, 83, 99]);
        m.extend_from_slice(&[53, 1, kind]);
        if let Some((ip, server)) = req {
            m.extend_from_slice(&[50, 4]); m.extend_from_slice(&ip);
            m.extend_from_slice(&[54, 4]); m.extend_from_slice(&server);
        }
        m.extend_from_slice(&[12, 6]); m.extend_from_slice(b"rostos");
        m.extend_from_slice(&[55, 3, 1, 3, 6, 255]);
        m
    };
    let parse = |d: &[u8]| -> Option<(u8, Ip, Ip, Ip, Ip, Ip, u32)> {
        if d.len() < 240 || d[0] != 2 || d[4..8] != xid.to_be_bytes() { return None; }
        let yiaddr: Ip = d[16..20].try_into().ok()?;
        if d[28..34] != mac || yiaddr[0] == 0 && d.get(240..243) != Some(&[53, 1, 6]) || yiaddr[0] == 127 || yiaddr[0] >= 224 { return None; }
        let (mut kind, mut mask, mut router, mut dns, mut server, mut lease) = (0, [255, 255, 255, 0], [0; 4], [0; 4], [0; 4], 86400u32);
        let mut i = 240;
        while i + 1 < d.len() && d[i] != 255 {
            if d[i] == 0 { i += 1; continue; }
            let (t, l) = (d[i], d[i + 1] as usize);
            let v = d.get(i + 2..i + 2 + l)?;
            match t {
                53 if l >= 1 => kind = v[0],
                1 if l >= 4 => mask = v[..4].try_into().ok()?,
                3 if l >= 4 => router = v[..4].try_into().ok()?,
                6 if l >= 4 => dns = v[..4].try_into().ok()?,
                54 if l >= 4 => server = v[..4].try_into().ok()?,
                51 if l >= 4 => lease = u32::from_be_bytes(v[..4].try_into().ok()?),
                _ => {}
            }
            i += 2 + l;
        }
        Some((kind, yiaddr, mask, router, dns, server, lease))
    };
    let send = |m: &[u8]| {
        with(|n| {
            let pkt = n.udp_packet(68, [255; 4], 67, m);
            n.ip_send_to(BROADCAST_MAC, [255; 4], 17, &pkt);
        });
    };
    for attempt in 1..=3 {
        // alte Antworten aus der Warteschlange werfen
        with(|n| n.udp_in.retain(|p| p.0 != 68));
        nlog(alloc::format!("DHCP-Anfrage (DISCOVER) gesendet, Versuch {}", attempt));
        send(&build(1, None));
        let offer = wait(3000, |n| {
            let i = n.udp_in.iter().position(|p| p.0 == 68)?;
            let (_, _, _, d) = n.udp_in.remove(i);
            parse(&d).filter(|o| o.0 == 2)
        });
        let Some((_, ip, _, _, _, server, _)) = offer else {
            let c = with(|n| n.rx_counts()).unwrap_or([0; 4]);
            nlog(alloc::format!("keine Antwort vom DHCP-Server (3 s) - empfangen bisher: ARP {}, IPv4 {}, DHCP {}, andere {}", c[0], c[1], c[2], c[3]));
            continue
        };
        nlog(alloc::format!("Angebot (OFFER) von {}: {}", ip_str(server), ip_str(ip)));
        send(&build(3, Some((ip, server))));
        let ack = wait(2000, |n| {
            let i = n.udp_in.iter().position(|p| p.0 == 68)?;
            let (_, _, _, d) = n.udp_in.remove(i);
            parse(&d).filter(|o| o.0 == 5 || o.0 == 6)
        });
        match &ack {
            Some((6, ..)) => nlog(String::from("Router lehnt ab (NAK) - neuer Versuch")),
            None => nlog(String::from("keine Bestätigung (ACK) vom Router")),
            _ => {}
        }
        if let Some((5, ip, mask, router, dns, _, lease)) = ack {
            nlog(alloc::format!("verbunden: IP {}, Maske {}, Gateway {}, DNS {}, gültig {} s", ip_str(ip), ip_str(mask), ip_str(router), ip_str(dns), lease));
            with(|n| {
                n.ip = ip;
                n.mask = mask;
                n.gateway = router;
                n.dns = if dns == [0; 4] { router } else { dns };
            });
            // Gateway gleich bekannt machen
            let _ = resolve(router);
            return Ok(lease);
        }
    }
    Err("Keine Antwort vom DHCP-Server")
}

// ======================================================================= Ping, DNS

/// Ping: gibt die Antwortzeit in ms zurueck
pub fn ping(dst: Ip, seq: u16) -> Option<u64> {
    let mac = resolve(dst)?;
    let start = ticks();
    with(|n| {
        n.ping_reply = None;
        let mut m = vec![8u8, 0, 0, 0, 0x52, 0x4F];
        m.extend_from_slice(&seq.to_be_bytes());
        m.extend_from_slice(b"RostOS-Ping-0123456789abcdef");
        let c = checksum(&m, 0);
        m[2..4].copy_from_slice(&c.to_be_bytes());
        n.ip_send_to(mac, dst, 1, &m);
    });
    wait(2000, |n| match n.ping_reply {
        Some((s, t)) if s == seq => Some(t.saturating_sub(start)),
        _ => None,
    })
}

/// Namen ueber DNS in eine IP-Adresse aufloesen
pub fn dns(name: &str) -> Result<Ip, &'static str> {
    if let Some(ip) = parse_ip(name) { return Ok(ip); }
    let server = with(|n| n.dns).ok_or("Kein Netzwerk")?;
    if server == [0; 4] { return Err("Kein DNS-Server (keine IP-Adresse)"); }
    // Kennung UND Port zufaellig: sonst koennte jemand die Antwort erraten und falsche Adressen unterschieben
    let rnd = random_u32();
    let id = rnd as u16;
    let mut q = Vec::new();
    q.extend_from_slice(&id.to_be_bytes());
    q.extend_from_slice(&[1, 0, 0, 1, 0, 0, 0, 0, 0, 0]);
    for label in name.trim_end_matches('.').split('.') {
        if label.is_empty() || label.len() > 63 { return Err("Ungültiger Name"); }
        q.push(label.len() as u8);
        q.extend_from_slice(label.as_bytes());
    }
    q.extend_from_slice(&[0, 0, 1, 0, 1]);
    let port = 49152 + ((rnd >> 16) % 16000) as u16;
    let question = q[12..].to_vec();
    for _ in 0..2 {
        if !udp_send(port, server, 53, &q) { return Err("DNS-Server nicht erreichbar"); }
        let Some(r) = udp_recv(port, 2000, |ip, sp, r| ip == server && sp == 53 && r.len() >= 12 + question.len()
            && r[0..2] == id.to_be_bytes() && r[2] & 0x80 != 0 && r[4..6] == [0, 1] && r[12..12 + question.len()].eq_ignore_ascii_case(&question)) else { continue };
        if r[3] & 0x0F == 3 { return Err("Name nicht gefunden"); }
        let an = u16::from_be_bytes([r[6], r[7]]);
        // Frage ueberspringen
        let mut i = 12 + question.len();
        for _ in 0..an {
            if i >= r.len() { break; }
            // Name (meist komprimiert)
            if r[i] & 0xC0 == 0xC0 { i += 2; } else {
                while i < r.len() && r[i] != 0 { i += r[i] as usize + 1; }
                i += 1;
            }
            if i + 10 > r.len() { break; }
            let ty = u16::from_be_bytes([r[i], r[i + 1]]);
            let rl = u16::from_be_bytes([r[i + 8], r[i + 9]]) as usize;
            i += 10;
            if ty == 1 && rl == 4 && i + 4 <= r.len() {
                return Ok([r[i], r[i + 1], r[i + 2], r[i + 3]]);
            }
            i += rl;
        }
        return Err("Keine IPv4-Adresse gefunden");
    }
    Err("Keine Antwort vom DNS-Server")
}

// ======================================================================= TCP + HTTP

/// Offene TCP-Verbindung. Wird beim Verwerfen geschlossen.
pub struct TcpConn {
    port: u16,
}

impl TcpConn {
    pub fn connect(dst: Ip, port: u16) -> Result<TcpConn, &'static str> {
        if !with(|n| n.is_local(dst)).unwrap_or(false) { resolve(dst).ok_or("Ziel nicht erreichbar")?; }
        let isn = random_u32();
        let first = 49152 + (random_u32() % 15800) as u16;
        let local_port = with(|n| {
            let mut p = first;
            while n.tcp_find(p).is_some() { p = if p >= 65000 { 49152 } else { p + 1 }; }
            n.tcps.push(Tcp {
                handle: p, state: TcpState::SynSent, local_port: p, remote: dst, remote_port: port,
                snd_nxt: isn, snd_una: isn, rcv_nxt: 0, rx: alloc::collections::VecDeque::new(), ooo: Vec::new(), peer_closed: false, reset: false, fin_sent: false, born: ticks(),
            });
            p
        }).ok_or("Kein Netzwerk")?;
        let c = TcpConn { port: local_port };
        for _ in 0..4 {
            with(|n| if let Some(i) = n.tcp_find(local_port) {
                n.tcps[i].snd_nxt = isn;
                n.tcp_send(i, 0x02, &[], None);
            });
            let r = wait(1500, |n| match n.tcp_find(local_port).map(|i| &n.tcps[i]) {
                Some(t) if t.state == TcpState::Established => Some(true),
                Some(t) if t.reset => Some(false),
                _ => None,
            });
            match r {
                Some(true) => return Ok(c),
                Some(false) => return Err("Verbindung abgelehnt"),
                None => {}
            }
        }
        Err("Zeitüberschreitung beim Verbinden")
    }

    /// Alles senden (bis zu 8 Segmente unterwegs, verlorene werden wiederholt)
    pub fn write_all(&self, data: &[u8]) -> Result<(), &'static str> {
        let port = self.port;
        for burst in data.chunks(1400 * 8) {
            let mut ok = false;
            for _ in 0..8 {
                let start = with(|n| {
                    let i = n.tcp_find(port)?;
                    let s0 = n.tcps[i].snd_una;
                    if n.tcps[i].state != TcpState::Established { return None; }
                    for (k, seg) in burst.chunks(1400).enumerate() {
                        n.tcp_send(i, 0x18, seg, Some(s0.wrapping_add((k * 1400) as u32)));
                    }
                    n.tcps[i].snd_nxt = s0.wrapping_add(burst.len() as u32);
                    Some(s0)
                }).flatten().ok_or("Verbindung getrennt")?;
                let target = start.wrapping_add(burst.len() as u32);
                if wait(1000, |n| n.tcp_find(port).map(|i| &n.tcps[i]).filter(|t| t.snd_una.wrapping_sub(target) as i32 >= 0 || t.reset).map(|_| ())).is_some() {
                    ok = true;
                    break;
                }
            }
            if !ok { return Err("Daten wurden nicht bestätigt"); }
        }
        Ok(())
    }

    /// Lesen; wartet bis zu `ms`. Ok(0) = Gegenseite hat geschlossen.
    /// Err("timeout") = in der Zeit nichts angekommen.
    pub fn read(&self, buf: &mut [u8], ms: u64) -> Result<usize, &'static str> {
        let port = self.port;
        let r = wait(ms, |n| {
            let i = n.tcp_find(port)?;
            let t = &mut n.tcps[i];
            if !t.rx.is_empty() {
                let k = take_rx(&mut t.rx, buf, false);
                // Fenster wieder aufgemacht: Bescheid geben
                n.tcp_send(i, 0x10, &[], None);
                return Some(Ok(k));
            }
            if t.peer_closed || t.state == TcpState::Closed { return Some(Ok(0)); }
            None
        });
        match r {
            Some(x) => x,
            None => with(|n| n.tcp_find(port).is_some()).filter(|&b| b).map(|_| Err("timeout")).unwrap_or(Err("Verbindung getrennt")),
        }
    }
}

impl Drop for TcpConn {
    fn drop(&mut self) {
        let port = self.port;
        with(|n| {
            if let Some(i) = n.tcp_find(port) {
                if n.tcps[i].state == TcpState::Established && !n.tcps[i].fin_sent { n.tcp_send(i, 0x11, &[], None); }
                n.tcps.remove(i);
            }
        });
    }
}

// ----------------------------------------------------------- fuer die Linux-Schicht (Sockets)
// Verbindungen werden ueber den lokalen Port angesprochen.

pub fn sock_connect(dst: Ip, port: u16) -> Result<u16, &'static str> {
    let c = TcpConn::connect(dst, port)?;
    let p = c.port;
    core::mem::forget(c);
    Ok(p)
}

pub fn sock_send(port: u16, data: &[u8]) -> Result<(), &'static str> {
    let c = TcpConn { port };
    let r = c.write_all(data);
    core::mem::forget(c);
    r
}

pub fn sock_close(port: u16) { drop(TcpConn { port }); }

/// Senderichtung schliessen (shutdown SHUT_WR): FIN schicken, Empfangen geht weiter
pub fn sock_shutdown_write(port: u16) {
    with(|n| if let Some(i) = n.tcp_find(port) {
        if n.tcps[i].state == TcpState::Established && !n.tcps[i].fin_sent {
            n.tcps[i].fin_sent = true;
            n.tcp_send(i, 0x11, &[], None);
        }
    });
}

/// Nicht blockierend lesen: None = noch nichts da; Some(0) = Ende
pub fn sock_try_read(port: u16, buf: &mut [u8], peek: bool) -> Option<usize> {
    with(|n| {
        n.poll();
        let Some(i) = n.tcp_find(port) else { return Some(0) };
        let t = &mut n.tcps[i];
        if !t.rx.is_empty() {
            let k = take_rx(&mut t.rx, buf, peek);
            if !peek {
                n.tcp_send(i, 0x10, &[], None);
            }
            return Some(k);
        }
        if t.peer_closed || t.reset || t.state == TcpState::Closed { return Some(0); }
        None
    }).flatten()
}

/// (lesbar, schreibbar)
pub fn sock_ready(port: u16) -> (bool, bool) {
    with(|n| match n.tcp_find(port).map(|i| &n.tcps[i]) {
        None => (true, true),
        Some(t) => (!t.rx.is_empty() || t.peer_closed || t.reset || t.state == TcpState::Closed, t.state != TcpState::SynSent),
    }).unwrap_or((true, true))
}

pub fn udp_ready(port: u16) -> bool { with(|n| n.udp_in.iter().any(|p| p.0 == port)).unwrap_or(false) }

/// Datagramm abholen: (Absender, Absender-Port, Daten)
pub fn udp_take(port: u16) -> Option<(Ip, u16, Vec<u8>)> {
    with(|n| {
        let i = n.udp_in.iter().position(|p| p.0 == port)?;
        let (_, ip, sp, d) = n.udp_in.remove(i);
        Some((ip, sp, d))
    }).flatten()
}

/// Server-Port oeffnen (false = schon belegt)
pub fn sock_listen(port: u16) -> bool {
    with(|n| {
        if n.listeners.iter().any(|l| l.0 == port) { return false; }
        n.listeners.push((port, alloc::collections::VecDeque::new()));
        true
    }).unwrap_or(false)
}

/// Server-Port schliessen; nicht angenommene Verbindungen werden getrennt
pub fn sock_unlisten(port: u16) {
    with(|n| {
        let Some(k) = n.listeners.iter().position(|l| l.0 == port) else { return };
        let (_, q) = n.listeners.remove(k);
        for h in q {
            if let Some(i) = n.tcp_find(h) { n.tcp_send(i, 0x14, &[], None); n.tcps.remove(i); }
        }
        // halb aufgebaute Verbindungen ebenso
        while let Some(i) = n.tcps.iter().position(|t| t.local_port == port && t.state == TcpState::SynRecv) {
            n.tcp_send(i, 0x14, &[], None);
            n.tcps.remove(i);
        }
    });
}

/// Fertige Verbindung abholen: (Kennung, Gegenstelle, deren Port)
pub fn sock_accept(port: u16) -> Option<(u16, Ip, u16)> {
    with(|n| { n.poll(); accept_in(n, port) }).flatten()
}

/// Wie sock_accept, aber ohne Warten auf die Sperre: None = belegt
pub fn sock_accept_now(port: u16) -> Option<Option<(u16, Ip, u16)>> {
    try_with(|n| { n.poll(); accept_in(n, port) })
}

fn accept_in(n: &mut Net, port: u16) -> Option<(u16, Ip, u16)> {
    let l = n.listeners.iter_mut().find(|l| l.0 == port)?;
    let h = l.1.pop_front()?;
    let t = n.tcps.iter().find(|t| t.handle == h)?;
    Some((h, t.remote, t.remote_port))
}

/// Wartet eine Verbindung auf Annahme? (fuer poll)
pub fn listen_ready(port: u16) -> bool {
    with(|n| { n.poll(); n.listeners.iter().any(|l| l.0 == port && !l.1.is_empty()) }).unwrap_or(false)
}

pub fn listen_ready_now(port: u16) -> Option<bool> {
    try_with(|n| { n.poll(); n.listeners.iter().any(|l| l.0 == port && !l.1.is_empty()) })
}

/// Eingegangene Pakete verarbeiten
pub fn pump() { with(|n| n.poll()); }

pub fn local_ip() -> Ip { with(|n| n.ip).unwrap_or([0; 4]) }

/// Aus dem Empfangspuffer kopieren (und entfernen, ausser bei peek)
fn take_rx(rx: &mut alloc::collections::VecDeque<u8>, buf: &mut [u8], peek: bool) -> usize {
    let k = rx.len().min(buf.len());
    let (a, b) = rx.as_slices();
    let ka = a.len().min(k);
    buf[..ka].copy_from_slice(&a[..ka]);
    if k > ka { buf[ka..k].copy_from_slice(&b[..k - ka]); }
    if !peek { rx.drain(..k); }
    k
}

/// Wie with, aber ohne Warten: None, wenn der Netzwerkstapel gerade belegt ist
/// (fuer Systemaufrufe, die nicht warten duerfen)
fn try_with<R>(f: impl FnOnce(&mut Net) -> R) -> Option<R> {
    if LOCK.compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed).is_err() { return None; }
    let r = unsafe { (*core::ptr::addr_of_mut!(NET)).as_mut().map(f) };
    LOCK.store(false, Ordering::Release);
    r
}

/// Schneller Weg fuer recv: None = belegt; Some(None) = nichts da; Some(Some(n)) = gelesen (0 = Ende)
pub fn sock_read_now(port: u16, buf: &mut [u8], peek: bool) -> Option<Option<usize>> {
    try_with(|n| {
        n.poll();
        let Some(i) = n.tcp_find(port) else { return Some(0) };
        let t = &mut n.tcps[i];
        if !t.rx.is_empty() {
            let k = take_rx(&mut t.rx, buf, peek);
            if !peek { n.tcp_send(i, 0x10, &[], None); }
            return Some(k);
        }
        if t.peer_closed || t.reset || t.state == TcpState::Closed { return Some(0); }
        None
    })
}

/// Schneller Weg fuer poll: None = belegt
pub fn sock_ready_now(port: u16) -> Option<(bool, bool)> {
    try_with(|n| {
        n.poll();
        match n.tcp_find(port).map(|i| &n.tcps[i]) {
            None => (true, true),
            Some(t) => (!t.rx.is_empty() || t.peer_closed || t.reset || t.state == TcpState::Closed, t.state != TcpState::SynSent),
        }
    })
}

pub fn udp_ready_now(port: u16) -> Option<bool> {
    try_with(|n| { n.poll(); n.udp_in.iter().any(|p| p.0 == port) })
}

/// HTTP(S)-GET fuer das Terminal. Gibt Statuszeile und Inhalt zurueck.
pub fn http_get(url: &str) -> Result<(String, Vec<u8>), String> {
    let r = crate::http::fetch(url).map_err(String::from)?;
    Ok((r.status_line, r.body))
}

// ======================================================================= Hintergrund-Task

/// "Neu verbinden" aus den Einstellungen
pub static RECONNECT: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
/// Zustand fuer die Anzeige: 0 kein Kabel, 1 suche Adresse, 2 verbunden
pub static STATE: core::sync::atomic::AtomicU8 = core::sync::atomic::AtomicU8::new(0);

/// Beantwortet ARP und Ping und kuemmert sich um die IP-Adresse:
/// wartet auf das Kabel, fragt per DHCP so lange nach, bis eine Antwort kommt
/// (viele Switches lassen erst 30 s nach dem Einstecken Daten durch), erneuert
/// die Adresse rechtzeitig und verbindet nach Ab-/Anstecken des Kabels neu.
pub fn task() {
    use core::sync::atomic::Ordering::Relaxed;
    let mut had_link = false;
    let mut next_try = 0u64;
    let mut backoff = 2000u64;
    let mut renew_at = u64::MAX;
    let mut told_searching = false;
    loop {
        with(|n| n.poll());
        let now = ticks();
        let mut link = with(|n| n.nic.link_up()).unwrap_or(false);
        // Kein Kabel an dieser Karte, aber an einer anderen? Dann auf die wechseln.
        if !link {
            let switched = with(|n| {
                let k = n.spare.iter().position(|s| s.link_up())?;
                let other = n.spare.remove(k);
                let old = core::mem::replace(&mut n.nic, other);
                n.spare.push(old);
                n.ip = [0; 4];
                n.arp.clear();
                Some(n.nic.model())
            }).flatten();
            if let Some(m) = switched {
                nlog(alloc::format!("Kabel steckt an anderer Karte: wechsle zu {}", m));
                link = true;
                had_link = false;
            }
        }
        if RECONNECT.swap(false, Relaxed) {
            nlog(String::from("Neu verbinden angefordert"));
            with(|n| { n.ip = [0; 4]; });
            next_try = now; backoff = 2000; told_searching = false;
        }
        if !link {
            if had_link {
                with(|n| { n.ip = [0; 4]; });
                crate::desktop::notify(String::from("Netzwerk: Kabel getrennt"));
                nlog(String::from("Kabel getrennt"));
            } else if now % 30_000 < 6 {
                nlog(String::from("kein Kabel erkannt (Link down)"));
            }
            had_link = false;
            STATE.store(0, Relaxed);
            sched::sleep_ms(50);
            continue;
        }
        if !had_link {
            // Kabel (wieder) da: kurz warten, bis die Verbindung ausgehandelt ist
            had_link = true;
            nlog(alloc::format!("Kabel erkannt, {} Mbit/s ({})", with(|n| n.nic.speed()).unwrap_or(0), with(|n| n.nic.model()).unwrap_or("?")));
            next_try = now + 1500;
            backoff = 2000;
            renew_at = u64::MAX;
        }
        let have_ip = has_ip();
        if (!have_ip && now >= next_try) || (have_ip && now >= renew_at) {
            if !have_ip { STATE.store(1, Relaxed); }
            match dhcp() {
                Ok(lease) => {
                    STATE.store(2, Relaxed);
                    // nach der halben Leasezeit erneuern (mindestens 1 Minute)
                    renew_at = ticks() + (lease.max(120) as u64 / 2) * 1000;
                    if !have_ip {
                        if let Some(s) = status() { crate::desktop::notify(format!("Netzwerk verbunden: {}", ip_str(s.ip))); }
                    }
                    backoff = 2000;
                    told_searching = false;
                }
                Err(_) if have_ip => { renew_at = ticks() + 60_000; } // Adresse behalten, spaeter erneut
                Err(e) => {
                    if !told_searching {
                        crate::desktop::notify(format!("Netzwerk: {} – versuche es weiter …", e));
                        told_searching = true;
                    }
                    next_try = ticks() + backoff;
                    backoff = (backoff * 2).min(30_000);
                }
            }
        }
        sched::sleep_ms(5);
    }
}
