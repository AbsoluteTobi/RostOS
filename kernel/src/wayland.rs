//! Eingebauter Wayland-Fenstermanager (Compositor).
//!
//! Linux-Programme mit Fenstern (z. B. weston-simple-shm, später GTK/SDL-Programme) verbinden
//! sich über den Unix-Socket /run/wayland-0. Dieser Kernel-Task spricht das Wayland-Protokoll:
//! Oberflächen (wl_surface), Bildpuffer im geteilten Speicher (wl_shm) und Fenster (xdg_shell).
//! Jede Oberflaeche behaelt ihr eigenes Bild. Ein Fenster setzt sich zusammen aus seiner Haupt-
//! Oberflaeche, deren Unterflaechen (wl_subsurface: darin zeichnet z. B. Firefox die Seite) und
//! den Aufklappmenues (xdg_popup). Neu gemischt wird nur der geaenderte Bereich; das Ergebnis
//! landet in `WINDOWS`, der Desktop zeigt es als normales RostOS-Fenster.

use alloc::collections::{BTreeMap, VecDeque};
use alloc::string::String;
use alloc::vec::Vec;
use alloc::vec;
use core::sync::atomic::{AtomicBool, Ordering};

use crate::linux::{self, OpenFile};

// ------------------------------------------------------------ geteilter Zustand mit dem Desktop

/// Ein Fenster eines Wayland-Programms
pub struct WlWindow {
    pub key: u64,
    pub title: String,
    pub w: i32,
    pub h: i32,
    /// fertiges Bild (ARGB, Farben mit Alpha vormultipliziert, w*h)
    pub pixels: Vec<u32>,
    /// seit dem letzten Abholen geaenderter Bereich
    pub dirty: Rect,
    /// zaehlt hoch bei jedem neuen Bild
    pub frame: u64,
    /// Programm hat das Fenster geschlossen
    pub gone: bool,
    /// Desktop moechte schliessen (Klick auf X)
    pub close_req: bool,
    /// gewuenschte Groesse vom Desktop (maximieren), 0 = egal
    pub want: (i32, i32),
    /// Eingaben vom Desktop an das Programm
    pub input: VecDeque<WlInput>,
    /// Wunsch des Programms an den Desktop (aus der eigenen Titelleiste): 1 verschieben,
    /// 2 maximieren, 3 nicht mehr maximieren, 4 minimieren
    pub req: u8,
    /// vom Desktop maximiert (wird dem Programm im configure mitgeteilt)
    pub maxed: bool,
}

/// Rechteck: links, oben, rechts, unten (rechts/unten ausschliesslich)
#[derive(Clone, Copy, PartialEq)]
pub struct Rect(pub i32, pub i32, pub i32, pub i32);
impl Rect {
    pub const EMPTY: Rect = Rect(0, 0, 0, 0);
    /// alles (wird spaeter auf die Bildgroesse beschnitten)
    pub const ALL: Rect = Rect(-1 << 20, -1 << 20, 1 << 20, 1 << 20);
    pub fn empty(&self) -> bool { self.0 >= self.2 || self.1 >= self.3 }
    pub fn union(self, o: Rect) -> Rect {
        if self.empty() { o } else if o.empty() { self } else { Rect(self.0.min(o.0), self.1.min(o.1), self.2.max(o.2), self.3.max(o.3)) }
    }
    pub fn cut(self, o: Rect) -> Rect { Rect(self.0.max(o.0), self.1.max(o.1), self.2.min(o.2), self.3.min(o.3)) }
    fn shift(self, x: i32, y: i32) -> Rect { Rect(self.0 + x, self.1 + y, self.2 + x, self.3 + y) }
    fn has(&self, x: i32, y: i32) -> bool { x >= self.0 && y >= self.1 && x < self.2 && y < self.3 }
}

#[derive(Clone, Copy)]
pub enum WlInput {
    Enter(i32, i32),
    Leave,
    Motion(i32, i32),
    /// Linux-Tastencode (0x110 links, 0x111 rechts, 0x112 Mitte), gedrueckt?
    Button(u32, bool),
    Scroll(i32),
    Key(u32, bool),
    /// Umschalttasten (xkb: 1 Shift, 4 Strg, 8 Alt, 0x80 AltGr): gehalten, eingerastet
    Mods(u32, u32),
    Focus(bool),
}

static LOCK: AtomicBool = AtomicBool::new(false);
static mut WINDOWS: Vec<WlWindow> = Vec::new();
/// neue Fenster, die der Desktop noch nicht geoeffnet hat
static mut NEW: Vec<u64> = Vec::new();

pub fn with<R>(f: impl FnOnce(&mut Vec<WlWindow>, &mut Vec<u64>) -> R) -> R {
    let mut n = 0;
    while LOCK.compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed).is_err() {
        core::hint::spin_loop();
        n += 1;
        // der Besitzer wurde wohl gerade unterbrochen: Rechenzeit abgeben statt weiterzudrehen
        if n % 2000 == 0 { crate::sched::yield_now(); }
    }
    let r = unsafe { f(&mut *core::ptr::addr_of_mut!(WINDOWS), &mut *core::ptr::addr_of_mut!(NEW)) };
    LOCK.store(false, Ordering::Release);
    r
}

/// Fuer den Desktop: neu erschienene Fenster abholen
pub fn take_new() -> Vec<u64> { with(|_, n| core::mem::take(n)) }

// ------------------------------------------------------------ Protokoll

#[derive(Clone)]
enum Obj {
    Display,
    Registry,
    Callback,
    Compositor,
    Region,
    Shm,
    Pool { file: usize, size: usize },
    Buffer { file: usize, off: usize, w: i32, h: i32, stride: i32, fmt: u32 },
    Surface,
    WmBase,
    Positioner(Place),
    Popup,
    Subsurface { surf: u32 },
    XdgSurface { surface: u32, toplevel: Option<u32>, configured: bool },
    Toplevel { xdg: u32, key: u64 },
    Seat,
    Pointer,
    Keyboard,
    Output,
    Subcompositor,
    DataDeviceManager,
    /// Zwischenablage: Angebot eines Programms (Formate stehen in Client.sources), Geraet, Angebot
    /// an ein anderes Programm (mit der Nummer der Zwischenablage, zu der es gehoert)
    DataSource,
    DataDevice,
    DataOffer(u64),
    DecoManager,
    KdeDecoManager,
    KdeDeco,
    TextInputMgr,
    /// zxdg_toplevel_decoration_v1 zum Fenster (Toplevel-Objekt)
    Decoration { toplevel: u32 },
    /// Objekte ohne eigene Bedeutung, die nur zerstoert werden koennen (Opcode der destroy-Anfrage)
    Stub(u16),
    Unknown,
}

/// Eine Oberflaeche mit ihrem uebernommenen Bild
#[derive(Default)]
struct Surf {
    /// angehaengter Puffer fuer das naechste commit (Some(0) = Bild wegnehmen)
    pending: Option<u32>,
    damage: Vec<Rect>,
    frames: Vec<u32>,
    /// zugehoerige xdg_surface
    xdg: Option<u32>,
    img: Option<Img>,
    /// Bereich, der Mausklicks annimmt (None = alles)
    input: Option<Vec<(bool, Rect)>>,
    pend_input: Option<Option<Vec<(bool, Rect)>>>,
    /// Unterflaeche von ... an Position
    parent: Option<u32>,
    pos: (i32, i32),
    /// Unterflaechen unter und ueber dieser (von unten nach oben)
    below: Vec<u32>,
    above: Vec<u32>,
}

struct Img { w: i32, h: i32, px: Vec<u32> }

/// Wo ein Menue erscheinen soll (xdg_positioner)
#[derive(Clone, Copy, Default)]
struct Place { w: i32, h: i32, a: (i32, i32, i32, i32), anchor: u32, gravity: u32, adjust: u32, off: (i32, i32) }

