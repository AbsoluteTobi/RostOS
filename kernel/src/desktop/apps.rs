//! Fenster-Apps: Terminal, Wallpaper-Studio, Aufgaben, Einstellungen, Info.

extern crate alloc;

use super::ui::{self, hit, Icon, TEXT, TEXT_DIM};
use super::wallpaper::{self, Fx, ALL_FX};
use super::{Action, Sys};
use crate::gfx::{blend, Font, Screen};
use crate::idt::ticks;
use crate::input;
use crate::sched::{self, State, TaskInfo};
use crate::{fs, memory, rtc, services, sfmt};
use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;
use alloc::format;

#[derive(Clone, Copy, PartialEq)]
pub enum AppKind {
    Terminal,
    Studio,
    Tasks,
    Settings,
    About,
    Memory,
    Files,
    Installer,
    Program,
    Browser,
    Nodes,
}

impl AppKind {
    pub fn icon(self) -> Icon {
        match self {
            AppKind::Terminal => Icon::Terminal,
            AppKind::Studio => Icon::Studio,
            AppKind::Tasks => Icon::Tasks,
            AppKind::Settings => Icon::Settings,
            AppKind::About => Icon::About,
            AppKind::Memory => Icon::Memory,
            AppKind::Files => Icon::Folder,
            AppKind::Installer => Icon::Install,
            AppKind::Program => Icon::Cube,
            AppKind::Browser => Icon::Globe,
            AppKind::Nodes => Icon::Nodes,
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            AppKind::Terminal => "Terminal",
            AppKind::Studio => "Wallpaper-Studio",
            AppKind::Tasks => "Aufgaben",
            AppKind::Settings => "Einstellungen",
            AppKind::About => "Über RostOS",
            AppKind::Memory => "Speicher",
            AppKind::Files => "Dateien",
            AppKind::Installer => "RostOS installieren",
            AppKind::Program => "Programm",
            AppKind::Browser => "RostBrowser",
            AppKind::Nodes => "RostNodes",
        }
    }
    pub fn create(self) -> Box<dyn App> {
        match self {
            AppKind::Terminal => Box::new(Terminal::new()),
            AppKind::Studio => Box::new(Studio::new()),
            AppKind::Tasks => Box::new(Tasks::new()),
            AppKind::Settings => Box::new(super::settings::Settings::new()),
            AppKind::About => Box::new(About),
            AppKind::Memory => Box::new(MemoryApp::new()),
            AppKind::Files => Box::new(super::files::Files::new()),
            AppKind::Installer => Box::new(super::installer::Installer::new()),
            // Programmfenster entstehen nur ueber proc (siehe progwin.rs)
            AppKind::Program => Box::new(About),
            AppKind::Browser => Box::new(super::browser::Browser::new()),
            AppKind::Nodes => Box::new(super::nodes::NodeEditor::new(None)),
        }
    }
}

pub enum Ev {
    Down(i32, i32),
    Drag(i32, i32),
    Up,
    Char(char),
    Key(u8),
    /// Mausrad: Schritte (positiv = nach unten), Position relativ zum Inhalt
    Scroll(i32, i32, i32),
    /// rechte (1) oder mittlere (2) Maustaste: gedrueckt?, Position (nur fuer raw_input)
    Button(u8, bool, i32, i32),
    /// Taste mit Linux-Code: gedrueckt? (nur fuer raw_input, dann ohne Char/Key)
    Raw(u32, bool),
}

pub trait App {
    fn kind(&self) -> AppKind;
    fn size(&self) -> (i32, i32);
    /// Inhalt zeichnen; (mx, my) = Maus relativ zum Inhalt
    fn draw(&mut self, s: &mut Screen, sys: &mut Sys, mx: i32, my: i32);
    fn event(&mut self, _ev: Ev, _sys: &mut Sys) {}
    /// Eigener Fenstertitel (sonst der Name der App-Art)
    fn title(&self) -> Option<&str> { None }
    /// true = Fenster soll geschlossen werden (z. B. Programm beendet)
    fn finished(&self) -> bool { false }
    /// Kann das Fenster die Groesse aendern (maximieren)?
    fn resizable(&self) -> bool { false }
    /// Moechte Tasten und Maustasten roh (Linux-Programme uebersetzen selbst)
    fn raw_input(&self) -> bool { false }
    /// Fenster bekommt oder verliert die Tastatur (wird in jedem Bild gemeldet)
    fn set_focused(&mut self, _on: bool) {}
    /// Neue Inhaltsgroesse (nur wenn resizable)
    fn resize(&mut self, _w: i32, _h: i32) {}
    /// Wunsch an den Fenstermanager (z. B. aus einer programmeigenen Titelleiste)
    fn take_request(&mut self) -> Option<WinReq> { None }
    /// Der Fenstermanager hat das Fenster maximiert bzw. wiederhergestellt
    fn set_maximized(&mut self, _on: bool) {}
}

#[derive(Clone, Copy, PartialEq)]
pub enum WinReq { Move, Maximize, Unmaximize, Minimize, /// Groesse ziehen (rechts, unten)
    Resize(bool, bool) }

const PALETTE: [u32; 16] = [
    0x000000, 0x07001A, 0x020814, 0x0B1A3A, 0x3A0B4A, 0x001A0D, 0x1A0A00, 0x202020,
    0x00E5FF, 0x00FFA3, 0x39FF88, 0xFFD23F, 0xF74C00, 0xFF2E88, 0xC000FF, 0xFFFFFF,
];

// =================================================================== Terminal

pub struct Terminal {
    lines: Vec<String>,
    input: String,
    cwd: String,
    running: Option<u32>, // Prozess, dessen Ausgabe hier erscheint
    partial: String,
    /// Mausrad: so viele Zeilen nach oben zurueckgescrollt (0 = ganz unten)
    back: usize,
    /// aktueller Farbzustand des Programms (Vordergrund-Index, fett)
    sgr: (u8, bool),
    w: i32,
    h: i32,
}

/// Farbmarken in Terminalzeilen: Zeichen aus dem privaten Unicode-Bereich, U+E000 + Farbindex
/// (0 = Standard, 1..=16 = die 16 ANSI-Farben, 17.. = 256-Farben-Palette)
const COLOR_MARK: u32 = 0xE000;
fn is_mark(c: char) -> bool { (COLOR_MARK..COLOR_MARK + 300).contains(&(c as u32)) }

fn sgr_mark(params: &str, st: &mut (u8, bool)) -> char {
    let v: Vec<u32> = params.split(';').map(|p| p.parse().unwrap_or(0)).collect();
    let mut i = 0;
    while i < v.len() {
        match v[i] {
            0 => *st = (0, false),
            1 => st.1 = true,
            22 => st.1 = false,
            39 => st.0 = 0,
            30..=37 => st.0 = (v[i] - 30 + 1) as u8,
            90..=97 => st.0 = (v[i] - 90 + 9) as u8,
            38 if v.get(i + 1) == Some(&5) => { st.0 = (*v.get(i + 2).unwrap_or(&7)).min(254) as u8 + 1; i += 2; }
            38 if v.get(i + 1) == Some(&2) => { i += 4; }
            _ => {}
        }
        i += 1;
    }
    // fett + Grundfarbe = helle Farbe (wie in den meisten Terminals)
    let idx = if st.1 && (1..=8).contains(&st.0) { st.0 + 8 } else { st.0 };
    char::from_u32(COLOR_MARK + idx as u32).unwrap_or(' ')
}

fn mark_color(c: char, default: u32) -> u32 {
    const ANSI: [u32; 16] = [0x2E3440, 0xFF6B6B, 0x7EE787, 0xF2CC60, 0x6CB6FF, 0xD2A8FF, 0x56D4DD, 0xD0D7DE,
                             0x8B949E, 0xFF7B72, 0x56F27A, 0xFFD54A, 0x58A6FF, 0xE38BFF, 0x39D9E6, 0xFFFFFF];
    let i = c as u32 - COLOR_MARK;
    if i == 0 { return default; }
    let n = i - 1;
    match n {
        0..=15 => ANSI[n as usize],
        // 256 Farben: 16..231 Farbwuerfel, 232..255 Grau
        16..=231 => {
            let n = n - 16;
            let l = |x: u32| if x == 0 { 0 } else { 55 + x * 40 };
            (l(n / 36) << 16) | (l(n / 6 % 6) << 8) | l(n % 6)
        }
        _ => { let g = 8 + (n.min(255) - 232) * 10; (g << 16) | (g << 8) | g }
    }
}

