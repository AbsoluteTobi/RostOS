//! RostNodes-Editor: Graph links, Vorschau + Konsole + Variablen rechts.

extern crate alloc;

use super::apps::{App, AppKind, Ev};
use super::ui::{self, hit, TEXT, TEXT_DIM};
use super::Sys;
use crate::font;
use crate::fs;
use crate::gfx::{blend, Screen};
use crate::idt::ticks;
use crate::input;
use crate::nodes::{self as rn, Cmd, Graph, Pin, Vm, CANVAS_H, CANVAS_W, DEFS};
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

const BAR: i32 = 46;
const HEAD: i32 = 26;
const ROW: i32 = 22;
const FS: u16 = 13;
const BOX_W: i32 = 74;
const DIR: &str = "/projekte";

#[derive(Clone, Copy, PartialEq)]
enum Drag {
    None,
    Pan(i32, i32),
    Move(usize, i32, i32),
    /// Leitung ziehen: Knoten, Pin, ist Ausgang
    Wire(usize, usize, bool),
}

#[derive(Clone, Copy, PartialEq)]
enum Focus { None, Const(usize, usize), Name, Search }

#[derive(Clone, Copy, PartialEq)]
enum Overlay { None, Palette(i32, i32), Open }

pub struct NodeEditor {
    w: i32,
    h: i32,
    g: Graph,
    ox: i32,
    oy: i32,
    sel: Option<usize>,
    drag: Drag,
    focus: Focus,
    edit: String,
    name: String,
    search: String,
    overlay: Overlay,
    files: Vec<String>,
    vm: Option<Vm>,
    last_tick: u64,
    last_click: (u64, i32, i32),
    mouse: (i32, i32),
    dirty: bool,
    title_buf: String,
    pal_scroll: i32,
    /// App-Modus: nur das laufende Programm, ohne Editor (Faktor = Vergroesserung)
    player: Option<i32>,
}

/// Zeichenbefehle eines laufenden Programms ausgeben (k = Vergroesserung)
fn render_cmds(s: &mut Screen, vm: &Vm, vx: i32, vy: i32, k: i32) {
    s.rect(vx, vy, CANVAS_W * k, CANVAS_H * k, 0x000000);
    for c in &vm.cmds {
        match c {
            Cmd::Clear(col) => s.rect(vx, vy, CANVAS_W * k, CANVAS_H * k, *col),
            Cmd::Rect(x, y, w, h, col) => s.rect(vx + x * k, vy + y * k, (*w).max(0) * k, (*h).max(0) * k, *col),
            Cmd::Circle(x, y, r, col) => s.circle(vx + x * k, vy + y * k, (*r).clamp(0, 400) * k, *col),
            Cmd::Text(x, y, t, size, col) => { font::draw(s, vx + x * k, vy + y * k, t, (*size as i32 * k).min(160) as u16, false, *col); }
        }
    }
}

fn canvas_w(w: i32) -> i32 { w - panel_w() }
fn panel_w() -> i32 { CANVAS_W + 24 }

impl NodeEditor {
    pub fn new(path: Option<String>) -> Self {
        let bi = crate::boot_info();
        let (sw, sh) = (bi.width as i32, bi.height as i32);
        let w = (sw - 40).clamp(760, 1820);
        let h = (sh - 130).clamp(480, 1000);
        let mut e = NodeEditor {
            w, h, g: Graph::default(), ox: 30, oy: 30, sel: None, drag: Drag::None, focus: Focus::None,
            edit: String::new(), name: String::from("ball-demo"), search: String::new(), overlay: Overlay::None,
            files: Vec::new(), vm: None, last_tick: 0, last_click: (0, 0, 0), mouse: (0, 0), dirty: false,
            title_buf: String::from("RostNodes"), pal_scroll: 0, player: None,
        };
        match path {
            Some(p) => e.load(&p),
            None => { e.g = rn::example(); }
        }
        e
    }

    /// Projekt als App starten (ohne Editor)
    pub fn player(path: String) -> Self {
        let mut e = NodeEditor::new(Some(path));
        let bi = crate::boot_info();
        let k = if bi.width as i32 >= CANVAS_W * 2 + 200 && bi.height as i32 >= CANVAS_H * 2 + 200 { 2 } else { 1 };
        e.player = Some(k);
        e.w = CANVAS_W * k;
        e.h = CANVAS_H * k;
        e.start();
        e
    }

    // ---------------------------------------------------------- Dateien

    fn path(&self) -> String { format!("{}/{}.rnode", DIR, self.name) }

    fn save(&mut self, sys: &mut Sys) {
        if !fs::exists(DIR) { let _ = fs::mkdir(DIR); }
        let p = self.path();
        match fs::write(&p, self.g.save().as_bytes()) {
            Ok(()) => { self.dirty = false; sys.toast(format!("Gespeichert: {}", p)); }
            Err(e) => sys.toast(format!("Speichern fehlgeschlagen: {}", e)),
        }
    }

    fn load(&mut self, p: &str) {
        let name = p.rsplit('/').next().unwrap_or("projekt").trim_end_matches(".rnode").to_string();
        if let Ok(data) = fs::read(p) {
            if let Some(g) = core::str::from_utf8(&data).ok().and_then(Graph::load) {
                self.g = g;
                self.name = name;
                self.stop();
                self.sel = None;
                self.dirty = false;
                self.ox = 30; self.oy = 30;
            }
        }
    }