impl Place {
    /// Lage relativ zum Elternfenster; (bx, by, bw, bh) = erlaubter Bereich
    fn solve(&self, b: Rect) -> (i32, i32, i32, i32) {
        let side = |v: u32| (match v { 3 | 5 | 6 => -1, 4 | 7 | 8 => 1, _ => 0 }, match v { 1 | 5 | 7 => -1, 2 | 6 | 8 => 1, _ => 0 });
        let (ah, av) = side(self.anchor);
        let (gh, gv) = side(self.gravity);
        // eine Achse: Ankerkante, Richtung, Verschiebung
        let axis = |start: i32, len: i32, size: i32, a: i32, g: i32, off: i32| -> i32 {
            let p = match a { -1 => start, 1 => start + len, _ => start + len / 2 };
            off + match g { -1 => p - size, 1 => p, _ => p - size / 2 }
        };
        let place = |start: i32, len: i32, size: i32, a: i32, g: i32, off: i32, lo: i32, hi: i32, flip: bool| -> (i32, i32) {
            let mut p = axis(start, len, size, a, g, off);
            if (p < lo || p + size > hi) && flip {
                let q = axis(start, len, size, -a, -g, -off);
                if q >= lo && q + size <= hi { p = q; }
            }
            // immer ganz ins Fenster schieben: ausserhalb waere das Menue nicht zu sehen
            let size = size.min((hi - lo).max(1));
            (p.min(hi - size).max(lo), size)
        };
        let (x, w) = place(self.a.0, self.a.2, self.w, ah, gh, self.off.0, b.0, b.2, self.adjust & 4 != 0);
        let (y, h) = place(self.a.1, self.a.3, self.h, av, gv, self.off.1, b.1, b.3, self.adjust & 8 != 0);
        (x, y, w, h)
    }
}

struct Popup { id: u32, xdg: u32, surf: u32, parent: u32, x: i32, y: i32, w: i32, h: i32, grab: bool, configured: bool }

const GLOBALS: [(&str, u32); 10] = [
    ("wl_compositor", 4),
    ("wl_shm", 1),
    ("xdg_wm_base", 2),
    ("wl_seat", 5),
    ("wl_output", 3),
    ("wl_subcompositor", 1),
    ("wl_data_device_manager", 3),
    // Rahmen zeichnet RostOS: Programme lassen ihre eigene Titelleiste weg
    ("zxdg_decoration_manager_v1", 1),
    // Texteingabe (Eingabemethoden): nur vorhanden, Tasten kommen normal ueber wl_keyboard
    ("zwp_text_input_manager_v1", 1),
    // dasselbe wie zxdg_decoration, aber fuer GTK-Programme (Firefox), die nur dieses kennen
    ("org_kde_kwin_server_decoration_manager", 1),
];

/// Wuensche an die gemeinsame Zwischenablage; der Fenstermanager erledigt sie nach dem Programm
enum ClipReq { Set(u32), Gone(u32), Receive(u64, String, OpenFile) }

/// Was gerade kopiert ist. Der Inhalt bleibt beim Programm und wird erst beim Einfuegen geholt.
#[derive(Default)]
struct Clip { seq: u64, owner: u64, source: u32, mimes: Vec<String> }

struct Client {
    /// eindeutige Nummer des Programms
    uid: u64,
    /// Formate je wl_data_source
    sources: BTreeMap<u32, Vec<String>>,
    devices: Vec<u32>,
    clip_req: Vec<ClipReq>,
    /// Stand der Zwischenablage, den das Programm kennt
    clip_seen: u64,
    /// naechste vom Fenstermanager vergebene Objektnummer
    next_id: u32,
    rx: usize,
    tx: usize,
    inbuf: Vec<u8>,
    fds: VecDeque<OpenFile>,
    objs: BTreeMap<u32, Obj>,
    /// erhaltene Dateien fuer Pools (Index = Pool-Datei)
    /// mit Anzahl der Pools und Puffer, die sie benutzen
    files: Vec<Option<(OpenFile, u32)>>,
    surfs: BTreeMap<u32, Surf>,
    regions: BTreeMap<u32, Vec<(bool, Rect)>>,
    popups: Vec<Popup>,
    /// neu zu mischende Bereiche je Fenster
    dirty: BTreeMap<u64, Rect>,
    outputs: Vec<u32>,
    serial: u32,
    out: Vec<u8>,
    /// Dateien, die mit der naechsten Sendung mitgehen (z. B. Tastaturbelegung)
    out_fds: Vec<OpenFile>,
    /// Oberflaechen, die nach dem naechsten Bild einen frame-callback bekommen
    pending_frames: Vec<u32>,
    /// (Objekt, Version)
    pointers: Vec<(u32, u32)>,
    keyboards: Vec<u32>,
    /// Version, mit der wl_seat gebunden wurde (je Objekt)
    seats: BTreeMap<u32, u32>,
    /// Oberflaeche unter der Maus und mit der Tastatur
    pfocus: Option<u32>,
    kfocus: Option<u32>,
    /// gedrueckte Maustasten: solange bleibt die Maus bei derselben Oberflaeche
    pdown: u32,
    mouse: (i32, i32),
    mods: (u32, u32),
    /// sichtbarer Fensterbereich je xdg_surface (ohne den Schatten, den das Programm selbst zeichnet)
    geom: BTreeMap<u32, (i32, i32, i32, i32)>,
    dead: bool,
}

struct Msg<'a> { d: &'a [u8], o: usize }
impl<'a> Msg<'a> {
    fn u32(&mut self) -> u32 {
        let v = self.d.get(self.o..self.o + 4).map_or(0, |b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
        self.o += 4;
        v
    }
    fn i32(&mut self) -> i32 { self.u32() as i32 }
    /// x, y, Breite, Hoehe (Programme schicken gern i32::MAX fuer "alles")
    fn rect(&mut self) -> Rect {
        let (x, y, w, h) = (self.i32(), self.i32(), self.i32(), self.i32());
        let (x, y) = (x.clamp(-1 << 20, 1 << 20), y.clamp(-1 << 20, 1 << 20));
        Rect(x, y, x + w.clamp(0, 1 << 20), y + h.clamp(0, 1 << 20))
    }
    fn string(&mut self) -> String {
        let n = self.u32() as usize;
        let s = self.d.get(self.o..self.o + n.saturating_sub(1)).map(|b| String::from_utf8_lossy(b).into_owned()).unwrap_or_default();
        self.o += (n + 3) & !3;
        s
    }
}

/// Nachricht bauen: Objekt, Ereignis-Nummer, Argumente (schon kodiert)
fn ev(c: &mut Client, obj: u32, op: u16, args: &[u8]) {
    let size = 8 + args.len();
    c.out.extend_from_slice(&obj.to_le_bytes());
    c.out.extend_from_slice(&(((size as u32) << 16) | op as u32).to_le_bytes());
    c.out.extend_from_slice(args);
}

struct A(Vec<u8>);
impl A {
    fn new() -> A { A(Vec::new()) }
    fn u(mut self, v: u32) -> A { self.0.extend_from_slice(&v.to_le_bytes()); self }
    fn i(self, v: i32) -> A { self.u(v as u32) }
    fn s(mut self, t: &str) -> A {
        let n = t.len() + 1;
        self.0.extend_from_slice(&(n as u32).to_le_bytes());
        self.0.extend_from_slice(t.as_bytes());
        self.0.push(0);
        while self.0.len() % 4 != 0 { self.0.push(0); }
        self
    }
    fn arr(mut self, a: &[u8]) -> A {
        self.0.extend_from_slice(&(a.len() as u32).to_le_bytes());
        self.0.extend_from_slice(a);
        while self.0.len() % 4 != 0 { self.0.push(0); }
        self
    }
}

fn new_window(key: u64, title: String) -> WlWindow {
    WlWindow { key, title, w: 0, h: 0, pixels: Vec::new(), dirty: Rect::EMPTY, frame: 0, gone: false, close_req: false, want: (0, 0), input: VecDeque::new(), req: 0, maxed: false }
}

static NEXT_KEY: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(1);

fn now_ms() -> u32 { crate::idt::ticks() as u32 }

impl Client {
    fn next_serial(&mut self) -> u32 { self.serial = self.serial.wrapping_add(1); self.serial }

