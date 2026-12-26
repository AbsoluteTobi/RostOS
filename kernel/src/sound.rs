//! Sound: Treiber fuer Intel High Definition Audio (HDA) + Mixer.
//!
//! - Controller zuruecksetzen, Befehle an den Codec ueber CORB/RIRB
//! - Im Codec automatisch den Weg vom Wandler (DAC) zu Lautsprecher/Kopfhoerer
//!   suchen, Verstaerker freischalten
//! - Ausgabe: 48 kHz, 16 Bit, Stereo, Ringpuffer per DMA
//! - Mixer-Task mit 8 Stimmen (Sinus, Rechteck, Rauschen) mit Huellkurve

extern crate alloc;

use crate::memory;
use crate::pci::Device;
use alloc::string::String;
use alloc::vec::Vec;
use alloc::format;
use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

const RATE: u32 = 48_000;
const BUF_FRAMES: usize = 8192; // ~170 ms Ringpuffer
const BDL_ENTRIES: usize = 4;

pub struct Hda {
    mmio: u64,
    corb: u64,
    rirb: u64,
    corb_wp: u16,
    rirb_rp: u16,
    stream: u64,  // Register des Ausgabestreams
    buf: u64,     // Audiodaten (BUF_FRAMES * 4 Bytes)
    write_pos: usize,
    pub info: Vec<String>,
    dac: (u32, u32), // (Codec, Knoten) des ersten Ausgangs
    amp_steps: u32,
    /// alle benutzten Wandler (Codec, Knoten, Lautstaerke-Stufen): Rueckseite, Front-Kopfhoerer ...
    dacs: Vec<(u32, u32, u32)>,
    immediate: bool, // Ausweichweg, falls CORB/RIRB nicht antwortet
}

unsafe fn r8(a: u64) -> u8 { read_volatile(a as *const u8) }
unsafe fn r16(a: u64) -> u16 { read_volatile(a as *const u16) }
unsafe fn r32(a: u64) -> u32 { read_volatile(a as *const u32) }
unsafe fn w8(a: u64, v: u8) { write_volatile(a as *mut u8, v) }
unsafe fn w16(a: u64, v: u16) { write_volatile(a as *mut u16, v) }
unsafe fn w32(a: u64, v: u32) { write_volatile(a as *mut u32, v) }

fn spin(n: u64) { for _ in 0..n { core::hint::spin_loop(); } }