    fn refresh_files(&mut self) {
        self.files.clear();
        if let Ok(list) = fs::list(DIR) {
            for e in list { if !e.dir && e.name.ends_with(".rnode") { self.files.push(e.name.clone()); } }
        }
    }

    // ---------------------------------------------------------- Ausfuehrung

    fn start(&mut self) {
        let now = ticks();
        let mut vm = Vm::new(now);
        vm.start(&self.g);
        self.vm = Some(vm);
        self.last_tick = now;
    }

    fn stop(&mut self) { self.vm = None; }

    fn running(&self) -> bool { self.vm.as_ref().map_or(false, |v| v.error.is_none()) }

    // ---------------------------------------------------------- Geometrie

    fn node_w(&self, i: usize) -> i32 {
        let n = self.g.node(i).unwrap();
        let d = &DEFS[n.def];
        let left = d.ins.iter().enumerate().map(|(k, p)| {
            let lw = font::width(p.0, FS, false);
            let boxw = if p.1 != Pin::Exec && self.g.input_link(i, k).is_none() { self.box_w(i, k) + 6 } else { 0 };
            lw + boxw
        }).max().unwrap_or(0);
        let right = d.outs.iter().map(|p| font::width(p.0, FS, false)).max().unwrap_or(0);
        (font::width(d.title, FS + 1, true) + 30).max(left + right + 44).max(110)
    }

    /// Breite eines Konstantenfelds: waechst mit dem Inhalt
    fn box_w(&self, i: usize, k: usize) -> i32 {
        let n = self.g.node(i).unwrap();
        let t: &str = if self.focus == Focus::Const(i, k) { &self.edit } else { &n.consts[k] };
        let extra = if DEFS[n.def].ins[k].1 == Pin::Color { 26 } else { 14 };
        (font::width(t, FS - 1, false) + extra).clamp(BOX_W, 260)
    }

    fn node_rect(&self, i: usize) -> (i32, i32, i32, i32) {
        let n = self.g.node(i).unwrap();
        let d = &DEFS[n.def];
        let rows = d.ins.len().max(d.outs.len()) as i32;
        (n.x + self.ox, n.y + self.oy + BAR, self.node_w(i), HEAD + rows * ROW + 8)
    }

    fn pin_pos(&self, i: usize, k: usize, out: bool) -> (i32, i32) {
        let (x, y, w, _) = self.node_rect(i);
        (if out { x + w } else { x }, y + HEAD + k as i32 * ROW + ROW / 2 + 2)
    }

    fn pin_at(&self, mx: i32, my: i32) -> Option<(usize, usize, bool)> {
        for i in (0..self.g.nodes.len()).rev() {
            let Some(n) = self.g.node(i) else { continue };
            let d = &DEFS[n.def];
            for (k, _) in d.outs.iter().enumerate() {
                let (px, py) = self.pin_pos(i, k, true);
                if (mx - px).abs() <= 9 && (my - py).abs() <= 9 { return Some((i, k, true)); }
            }
            for (k, _) in d.ins.iter().enumerate() {
                let (px, py) = self.pin_pos(i, k, false);
                if (mx - px).abs() <= 9 && (my - py).abs() <= 9 { return Some((i, k, false)); }
            }
        }
        None
    }

    fn box_rect(&self, i: usize, k: usize) -> Option<(i32, i32, i32, i32)> {
        let n = self.g.node(i)?;
        let p = DEFS[n.def].ins[k];
        if p.1 == Pin::Exec || self.g.input_link(i, k).is_some() { return None; }
        let (px, py) = self.pin_pos(i, k, false);
        let lx = px + 14 + font::width(p.0, FS, false) + if p.0.is_empty() { 0 } else { 6 };
        Some((lx, py - 9, self.box_w(i, k), 18))
    }

    fn node_at(&self, mx: i32, my: i32) -> Option<usize> {
        (0..self.g.nodes.len()).rev().find(|&i| self.g.node(i).is_some() && { let (x, y, w, h) = self.node_rect(i); hit(mx, my, x, y, w, h) })
    }

    fn preview_origin(&self) -> (i32, i32) { (canvas_w(self.w) + 12, BAR + 10) }

    // ---------------------------------------------------------- Zeichnen

    fn wire(s: &mut Screen, a: (i32, i32), b: (i32, i32), c: u32, alpha: u32, thick: bool) {
        let dx = ((b.0 - a.0).abs() / 2).max(40) as f32;
        let p = [(a.0 as f32, a.1 as f32), (a.0 as f32 + dx, a.1 as f32), (b.0 as f32 - dx, b.1 as f32), (b.0 as f32, b.1 as f32)];
        let mut prev = a;
        let steps = 28;
        for k in 1..=steps {
            let t = k as f32 / steps as f32;
            let u = 1.0 - t;
            let x = u * u * u * p[0].0 + 3.0 * u * u * t * p[1].0 + 3.0 * u * t * t * p[2].0 + t * t * t * p[3].0;
            let y = u * u * u * p[0].1 + 3.0 * u * u * t * p[1].1 + 3.0 * u * t * t * p[2].1 + t * t * t * p[3].1;
            let q = (x as i32, y as i32);
            s.line_a(prev.0, prev.1, q.0, q.1, c, alpha);
            s.line_a(prev.0, prev.1 + 1, q.0, q.1 + 1, c, alpha);
            if thick {
                s.line_a(prev.0, prev.1 - 1, q.0, q.1 - 1, c, alpha / 2);
                s.line_a(prev.0, prev.1 + 2, q.0, q.1 + 2, c, alpha / 2);
            }
            prev = q;
        }
    }

