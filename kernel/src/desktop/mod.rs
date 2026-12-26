//! Der RostOS-Desktop: animiertes Wallpaper, Widgets, Fenster, Dock, Startmenue.

extern crate alloc;

pub mod apps;
mod files;
mod installer;
mod browser;
mod nodes;
pub mod prefs;
mod lock;
pub mod settings;
mod progwin;
mod wlwin;
pub mod ui;
pub mod wallpaper;
pub mod widgets;
mod persist;

pub const CONFIG_PATH: &str = persist::PATH;

use crate::gfx::{Font, Screen};
use crate::idt::ticks;
use crate::input;
use crate::mouse::Mouse;
use crate::rtc::{self, DateTime};
use crate::sched::{self, State, TaskInfo};
use crate::{games, memory, sfmt, Ctx};
use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;
use apps::{App, AppKind, Ev, WinReq};
use ui::{hit, Icon, TEXT, TEXT_DIM};
use wallpaper::Wallpaper;
use widgets::Widget;

const TOP: i32 = 30;
const TITLE: i32 = 34;
const DOCK_GAP: i32 = 10;

pub enum Action {
    Game(u8),
    Open(AppKind),
    /// RostNodes-Projekt oeffnen
    OpenNodes(String),
    /// RostNodes-Projekt als App (ohne Editor) starten
    PlayNodes(String),
    /// Programm ohne Terminal starten (Pfad, weitere Argumente)
    Run(String, Vec<String>),
    /// Bildschirm sperren
    Lock,
    Reboot,
}

// Benachrichtigungen von anderen Tasks (z. B. Netzwerk)
static NOTIFY_LOCK: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
static mut NOTIFY: Vec<String> = Vec::new();

pub fn notify(msg: String) {
    use core::sync::atomic::Ordering;
    while NOTIFY_LOCK.compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed).is_err() {
        sched::yield_now();
    }
    unsafe { (*core::ptr::addr_of_mut!(NOTIFY)).push(msg) };
    NOTIFY_LOCK.store(false, Ordering::Release);
}

fn take_notifications() -> Vec<String> {
    use core::sync::atomic::Ordering;
    while NOTIFY_LOCK.compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed).is_err() {
        sched::yield_now();
    }
    let v = unsafe { core::mem::take(&mut *core::ptr::addr_of_mut!(NOTIFY)) };
    NOTIFY_LOCK.store(false, Ordering::Release);
    v
}

/// Zustand, den alle Apps und Widgets sehen
pub struct Sys {
    /// Zeitpunkt (ms) des aktuellen Mausklicks laut Maus-Hardware – fuer Doppelklicks, auch wenn
    /// ein Bild laenger dauert
    pub press_time: u64,
    pub w: i32,
    pub h: i32,
    pub accent: u32,
    pub wallpapers: Vec<Wallpaper>,
    pub wp: Wallpaper,
    pub animate: bool,
    pub time: DateTime,
    pub sub_second: f32,
    pub cpu_hist: [u8; 60],
    pub cpu_pos: usize,
    pub heap_used: u64,
    pub heap_size: u64,
    pub frames_free: u64,
    pub frames_total: u64,
    pub task_count: usize,
    /// gemessene Bilder pro Sekunde
    pub fps: u32,
    pub mhz: u64,
    pub frame: u64,
    pub t: f32,
    pub toasts: Vec<(String, u64)>,
    pub action: Option<Action>,
    pub view_origin: (i32, i32),
    pub net_up: bool,
    pub sound: bool,
    pub cores: usize,
    pub core_busy: [u8; 16],
    /// Verlauf aller Mitteilungen (Uhrzeit, Text), neueste zuletzt
    pub history: Vec<(String, String)>,
}

impl Sys {
    pub fn toast(&mut self, msg: impl Into<String>) {
        crate::sound::sfx(crate::sound::Sfx::Notify);
        let msg: String = msg.into();
        let t = &self.time;
        self.history.push((alloc::format!("{:02}:{:02}", prefs::shift_hour(t.hour), t.min), msg.clone()));
        if self.history.len() > 60 { self.history.remove(0); }
        self.toasts.push((msg, ticks() + 3500));
        if self.toasts.len() > 4 {
            self.toasts.remove(0);
        }
    }
}

struct Win {
    app: Box<dyn App>,
    x: i32,
    y: i32,
    minimized: bool,
    desk: u8, // virtueller Desktop, auf dem das Fenster liegt
    /// Zeitpunkt des Oeffnens (fuer die Einblend-Animation)
    born: u64,
    /// maximiert: vorherige Lage und Groesse (x, y, Breite, Hoehe des Inhalts)
    restore: Option<(i32, i32, i32, i32)>,
}

/// Anzahl der virtuellen Desktops
pub const DESKS: u8 = 4;

impl Win {
    fn rect(&self) -> (i32, i32, i32, i32) {
        let (w, h) = self.app.size();
        (self.x, self.y, w, h + TITLE)
    }
}

#[derive(Clone, Copy)]
enum Drag {
    None,
    Win(i32, i32),
    /// Groesse aendern: (rechts, unten, Maus-Start x/y, Inhaltsgroesse beim Start, zuletzt gesetzt)
    Resize(bool, bool, i32, i32, (i32, i32), (i32, i32)),
    Widget(usize, i32, i32),
    Content,
}

#[derive(Clone, Copy, PartialEq)]
enum DockItem {
    Launcher,
    App(AppKind),
    Widgets,
}

const DOCK: [DockItem; 10] = [
    DockItem::Launcher,
    DockItem::App(AppKind::Browser),
    DockItem::App(AppKind::Files),
    DockItem::App(AppKind::Nodes),
    DockItem::App(AppKind::Terminal),
    DockItem::App(AppKind::Studio),
    DockItem::App(AppKind::Tasks),
    DockItem::App(AppKind::Memory),
    DockItem::App(AppKind::Settings),
    DockItem::Widgets,
];

