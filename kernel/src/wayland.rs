//! Eingebauter Wayland-Fenstermanager (Compositor).
//!
//! Linux-Programme mit Fenstern (z. B. weston-simple-shm, später GTK/SDL-Programme) verbinden
//! sich über den Unix-Socket /run/wayland-0. Dieser Kernel-Task spricht das Wayland-Protokoll:
//! Oberflächen (wl_surface), Bildpuffer im geteilten Speicher (wl_shm) und Fenster (xdg_shell).
//! Fertige Bilder landen in `SURFACES`; der Desktop zeigt sie als normale RostOS-Fenster.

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
    /// fertiges Bild (0xRRGGBB, w*h)
    pub pixels: Vec<u32>,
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
    /// Bild hat durchsichtige Stellen (ARGB): mit dem Hintergrund mischen
    pub alpha: bool,
}

#[derive(Clone, Copy)]
pub enum WlInput {
    Enter(i32, i32),
    Leave,
    Motion(i32, i32),
    Button(bool),
    Scroll(i32),
    Key(u32, bool),
    /// gedrueckte Umschalttasten (xkb: 1 = Shift, 4 = Strg)
    Mods(u32),
    Focus(bool),
}

static LOCK: AtomicBool = AtomicBool::new(false);
static mut WINDOWS: Vec<WlWindow> = Vec::new();
/// neue Fenster, die der Desktop noch nicht geoeffnet hat
static mut NEW: Vec<u64> = Vec::new();

pub fn with<R>(f: impl FnOnce(&mut Vec<WlWindow>, &mut Vec<u64>) -> R) -> R {
    while LOCK.compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed).is_err() { core::hint::spin_loop(); }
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
    Surface { pending: Option<u32>, frames: Vec<u32>, role: Option<u32> },
    WmBase,
    Positioner,
    XdgSurface { surface: u32, toplevel: Option<u32>, configured: bool },
    Toplevel { xdg: u32, key: u64 },
    Seat,
    Pointer,
    Keyboard,
    Output,
    Subcompositor,
    DataDeviceManager,
    DecoManager,
    TextInputMgr,
    /// zxdg_toplevel_decoration_v1 zum Fenster (Toplevel-Objekt)
    Decoration { toplevel: u32 },
    /// Objekte ohne eigene Bedeutung, die nur zerstoert werden koennen (Opcode der destroy-Anfrage)
    Stub(u16),
    Unknown,
}

const GLOBALS: [(&str, u32); 9] = [
    ("wl_compositor", 4),
    ("wl_shm", 1),
    ("xdg_wm_base", 2),
    ("wl_seat", 4),
    ("wl_output", 3),
    ("wl_subcompositor", 1),
    ("wl_data_device_manager", 3),
    // Rahmen zeichnet RostOS: Programme lassen ihre eigene Titelleiste weg
    ("zxdg_decoration_manager_v1", 1),
    // Texteingabe (Eingabemethoden): nur vorhanden, Tasten kommen normal ueber wl_keyboard
    ("zwp_text_input_manager_v1", 1),
];

struct Client {
    rx: usize,
    tx: usize,
    inbuf: Vec<u8>,
    fds: VecDeque<OpenFile>,
    objs: BTreeMap<u32, Obj>,
    /// erhaltene Dateien fuer Pools (Index = Pool-Datei)
    files: Vec<Option<OpenFile>>,
    serial: u32,
    out: Vec<u8>,
    /// Dateien, die mit der naechsten Sendung mitgehen (z. B. Tastaturbelegung)
    out_fds: Vec<OpenFile>,
    /// Oberflaechen, die nach dem naechsten Bild einen frame-callback bekommen
    pending_frames: Vec<u32>,
    pointer: Option<u32>,
    keyboard: Option<u32>,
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

static NEXT_KEY: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(1);

fn now_ms() -> u32 { crate::idt::ticks() as u32 }

impl Client {
    fn next_serial(&mut self) -> u32 { self.serial = self.serial.wrapping_add(1); self.serial }