    fn pin_shape(s: &mut Screen, x: i32, y: i32, p: Pin, filled: bool, hot: bool) {
        let c = p.color();
        if p == Pin::Exec {
            // Dreieck nach rechts
            for k in 0..7 {
                let hgt = 6 - k;
                if filled || k == 0 || hgt <= 1 { s.rect(x - 4 + k, y - hgt, 1, hgt * 2 + 1, c); }
                else { s.pixel(x - 4 + k, y - hgt, c); s.pixel(x - 4 + k, y + hgt, c); }
            }
        } else {
            if filled { s.circle(x, y, 5, c); } else { s.ring(x, y, 5, c, 255); }
        }
        if hot { s.ring(x, y, 8, 0xFFFFFF, 200); }
    }

    fn draw_canvas(&mut self, s: &mut Screen, sys: &Sys) {
        let cw = canvas_w(self.w);
        let ch = self.h - BAR;
        s.rect(0, BAR, cw, ch, 0x0B0F19);
        let clip = s.clip_save();
        s.clip_to(0, BAR, cw, ch);
        // Raster
        let step = 32;
        let mut gx = self.ox.rem_euclid(step);
        while gx < cw { s.rect_a(gx, BAR, 1, ch, 0x1A2236, if (gx - self.ox) % (step * 4) == 0 { 255 } else { 130 }); gx += step; }
        let mut gy = self.oy.rem_euclid(step);
        while gy < ch { s.rect_a(0, BAR + gy, cw, 1, 0x1A2236, if (gy - self.oy) % (step * 4) == 0 { 255 } else { 130 }); gy += step; }

        let now = ticks();
        // Leitungen
        let glow = self.vm.as_ref().map(|v| v.glow.clone()).unwrap_or_default();
        for (li, l) in self.g.links.iter().enumerate() {
            let (Some(a), Some(_)) = (self.g.node(l.from), self.g.node(l.to)) else { continue };
            let pin = DEFS[a.def].outs[l.out].1;
            let p0 = self.pin_pos(l.from, l.out, true);
            let p1 = self.pin_pos(l.to, l.inp, false);
            let active = glow.contains_key(&li);
            let c = if active { blend(pin.color(), sys.accent, 140) } else { pin.color() };
            Self::wire(s, p0, p1, c, if active { 255 } else if pin == Pin::Exec { 200 } else { 170 }, active);
            if active {
                // wandernder Lichtpunkt
                let t = (now % 500) as f32 / 500.0;
                let dx = ((p1.0 - p0.0).abs() / 2).max(40) as f32;
                let u = 1.0 - t;
                let x = u * u * u * p0.0 as f32 + 3.0 * u * u * t * (p0.0 as f32 + dx) + 3.0 * u * t * t * (p1.0 as f32 - dx) + t * t * t * p1.0 as f32;
                let y = u * u * u * p0.1 as f32 + 3.0 * u * u * t * p0.1 as f32 + 3.0 * u * t * t * p1.1 as f32 + t * t * t * p1.1 as f32;
                s.circle_a(x as i32, y as i32, 5, sys.accent, 255);
            }
        }
        // Leitung, die gerade gezogen wird
        let (mx, my) = self.mouse;
        let hover_pin = self.pin_at(mx, my);
        if let Drag::Wire(i, k, out) = self.drag {
            let p = self.pin_pos(i, k, out);
            let n = self.g.node(i).unwrap();
            let pin = if out { DEFS[n.def].outs[k].1 } else { DEFS[n.def].ins[k].1 };
            if out { Self::wire(s, p, (mx, my), pin.color(), 230, false); } else { Self::wire(s, (mx, my), p, pin.color(), 230, false); }
        }
        // Nodes
        for i in 0..self.g.nodes.len() {
            let Some(n) = self.g.node(i) else { continue };
            let d = &DEFS[n.def];
            let (x, y, w, h) = self.node_rect(i);
            if x > cw || y > self.h || x + w < 0 || y + h < BAR { continue; }
            let cc = rn::cat_color(d.cat);
            s.round_rect_a(x + 3, y + 4, w, h, 8, 0x000000, 90);
            s.round_rect_a(x, y, w, h, 8, 0x141A28, 245);
            s.round_rect_a(x, y, w, HEAD, 8, cc, 255);
            s.rect(x, y + HEAD - 8, w, 8, cc);
            s.rect_a(x, y + HEAD - 1, w, 1, 0x000000, 90);
            font::draw(s, x + 10, y + 5, d.title, FS + 1, true, 0xFFFFFF);
            if self.sel == Some(i) { s.round_outline(x - 2, y - 2, w + 4, h + 4, 9, sys.accent, 255); }
            else { s.round_outline(x, y, w, h, 8, 0x2A3450, 255); }
            // Eingaenge
            for (k, p) in d.ins.iter().enumerate() {
                let (px, py) = self.pin_pos(i, k, false);
                let linked = self.g.input_link(i, k).is_some();
                let compatible = match self.drag {
                    Drag::Wire(fi, fk, true) => fi != i && DEFS[self.g.node(fi).unwrap().def].outs[fk].1.fits(p.1),
                    _ => false,
                };
                Self::pin_shape(s, px, py, p.1, linked, compatible || hover_pin == Some((i, k, false)));
                let mut lx = px + 14;
                if !p.0.is_empty() { lx += font::draw(s, lx, py - 8, p.0, FS, false, 0xC8D2E8) + 6; }
                if let Some((bx, by, bw, bh)) = self.box_rect(i, k) {
                    let editing = self.focus == Focus::Const(i, k);
                    s.round_rect_a(bx, by, bw, bh, 4, 0x070A12, 255);
                    s.round_outline(bx, by, bw, bh, 4, if editing { sys.accent } else { 0x2A3450 }, 255);
                    let txt: &str = if editing { &self.edit } else { &n.consts[k] };
                    if p.1 == Pin::Color {
                        if let Some(c) = rn::parse_color(txt) { s.rect(bx + 3, by + 3, 12, bh - 6, c); }
                    }
                    let tx = bx + if p.1 == Pin::Color { 19 } else { 5 };
                    let clip2 = s.clip_save();
                    s.clip_to(bx + 2, by, bw - 4, bh);
                    let tw = font::draw(s, tx, by + 2, txt, FS - 1, false, TEXT);
                    if editing && (now / 500) % 2 == 0 { s.rect(tx + tw + 1, by + 3, 1, bh - 6, sys.accent); }
                    s.clip_restore(clip2);
                    let _ = lx;
                }
            }
            // Ausgaenge
            for (k, p) in d.outs.iter().enumerate() {
                let (px, py) = self.pin_pos(i, k, true);
                let linked = self.g.links.iter().any(|l| l.from == i && l.out == k);
                let compatible = match self.drag {
                    Drag::Wire(fi, fk, false) => fi != i && p.1.fits(DEFS[self.g.node(fi).unwrap().def].ins[fk].1),
                    _ => false,
                };
                Self::pin_shape(s, px, py, p.1, linked, compatible || hover_pin == Some((i, k, true)));
                if !p.0.is_empty() {
                    let tw = font::width(p.0, FS, false);
                    font::draw(s, px - 14 - tw, py - 8, p.0, FS, false, 0xC8D2E8);
                }
            }
        }
        if self.g.nodes.iter().all(|n| n.is_none()) {
            let msg = "Leer. Doppelklick oder \"+ Node\" fügt einen Node hinzu.";
            let tw = font::width(msg, 16, false);
            font::draw(s, (cw - tw) / 2, BAR + ch / 2 - 10, msg, 16, false, TEXT_DIM);
        }
        // Hinweiszeile
        let hint = "Ziehen: Fläche verschieben  ·  Pin ziehen: verbinden  ·  Entf: Node löschen  ·  Doppelklick: Node hinzufügen";
        s.rect_a(0, self.h - 24, cw, 24, 0x05070C, 200);
        font::draw(s, 10, self.h - 20, hint, 12, false, TEXT_DIM);
        s.clip_restore(clip);
    }

