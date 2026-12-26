//! Einstellungen: alles an einem Ort.
//!
//! Klickbare Flaechen werden beim Zeichnen gesammelt (self.hits); ein Klick
//! sucht dort nach. So koennen Zeichnen und Klicks nie auseinanderlaufen.

extern crate alloc;

use super::apps::{App, AppKind, Ev};
use super::prefs::{self, *};
use super::ui::{self, hit, TEXT, TEXT_DIM};
use super::{wallpaper, Sys};
use crate::font;
use crate::gfx::{self, Screen};
use crate::idt::ticks;
use crate::input;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering::Relaxed};

/// Bildrate bei Leerlauf senken (spart Strom und CPU)
pub static POWER_SAVE: AtomicBool = AtomicBool::new(true);
/// Bilder pro Sekunde oben in der Leiste anzeigen
pub static SHOW_FPS: AtomicBool = AtomicBool::new(false);

/// Anzeige-Einstellungen lesen (vor dem Anlegen des Bildschirms)
pub fn load_display_cfg() {
    let Ok(d) = crate::fs::read(crate::DISPLAY_CFG) else { return };
    let Ok(t) = core::str::from_utf8(&d) else { return };
    for l in t.lines() {
        let Some((k, v)) = l.split_once('=') else { continue };
        let v = v.trim();
        match k.trim() {
            "skalierung" => gfx::set_scale_wanted(v.parse().unwrap_or(0)),
            "energiesparen" => POWER_SAVE.store(v == "1", Relaxed),
            "fps" => SHOW_FPS.store(v == "1", Relaxed),
            _ => {}
        }
    }
}

pub fn save_display_cfg() -> Result<(), &'static str> {
    let t = format!("skalierung={}\nenergiesparen={}\nfps={}\n",
        gfx::scale_wanted(), POWER_SAVE.load(Relaxed) as u8, SHOW_FPS.load(Relaxed) as u8);
    if !crate::fs::exists("/system") { let _ = crate::fs::mkdir("/system"); }
    crate::fs::write(crate::DISPLAY_CFG, t.as_bytes())
}

const W: i32 = 880;
const H: i32 = 610;
const SIDE: i32 = 210;
const CATS: [&str; 12] = [
    "Darstellung", "Desktop & Dock", "Bildschirm", "Maus & Tastatur", "Ton", "Netzwerk",
    "Laufwerke", "Sperre & Energie", "Datum & Uhrzeit", "Linux-Schicht", "Update", "Über RostOS",
];
const TW: i32 = 138;
const TH: i32 = 78;

#[derive(Clone, Copy, PartialEq)]
enum Sl { Alpha, Night, Mouse, Volume }

#[derive(Clone, Copy, PartialEq)]
enum Act {
    Cat(usize),
    Accent(u32),
    Anim,
    Wallpaper(usize),
    Slider(Sl),
    DockSize(u32),
    Autohide,
    Seconds,
    Date,
    Scale(u32),
    Reboot,
    Fps,
    Power,
    NightMode(u32),
    Effects,
    TestTone,
    Saver(u32),
    PinSet,
    PinRemove,
    LockNow,
    TimeOff(i32),
    Terminal,
    Log,
    Reconnect,
    UpdCheck,
    UpdInstall,
    LogFlush,
}

pub struct Settings {
    cat: usize,
    gpus: Vec<(u16, u16)>,
    disks: Vec<crate::blk::Info>,
    restart_hint: bool,
    hits: Vec<(i32, i32, i32, i32, Act)>,
    drag: Option<(Sl, i32, i32)>,
    pin_edit: Option<String>,
    linux_bins: Vec<String>,
    paket_files: usize,
    upd_targets: Vec<String>,
}

impl Settings {
    pub fn new() -> Self {
        let gpus = crate::pci::scan().iter().filter(|d| d.class == 3).map(|d| (d.vendor, d.device)).collect();
        Settings {
            cat: 0, gpus, disks: crate::blk::all(), restart_hint: false, hits: Vec::new(), drag: None,
            pin_edit: None, linux_bins: Vec::new(), paket_files: 0, upd_targets: Vec::new(),
        }
    }

    fn add(&mut self, x: i32, y: i32, w: i32, h: i32, a: Act) { self.hits.push((x, y, w, h, a)); }

    fn refresh_linux(&mut self) {
        self.paket_files = crate::paket::entries().len();
        self.linux_bins.clear();
        if let Ok(list) = crate::fs::list("/bin") {
            for e in list { if !e.dir { self.linux_bins.push(e.name.clone()); } }
        }
        self.linux_bins.sort();
    }

    fn set_slider(&mut self, sl: Sl, mx: i32, x: i32, w: i32) {
        let v = ui::slider_value(mx, x, w) as u32;
        match sl {
            Sl::Alpha => WIN_ALPHA.store(170 + (v - 1) * 85 / 9, Relaxed),
            Sl::Night => NIGHT_STRENGTH.store(v, Relaxed),
            Sl::Mouse => crate::mouse::set_speed(v),
            Sl::Volume => { crate::sound::set_volume(v.saturating_sub(1).min(10)); crate::sound::sfx(crate::sound::Sfx::Click); }
        }
    }
}

fn vendor_name(v: u16) -> &'static str {
    match v {
        0x10DE => "NVIDIA",
        0x1002 => "AMD",
        0x8086 => "Intel",
        0x1234 => "QEMU Standard-VGA",
        0x15AD => "VMware",
        0x1AF4 => "Virtio",
        _ => "Unbekannt",
    }
}