impl Hda {
    pub fn init(devs: &[Device]) -> Option<Hda> {
        // Onboard-Sound (Intel/AMD) vor dem HDMI-Ton der Grafikkarte (NVIDIA/AMD-GPU) nehmen.
        // Neuere Intel-Chipsaetze melden sich mit aktivem DSP als Klasse 04/01 statt 04/03.
        let hda = |d: &&Device| d.class == 0x04 && (d.subclass == 0x03 || (d.subclass == 0x01 && d.vendor == 0x8086));
        let d = devs.iter().filter(hda).find(|d| d.vendor == 0x8086 || d.vendor == 0x1022)
            .or_else(|| devs.iter().filter(hda).find(|d| d.vendor != 0x10DE))
            .or_else(|| devs.iter().find(hda))?;
        let gpu_audio = devs.iter().filter(hda).filter(|x| x.vendor == 0x10DE).count();
        d.enable_dma();
        let bar = d.bar(0);
        let mut mmio = (bar & !0xF) as u64;
        if bar & 0x6 == 0x4 { mmio |= (d.bar(1) as u64) << 32; }
        if mmio == 0 { return None; }
        memory::map_mmio(mmio, 0x4000);
        let page = |o| -> Option<u64> {
            let p = memory::alloc_pages(o)?;
            unsafe { crate::mem::memset(p as *mut u8, 0, 4096 << o) };
            Some(p)
        };
        unsafe {
            // Controller-Reset
            w32(mmio + 0x08, r32(mmio + 0x08) & !1);
            for _ in 0..1_000_000 { if r32(mmio + 0x08) & 1 == 0 { break; } spin(10); }
            spin(10_000);
            w32(mmio + 0x08, r32(mmio + 0x08) | 1);
            for _ in 0..1_000_000 { if r32(mmio + 0x08) & 1 != 0 { break; } spin(10); }
            spin(2_000_000); // Codecs melden sich
            let gcap = r16(mmio);
            let iss = ((gcap >> 8) & 0xF) as u64;
            let oss = ((gcap >> 12) & 0xF) as u64;
            if oss == 0 { return None; }
            let codecs = r16(mmio + 0x0E);

            let mut h = Hda {
                mmio,
                corb: page(0)?,
                rirb: page(0)?,
                corb_wp: 0,
                rirb_rp: 0,
                stream: mmio + 0x80 + iss * 0x20,
                buf: page(6)?, // 256 KiB (wir brauchen 32 KiB, Rest Reserve)
                write_pos: 0,
                info: Vec::new(),
                dac: (0, 0),
                amp_steps: 0,
                dacs: Vec::new(),
                immediate: false,
            };
            // CORB (Befehle) und RIRB (Antworten) einrichten
            w8(mmio + 0x4C, 0);
            w8(mmio + 0x5C, 0);
            spin(10_000);
            w32(mmio + 0x40, h.corb as u32);
            w32(mmio + 0x44, (h.corb >> 32) as u32);
            w8(mmio + 0x4E, 2); // 256 Eintraege
            w16(mmio + 0x4A, 1 << 15);
            for _ in 0..100_000 { if r16(mmio + 0x4A) & (1 << 15) != 0 { break; } }
            w16(mmio + 0x4A, 0);
            for _ in 0..100_000 { if r16(mmio + 0x4A) & (1 << 15) == 0 { break; } }
            w16(mmio + 0x48, 0);
            w32(mmio + 0x50, h.rirb as u32);
            w32(mmio + 0x54, (h.rirb >> 32) as u32);
            w8(mmio + 0x5E, 2);
            w16(mmio + 0x58, 1 << 15);
            w16(mmio + 0x5A, 0xFF); // Antwortzaehler fuer Interrupts (wir quittieren selbst)
            w8(mmio + 0x4C, 2); // CORB laeuft
            w8(mmio + 0x5C, 2); // RIRB laeuft
            spin(10_000);

            h.info.push(format!("Controller: {:04x}:{:04x}, {} Ausgabe-Streams", d.vendor, d.device, oss));
            if gpu_audio > 0 && d.vendor != 0x10DE { h.info.push(String::from("NVIDIA-HDMI-Ton gefunden (noch nicht genutzt)")); }
            // Antwortet der Codec ueber CORB/RIRB? Sonst Immediate-Command-Schnittstelle
            let first = (0..15u32).find(|c| codecs & (1 << c) != 0).unwrap_or(0);
            let via_corb = h.cmd(first, 0, 0xF0000);
            if via_corb.is_none() || via_corb == Some(0) {
                h.immediate = true;
                w8(mmio + 0x4C, 0);
                w8(mmio + 0x5C, 0);
                h.info.push(String::from("CORB/RIRB stumm, nutze Immediate Commands"));
            }
            let mask = if codecs == 0 { 1 } else { codecs };
            for c in 0..15u32 {
                if mask & (1 << c) == 0 { continue; }
                if h.setup_codec(c) { break; }
            }
            if h.dac.1 == 0 {
                h.info.push(String::from("Kein Ausgabeweg im Codec gefunden"));
                return Some(h);
            }
            h.start_stream(page(0)?);
            Some(h)
        }
    }

    /// Befehl an den Codec senden und Antwort abwarten
    fn cmd(&mut self, codec: u32, nid: u32, verb: u32) -> Option<u32> {
        if self.immediate {
            return unsafe { self.cmd_immediate((codec << 28) | (nid << 20) | verb) };
        }
        unsafe {
            self.corb_wp = (self.corb_wp + 1) % 256;
            w32(self.corb + self.corb_wp as u64 * 4, (codec << 28) | (nid << 20) | verb);
            w16(self.mmio + 0x48, self.corb_wp);
            for _ in 0..200_000 {
                let wp = r16(self.mmio + 0x58) & 0xFF;
                if wp != self.rirb_rp {
                    self.rirb_rp = (self.rirb_rp + 1) % 256;
                    let resp = r32(self.rirb + self.rirb_rp as u64 * 8);
                    w8(self.mmio + 0x5D, 0x05); // RIRB-Status quittieren, sonst haelt der Controller an
                    return Some(resp);
                }
                spin(10);
            }
            None
        }
    }