    fn delete(&mut self, id: u32) {
        if let Some(Obj::Pool { file, .. } | Obj::Buffer { file, .. }) = self.objs.remove(&id) { self.unref_file(file); }
        ev(self, 1, 1, &A::new().u(id).0);
    }

    /// Pool oder Puffer weg: Datei schliessen, sobald niemand sie mehr braucht
    fn unref_file(&mut self, k: usize) {
        let Some(e) = self.files.get_mut(k) else { return };
        if let Some(x) = e { x.1 -= 1; if x.1 > 0 { return; } }
        if let Some((fl, _)) = e.take() { linux::k_close_file(fl); }
    }

    fn error(&mut self, obj: u32, code: u32, msg: &str) {
        ev(self, 1, 0, &A::new().u(obj).u(code).s(msg).0);
        crate::klog::log(&alloc::format!("Wayland: Programm getrennt (Fehler bei Objekt {}: {})", obj, msg));
        self.dead = true;
    }

    fn handle(&mut self, id: u32, op: u16, m: &mut Msg) {
        let Some(obj) = self.objs.get(&id).cloned() else { return };
        match obj {
            Obj::Display => match op {
                0 => { // sync
                    let cb = m.u32();
                    ev(self, cb, 0, &A::new().u(self.serial).0);
                    ev(self, 1, 1, &A::new().u(cb).0);
                }
                1 => { // get_registry
                    let r = m.u32();
                    self.objs.insert(r, Obj::Registry);
                    for (k, (name, ver)) in GLOBALS.iter().enumerate() {
                        ev(self, r, 0, &A::new().u(k as u32 + 1).s(name).u(*ver).0);
                    }
                }
                _ => {}
            },
            Obj::Registry => if op == 0 { // bind(name, interface, version, new_id)
                let name = m.u32();
                let _iface = m.string();
                let ver = m.u32();
                let nid = m.u32();
                let o = match name {
                    1 => Obj::Compositor,
                    2 => {
                        // unterstuetzte Pixelformate: ARGB8888, XRGB8888
                        ev(self, nid, 0, &A::new().u(0).0);
                        ev(self, nid, 0, &A::new().u(1).0);
                        Obj::Shm
                    }
                    3 => Obj::WmBase,
                    4 => {
                        // Faehigkeiten: Zeiger (1) + Tastatur (2); Name ab v2
                        ev(self, nid, 0, &A::new().u(3).0);
                        if ver >= 2 { ev(self, nid, 1, &A::new().s("seat0").0); }
                        self.seats.insert(nid, ver);
                        Obj::Seat
                    }
                    5 => {
                        let (w, h) = { let b = crate::boot_info(); (b.width as i32, b.height as i32) };
                        // geometry, mode, (scale, done ab v2)
                        ev(self, nid, 0, &A::new().i(0).i(0).i(600).i(340).i(0).s("RostOS").s("Bildschirm").i(0).0);
                        ev(self, nid, 1, &A::new().u(3).i(w).i(h).i(60000).0);
                        if ver >= 2 { ev(self, nid, 3, &A::new().i(1).0); ev(self, nid, 2, &[]); }
                        self.outputs.push(nid);
                        Obj::Output
                    }
                    6 => Obj::Subcompositor,
                    7 => Obj::DataDeviceManager,
                    8 => Obj::DecoManager,
                    9 => Obj::TextInputMgr,
                    10 => { ev(self, nid, 0, &A::new().u(2).0); Obj::KdeDecoManager } // default_mode: Rahmen vom System
                    _ => Obj::Unknown,
                };
                self.objs.insert(nid, o);
            },
            Obj::Compositor => match op {
                0 => { let s = m.u32(); self.objs.insert(s, Obj::Surface); self.surfs.insert(s, Surf::default()); }
                1 => { let r = m.u32(); self.objs.insert(r, Obj::Region); self.regions.insert(r, Vec::new()); }
                _ => {}
            },
            Obj::Region => match op {
                0 => { self.regions.remove(&id); self.delete(id); }
                1 | 2 => { // add, subtract
                    let q = m.rect();
                    if let Some(v) = self.regions.get_mut(&id) { v.push((op == 1, q)); }
                }
                _ => {}
            },
            Obj::Shm => if op == 0 { // create_pool(new_id, fd, size)
                let nid = m.u32();
                let size = m.i32().max(0) as usize;
                match self.fds.pop_front() {
                    Some(fl) => {
                        let k = self.files.iter().position(|f| f.is_none()).unwrap_or(self.files.len());
                        if k == self.files.len() { self.files.push(None); }
                        self.files[k] = Some((fl, 1));
                        self.objs.insert(nid, Obj::Pool { file: k, size });
                    }
                    None => self.error(id, 2, "create_pool ohne Datei"),
                }
            },
            Obj::Pool { file, .. } => match op {
                0 => { // create_buffer
                    let nid = m.u32();
                    let off = m.i32().max(0) as usize;
                    let (w, h, stride, fmt) = (m.i32(), m.i32(), m.i32(), m.u32());
                    // Datei direkt merken: der Pool wird oft gleich danach zerstoert
                    if let Some(Some(f)) = self.files.get_mut(file) { f.1 += 1; }
                    self.objs.insert(nid, Obj::Buffer { file, off, w, h, stride, fmt });
                }
                1 => { self.delete(id); }
                2 => { let size = m.i32().max(0) as usize; self.objs.insert(id, Obj::Pool { file, size }); }
                _ => {}
            },
            Obj::Buffer { .. } => if op == 0 { self.delete(id); },
            Obj::Surface => {
                match op {
                    0 => { self.drop_surface(id); return; }
                    6 => { self.commit(id); return; }
                    _ => {}
                }
                let region = if op == 5 { let r = m.u32(); self.regions.get(&r).cloned() } else { None };
                let Some(s) = self.surfs.get_mut(&id) else { return };
                match op {
                    1 => s.pending = Some(m.u32()),
                    // Massstab ist immer 1: Oberflaechen- und Pufferkoordinaten sind gleich
                    2 | 9 => { let q = m.rect(); if s.damage.len() < 32 { s.damage.push(q); } else { s.damage[0] = s.damage[0].union(q); } }
                    3 => { let cb = m.u32(); s.frames.push(cb); self.objs.insert(cb, Obj::Callback); }
                    5 => s.pend_input = Some(region),
                    _ => {}
                }
            }
            Obj::WmBase => match op {
                0 => self.delete(id),
                1 => { let p = m.u32(); self.objs.insert(p, Obj::Positioner(Place::default())); }
                2 => { // get_xdg_surface(new_id, surface)
                    let nid = m.u32();
                    let surf = m.u32();
                    self.objs.insert(nid, Obj::XdgSurface { surface: surf, toplevel: None, configured: false });
                    if let Some(s) = self.surfs.get_mut(&surf) { s.xdg = Some(nid); }
                }
                _ => {} // pong
            },
            Obj::Positioner(mut p) => {
                match op {
                    0 => { self.delete(id); return; }
                    1 => { p.w = m.i32().clamp(1, 8192); p.h = m.i32().clamp(1, 8192); }
                    2 => p.a = (m.i32(), m.i32(), m.i32(), m.i32()),
                    3 => p.anchor = m.u32(),
                    4 => p.gravity = m.u32(),
                    5 => p.adjust = m.u32(),
                    6 => p.off = (m.i32(), m.i32()),
                    _ => {}
                }
                self.objs.insert(id, Obj::Positioner(p));
            }
            Obj::Popup => match op {
                0 => { self.drop_popup(id); self.delete(id); }
                1 => if let Some(p) = self.popups.iter_mut().find(|p| p.id == id) { p.grab = true; }, // grab
                _ => {}
            },
            Obj::Subsurface { surf } => match op {
                0 => { self.unlink(surf); self.delete(id); }
                1 => { // set_position
                    let q = (m.i32(), m.i32());
                    if self.surfs.get(&surf).map_or(false, |s| s.pos != q) {
                        self.touch(surf);
                        if let Some(s) = self.surfs.get_mut(&surf) { s.pos = q; }
                        self.touch(surf);
                    }
                }
                2 | 3 => { let sib = m.u32(); self.restack(surf, sib, op == 2); }
                _ => {} // sync/desync: Bilder werden immer sofort uebernommen
            },
            Obj::XdgSurface { surface, toplevel, .. } => match op {
                0 => { if let Some(s) = self.surfs.get_mut(&surface) { s.xdg = None; } self.geom.remove(&id); self.delete(id); }
                1 => { // get_toplevel
                    let nid = m.u32();
                    let key = NEXT_KEY.fetch_add(1, Ordering::Relaxed);
                    self.objs.insert(nid, Obj::Toplevel { xdg: id, key });
                    self.objs.insert(id, Obj::XdgSurface { surface, toplevel: Some(nid), configured: false });
                    with(|ws, _| ws.push(new_window(key, String::from("Linux-Programm"))));
                }
                2 => { // get_popup(new_id, parent, positioner)
                    let (nid, parent, pos) = (m.u32(), m.u32(), m.u32());
                    let Some(Obj::Positioner(p)) = self.objs.get(&pos).cloned() else { self.error(id, 5, "Menue ohne Positioner"); return };
                    // erlaubter Bereich: das Hauptfenster, gesehen vom Elternfenster aus
                    let b = self.origin(parent).map_or(Rect(0, 0, 4096, 4096), |(key, x, y)| {
                        let (w, h) = with(|ws, _| ws.iter().find(|w| w.key == key).map_or((4096, 4096), |w| (w.w, w.h)));
                        Rect(-x, -y, w - x, h - y)
                    });
                    let (x, y, w, h) = p.solve(b);
                    self.objs.insert(nid, Obj::Popup);
                    self.popups.push(Popup { id: nid, xdg: id, surf: surface, parent, x, y, w, h, grab: false, configured: false });
                }
                3 => { // set_window_geometry(x, y, w, h)
                    let g = (m.i32(), m.i32(), m.i32(), m.i32());
                    let old = self.geom.get(&id).copied();
                    if g.2 > 0 && g.3 > 0 { self.geom.insert(id, g); } else { self.geom.remove(&id); }
                    if old != Some(g) { self.touch_all(surface); }
                }
                4 => { // ack_configure
                    self.objs.insert(id, Obj::XdgSurface { surface, toplevel, configured: true });
                }
                _ => {}
            },
            Obj::Toplevel { key, .. } => match op {
                0 => { with(|ws, _| if let Some(w) = ws.iter_mut().find(|w| w.key == key) { w.gone = true; }); self.delete(id); }
                2 => { let t = m.string(); with(|ws, _| if let Some(w) = ws.iter_mut().find(|w| w.key == key) { w.title = t; }); }
                // move, set_maximized, unset_maximized, set_minimized
                // resize(seat, serial, edges): 16 | Kanten (2 unten, 8 rechts)
                6 => {
                    let (_seat, _serial, edges) = (m.u32(), m.u32(), m.u32());
                    with(|ws, _| if let Some(w) = ws.iter_mut().find(|w| w.key == key) { w.req = 16 | (edges as u8 & 15); });
                }
                5 | 9 | 10 | 13 => {
                    let r = match op { 5 => 1, 9 => 2, 10 => 3, _ => 4 };
                    with(|ws, _| if let Some(w) = ws.iter_mut().find(|w| w.key == key) { w.req = r; });
                }
                _ => {}
            },
            Obj::Seat => match op {
                0 => { // get_pointer
                    let p = m.u32();
                    let ver = self.seats.get(&id).copied().unwrap_or(1);
                    self.objs.insert(p, Obj::Pointer);
                    self.pointers.push((p, ver));
                    if let Some((f, x, y)) = self.pfocus.and_then(|f| self.locate(f).map(|l| (f, self.mouse.0 - l.1, self.mouse.1 - l.2))) {
                        let s = self.next_serial();
                        ev(self, p, 0, &A::new().u(s).u(f).i(x * 256).i(y * 256).0);
                        if ver >= 5 { ev(self, p, 5, &[]); }
                    }
                }
                1 => { // get_keyboard
                    let k = m.u32();
                    let ver = self.seats.get(&id).copied().unwrap_or(1);
                    self.objs.insert(k, Obj::Keyboard);
                    self.keyboards.push(k);
                    self.send_keymap(k);
                    if ver >= 4 { ev(self, k, 5, &A::new().i(30).i(450).0); } // Wiederholung: 30 je s nach 450 ms
                    if let Some(f) = self.kfocus { self.key_enter(k, f); }
                }
                2 => { let t = m.u32(); self.objs.insert(t, Obj::Unknown); }
                3 => { self.seats.remove(&id); self.delete(id); }
                _ => {}
            },
            Obj::Pointer | Obj::Keyboard => if op == 1 || (matches!(obj, Obj::Keyboard) && op == 0) {
                self.pointers.retain(|p| p.0 != id);
                self.keyboards.retain(|&k| k != id);
                self.delete(id);
            },
            Obj::Output => if op == 0 { self.outputs.retain(|&o| o != id); self.delete(id); },
            Obj::Subcompositor => match op {
                0 => self.delete(id),
                1 => { // get_subsurface(new_id, surface, parent)
                    let (n, surf, parent) = (m.u32(), m.u32(), m.u32());
                    // Schleifen verhindern (eine Flaeche kann nicht ihr eigener Vorfahr sein)
                    let mut up = Some(parent);
                    while let Some(u) = up { if u == surf { self.error(id, 0, "Unterflaeche im Kreis"); return; } up = self.surfs.get(&u).and_then(|s| s.parent); }
                    self.unlink(surf);
                    if let Some(p) = self.surfs.get_mut(&parent) { p.above.push(surf); } else { return; }
                    if let Some(s) = self.surfs.get_mut(&surf) { s.parent = Some(parent); s.pos = (0, 0); }
                    self.objs.insert(n, Obj::Subsurface { surf });
                }
                _ => {}
            },
            Obj::DataDeviceManager => match op {
                0 => { let n = m.u32(); self.objs.insert(n, Obj::DataSource); self.sources.insert(n, Vec::new()); }
                1 => { let n = m.u32(); self.objs.insert(n, Obj::DataDevice); self.devices.push(n); self.clip_seen = 0; }
                _ => {}
            },
            Obj::DataSource => match op {
                0 => { let t = m.string(); if let Some(v) = self.sources.get_mut(&id) { if v.len() < 64 { v.push(t); } } } // offer
                1 => { self.sources.remove(&id); self.clip_req.push(ClipReq::Gone(id)); self.delete(id); }
                _ => {}
            },
            Obj::DataDevice => match op {
                // Ziehen mit der Maus gibt es noch nicht: gleich absagen, sonst wartet das Programm
                0 => { let src = m.u32(); if src != 0 { ev(self, src, 2, &[]); } }
                1 => { let src = m.u32(); self.clip_req.push(ClipReq::Set(src)); }
                2 => { self.devices.retain(|d| *d != id); self.delete(id); }
                _ => {}
            },
            Obj::DataOffer(seq) => match op {
                1 => { let t = m.string(); if let Some(fl) = self.fds.pop_front() { self.clip_req.push(ClipReq::Receive(seq, t, fl)); } }
                2 => { self.objs.remove(&id); }
                _ => {}
            },
            Obj::KdeDecoManager => if op == 0 { // create(new_id, surface): Rahmen vom System (2)
                let n = m.u32();
                self.objs.insert(n, Obj::KdeDeco);
                ev(self, n, 0, &A::new().u(2).0);
            },
            Obj::KdeDeco => if op == 0 { self.delete(id); } else { ev(self, id, 0, &A::new().u(2).0); },
            Obj::DecoManager => match op {
                0 => self.delete(id),
                1 => { // get_toplevel_decoration(new_id, toplevel)
                    let n = m.u32();
                    let t = m.u32();
                    self.objs.insert(n, Obj::Decoration { toplevel: t });
                    self.deco_mode(n, t);
                }
                _ => {}
            },
            Obj::Decoration { toplevel } => match op {
                0 => self.delete(id),
                _ => self.deco_mode(id, toplevel), // set_mode / unset_mode: immer Rahmen vom System
            },
            Obj::TextInputMgr => if op == 0 { let n = m.u32(); self.objs.insert(n, Obj::Stub(0xFFFF)); }, // zwp_text_input_v1 (kein destroy)
            Obj::Stub(d) => if op == d { self.delete(id); },
            _ => {}
        }
    }