/// Zeile mit Farbmarken zeichnen; liefert die Breite
fn draw_colored(s: &mut Screen, x: i32, y: i32, line: &str, default: u32) -> i32 {
    let mut cx = x;
    let mut col = default;
    let mut seg = String::new();
    for c in line.chars() {
        if is_mark(c) {
            if !seg.is_empty() { cx += s.mtext(cx, y, &seg, Font::Small, col); seg.clear(); }
            col = mark_color(c, default);
        } else { seg.push(c); }
    }
    if !seg.is_empty() { cx += s.mtext(cx, y, &seg, Font::Small, col); }
    cx - x
}

impl Terminal {
    fn new() -> Self {
        let mut t = Terminal { lines: Vec::new(), input: String::new(), cwd: String::from("/"), running: None, partial: String::new(), back: 0, sgr: (0, false), w: 780, h: 460 };
        t.print("RostOS Terminal  -  'hilfe' zeigt alle Befehle");
        t.print("");
        t
    }
    fn print(&mut self, s: &str) {
        // lange Zeilen umbrechen (Fensterbreite in Zeichen)
        let cols = ((self.size().0 - 24) / Font::Small.width().max(1)).max(20) as usize;
        // Farbmarken (siehe COLOR_MARK) zaehlen nicht als Zeichen; Farbe gilt in der Folgezeile weiter
        let mut cur = String::new();
        let mut n = 0;
        let mut color: Option<char> = None;
        let mut pushed = false;
        for c in s.chars() {
            if is_mark(c) { color = Some(c); cur.push(c); continue; }
            if n == cols {
                self.lines.push(core::mem::take(&mut cur));
                pushed = true;
                n = 0;
                if let Some(m) = color { cur.push(m); }
            }
            cur.push(c);
            n += 1;
        }
        if !cur.is_empty() || !pushed { self.lines.push(cur); }
        while self.lines.len() > 1000 { self.lines.remove(0); }
    }
    /// Programm (.rapp) starten; seine Ausgabe erscheint in diesem Terminal
    fn run_program(&mut self, path: &str) {
        self.run_program_args(path, &[String::from(path)]);
    }

    fn run_program_args(&mut self, path: &str, args: &[String]) {
        match crate::proc::start_file_args(path, args, true) {
            Ok(pid) => {
                self.print(&format!("Starte {} (Prozess {}) ...", path, pid));
                self.running = Some(pid);
                self.partial.clear();
            }
            Err(e) => self.print(&format!("Kann nicht starten: {}", e)),
        }
    }

    /// Ausgabe des laufenden Programms abholen
    fn poll_program(&mut self) {
        let Some(pid) = self.running else { return };
        match crate::proc::take_output(pid) {
            Some((out, fin)) => {
                if !out.is_empty() {
                    // Terminal-Steuerzeichen (ANSI-Escape, Wagenruecklauf) entfernen
                    let mut clean = core::mem::take(&mut self.partial);
                    clean.reserve(out.len());
                    let mut it = out.chars().peekable();
                    while let Some(c) = it.next() {
                        match c {
                            '\x1b' => {
                                if it.peek() == Some(&'[') {
                                    it.next();
                                    let mut params = String::new();
                                    let mut fin = ' ';
                                    while let Some(&d) = it.peek() { it.next(); if d.is_ascii_alphabetic() || d == '~' { fin = d; break; } params.push(d); }
                                    // Farben (SGR) als Farbmarke merken, alles andere (Cursor usw.) weglassen
                                    if fin == 'm' { clean.push(sgr_mark(&params, &mut self.sgr)); }
                                } else if it.peek() == Some(&']') {
                                    // OSC (Fenstertitel): bis BEL oder ESC \\ ueberspringen
                                    while let Some(d) = it.next() { if d == '\x07' { break; } if d == '\x1b' { it.next(); break; } }
                                } else { it.next(); }
                            }
                            // Wagenruecklauf ohne Zeilenende: Zeile neu schreiben (Fortschrittsbalken)
                            '\r' => if it.peek() != Some(&'\n') { let st = clean.rfind('\n').map_or(0, |i| i + 1); clean.truncate(st); },
                            '\x07' | '\x01' | '\x02' => {}
                            '\t' => clean.push_str("    "),
                            c => clean.push(c),
                        }
                    }
                    self.partial = clean;
                    while let Some(i) = self.partial.find('\n') {
                        let line: String = self.partial[..i].into();
                        self.print(&line);
                        self.partial.drain(..=i);
                    }
                }
                if let Some(msg) = fin {
                    if !self.partial.is_empty() { let l = core::mem::take(&mut self.partial); self.print(&l); }
                    self.print(&format!("[Programm {}]", msg));
                    self.running = None;
                }
            }
            None => self.running = None,
        }
    }

    fn path(&self, p: &str) -> String {
        if p.starts_with('/') { String::from(p) } else { format!("{}/{}", self.cwd, p) }
    }