    unsafe fn cmd_immediate(&mut self, v: u32) -> Option<u32> {
        let m = self.mmio;
        for _ in 0..100_000 { if r16(m + 0x68) & 1 == 0 { break; } spin(10); }
        w16(m + 0x68, 2); // altes Ergebnis quittieren
        w32(m + 0x60, v);
        w16(m + 0x68, 1);
        for _ in 0..200_000 {
            let st = r16(m + 0x68);
            if st & 1 == 0 && st & 2 != 0 {
                let r = r32(m + 0x64);
                w16(m + 0x68, 2);
                return Some(r);
            }
            spin(10);
        }
        None
    }

    fn param(&mut self, c: u32, n: u32, p: u32) -> u32 {
        self.cmd(c, n, 0xF0000 | p).unwrap_or(0)
    }

    fn connections(&mut self, c: u32, n: u32) -> Vec<u32> {
        let len = self.param(c, n, 0x0E);
        let long = len & 0x80 != 0;
        let count = len & 0x7F;
        let mut out = Vec::new();
        let mut i = 0;
        while i < count {
            let r = self.cmd(c, n, 0xF0200 | i).unwrap_or(0);
            if long {
                out.push(r & 0xFFFF);
                if i + 1 < count { out.push(r >> 16); }
                i += 2;
            } else {
                for k in 0..4 {
                    if i + k < count { out.push((r >> (8 * k)) & 0xFF); }
                }
                i += 4;
            }
        }
        out
    }

    fn widget_type(&mut self, c: u32, n: u32) -> u32 {
        (self.param(c, n, 0x09) >> 20) & 0xF
    }

    fn unmute(&mut self, c: u32, n: u32) {
        let caps = self.param(c, n, 0x09);
        if caps & (1 << 2) != 0 {
            let steps = (self.param(c, n, 0x12) >> 8) & 0x7F;
            self.cmd(c, n, 0x3B000 | steps); // Ausgang, links+rechts, laut
        }
        if caps & (1 << 1) != 0 {
            for idx in 0..4 {
                let steps = (self.param(c, n, 0x0D) >> 8) & 0x7F;
                self.cmd(c, n, 0x37000 | (idx << 8) | steps); // Eingaenge
            }
        }
    }

    /// Von einem Knoten aus einen Weg zu einem DAC suchen (Tiefensuche)
    fn find_dac(&mut self, c: u32, n: u32, depth: u32) -> Option<u32> {
        if depth > 6 { return None; }
        let ty = self.widget_type(c, n);
        if ty == 0 { return Some(n); } // Ausgabewandler
        let conns = self.connections(c, n);
        for (i, &next) in conns.iter().enumerate() {
            if let Some(dac) = self.find_dac(c, next, depth + 1) {
                self.cmd(c, n, 0x70100 | i as u32); // Eingang auswaehlen
                self.cmd(c, n, 0x70500); // Strom an (D0)
                self.unmute(c, n);
                return Some(dac);
            }
        }
        None
    }