    /// Rahmen-Modus mitteilen (2 = Rahmen vom System) und, falls das Fenster schon eingerichtet
    /// ist, eine neue Konfiguration schicken, damit das Programm sie uebernimmt
    fn deco_mode(&mut self, did: u32, tid: u32) {
        ev(self, did, 0, &A::new().u(2).0);
        let Some(Obj::Toplevel { xdg, key }) = self.objs.get(&tid).cloned() else { return };
        let Some(Obj::XdgSurface { configured, .. }) = self.objs.get(&xdg).cloned() else { return };
        if !configured { return; }
        let want = with(|ws, _| ws.iter().find(|w| w.key == key).map_or((0, 0), |w| w.want));
        ev(self, tid, 0, &A::new().i(want.0).i(want.1).arr(&states(key)).0);
        let s = self.next_serial();
        ev(self, xdg, 0, &A::new().u(s).0);
    }

    /// Tastaturbelegung: ohne Datei (Format "keine"); Programme mit xkb bekommen spaeter eine echte
    fn send_keymap(&mut self, k: u32) {
        // deutsche Belegung im XKB-Textformat (liegt im Linux-Paket), per memfd mitgeschickt
        let Ok(mut map) = crate::fs::read("/usr/share/rostos/keymap-de.xkb") else { return };
        map.push(0);
        if let Some(fl) = linux::k_new_shm(&map) {
            self.out_fds.push(fl);
            ev(self, k, 0, &A::new().u(1).u(map.len() as u32).0);
        }
    }