    fn delete(&mut self, id: u32) {
        self.objs.remove(&id);
        ev(self, 1, 1, &A::new().u(id).0);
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
                        Obj::Seat
                    }
                    5 => {
                        let (w, h) = { let b = crate::boot_info(); (b.width as i32, b.height as i32) };
                        // geometry, mode, (scale, done ab v2)
                        ev(self, nid, 0, &A::new().i(0).i(0).i(600).i(340).i(0).s("RostOS").s("Bildschirm").i(0).0);
                        ev(self, nid, 1, &A::new().u(3).i(w).i(h).i(60000).0);
                        if ver >= 2 { ev(self, nid, 3, &A::new().i(1).0); ev(self, nid, 2, &[]); }
                        Obj::Output
                    }
                    6 => Obj::Subcompositor,
                    7 => Obj::DataDeviceManager,
                    8 => Obj::DecoManager,
                    9 => Obj::TextInputMgr,
                    _ => Obj::Unknown,
                };
                self.objs.insert(nid, o);
            },
            Obj::Compositor => match op {
                0 => { let s = m.u32(); self.objs.insert(s, Obj::Surface { pending: None, frames: Vec::new(), role: None }); }
                1 => { let r = m.u32(); self.objs.insert(r, Obj::Region); }
                _ => {}
            },
            Obj::Region => if op == 0 { self.delete(id); },
            Obj::Shm => if op == 0 { // create_pool(new_id, fd, size)
                let nid = m.u32();
                let size = m.i32().max(0) as usize;
                match self.fds.pop_front() {
                    Some(fl) => {
                        let k = self.files.len();
                        self.files.push(Some(fl));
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
                    self.objs.insert(nid, Obj::Buffer { file, off, w, h, stride, fmt });
                }
                1 => { self.delete(id); }
                2 => { let size = m.i32().max(0) as usize; self.objs.insert(id, Obj::Pool { file, size }); }
                _ => {}
            },
            Obj::Buffer { .. } => if op == 0 { self.delete(id); },
            Obj::Surface { pending, mut frames, role } => match op {
                0 => {
                    for cb in frames { ev(self, cb, 0, &A::new().u(now_ms()).0); ev(self, 1, 1, &A::new().u(cb).0); }
                    self.delete(id);
                }
                1 => { let b = m.u32(); self.objs.insert(id, Obj::Surface { pending: if b == 0 { None } else { Some(b) }, frames, role }); }
                3 => { let cb = m.u32(); frames.push(cb); self.objs.insert(cb, Obj::Callback); self.objs.insert(id, Obj::Surface { pending, frames, role }); }
                6 => self.commit(id),
                _ => {}
            },
            Obj::WmBase => match op {
                0 => self.delete(id),
                1 => { let p = m.u32(); self.objs.insert(p, Obj::Positioner); }
                2 => { // get_xdg_surface(new_id, surface)
                    let nid = m.u32();
                    let surf = m.u32();
                    self.objs.insert(nid, Obj::XdgSurface { surface: surf, toplevel: None, configured: false });
                    if let Some(Obj::Surface { pending, frames, .. }) = self.objs.get(&surf).cloned() {
                        self.objs.insert(surf, Obj::Surface { pending, frames, role: Some(nid) });
                    }
                }
                _ => {} // pong
            },
            Obj::Positioner => if op == 0 { self.delete(id); },
            Obj::XdgSurface { surface, toplevel, .. } => match op {
                0 => self.delete(id),
                1 => { // get_toplevel
                    let nid = m.u32();
                    let key = NEXT_KEY.fetch_add(1, Ordering::Relaxed);
                    self.objs.insert(nid, Obj::Toplevel { xdg: id, key });
                    self.objs.insert(id, Obj::XdgSurface { surface, toplevel: Some(nid), configured: false });
                    with(|ws, _| ws.push(WlWindow { key, title: String::from("Linux-Programm"), w: 0, h: 0, pixels: Vec::new(), frame: 0, gone: false, close_req: false, want: (0, 0), input: VecDeque::new(), req: 0, maxed: false, alpha: false }));
                }
                3 => { // set_window_geometry(x, y, w, h)
                    let g = (m.i32(), m.i32(), m.i32(), m.i32());
                    if g.2 > 0 && g.3 > 0 { self.geom.insert(id, g); } else { self.geom.remove(&id); }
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
                0 => { let p = m.u32(); self.objs.insert(p, Obj::Pointer); self.pointer = Some(p); }
                1 => { let k = m.u32(); self.objs.insert(k, Obj::Keyboard); self.keyboard = Some(k); self.send_keymap(k); }
                2 => { let t = m.u32(); self.objs.insert(t, Obj::Unknown); }
                3 => self.delete(id),
                _ => {}
            },
            Obj::Pointer | Obj::Keyboard => if op == 1 || (matches!(obj, Obj::Keyboard) && op == 0) {
                if self.pointer == Some(id) { self.pointer = None; }
                if self.keyboard == Some(id) { self.keyboard = None; }
                self.delete(id);
            },
            Obj::Output => if op == 0 { self.delete(id); },
            Obj::Subcompositor => match op {
                0 => self.delete(id),
                1 => { let n = m.u32(); self.objs.insert(n, Obj::Stub(0)); } // wl_subsurface (Inhalt wird noch nicht gezeigt)
                _ => {}
            },
            Obj::DataDeviceManager => match op {
                0 => { let n = m.u32(); self.objs.insert(n, Obj::Stub(1)); } // wl_data_source: destroy = 1
                1 => { let n = m.u32(); self.objs.insert(n, Obj::Stub(2)); } // wl_data_device: release = 2
                _ => {}
            },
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

    /// Oberflaeche uebernehmen: Bild kopieren, Puffer freigeben, Fenster aktualisieren
    fn commit(&mut self, sid: u32) {
        let Some(Obj::Surface { pending, frames, role }) = self.objs.get(&sid).cloned() else { return };
        self.pending_frames.extend(frames.iter().copied());
        self.objs.insert(sid, Obj::Surface { pending: None, frames: Vec::new(), role });
        let Some(xid) = role else { return };
        let Some(Obj::XdgSurface { toplevel, configured, surface }) = self.objs.get(&xid).cloned() else { return };
        let Some(tid) = toplevel else { return };
        let Some(Obj::Toplevel { key, .. }) = self.objs.get(&tid).cloned() else { return };
        if !configured {
            // erstes commit: Groesse ueberlassen wir dem Programm (0 x 0), Zustand: aktiviert (4)
            let want = with(|ws, _| ws.iter().find(|w| w.key == key).map_or((0, 0), |w| w.want));
            ev(self, tid, 0, &A::new().i(want.0).i(want.1).arr(&states(key)).0);
            let s = self.next_serial();
            ev(self, xid, 0, &A::new().u(s).0);
            let _ = surface;
            return;
        }
        let Some(bid) = pending else { return };
        let Some(Obj::Buffer { file, off, w, h, stride, fmt }) = self.objs.get(&bid).cloned() else { return };
        let Some(Some(fl)) = self.files.get(file) else { return };
        let Some((pages, size)) = linux::k_shm(fl) else { return };
        if w <= 0 || h <= 0 || w > 8192 || h > 8192 || stride < w * 4 { return; }
        let need = off + (h as usize - 1) * stride as usize + w as usize * 4;
        if need > size || need > pages.len() * 4096 { self.error(bid, 0, "Puffer groesser als Speicher"); return; }
        // nur den sichtbaren Fensterbereich uebernehmen (Schattenrand abschneiden)
        let (gx, gy, w, h) = match self.geom.get(&xid) {
            Some(&(x, y, gw, gh)) => {
                let x = x.clamp(0, w - 1);
                let y = y.clamp(0, h - 1);
                (x, y, gw.min(w - x).max(1), gh.min(h - y).max(1))
            }
            None => (0, 0, w, h),
        };
        let mut px = vec![0u32; (w * h) as usize];
        let mut has_alpha = false;
        for y in 0..h as usize {
            let row = off + (y + gy as usize) * stride as usize + gx as usize * 4;
            for x in 0..w as usize {
                let o = row + x * 4;
                let v = unsafe { *((pages[o / 4096] + (o % 4096) as u64) as *const u32) };
                // ARGB8888: Alphakanal behalten (wird beim Zeichnen gemischt); XRGB: deckend
                px[y * w as usize + x] = if fmt == 0 {
                    if v >> 24 != 255 { has_alpha = true; }
                    v
                } else { v | 0xFF00_0000 };
            }
        }
        // Puffer gehoert wieder dem Programm
        ev(self, bid, 0, &[]);
        let mut first = false;
        with(|ws, new| if let Some(win) = ws.iter_mut().find(|w| w.key == key) {
            if win.w == 0 { first = true; new.push(key); }
            win.w = w;
            win.h = h;
            win.pixels = px;
            win.alpha = has_alpha;
            win.frame += 1;
        });
        let _ = first;
    }
}

// ------------------------------------------------------------ Task

pub fn task() {
    let listen = linux::k_listen("/run/wayland-0");
    crate::klog::log("Wayland: Fenstermanager bereit (/run/wayland-0)");
    let mut clients: Vec<Client> = Vec::new();
    let mut last_frame = crate::idt::ticks();
    loop {
        while let Some((rx, tx, pid)) = linux::k_accept(listen) {
            crate::klog::log(&alloc::format!("Wayland: Programm {} verbunden", pid));
            let mut objs = BTreeMap::new();
            objs.insert(1, Obj::Display);
            clients.push(Client { rx, tx, inbuf: Vec::new(), fds: VecDeque::new(), objs, files: Vec::new(), serial: 0, out: Vec::new(), out_fds: Vec::new(), pending_frames: Vec::new(), pointer: None, keyboard: None, geom: BTreeMap::new(), dead: false });
        }
        let now = crate::idt::ticks();
        let frame_due = now - last_frame >= 16;
        if frame_due { last_frame = now; }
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
                for f in c.files.into_iter().flatten() { linux::k_close_file(f); }
                for f in c.fds { linux::k_close_file(f); }
                crate::klog::log("Wayland: Programm getrennt");
            } else { k += 1; }
        }
        crate::sched::sleep_ms(if clients.is_empty() { 20 } else { 2 });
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
        // Desktop-Koordinaten beziehen sich auf den sichtbaren Bereich, das Programm rechnet ab der Pufferecke
        let (ox, oy) = c.geom.get(&xid).map_or((0, 0), |g| (g.0, g.1));
        let fx = |v: i32| (v * 256) as u32; // wl_fixed
        for i in inputs {
            match i {
                WlInput::Enter(x, y) => if let Some(p) = c.pointer { let s = c.next_serial(); ev(c, p, 0, &A::new().u(s).u(surf).u(fx(x + ox)).u(fx(y + oy)).0); },
                WlInput::Leave => if let Some(p) = c.pointer { let s = c.next_serial(); ev(c, p, 1, &A::new().u(s).u(surf).0); },
                WlInput::Motion(x, y) => if let Some(p) = c.pointer { ev(c, p, 2, &A::new().u(now_ms()).u(fx(x + ox)).u(fx(y + oy)).0); },
                WlInput::Button(down) => if let Some(p) = c.pointer { let s = c.next_serial(); ev(c, p, 3, &A::new().u(s).u(now_ms()).u(0x110).u(down as u32).0); },
                WlInput::Scroll(d) => if let Some(p) = c.pointer { ev(c, p, 4, &A::new().u(now_ms()).u(0).u(fx(d * 10)).0); },
                WlInput::Focus(on) => if let Some(k) = c.keyboard {
                    let s = c.next_serial();
                    if on { ev(c, k, 1, &A::new().u(s).u(surf).arr(&[]).0); } else { ev(c, k, 2, &A::new().u(s).u(surf).0); }
                },
                WlInput::Key(code, down) => if let Some(k) = c.keyboard { let s = c.next_serial(); ev(c, k, 3, &A::new().u(s).u(now_ms()).u(code).u(down as u32).0); },
                WlInput::Mods(m) => if let Some(k) = c.keyboard { let s = c.next_serial(); ev(c, k, 4, &A::new().u(s).u(m).u(0).u(0).u(0).0); },
            }
        }
    }
}