    fn draw_panel(&mut self, s: &mut Screen, sys: &Sys) {
        let px = canvas_w(self.w);
        s.rect(px, BAR, panel_w(), self.h - BAR, 0x0E1320);
        s.rect(px, BAR, 1, self.h - BAR, 0x232C44);
        let (vx, vy) = self.preview_origin();
        // Vorschau
        s.rect(vx - 1, vy - 1, CANVAS_W + 2, CANVAS_H + 2, 0x2A3450);
        let clip = s.clip_save();
        s.clip_to(vx, vy, CANVAS_W, CANVAS_H);
        match &self.vm {
            None => {
                s.rect(vx, vy, CANVAS_W, CANVAS_H, 0x070A12);
                let m = "Vorschau – auf \"Starten\" drücken";
                let tw = font::width(m, 15, false);
                font::draw(s, vx + (CANVAS_W - tw) / 2, vy + CANVAS_H / 2 - 9, m, 15, false, TEXT_DIM);
            }
            Some(vm) => render_cmds(s, vm, vx, vy, 1),
        }
        s.clip_restore(clip);
        // Konsole
        let cy = vy + CANVAS_H + 14;
        font::draw(s, vx, cy, "Ausgabe", 14, true, TEXT);
        let box_h = (self.h - cy - 26) * 3 / 5;
        s.round_rect_a(vx, cy + 22, CANVAS_W, box_h, 6, 0x070A12, 255);
        if let Some(vm) = &self.vm {
            let lines = (box_h - 10) / 17;
            let start = vm.log.len().saturating_sub(lines.max(0) as usize);
            for (k, l) in vm.log[start..].iter().enumerate() {
                let col = if l.starts_with("Fehler") { ui::DANGER } else { 0xC8D2E8 };
                let clip2 = s.clip_save();
                s.clip_to(vx + 4, cy + 22, CANVAS_W - 8, box_h);
                font::draw(s, vx + 8, cy + 27 + k as i32 * 17, l, 13, false, col);
                s.clip_restore(clip2);
            }
        }
        // Variablen
        let vy2 = cy + 22 + box_h + 10;
        font::draw(s, vx, vy2, "Variablen", 14, true, TEXT);
        let vh = self.h - vy2 - 30;
        s.round_rect_a(vx, vy2 + 22, CANVAS_W, vh.max(0), 6, 0x070A12, 255);
        if let Some(vm) = &self.vm {
            let max = ((vh - 8) / 17).max(0) as usize;
            for (k, (name, v)) in vm.vars().iter().take(max * 2).enumerate() {
                let col = (k % 2) as i32 * (CANVAS_W / 2);
                let row = (k / 2) as i32;
                let t = format!("{} = {}", name, v.text());
                let clip2 = s.clip_save();
                s.clip_to(vx + col + 4, vy2 + 22, CANVAS_W / 2 - 8, vh);
                font::draw(s, vx + col + 8, vy2 + 27 + row * 17, &t, 13, false, sys.accent);
                s.clip_restore(clip2);
            }
        }
    }