    // -------------------------------------------------------- Flaechenbaum

    /// Ursprung des sichtbaren Bereichs einer xdg_surface im Hauptfenster: (Fenster, x, y)
    fn origin(&self, xdg: u32) -> Option<(u64, i32, i32)> {
        let (mut xid, mut x, mut y) = (xdg, 0, 0);
        for _ in 0..32 {
            if let Some(p) = self.popups.iter().find(|p| p.xdg == xid) { x += p.x; y += p.y; xid = p.parent; continue; }
            let Some(Obj::XdgSurface { toplevel: Some(t), .. }) = self.objs.get(&xid) else { return None };
            let Some(Obj::Toplevel { key, .. }) = self.objs.get(t) else { return None };
            return Some((*key, x, y));
        }
        None
    }

    /// Wo liegt die linke obere Ecke einer Oberflaeche? (Fenster, x, y)
    fn locate(&self, sid: u32) -> Option<(u64, i32, i32)> {
        let (mut id, mut x, mut y) = (sid, 0, 0);
        let mut s = self.surfs.get(&id)?;
        while let Some(p) = s.parent { x += s.pos.0; y += s.pos.1; id = p; s = self.surfs.get(&id)?; }
        let xid = s.xdg?;
        let (key, ox, oy) = self.origin(xid)?;
        let g = self.geom.get(&xid).map_or((0, 0), |g| (g.0, g.1));
        Some((key, x + ox - g.0, y + oy - g.1))
    }

    /// Oberflaeche mit Unterflaechen in Zeichenreihenfolge
    fn flatten(&self, sid: u32, x: i32, y: i32, out: &mut Vec<(u32, i32, i32)>) {
        let Some(s) = self.surfs.get(&sid) else { return };
        // Unterflaechen einer unsichtbaren Oberflaeche sind auch unsichtbar
        if s.img.is_none() { return; }
        let mut kids = |v: &Vec<u32>, out: &mut Vec<(u32, i32, i32)>| for &k in v { if let Some(c) = self.surfs.get(&k) { self.flatten(k, x + c.pos.0, y + c.pos.1, out); } };
        kids(&s.below, out);
        out.push((sid, x, y));
        kids(&s.above, out);
    }

    /// Haupt-Oberflaeche und xdg_surface eines Fensters
    fn root(&self, key: u64) -> Option<(u32, u32)> {
        let xid = self.objs.values().find_map(|o| if let Obj::Toplevel { xdg, key: k } = o { if *k == key { Some(*xdg) } else { None } } else { None })?;
        match self.objs.get(&xid) { Some(Obj::XdgSurface { surface, .. }) => Some((*surface, xid)), _ => None }
    }

    /// Alles, was in einem Fenster zu sehen ist (von unten nach oben)
    fn scene(&self, key: u64) -> Vec<(u32, i32, i32)> {
        let mut out = Vec::new();
        let Some((root, _)) = self.root(key) else { return out };
        for sid in core::iter::once(root).chain(self.popups.iter().map(|p| p.surf)) {
            if let Some((k, x, y)) = self.locate(sid) { if k == key { self.flatten(sid, x, y, &mut out); } }
        }
        out
    }

    /// Bereich einer Oberflaeche neu mischen
    fn touch(&mut self, sid: u32) {
        let Some(q) = self.surfs.get(&sid).and_then(|s| s.img.as_ref()).map(|i| Rect(0, 0, i.w, i.h)) else { return };
        if self.surfs.get(&sid).map_or(false, |s| !s.above.is_empty() || !s.below.is_empty()) { self.touch_all(sid); } else { self.damage(sid, q); }
    }
    fn touch_all(&mut self, sid: u32) { if let Some((key, _, _)) = self.locate(sid) { self.dirty.insert(key, Rect::ALL); } }
    fn damage(&mut self, sid: u32, q: Rect) {
        let Some((key, x, y)) = self.locate(sid) else { return };
        let e = self.dirty.entry(key).or_insert(Rect::EMPTY);
        *e = e.union(q.shift(x, y));
    }

    /// Unterflaeche vom Elternteil loesen
    fn unlink(&mut self, sid: u32) {
        self.touch(sid);
        let Some(p) = self.surfs.get_mut(&sid).and_then(|s| s.parent.take()) else { return };
        if let Some(p) = self.surfs.get_mut(&p) { p.above.retain(|&k| k != sid); p.below.retain(|&k| k != sid); }
    }

    /// Unterflaeche direkt ueber/unter eine andere (oder das Elternteil) legen
    fn restack(&mut self, sid: u32, sib: u32, over: bool) {
        let Some(pid) = self.surfs.get(&sid).and_then(|s| s.parent) else { return };
        let Some(p) = self.surfs.get_mut(&pid) else { return };
        if sib == sid || (sib != pid && !p.above.contains(&sib) && !p.below.contains(&sib)) { return; }
        p.above.retain(|&k| k != sid);
        p.below.retain(|&k| k != sid);
        if sib == pid { if over { p.above.insert(0, sid); } else { p.below.push(sid); } }
        else {
            let v = if p.above.contains(&sib) { &mut p.above } else { &mut p.below };
            let i = v.iter().position(|&k| k == sib).unwrap_or(0);
            v.insert(i + over as usize, sid);
        }
        self.touch(sid);
    }