    fn run(&mut self, cmd: &str, sys: &mut Sys) {
        let mut parts = cmd.split_whitespace();
        let Some(c) = parts.next() else { return };
        let arg = parts.next();
        match c {
            "ls" | "dir" => {
                let p = self.path(arg.unwrap_or("."));
                match fs::list(&p) {
                    Ok(l) if l.is_empty() => self.print("(leer)"),
                    Ok(l) => for e in l {
                        let line = if e.dir {
                            format!("  [{}]", e.name)
                        } else if e.compressed {
                            format!("  {:<24} {:>8} B  (gespeichert {} B, LZ4)", e.name, e.size, e.stored)
                        } else {
                            format!("  {:<24} {:>8} B", e.name, e.size)
                        };
                        self.print(&line);
                    },
                    Err(e) => self.print(e),
                }
            }
            "cd" => {
                let p = self.path(arg.unwrap_or("/"));
                match fs::normalize(&p) {
                    Ok(n) if fs::is_dir(&n) => self.cwd = n,
                    _ => self.print("Ordner nicht gefunden"),
                }
            }
            "pwd" => { let c = self.cwd.clone(); self.print(&c); }
            "cat" => match arg {
                Some(a) => match fs::read(&self.path(a)) {
                    Ok(d) => {
                        let text = String::from_utf8_lossy(&d).into_owned();
                        for l in text.lines().take(200) { self.print(l); }
                    }
                    Err(e) => self.print(e),
                },
                None => self.print("cat DATEI"),
            },
            "schreib" | "write" => match arg {
                Some(a) => {
                    let rest = cmd.splitn(3, ' ').nth(2).unwrap_or("");
                    let text = rest.replace("\\n", "\n");
                    match fs::write(&self.path(a), text.as_bytes()) {
                        Ok(()) => self.print("gespeichert"),
                        Err(e) => self.print(e),
                    }
                }
                None => self.print("schreib DATEI TEXT   (\\n = neue Zeile)"),
            },
            "mkdir" => match arg {
                Some(a) => match fs::mkdir(&self.path(a)) { Ok(()) => {}, Err(e) => self.print(e) },
                None => self.print("mkdir ORDNER"),
            },
            "rm" | "del" => match arg {
                Some(a) => match fs::delete(&self.path(a)) { Ok(()) => self.print("gelöscht"), Err(e) => self.print(e) },
                None => self.print("rm PFAD"),
            },
            "mv" | "umbenennen" => {
                let mut it = arg.unwrap_or("").split_whitespace();
                match (it.next(), it.next()) {
                    (Some(a), Some(b)) => {
                        let (src, mut dst) = (self.path(a), self.path(b));
                        // Ziel ist ein Ordner -> hineinverschieben
                        if fs::is_dir(&dst) {
                            let name = src.trim_end_matches('/').rsplit('/').next().unwrap_or("");
                            dst = format!("{}/{}", dst.trim_end_matches('/'), name);
                        }
                        match fs::rename(&src, &dst) { Ok(()) => self.print("verschoben"), Err(e) => self.print(e) }
                    }
                    _ => self.print("mv ALT NEU   (umbenennen oder in Ordner verschieben)"),
                }
            }
            "df" => match fs::info() {
                Some(i) => {
                    self.print(&format!("{} auf {}", i.label, i.model));
                    self.print(&format!("Belegt: {} KiB von {} MiB  ({} MiB frei)",
                        (i.blocks - i.free_blocks) * 4, i.blocks * 4 / 1024, i.free_blocks * 4 / 1024));
                    self.print(&format!("{} Dateien, {} Ordner, Stand Nr. {}", i.files, i.dirs, i.generation));
                    let ratio = if i.bytes_logical > 0 { i.bytes_stored * 100 / i.bytes_logical } else { 100 };
                    self.print(&format!("Daten: {} B, auf dem Laufwerk {} B ({} % der Originalgröße)", i.bytes_logical, i.bytes_stored, ratio));
                    self.print(&format!("Cache: {} KiB, {} Treffer / {} Fehlgriffe, TRIM: {}",
                        i.cache_bytes / 1024, i.cache_hits, i.cache_misses, if i.trim { "ja" } else { "nein" }));
                }
                None => self.print("Kein Dateisystem eingehängt"),
            },
            "pci" => {
                for d in crate::pci::scan() {
                    self.print(&format!("{:02x}:{:02x}.{}  {:04x}:{:04x}  {}", d.bus, d.dev, d.func, d.vendor, d.device, d.kind()));
                }
            }
            "laufwerk" | "disk" => {
                let all = crate::blk::all();
                if all.is_empty() { self.print("Kein Laufwerk gefunden (SATA/NVMe)"); }
                let vol = crate::fs::volume();
                for (i, d) in all.iter().enumerate() {
                    let used = if vol.map_or(false, |v| v.disk == i) { "  [RostFS aktiv]" } else { "" };
                    self.print(&format!("Platte {}: {} {} ({} MiB, TRIM {}){}", i + 1, d.kind, d.model, d.sectors / 2048, if d.trim { "ja" } else { "nein" }, used));
                    self.print(&format!("          {}", crate::blk::content_name(crate::blk::content(i))));
                }
            }
            "disktest" => self.disktest(sys),
            "netz" | "ip" => match crate::net::status() {
                Some(st) => {
                    let m = st.mac;
                    self.print(&format!("{}  MAC {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}", st.model, m[0], m[1], m[2], m[3], m[4], m[5]));
                    self.print(&format!("Verbindung: {}", if st.link { format!("ja, {} Mbit/s", st.speed) } else { String::from("nein (Kabel?)") }));
                    if st.ip == [0; 4] {
                        self.print("IP-Adresse: noch keine (DHCP läuft)");
                    } else {
                        self.print(&format!("IP {}  Maske {}", crate::net::ip_str(st.ip), crate::net::ip_str(st.mask)));
                        self.print(&format!("Gateway {}  DNS {}", crate::net::ip_str(st.gateway), crate::net::ip_str(st.dns)));
                    }
                    self.print(&format!("Pakete: {} gesendet, {} empfangen", st.sent, st.received));
                }
                None => self.print("Keine Netzwerkkarte"),
            },
            "ping" => match arg {
                Some(h) => match crate::net::dns(h) {
                    Ok(ip) => {
                        for i in 1..=4u16 {
                            match crate::net::ping(ip, i) {
                                Some(ms) => self.print(&format!("Antwort von {}: Zeit {} ms", crate::net::ip_str(ip), ms)),
                                None => self.print(&format!("Keine Antwort von {}", crate::net::ip_str(ip))),
                            }
                        }
                    }
                    Err(e) => self.print(e),
                },
                None => self.print("ping ZIEL   (IP-Adresse oder Name)"),
            },
            "dns" => match arg {
                Some(h) => match crate::net::dns(h) {
                    Ok(ip) => self.print(&format!("{} = {}", h, crate::net::ip_str(ip))),
                    Err(e) => self.print(e),
                },
                None => self.print("dns NAME"),
            },
            "http" | "laden" => match arg {
                Some(url) => {
                    let save = parts.next();
                    match crate::net::http_get(url) {
                        Ok((status, body)) => {
                            self.print(&format!("{}  ({} Bytes)", status, body.len()));
                            if c == "laden" {
                                let name = save.map(String::from).unwrap_or_else(|| {
                                    let n = url.rsplit('/').next().unwrap_or("");
                                    if n.is_empty() || n.contains(':') { String::from("download.html") } else { String::from(n) }
                                });
                                match fs::write(&self.path(&name), &body) {
                                    Ok(()) => self.print(&format!("gespeichert als {}", name)),
                                    Err(e) => self.print(e),
                                }
                            } else {
                                let text = String::from_utf8_lossy(&body).into_owned();
                                for l in text.lines().take(15) { self.print(l); }
                            }
                        }
                        Err(e) => self.print(&e),
                    }
                }
                None => self.print("http URL  |  laden URL [DATEI]"),
            },
            "sound" => {
                let l = crate::sound::info();
                if l.is_empty() { self.print("Keine Soundkarte"); }
                for x in l { self.print(&x); }
                self.print(&format!("Lautstärke {}/10", crate::sound::volume()));
            }
            "ton" => {
                let f: f32 = arg.and_then(|a| a.parse().ok()).unwrap_or(440.0);
                let ms: u32 = parts.next().and_then(|a| a.parse().ok()).unwrap_or(500);
                crate::sound::tone(crate::sound::Wave::Sine, f.clamp(20.0, 20000.0), ms.min(10000));
                self.print(&format!("Ton {} Hz, {} ms", f, ms));
            }
            "lautstaerke" | "laut" => match arg.and_then(|a| a.parse::<u32>().ok()) {
                Some(v) => { crate::sound::set_volume(v); self.print(&format!("Lautstärke {}/10", crate::sound::volume())); }
                None => self.print("lautstaerke 0-10"),
            },
            "usb" => {
                if !crate::xhci::present() {
                    self.print("Kein USB-3-Controller (xHCI)");
                } else {
                    let l = crate::xhci::info();
                    if l.is_empty() { self.print("Keine USB-Geräte"); }
                    for x in l { self.print(&x); }
                }
            }
            "formatieren" => {
                if arg == Some("JA") {
                    match fs::format("RostOS-Daten") {
                        Ok(()) => self.print("Laufwerk formatiert."),
                        Err(e) => self.print(e),
                    }
                } else {
                    self.print("ACHTUNG: löscht ALLE Daten auf dem SATA-Laufwerk!");
                    self.print("Zum Bestätigen: formatieren JA");
                }
            }
            "hilfe" | "help" => {
                for l in [
                    "info        Systeminformationen",
                    "speicher    RAM, Seiten und Heap",
                    "freigabe    Firewall: 'freigabe 8080' öffnet einen Port, nochmal schließt ihn",
                    "sicherheit  Schutzfunktionen anzeigen und ausprobieren",
                    "tasks       laufende Tasks",
                    "zeit        Datum und Uhrzeit",
                    "echo TEXT   Text ausgeben",
                    "ls cd pwd   Dateien anzeigen / Ordner wechseln",
                    "cat DATEI   Datei anzeigen",
                    "schreib DATEI TEXT   Datei speichern",
                    "mkdir rm    Ordner anlegen / löschen",
                    "mv          umbenennen / verschieben",
                    "programme   mitgelieferte .rapp-Programme",
                    "protokoll   Meldungen beim Hochfahren",
                    "start       Programm (.rapp) starten",
                    "df          Laufwerk und Dateisystem",
                    "pci laufwerk usb disktest   Hardware und Tempotest",
                    "netz ping dns   Netzwerk",
                    "http URL / laden URL [DATEI]   Webseite anzeigen / speichern",
                    "sound ton HZ MS lautstaerke N   Sound",
                    "farbe NAME  Akzent: cyan magenta rost grün violett gold",
                    "wallpaper N Wallpaper wechseln (ohne N: Liste)",
                    "worker      Rechen-Task starten",
                    "primzahlen  Ergebnis des Hintergrund-Tasks",
                    "clear       Bildschirm leeren",
                    "neustart    PC neu starten",
                ] {
                    self.print(l);
                }
            }
            "info" => {
                let m = memory::stats();
                self.print("RostOS 0.8 - Kernel in Rust");
                self.print(&format!("CPU   ~{} MHz, {} Kerne", sys.mhz, sys.cores));
                self.print(&format!("RAM   {} MiB", m.usable_bytes >> 20));
                self.print(&format!("Bild  {}x{}", sys.w, sys.h));
                let up = ticks() / 1000;
                self.print(&format!("Laufzeit {}:{:02}:{:02}", up / 3600, up / 60 % 60, up % 60));
            }
            "freigabe" | "firewall" => {
                match arg.map(|a| a.trim().parse::<u16>()) {
                    Some(Ok(p)) if p != 0 => {
                        let on = !crate::net::port_open(p);
                        crate::net::set_port_open(p, on);
                        self.print(&if on { format!("Port {} ist jetzt aus dem Netzwerk erreichbar (bis zum Neustart).", p) } else { format!("Port {} ist wieder geschlossen.", p) });
                    }
                    Some(_) => self.print("So geht es: freigabe 8080"),
                    None => {}
                }
                let o = crate::net::open_ports();
                if o.is_empty() { self.print("Firewall: von außen ist kein Port erreichbar."); }
                else { self.print(&format!("Firewall: von außen erreichbar: {}", o.iter().map(|p| format!("{}", p)).collect::<alloc::vec::Vec<_>>().join(", "))); }
                use core::sync::atomic::Ordering::Relaxed;
                self.print(&format!("Abgewiesen seit dem Start: {} fremde Zugriffe, {} gefälschte Absender, {} beschädigte Pakete",
                    crate::net::BLOCKED.load(Relaxed), crate::net::SPOOFED.load(Relaxed), crate::net::BAD_SUM.load(Relaxed)));
            }
            "sicherheit" => for l in crate::security::report() { self.print(&l); },
            "speicher" | "mem" => {
                let m = memory::stats();
                self.print(&format!("Frei:           {} MiB von {} MiB", (m.frames_free * 4) >> 10, (m.frames_total * 4) >> 10));
                self.print(&format!("Kernel-Objekte: {} KiB genutzt ({} Slab-Seiten)", memory::heap_used() >> 10, m.slab_pages));
                self.print(&format!("Große Blöcke:   {} KiB", m.large_pages * 4));
                self.print(&format!("Task-Stacks:    {} KiB", m.stack_pages * 4));
                self.print(&format!("Seitentabellen: {}", m.page_tables));
            }
            "tasks" | "ps" => {
                let mut buf = [crate::sched::EMPTY_INFO; 24];
                let n = sched::snapshot(&mut buf);
                self.print("ID  NAME                 RAM      CPU-ZEIT");
                for t in &buf[..n] {
                    self.print(&format!("{:<3} {:<20} {:>4} KB  {} ms", t.id, t.name, t.mem_kib, t.cpu_ticks));
                }
            }
            "zeit" | "date" => {
                let t = rtc::read();
                let wd = rtc::weekday(t.year, t.month.max(1), t.day.max(1));
                self.print(&format!("{} {:02}.{:02}.{} {:02}:{:02}:{:02}", rtc::WEEKDAYS[wd as usize], t.day, t.month, t.year, t.hour, t.min, t.sec));
            }
            "echo" => {
                let rest = cmd.trim_start()[4..].trim_start();
                let r = String::from(rest);
                self.print(&r);
            }
            "farbe" => {
                let name = arg.unwrap_or("");
                match ui::ACCENTS.iter().find(|(_, n)| n.to_lowercase() == name.to_lowercase()) {
                    Some((c, n)) => {
                        sys.accent = *c;
                        self.print(&format!("Akzentfarbe: {}", n));
                    }
                    None => self.print("Farben: cyan magenta rost grün violett gold"),
                }
            }
            "wallpaper" => match arg.and_then(|a| a.parse::<usize>().ok()) {
                Some(n) if n >= 1 && n <= sys.wallpapers.len() => {
                    sys.wp = sys.wallpapers[n - 1].clone();
                    let msg = format!("Wallpaper: {}", sys.wp.name);
                    self.print(&msg);
                }
                _ => {
                    let names: Vec<String> = sys.wallpapers.iter().enumerate().map(|(i, w)| format!("{:>2}  {}", i + 1, w.name)).collect();
                    for n in names { self.print(&n); }
                }
            },
            "worker" => {
                let id = sched::spawn("worker", services::worker);
                self.print(&format!("Task {} gestartet", id));
            }
            "primzahlen" => {
                use core::sync::atomic::Ordering::Relaxed;
                self.print(&format!("{} Primzahlen gefunden, größte: {}",
                    services::PRIMES_FOUND.load(Relaxed), services::LARGEST_PRIME.load(Relaxed)));
            }
            "clear" | "cls" => self.lines.clear(),
            "neustart" | "reboot" => sys.action = Some(Action::Reboot),
            "log" | "systemlog" => {
                // Systemprotokoll (letzte 40 Zeilen); "log schreiben" legt es als ROSTOS.TXT auf den Stick
                if arg == Some("schreiben") {
                    let n = crate::klog::flush_now();
                    self.print(&if n > 0 { format!("ROSTOS.TXT auf {} Startmedium geschrieben", n) } else { String::from("ROSTOS.TXT nicht geschrieben (Grund: log Protokoll)") });
                } else if let Some(q) = arg {
                    // nur Zeilen mit dem Suchbegriff (z. B. "log Absturz")
                    let all: Vec<String> = crate::klog::all().into_iter().filter(|l| l.contains(q)).collect();
                    for l in all[all.len().saturating_sub(40)..].iter() { self.print(l); }
                } else {
                    let all = crate::klog::all();
                    for l in all[all.len().saturating_sub(40)..].iter() { self.print(l); }
                    self.print("('log schreiben' legt das Protokoll als ROSTOS.TXT auf den Stick)");
                }
            }
            "protokoll" | "bootlog" => {
                self.print("Meldungen beim Hochfahren:");
                for l in crate::boot_log_lines() { self.print(&l); }
            }
            "start" | "starte" => match arg {
                Some(p) => { let p = self.path(p); self.run_program(&p) }
                None => self.print("start PFAD.rapp   (Programm starten)"),
            },
            "programme" => {
                match fs::list(crate::proc::DIR) {
                    Ok(list) => {
                        self.print("Programme in /programme (Name eintippen zum Starten):");
                        for e in list.iter().filter(|e| e.name.ends_with(".rapp")) {
                            self.print(&format!("  {:<16} {} KiB", e.name.trim_end_matches(".rapp"), (e.size + 1023) / 1024));
                        }
                    }
                    Err(e) => self.print(e),
                }
            }
            _ => {
                // Programmname? -> /programme/<name>.rapp, /bin/<name> (Linux) oder ein Pfad
                let cands: Vec<String> = if c.contains('/') || c.ends_with(".rapp") { alloc::vec![self.path(c)] } else {
                    alloc::vec![format!("{}/{}.rapp", crate::proc::DIR, c), format!("/bin/{}", c), format!("{}/{}", crate::proc::DIR, c)]
                };
                match cands.into_iter().find(|p| fs::exists(p) && !fs::is_dir(p)) {
                    Some(path) => {
                        let mut args: Vec<String> = alloc::vec![String::from(c)];
                        args.extend(cmd.split_whitespace().skip(1).map(String::from));
                        // Bash ohne eigene Zeilenbearbeitung (das Terminal bearbeitet die Zeile selbst)
                        if (c == "bash" || c == "sh") && args.len() == 1 { args.push(String::from("--noediting")); args.push(String::from("-i")); }
                        self.run_program_args(&path, &args)
                    }
                    None => self.print(&format!("Unbekannter Befehl: {}  ('hilfe' probieren)", c)),
                }
            }
        }
    }
}