fn human(bytes: u64) -> String {
    if bytes >= 1 << 40 { format!("{:.1} TB", bytes as f64 / (1u64 << 40) as f64) }
    else if bytes >= 1 << 30 { format!("{:.1} GB", bytes as f64 / (1u64 << 30) as f64) }
    else { format!("{} MB", bytes >> 20) }
}

fn label(s: &mut Screen, x: i32, y: i32, t: &str) { font::draw(s, x, y, t, 14, false, TEXT_DIM); }
fn value(s: &mut Screen, x: i32, y: i32, t: &str) { font::draw(s, x, y, t, 14, false, TEXT); }
fn heading(s: &mut Screen, x: i32, y: i32, t: &str, acc: u32) { font::draw(s, x, y, t, 12, true, acc); }

fn bar(s: &mut Screen, x: i32, y: i32, w: i32, frac: f32, acc: u32) {
    s.round_rect_a(x, y, w, 8, 4, 0x1A2236, 255);
    let fw = ((w as f32) * frac.clamp(0.0, 1.0)) as i32;
    if fw > 0 { s.round_rect_a(x, y, fw.max(8), 8, 4, acc, 255); }
}

fn radio(s: &mut Screen, x: i32, y: i32, on: bool, acc: u32, text: &str) {
    s.ring(x + 8, y + 9, 8, if on { acc } else { 0x4A5470 }, 255);
    if on { s.circle(x + 8, y + 9, 4, acc); }
    font::draw(s, x + 24, y + 1, text, 14, false, TEXT);
}

/// Auswahl-Kaertchen (z. B. "5 Minuten")
fn chip(s: &mut Screen, x: i32, y: i32, w: i32, t: &str, on: bool, hov: bool, acc: u32) {
    s.round_rect_a(x, y, w, 30, 15, if on { acc } else { 0xFFFFFF }, if on { 220 } else if hov { 30 } else { 12 });
    s.round_outline(x, y, w, 30, 15, acc, if on { 255 } else { 70 });
    let tw = font::width(t, 13, on);
    font::draw(s, x + (w - tw) / 2, y + 7, t, 13, on, if on { 0x05060A } else { TEXT });
}

const SCALES: [(u32, &str); 3] = [(0, "Automatisch (200 % ab 4K)"), (1, "100 % – volle Auflösung"), (2, "200 % – alles doppelt so groß")];
const DOCKS: [&str; 3] = ["Klein", "Mittel", "Groß"];
const NIGHTS: [&str; 3] = ["Aus", "An", "Automatisch (20–7 Uhr)"];

const LICENSES: [(&str, &str); 10] = [
    ("RostOS-Kernel, Desktop, Apps", "eigener Code"),
    ("Schrift Inter", "SIL Open Font License"),
    ("rustls, webpki-roots", "Apache-2.0 / MIT / ISC"),
    ("RustCrypto", "Apache-2.0 / MIT"),
    ("fontdue, zune-png, zune-jpeg", "MIT / Apache-2.0"),
    ("miniz_oxide, lz4_flex, libm", "MIT / Apache-2.0"),
    ("glibc (Linux-Schicht)", "LGPL-2.1"),
    ("GNU Bash, Coreutils", "GPL-3.0"),
    ("Mozilla-Stammzertifikate", "MPL-2.0"),
    ("font8x8, noto-sans-mono-bitmap", "MIT / OFL"),
];

impl App for Settings {
    fn kind(&self) -> AppKind { AppKind::Settings }
    fn size(&self) -> (i32, i32) { (W, H) }