    fn setup_codec(&mut self, c: u32) -> bool {
        let vendor = self.param(c, 0, 0x00);
        let sub = self.param(c, 0, 0x04);
        let (start, count) = ((sub >> 16) & 0xFF, sub & 0xFF);
        let mut afg = 0;
        for n in start..start + count {
            if self.param(c, n, 0x05) & 0xFF == 1 { afg = n; }
        }
        if afg == 0 {
            self.info.push(format!("Codec {}: Hersteller {:08x}, Knoten {}..{}, keine Audio-Gruppe", c, vendor, start, start + count));
            return false;
        }
        self.cmd(c, afg, 0x70500); // Audio-Funktionsgruppe einschalten
        spin(100_000);
        let sub = self.param(c, afg, 0x04);
        let (ws, wc) = ((sub >> 16) & 0xFF, sub & 0xFF);
        self.info.push(format!("Codec {}: {:04x}:{:04x}, {} Knoten", c, vendor >> 16, vendor & 0xFFFF, wc));
        // Ausgabe-Pins: Lautsprecher, Kopfhoerer, Line-Out
        let mut pins: Vec<(u32, u32)> = Vec::new();
        for n in ws..ws + wc {
            if self.widget_type(c, n) != 4 { continue; }
            let pcaps = self.param(c, n, 0x0C);
            if pcaps & (1 << 4) == 0 { continue; } // kann nicht ausgeben
            let cfg = self.cmd(c, n, 0xF1C00).unwrap_or(0);
            let conn = cfg >> 30;
            let dev = (cfg >> 20) & 0xF;
            if conn == 1 { continue; } // nicht angeschlossen
            let prio = match dev { 1 => 0, 2 => 1, 0 => 2, _ => 3 };
            pins.push((prio, n));
        }
        pins.sort();
        let mut found = false;
        for &(prio, pin) in &pins {
            if let Some(dac) = self.find_dac(c, pin, 0) {
                let ctl = if prio == 1 { 0xC0 } else { 0x40 };
                self.cmd(c, pin, 0x70500); // Pin einschalten
                self.cmd(c, pin, 0x70700 | ctl); // Ausgang (+ Kopfhoerer-Verstaerker)
                self.cmd(c, pin, 0x70C02); // EAPD (externer Verstaerker) an
                self.unmute(c, pin);
                let name = match prio { 0 => "Lautsprecher", 1 => "Kopfhörer", 2 => "Line-Out", _ => "Ausgang" };
                self.info.push(format!("Ausgabe: {} (Pin {}) <- DAC {}", name, pin, dac));
                // jeder Wandler bekommt denselben Datenstrom: alle Buchsen spielen gleichzeitig
                if !self.dacs.iter().any(|d| d.0 == c && d.1 == dac) {
                    let steps = (self.param(c, dac, 0x12) >> 8) & 0x7F;
                    self.dacs.push((c, dac, steps));
                }
                if !found {
                    self.dac = (c, dac);
                    self.amp_steps = (self.param(c, dac, 0x12) >> 8) & 0x7F;
                    found = true;
                }
            }
        }
        if found {
            for (c, dac, _) in self.dacs.clone() {
                self.cmd(c, dac, 0x70500);
                self.cmd(c, dac, 0x70610); // Stream 1, Kanal 0
                self.cmd(c, dac, 0x20011); // 48 kHz, 16 Bit, Stereo
            }
            self.set_volume(8);
        }
        found
    }

    pub fn set_volume(&mut self, vol: u32) {
        if self.dac.1 == 0 { return; }
        let mute = if vol == 0 { 0x80 } else { 0 };
        for (c, dac, steps) in self.dacs.clone() {
            let gain = steps.max(1) * vol.min(10) / 10;
            self.cmd(c, dac, 0x3B000 | mute | gain);
        }
    }

    unsafe fn start_stream(&mut self, bdl: u64) {
        let s = self.stream;
        // Stream zuruecksetzen
        w8(s, r8(s) | 1);
        for _ in 0..100_000 { if r8(s) & 1 != 0 { break; } }
        w8(s, r8(s) & !1);
        for _ in 0..100_000 { if r8(s) & 1 == 0 { break; } }
        // Pufferliste: 4 Abschnitte
        let total = (BUF_FRAMES * 4) as u32;
        let part = total / BDL_ENTRIES as u32;
        for i in 0..BDL_ENTRIES as u64 {
            let e = bdl + i * 16;
            w32(e, (self.buf + i * part as u64) as u32);
            w32(e + 4, ((self.buf + i * part as u64) >> 32) as u32);
            w32(e + 8, part);
            w32(e + 12, 0);
        }
        w32(s + 0x08, total);
        w16(s + 0x0C, (BDL_ENTRIES - 1) as u16);
        w16(s + 0x12, 0x0011);
        w32(s + 0x18, bdl as u32);
        w32(s + 0x1C, (bdl >> 32) as u32);
        // Stream-Nummer 1, starten
        w8(s + 2, (r8(s + 2) & 0x0F) | (1 << 4));
        w8(s, r8(s) | 2);
    }