    fn draw_bar(&mut self, s: &mut Screen, sys: &Sys, mx: i32, my: i32) {
        s.rect(0, 0, self.w, BAR, 0x111725);
        s.rect(0, BAR - 1, self.w, 1, 0x232C44);
        let running = self.running();
        let btns = self.buttons();
        for (k, (x, w, label)) in btns.iter().enumerate() {
            let primary = k == 0;
            let lbl: &str = if k == 0 && running { "Stopp" } else { label };
            ui::button(s, *x, 8, *w, 30, lbl, sys.accent, hit(mx, my, *x, 8, *w, 30), primary);
        }
        // Projektname
        let nx = btns.last().map(|b| b.0 + b.1 + 18).unwrap_or(10);
        font::draw(s, nx, 15, "Projekt:", 14, false, TEXT_DIM);
        let fx = nx + 62;
        let editing = self.focus == Focus::Name;
        s.round_rect_a(fx, 9, 190, 28, 6, 0x070A12, 255);
        s.round_outline(fx, 9, 190, 28, 6, if editing { sys.accent } else { 0x2A3450 }, 255);
        let t = if editing { &self.edit } else { &self.name };
        let tw = font::draw(s, fx + 8, 14, t, 15, false, TEXT);
        if editing && (ticks() / 500) % 2 == 0 { s.rect(fx + 9 + tw, 14, 1, 18, sys.accent); }
        if !editing { font::draw(s, fx + 12 + tw, 15, ".rnode", 13, false, TEXT_DIM); }
        if self.dirty { s.circle(fx + 200, 23, 4, 0xFFC24D); }
        // Status rechts
        let status = match &self.vm {
            Some(v) if v.error.is_some() => ("Angehalten (Fehler)", ui::DANGER),
            Some(_) => ("Läuft", sys.accent),
            None => ("Bereit", TEXT_DIM),
        };
        let tw = font::width(status.0, 14, true);
        let sx = canvas_w(self.w) - tw - 18;
        if sx > fx + 220 {
            s.circle(sx - 10, 23, 4, status.1);
            font::draw(s, sx, 15, status.0, 14, true, status.1);
        }
    }