impl Terminal {
    /// Schreib-/Lesetempo messen und Kompression zeigen
    fn disktest(&mut self, sys: &Sys) {
        use crate::arch::rdtsc;
        if !fs::mounted() { self.print("Kein Dateisystem"); return; }
        let mhz = sys.mhz.max(1);
        let ms = |c: u64| c / mhz / 1000;
        // 4 MiB Zufallsdaten (nicht komprimierbar)
        let n = 4 * 1024 * 1024;
        let mut data = Vec::with_capacity(n);
        let mut x: u64 = rdtsc() | 1;
        for _ in 0..n / 8 {
            x ^= x << 13; x ^= x >> 7; x ^= x << 17;
            data.extend_from_slice(&x.to_le_bytes());
        }
        let t0 = rdtsc();
        if let Err(e) = fs::write("/test.bin", &data) { self.print(e); return; }
        let tw = ms(rdtsc() - t0).max(1);
        fs::cache_clear();
        let t1 = rdtsc();
        let back = fs::read("/test.bin");
        let tr = ms(rdtsc() - t1).max(1);
        let ok = back.as_ref().map_or(false, |b| *b == data);
        let t2 = rdtsc();
        let _ = fs::read("/test.bin");
        let tc = (rdtsc() - t2) / mhz;
        self.print(&format!("Schreiben 4 MiB: {} ms ({} MB/s)", tw, 4000 / tw));
        self.print(&format!("Lesen vom Laufwerk: {} ms ({} MB/s), Daten {}", tr, 4000 / tr, if ok { "korrekt" } else { "FEHLER" }));
        self.print(&format!("Lesen aus dem Cache: {} µs", tc));
        // Text komprimiert gut
        let mut text = String::new();
        while text.len() < 256 * 1024 { text.push_str("RostOS speichert Text mit LZ4-Kompression. "); }
        if fs::write("/test.txt", text.as_bytes()).is_ok() {
            if let Ok(l) = fs::list("/") {
                if let Some(e) = l.iter().find(|e| e.name == "test.txt") {
                    self.print(&format!("Text 256 KiB -> gespeichert {} KiB (LZ4)", e.stored / 1024));
                }
            }
        }
        let _ = fs::delete("/test.bin");
        let _ = fs::delete("/test.txt");
        self.print("Testdateien gelöscht, Speicherplatz per TRIM freigegeben.");
    }
}