    fn drop_surface(&mut self, id: u32) {
        self.unlink(id);
        self.touch_all(id);
        let Some(s) = self.surfs.remove(&id) else { return };
        for k in s.above.iter().chain(s.below.iter()) { if let Some(c) = self.surfs.get_mut(k) { c.parent = None; } }
        for cb in s.frames { ev(self, cb, 0, &A::new().u(now_ms()).0); self.delete(cb); }
        // Ereignisse an eine zerstoerte Oberflaeche waeren ein Protokollfehler
        if self.pfocus == Some(id) { self.pfocus = None; self.pdown = 0; }
        if self.kfocus == Some(id) { self.kfocus = None; }
        self.delete(id);
    }

    fn drop_popup(&mut self, id: u32) {
        let Some(i) = self.popups.iter().position(|p| p.id == id) else { return };
        self.touch_all(self.popups[i].surf);
        let p = self.popups.remove(i);
        if self.pfocus == Some(p.surf) { self.pfocus = None; self.pdown = 0; }
    }

    /// Aufgeklappte Menues schliessen (Klick daneben, Fenster verliert den Fokus)
    fn dismiss(&mut self) -> bool {
        let ids: Vec<u32> = self.popups.iter().rev().filter(|p| p.grab).map(|p| p.id).collect();
        for &p in &ids { ev(self, p, 1, &[]); }
        for p in self.popups.iter_mut() { p.grab = false; }
        !ids.is_empty()
    }

    // -------------------------------------------------------- Bilder

    /// Angehaengten Puffer in das eigene Bild der Oberflaeche uebernehmen. Bei gleicher Groesse nur
    /// die geaenderten Bereiche. Ergebnis: neu zu mischender Bereich (None = Groesse geaendert)
    fn import(&mut self, sid: u32, bid: u32, damage: &[Rect]) -> Option<Rect> {
        let Some(Obj::Buffer { file, off, w, h, stride, fmt }) = self.objs.get(&bid).cloned() else { return Some(Rect::EMPTY) };
        let Some((pages, size)) = self.files.get(file).and_then(|f| f.as_ref()).and_then(|f| linux::k_shm(&f.0)) else {
            crate::klog::log("Wayland: Bildpuffer liegt nicht in geteiltem Speicher");
            ev(self, bid, 0, &[]);
            return Some(Rect::EMPTY);
        };
        if w <= 0 || h <= 0 || w > 8192 || h > 8192 || stride < w * 4 { self.error(bid, 1, "Puffer mit falschen Massen"); return Some(Rect::EMPTY); }
        let need = off + (h as usize - 1) * stride as usize + w as usize * 4;
        if off % 4 != 0 || stride % 4 != 0 || need > size || need > pages.len() * 4096 { self.error(bid, 0, "Puffer groesser als Speicher"); return Some(Rect::EMPTY); }
        let Some(s) = self.surfs.get_mut(&sid) else { return Some(Rect::EMPTY) };
        let full = Rect(0, 0, w, h);
        let same = s.img.as_ref().map_or(false, |i| i.w == w && i.h == h);
        if !same {
            let mut px = Vec::new();
            if px.try_reserve_exact((w * h) as usize).is_err() { s.img = None; ev(self, bid, 0, &[]); return None; }
            px.resize((w * h) as usize, 0u32);
            s.img = Some(Img { w, h, px });
        }
        let img = s.img.as_mut().unwrap();
        let whole = [full];
        let list: &[Rect] = if same { damage } else { &whole };
        let mut sum = Rect::EMPTY;
        for q in list {
            let q = q.cut(full);
            if q.empty() { continue; }
            sum = sum.union(q);
            for y in q.1..q.3 {
                let mut o = off + y as usize * stride as usize + q.0 as usize * 4;
                let start = (y * w + q.0) as usize;
                let mut dst = &mut img.px[start..start + (q.2 - q.0) as usize];
                while !dst.is_empty() {
                    // seitenweise: der Speicher haengt nicht zusammen
                    let n = dst.len().min((4096 - o % 4096) / 4);
                    let (now, rest) = dst.split_at_mut(n);
                    unsafe { core::ptr::copy_nonoverlapping((pages[o / 4096] + (o % 4096) as u64) as *const u32, now.as_mut_ptr(), n); }
                    if fmt != 0 { for v in now.iter_mut() { *v |= 0xFF00_0000; } } // XRGB: deckend
                    o += n * 4;
                    dst = rest;
                }
            }
        }
        // Puffer gehoert wieder dem Programm
        ev(self, bid, 0, &[]);
        if same { Some(sum) } else { None }
    }

    /// Aenderungen einer Oberflaeche uebernehmen
    fn commit(&mut self, sid: u32) {
        let Some(s) = self.surfs.get_mut(&sid) else { return };
        let pending = s.pending.take();
        let damage = core::mem::take(&mut s.damage);
        let frames = core::mem::take(&mut s.frames);
        if let Some(i) = s.pend_input.take() { s.input = i; }
        let had = s.img.is_some();
        let xdg = s.xdg;
        self.pending_frames.extend(frames);
        // erstes commit eines Fensters oder Menues: Groesse mitteilen
        if let Some(xid) = xdg {
            if let Some(i) = self.popups.iter().position(|p| p.xdg == xid) {
                if !self.popups[i].configured {
                    self.popups[i].configured = true;
                    let (id, x, y, w, h) = { let p = &self.popups[i]; (p.id, p.x, p.y, p.w, p.h) };
                    ev(self, id, 0, &A::new().i(x).i(y).i(w).i(h).0);
                    let s = self.next_serial();
                    ev(self, xid, 0, &A::new().u(s).0);
                }
            } else if let Some(Obj::XdgSurface { toplevel: Some(tid), configured: false, .. }) = self.objs.get(&xid).cloned() {
                let Some(Obj::Toplevel { key, .. }) = self.objs.get(&tid).cloned() else { return };
                let want = with(|ws, _| ws.iter().find(|w| w.key == key).map_or((0, 0), |w| w.want));
                ev(self, tid, 0, &A::new().i(want.0).i(want.1).arr(&states(key)).0);
                let s = self.next_serial();
                ev(self, xid, 0, &A::new().u(s).0);
                return;
            }
        }
        match pending {
            None => {}
            Some(0) => {
                self.touch_all(sid);
                if let Some(s) = self.surfs.get_mut(&sid) { s.img = None; }
                if had { self.hide(xdg); }
            }
            Some(b) => {
                match self.import(sid, b, &damage) { Some(q) => self.damage(sid, q), None => self.touch_all(sid) }
                if !had { for o in self.outputs.clone() { ev(self, sid, 0, &A::new().u(o).0); } } // enter(output)
            }
        }
    }

    /// Programm nimmt sein Fenster vom Schirm (ohne es zu zerstoeren): Es kann spaeter neu erscheinen
    fn hide(&mut self, xdg: Option<u32>) {
        let Some(xid) = xdg else { return };
        let Some(Obj::XdgSurface { surface, toplevel: Some(tid), .. }) = self.objs.get(&xid).cloned() else { return };
        let Some(Obj::Toplevel { key, .. }) = self.objs.get(&tid).cloned() else { return };
        let nk = NEXT_KEY.fetch_add(1, Ordering::Relaxed);
        with(|ws, _| {
            let title = ws.iter_mut().find(|w| w.key == key).map(|w| { w.gone = true; w.title.clone() }).unwrap_or_default();
            ws.push(new_window(nk, title));
        });
        self.dirty.remove(&key);
        self.objs.insert(tid, Obj::Toplevel { xdg: xid, key: nk });
        self.objs.insert(xid, Obj::XdgSurface { surface, toplevel: Some(tid), configured: false });
    }