    fn buttons(&self) -> [(i32, i32, &'static str); 6] {
        [(10, 104, "Starten"), (122, 84, "+ Node"), (214, 92, "Speichern"), (314, 80, "Öffnen"), (402, 64, "Neu"), (474, 84, "Als App")]
    }

    fn palette_items(&self) -> Vec<usize> {
        let q = self.search.to_lowercase();
        let mut v: Vec<usize> = (0..DEFS.len()).filter(|&i| q.is_empty() || DEFS[i].title.to_lowercase().contains(&q) || DEFS[i].cat.to_lowercase().contains(&q)).collect();
        v.sort_by_key(|&i| rn::CATS.iter().position(|c| c.0 == DEFS[i].cat).unwrap_or(99));
        v
    }

    fn palette_rect(&self, ax: i32, ay: i32) -> (i32, i32, i32, i32) {
        let (w, h) = (300, 420.min(self.h - BAR - 20));
        (ax.clamp(6, (canvas_w(self.w) - w - 6).max(6)), ay.clamp(BAR + 6, (self.h - h - 6).max(BAR + 6)), w, h)
    }

    fn draw_overlay(&mut self, s: &mut Screen, sys: &Sys, mx: i32, my: i32) {
        match self.overlay {
            Overlay::None => {}
            Overlay::Palette(ax, ay) => {
                let (x, y, w, h) = self.palette_rect(ax, ay);
                s.round_rect_a(x + 4, y + 6, w, h, 10, 0x000000, 120);
                s.round_rect_a(x, y, w, h, 10, 0x121827, 250);
                s.round_outline(x, y, w, h, 10, sys.accent, 160);
                // Suche
                s.round_rect_a(x + 10, y + 10, w - 20, 30, 6, 0x070A12, 255);
                let t: &str = if self.search.is_empty() { "Suchen …" } else { &self.search };
                let tw = font::draw(s, x + 20, y + 16, t, 15, false, if self.search.is_empty() { TEXT_DIM } else { TEXT });
                if (ticks() / 500) % 2 == 0 { s.rect(x + 20 + if self.search.is_empty() { 0 } else { tw + 1 }, y + 16, 1, 18, sys.accent); }
                let items = self.palette_items();
                let clip = s.clip_save();
                s.clip_to(x, y + 46, w, h - 52);
                let mut yy = y + 50 - self.pal_scroll;
                let mut cat = "";
                for i in items {
                    let d = &DEFS[i];
                    if d.cat != cat {
                        cat = d.cat;
                        font::draw(s, x + 14, yy + 4, cat, 12, true, rn::cat_color(cat) | 0x404040);
                        yy += 24;
                    }
                    let hov = hit(mx, my, x + 6, yy, w - 12, 24);
                    if hov { s.round_rect_a(x + 6, yy, w - 12, 24, 5, sys.accent, 50); }
                    s.circle(x + 20, yy + 12, 4, rn::cat_color(d.cat) | 0x202020);
                    font::draw(s, x + 32, yy + 4, d.title, 14, false, TEXT);
                    yy += 24;
                }
                s.clip_restore(clip);
            }
            Overlay::Open => {
                let (w, h) = (360, 360);
                let (x, y) = ((self.w - w) / 2, (self.h - h) / 2);
                s.round_rect_a(x + 4, y + 6, w, h, 10, 0x000000, 120);
                s.round_rect_a(x, y, w, h, 10, 0x121827, 250);
                s.round_outline(x, y, w, h, 10, sys.accent, 160);
                font::draw(s, x + 16, y + 14, "Projekt öffnen", 17, true, TEXT);
                font::draw(s, x + 16, y + 38, "aus /projekte", 13, false, TEXT_DIM);
                if self.files.is_empty() {
                    font::draw(s, x + 16, y + 80, "Noch keine gespeicherten Projekte.", 14, false, TEXT_DIM);
                }
                for (k, f) in self.files.iter().take(10).enumerate() {
                    let yy = y + 66 + k as i32 * 28;
                    let hov = hit(mx, my, x + 10, yy, w - 20, 26);
                    if hov { s.round_rect_a(x + 10, yy, w - 20, 26, 5, sys.accent, 50); }
                    font::draw(s, x + 22, yy + 5, f, 14, false, TEXT);
                }
                ui::button(s, x + w - 110, y + h - 44, 96, 30, "Abbrechen", sys.accent, hit(mx, my, x + w - 110, y + h - 44, 96, 30), false);
            }
        }
    }

    // ---------------------------------------------------------- Eingabe

    fn commit_edit(&mut self) {
        match self.focus {
            Focus::Const(i, k) => {
                let v = self.edit.clone();
                if let Some(Some(n)) = self.g.nodes.get_mut(i) { if n.consts[k] != v { n.consts[k] = v; self.dirty = true; } }
            }
            Focus::Name => {
                let clean: String = self.edit.chars().filter(|c| c.is_alphanumeric() || *c == '-' || *c == '_').take(40).collect();
                if !clean.is_empty() && clean != self.name { self.name = clean; self.dirty = true; }
            }
            _ => {}
        }
        self.focus = Focus::None;
        self.edit.clear();
    }

    fn add_node(&mut self, def: usize, sx: i32, sy: i32) {
        let id = DEFS[def].id;
        let i = self.g.add(id, sx - self.ox, sy - BAR - self.oy, &[]);
        self.sel = Some(i);
        self.dirty = true;
    }

    fn down(&mut self, x: i32, y: i32, sys: &mut Sys) {
        // Overlay zuerst
        match self.overlay {
            Overlay::Palette(ax, ay) => {
                let (px, py, w, h) = self.palette_rect(ax, ay);
                if hit(x, y, px, py, w, h) {
                    let mut yy = py + 50 - self.pal_scroll;
                    let mut cat = "";
                    for i in self.palette_items() {
                        if DEFS[i].cat != cat { cat = DEFS[i].cat; yy += 24; }
                        if y >= py + 46 && hit(x, y, px + 6, yy, w - 12, 24) {
                            self.overlay = Overlay::None;
                            self.focus = Focus::None;
                            self.add_node(i, ax, ay);
                            return;
                        }
                        yy += 24;
                    }
                    return;
                }
                self.overlay = Overlay::None;
                self.focus = Focus::None;
                return;
            }
            Overlay::Open => {
                let (w, h) = (360, 360);
                let (ox, oy) = ((self.w - w) / 2, (self.h - h) / 2);
                for k in 0..self.files.len().min(10) {
                    if hit(x, y, ox + 10, oy + 66 + k as i32 * 28, w - 20, 26) {
                        let p = format!("{}/{}", DIR, self.files[k]);
                        self.overlay = Overlay::None;
                        self.load(&p);
                        sys.toast(format!("Geöffnet: {}", p));
                        return;
                    }
                }
                self.overlay = Overlay::None;
                return;
            }
            Overlay::None => {}
        }
        if self.focus != Focus::None { self.commit_edit(); }

        // Werkzeugleiste
        if y < BAR {
            for (k, (bx, bw, _)) in self.buttons().iter().enumerate() {
                if hit(x, y, *bx, 8, *bw, 30) {
                    match k {
                        0 => if self.running() { self.stop() } else { self.start() },
                        1 => {
                            let cw = canvas_w(self.w);
                            self.search.clear(); self.pal_scroll = 0;
                            self.overlay = Overlay::Palette(cw / 2 - 150, BAR + 40);
                            self.focus = Focus::Search;
                        }
                        2 => self.save(sys),
                        3 => { self.refresh_files(); self.overlay = Overlay::Open; }
                        5 => {
                            // als App: in /programme speichern und gleich im App-Modus starten
                            self.save(sys);
                            if !fs::exists("/programme") { let _ = fs::mkdir("/programme"); }
                            let p = format!("/programme/{}.rnode", self.name);
                            match fs::write(&p, self.g.save().as_bytes()) {
                                Ok(()) => {
                                    sys.toast(format!("App gespeichert: {} – im Dateimanager per Doppelklick starten", p));
                                    sys.action = Some(super::Action::PlayNodes(p));
                                }
                                Err(e) => sys.toast(format!("Speichern fehlgeschlagen: {}", e)),
                            }
                        }
                        _ => {
                            self.stop();
                            self.g = Graph::default();
                            self.g.add("start", 60, 60, &[]);
                            self.name = String::from("neu");
                            self.sel = None; self.ox = 30; self.oy = 30; self.dirty = true;
                        }
                    }
                    return;
                }
            }
            let nx = self.buttons()[5].0 + self.buttons()[5].1 + 18 + 62;
            if hit(x, y, nx, 9, 190, 28) { self.focus = Focus::Name; self.edit = self.name.clone(); }
            return;
        }

        // Vorschau / Panel
        if x >= canvas_w(self.w) {
            let (vx, vy) = self.preview_origin();
            if hit(x, y, vx, vy, CANVAS_W, CANVAS_H) {
                if let Some(vm) = &mut self.vm { if vm.error.is_none() { vm.click(&self.g, x - vx, y - vy); } }
            }
            return;
        }

        // Canvas: Doppelklick?
        let now = ticks();
        let dbl = now - self.last_click.0 < 500 && (x - self.last_click.1).abs() < 6 && (y - self.last_click.2).abs() < 6;
        self.last_click = (now, x, y);

        // Konstantenfeld
        for i in (0..self.g.nodes.len()).rev() {
            let Some(n) = self.g.node(i) else { continue };
            for k in 0..DEFS[n.def].ins.len() {
                if let Some((bx, by, bw, bh)) = self.box_rect(i, k) {
                    if hit(x, y, bx, by, bw, bh) {
                        self.edit = n.consts[k].clone();
                        self.focus = Focus::Const(i, k);
                        self.sel = Some(i);
                        return;
                    }
                }
            }
        }
        // Pin
        if let Some((i, k, out)) = self.pin_at(x, y) {
            if !out {
                let n = self.g.node(i).unwrap();
                let is_exec = DEFS[n.def].ins[k].1 == Pin::Exec;
                // Daten-Eingang mit Leitung: Leitung abziehen und neu ansetzen
                if !is_exec {
                    if let Some(l) = self.g.input_link(i, k) {
                        self.g.links.retain(|m| *m != l);
                        self.drag = Drag::Wire(l.from, l.out, true);
                        self.dirty = true;
                        return;
                    }
                }
            }
            self.drag = Drag::Wire(i, k, out);
            return;
        }
        // Node
        if let Some(i) = self.node_at(x, y) {
            self.sel = Some(i);
            let n = self.g.node(i).unwrap();
            self.drag = Drag::Move(i, x - n.x - self.ox, y - n.y - self.oy);
            // nach vorne holen
            return;
        }
        self.sel = None;
        if dbl {
            self.search.clear(); self.pal_scroll = 0;
            self.overlay = Overlay::Palette(x, y);
            self.focus = Focus::Search;
            return;
        }
        self.drag = Drag::Pan(x - self.ox, y - self.oy);
    }

    fn up(&mut self) {
        if let Drag::Wire(i, k, out) = self.drag {
            let (mx, my) = self.mouse;
            if let Some((j, m, out2)) = self.pin_at(mx, my) {
                if out != out2 {
                    let ok = if out { self.g.connect(i, k, j, m) } else { self.g.connect(j, m, i, k) };
                    if ok { self.dirty = true; }
                }
            } else if out && mx < canvas_w(self.w) && my > BAR {
                // ins Leere gezogen: Palette oeffnen (Verbindung folgt nicht automatisch)
            } else if !out {
                // Ausfuehrungs-Eingang ins Leere: eingehende Leitungen loesen
                let before = self.g.links.len();
                self.g.links.retain(|l| !(l.to == i && l.inp == k));
                if self.g.links.len() != before { self.dirty = true; }
            }
        }
        self.drag = Drag::None;
    }
}

impl App for NodeEditor {
    fn kind(&self) -> AppKind { AppKind::Nodes }
    fn size(&self) -> (i32, i32) { (self.w, self.h) }
    fn resizable(&self) -> bool { self.player.is_none() }
    fn resize(&mut self, w: i32, h: i32) { if self.player.is_none() { self.w = w.max(700); self.h = h.max(400); } }
    fn title(&self) -> Option<&str> { Some(&self.title_buf) }