enum LaunchEntry {
    Header(&'static str),
    Item(Icon, &'static str, LaunchAct),
}

#[derive(Clone, Copy)]
enum LaunchAct {
    Open(AppKind),
    Game(u8),
    /// Linux-Programm mit Fenster (Pfad)
    Linux(&'static str),
    /// Shell-Skript (mit /bin/sh)
    Script(&'static str),
    Lock,
    Reboot,
}

const LAUNCHER: [LaunchEntry; 23] = [
    LaunchEntry::Header("APPS"),
    LaunchEntry::Item(Icon::Terminal, "Terminal", LaunchAct::Open(AppKind::Terminal)),
    LaunchEntry::Item(Icon::Studio, "Wallpaper-Studio", LaunchAct::Open(AppKind::Studio)),
    LaunchEntry::Item(Icon::Tasks, "Aufgaben", LaunchAct::Open(AppKind::Tasks)),
    LaunchEntry::Item(Icon::Globe, "RostBrowser", LaunchAct::Open(AppKind::Browser)),
    LaunchEntry::Item(Icon::Folder, "Dateien", LaunchAct::Open(AppKind::Files)),
    LaunchEntry::Item(Icon::Nodes, "RostNodes", LaunchAct::Open(AppKind::Nodes)),
    LaunchEntry::Item(Icon::Install, "Installieren", LaunchAct::Open(AppKind::Installer)),
    LaunchEntry::Item(Icon::Memory, "Speicher", LaunchAct::Open(AppKind::Memory)),
    LaunchEntry::Item(Icon::Settings, "Einstellungen", LaunchAct::Open(AppKind::Settings)),
    LaunchEntry::Item(Icon::About, "Über RostOS", LaunchAct::Open(AppKind::About)),
    LaunchEntry::Header("LINUX"),
    LaunchEntry::Item(Icon::Globe, "Firefox", LaunchAct::Script("/bin/firefox")),
    LaunchEntry::Item(Icon::Terminal, "Linux-Terminal", LaunchAct::Linux("/bin/weston-terminal")),
    LaunchEntry::Item(Icon::Terminal, "X11-Terminal (xterm)", LaunchAct::Script("/bin/x11")),
    LaunchEntry::Item(Icon::Cube, "Wayland-Demo", LaunchAct::Linux("/bin/weston-flower")),
    LaunchEntry::Header("SPIELE  ·  Vollbild"),
    LaunchEntry::Item(Icon::Snake, "Snake", LaunchAct::Game(0)),
    LaunchEntry::Item(Icon::Pong, "Pong", LaunchAct::Game(1)),
    LaunchEntry::Item(Icon::Breakout, "Breakout", LaunchAct::Game(2)),
    LaunchEntry::Item(Icon::Cube, "3D-Demo", LaunchAct::Game(3)),
    LaunchEntry::Item(Icon::Lock, "Sperren  (Strg+Alt+L)", LaunchAct::Lock),
    LaunchEntry::Item(Icon::Power, "Neu starten", LaunchAct::Reboot),
];

pub struct Desktop {
    wins: Vec<Win>, // Reihenfolge = Stapel, letztes Fenster oben
    widgets: Vec<Widget>,
    sys: Sys,
    drag: Drag,
    launcher: bool,
    gallery: bool,
    focus_widget: Option<usize>,
    mouse: Mouse,
    cascade: i32,
    last_sample: u64,
    last_idle: [u64; 16],
    last_rtc: u64,
    last_sec: u8,
    sec_tick: u64,
    crashes_seen: u64,
    wp_cache: Vec<u32>,
    wp_cache_key: u64,
    desk: u8,
    saved_cfg: String,
    save_count: u64,
    save_failed: bool,
    last_save: u64,
    /// Sperrbildschirm / Bildschirmschoner aktiv
    lock: Option<lock::Lock>,
    /// Dock ausgeblendet: 0.0 sichtbar .. 1.0 versteckt
    dock_hide: f32,
    /// Mitteilungszentrale (Klick auf die Uhr)
    center: bool,
    /// angezeigter Monat im Kalender: Verschiebung zum aktuellen Monat
    cal_off: i32,
    /// Suchtext im Startmenue
    search: String,
    /// letzter Klick auf eine Titelleiste (Zeit, Position) fuer Doppelklick
    last_title: (u64, i32, i32),
    /// Fenster, die gerade zugehen (Rechteck, Startzeit) fuer die Animation
    closing: Vec<((i32, i32, i32, i32), u64)>,
}

/// Dauer der Fenster-Animationen (ms)
const ANIM_MS: u64 = 170;

fn launch_to_action(a: LaunchAct) -> Action {
    match a {
        LaunchAct::Open(k) => Action::Open(k),
        LaunchAct::Game(n) => Action::Game(n),
        LaunchAct::Linux(p) => Action::Run(String::from(p), Vec::new()),
        LaunchAct::Script(p) => Action::Run(String::from("/bin/sh"), alloc::vec![String::from(p)]),
        LaunchAct::Reboot => Action::Reboot,
        LaunchAct::Lock => Action::Lock,
    }
}

fn wp_key(w: &Wallpaper) -> u64 {
    let mut k: u64 = 1469598103934665603;
    for l in w.layers.iter() {
        for v in [l.fx as u64, l.c1 as u64, l.c2 as u64, l.speed as u64, l.density as u64, l.on as u64] {
            k = (k ^ v).wrapping_mul(1099511628211);
        }
    }
    k
}

impl Desktop {
    pub fn new(w: i32, h: i32, mhz: u64) -> Self {
        let wallpapers = wallpaper::presets();
        let wp = wallpapers[0].clone();
        let mut d = Desktop {
            wins: Vec::new(),
            widgets: Vec::new(),
            sys: Sys {
                press_time: 0,
                w,
                h,
                accent: ui::ACCENTS[0].0,
                wallpapers,
                wp,
                animate: true,
                time: rtc::read(),
                sub_second: 0.0,
                cpu_hist: [0; 60],
                cpu_pos: 0,
                heap_used: 0,
                heap_size: 1,
                frames_free: 0,
                frames_total: 1,
                task_count: 0,
                fps: 0,
                mhz,
                frame: 0,
                t: 0.0,
                toasts: Vec::new(),
                action: None,
                view_origin: (0, 0),
                net_up: false,
                sound: crate::sound::present(),
                cores: crate::smp::CPU_COUNT.load(core::sync::atomic::Ordering::Relaxed) as usize,
                core_busy: [0; 16],
                history: Vec::new(),
            },
            drag: Drag::None,
            launcher: false,
            gallery: false,
            focus_widget: None,
            mouse: Mouse::new(w, h),
            cascade: 0,
            last_sample: ticks(),
            last_idle: [0; 16],
            last_rtc: 0,
            last_sec: 0,
            sec_tick: 0,
            crashes_seen: 0,
            wp_cache: Vec::new(),
            wp_cache_key: 0,
            desk: 0,
            saved_cfg: String::new(),
            save_count: 0,
            save_failed: false,
            last_save: ticks(),
            lock: None,
            dock_hide: 0.0,
            center: false,
            cal_off: 0, search: String::new(), last_title: (0, 0, 0), closing: Vec::new(),
        };
        d.widgets.push(Widget::new(widgets::Kind::Note, 20, 46));
        d.widgets.push(Widget::new(widgets::Kind::Clock, w - 220, 46));
        d.widgets.push(Widget::new(widgets::Kind::System, w - 260, 286));
        if d.load_state() {
            d.sys.toast("Einstellungen geladen");
        } else {
            d.sys.toast("Willkommen! Klick unten auf das R-Logo.");
        }
        d
    }

    pub fn run(&mut self, ctx: &mut Ctx) -> ! {
        let mut last_input = ticks();
        let mut prev_mouse = (0, 0, 0u8);
        let (mut fps_t, mut fps_n) = (ticks(), 0u32);
        loop {
            self.mouse.update();
            // Aktivitaet erkennen: im Leerlauf weniger Bilder zeichnen (spart Strom)
            let m = (self.mouse.x, self.mouse.y, self.mouse.buttons);
            if m != prev_mouse || self.mouse.wheel != 0 || !ctx.keys.typed().is_empty() || ctx.keys.combo().is_some() { last_input = ticks(); }
            prev_mouse = m;
            let idle = ticks() - last_input > 3000;
            // Bildschirmschoner nach eingestellter Zeit
            let saver = prefs::SAVER_MIN.load(core::sync::atomic::Ordering::Relaxed) as u64;
            if self.lock.is_none() && saver > 0 && ticks() - last_input > saver * 60_000 {
                self.lock = Some(lock::Lock::new());
                self.launcher = false;
                self.gallery = false;
            }
            if let Some(l) = &mut self.lock {
                let mut chars: Vec<char> = ctx.keys.typed().to_vec();
                if ctx.keys.hit(input::ENTER) && !chars.contains(&'\n') { chars.push('\n'); }
                let moved = m != prev_mouse;
                match l.input(&chars, moved || self.mouse.left_pressed(), ctx.keys.hit(input::ESC)) {
                    lock::Res::Unlock => { self.lock = None; last_input = ticks(); }
                    lock::Res::Stay => {}
                }
                self.update_stats();
                if let Some(l) = &self.lock {
                    l.draw(&mut ctx.scr, &self.sys);
                    self.night(&mut ctx.scr);
                    ctx.clock.set_fps(30);
                    ctx.frame();
                    continue;
                }
            }
            let fps = if !idle || !settings::POWER_SAVE.load(core::sync::atomic::Ordering::Relaxed) { 60 }
                else if self.sys.animate || self.wins.iter().any(|w| !w.minimized && w.desk == self.desk) { 30 }
                else { 12 };
            ctx.clock.set_fps(fps);
            fps_n += 1;
            if ticks() - fps_t >= 1000 { self.sys.fps = fps_n; fps_n = 0; fps_t = ticks(); }
            self.handle_input(ctx);
            if let Some(a) = self.sys.action.take() {
                match a {
                    Action::Game(n) => {
                        match n {
                            0 => games::snake::run(ctx),
                            1 => games::pong::run(ctx),
                            2 => games::breakout::run(ctx),
                            _ => games::demo3d::run(ctx),
                        }
                        self.mouse.update();
                        self.drag = Drag::None;
                    }
                    Action::Open(k) => self.open(k),
                    Action::Run(path, more) => {
                        let mut args = alloc::vec![path.clone()];
                        args.extend(more);
                        match crate::proc::start_file_args(&path, &args, false) {
                            Ok(_) => {}
                            Err(e) => self.sys.toast(alloc::format!("Start fehlgeschlagen: {}", e)),
                        }
                    }
                    Action::OpenNodes(p) => self.open_app(Box::new(nodes::NodeEditor::new(Some(p)))),
                    Action::PlayNodes(p) => self.open_app(Box::new(nodes::NodeEditor::player(p))),
                    Action::Lock => { self.lock = Some(lock::Lock::new()); self.launcher = false; }
                    Action::Reboot => {
                        self.autosave();
                        crate::arch::reboot()
                    }
                }
            }
            self.update_stats();
            self.draw(&mut ctx.scr);
            self.sys.frame += 1;
            ctx.frame();
        }
    }

    fn open(&mut self, k: AppKind) {
        if let Some(i) = self.wins.iter().position(|w| w.app.kind() == k) {
            let mut w = self.wins.remove(i);
            w.minimized = false;
            if w.desk != self.desk { self.switch_desk(w.desk); }
            self.wins.push(w);
            return;
        }
        let app = k.create();
        let (w, h) = app.size();
        let x = ((self.sys.w - w) / 2 - 60 + self.cascade * 30).clamp(0, (self.sys.w - w).max(0));
        let y = (TOP + 20 + self.cascade * 26).min((self.sys.h - h - TITLE - 70).max(TOP));
        self.cascade = (self.cascade + 1) % 5;
        self.wins.push(Win { app, x, y, minimized: false, desk: self.desk, born: ticks(), restore: None });
        self.focus_widget = None;
    }

    /// Fenster fuer eine fertige App oeffnen (mehrere gleicher Art erlaubt)
    fn open_app(&mut self, app: Box<dyn apps::App>) {
        let (w, h) = app.size();
        let x = ((self.sys.w - w) / 2 - 60 + self.cascade * 30).clamp(0, (self.sys.w - w).max(0));
        let y = (TOP + 20 + self.cascade * 26).min((self.sys.h - h - TITLE - 70).max(TOP));
        self.cascade = (self.cascade + 1) % 5;
        self.wins.push(Win { app, x, y, minimized: false, desk: self.desk, born: ticks(), restore: None });
        self.focus_widget = None;
    }

    /// Fenster maximieren bzw. wiederherstellen
    fn toggle_max(&mut self, i: usize) {
        let (_, _, _, dh) = self.dock_layout();
        let (sw, sh) = (self.sys.w, self.sys.h);
        let w = &mut self.wins[i];
        match w.restore.take() {
            Some((x, y, cw, ch)) => { w.x = x; w.y = y; w.app.set_maximized(false); w.app.resize(cw, ch); }
            None => {
                let (cw, ch) = w.app.size();
                w.restore = Some((w.x, w.y, cw, ch));
                w.x = 6;
                w.y = TOP + 6;
                w.app.set_maximized(true);
                w.app.resize(sw - 12, sh - TOP - 6 - TITLE - dh - 22);
            }
        }
        w.born = ticks(); // kurz einblenden
    }

    fn top_window(&self) -> Option<usize> {
        let d = self.desk;
        self.wins.iter().rposition(|w| !w.minimized && w.desk == d)
    }

    // --------------------------------------------------------------- virtuelle Desktops

    fn switch_desk(&mut self, n: u8) {
        if n >= DESKS || n == self.desk { return; }
        self.desk = n;
        self.focus_widget = None;
        self.sys.toast(alloc::format!("Desktop {}", n + 1));
    }

    /// Oberstes Fenster auf einen anderen Desktop schieben
    fn move_top_window(&mut self, n: u8, follow: bool) {
        if n >= DESKS { return; }
        if let Some(i) = self.top_window() {
            let mut w = self.wins.remove(i);
            w.desk = n;
            self.wins.push(w);
            if follow { self.switch_desk(n); } else { self.sys.toast(alloc::format!("Fenster auf Desktop {} verschoben", n + 1)); }
        }
    }

    /// Feld i der Desktop-Leiste oben
    fn desk_box(i: u8) -> (i32, i32, i32, i32) {
        (110 + i as i32 * 26, 5, 22, 20)
    }

    /// Fenster laufender Programme (Linux, .rapp): bekommen eigene Symbole hinten im Dock
    fn dock_progs(&self) -> Vec<usize> {
        (0..self.wins.len()).filter(|&i| self.wins[i].app.kind() == AppKind::Program).collect()
    }

    fn dock_layout(&self) -> (i32, i32, i32, i32) {
        let np = self.dock_progs().len() as i32;
        let n = DOCK.len() as i32 + np;
        let w = n * prefs::dock_icon() + (n - 1) * DOCK_GAP + 24 + 12 + if np > 0 { 12 } else { 0 };
        let h = prefs::dock_icon() + 18;
        let hide = ((h + 12) as f32 * self.dock_hide) as i32;
        ((self.sys.w - w) / 2, self.sys.h - h - 8 + hide, w, h)
    }

    fn dock_icon_pos(&self, i: usize) -> (i32, i32) {
        let (dx, dy, _, _) = self.dock_layout();
        // Trenner vor Widgets und vor den laufenden Programmen
        let extra = if i >= DOCK.len() { 24 } else if i >= DOCK.len() - 1 { 12 } else { 0 };
        (dx + 12 + i as i32 * (prefs::dock_icon() + DOCK_GAP) + extra, dy + 9)
    }

    /// Zeilenhoehe im Startmenue: auf niedrigen Bildschirmen enger, damit alles hineinpasst
    fn launcher_row(&self) -> i32 {
        let (_, dy, _, _) = self.dock_layout();
        ((dy - TOP - 14 - 120) / self.launcher_entries().len().max(1) as i32).clamp(17, 28)
    }

    fn launcher_rect(&self) -> (i32, i32, i32, i32) {
        let (dx, dy, _, _) = self.dock_layout();
        // Hoehe aus der Zahl der Eintraege (Kopf + Suchfeld 108, je Eintrag 28, Rand unten 12)
        let h = 108 + (self.launcher_entries().len().max(1)) as i32 * self.launcher_row() + 12;
        (dx, (dy - h - 10).max(TOP + 4), 300, h)
    }

    fn center_rect(&self) -> (i32, i32, i32, i32) {
        let w = 380;
        let h = (self.sys.h - TOP - 100).min(620);
        ((self.sys.w - w) / 2, TOP + 8, w, h)
    }

    fn gallery_rect(&self) -> (i32, i32, i32, i32) {
        let (dx, dy, dw, _) = self.dock_layout();
        let h = 4 * 60 + 50;
        (dx + dw - 300, dy - h - 10, 300, h)
    }

    // --------------------------------------------------------------- Eingabe

    fn handle_input(&mut self, ctx: &mut Ctx) {
        let (mx, my) = (self.mouse.x, self.mouse.y);
        let keys = &ctx.keys;

        // Tastatur
        // Strg+C/Strg+D (0x03/0x04) nur an Terminal und Programmfenster (Linux), andere Apps
        // sollen kein Steuerzeichen einfuegen
        let term_top = self.top_window().map_or(false, |i| matches!(self.wins[i].app.kind(), AppKind::Terminal | AppKind::Program));
        let mut evs: Vec<Ev> = keys.typed().iter().filter(|&&c| !matches!(c, '\x03' | '\x04') || term_top).map(|&c| match c {
            '\n' => Ev::Key(input::ENTER),
            '\x08' => Ev::Key(input::BACKSPACE),
            c => Ev::Char(c),
        }).collect();
        // Steuertasten an das Fenster weitergeben (Pfeile, Bild auf/ab ...)
        if keys.combo().is_none() {
            for k in [input::UP, input::DOWN, input::LEFT, input::RIGHT, input::PGUP, input::PGDN, input::HOME, input::END, input::DELETE, input::TAB, input::F5] {
                if keys.hit(k) { evs.push(Ev::Key(k)); }
            }
            if keys.hit(input::ESC) && !self.launcher && !self.gallery { evs.push(Ev::Key(input::ESC)); }
        }
        // Strg+Alt+Pfeil: Desktop wechseln, mit Umschalt: Fenster mitnehmen
        if let Some((k, _)) = keys.combo() {
            if k == 0x26 { self.lock = Some(lock::Lock::new()); return; } // Strg+Alt+L
        }
        if let Some((k, shift)) = keys.combo() {
            let dir = if k == input::LEFT { -1 } else if k == input::RIGHT { 1 } else { 0 };
            if dir != 0 {
                let n = ((self.desk as i32 + dir).rem_euclid(DESKS as i32)) as u8;
                if shift { self.move_top_window(n, true); } else { self.switch_desk(n); }
                return;
            }
        }
        if keys.hit(input::ESC) {
            if self.launcher || self.gallery || self.center {
                self.search.clear();
                self.launcher = false;
                self.gallery = false;
                self.center = false;
            } else {
                self.focus_widget = None;
            }
        }
        // Startmenue offen: Tippen sucht, Enter startet den ersten Treffer
        if self.launcher {
            for ev in evs {
                match ev {
                    Ev::Char(c) if c >= ' ' => { if self.search.chars().count() < 30 { self.search.push(c); } }
                    Ev::Key(input::BACKSPACE) => { self.search.pop(); }
                    Ev::Key(input::ENTER) => {
                        let first = self.launcher_entries().into_iter().find_map(|e| if let LaunchEntry::Item(_, _, a) = e { Some(*a) } else { None });
                        if let Some(a) = first {
                            self.sys.action = Some(launch_to_action(a));
                            self.launcher = false;
                            self.search.clear();
                        }
                    }
                    _ => {}
                }
            }
        } else {
        for ev in evs {
            if let Some(wi) = self.focus_widget {
                if let Some(w) = self.widgets.get_mut(wi) {
                    match ev {
                        Ev::Char(c) if c >= ' ' => { if w.text.chars().count() < 400 { w.text.push(c); } }
                        Ev::Key(input::BACKSPACE) => { w.text.pop(); }
                        Ev::Key(input::ENTER) => w.text.push('\n'),
                        _ => {}
                    }
                }
            } else if let Some(i) = self.top_window() {
                let w = &mut self.wins[i];
                if !w.app.raw_input() { w.app.event(ev, &mut self.sys); }
            }
        }
        }
        // Tastatur-Fokus melden; Linux-Programme bekommen die Tasten unuebersetzt
        let top = if self.launcher || self.focus_widget.is_some() { None } else { self.top_window() };
        for i in 0..self.wins.len() { self.wins[i].app.set_focused(Some(i) == top); }
        if let Some(i) = top {
            if self.wins[i].app.raw_input() {
                let combo = keys.combo().map(|c| c.0);
                for &(code, down) in keys.raw() {
                    if down && combo == Some(code) { continue; } // Strg+Alt+... gehoert dem Desktop
                    self.wins[i].app.event(Ev::Raw(code as u32, down), &mut self.sys);
                }
            }
        }
        // rechte und mittlere Maustaste
        for n in 1..=2u8 {
            let Some(down) = self.mouse.changed(n) else { continue };
            let desk = self.desk;
            let at = if down { if self.launcher || self.gallery { None } else { self.wins.iter().rposition(|w| { let (x, y, ww, hh) = w.rect(); !w.minimized && w.desk == desk && hit(mx, my, x, y, ww, hh) }) } } else { self.top_window() };
            let Some(i) = at else { continue };
            let (x, y, _, _) = self.wins[i].rect();
            if !self.wins[i].app.raw_input() || (down && my < y + TITLE) { continue; }
            let w = self.wins.remove(i);
            self.wins.push(w);
            if let Some(w) = self.wins.last_mut() { w.app.event(Ev::Button(n, down, mx - x, my - y - TITLE), &mut self.sys); }
        }

        // Maus gedrueckt
        // Mausrad: an das Fenster unter dem Mauszeiger
        if self.mouse.wheel != 0 { crate::mouse::WHEEL_SEEN.fetch_add(1, core::sync::atomic::Ordering::Relaxed); }
        if self.mouse.wheel != 0 && !self.launcher && !self.gallery {
            let d = self.mouse.wheel;
            let desk = self.desk;
            if let Some(i) = self.wins.iter().rposition(|w| { let (x, y, ww, hh) = w.rect(); !w.minimized && w.desk == desk && hit(mx, my, x, y, ww, hh) }) {
                let (x, y, _, _) = self.wins[i].rect();
                self.wins[i].app.event(Ev::Scroll(d, mx - x, my - y - TITLE), &mut self.sys);
            }
        }
        if self.mouse.left_pressed() {
            self.press(mx, my);
        }
        // Wuensche der Programme (eigene Titelleiste: ziehen, maximieren, minimieren)
        for i in 0..self.wins.len() {
            let Some(r) = self.wins[i].app.take_request() else { continue };
            let top = i + 1 == self.wins.len();
            match r {
                WinReq::Move => if top && self.mouse.left() && matches!(self.drag, Drag::Content) {
                    // das Programm gibt die Maus ab: ab jetzt verschiebt der Desktop das Fenster
                    self.wins[i].app.event(Ev::Up, &mut self.sys);
                    let (x, y) = (self.wins[i].x, self.wins[i].y);
                    self.drag = Drag::Win(mx - x, my - y);
                },
                WinReq::Resize(right, bottom) => if top && (right || bottom) && self.mouse.left() && matches!(self.drag, Drag::Content) && self.wins[i].restore.is_none() {
                    self.wins[i].app.event(Ev::Up, &mut self.sys);
                    let sz = self.wins[i].app.size();
                    self.drag = Drag::Resize(right, bottom, mx, my, sz, sz);
                },
                WinReq::Maximize => if self.wins[i].restore.is_none() { self.toggle_max(i); },
                WinReq::Unmaximize => if self.wins[i].restore.is_some() { self.toggle_max(i); },
                WinReq::Minimize => self.wins[i].minimized = true,
            }
        }
        // Ziehen
        if self.mouse.left() {
            match self.drag {
                Drag::Win(ox, oy) => {
                    if let Some(w) = self.wins.last_mut() {
                        let (_, _, ww, _) = w.rect();
                        w.x = (mx - ox).clamp(-ww + 80, self.sys.w - 80);
                        w.y = (my - oy).clamp(TOP, self.sys.h - 40);
                    }
                }
                Drag::Resize(right, bottom, sx, sy, (w0, h0), last) => {
                    let (sw, sh) = (self.sys.w, self.sys.h);
                    let nw = if right { (w0 + mx - sx).clamp(220, sw) } else { w0 };
                    let nh = if bottom { (h0 + my - sy).clamp(120, sh - TOP - TITLE) } else { h0 };
                    // nicht bei jedem Pixel neu (Programme muessen neu zeichnen)
                    if (nw - last.0).abs() >= 6 || (nh - last.1).abs() >= 6 {
                        if let Some(w) = self.wins.last_mut() { w.app.resize(nw, nh); }
                        self.drag = Drag::Resize(right, bottom, sx, sy, (w0, h0), (nw, nh));
                    }
                }
                Drag::Widget(i, ox, oy) => {
                    if let Some(w) = self.widgets.get_mut(i) {
                        let (ww, _) = w.size();
                        w.x = (mx - ox).clamp(-ww + 60, self.sys.w - 60);
                        w.y = (my - oy).clamp(TOP, self.sys.h - 40);
                    }
                }
                Drag::Content => {
                    if let Some(w) = self.wins.last_mut() {
                        let (lx, ly) = (mx - w.x, my - w.y - TITLE);
                        w.app.event(Ev::Drag(lx, ly), &mut self.sys);
                    }
                }
                Drag::None => {}
            }
        }
        if self.mouse.left_released() {
            if let Drag::Win(_, _) = self.drag {
                if my < TOP {
                    for i in 0..DESKS {
                        let (bx, by, bw, bh) = Self::desk_box(i);
                        if hit(mx, my, bx - 4, by - 4, bw + 8, bh + 8) && i != self.desk {
                            if let Some(w) = self.wins.last_mut() { w.y = TOP + 20; }
                            self.move_top_window(i, false);
                        }
                    }
                }
            }
            if let Drag::Content = self.drag {
                if let Some(w) = self.wins.last_mut() {
                    w.app.event(Ev::Up, &mut self.sys);
                }
            }
            self.drag = Drag::None;
        }
    }

    fn press(&mut self, mx: i32, my: i32) {
        self.sys.press_time = self.mouse.press_time;
        // Mitteilungszentrale
        let (cx, cy, cw, ch) = self.center_rect();
        if self.center {
            if hit(mx, my, cx, cy, cw, ch) {
                if hit(mx, my, cx + 16, cy + 12, 28, 26) { self.cal_off -= 1; }
                if hit(mx, my, cx + cw - 44, cy + 12, 28, 26) { self.cal_off += 1; }
                if hit(mx, my, cx + cw - 120, cy + ch - 40, 104, 28) { self.sys.history.clear(); }
                return;
            }
            self.center = false;
            if my < TOP { return; }
        }
        if my < TOP && (mx - self.sys.w / 2).abs() < 150 {
            self.center = true;
            self.cal_off = 0;
            self.launcher = false;
            self.gallery = false;
            return;
        }
        // Startmenue
        if self.launcher {
            let (lx, ly, lw, lh) = self.launcher_rect();
            if hit(mx, my, lx, ly, lw, lh) {
                if let Some(act) = self.launcher_hit(mx, my) {
                    self.sys.action = Some(launch_to_action(act));
                    self.launcher = false;
                    self.search.clear();
                }
                return;
            }
        }
        // Widget-Galerie
        if self.gallery {
            let (gx, gy, gw, gh) = self.gallery_rect();
            if hit(mx, my, gx, gy, gw, gh) {
                for (i, (kind, name, _)) in widgets::ALL.iter().enumerate() {
                    let y = gy + 44 + i as i32 * 60;
                    if hit(mx, my, gx + 10, y, gw - 20, 54) {
                        let n = self.widgets.len() as i32;
                        let mut wd = Widget::new(*kind, 240 + (n % 5) * 24, 80 + (n % 5) * 24);
                        let (ww, wh) = wd.size();
                        wd.x = wd.x.min(self.sys.w - ww);
                        wd.y = wd.y.min(self.sys.h - wh - 80);
                        self.widgets.push(wd);
                        self.sys.toast(alloc::format!("Widget \"{}\" hinzugefügt", name));
                        self.gallery = false;
                    }
                }
                return;
            }
        }
        // Dock
        let (dx, dy, dw, dh) = self.dock_layout();
        if hit(mx, my, dx, dy, dw, dh) {
            crate::sound::sfx(crate::sound::Sfx::Click);
            for (i, item) in DOCK.iter().enumerate() {
                let (ix, iy) = self.dock_icon_pos(i);
                if hit(mx, my, ix, iy - 4, prefs::dock_icon(), prefs::dock_icon() + 8) {
                    match item {
                        DockItem::Launcher => {
                            self.launcher = !self.launcher; self.search.clear();
                            self.gallery = false;
                        }
                        DockItem::Widgets => {
                            self.gallery = !self.gallery;
                            self.launcher = false;
                        }
                        DockItem::App(k) => {
                            self.launcher = false;
                            self.gallery = false;
                            // Laeuft schon und ist oben -> minimieren
                            let top = self.top_window();
                            if let Some(t) = top {
                                if self.wins[t].app.kind() == *k && !self.wins[t].minimized {
                                    self.wins[t].minimized = true;
                                    return;
                                }
                            }
                            self.open(*k);
                        }
                    }
                }
            }
            // laufende Programme: nach vorn holen bzw. minimieren
            for (j, wi) in self.dock_progs().into_iter().enumerate() {
                let (ix, iy) = self.dock_icon_pos(DOCK.len() + j);
                if hit(mx, my, ix, iy - 4, prefs::dock_icon(), prefs::dock_icon() + 8) {
                    self.launcher = false;
                    self.gallery = false;
                    if self.top_window() == Some(wi) && !self.wins[wi].minimized {
                        self.wins[wi].minimized = true;
                    } else {
                        let mut w = self.wins.remove(wi);
                        w.minimized = false;
                        if w.desk != self.desk { self.switch_desk(w.desk); }
                        self.wins.push(w);
                    }
                    return;
                }
            }
            return;
        }
        self.launcher = false;
        self.gallery = false;
        if my < TOP {
            for i in 0..DESKS {
                let (bx, by, bw, bh) = Self::desk_box(i);
                if hit(mx, my, bx, by, bw, bh) { self.switch_desk(i); }
            }
            return;
        }
        // Fenster (von oben nach unten)
        for i in (0..self.wins.len()).rev() {
            if self.wins[i].minimized || self.wins[i].desk != self.desk { continue; }
            let (x, y, w, h) = self.wins[i].rect();
            if hit(mx, my, x, y, w, h) {
                let win = self.wins.remove(i);
                self.wins.push(win);
                self.focus_widget = None;
                let last = self.wins.len() - 1;
                // Rand rechts/unten: Groesse aendern (nur bei veraenderbaren, nicht maximierten Fenstern)
                let right = mx >= x + w - 8;
                let bottom = my >= y + h - 8;
                if (right || bottom) && my >= y + TITLE && self.wins[last].app.resizable() && self.wins[last].restore.is_none() {
                    let sz = self.wins[last].app.size();
                    self.drag = Drag::Resize(right, bottom, mx, my, sz, sz);
                    return;
                }
                if my < y + TITLE {
                    let can_max = self.wins[last].app.resizable();
                    let pt = self.mouse.press_time;
                    let dbl = pt.saturating_sub(self.last_title.0) < 500 && (mx - self.last_title.1).abs() < 6 && (my - self.last_title.2).abs() < 6;
                    self.last_title = (pt, mx, my);
                    if can_max && (hit(mx, my, x + w - 84, y + 6, 24, 24) || (dbl && mx < x + w - 90)) {
                        self.toggle_max(last);
                        return;
                    }
                    if hit(mx, my, x + w - 32, y + 6, 24, 24) {
                        self.wins.pop();
                        self.closing.push(((x, y, w, h), ticks()));
                    } else if hit(mx, my, x + w - 58, y + 6, 24, 24) {
                        self.wins[last].minimized = true;
                    } else {
                        self.drag = Drag::Win(mx - x, my - y);
                    }
                } else {
                    let ev = Ev::Down(mx - x, my - y - TITLE);
                    self.wins[last].app.event(ev, &mut self.sys);
                    self.drag = Drag::Content;
                }
                return;
            }
        }
        // Widgets
        for i in (0..self.widgets.len()).rev() {
            let (w, h) = self.widgets[i].size();
            let (x, y) = (self.widgets[i].x, self.widgets[i].y);
            if hit(mx, my, x, y, w, h) {
                let (cx, cy, cw, ch) = self.widgets[i].close_rect();
                if hit(mx, my, cx - 2, cy - 2, cw + 4, ch + 4) {
                    self.widgets.remove(i);
                    self.focus_widget = None;
                    return;
                }
                let wd = self.widgets.remove(i);
                let is_note = wd.kind == widgets::Kind::Note;
                self.widgets.push(wd);
                let ni = self.widgets.len() - 1;
                self.focus_widget = if is_note { Some(ni) } else { None };
                self.drag = Drag::Widget(ni, mx - x, my - y);
                return;
            }
        }
        self.focus_widget = None;
    }

    /// Eintraege des Startmenues, gefiltert nach dem Suchtext
    fn launcher_entries(&self) -> Vec<&'static LaunchEntry> {
        if self.search.is_empty() { return LAUNCHER.iter().collect(); }
        let q = self.search.to_lowercase();
        LAUNCHER.iter().filter(|e| matches!(e, LaunchEntry::Item(_, n, _) if n.to_lowercase().contains(&q))).collect()
    }

    fn launcher_hit(&self, mx: i32, my: i32) -> Option<LaunchAct> {
        let (lx, ly, lw, _) = self.launcher_rect();
        let row = self.launcher_row();
        let mut y = ly + 108;
        for e in self.launcher_entries() {
            match e {
                LaunchEntry::Header(_) => y += row,
                LaunchEntry::Item(_, _, act) => {
                    if hit(mx, my, lx + 8, y, lw - 16, row - 2) {
                        return Some(*act);
                    }
                    y += row;
                }
            }
        }
        None
    }

    // --------------------------------------------------------------- Statistik

    fn update_stats(&mut self) {
        memory::refill_reserve();
        let now = ticks();
        self.sys.t = now as f32 / 1000.0;
        if now - self.last_rtc >= 250 || self.last_rtc == 0 {
            self.sys.time = rtc::read();
            self.last_rtc = now;
            if self.sys.time.sec != self.last_sec {
                self.last_sec = self.sys.time.sec;
                self.sec_tick = now;
            }
        }
        self.sys.sub_second = ((now - self.sec_tick) as f32 / 1000.0).min(0.999);
        // nicht mitten im Ziehen speichern
        if now - self.last_save >= 2000 && matches!(self.drag, Drag::None) {
            self.last_save = now;
            self.autosave();
        }
        if now - self.last_sample >= 1000 {
            let mut buf = [crate::sched::EMPTY_INFO; 32];
            let n = sched::snapshot(&mut buf);
            // Auslastung pro Kern = 100 % minus Anteil des Leerlauf-Tasks dieses Kerns
            let dt = (now - self.last_sample).max(1);
            let cores = self.sys.cores.max(1).min(16);
            let mut total = 0u64;
            for t in buf[..n].iter().filter(|t| t.prio == sched::PRIO_IDLE) {
                let c = (t.cpu as usize).min(15);
                let idle = t.cpu_ticks.saturating_sub(self.last_idle[c]);
                self.last_idle[c] = t.cpu_ticks;
                let busy = 100u64.saturating_sub(idle * 100 / dt).min(100);
                self.sys.core_busy[c] = busy as u8;
            }
            for c in 0..cores { total += self.sys.core_busy[c] as u64; }
            self.sys.cpu_hist[self.sys.cpu_pos] = (total / cores as u64) as u8;
            self.sys.cpu_pos = (self.sys.cpu_pos + 1) % 60;
            self.last_sample = now;
            self.sys.task_count = n;
            self.sys.net_up = crate::net::has_ip();
            let m = memory::stats();
            self.sys.frames_free = m.frames_free;
            self.sys.frames_total = m.frames_total;
            self.sys.heap_used = (m.slab_pages + m.large_pages + m.stack_pages + m.page_tables) * memory::PAGE;
            self.sys.heap_size = m.usable_bytes;
            sched::reap();
            crate::fs::maintain();
        }
        let crashes = sched::CRASHES.load(core::sync::atomic::Ordering::Relaxed);
        if crashes > self.crashes_seen {
            self.crashes_seen = crashes;
            if let Some(c) = sched::last_crash() {
                let msg = String::from(c);
                self.sys.toast(msg);
            }
        }
        for m in take_notifications() {
            self.sys.toast(m);
        }
        // Programme (.rapp): neue Fenster, Meldungen, beendete Fenster schliessen
        for wid in crate::proc::take_new_windows() {
            if let Some(pw) = progwin::ProgWin::new(wid) { self.open_app(Box::new(pw)); }
        }
        for m in crate::proc::take_notes() {
            self.sys.toast(m);
        }
        self.wins.retain(|w| !w.app.finished());
        self.sys.toasts.retain(|t| t.1 > now);
    }

    // --------------------------------------------------------------- Zeichnen

    fn draw(&mut self, s: &mut Screen) {
        let (mx, my) = (self.mouse.x, self.mouse.y);
        let acc = self.sys.accent;
        let (w, h) = (self.sys.w, self.sys.h);

        // 1. Wallpaper
        if self.sys.animate {
            wallpaper::render(s, &self.sys.wp, 0, 0, w, h, self.sys.t);
            // Milchglas folgt dem bewegten Hintergrund (nicht jedes Bild: spart Rechenzeit)
            if self.sys.frame % 8 == 0 { s.set_glass_source(); }
        } else {
            let key = wp_key(&self.sys.wp);
            if key != self.wp_cache_key || self.wp_cache.is_empty() {
                wallpaper::render(s, &self.sys.wp, 0, 0, w, h, 0.0);
                self.wp_cache.resize((w * h) as usize, 0);
                s.snapshot_into(&mut self.wp_cache);
                s.set_glass_source();
                self.wp_cache_key = key;
            } else {
                s.restore_from(&self.wp_cache);
            }
        }

        // 2. Widgets
        let over_window = self.wins.iter().any(|wn| {
            let (x, y, ww, hh) = wn.rect();
            !wn.minimized && wn.desk == self.desk && hit(mx, my, x, y, ww, hh)
        });
        let mut hover_widget = None;
        if !over_window {
            for (i, wd) in self.widgets.iter().enumerate().rev() {
                let (ww, hh) = wd.size();
                if hit(mx, my, wd.x, wd.y, ww, hh) {
                    hover_widget = Some(i);
                    break;
                }
            }
        }
        for (i, wd) in self.widgets.iter().enumerate() {
            wd.draw(s, &self.sys, hover_widget == Some(i), self.focus_widget == Some(i));
        }

        // 3. Fenster
        let top = self.top_window();
        let mut hover_win = None;
        for (i, wn) in self.wins.iter().enumerate().rev() {
            let (x, y, ww, hh) = wn.rect();
            if !wn.minimized && wn.desk == self.desk && hit(mx, my, x, y, ww, hh) {
                hover_win = Some(i);
                break;
            }
        }
        // neue Fenster von Wayland-Programmen oeffnen
        for key in crate::wayland::take_new() { self.open_app(alloc::boxed::Box::new(wlwin::WlWin::new(key))); }
        let now_t = ticks();
        for i in 0..self.wins.len() {
            if self.wins[i].minimized || self.wins[i].desk != self.desk { continue; }
            let focused = Some(i) == top;
            let (x, y, ww, hh) = self.wins[i].rect();
            // Einblenden: Glas waechst aus 92 % auf volle Groesse, Inhalt erscheint danach
            let age = now_t.saturating_sub(self.wins[i].born);
            if age < ANIM_MS {
                let t = age as f32 / ANIM_MS as f32;
                let e = 1.0 - (1.0 - t) * (1.0 - t); // sanft abbremsen
                let sc = 0.92 + 0.08 * e;
                let (aw, ah) = ((ww as f32 * sc) as i32, (hh as f32 * sc) as i32);
                let (ax, ay) = (x + (ww - aw) / 2, y + (hh - ah) / 2 + ((1.0 - e) * 12.0) as i32);
                ui::glass_a(s, ax, ay, aw, ah, 14, acc, false, (120.0 + 120.0 * e) as u32);
                continue;
            }
            let kind = self.wins[i].app.kind();
            ui::glass_a(s, x, y, ww, hh, 14, acc, focused, prefs::WIN_ALPHA.load(core::sync::atomic::Ordering::Relaxed));
            // Titelleiste: keine eigene Flaeche, nur feine Trennlinie
            s.rect_a(x + 1, y + TITLE, ww - 2, 1, 0xFFFFFF, if focused { 22 } else { 12 });
            ui::icon(s, kind.icon(), x + 12, y + 8, 18, acc, false);
            let title = self.wins[i].app.title().unwrap_or(kind.name());
            crate::font::draw(s, x + 40, y + 8, title, 14, true, if focused { TEXT } else { TEXT_DIM });
            let hov_close = hover_win == Some(i) && hit(mx, my, x + ww - 32, y + 6, 24, 24);
            let hov_min = hover_win == Some(i) && hit(mx, my, x + ww - 58, y + 6, 24, 24);
            // Knoepfe: schlicht, beim Darueberfahren eine runde Flaeche (Schliessen rot)
            if hov_close { s.round_rect_a(x + ww - 33, y + 6, 26, 22, 8, ui::DANGER, 230); }
            if hov_min { s.round_rect_a(x + ww - 59, y + 6, 26, 22, 8, 0xFFFFFF, 40); }
            if self.wins[i].app.resizable() {
                let hov_max = hover_win == Some(i) && hit(mx, my, x + ww - 84, y + 6, 24, 24);
                if hov_max { s.round_rect_a(x + ww - 85, y + 6, 26, 22, 8, 0xFFFFFF, 40); }
                let mc = if hov_max { 0xFFFFFF } else if focused { TEXT } else { TEXT_DIM };
                if self.wins[i].restore.is_some() {
                    s.round_outline(x + ww - 74, y + 11, 8, 8, 2, mc, 255);
                    s.round_outline(x + ww - 77, y + 14, 8, 8, 2, mc, 255);
                } else {
                    s.round_outline(x + ww - 77, y + 12, 10, 10, 2, mc, 255);
                }
            }
            let gc = if hov_close { 0xFFFFFF } else if focused { TEXT } else { TEXT_DIM };
            for d in 0..2 {
                s.line_a(x + ww - 24 + d, y + 13, x + ww - 18 + d, y + 19, gc, if d == 0 { 255 } else { 110 });
                s.line_a(x + ww - 18 + d, y + 13, x + ww - 24 + d, y + 19, gc, if d == 0 { 255 } else { 110 });
            }
            s.rect(x + ww - 50, y + 16, 9, 2, if hov_min { 0xFFFFFF } else if focused { TEXT } else { TEXT_DIM });
            // Inhalt
            let (cw, ch) = self.wins[i].app.size();
            s.set_view(x, y + TITLE, cw, ch);
            self.sys.view_origin = (x, y + TITLE);
            let (lx, ly) = if hover_win == Some(i) { (mx - x, my - y - TITLE) } else { (-9999, -9999) };
            self.wins[i].app.draw(s, &mut self.sys, lx, ly);
            s.reset_view();
        }

        // Schliessen: Glas schrumpft und verblasst
        self.closing.retain(|(_, t0)| now_t.saturating_sub(*t0) < ANIM_MS);
        for &((x, y, ww, hh), t0) in &self.closing {
            let t = now_t.saturating_sub(t0) as f32 / ANIM_MS as f32;
            let sc = 1.0 - 0.08 * t;
            let (aw, ah) = ((ww as f32 * sc) as i32, (hh as f32 * sc) as i32);
            let (ax, ay) = (x + (ww - aw) / 2, y + (hh - ah) / 2 + (t * 10.0) as i32);
            let a = ((1.0 - t) * 150.0) as u32;
            if a > 20 {
                s.round_rect_a(ax, ay, aw, ah, 14, ui::BG_GLASS, a);
                s.round_outline(ax, ay, aw, ah, 14, 0xFFFFFF, a / 4);
            }
        }

        // 4. Obere Leiste: Milchglas ueber die ganze Breite
        s.frost(0, 0, w, TOP, 0, 0x070A14, 150);
        s.rect_a(0, TOP - 1, w, 1, 0xFFFFFF, 26);
        for i in 0..w { let d = (i - w / 2).abs() as u32 * 255 / (w / 2).max(1) as u32; s.pixel_a(i, TOP - 1, acc, 120u32.saturating_sub(d * 120 / 255)); }
        ui::logo(s, 19, 15, 9, acc);
        crate::font::draw(s, 36, 7, "RostOS", 14, true, TEXT);
        for i in 0..DESKS {
            let (bx, by, bw, bh) = Self::desk_box(i);
            let cur = i == self.desk;
            let used = self.wins.iter().any(|w| w.desk == i);
            let hov = hit(self.mouse.x, self.mouse.y, bx, by, bw, bh);
            if cur {
                s.round_rect_a(bx - 2, by + 3, bw + 4, bh - 6, 7, acc, 50);
                s.round_rect_a(bx, by + 5, bw, bh - 10, 5, acc, 255);
            } else {
                s.round_rect_a(bx + bw / 2 - 5, by + 5, 10, bh - 10, 5, 0xFFFFFF, if hov { 120 } else if used { 80 } else { 34 });
            }
        }
        let t = &self.sys.time;
        let wd = rtc::weekday(t.year, t.month.max(1), t.day.max(1));
        let hr = prefs::shift_hour(t.hour);
        let secs = prefs::CLOCK_SECONDS.load(core::sync::atomic::Ordering::Relaxed);
        let clock = match (prefs::SHOW_DATE.load(core::sync::atomic::Ordering::Relaxed), secs) {
            (true, false) => sfmt!("{} {:02}.{:02}.{}   {:02}:{:02}", rtc::WEEKDAYS[wd as usize], t.day, t.month, t.year, hr, t.min),
            (true, true) => sfmt!("{} {:02}.{:02}.{}   {:02}:{:02}:{:02}", rtc::WEEKDAYS[wd as usize], t.day, t.month, t.year, hr, t.min, t.sec),
            (false, false) => sfmt!("{:02}:{:02}", hr, t.min),
            (false, true) => sfmt!("{:02}:{:02}:{:02}", hr, t.min, t.sec),
        };
        let cw = crate::font::width(clock.as_str(), 14, true);
        crate::font::draw(s, (w - cw) / 2, 7, clock.as_str(), 14, true, TEXT);
        let cpu = self.sys.cpu_hist[(self.sys.cpu_pos + 59) % 60];
        let ram = 100 - self.sys.frames_free * 100 / self.sys.frames_total.max(1);
        let stat = if settings::SHOW_FPS.load(core::sync::atomic::Ordering::Relaxed) {
            sfmt!("{} FPS  CPU {:>2}%  RAM {:>2}%", self.sys.fps, cpu, ram)
        } else { sfmt!("CPU {:>2}%  RAM {:>2}%", cpu, ram) };
        let sw = Screen::twidth(stat.as_str(), Font::Small);
        s.ttext(w - sw - 14, 6, stat.as_str(), Font::Small, TEXT_DIM);
        // Mini-Balken pro Kern
        let cores = self.sys.cores.clamp(1, 16) as i32;
        let bx0 = w - sw - 22 - cores * 5;
        for c in 0..cores {
            let b = self.sys.core_busy[c as usize] as i32;
            let hgt = (b * 16 / 100).max(2);
            s.rect_a(bx0 + c * 5, 7, 3, 16, acc, 50);
            s.rect(bx0 + c * 5, 23 - hgt, 3, hgt, acc);
        }
        // Netzwerk- und Lautsprecher-Symbol
        let mut ix = bx0 - 24;
        if self.sys.net_up {
            for i in 0..3 {
                s.rect(ix + i * 5, 20 - i * 4, 3, 4 + i * 4, acc);
            }
            ix -= 26;
        }
        if self.sys.sound {
            let c = if crate::sound::volume() == 0 { TEXT_DIM } else { acc };
            s.rect(ix, 12, 4, 7, c);
            s.line(ix + 4, 12, ix + 9, 7, c);
            s.line(ix + 4, 18, ix + 9, 23, c);
            s.line(ix + 9, 7, ix + 9, 23, c);
            if crate::sound::volume() > 0 {
                s.line_a(ix + 12, 11, ix + 12, 19, c, 180);
                s.line_a(ix + 15, 8, ix + 15, 22, c, 120);
            }
        }

        // 5. Dock
        let (dx, dy, dw, dh) = self.dock_layout();
        ui::glass_a(s, dx, dy, dw, dh, dh / 2 - 2, acc, false, 170);
        let isz = prefs::dock_icon();
        for (i, item) in DOCK.iter().enumerate() {
            let (ix, iy) = self.dock_icon_pos(i);
            let hov = hit(mx, my, ix, iy - 4, isz, isz + 8) && !self.launcher_open_hit(mx, my);
            if i == DOCK.len() - 1 {
                s.rect_a(ix - 12, dy + 14, 1, dh - 28, 0xFFFFFF, 50);
            }
            let (ic, label) = match item {
                DockItem::Launcher => (Icon::Launcher, "Start"),
                DockItem::Widgets => (Icon::Widgets, "Widgets"),
                DockItem::App(k) => (k.icon(), k.name()),
            };
            let active = match item {
                DockItem::Launcher => self.launcher,
                DockItem::Widgets => self.gallery,
                _ => false,
            };
            // Darueberfahren: Symbol waechst und hebt sich an
            let grow = if hov { 6 } else { 0 };
            ui::icon(s, ic, ix - grow / 2, iy - grow - 2 * (hov as i32), isz + grow, acc, hov || active);
            if let DockItem::App(k) = item {
                if let Some(wi) = self.wins.iter().position(|w| w.app.kind() == *k) {
                    let wide = Some(wi) == top;
                    let bw = if wide { 16 } else { 5 };
                    let bx = ix + isz / 2 - bw / 2;
                    s.round_rect_a(bx - 2, dy + dh - 8, bw + 4, 7, 3, acc, 60);
                    s.round_rect(bx, dy + dh - 6, bw, 3, 1, if wide { acc } else { 0xFFFFFF });
                }
            }
            if hov && !self.launcher && !self.gallery {
                let tw = crate::font::width(label, 13, true) + 24;
                let tx = ix + isz / 2 - tw / 2;
                ui::glass_a(s, tx, dy - 40, tw, 28, 14, acc, false, 220);
                crate::font::draw(s, tx + 12, dy - 34, label, 13, true, TEXT);
            }
        }

        // laufende Programme (hinter einem Trenner)
        let progs = self.dock_progs();
        for (j, &wi) in progs.iter().enumerate() {
            let (ix, iy) = self.dock_icon_pos(DOCK.len() + j);
            if j == 0 { s.rect_a(ix - 12, dy + 14, 1, dh - 28, 0xFFFFFF, 50); }
            let hov = hit(mx, my, ix, iy - 4, isz, isz + 8) && !self.launcher_open_hit(mx, my);
            let grow = if hov { 6 } else { 0 };
            ui::icon(s, AppKind::Program.icon(), ix - grow / 2, iy - grow - 2 * (hov as i32), isz + grow, acc, hov);
            let wide = Some(wi) == top;
            let bw = if wide { 16 } else { 5 };
            let bx = ix + isz / 2 - bw / 2;
            s.round_rect_a(bx - 2, dy + dh - 8, bw + 4, 7, 3, acc, 60);
            s.round_rect(bx, dy + dh - 6, bw, 3, 1, if wide { acc } else { 0xFFFFFF });
            if hov && !self.launcher && !self.gallery {
                let full = self.wins[wi].app.title().unwrap_or("Programm");
                let label: String = full.chars().take(40).collect();
                let tw = crate::font::width(&label, 13, true) + 24;
                let tx = ix + isz / 2 - tw / 2;
                ui::glass_a(s, tx, dy - 40, tw, 28, 14, acc, false, 220);
                crate::font::draw(s, tx + 12, dy - 34, &label, 13, true, TEXT);
            }
        }

        // 6. Startmenue
        if self.launcher {
            let (lx, ly, lw, lh) = self.launcher_rect();
            ui::glass_a(s, lx, ly, lw, lh, 16, acc, true, 232);
            ui::logo(s, lx + 34, ly + 34, 18, acc);
            s.ttext(lx + 64, ly + 14, "RostOS", Font::Big, TEXT);
            s.ttext(lx + 64, ly + 42, prefs::VERSION, Font::Small, TEXT_DIM);
            // Suchfeld
            s.round_rect_a(lx + 12, ly + 66, lw - 24, 32, 10, 0xFFFFFF, 18);
            s.round_outline(lx + 12, ly + 66, lw - 24, 32, 10, if self.search.is_empty() { 0xFFFFFF } else { acc }, if self.search.is_empty() { 36 } else { 200 });
            s.ring(lx + 30, ly + 80, 5, TEXT_DIM, 255);
            s.line(lx + 34, ly + 84, lx + 38, ly + 88, TEXT_DIM);
            if self.search.is_empty() {
                crate::font::draw(s, lx + 46, ly + 73, "Tippen zum Suchen …", 14, false, TEXT_DIM);
            } else {
                let tw = crate::font::draw(s, lx + 46, ly + 73, &self.search, 14, false, TEXT);
                if (self.sys.frame / 30) % 2 == 0 { s.rect(lx + 47 + tw, ly + 74, 2, 17, acc); }
            }
            let entries = self.launcher_entries();
            if entries.is_empty() {
                crate::font::draw(s, lx + 18, ly + 116, "Nichts gefunden", 14, false, TEXT_DIM);
            }
            let row = self.launcher_row();
            let isz = 24.min(row - 2);
            let mut y = ly + 108;
            for (k, e) in entries.iter().enumerate() {
                let first_hit = !self.search.is_empty() && k == 0;
                match e {
                    LaunchEntry::Header(t) => {
                        if t.is_empty() {
                            s.rect_a(lx + 16, y + row / 2, lw - 32, 1, acc, 70);
                        } else {
                            crate::font::draw(s, lx + 18, y + (row - 13) / 2, t, 11, true, TEXT_DIM);
                        }
                        y += row;
                    }
                    LaunchEntry::Item(ic, name, _) => {
                        let hov = hit(mx, my, lx + 8, y, lw - 16, row - 2) || first_hit;
                        if hov {
                            s.round_rect_a(lx + 8, y, lw - 16, row - 2, 8, 0xFFFFFF, 26);
                            s.round_rect(lx + 8, y + 4, 3, row - 10, 1, acc);
                        }
                        ui::icon(s, *ic, lx + 17 + (24 - isz) / 2, y + (row - 2 - isz) / 2, isz, acc, hov);
                        s.ttext(lx + 54, y + (row - 20) / 2, name, Font::Small, TEXT);
                        y += row;
                    }
                }
            }
        }

        // 7. Widget-Galerie
        if self.gallery {
            let (gx, gy, gw, gh) = self.gallery_rect();
            ui::glass_a(s, gx, gy, gw, gh, 16, acc, true, 232);
            s.ttext(gx + 18, gy + 14, "Widget hinzufügen", Font::Normal, TEXT);
            for (i, (_, name, desc)) in widgets::ALL.iter().enumerate() {
                let y = gy + 44 + i as i32 * 60;
                let hov = hit(mx, my, gx + 10, y, gw - 20, 54);
                s.round_rect_a(gx + 10, y, gw - 20, 54, 10, if hov { acc } else { 0x111830 }, if hov { 60 } else { 200 });
                s.ttext(gx + 22, y + 8, name, Font::Small, TEXT);
                s.ttext(gx + 22, y + 28, desc, Font::Small, TEXT_DIM);
                s.circle_a(gx + gw - 36, y + 27, 13, acc, if hov { 255 } else { 120 });
                s.rect(gx + gw - 42, y + 26, 13, 3, 0x05060A);
                s.rect(gx + gw - 37, y + 21, 3, 13, 0x05060A);
            }
        }

        // 7b. Mitteilungszentrale: Kalender + Verlauf
        if self.center {
            let (cx, cy, cw, ch) = self.center_rect();
            ui::glass_a(s, cx, cy, cw, ch, 16, acc, true, 240);
            let t = self.sys.time;
            let mut y = t.year as i32;
            let mut m = t.month as i32 - 1 + self.cal_off;
            y += m.div_euclid(12);
            m = m.rem_euclid(12);
            let title = alloc::format!("{} {}", rtc::MONTHS[m as usize], y);
            let tw = crate::font::width(&title, 17, true);
            crate::font::draw(s, cx + (cw - tw) / 2, cy + 16, &title, 17, true, TEXT);
            for (bx, l) in [(cx + 16, "<"), (cx + cw - 44, ">")] {
                let hov = hit(mx, my, bx, cy + 12, 28, 26);
                s.round_rect_a(bx, cy + 12, 28, 26, 6, acc, if hov { 90 } else { 30 });
                crate::font::draw(s, bx + 10, cy + 15, l, 15, true, TEXT);
            }
            let gx = cx + 22;
            let cellw = (cw - 44) / 7;
            for (k, d) in rtc::WEEKDAYS.iter().enumerate() {
                crate::font::draw(s, gx + k as i32 * cellw + cellw / 2 - 8, cy + 50, d, 12, true, TEXT_DIM);
            }
            let first = rtc::weekday(y as u16, (m + 1) as u8, 1) as i32;
            let days = rtc::days_in_month(y as u16, (m + 1) as u8) as i32;
            for d in 1..=days {
                let idx = first + d - 1;
                let (col, row) = (idx % 7, idx / 7);
                let x = gx + col * cellw;
                let yy = cy + 72 + row * 30;
                let today = self.cal_off == 0 && d == t.day as i32;
                if today { s.circle(x + cellw / 2, yy + 9, 13, acc); }
                let txt = alloc::format!("{}", d);
                let w2 = crate::font::width(&txt, 14, today);
                crate::font::draw(s, x + (cellw - w2) / 2, yy + 1, &txt, 14, today, if today { 0x05060A } else if col >= 5 { TEXT_DIM } else { TEXT });
            }
            let ly = cy + 72 + 6 * 30 + 10;
            s.rect_a(cx + 16, ly, cw - 32, 1, acc, 70);
            crate::font::draw(s, cx + 18, ly + 12, "Mitteilungen", 14, true, acc);
            let max = ((ch - (ly - cy) - 90) / 40).max(0) as usize;
            if self.sys.history.is_empty() {
                crate::font::draw(s, cx + 18, ly + 40, "Keine Mitteilungen", 13, false, TEXT_DIM);
            }
            for (k, (time, msg)) in self.sys.history.iter().rev().take(max).enumerate() {
                let yy = ly + 38 + k as i32 * 40;
                s.round_rect_a(cx + 12, yy - 4, cw - 24, 36, 8, 0xFFFFFF, 10);
                crate::font::draw(s, cx + 22, yy + 5, time, 12, true, acc);
                let mut t2 = msg.clone();
                while crate::font::width(&t2, 13, false) > cw - 90 && !t2.is_empty() { t2.pop(); }
                crate::font::draw(s, cx + 66, yy + 4, &t2, 13, false, TEXT);
            }
            if !self.sys.history.is_empty() {
                ui::button(s, cx + cw - 120, cy + ch - 40, 104, 28, "Löschen", acc, hit(mx, my, cx + cw - 120, cy + ch - 40, 104, 28), false);
            }
        }

        // 8. Benachrichtigungen
        let now = ticks();
        for (i, (msg, until)) in self.sys.toasts.iter().enumerate() {
            let fade = ((*until as i64 - now as i64).clamp(0, 400) * 255 / 400) as u32;
            let tw = (Screen::twidth(msg, Font::Small) + 40).min(w - 20);
            let x = w - tw - 12;
            let y = TOP + 12 + i as i32 * 46;
            if fade > 60 {
                ui::glass(s, x, y, tw, 38, 10, acc, true);
                s.circle(x + 16, y + 19, 4, acc);
                s.ttext_a(x + 28, y + 10, msg, Font::Small, TEXT, fade);
            }
        }

        // 9. Mauszeiger
        ui::cursor(s, mx, my, acc);
        // 10. Nachtlicht
        self.night(s);
        // Dock ein-/ausblenden
        let want = if prefs::DOCK_AUTOHIDE.load(core::sync::atomic::Ordering::Relaxed) && !self.launcher && !self.gallery {
            let (_, _, _, dh) = self.dock_layout();
            if my >= h - 6 || (self.dock_hide < 0.5 && my >= h - dh - 30) { 0.0 } else { 1.0 }
        } else { 0.0 };
        self.dock_hide += (want - self.dock_hide) * 0.25;
        if (want - self.dock_hide).abs() < 0.01 { self.dock_hide = want; }
    }

    fn night(&self, s: &mut Screen) {
        if prefs::night_active(prefs::shift_hour(self.sys.time.hour)) {
            s.warm_filter(prefs::NIGHT_STRENGTH.load(core::sync::atomic::Ordering::Relaxed));
        }
    }

    fn launcher_open_hit(&self, mx: i32, my: i32) -> bool {
        if !self.launcher { return false; }
        let (lx, ly, lw, lh) = self.launcher_rect();
        hit(mx, my, lx, ly, lw, lh)
    }
}