    fn draw(&mut self, s: &mut Screen, sys: &mut Sys, mx: i32, my: i32) {
        let acc = sys.accent;
        self.hits.clear();
        // Seitenleiste
        s.rect_a(0, 0, SIDE, H, 0x05070C, 120);
        s.rect_a(SIDE, 0, 1, H, acc, 50);
        for (i, c) in CATS.iter().enumerate() {
            let y = 14 + i as i32 * 40;
            let sel = i == self.cat;
            let hov = hit(mx, my, 10, y, SIDE - 20, 34);
            if sel { s.round_rect_a(10, y, SIDE - 20, 34, 8, acc, 45); s.rect(10, y + 8, 3, 18, acc); }
            else if hov { s.round_rect_a(10, y, SIDE - 20, 34, 8, 0xFFFFFF, 14); }
            font::draw(s, 26, y + 8, c, 15, sel, if sel { TEXT } else { TEXT_DIM });
            self.add(10, y, SIDE - 20, 34, Act::Cat(i));
        }
        font::draw(s, 22, H - 30, prefs::VERSION, 12, false, TEXT_DIM);

        let x0 = SIDE + 28;
        let cw = W - x0 - 24;
        let hv = |x: i32, y: i32, w: i32, h: i32| hit(mx, my, x, y, w, h);
        match self.cat {
            // ------------------------------------------------ Darstellung
            0 => {
                heading(s, x0, 20, "AKZENTFARBE", acc);
                for (i, (c, _)) in ui::ACCENTS.iter().enumerate() {
                    ui::swatch(s, x0 + i as i32 * 36, 42, 24, *c, *c == acc);
                    self.add(x0 + i as i32 * 36 - 2, 40, 28, 28, Act::Accent(*c));
                }
                heading(s, x0 + 300, 20, "ANIMIERTES WALLPAPER", acc);
                ui::toggle(s, x0 + 300, 42, sys.animate, acc);
                self.add(x0 + 296, 38, 56, 30, Act::Anim);
                heading(s, x0 + 470, 20, "FENSTER-DECKKRAFT", acc);
                let a = WIN_ALPHA.load(Relaxed);
                ui::slider(s, x0 + 470, 44, 130, (1 + (a.saturating_sub(170)) * 9 / 85) as u8, acc);
                self.add(x0 + 460, 36, 150, 30, Act::Slider(Sl::Alpha));
                heading(s, x0, 96, "WALLPAPER", acc);
                label(s, x0 + 90, 93, "eigene erstellst du im Wallpaper-Studio");
                let t = if sys.animate { sys.t } else { 0.0 };
                let (ox, oy) = sys.view_origin;
                for (i, w) in sys.wallpapers.iter().enumerate().take(12) {
                    let (x, y) = (x0 + (i as i32 % 4) * (TW + 14), 122 + (i as i32 / 4) * (TH + 32));
                    wallpaper::render(s, w, ox + x, oy + y, TW, TH, t);
                    s.set_view(ox, oy, W, H);
                    let sel = w.name == sys.wp.name;
                    s.round_outline(x - 1, y - 1, TW + 2, TH + 2, 4, if sel { acc } else { 0xFFFFFF }, if sel { 255 } else if hv(x, y, TW, TH) { 160 } else { 50 });
                    let mut name = String::from(w.name.as_str());
                    while font::width(&name, 13, false) > TW && !name.is_empty() { name.pop(); }
                    font::draw(s, x, y + TH + 5, &name, 13, false, if sel { acc } else { TEXT });
                    self.hits.push((x, y, TW, TH, Act::Wallpaper(i)));
                }
            }
            // ------------------------------------------------ Desktop & Dock
            1 => {
                heading(s, x0, 20, "DOCK", acc);
                label(s, x0, 46, "Größe");
                let ds = DOCK_SIZE.load(Relaxed);
                for (k, t) in DOCKS.iter().enumerate() {
                    let x = x0 + 170 + k as i32 * 96;
                    chip(s, x, 40, 86, t, ds == k as u32, hv(x, 40, 86, 30), acc);
                    self.add(x, 40, 86, 30, Act::DockSize(k as u32));
                }
                label(s, x0, 90, "Automatisch ausblenden");
                ui::toggle(s, x0 + 170, 86, DOCK_AUTOHIDE.load(Relaxed), acc);
                self.add(x0 + 166, 82, 56, 30, Act::Autohide);
                label(s, x0 + 230, 90, "erscheint, wenn die Maus nach unten geht");

                heading(s, x0, 140, "OBERE LEISTE", acc);
                label(s, x0, 166, "Datum anzeigen");
                ui::toggle(s, x0 + 170, 162, SHOW_DATE.load(Relaxed), acc);
                self.add(x0 + 166, 158, 56, 30, Act::Date);
                label(s, x0, 204, "Sekunden anzeigen");
                ui::toggle(s, x0 + 170, 200, CLOCK_SECONDS.load(Relaxed), acc);
                self.add(x0 + 166, 196, 56, 30, Act::Seconds);

                heading(s, x0, 254, "VIRTUELLE DESKTOPS", acc);
                let rows = [
                    ("Wechseln", "Strg + Alt + ← / →  oder Klick auf 1–4 oben"),
                    ("Fenster mitnehmen", "Strg + Alt + Umschalt + ← / →"),
                    ("Fenster verschieben", "Fenster auf ein Feld 1–4 ziehen"),
                ];
                for (k, (a, b)) in rows.iter().enumerate() {
                    label(s, x0, 280 + k as i32 * 26, a);
                    value(s, x0 + 170, 280 + k as i32 * 26, b);
                }
                heading(s, x0, 374, "WIDGETS", acc);
                value(s, x0, 400, "Hinzufügen über das Symbol ganz rechts im Dock.");
                label(s, x0, 424, "Widgets lassen sich frei verschieben; ihre Position wird gespeichert.");
            }
            // ------------------------------------------------ Bildschirm
            2 => {
                let bi = crate::boot_info();
                heading(s, x0, 20, "BILDSCHIRM", acc);
                let gpu = if self.gpus.is_empty() { String::from("nicht erkannt") }
                    else { self.gpus.iter().take(2).map(|(v, d)| format!("{} ({:04X}:{:04X})", vendor_name(*v), v, d)).collect::<Vec<_>>().join(", ") };
                let rows = [
                    ("Auflösung", format!("{} × {}", bi.width, bi.height)),
                    ("Arbeitsfläche", format!("{} × {}  (Skalierung {} %)", sys.w, sys.h, gfx::scale_active() * 100)),
                    ("Bildwiederholrate", String::from("von der Firmware vorgegeben (meist 60 Hz)")),
                    ("Bildschirme", String::from("1 – mehrere brauchen den Grafiktreiber")),
                    ("Grafikkarte", gpu),
                ];
                for (k, (a, b)) in rows.iter().enumerate() {
                    label(s, x0, 44 + k as i32 * 24, a);
                    value(s, x0 + 170, 44 + k as i32 * 24, b);
                }
                let y = 172;
                heading(s, x0, y, "SKALIERUNG", acc);
                for (k, (v, t)) in SCALES.iter().enumerate() {
                    radio(s, x0, y + 22 + k as i32 * 28, gfx::scale_wanted() == *v, acc, t);
                    self.add(x0, y + 20 + k as i32 * 28, 320, 24, Act::Scale(*v));
                }
                if self.restart_hint || gfx::scale_wanted() != 0 && gfx::scale_wanted() != gfx::scale_active() {
                    label(s, x0 + 340, y + 50, "Wirkt nach einem Neustart.");
                    ui::button(s, x0 + 340, y + 74, 130, 30, "Neu starten", acc, hv(x0 + 340, y + 74, 130, 30), true);
                    self.add(x0 + 340, y + 74, 130, 30, Act::Reboot);
                }
                let y = 290;
                heading(s, x0, y, "NACHTLICHT", acc);
                label(s, x0, y + 22, "Weniger Blaulicht am Abend – angenehmer für die Augen.");
                let nm = NIGHT_MODE.load(Relaxed);
                let mut x = x0;
                for (k, t) in NIGHTS.iter().enumerate() {
                    let w = font::width(t, 13, false) + 30;
                    chip(s, x, y + 46, w, t, nm == k as u32, hv(x, y + 46, w, 30), acc);
                    self.add(x, y + 46, w, 30, Act::NightMode(k as u32));
                    x += w + 10;
                }
                label(s, x0, y + 94, "Stärke");
                ui::slider(s, x0 + 170, y + 92, 220, NIGHT_STRENGTH.load(Relaxed) as u8, acc);
                self.add(x0 + 160, y + 84, 240, 30, Act::Slider(Sl::Night));
                if nm != 0 {
                    let on = prefs::night_active(prefs::shift_hour(sys.time.hour));
                    label(s, x0 + 410, y + 94, if on { "gerade aktiv" } else { "gerade aus (Tag)" });
                }
                let y = 420;
                heading(s, x0, y, "LEISTUNG", acc);
                label(s, x0, y + 26, "Bilder pro Sekunde oben anzeigen");
                ui::toggle(s, x0 + 300, y + 22, SHOW_FPS.load(Relaxed), acc);
                self.add(x0 + 296, y + 18, 56, 30, Act::Fps);
                label(s, x0, y + 58, &format!("Gerade: {} Bilder/s · zur Grafikkarte gehen nur geänderte Bildbereiche", sys.fps));
            }
            // ------------------------------------------------ Maus & Tastatur
            3 => {
                heading(s, x0, 20, "MAUS", acc);
                label(s, x0, 48, "Geschwindigkeit");
                let sp = crate::mouse::speed();
                ui::slider(s, x0 + 170, 46, 260, sp as u8, acc);
                self.add(x0 + 160, 38, 280, 30, Act::Slider(Sl::Mouse));
                value(s, x0 + 450, 48, match sp { 1..=3 => "langsam", 4..=6 => "normal", 7..=8 => "schnell", _ => "sehr schnell" });
                label(s, x0, 80, "Gilt für PS/2- und USB-Mäuse; wirkt sofort.");
                label(s, x0, 100, &format!("Mausrad: {} · {} Bewegungen erkannt", if crate::mouse::has_wheel() { "PS/2-Rad aktiv" } else { "USB oder nicht gemeldet" }, crate::mouse::WHEEL_EVENTS.load(Relaxed)));

                heading(s, x0, 126, "TASTATUR", acc);
                label(s, x0, 152, "Layout");
                value(s, x0 + 170, 152, "Deutsch (QWERTZ) mit Umlauten und ß");
                heading(s, x0, 196, "TASTENKÜRZEL", acc);
                let rows = [
                    ("Strg + Alt + L", "Bildschirm sperren"),
                    ("Strg + Alt + ← / →", "Desktop wechseln"),
                    ("Strg + Alt + Umschalt + ← / →", "Fenster mitnehmen"),
                    ("Esc", "Startmenü schließen, im Terminal Programm beenden"),
                    ("F5", "Browser: neu laden · RostNodes: neu starten"),
                    ("Entf", "RostNodes: Node löschen"),
                ];
                for (k, (a, b)) in rows.iter().enumerate() {
                    let y = 222 + k as i32 * 28;
                    s.round_rect_a(x0, y - 3, 230, 24, 6, 0xFFFFFF, 12);
                    font::draw(s, x0 + 10, y, a, 13, true, TEXT);
                    value(s, x0 + 250, y, b);
                }
            }
            // ------------------------------------------------ Ton
            4 => {
                heading(s, x0, 20, "TON", acc);
                label(s, x0, 48, "Lautstärke");
                let v = crate::sound::volume();
                ui::slider(s, x0 + 170, 46, 260, (v + 1).min(10) as u8, acc);
                self.add(x0 + 160, 38, 280, 30, Act::Slider(Sl::Volume));
                value(s, x0 + 446, 48, &format!("{}", v));
                label(s, x0, 88, "Klick- und Hinweistöne");
                ui::toggle(s, x0 + 170, 84, crate::sound::EFFECTS.load(Relaxed), acc);
                self.add(x0 + 166, 80, 56, 30, Act::Effects);
                heading(s, x0, 134, "AUSGABEGERÄT", acc);
                if crate::sound::present() {
                    for (k, l) in crate::sound::info().iter().take(8).enumerate() { value(s, x0, 158 + k as i32 * 22, l); }
                } else {
                    value(s, x0, 158, "Keine Soundkarte gefunden (unterstützt: Intel HDA)");
                }
                ui::button(s, x0, H - 64, 150, 32, "Testton", acc, hv(x0, H - 64, 150, 32), false);
                self.add(x0, H - 64, 150, 32, Act::TestTone);
            }
            // ------------------------------------------------ Netzwerk
            5 => {
                heading(s, x0, 20, "NETZWERK", acc);
                match crate::net::status() {
                    None => value(s, x0, 48, "Keine Netzwerkkarte gefunden (unterstützt: Intel e1000, Realtek RTL8111/8168/8125)"),
                    Some(st) => {
                        let m = st.mac;
                        let rows = [
                            ("Karte", { let o = crate::net::other_nics(); if o.is_empty() { String::from(st.model) } else { format!("{}  (auch da: {})", st.model, o.join(", ")) } }),
                            ("Verbindung", if st.link { format!("Kabel verbunden, {} Mbit/s", st.speed) } else { String::from("kein Kabel erkannt") }),
                            ("IP-Adresse", if st.ip != [0; 4] { crate::net::ip_str(st.ip) } else if st.link { String::from("wird gesucht (DHCP) …") } else { String::from("–") }),
                            ("Netzmaske", crate::net::ip_str(st.mask)),
                            ("Gateway", crate::net::ip_str(st.gateway)),
                            ("DNS", crate::net::ip_str(st.dns)),
                            ("MAC", format!("{:02X}:{:02X}:{:02X}:{:02X}:{:02X}:{:02X}", m[0], m[1], m[2], m[3], m[4], m[5])),
                            ("Gesendet", format!("{} Pakete", st.sent)),
                            ("Empfangen", format!("{} Pakete", st.received)),
                        ];
                        for (k, (a, b)) in rows.iter().enumerate() {
                            label(s, x0, 48 + k as i32 * 26, a);
                            value(s, x0 + 170, 48 + k as i32 * 26, b);
                        }
                    }
                }
                if crate::net::status().is_some() {
                    // Netzwerk-Protokoll: was zuletzt passiert ist
                    let ly = 48 + 9 * 26 + 8;
                    heading(s, x0, ly, "PROTOKOLL", acc);
                    for (k, l) in crate::klog::tail("Netz:", 6).iter().enumerate() {
                        let mut t = l.replace("Netz: ", "");
                        while font::width(&t, 12, false) > cw && !t.is_empty() { t.pop(); }
                        font::draw(s, x0, ly + 20 + k as i32 * 17, &t, 12, false, TEXT_DIM);
                    }
                    ui::button(s, x0, H - 92, 170, 32, "Neu verbinden", acc, hv(x0, H - 92, 170, 32), false);
                    self.add(x0, H - 92, 170, 32, Act::Reconnect);
                    ui::button(s, x0 + 184, H - 92, 250, 32, "Protokoll auf den Stick", acc, hv(x0 + 184, H - 92, 250, 32), false);
                    self.add(x0 + 184, H - 92, 250, 32, Act::LogFlush);
                }
                label(s, x0, H - 40, "WLAN wird noch nicht unterstützt. Das Protokoll liegt auch als ROSTOS.TXT auf dem Stick.");
            }
            // ------------------------------------------------ Laufwerke
            6 => {
                heading(s, x0, 20, "LAUFWERKE", acc);
                if self.disks.is_empty() { value(s, x0, 48, "Keine Laufwerke gefunden (RostOS läuft komplett im Arbeitsspeicher)"); }
                for (k, d) in self.disks.iter().enumerate().take(5) {
                    let y = 48 + k as i32 * 60;
                    s.round_rect_a(x0, y, cw, 50, 8, 0xFFFFFF, 10);
                    value(s, x0 + 14, y + 7, &format!("{}  {}", d.kind, d.model.trim()));
                    let c = crate::blk::content(k);
                    label(s, x0 + 14, y + 27, &format!("{}  ·  {}{}", human(d.sectors * 512), crate::blk::content_name(c), if d.trim { "  ·  TRIM" } else { "" }));
                }
                let y = 48 + self.disks.len().min(5) as i32 * 60 + 16;
                heading(s, x0, y, "ROSTFS (DEINE DATEIEN)", acc);
                match crate::fs::info() {
                    None => value(s, x0, y + 24, "Kein Dateisystem eingehängt – Änderungen gehen beim Ausschalten verloren."),
                    Some(i) => {
                        let used = i.blocks.saturating_sub(i.free_blocks);
                        value(s, x0, y + 24, &format!("{} – {} von {} belegt, {} Dateien, {} Ordner", i.label, human(used * 4096), human(i.blocks * 4096), i.files, i.dirs));
                        bar(s, x0, y + 50, cw, used as f32 / i.blocks.max(1) as f32, acc);
                    }
                }
                label(s, x0, H - 40, "Platten mit fremden Daten (z. B. Windows) werden nie automatisch verändert.");
            }
            // ------------------------------------------------ Sperre & Energie
            7 => {
                heading(s, x0, 20, "BILDSCHIRMSCHONER", acc);
                label(s, x0, 44, "Nach dieser Zeit ohne Eingabe erscheint der Sperrbildschirm mit großer Uhr.");
                let cur = SAVER_MIN.load(Relaxed);
                let mut x = x0;
                for &m in SAVER_STEPS.iter() {
                    let t = saver_label(m);
                    let w = font::width(&t, 13, false) + 28;
                    chip(s, x, 70, w, &t, cur == m, hv(x, 70, w, 30), acc);
                    self.add(x, 70, w, 30, Act::Saver(m));
                    x += w + 8;
                }
                heading(s, x0, 130, "PIN-SPERRE", acc);
                match &self.pin_edit {
                    Some(p) => {
                        label(s, x0, 156, "Neue PIN eingeben (4–8 Ziffern), Enter speichert, Esc bricht ab:");
                        s.round_rect_a(x0, 180, 220, 36, 8, 0x070A12, 255);
                        s.round_outline(x0, 180, 220, 36, 8, acc, 255);
                        for i in 0..p.len() { s.circle(x0 + 22 + i as i32 * 24, 198, 7, acc); }
                        if (ticks() / 500) % 2 == 0 { s.rect(x0 + 14 + p.len() as i32 * 24, 188, 2, 20, acc); }
                    }
                    None => {
                        let has = prefs::has_pin();
                        value(s, x0, 156, if has { "Eine PIN ist gesetzt. Der Sperrbildschirm fragt danach." } else { "Keine PIN – der Sperrbildschirm öffnet sich mit jeder Taste." });
                        ui::button(s, x0, 182, 170, 32, if has { "PIN ändern" } else { "PIN festlegen" }, acc, hv(x0, 182, 170, 32), !has);
                        self.add(x0, 182, 170, 32, Act::PinSet);
                        if has {
                            ui::button(s, x0 + 182, 182, 150, 32, "PIN entfernen", acc, hv(x0 + 182, 182, 150, 32), false);
                            self.add(x0 + 182, 182, 150, 32, Act::PinRemove);
                        }
                    }
                }
                ui::button(s, x0, 240, 200, 34, "Jetzt sperren", acc, hv(x0, 240, 200, 34), true);
                self.add(x0, 240, 200, 34, Act::LockNow);
                label(s, x0 + 214, 249, "oder Strg + Alt + L");

                heading(s, x0, 310, "ENERGIE", acc);
                label(s, x0, 336, "Bildrate im Leerlauf senken");
                ui::toggle(s, x0 + 300, 332, POWER_SAVE.load(Relaxed), acc);
                self.add(x0 + 296, 328, 56, 30, Act::Power);
                label(s, x0, 368, "Spart Strom und hält den Laptop kühler: ohne Eingabe 12–30 statt 60 Bilder/s.");
            }
            // ------------------------------------------------ Datum & Uhrzeit
            8 => {
                heading(s, x0, 20, "DATUM & UHRZEIT", acc);
                let t = &sys.time;
                let hr = prefs::shift_hour(t.hour);
                let big = format!("{:02}:{:02}:{:02}", hr, t.min, t.sec);
                font::draw(s, x0, 44, &big, 54, true, TEXT);
                let wd = crate::rtc::weekday(t.year, t.month.max(1), t.day.max(1));
                value(s, x0 + 4, 112, &format!("{}, {}. {} {}", crate::rtc::WEEKDAYS_LONG[wd as usize], t.day, crate::rtc::MONTHS[(t.month.max(1) - 1) as usize], t.year));
                heading(s, x0, 166, "ZEITVERSCHIEBUNG", acc);
                label(s, x0, 190, "RostOS liest die Uhr des Rechners. Geht sie falsch (z. B. weil sie auf UTC steht),");
                label(s, x0, 210, "kannst du hier Stunden dazuzählen oder abziehen.");
                let off = TIME_OFFSET.load(Relaxed);
                ui::button(s, x0, 240, 44, 34, "–", acc, hv(x0, 240, 44, 34), false);
                self.add(x0, 240, 44, 34, Act::TimeOff(-1));
                let ot = if off == 0 { String::from("keine") } else { format!("{:+} Std.", off) };
                let ow = font::width(&ot, 16, true);
                font::draw(s, x0 + 52 + (100 - ow) / 2, 248, &ot, 16, true, TEXT);
                ui::button(s, x0 + 160, 240, 44, 34, "+", acc, hv(x0 + 160, 240, 44, 34), false);
                self.add(x0 + 160, 240, 44, 34, Act::TimeOff(1));
                if off != 0 {
                    ui::button(s, x0 + 220, 240, 150, 34, "Zurücksetzen", acc, hv(x0 + 220, 240, 150, 34), false);
                    self.add(x0 + 220, 240, 150, 34, Act::TimeOff(0));
                }
                label(s, x0, 300, "Tipp: Windows stellt die Hardware-Uhr auf Ortszeit – mit Windows auf derselben");
                label(s, x0, 320, "Platte passt die Zeit in RostOS deshalb meist ohne Verschiebung.");
            }
            // ------------------------------------------------ Linux-Schicht
            9 => {
                heading(s, x0, 20, "LINUX-SCHICHT", acc);
                value(s, x0, 44, "Unveränderte Linux-Programme laufen direkt auf dem RostOS-Kernel – ohne Linux.");
                label(s, x0, 66, "Der Kernel beantwortet ihre Systemaufrufe so, wie Linux es täte (ähnlich WSL 1).");
                let rows = [
                    ("Paket", if self.paket_files > 0 { format!("{} Dateien geladen (glibc, Bash, Coreutils, Wayland, X11)", self.paket_files) } else { String::from("nicht geladen") }),
                    ("Programme in /bin", format!("{}", self.linux_bins.len())),
                    ("Kann schon", String::from("Threads, Signale, Netz, Wayland-Fenster, X11 (Xwayland)")),
                    ("Kommt noch", String::from("Sound für Linux-Programme, GPU (NVIDIA), dann Wine/Proton")),
                ];
                for (k, (a, b)) in rows.iter().enumerate() {
                    label(s, x0, 100 + k as i32 * 26, a);
                    value(s, x0 + 170, 100 + k as i32 * 26, b);
                }
                heading(s, x0, 216, "PROGRAMME", acc);
                let cols = 5;
                for (k, n) in self.linux_bins.iter().take(40).enumerate() {
                    let x = x0 + (k as i32 % cols) * (cw / cols);
                    let y = 240 + (k as i32 / cols) * 22;
                    let mut nm = n.clone();
                    while font::width(&nm, 13, false) > cw / cols - 8 && !nm.is_empty() { nm.pop(); }
                    font::draw(s, x, y, &nm, 13, false, TEXT);
                }
                if self.linux_bins.len() > 40 { label(s, x0, 240 + 8 * 22, &format!("… und {} weitere", self.linux_bins.len() - 40)); }
                ui::button(s, x0, H - 64, 200, 32, "Terminal öffnen", acc, hv(x0, H - 64, 200, 32), true);
                self.add(x0, H - 64, 200, 32, Act::Terminal);
                label(s, x0 + 214, H - 56, "dort z. B. „bash“, „weston-terminal“ oder „x11“ tippen");
            }
            // ------------------------------------------------ Update
            10 => {
                use crate::update as up;
                heading(s, x0, 20, "UPDATE", acc);
                let b = up::build();
                label(s, x0, 46, "Installiert");
                value(s, x0 + 170, 46, &format!("{}  (Build {})", prefs::VERSION, if b == 0 { String::from("Entwicklung") } else { format!("{}", b) }));
                label(s, x0, 70, "Quelle");
                { let r = up::repo(); value(s, x0 + 170, 70, &if r.starts_with("http") { r } else { format!("github.com/{}", r) }); }
                let st = up::state();
                let msg = up::message();
                let y = 110;
                s.round_rect_a(x0, y, cw, 120, 10, 0xFFFFFF, 10);
                let col = match st { up::FAILED => ui::DANGER, up::AVAILABLE | up::DONE => acc, _ => TEXT };
                font::draw(s, x0 + 16, y + 14, if msg.is_empty() { "Hier holst du die neueste Version, die Claude gebaut hat." } else { &msg }, 15, true, col);
                if let (up::AVAILABLE, Some(i)) = (st, up::info()) {
                    label(s, x0 + 16, y + 42, &format!("{} MB · Build {}", (i.size / (1024 * 1024)).max(1), i.build));
                    let mut notes = i.notes.clone();
                    while font::width(&notes, 13, false) > cw - 32 && !notes.is_empty() { notes.pop(); }
                    font::draw(s, x0 + 16, y + 64, &notes, 13, false, TEXT);
                }
                if matches!(st, up::DOWNLOADING | up::WRITING | up::DONE) {
                    let mut p = up::progress() as f32 / 1000.0;
                    if st == up::DOWNLOADING {
                        let tot = crate::http::DL_TOTAL.load(Relaxed).max(1);
                        p = 0.05 + 0.4 * (crate::http::DL_BYTES.load(Relaxed) as f32 / tot as f32).min(1.0);
                    }
                    bar(s, x0 + 16, y + 92, cw - 32, p, acc);
                }
                if st == up::CHECKING || st == up::WRITING {
                    let dots = ".".repeat((ticks() / 400 % 4) as usize);
                    label(s, x0 + 16, y + 42, &format!("bitte warten{}", dots));
                }
                if st == up::DOWNLOADING {
                    let got = crate::http::DL_BYTES.load(Relaxed);
                    let tot = crate::http::DL_TOTAL.load(Relaxed);
                    label(s, x0 + 16, y + 42, &format!("{:.1} von {:.1} MB", got as f32 / 1048576.0, tot as f32 / 1048576.0));
                }
                let by = y + 140;
                match st {
                    up::AVAILABLE => {
                        ui::button(s, x0, by, 220, 36, "Jetzt aktualisieren", acc, hv(x0, by, 220, 36), true);
                        self.add(x0, by, 220, 36, Act::UpdInstall);
                    }
                    up::DONE => {
                        ui::button(s, x0, by, 220, 36, "Neu starten", acc, hv(x0, by, 220, 36), true);
                        self.add(x0, by, 220, 36, Act::Reboot);
                    }
                    up::CHECKING | up::DOWNLOADING | up::WRITING => {}
                    _ => {
                        ui::button(s, x0, by, 220, 36, "Nach Updates suchen", acc, hv(x0, by, 220, 36), true);
                        self.add(x0, by, 220, 36, Act::UpdCheck);
                    }
                }
                heading(s, x0, by + 64, "WIRD AKTUALISIERT", acc);
                if self.upd_targets.is_empty() {
                    value(s, x0, by + 88, "Kein beschreibbares RostOS-Laufwerk gefunden.");
                }
                for (k, t) in self.upd_targets.iter().enumerate().take(4) {
                    value(s, x0, by + 88 + k as i32 * 24, &format!("•  {}", t));
                }
                let ny = by + 88 + self.upd_targets.len().clamp(1, 4) as i32 * 24 + 16;
                label(s, x0, ny, "Deine Dateien und Einstellungen (RostFS) bleiben erhalten.");
                label(s, x0, ny + 20, "Aktualisiert werden alle RostOS-Laufwerke: USB-Stick und installierte Festplatte.");
            }
            // ------------------------------------------------ Über RostOS
            _ => {
                ui::logo(s, x0 + 30, 50, 26, acc);
                font::draw(s, x0 + 74, 26, prefs::VERSION, 24, true, TEXT);
                font::draw(s, x0 + 76, 58, "Eigener Kernel in Rust – kein Linux-Kernel, kein DOS", 13, false, TEXT_DIM);
                let m = crate::memory::stats();
                let up = ticks() / 1000;
                let used = m.frames_total.saturating_sub(m.frames_free) * 4096;
                let rows = [
                    ("Prozessor", format!("~{} MHz, {} Kerne", sys.mhz, sys.cores)),
                    ("Arbeitsspeicher", format!("{} von {} belegt", human(used), human(m.frames_total * 4096))),
                    ("Laufende Tasks", format!("{}", sys.task_count)),
                    ("Laufzeit", format!("{}:{:02}:{:02}", up / 3600, up / 60 % 60, up % 60)),
                    ("Start", String::from(if crate::boot_info().uefi() { "UEFI" } else { "BIOS (Legacy)" })),
                ];
                for (k, (a, b)) in rows.iter().enumerate() {
                    label(s, x0, 92 + k as i32 * 24, a);
                    value(s, x0 + 170, 92 + k as i32 * 24, b);
                }
                bar(s, x0 + 440, 92 + 24 + 6, 140, used as f32 / (m.frames_total.max(1) * 4096) as f32, acc);
                heading(s, x0, 222, "BESTANDTEILE & LIZENZEN", acc);
                for (k, (a, b)) in LICENSES.iter().enumerate() {
                    let y = 244 + k as i32 * 22;
                    font::draw(s, x0, y, a, 13, false, TEXT);
                    font::draw(s, x0 + 300, y, b, 13, false, TEXT_DIM);
                }
                ui::button(s, x0, H - 56, 150, 32, "Neu starten", acc, hv(x0, H - 56, 150, 32), true);
                self.add(x0, H - 56, 150, 32, Act::Reboot);
                ui::button(s, x0 + 164, H - 56, 190, 32, "Startprotokoll", acc, hv(x0 + 164, H - 56, 190, 32), false);
                self.add(x0 + 164, H - 56, 190, 32, Act::Log);
            }
        }
    }