    /// Geaenderte Fensterbereiche neu mischen
    fn flush_dirty(&mut self) {
        for (key, q) in core::mem::take(&mut self.dirty) {
            let Some((root, xid)) = self.root(key) else { continue };
            let Some((iw, ih)) = self.surfs.get(&root).and_then(|s| s.img.as_ref()).map(|i| (i.w, i.h)) else { continue };
            // nur der sichtbare Fensterbereich (ohne den Schattenrand)
            let (w, h) = match self.geom.get(&xid) {
                Some(&(x, y, gw, gh)) => (gw.min(iw - x.clamp(0, iw - 1)).max(1), gh.min(ih - y.clamp(0, ih - 1)).max(1)),
                None => (iw, ih),
            };
            let scene = self.scene(key);
            let surfs = &self.surfs;
            with(|ws, new| {
                let Some(win) = ws.iter_mut().find(|w| w.key == key) else { return };
                let mut q = q;
                if win.w != w || win.h != h {
                    let mut px = Vec::new();
                    if px.try_reserve_exact((w * h) as usize).is_err() { return; }
                    px.resize((w * h) as usize, 0u32);
                    win.pixels = px;
                    if win.w == 0 { new.push(key); }
                    win.w = w;
                    win.h = h;
                    q = Rect::ALL;
                }
                let q = q.cut(Rect(0, 0, w, h));
                if q.empty() { return; }
                for y in q.1..q.3 { win.pixels[(y * w + q.0) as usize..(y * w + q.2) as usize].fill(0); }
                for &(sid, x, y) in &scene {
                    let Some(img) = surfs.get(&sid).and_then(|s| s.img.as_ref()) else { continue };
                    let r = Rect(x, y, x + img.w, y + img.h).cut(q);
                    if r.empty() { continue; }
                    for yy in r.1..r.3 {
                        let src = &img.px[((yy - y) * img.w + r.0 - x) as usize..((yy - y) * img.w + r.2 - x) as usize];
                        let dst = &mut win.pixels[(yy * w + r.0) as usize..(yy * w + r.2) as usize];
                        for (d, &c) in dst.iter_mut().zip(src) {
                            let a = c >> 24;
                            if a == 255 { *d = c; } else if a != 0 { *d = over(*d, c, a); }
                        }
                    }
                }
                win.dirty = win.dirty.union(q);
                win.frame += 1;
            });
        }
    }

    // -------------------------------------------------------- Eingaben

    /// Oberste Oberflaeche an einer Stelle des Fensters, die Klicks annimmt
    fn hit(&self, key: u64, x: i32, y: i32) -> Option<u32> {
        self.scene(key).iter().rev().find(|&&(sid, sx, sy)| {
            let Some(s) = self.surfs.get(&sid) else { return false };
            let Some(i) = &s.img else { return false };
            let (lx, ly) = (x - sx, y - sy);
            if !Rect(0, 0, i.w, i.h).has(lx, ly) { return false; }
            match &s.input {
                None => true,
                // der letzte Eintrag, der die Stelle enthaelt, entscheidet (hinzufuegen/abziehen)
                Some(v) => v.iter().rev().find(|(_, q)| q.has(lx, ly)).map_or(false, |e| e.0),
            }
        }).map(|e| e.0)
    }

    fn pointer_ev(&mut self, op: u16, args: &[u8]) {
        for (p, ver) in self.pointers.clone() { ev(self, p, op, args); if ver >= 5 { ev(self, p, 5, &[]); } }
    }

    fn pointer_leave(&mut self) {
        if let Some(f) = self.pfocus.take() { let s = self.next_serial(); self.pointer_ev(1, &A::new().u(s).u(f).0); }
        self.pdown = 0;
    }

    fn pointer_at(&mut self, key: u64, x: i32, y: i32) {
        self.mouse = (x, y);
        let target = if self.pdown > 0 { self.pfocus } else { self.hit(key, x, y) };
        let Some(t) = target else { self.pointer_leave(); return };
        let Some((_, ox, oy)) = self.locate(t) else { return };
        let (fx, fy) = ((x - ox) * 256, (y - oy) * 256); // wl_fixed
        if self.pfocus == Some(t) { self.pointer_ev(2, &A::new().u(now_ms()).i(fx).i(fy).0); return; }
        self.pointer_leave();
        self.pfocus = Some(t);
        let s = self.next_serial();
        self.pointer_ev(0, &A::new().u(s).u(t).i(fx).i(fy).0);
    }