impl App for Terminal {
    fn kind(&self) -> AppKind { AppKind::Terminal }
    fn size(&self) -> (i32, i32) { (self.w, self.h) }
    fn resizable(&self) -> bool { true }
    fn resize(&mut self, w: i32, h: i32) { self.w = w.max(400); self.h = h.max(200); }
    fn draw(&mut self, s: &mut Screen, sys: &mut Sys, _mx: i32, _my: i32) {
        self.poll_program();
        let (w, h) = self.size();
        s.rect_a(0, 0, w, h, 0x02040A, 150);
        let lh = 18;
        let max = ((h - 16) / lh) as usize - 1;
        self.back = self.back.min(self.lines.len().saturating_sub(max));
        let end = self.lines.len() - self.back;
        let start = end.saturating_sub(max);
        let mut y = 8;
        for l in &self.lines[start..end] {
            draw_colored(s, 10, y, l, 0xB8FFD8);
            y += lh;
        }
        if self.back > 0 {
            // zurueckgescrollt: Hinweis statt Eingabezeile
            s.mtext(10, y, &format!("-- {} Zeilen weiter unten (Mausrad oder Taste) --", self.back), Font::Small, TEXT_DIM);
            return;
        }
        // Laeuft ein Programm, steht dessen angefangene Ausgabe (z. B. die Eingabeaufforderung) vorne
        let prompt = if self.running.is_some() { self.partial.clone() } else { format!("{}> ", self.cwd) };
        let pw = draw_colored(s, 10, y, &prompt, if self.running.is_some() { 0xB8FFD8 } else { sys.accent });
        let iw = s.mtext(10 + pw, y, &self.input, Font::Small, TEXT);
        if (sys.frame / 30) % 2 == 0 {
            s.rect(10 + pw + iw + 1, y + 2, 8, 15, sys.accent);
        }
    }
    fn event(&mut self, ev: Ev, sys: &mut Sys) {
        if let Ev::Scroll(d, _, _) = ev {
            self.back = (self.back as i32 - d * 3).max(0) as usize;
            return;
        }
        if matches!(ev, Ev::Char(_) | Ev::Key(_)) { self.back = 0; }
        match ev {
            Ev::Char('\x03') => {
                // Strg+C: laufendes Programm unterbrechen
                match self.running {
                    Some(pid) if crate::proc::is_linux(pid) => crate::linux::interrupt_session(pid),
                    Some(pid) => crate::proc::kill_tree(pid),
                    None => {}
                }
                let line = format!("{}{}^C", if self.running.is_some() { self.partial.clone() } else { format!("{}> ", self.cwd) }, self.input);
                if self.running.is_some() { self.partial.clear(); }
                self.print(&line);
                self.input.clear();
            }
            Ev::Char('\x04') => {
                // Strg+D: Eingabeende fuer das laufende Linux-Programm (wie ein echtes Terminal:
                // angefangene Zeile ohne Zeilenende abschicken, sonst Dateiende)
                if let Some(pid) = self.running.filter(|&p| crate::proc::is_linux(p)) {
                    let line = core::mem::take(&mut self.input);
                    if line.is_empty() {
                        crate::proc::push_input(pid, &[], true);
                    } else {
                        let shown = format!("{}{}", core::mem::take(&mut self.partial), line);
                        self.print(&shown);
                        crate::proc::push_input(pid, line.as_bytes(), false);
                    }
                }
            }
            Ev::Char(c) if (c as u32) < 0x20 => {} // sonstige Steuerzeichen nicht in die Zeile
            Ev::Char(c) => {
                if self.input.chars().count() < 240 { self.input.push(c); }
            }
            Ev::Key(input::BACKSPACE) => { self.input.pop(); }
            Ev::Key(input::ESC) if self.running.is_some() => {
                if let Some(pid) = self.running { crate::proc::kill_tree(pid); }
                self.print("^C");
            }
            Ev::Key(input::ENTER) if self.running.map_or(false, crate::proc::is_linux) => {
                // Eingabe an das laufende Linux-Programm
                let line = core::mem::take(&mut self.input);
                let shown = format!("{}{}", core::mem::take(&mut self.partial), line);
                self.print(&shown);
                let mut data = line.into_bytes();
                data.push(b'\n');
                crate::proc::push_input(self.running.unwrap(), &data, false);
            }
            Ev::Key(input::ENTER) => {
                let cmd = core::mem::take(&mut self.input);
                let line = format!("{}> {}", self.cwd, cmd);
                self.print(&line);
                self.run(&cmd, sys);
            }
            _ => {}
        }
    }
}

// =================================================================== Studio

pub struct Studio {
    sel: usize,
    name: String,
    name_focus: bool,
    preset: usize,
    drag: Option<u8>,
}

impl Studio {
    fn new() -> Self {
        Studio { sel: 0, name: String::new(), name_focus: false, preset: 0, drag: None }
    }
}

const SX: i32 = 236; // rechte Spalte

impl App for Studio {
    fn kind(&self) -> AppKind { AppKind::Studio }
    fn size(&self) -> (i32, i32) { (640, 392) }
    fn draw(&mut self, s: &mut Screen, sys: &mut Sys, mx: i32, my: i32) {
        let acc = sys.accent;
        // Ebenen
        s.ttext(16, 12, "EBENEN", Font::Small, TEXT_DIM);
        for i in 0..4 {
            let l = sys.wp.layers[i];
            let y = 38 + i as i32 * 54;
            let sel = i == self.sel;
            let hov = hit(mx, my, 16, y, 200, 48);
            s.round_rect_a(16, y, 200, 48, 10, if sel { blend(0x111830, acc, 60) } else { 0x111830 }, if hov || sel { 230 } else { 170 });
            if sel { s.round_outline(16, y, 200, 48, 10, acc, 220); }
            ui::checkbox(s, 28, y + 15, l.on, acc);
            let tc = if l.on { TEXT } else { TEXT_DIM };
            s.ttext(58, y + 6, sfmt!("{}. {}", i + 1, l.fx.name()).as_str(), Font::Small, tc);
            s.circle(64, y + 34, 6, l.c1);
            s.circle(82, y + 34, 6, l.c2);
            s.ttext(96, y + 26, sfmt!("T{} D{}", l.speed, l.density).as_str(), Font::Small, TEXT_DIM);
        }
        let l = sys.wp.layers[self.sel];
        // Effekt
        s.ttext(SX, 12, "EFFEKT", Font::Small, TEXT_DIM);
        ui::button(s, SX, 36, 36, 32, "<", acc, hit(mx, my, SX, 36, 36, 32), false);
        s.round_rect_a(SX + 44, 36, 300, 32, 8, 0x111830, 220);
        s.ttext_center(SX + 44, 42, 300, l.fx.name(), Font::Normal, TEXT);
        ui::button(s, SX + 352, 36, 36, 32, ">", acc, hit(mx, my, SX + 352, 36, 36, 32), false);
        // Farben
        for (row, (label, cur)) in [("FARBE 1", l.c1), ("FARBE 2", l.c2)].iter().enumerate() {
            let y = 84 + row as i32 * 58;
            s.ttext(SX, y, label, Font::Small, TEXT_DIM);
            for (i, &c) in PALETTE.iter().enumerate() {
                ui::swatch(s, SX + i as i32 * 24, y + 24, 18, c, c == *cur);
            }
        }
        // Regler
        s.ttext(SX, 206, "TEMPO", Font::Small, TEXT_DIM);
        ui::slider(s, SX + 90, 206, 260, l.speed, acc);
        s.ttext(SX + 366, 206, sfmt!("{}", l.speed).as_str(), Font::Small, TEXT);
        s.ttext(SX, 240, "DICHTE", Font::Small, TEXT_DIM);
        ui::slider(s, SX + 90, 240, 260, l.density, acc);
        s.ttext(SX + 366, 240, sfmt!("{}", l.density).as_str(), Font::Small, TEXT);

        // Unten: Name + Speichern + Vorlage
        s.rect_a(16, 276, 608, 1, acc, 80);
        s.ttext(16, 290, "NAME", Font::Small, TEXT_DIM);
        s.round_rect_a(16, 312, 290, 34, 8, 0x05070F, 230);
        s.round_outline(16, 312, 290, 34, 8, acc, if self.name_focus { 230 } else { 90 });
        let shown = if self.name.is_empty() && !self.name_focus { "Mein Wallpaper" } else { self.name.as_str() };
        let tw = s.ttext(28, 321, shown, Font::Small, if self.name.is_empty() { TEXT_DIM } else { TEXT });
        if self.name_focus && (sys.frame / 30) % 2 == 0 {
            s.rect(29 + tw, 322, 2, 16, acc);
        }
        ui::button(s, 318, 312, 150, 34, "Speichern", acc, hit(mx, my, 318, 312, 150, 34), true);
        ui::button(s, 476, 312, 148, 34, "Vorlage laden", acc, hit(mx, my, 476, 312, 148, 34), false);
        s.ttext(16, 362, "Änderungen siehst du sofort live auf dem Desktop.", Font::Small, TEXT_DIM);
    }