    fn event(&mut self, ev: Ev, sys: &mut Sys) {
        // PIN-Eingabe
        if let Some(p) = &mut self.pin_edit {
            match ev {
                Ev::Char(c) if c.is_ascii_digit() && p.len() < 8 => { p.push(c); return; }
                Ev::Key(input::BACKSPACE) => { p.pop(); return; }
                Ev::Key(input::ESC) => { self.pin_edit = None; return; }
                Ev::Key(input::ENTER) => {
                    if p.len() >= 4 {
                        prefs::store_pin(Some(p.as_str()));
                        sys.toast("PIN gespeichert – Strg+Alt+L sperrt den Bildschirm");
                        self.pin_edit = None;
                    } else {
                        sys.toast("Die PIN braucht mindestens 4 Ziffern");
                    }
                    return;
                }
                Ev::Down(..) => {}
                _ => return,
            }
        }
        match ev {
            Ev::Drag(mx, _) => {
                if let Some((sl, x, w)) = self.drag { self.set_slider(sl, mx, x, w); }
                return;
            }
            Ev::Up => { self.drag = None; return; }
            Ev::Down(..) => {}
            _ => return,
        }
        let Ev::Down(mx, my) = ev else { return };
        let Some(&(hx, _, hw, _, act)) = self.hits.iter().rev().find(|h| hit(mx, my, h.0, h.1, h.2, h.3)) else { return };
        match act {
            Act::Cat(i) => {
                self.cat = i;
                self.pin_edit = None;
                self.disks = crate::blk::all();
                if i == 9 { self.refresh_linux(); }
                if i == 10 { self.upd_targets = crate::update::targets().into_iter().map(|t| t.label).collect(); }
            }
            Act::Accent(c) => sys.accent = c,
            Act::Anim => sys.animate = !sys.animate,
            Act::Wallpaper(i) => { if let Some(w) = sys.wallpapers.get(i) { sys.wp = w.clone(); } }
            Act::Slider(sl) => {
                // eigentliche Schiene beginnt 10 px rechts vom Klickbereich
                let (x, w) = (hx + 10, hw - 20);
                self.set_slider(sl, mx, x, w);
                self.drag = Some((sl, x, w));
            }
            Act::DockSize(k) => DOCK_SIZE.store(k, Relaxed),
            Act::Autohide => { let v = !DOCK_AUTOHIDE.load(Relaxed); DOCK_AUTOHIDE.store(v, Relaxed); }
            Act::Seconds => { let v = !CLOCK_SECONDS.load(Relaxed); CLOCK_SECONDS.store(v, Relaxed); }
            Act::Date => { let v = !SHOW_DATE.load(Relaxed); SHOW_DATE.store(v, Relaxed); }
            Act::Scale(v) => {
                gfx::set_scale_wanted(v);
                self.restart_hint = true;
                match save_display_cfg() {
                    Ok(()) => sys.toast("Skalierung gespeichert – wirkt nach einem Neustart"),
                    Err(e) => sys.toast(format!("Speichern fehlgeschlagen: {}", e)),
                }
            }
            Act::Reboot => sys.action = Some(super::Action::Reboot),
            Act::Fps => { SHOW_FPS.store(!SHOW_FPS.load(Relaxed), Relaxed); let _ = save_display_cfg(); }
            Act::Power => { POWER_SAVE.store(!POWER_SAVE.load(Relaxed), Relaxed); let _ = save_display_cfg(); }
            Act::NightMode(k) => NIGHT_MODE.store(k, Relaxed),
            Act::Effects => { let e = crate::sound::EFFECTS.load(Relaxed); crate::sound::EFFECTS.store(!e, Relaxed); }
            Act::TestTone => crate::sound::tone(crate::sound::Wave::Sine, 440.0, 400),
            Act::Saver(m) => SAVER_MIN.store(m, Relaxed),
            Act::PinSet => self.pin_edit = Some(String::new()),
            Act::PinRemove => { prefs::store_pin(None); sys.toast("PIN entfernt"); }
            Act::LockNow => sys.action = Some(super::Action::Lock),
            Act::TimeOff(d) => {
                let v = if d == 0 { 0 } else { (TIME_OFFSET.load(Relaxed) + d).clamp(-12, 12) };
                TIME_OFFSET.store(v, Relaxed);
            }
            Act::Terminal => { sys.action = Some(super::Action::Open(AppKind::Terminal)); sys.toast("Tippe „bash“ für eine Linux-Shell"); }
            Act::LogFlush => {
                let n = crate::klog::flush_now();
                if n > 0 { sys.toast("ROSTOS.TXT geschrieben – Stick am PC öffnen und die Datei schicken"); }
                else { sys.toast("ROSTOS.TXT nicht geschrieben – Grund im Terminal: log Protokoll"); }
            }
            Act::UpdCheck => crate::update::start_check(),
            Act::UpdInstall => crate::update::start_install(),
            Act::Reconnect => { crate::net::RECONNECT.store(true, Relaxed); sys.toast("Netzwerk wird neu verbunden …"); }
            Act::Log => { sys.action = Some(super::Action::Open(AppKind::Terminal)); sys.toast("Im Terminal: 'protokoll' zeigt das Startprotokoll"); }
        }
    }
}