    fn play_pos(&self) -> usize {
        unsafe { (r32(self.stream + 0x04) as usize / 4) % BUF_FRAMES }
    }

    /// Ringpuffer bis kurz vor die Abspielposition mit neuen Samples fuellen
    fn fill(&mut self, mixer: &mut Mixer) {
        if self.dac.1 == 0 { return; }
        let play = self.play_pos();
        let ahead = BUF_FRAMES / 2; // ~85 ms Vorlauf
        let target = (play + ahead) % BUF_FRAMES;
        let mut n = (target + BUF_FRAMES - self.write_pos) % BUF_FRAMES;
        if n > ahead { n = 0; }
        let out = self.buf as *mut i16;
        for _ in 0..n {
            let (l, r) = mixer.next();
            unsafe {
                write_volatile(out.add(self.write_pos * 2), l);
                write_volatile(out.add(self.write_pos * 2 + 1), r);
            }
            self.write_pos = (self.write_pos + 1) % BUF_FRAMES;
        }
    }
}

// ======================================================================= Mixer

#[derive(Clone, Copy, PartialEq)]
pub enum Wave {
    Sine,
    Square,
    Triangle,
    Noise,
}

#[derive(Clone, Copy)]
struct Voice {
    wave: Wave,
    freq: f32,
    freq_end: f32,
    phase: f32,
    vol: f32,
    len: u32,     // Samples gesamt
    pos: u32,
    delay: u32,   // Samples bis Start
    active: bool,
}

pub struct Mixer {
    voices: [Voice; 8],
    noise: u32,
}

impl Mixer {
    const fn new() -> Self {
        Mixer {
            voices: [Voice { wave: Wave::Sine, freq: 0.0, freq_end: 0.0, phase: 0.0, vol: 0.0, len: 0, pos: 0, delay: 0, active: false }; 8],
            noise: 0x1234_5678,
        }
    }

    fn next(&mut self) -> (i16, i16) {
        let mut acc = 0.0f32;
        for v in self.voices.iter_mut() {
            if !v.active { continue; }
            if v.delay > 0 { v.delay -= 1; continue; }
            let t = v.pos as f32 / v.len as f32;
            let f = v.freq + (v.freq_end - v.freq) * t;
            v.phase += f / RATE as f32;
            if v.phase >= 1.0 { v.phase -= 1.0; }
            let s = match v.wave {
                Wave::Sine => libm::sinf(v.phase * core::f32::consts::TAU),
                Wave::Square => if v.phase < 0.5 { 0.6 } else { -0.6 },
                Wave::Triangle => 4.0 * (v.phase - 0.5).abs() - 1.0,
                Wave::Noise => {
                    self.noise ^= self.noise << 13;
                    self.noise ^= self.noise >> 17;
                    self.noise ^= self.noise << 5;
                    (self.noise as f32 / u32::MAX as f32) * 2.0 - 1.0
                }
            };
            // Huellkurve: kurzer Anschlag, sanftes Ausklingen
            let attack = (v.pos as f32 / 200.0).min(1.0);
            let release = 1.0 - t;
            acc += s * v.vol * attack * release * release;
            v.pos += 1;
            if v.pos >= v.len { v.active = false; }
        }
        let master = VOLUME.load(Ordering::Relaxed) as f32 / 10.0;
        let x = (acc * master * 9000.0).clamp(-32000.0, 32000.0) as i16;
        (x, x)
    }

    fn add(&mut self, wave: Wave, freq: f32, freq_end: f32, ms: u32, vol: f32, delay_ms: u32) {
        let v = Voice {
            wave, freq, freq_end, phase: 0.0, vol,
            len: (RATE * ms / 1000).max(1), pos: 0, delay: RATE * delay_ms / 1000, active: true,
        };
        if let Some(slot) = self.voices.iter_mut().find(|v| !v.active) {
            *slot = v;
        } else {
            self.voices[0] = v;
        }
    }
}

// ======================================================================= Globaler Zugriff