    fn draw(&mut self, s: &mut Screen, sys: &mut Sys, mx: i32, my: i32) {
        self.mouse = (mx, my);
        self.title_buf = format!("{}{}.rnode - RostNodes", if self.dirty { "* " } else { "" }, self.name);
        // Ausfuehrung: ein Schritt pro gezeichnetem Bild
        let now = ticks();
        if let Some(vm) = &mut self.vm {
            if vm.error.is_none() {
                let dt = ((now - self.last_tick) as f64 / 1000.0).min(0.25);
                vm.frame(&self.g, now, dt);
            }
        }
        self.last_tick = now;
        if let Some(k) = self.player {
            self.title_buf = self.name.clone();
            match &self.vm {
                Some(vm) => {
                    render_cmds(s, vm, 0, 0, k);
                    if let Some(e) = &vm.error {
                        s.rect_a(0, self.h - 30, self.w, 30, 0x000000, 200);
                        font::draw(s, 10, self.h - 24, &format!("Fehler: {}", e), 14, false, ui::DANGER);
                    }
                }
                None => s.rect(0, 0, self.w, self.h, 0x000000),
            }
            return;
        }
        self.draw_canvas(s, sys);
        self.draw_panel(s, sys);
        self.draw_bar(s, sys, mx, my);
        self.draw_overlay(s, sys, mx, my);
    }