    fn event(&mut self, ev: Ev, sys: &mut Sys) {
        match ev {
            Ev::Down(mx, my) => {
                self.name_focus = hit(mx, my, 16, 312, 290, 34);
                for i in 0..4 {
                    let y = 38 + i as i32 * 54;
                    if hit(mx, my, 16, y, 200, 48) {
                        self.sel = i;
                        if hit(mx, my, 22, y + 9, 30, 30) {
                            sys.wp.layers[i].on = !sys.wp.layers[i].on;
                        }
                    }
                }
                let l = &mut sys.wp.layers[self.sel];
                let fi = l.fx.index();
                if hit(mx, my, SX, 36, 36, 32) {
                    l.fx = ALL_FX[(fi + ALL_FX.len() - 1) % ALL_FX.len()];
                    l.on = true;
                }
                if hit(mx, my, SX + 352, 36, 36, 32) {
                    l.fx = ALL_FX[(fi + 1) % ALL_FX.len()];
                    l.on = true;
                }
                for row in 0..2 {
                    let y = 84 + row * 58 + 24;
                    for (i, &c) in PALETTE.iter().enumerate() {
                        if hit(mx, my, SX + i as i32 * 24 - 2, y - 2, 22, 22) {
                            if row == 0 { l.c1 = c } else { l.c2 = c }
                        }
                    }
                }
                if hit(mx, my, SX + 80, 198, 280, 26) { self.drag = Some(0); }
                if hit(mx, my, SX + 80, 232, 280, 26) { self.drag = Some(1); }
                self.apply_drag(mx, sys);
                if hit(mx, my, 318, 312, 150, 34) {
                    let mut w = sys.wp.clone();
                    let n = sys.wallpapers.iter().filter(|w| w.custom).count() + 1;
                    w.name = if self.name.trim().is_empty() { format!("Mein Wallpaper {}", n) } else { self.name.clone() };
                    w.custom = true;
                    sys.toast(format!("Wallpaper \"{}\" gespeichert", w.name));
                    // gleicher Name: ersetzen statt doppelt anlegen
                    sys.wp = w.clone();
                    if let Some(old) = sys.wallpapers.iter_mut().find(|x| x.custom && x.name == w.name) {
                        *old = w;
                    } else {
                        sys.wallpapers.push(w);
                    }
                    self.name.clear();
                }
                if hit(mx, my, 476, 312, 148, 34) {
                    let p = wallpaper::presets();
                    self.preset = (self.preset + 1) % p.len();
                    sys.wp = p[self.preset].clone();
                    sys.toast(format!("Vorlage: {}", sys.wp.name));
                }
            }
            Ev::Drag(mx, _) => self.apply_drag(mx, sys),
            Ev::Up => self.drag = None,
            Ev::Char(c) if self.name_focus => {
                if self.name.chars().count() < 24 { self.name.push(c); }
            }
            Ev::Key(input::BACKSPACE) if self.name_focus => { self.name.pop(); }
            Ev::Key(input::ENTER) if self.name_focus => self.name_focus = false,
            _ => {}
        }
    }
}

impl Studio {
    fn apply_drag(&mut self, mx: i32, sys: &mut Sys) {
        let l = &mut sys.wp.layers[self.sel];
        match self.drag {
            Some(0) => l.speed = ui::slider_value(mx, SX + 90, 260),
            Some(1) => l.density = ui::slider_value(mx, SX + 90, 260),
            _ => {}
        }
    }
}

// =================================================================== Aufgaben

pub struct Tasks {
    prev: Vec<(u32, u64)>,
    pct: Vec<(u32, u64)>,
    last: u64,
    buf: [TaskInfo; 64],
    n: usize,
}

impl Tasks {
    fn new() -> Self {
        Tasks { prev: Vec::new(), pct: Vec::new(), last: ticks(), buf: [crate::sched::EMPTY_INFO; 64], n: 0 }
    }
}