static LOCK: AtomicBool = AtomicBool::new(false);
static mut HDA: Option<Hda> = None;
static mut MIXER: Mixer = Mixer::new();
static VOLUME: AtomicU32 = AtomicU32::new(7);
pub static EFFECTS: AtomicBool = AtomicBool::new(true);

fn with<R>(f: impl FnOnce(&mut Option<Hda>, &mut Mixer) -> R) -> R {
    while LOCK.compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed).is_err() {
        crate::sched::yield_now();
    }
    let r = unsafe { f(&mut *core::ptr::addr_of_mut!(HDA), &mut *core::ptr::addr_of_mut!(MIXER)) };
    LOCK.store(false, Ordering::Release);
    r
}

pub fn install(h: Hda) {
    with(|g, _| *g = Some(h));
}

pub fn present() -> bool {
    with(|g, _| g.as_ref().map_or(false, |h| h.dac.1 != 0))
}

pub fn info() -> Vec<String> {
    with(|g, _| g.as_ref().map(|h| h.info.clone()).unwrap_or_default())
}

pub fn volume() -> u32 {
    VOLUME.load(Ordering::Relaxed)
}

pub fn set_volume(v: u32) {
    VOLUME.store(v.min(10), Ordering::Relaxed);
}

/// Ton spielen (Frequenz in Hz, Dauer in ms)
pub fn tone(wave: Wave, freq: f32, ms: u32) {
    with(|_, m| m.add(wave, freq, freq, ms, 0.5, 0));
}

/// Fertige Soundeffekte
#[derive(Clone, Copy)]
pub enum Sfx {
    Startup,
    Click,
    Notify,
    Eat,
    Die,
    Bounce,
    Wall,
    Score,
    Brick,
    LoseLife,
    Win,
}

pub fn sfx(s: Sfx) {
    if !EFFECTS.load(Ordering::Relaxed) { return; }
    with(|_, m| match s {
        Sfx::Startup => {
            // aufsteigender Akkord: A-Dur
            for (i, f) in [220.0, 277.2, 329.6, 440.0, 554.4].iter().enumerate() {
                m.add(Wave::Sine, *f, *f, 900 - i as u32 * 80, 0.35, i as u32 * 90);
            }
            m.add(Wave::Triangle, 880.0, 880.0, 600, 0.15, 450);
        }
        Sfx::Click => m.add(Wave::Sine, 1200.0, 900.0, 35, 0.25, 0),
        Sfx::Notify => {
            m.add(Wave::Sine, 880.0, 880.0, 120, 0.3, 0);
            m.add(Wave::Sine, 1320.0, 1320.0, 160, 0.3, 90);
        }
        Sfx::Eat => m.add(Wave::Square, 600.0, 1200.0, 80, 0.3, 0),
        Sfx::Die => m.add(Wave::Square, 400.0, 80.0, 500, 0.35, 0),
        Sfx::Bounce => m.add(Wave::Square, 440.0, 440.0, 40, 0.3, 0),
        Sfx::Wall => m.add(Wave::Square, 220.0, 220.0, 40, 0.25, 0),
        Sfx::Score => {
            m.add(Wave::Square, 523.0, 523.0, 90, 0.3, 0);
            m.add(Wave::Square, 784.0, 784.0, 140, 0.3, 90);
        }
        Sfx::Brick => m.add(Wave::Triangle, 900.0, 700.0, 60, 0.4, 0),
        Sfx::LoseLife => m.add(Wave::Noise, 300.0, 100.0, 300, 0.25, 0),
        Sfx::Win => {
            for (i, f) in [523.0, 659.0, 784.0, 1047.0].iter().enumerate() {
                m.add(Wave::Square, *f, *f, 180, 0.25, i as u32 * 120);
            }
        }
    });
}

/// Mixer-Task: haelt den Ringpuffer gefuellt
pub fn task() {
    let mut last_vol = 99;
    loop {
        with(|g, m| {
            if let Some(h) = g.as_mut() {
                let v = VOLUME.load(Ordering::Relaxed);
                if v != last_vol {
                    h.set_volume(if v == 0 { 0 } else { 10 });
                    last_vol = v;
                }
                h.fill(m);
            }
        });
        crate::sched::sleep_ms(10);
    }
}