    fn event(&mut self, ev: Ev, sys: &mut Sys) {
        if let Some(k) = self.player {
            if let Some(vm) = &mut self.vm {
                if vm.error.is_none() {
                    match ev {
                        Ev::Down(x, y) => vm.click(&self.g, x / k, y / k),
                        Ev::Char(c) => vm.key(&self.g, c),
                        Ev::Key(input::F5) => { self.start(); }
                        _ => {}
                    }
                }
            }
            return;
        }
        match ev {
            Ev::Button(..) | Ev::Raw(..) => {}
            Ev::Scroll(d, _, _) => {
                if matches!(self.overlay, Overlay::Palette(..)) { self.pal_scroll = (self.pal_scroll + d * 48).max(0); }
                else { self.oy -= d * 48; }
            }
            Ev::Down(x, y) => { self.mouse = (x, y); self.down(x, y, sys); }
            Ev::Drag(x, y) => {
                self.mouse = (x, y);
                match self.drag {
                    Drag::Pan(ax, ay) => { self.ox = x - ax; self.oy = y - ay; }
                    Drag::Move(i, ax, ay) => {
                        if let Some(Some(n)) = self.g.nodes.get_mut(i) {
                            // am 8er-Raster einrasten
                            let nx = ((x - ax - self.ox) + 4).div_euclid(8) * 8;
                            let ny = ((y - ay - self.oy) + 4).div_euclid(8) * 8;
                            if nx != n.x || ny != n.y { n.x = nx; n.y = ny; self.dirty = true; }
                        }
                    }
                    _ => {}
                }
            }
            Ev::Up => self.up(),
            Ev::Char(c) => match self.focus {
                Focus::Const(..) | Focus::Name => { if self.edit.chars().count() < 120 { self.edit.push(c); } }
                Focus::Search => { self.search.push(c); self.pal_scroll = 0; }
                Focus::None => {
                    if let Some(vm) = &mut self.vm { if vm.error.is_none() { vm.key(&self.g, c); } }
                }
            },
            Ev::Key(k) => match (k, self.focus) {
                (input::ENTER, Focus::Search) => {
                    if let (Overlay::Palette(ax, ay), Some(&i)) = (self.overlay, self.palette_items().first()) {
                        self.overlay = Overlay::None; self.focus = Focus::None;
                        self.add_node(i, ax, ay);
                    }
                }
                (input::ENTER, _) | (input::TAB, _) => self.commit_edit(),
                (input::ESC, _) => { self.overlay = Overlay::None; self.focus = Focus::None; self.edit.clear(); }
                (input::BACKSPACE, Focus::Search) => { self.search.pop(); }
                (input::BACKSPACE, Focus::Const(..)) | (input::BACKSPACE, Focus::Name) => { self.edit.pop(); }
                (input::DOWN, Focus::Search) => self.pal_scroll += 24,
                (input::UP, Focus::Search) => self.pal_scroll = (self.pal_scroll - 24).max(0),
                (input::DELETE, Focus::None) | (input::BACKSPACE, Focus::None) => {
                    if let Some(i) = self.sel.take() { self.g.remove_node(i); self.dirty = true; }
                }
                (input::F5, _) => { self.commit_edit(); if self.running() { self.stop(); } self.start(); }
                (input::LEFT, Focus::None) => self.ox += 40,
                (input::RIGHT, Focus::None) => self.ox -= 40,
                (input::UP, Focus::None) => self.oy += 40,
                (input::DOWN, Focus::None) => self.oy -= 40,
                _ => {}
            },
        }
        let _ = sys;
    }
}