impl App for Tasks {
    fn kind(&self) -> AppKind { AppKind::Tasks }
    fn size(&self) -> (i32, i32) { (720, 500) }
    fn draw(&mut self, s: &mut Screen, sys: &mut Sys, mx: i32, my: i32) {
        use crate::font;
        let acc = sys.accent;
        let (w, h) = self.size();
        self.n = sched::snapshot(&mut self.buf);
        let now = ticks();
        if now - self.last >= 1000 || self.pct.is_empty() {
            let dt = (now - self.last).max(1);
            self.pct = self.buf[..self.n].iter().map(|t| {
                let before = self.prev.iter().find(|p| p.0 == t.id).map(|p| p.1).unwrap_or(t.cpu_ticks);
                (t.id, (t.cpu_ticks.saturating_sub(before)) * 100 / dt)
            }).collect();
            self.prev = self.buf[..self.n].iter().map(|t| (t.id, t.cpu_ticks)).collect();
            self.last = now;
        }
        let pct_of = |id: u32| self.pct.iter().find(|q| q.0 == id).map(|q| q.1).unwrap_or(0);

        // --- Kacheln oben: CPU, Arbeitsspeicher, Programme
        let m = memory::stats();
        let cores = sys.cores.clamp(1, 16);
        let avg = (0..cores).map(|c| sys.core_busy[c] as u32).sum::<u32>() / cores as u32;
        let used_mib = ((m.frames_total - m.frames_free) * 4) >> 10;
        let total_mib = (m.frames_total * 4) >> 10;
        let progs = crate::proc::programs();
        let card = |s: &mut Screen, x: i32, title: &str, big: &str| {
            s.round_rect_a(x, 12, 220, 84, 12, 0xFFFFFF, 14);
            s.round_outline(x, 12, 220, 84, 12, 0xFFFFFF, 30);
            font::draw(s, x + 14, 20, title, 12, true, TEXT_DIM);
            font::draw(s, x + 14, 36, big, 26, true, TEXT);
        };
        card(s, 16, "PROZESSOR", sfmt!("{}%", avg).as_str());
        let cw = (190 / cores as i32).max(3);
        for c in 0..cores {
            let b = sys.core_busy[c] as i32;
            let x = 30 + c as i32 * cw;
            s.round_rect_a(x, 76, cw - 3, 10, 2, 0xFFFFFF, 25);
            let fw = ((cw - 3) * b / 100).max(0);
            if fw > 0 { s.round_rect_a(x, 76, fw, 10, 2, acc, 255); }
        }
        card(s, 250, "ARBEITSSPEICHER", sfmt!("{} MiB", used_mib).as_str());
        let mw = 192 * used_mib as i32 / total_mib.max(1) as i32;
        s.round_rect_a(264, 76, 192, 10, 5, 0xFFFFFF, 25);
        s.round_rect_a(264, 76, mw.max(6), 10, 5, acc, 255);
        font::draw(s, 380, 40, sfmt!("von {} MiB", total_mib).as_str(), 12, false, TEXT_DIM);
        card(s, 484, "PROGRAMME", sfmt!("{}", progs.len()).as_str());
        font::draw(s, 498, 72, sfmt!("{} System-Tasks", self.n).as_str(), 12, false, TEXT_DIM);

        // --- Programme
        let cols = [(16, "PROGRAMM"), (250, "ART"), (340, "THREADS"), (420, "CPU"), (560, "RAM")];
        let ty = 112;
        for (x, t) in cols { font::draw(s, x, ty, t, 11, true, TEXT_DIM); }
        s.rect_a(16, ty + 18, w - 32, 1, 0xFFFFFF, 30);
        if progs.is_empty() {
            font::draw(s, 16, ty + 30, "Keine Programme laufen. Starte z. B. bash im Terminal.", 14, false, TEXT_DIM);
        }
        let row_h = 30;
        let max_rows = 7usize;
        for (i, p) in progs.iter().take(max_rows).enumerate() {
            let y = ty + 26 + i as i32 * row_h;
            if hit(mx, my, 10, y - 2, w - 20, row_h - 2) { s.round_rect_a(10, y - 3, w - 20, row_h - 2, 8, 0xFFFFFF, 14); }
            font::draw(s, 16, y + 2, &p.name, 15, true, TEXT);
            font::draw(s, 250, y + 4, if p.linux { "Linux" } else { "RostOS" }, 13, false, TEXT_DIM);
            font::draw(s, 340, y + 4, sfmt!("{}", p.tids.len()).as_str(), 13, false, TEXT_DIM);
            let cpu: u64 = p.tids.iter().map(|&t| pct_of(t)).sum();
            s.round_rect_a(420, y + 8, 90, 8, 4, 0xFFFFFF, 25);
            s.round_rect_a(420, y + 8, ((90 * cpu.min(100) as i32) / 100).max(4), 8, 4, acc, 255);
            font::draw(s, 516, y + 4, sfmt!("{}%", cpu).as_str(), 13, false, TEXT);
            let mem = if p.mem_kib >= 10240 { sfmt!("{} MiB", p.mem_kib >> 10) } else { sfmt!("{} KiB", p.mem_kib) };
            font::draw(s, 560, y + 4, mem.as_str(), 13, false, TEXT);
            let hov = hit(mx, my, w - 98, y, 82, 24);
            s.round_rect_a(w - 98, y, 82, 24, 8, ui::DANGER, if hov { 230 } else { 60 });
            font::draw(s, w - 84, y + 4, "Beenden", 13, true, if hov { 0xFFFFFF } else { TEXT });
        }
        if progs.len() > max_rows {
            font::draw(s, 16, ty + 26 + max_rows as i32 * row_h, sfmt!("… und {} weitere", progs.len() - max_rows).as_str(), 13, false, TEXT_DIM);
        }

        // --- System-Tasks (Kernel), kompakt in zwei Spalten
        let sy = ty + 26 + max_rows as i32 * row_h + 22;
        font::draw(s, 16, sy, "SYSTEM-TASKS", 11, true, TEXT_DIM);
        s.rect_a(16, sy + 18, w - 32, 1, 0xFFFFFF, 30);
        let kern: alloc::vec::Vec<&TaskInfo> = self.buf[..self.n].iter().filter(|t| crate::proc::mem_kib(t.id).is_none()).collect();
        let per_col = ((h - sy - 70) / 20).max(1) as usize;
        for (i, t) in kern.iter().take(per_col * 2).enumerate() {
            let x = 16 + (i / per_col) as i32 * 350;
            let y = sy + 26 + (i % per_col) as i32 * 20;
            let st = match t.state { State::Ready => "bereit", State::Sleeping(_) => "schläft", State::Blocked | State::Held => "wartet", State::Dead => "beendet" };
            let dot = match t.state { State::Ready => acc, State::Blocked => 0xFFD54A, _ => TEXT_DIM };
            s.circle(x + 4, y + 8, 3, dot);
            font::draw(s, x + 14, y, t.name, 13, false, TEXT);
            font::draw(s, x + 170, y, st, 12, false, TEXT_DIM);
            font::draw(s, x + 240, y, sfmt!("{}%", pct_of(t.id)).as_str(), 12, false, TEXT_DIM);
            if t.name == "worker" || t.name == "absturz-test" || t.name == "stack-test" {
                let hov = hit(mx, my, x + 290, y - 2, 20, 20);
                s.circle_a(x + 300, y + 8, 8, ui::DANGER, if hov { 255 } else { 140 });
                s.line(x + 297, y + 5, x + 303, y + 11, 0xFFFFFF);
                s.line(x + 303, y + 5, x + 297, y + 11, 0xFFFFFF);
            }
        }
        // --- Testknoepfe
        ui::button(s, 16, h - 44, 150, 32, "+ Worker starten", acc, hit(mx, my, 16, h - 44, 150, 32), false);
        ui::button(s, 176, h - 44, 130, 32, "Absturz-Test", acc, hit(mx, my, 176, h - 44, 130, 32), false);
        font::draw(s, 320, h - 36, sfmt!("Taskwechsel {}  ·  Kernel {} KiB", sched::SWITCHES.load(core::sync::atomic::Ordering::Relaxed), memory::heap_used() >> 10).as_str(), 12, false, TEXT_DIM);
    }
    fn event(&mut self, ev: Ev, sys: &mut Sys) {
        if let Ev::Down(mx, my) = ev {
            let (w, h) = self.size();
            if hit(mx, my, 16, h - 44, 150, 32) { sched::spawn("worker", services::worker); }
            if hit(mx, my, 176, h - 44, 130, 32) { sched::spawn("absturz-test", services::crasher); }
            let ty = 112;
            for (i, p) in crate::proc::programs().iter().take(7).enumerate() {
                let y = ty + 26 + i as i32 * 30;
                if hit(mx, my, w - 98, y, 82, 24) {
                    crate::proc::kill_tree(p.id);
                    sys.toast(alloc::format!("{} beendet", p.name));
                }
            }
            // Test-Tasks beenden
            let sy = ty + 26 + 7 * 30 + 22;
            let kern: alloc::vec::Vec<TaskInfo> = self.buf[..self.n].iter().filter(|t| crate::proc::mem_kib(t.id).is_none()).copied().collect();
            let per_col = ((h - sy - 70) / 20).max(1) as usize;
            for (i, t) in kern.iter().take(per_col * 2).enumerate() {
                let x = 16 + (i / per_col) as i32 * 350;
                let y = sy + 26 + (i % per_col) as i32 * 20;
                if hit(mx, my, x + 290, y - 2, 20, 20) && (t.name == "worker" || t.name == "absturz-test" || t.name == "stack-test") {
                    sched::kill(t.id);
                }
            }
        }
    }
}

// =================================================================== Einstellungen

// =================================================================== Info

pub struct About;

impl App for About {
    fn kind(&self) -> AppKind { AppKind::About }
    fn size(&self) -> (i32, i32) { (440, 300) }
    fn draw(&mut self, s: &mut Screen, sys: &mut Sys, _mx: i32, _my: i32) {
        let acc = sys.accent;
        ui::logo(s, 70, 70, 40, acc);
        s.ttext(132, 34, "RostOS 0.8", Font::Huge, TEXT);
        s.ttext(134, 72, "RostNodes, Browser, HTTPS", Font::Normal, acc);
        let m = memory::stats();
        let up = ticks() / 1000;
        let lines = [
            format!("Kernel      Rust (no_std), eigener Bootloader"),
            format!("Prozessor   ~{} MHz, {} Kerne", sys.mhz, sys.cores),
            format!("Speicher    {} MiB", m.usable_bytes >> 20),
            format!("Auflösung   {} x {}", sys.w, sys.h),
            format!("Laufzeit    {}:{:02}:{:02}", up / 3600, up / 60 % 60, up % 60),
        ];
        for (i, l) in lines.iter().enumerate() {
            s.ttext(24, 136 + i as i32 * 22, l, Font::Small, TEXT);
        }
        s.ttext(24, 262, "Von Grund auf neu - kein Linux, kein DOS.", Font::Small, TEXT_DIM);
    }
}

// =================================================================== Speicher

pub struct MemoryApp {
    result: Option<String>,
    result2: Option<String>,
}

impl MemoryApp {
    fn new() -> Self {
        MemoryApp { result: None, result2: None }
    }