    fn key_enter(&mut self, k: u32, surf: u32) {
        let s = self.next_serial();
        ev(self, k, 1, &A::new().u(s).u(surf).arr(&[]).0);
        let (s, md) = (self.next_serial(), self.mods);
        ev(self, k, 4, &A::new().u(s).u(md.0).u(0).u(md.1).u(0).0);
    }
}

/// Farbe mit vormultipliziertem Alpha ueber eine andere legen
fn over(d: u32, c: u32, a: u32) -> u32 {
    let k = 256 - (a + (a >> 7));
    let rb = ((d & 0x00FF_00FF) * k >> 8) & 0x00FF_00FF;
    let ag = ((d >> 8 & 0x00FF_00FF) * k) & 0xFF00_FF00;
    c.wrapping_add(rb | ag)
}

// ------------------------------------------------------------ Task

pub fn task() {
    let listen = linux::k_listen("/run/wayland-0");
    crate::klog::log("Wayland: Fenstermanager bereit (/run/wayland-0)");
    let mut clients: Vec<Client> = Vec::new();
    let mut last_frame = crate::idt::ticks();
    let (mut uid, mut clip) = (0u64, Clip::default());
    loop {
        while let Some((rx, tx, pid)) = linux::k_accept(listen) {
            crate::klog::log(&alloc::format!("Wayland: Programm {} verbunden", pid));
            let mut objs = BTreeMap::new();
            objs.insert(1, Obj::Display);
            uid += 1;
            clients.push(Client { uid, sources: BTreeMap::new(), devices: Vec::new(), clip_req: Vec::new(), clip_seen: 0, next_id: 0xFF00_0000, rx, tx, inbuf: Vec::new(), fds: VecDeque::new(), objs, files: Vec::new(), surfs: BTreeMap::new(), regions: BTreeMap::new(), popups: Vec::new(), dirty: BTreeMap::new(), outputs: Vec::new(), serial: 0, out: Vec::new(), out_fds: Vec::new(), pending_frames: Vec::new(), pointers: Vec::new(), keyboards: Vec::new(), seats: BTreeMap::new(), pfocus: None, kfocus: None, pdown: 0, mouse: (0, 0), mods: (0, 0), geom: BTreeMap::new(), dead: false });
        }
        let now = crate::idt::ticks();
        let frame_due = now - last_frame >= 16;
        if frame_due { last_frame = now; }
        for n in 0..clients.len() { clipboard(&mut clients, n, &mut clip); }
        for c in clients.iter_mut() {
            let (data, files, alive) = linux::k_read(c.rx);
            c.inbuf.extend_from_slice(&data);
            c.fds.extend(files);
            if !alive && c.inbuf.is_empty() { c.dead = true; }
            // vollstaendige Nachrichten abarbeiten
            let mut off = 0;
            while c.inbuf.len() - off >= 8 && !c.dead {
                let id = u32::from_le_bytes(c.inbuf[off..off + 4].try_into().unwrap());
                let w2 = u32::from_le_bytes(c.inbuf[off + 4..off + 8].try_into().unwrap());
                let size = (w2 >> 16) as usize;
                let op = (w2 & 0xFFFF) as u16;
                if size < 8 { crate::klog::log("Wayland: Programm getrennt (kaputte Nachricht)"); c.dead = true; break; }
                if c.inbuf.len() - off < size { break; }
                let body: Vec<u8> = c.inbuf[off + 8..off + size].to_vec();
                let mut m = Msg { d: &body, o: 0 };
                c.handle(id, op, &mut m);
                off += size;
            }
            c.inbuf.drain(..off);
            c.flush_dirty();
            // Eingaben und Schliessen-Wunsch vom Desktop
            deliver_input(c);
            // Bildtakt: wartende frame-callbacks beantworten
            if frame_due && !c.pending_frames.is_empty() {
                let t = now_ms();
                for cb in core::mem::take(&mut c.pending_frames) {
                    ev(c, cb, 0, &A::new().u(t).0);
                    ev(c, 1, 1, &A::new().u(cb).0);
                    c.objs.remove(&cb);
                }
            }
            if !c.out.is_empty() {
                let out = core::mem::take(&mut c.out);
                let fds = core::mem::take(&mut c.out_fds);
                if !linux::k_write_fds(c.tx, &out, fds) { c.dead = true; }
            }
        }
        // getrennte Programme aufraeumen
        let mut k = 0;
        while k < clients.len() {
            if clients[k].dead {
                let c = clients.remove(k);
                let keys: Vec<u64> = c.objs.values().filter_map(|o| if let Obj::Toplevel { key, .. } = o { Some(*key) } else { None }).collect();
                with(|ws, _| for w in ws.iter_mut() { if keys.contains(&w.key) { w.gone = true; } });
                linux::k_close(c.rx, c.tx);
                for f in c.files.into_iter().flatten() { linux::k_close_file(f.0); }
                for f in c.fds.into_iter().chain(c.out_fds) { linux::k_close_file(f); }
                for q in c.clip_req { if let ClipReq::Receive(_, _, f) = q { linux::k_close_file(f); } }
                if clip.owner == c.uid { clip = Clip { seq: clip.seq + 1, ..Clip::default() }; }
                crate::klog::log("Wayland: Programm getrennt");
            } else { k += 1; }
        }
        crate::sched::sleep_ms(if clients.is_empty() { 20 } else { 2 });
    }
}

/// Zwischenablage: Wuensche von Programm n erledigen und ihm sagen, was gerade kopiert ist
fn clipboard(clients: &mut Vec<Client>, n: usize, clip: &mut Clip) {
    for q in core::mem::take(&mut clients[n].clip_req) {
        match q {
            ClipReq::Set(src) => {
                // der bisherige Besitzer darf seine Kopie vergessen
                let old = (clip.owner, clip.source);
                if old != (clients[n].uid, src) && old.1 != 0 {
                    if let Some(o) = clients.iter_mut().find(|o| o.uid == old.0) { if o.sources.contains_key(&old.1) { ev(o, old.1, 2, &[]); } }
                }
                let c = &clients[n];
                *clip = Clip { seq: clip.seq + 1, owner: c.uid, source: src, mimes: c.sources.get(&src).cloned().unwrap_or_default() };
            }
            ClipReq::Gone(src) => if clip.owner == clients[n].uid && clip.source == src { *clip = Clip { seq: clip.seq + 1, ..Clip::default() }; },
            ClipReq::Receive(seq, mime, fl) => {
                // das Programm mit der Kopie schreibt direkt in die Pipe des anderen
                let owner = clients.iter_mut().find(|o| seq == clip.seq && clip.source != 0 && o.uid == clip.owner && !o.dead);
                match owner {
                    Some(o) => { ev(o, clip.source, 1, &A::new().s(&mime).0); o.out_fds.push(fl); }
                    None => linux::k_close_file(fl),
                }
            }
        }
    }
    let c = &mut clients[n];
    if c.kfocus.is_none() || c.clip_seen == clip.seq || c.devices.is_empty() { return; }
    c.clip_seen = clip.seq;
    for d in c.devices.clone() {
        if clip.source == 0 { ev(c, d, 5, &A::new().u(0).0); continue; }
        let id = c.next_id;
        c.next_id += 1;
        c.objs.insert(id, Obj::DataOffer(clip.seq));
        ev(c, d, 0, &A::new().u(id).0);
        for t in &clip.mimes { ev(c, id, 0, &A::new().s(t).0); }
        ev(c, d, 5, &A::new().u(id).0);
    }
}

/// Fensterzustaende fuer xdg_toplevel.configure: maximiert (1), aktiv (4)
fn states(key: u64) -> Vec<u8> {
    let maxed = with(|ws, _| ws.iter().find(|w| w.key == key).map_or(false, |w| w.maxed));
    let mut v = Vec::new();
    if maxed { v.extend_from_slice(&1u32.to_le_bytes()); }
    v.extend_from_slice(&4u32.to_le_bytes());
    v
}

/// Maus/Tastatur des Desktops an das Programm weitergeben
fn deliver_input(c: &mut Client) {
    let tops: Vec<(u32, u32, u64)> = c.objs.iter().filter_map(|(&id, o)| if let Obj::Toplevel { xdg, key } = o { Some((id, *xdg, *key)) } else { None }).collect();
    for (tid, xid, key) in tops {
        let (inputs, close, want) = with(|ws, _| match ws.iter_mut().find(|w| w.key == key) {
            Some(w) => (core::mem::take(&mut w.input), core::mem::replace(&mut w.close_req, false), core::mem::replace(&mut w.want, (0, 0))),
            None => (VecDeque::new(), false, (0, 0)),
        });
        if close { ev(c, tid, 1, &[]); }
        if want != (0, 0) {
            ev(c, tid, 0, &A::new().i(want.0).i(want.1).arr(&states(key)).0);
            let s = c.next_serial();
            ev(c, xid, 0, &A::new().u(s).0);
        }
        let surf = match c.objs.get(&xid) { Some(Obj::XdgSurface { surface, .. }) => *surface, _ => continue };
        for i in inputs {
            match i {
                WlInput::Enter(x, y) | WlInput::Motion(x, y) => c.pointer_at(key, x, y),
                WlInput::Leave => c.pointer_leave(),
                WlInput::Button(b, down) => {
                    // Klick neben ein offenes Menue schliesst es (und tut sonst nichts)
                    let in_popup = c.pfocus.map_or(false, |f| c.in_popup(f));
                    if down && !in_popup && c.dismiss() { continue; }
                    if c.pfocus.is_none() || (!down && c.pdown == 0) { continue; }
                    if down { c.pdown += 1; } else { c.pdown -= 1; }
                    let s = c.next_serial();
                    c.pointer_ev(3, &A::new().u(s).u(now_ms()).u(b).u(down as u32).0);
                    // losgelassen: die Maus kann inzwischen ueber einer anderen Oberflaeche sein
                    if !down && c.pdown == 0 { let (x, y) = c.mouse; c.pointer_at(key, x, y); }
                }
                WlInput::Scroll(d) => for (p, ver) in c.pointers.clone() {
                    if c.pfocus.is_none() { continue; }
                    if ver >= 5 { ev(c, p, 6, &A::new().u(0).0); ev(c, p, 8, &A::new().u(0).i(d).0); } // Quelle: Rad; Rasten
                    ev(c, p, 4, &A::new().u(now_ms()).u(0).i(d * 10 * 256).0);
                    if ver >= 5 { ev(c, p, 5, &[]); }
                },
                WlInput::Focus(on) => {
                    if on == (c.kfocus == Some(surf)) { continue; }
                    if let Some(old) = c.kfocus.take() { for k in c.keyboards.clone() { let s = c.next_serial(); ev(c, k, 2, &A::new().u(s).u(old).0); } }
                    if on { c.kfocus = Some(surf); for k in c.keyboards.clone() { c.key_enter(k, surf); } } else { c.dismiss(); }
                }
                WlInput::Key(code, down) => if c.kfocus.is_some() { for k in c.keyboards.clone() { let s = c.next_serial(); ev(c, k, 3, &A::new().u(s).u(now_ms()).u(code).u(down as u32).0); } },
                WlInput::Mods(held, locked) => {
                    c.mods = (held, locked);
                    if c.kfocus.is_some() { for k in c.keyboards.clone() { let s = c.next_serial(); ev(c, k, 4, &A::new().u(s).u(held).u(0).u(locked).u(0).0); } }
                }
            }
        }
    }
}

impl Client {
    /// Gehoert die Oberflaeche zu einem Menue?
    fn in_popup(&self, sid: u32) -> bool {
        let mut id = sid;
        while let Some(p) = self.surfs.get(&id).and_then(|s| s.parent) { id = p; }
        self.popups.iter().any(|p| p.surf == id)
    }
}