    /// 20 000 zufaellige Allokationen und Freigaben, Zeit messen
    fn stress(&mut self, sys: &Sys) {
        use crate::arch::rdtsc;
        let before_free = memory::stats().frames_free;
        let before_heap = memory::heap_used();
        let mut slots: Vec<Option<Box<[u8]>>> = Vec::with_capacity(2000);
        slots.resize_with(2000, || None);
        let mut seed: u64 = rdtsc() | 1;
        let ops = 20_000u64;
        let t0 = rdtsc();
        for _ in 0..ops {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            let i = (seed % 2000) as usize;
            if slots[i].is_some() {
                slots[i] = None;
            } else {
                let size = 16 + ((seed >> 20) % 3000) as usize;
                let mut v = alloc::vec::Vec::with_capacity(size);
                unsafe { v.set_len(size) };
                slots[i] = Some(v.into_boxed_slice());
            }
        }
        let peak = memory::heap_used();
        drop(slots);
        let t1 = rdtsc();
        let ns = (t1 - t0) * 1000 / sys.mhz.max(1) / ops;
        let after_free = memory::stats().frames_free;
        let after_heap = memory::heap_used();
        self.result = Some(format!("{} Operationen: {} ns pro Allokation/Freigabe, Spitze {} KiB",
            ops, ns, peak.saturating_sub(before_heap) >> 10));
        let diff = before_free as i64 - after_free as i64;
        self.result2 = Some(if after_heap <= before_heap + 4096 && diff.abs() <= 4 {
            String::from("Danach: Speicher komplett zurückgegeben")
        } else {
            format!("Danach: {} Seiten Unterschied (Caches)", diff)
        });
    }
}

const MEM_COLORS: [u32; 7] = [0x5A6684, 0x8A96B4, 0xFFD23F, 0x00E5FF, 0x9D6BFF, 0xFF2E88, 0x1E2740];

impl App for MemoryApp {
    fn kind(&self) -> AppKind { AppKind::Memory }
    fn size(&self) -> (i32, i32) { (620, 446) }
    fn draw(&mut self, s: &mut Screen, sys: &mut Sys, mx: i32, my: i32) {
        let acc = sys.accent;
        let m = memory::stats();
        let p = memory::PAGE;
        let used_frames = m.frames_total - m.frames_free;
        let pt = m.page_tables * p;
        let slab = m.slab_pages * p;
        let large = m.large_pages * p;
        let stack = m.stack_pages * p;
        let known = pt + slab + large + stack;
        let other = (used_frames * p).saturating_sub(known);
        let system = m.usable_bytes.saturating_sub(m.frames_total * p + m.meta_bytes);
        let parts: [(&str, u64); 7] = [
            ("System+Grafik", system),
            ("Seiten-Infos", m.meta_bytes + pt + other),
            ("Kernel-Objekte", slab),
            ("Große Blöcke", large),
            ("Task-Stacks", stack),
            ("", 0),
            ("Frei", m.frames_free * p),
        ];
        let total: u64 = parts.iter().map(|x| x.1).sum::<u64>().max(1);
        let head = sfmt!("{} MiB RAM  ·  {} MiB frei", m.usable_bytes >> 20, (m.frames_free * p) >> 20);
        s.ttext(16, 10, head.as_str(), Font::Normal, TEXT);
        if let Some(i) = fs::info() {
            let c = sfmt!("Datei-Cache {} KiB", i.cache_bytes >> 10);
            s.ttext(604 - Screen::twidth(c.as_str(), Font::Small), 14, c.as_str(), Font::Small, acc);
        }
        // gestapelter Balken
        let (bx, by, bw, bh) = (16, 42, 588, 22);
        s.round_rect_a(bx, by, bw, bh, 6, 0x1E2740, 255);
        let mut x = bx;
        for (i, (_, v)) in parts.iter().enumerate() {
            if *v == 0 || i == 6 { continue; }
            let w = ((*v as u128 * bw as u128) / total as u128) as i32;
            let w = w.max(3);
            s.rect(x, by, w, bh, MEM_COLORS[i]);
            x += w;
        }
        s.round_outline(bx, by, bw, bh, 6, acc, 120);
        // Legende
        let mut lx = 16;
        let mut ly = 74;
        for (i, (name, v)) in parts.iter().enumerate() {
            if name.is_empty() { continue; }
            let txt = if *v >= 10 * 1024 * 1024 { sfmt!("{} {} MiB", name, v >> 20) } else { sfmt!("{} {} KiB", name, v >> 10) };
            let w = Screen::twidth(txt.as_str(), Font::Small) + 26;
            if lx + w > 604 { lx = 16; ly += 22; }
            s.round_rect(lx, ly + 4, 10, 10, 2, MEM_COLORS[i]);
            s.ttext(lx + 16, ly, txt.as_str(), Font::Small, TEXT_DIM);
            lx += w + 8;
        }

        // Fragmentierung
        let fy = 136;
        s.ttext(16, fy, "FREIE BLÖCKE (Buddy)", Font::Small, acc);
        let gh = 90;
        let gy = fy + 26;
        let maxv = m.free_blocks.iter().enumerate().map(|(o, c)| c << o).max().unwrap_or(1).max(1);
        let colw = 14;
        for o in 0..=memory::MAX_ORDER {
            let v = m.free_blocks[o] << o;
            let h = ((v * gh as u64) / maxv) as i32;
            let x = 16 + o as i32 * colw;
            s.rect_a(x, gy, colw - 4, gh, 0x1E2740, 200);
            if m.free_blocks[o] > 0 {
                s.rect(x, gy + gh - h.max(2), colw - 4, h.max(2), acc);
            }
        }
        s.ttext(16, gy + gh + 4, "4K", Font::Small, TEXT_DIM);
        s.ttext(16 + 6 * colw - 4, gy + gh + 4, "256K", Font::Small, TEXT_DIM);
        s.ttext(16 + 12 * colw - 12, gy + gh + 4, "16M", Font::Small, TEXT_DIM);

        // Slab-Caches
        let sx = 300;
        s.ttext(sx, fy, "KERNEL-OBJEKTE (Slab)", Font::Small, acc);
        s.mtext(sx, fy + 24, "Größe  Seiten  belegt", Font::Small, TEXT_DIM);
        for (i, si) in memory::slab_info().iter().enumerate() {
            let y = fy + 44 + i as i32 * 18;
            let row = sfmt!("{:>5}B {:>5}  {:>4}/{:<4}", si.class, si.slabs, si.used, si.capacity);
            s.mtext(sx, y, row.as_str(), Font::Small, TEXT);
            let pct = if si.capacity > 0 { si.used * 100 / si.capacity } else { 0 } as i32;
            s.round_rect_a(sx + 230, y + 5, 70, 7, 3, 0x2A3350, 255);
            s.round_rect_a(sx + 230, y + 5, (70 * pct / 100).max(3), 7, 3, acc, 255);
        }

        // Tests
        let ty = 330;
        s.rect_a(16, ty - 8, 588, 1, acc, 80);
        ui::button(s, 16, ty, 200, 34, "Stresstest starten", acc, hit(mx, my, 16, ty, 200, 34), true);
        ui::button(s, 226, ty, 210, 34, "Stack-Überlauf testen", acc, hit(mx, my, 226, ty, 210, 34), false);
        let allocs = sfmt!("{} Allok.", memory::ALLOCS.load(core::sync::atomic::Ordering::Relaxed));
        s.ttext(604 - Screen::twidth(allocs.as_str(), Font::Small), ty + 9, allocs.as_str(), Font::Small, TEXT_DIM);
        match &self.result {
            Some(r) => {
                s.ttext(16, ty + 48, r, Font::Small, TEXT);
                if let Some(r2) = &self.result2 {
                    s.ttext(16, ty + 70, r2, Font::Small, 0x39FF88);
                }
            }
            None => {
                s.ttext(16, ty + 48, "Stresstest: 20 000 zufällige Allokationen (16 B - 3 KB).", Font::Small, TEXT_DIM);
                s.ttext(16, ty + 70, "Stack-Test: Task läuft gegen die Schutzseite und wird sauber beendet.", Font::Small, TEXT_DIM);
            }
        }
    }
    fn event(&mut self, ev: Ev, sys: &mut Sys) {
        if let Ev::Down(mx, my) = ev {
            if hit(mx, my, 16, 330, 200, 34) {
                self.stress(sys);
            }
            if hit(mx, my, 226, 330, 210, 34) {
                sched::spawn("stack-test", services::stack_hog);
            }
        }
    }
}
