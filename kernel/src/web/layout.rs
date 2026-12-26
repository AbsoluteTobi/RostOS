//! Layout: berechnet aus DOM + Stilen, wo was auf der Seite steht.
//! Ergebnis ist eine Zeichenliste (Rechtecke, Texte, Bilder, Felder) plus
//! klickbare Bereiche (Links, Formularfelder) und Sprungmarken (#id).

extern crate alloc;

use super::css::{Align, Display, Len, Style};
use super::html::{collapse, Dom, Kind};
use crate::font;
use alloc::collections::BTreeMap;
use alloc::rc::Rc;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

#[derive(Clone)]
pub enum Item {
    Rect { x: i32, y: i32, w: i32, h: i32, color: u32, radius: i32 },
    Border { x: i32, y: i32, w: i32, h: i32, b: [i32; 4], color: u32 },
    Text { x: i32, y: i32, text: String, size: u16, bold: bool, mono: bool, color: u32, underline: bool, strike: bool },
    Image { x: i32, y: i32, w: i32, h: i32, src: Rc<str> },
    Placeholder { x: i32, y: i32, w: i32, h: i32, alt: String },
    Field { x: i32, y: i32, w: i32, h: i32, node: usize },
}

impl Item {
    pub fn top(&self) -> i32 {
        match self { Item::Rect { y, .. } | Item::Border { y, .. } | Item::Text { y, .. } | Item::Image { y, .. } | Item::Placeholder { y, .. } | Item::Field { y, .. } => *y }
    }
    pub fn bottom(&self) -> i32 {
        match self {
            Item::Rect { y, h, .. } | Item::Border { y, h, .. } | Item::Image { y, h, .. } | Item::Placeholder { y, h, .. } | Item::Field { y, h, .. } => y + h,
            Item::Text { y, size, .. } => y + *size as i32 * 2,
        }
    }
}

pub struct LinkBox { pub x: i32, pub y: i32, pub w: i32, pub h: i32, pub href: Rc<str> }

#[derive(Clone, Copy, PartialEq)]
pub enum FieldKind { Text, Password, Submit, Button, Checkbox, Radio, Select, TextArea }

pub struct FieldBox { pub x: i32, pub y: i32, pub w: i32, pub h: i32, pub node: usize, pub kind: FieldKind, pub size: u16 }

pub struct Layout {
    pub items: Vec<Item>,
    pub links: Vec<LinkBox>,
    pub fields: Vec<FieldBox>,
    pub anchors: Vec<(String, i32)>,
    pub height: i32,
    pub width: i32,
    pub bg: u32,
    /// Bilder, die gebraucht werden (noch nicht geladen)
    pub wanted_images: Vec<String>,
}

pub struct Input<'a> {
    pub dom: &'a Dom,
    pub styles: &'a [Style],
    pub width: i32,
    pub zoom: f32,
    /// Bildgroesse nach Adresse (wenn geladen)
    pub image_size: &'a dyn Fn(&str) -> Option<(i32, i32)>,
    /// relative Adresse -> absolute
    pub resolve: &'a dyn Fn(&str) -> Option<String>,
    /// aktueller Wert eines Formularfelds
    pub field_text: &'a dyn Fn(usize) -> String,
}

enum Atom {
    Word { text: String, st: usize, link: Option<Rc<str>> },
    Space { st: usize },
    Break,
    Img { w: i32, h: i32, src: Option<Rc<str>>, alt: String, link: Option<Rc<str>> },
    Field { node: usize, kind: FieldKind, w: i32, h: i32 },
}

struct L<'a> {
    i: &'a Input<'a>,
    out: Layout,
    intrinsic: BTreeMap<usize, f32>,
    depth: u32,
}

fn is_block(d: Display) -> bool {
    matches!(d, Display::Block | Display::ListItem | Display::Table | Display::Row | Display::Cell | Display::Flex)
}

impl<'a> L<'a> {
    fn st(&self, n: usize) -> &Style { &self.i.styles[n] }
    fn px(&self, l: Len, base: f32) -> f32 {
        match l { Len::Px(v) => v * self.i.zoom, Len::Pct(p) => base * p / 100.0, Len::Auto => 0.0 }
    }
    fn size_of(&self, st: &Style) -> u16 { (st.font_size * self.i.zoom).clamp(6.0, 120.0) as u16 }

    fn displayed(&self, n: usize) -> bool {
        match &self.i.dom.nodes[n].kind {
            Kind::Text(_) => true,
            Kind::Element { tag, .. } => {
                let st = self.st(n);
                if st.display == Display::None { return false; }
                if tag == "input" && self.i.dom.attr(n, "type").map_or(false, |t| t.eq_ignore_ascii_case("hidden")) { return false; }
                true
            }
        }
    }

    fn block_level(&self, n: usize) -> bool {
        match &self.i.dom.nodes[n].kind { Kind::Text(_) => false, Kind::Element { .. } => is_block(self.st(n).display) }
    }

    // ------------------------------------------------------------ Bloecke

    /// Block an (x, y) mit verfuegbarer Breite `avail`. Liefert (Hoehe ohne
    /// Aussenabstand oben/unten, Abstand oben, Abstand unten).
    fn block(&mut self, n: usize, x: i32, y: i32, avail: i32) -> (i32, i32, i32) {
        if !self.displayed(n) || self.depth > 160 || self.out.items.len() > 150_000 { return (0, 0, 0); }
        self.depth += 1;
        let st = self.st(n).clone();
        let af = avail as f32;
        let mt = self.px(st.margin[0], af) as i32;
        let mb = self.px(st.margin[2], af) as i32;
        let mut ml = self.px(st.margin[3], af) as i32;
        let mr = self.px(st.margin[1], af) as i32;
        let b = [st.border[0] as i32, st.border[1] as i32, st.border[2] as i32, st.border[3] as i32];
        let p = [self.px(st.padding[0], af) as i32, self.px(st.padding[1], af) as i32, self.px(st.padding[2], af) as i32, self.px(st.padding[3], af) as i32];
        let deco = b[1] + b[3] + p[1] + p[3];
        let mut outer = avail - ml.max(0) - mr.max(0);
        if st.width != Len::Auto { outer = (self.px(st.width, af) as i32).max(deco + 1).min(avail.max(deco + 1)); }
        if st.max_width != Len::Auto { outer = outer.min((self.px(st.max_width, af) as i32 + deco).max(deco + 1)); }
        let tag = self.i.dom.tag(n);
        if (st.margin[1] == Len::Auto && st.margin[3] == Len::Auto) && outer < avail || tag == "center" && outer < avail {
            ml = (avail - outer) / 2;
        }
        let bx = x + ml;
        let cx = bx + b[3] + p[3];
        let cw = (outer - deco).max(1);
        let cy = y + b[0] + p[0];
        // Hintergrund kommt vor den Inhalt; Groesse steht erst am Ende fest
        let bg_slot = if st.bg.is_some() { self.out.items.push(Item::Rect { x: 0, y: 0, w: 0, h: 0, color: 0, radius: 0 }); Some(self.out.items.len() - 1) } else { None };
        if let Some(id) = self.i.dom.attr(n, "id") { self.out.anchors.push((id.to_string(), y)); }
        let marker_y = cy;
        let content_h = match st.display {
            Display::Table => self.table(n, cx, cy, cw),
            Display::Flex if !st.flex_col => self.flex_row(n, cx, cy, cw),
            _ => self.children(n, cx, cy, cw),
        };
        let mut h = content_h + p[0] + p[2] + b[0] + b[2];
        if let Len::Px(hv) = st.height { if tag == "div" || tag == "section" { h = h.max((hv * self.i.zoom) as i32); } }
        if st.display == Display::ListItem && !st.list_none { self.marker(n, &st, cx, marker_y); }
        if let Some(slot) = bg_slot {
            self.out.items[slot] = Item::Rect { x: bx, y, w: outer, h, color: st.bg.unwrap(), radius: st.radius as i32 };
        }
        if b.iter().any(|&v| v > 0) {
            self.out.items.push(Item::Border { x: bx, y, w: outer, h, b, color: st.border_color });
        }
        if tag == "hr" && h == 0 {
            self.out.items.push(Item::Rect { x: bx, y, w: outer, h: 1, color: 0xC8CCD4, radius: 0 });
            h = 1;
        }
        self.depth -= 1;
        (h, mt, mb)
    }

    /// Listenpunkt bzw. Nummer links neben dem ersten Listeneintrag
    fn marker(&mut self, n: usize, st: &Style, cx: i32, y: i32) {
        let dom = self.i.dom;
        let parent = dom.nodes[n].parent;
        let ordered = dom.tag(parent) == "ol";
        let size = self.size_of(st);
        let text = if ordered {
            let start: i32 = dom.attr(parent, "start").and_then(|s| s.parse().ok()).unwrap_or(1);
            let idx = dom.nodes[parent].children.iter().filter(|&&c| dom.tag(c) == "li").position(|&c| c == n).unwrap_or(0) as i32;
            alloc::format!("{}.", start + idx)
        } else { String::from("•") };
        let w = font::width(&text, size, st.bold);
        let (_, lh) = font::line_metrics(size);
        let line = (lh as f32 * st.line_height.max(1.0)) as i32;
        self.out.items.push(Item::Text { x: cx - w - 6, y: y + (line - lh) / 2, text, size, bold: st.bold, mono: false, color: st.color, underline: false, strike: false });
    }

    /// Kinder eines Blocks: Bloecke untereinander, Inline-Inhalt als Zeilen
    fn children(&mut self, n: usize, x: i32, y: i32, w: i32) -> i32 {
        let kids: Vec<usize> = self.i.dom.nodes[n].children.clone();
        let mut cy = y;
        let mut pending_mb = 0;
        let mut first = true;
        let mut run: Vec<usize> = Vec::new();
        for (k, &c) in kids.iter().enumerate() {
            let block = self.displayed(c) && self.block_level(c);
            if !block { run.push(c); }
            if block || k + 1 == kids.len() {
                if !run.is_empty() {
                    let r = core::mem::take(&mut run);
                    let h = self.inline_run(n, &r, x, cy + if first { 0 } else { pending_mb }, w);
                    if h > 0 { cy += if first { 0 } else { pending_mb } + h; pending_mb = 0; first = false; }
                }
                if block {
                    // Abstaende benachbarter Bloecke fallen zusammen (der groessere gilt)
                    let mt = self.px(self.st(c).margin[0], w as f32) as i32;
                    let gap = if first { mt } else { pending_mb.max(mt) };
                    let (h, _, mb) = self.block(c, x, cy + gap, w);
                    if h > 0 || mt > 0 || mb > 0 {
                        cy += gap + h;
                        pending_mb = mb;
                        first = false;
                    }
                }
            }
        }
        cy + pending_mb.max(0) - y
    }

    // ------------------------------------------------------------ Inline-Inhalt

    fn link_of(&self, n: usize) -> Option<Rc<str>> {
        let dom = self.i.dom;
        let mut p = n;
        for _ in 0..40 {
            if dom.tag(p) == "a" {
                if let Some(h) = dom.attr(p, "href") { return (self.i.resolve)(h).map(|s| Rc::from(s.as_str())); }
            }
            if p == 0 { break; }
            p = dom.nodes[p].parent;
        }
        None
    }

    fn field_kind(&self, n: usize) -> Option<FieldKind> {
        let dom = self.i.dom;
        Some(match dom.tag(n) {
            "input" => match dom.attr(n, "type").unwrap_or("text").to_ascii_lowercase().as_str() {
                "submit" | "image" => FieldKind::Submit,
                "button" | "reset" => FieldKind::Button,
                "checkbox" => FieldKind::Checkbox,
                "radio" => FieldKind::Radio,
                "password" => FieldKind::Password,
                "hidden" | "file" | "range" | "color" => return None,
                _ => FieldKind::Text,
            },
            "button" => FieldKind::Submit,
            "select" => FieldKind::Select,
            "textarea" => FieldKind::TextArea,
            _ => return None,
        })
    }

    /// Inline-Teilbaum in eine Folge von Woertern, Bildern usw. zerlegen
    fn atoms(&mut self, n: usize, out: &mut Vec<Atom>) {
        if !self.displayed(n) || out.len() > 60_000 { return; }
        let dom = self.i.dom;
        match &dom.nodes[n].kind {
            Kind::Text(t) => {
                let p = dom.nodes[n].parent;
                let st = &self.i.styles[p];
                if st.hidden { return; }
                let link = self.link_of(p);
                if st.pre {
                    for (k, line) in t.split('\n').enumerate() {
                        if k > 0 { out.push(Atom::Break); }
                        let line = line.replace('\t', "    ");
                        if !line.is_empty() { out.push(Atom::Word { text: line, st: p, link: link.clone() }); }
                    }
                    return;
                }
                let upper = st.upper;
                let mut word = String::new();
                for c in t.chars() {
                    if c.is_whitespace() && c != '\u{a0}' {
                        if !word.is_empty() { out.push(Atom::Word { text: core::mem::take(&mut word), st: p, link: link.clone() }); }
                        if !matches!(out.last(), Some(Atom::Space { .. }) | Some(Atom::Break) | None) { out.push(Atom::Space { st: p }); }
                    } else if c != '\u{ad}' && c != '\u{200b}' {
                        if upper { for u in c.to_uppercase() { word.push(u); } } else { word.push(if c == '\u{a0}' { ' ' } else { c }); }
                    }
                }
                if !word.is_empty() { out.push(Atom::Word { text: word, st: p, link }); }
            }
            Kind::Element { tag, .. } => {
                let tag = tag.as_str();
                if tag == "br" { out.push(Atom::Break); return; }
                if tag == "img" {
                    let st = self.st(n).clone();
                    let src = dom.attr(n, "src").or_else(|| dom.attr(n, "data-src")).and_then(|s| (self.i.resolve)(s)).map(|s| Rc::<str>::from(s.as_str()));
                    let alt = dom.attr(n, "alt").unwrap_or("").to_string();
                    let aw: Option<i32> = dom.attr(n, "width").and_then(|v| v.trim_end_matches("px").parse().ok());
                    let ah: Option<i32> = dom.attr(n, "height").and_then(|v| v.trim_end_matches("px").parse().ok());
                    let cw = if let Len::Px(v) = st.width { Some(v as i32) } else { aw };
                    let ch = if let Len::Px(v) = st.height { Some(v as i32) } else { ah };
                    let natural = src.as_deref().and_then(|s| (self.i.image_size)(s));
                    if natural.is_none() { if let Some(s) = &src { if !self.out.wanted_images.iter().any(|w| w.as_str() == &**s) { self.out.wanted_images.push(s.to_string()); } } }
                    let z = self.i.zoom;
                    let (w, h) = match (cw, ch, natural) {
                        (Some(w), Some(h), _) => (w, h),
                        (Some(w), None, Some((nw, nh))) => (w, (w as i64 * nh as i64 / nw.max(1) as i64) as i32),
                        (None, Some(h), Some((nw, nh))) => ((h as i64 * nw as i64 / nh.max(1) as i64) as i32, h),
                        (None, None, Some((nw, nh))) => (nw, nh),
                        (Some(w), None, None) => (w, if alt.is_empty() { 0 } else { 20 }),
                        (None, Some(h), None) => (if alt.is_empty() { 0 } else { 120 }, h),
                        (None, None, None) => (0, 0),
                    };
                    let (w, h) = ((w as f32 * z) as i32, (h as f32 * z) as i32);
                    if w > 0 && h > 0 || !alt.is_empty() {
                        out.push(Atom::Img { w: w.max(if natural.is_none() && !alt.is_empty() { font::width(&alt, 13, false) + 8 } else { 0 }), h: h.max(if natural.is_none() && !alt.is_empty() { 20 } else { 0 }), src, alt, link: self.link_of(n) });
                    }
                    return;
                }
                if let Some(kind) = self.field_kind(n) {
                    let st = self.st(n).clone();
                    let size = self.size_of(&st).max(13);
                    let (_, lh) = font::line_metrics(size);
                    let label = (self.i.field_text)(n);
                    let (w, h) = match kind {
                        FieldKind::Checkbox | FieldKind::Radio => (18, 18),
                        FieldKind::Submit | FieldKind::Button => (font::width(&label, size, false) + 24, lh + 12),
                        FieldKind::TextArea => {
                            let rows: i32 = dom.attr(n, "rows").and_then(|v| v.parse().ok()).unwrap_or(3);
                            let cols: i32 = dom.attr(n, "cols").and_then(|v| v.parse().ok()).unwrap_or(40);
                            (cols * size as i32 / 2, rows * lh + 12)
                        }
                        FieldKind::Select => (font::width(&label, size, false).max(60) + 34, lh + 12),
                        _ => {
                            let chars: i32 = dom.attr(n, "size").and_then(|v| v.parse().ok()).unwrap_or(24);
                            (chars.clamp(4, 80) * size as i32 * 11 / 20, lh + 12)
                        }
                    };
                    let w = if let Len::Px(v) = st.width { (v * self.i.zoom) as i32 } else { w };
                    out.push(Atom::Field { node: n, kind, w, h });
                    return;
                }
                let kids = dom.nodes[n].children.clone();
                for c in kids {
                    if self.displayed(c) && self.block_level(c) {
                        // Block mitten in Inline-Inhalt: als Zeilenumbruch behandeln
                        out.push(Atom::Break);
                        self.atoms(c, out);
                        out.push(Atom::Break);
                    } else {
                        self.atoms(c, out);
                    }
                }
            }
        }
    }

    /// Zeilen setzen. Liefert die Hoehe.
    fn inline_run(&mut self, block: usize, nodes: &[usize], x: i32, y: i32, w: i32) -> i32 {
        let mut atoms = Vec::new();
        for &n in nodes { self.atoms(n, &mut atoms); }
        // fuehrende/abschliessende Leerzeichen weg
        while matches!(atoms.first(), Some(Atom::Space { .. })) { atoms.remove(0); }
        while matches!(atoms.last(), Some(Atom::Space { .. })) { atoms.pop(); }
        if atoms.iter().all(|a| matches!(a, Atom::Space { .. } | Atom::Break)) {
            let breaks = atoms.iter().filter(|a| matches!(a, Atom::Break)).count() as i32;
            if breaks == 0 { return 0; }
            let st = self.st(block).clone();
            let (_, lh) = font::line_metrics(self.size_of(&st));
            return breaks * (lh as f32 * st.line_height) as i32;
        }
        let bst = self.st(block).clone();
        let align = bst.align;
        let nowrap = bst.nowrap || bst.pre;

        struct Placed { x: f32, w: f32, h: i32, a: usize }
        let mut lines: Vec<(Vec<Placed>, f32, i32)> = Vec::new(); // (Elemente, Breite, Zeilenhoehe)
        let mut cur: Vec<Placed> = Vec::new();
        let mut cx = 0.0f32;
        let mut lineh = 0;
        let lh_of = |me: &L, st: usize| -> i32 {
            let s = me.st(st);
            let (_, lh) = font::line_metrics(me.size_of(s));
            (lh as f32 * s.line_height.max(1.0)) as i32
        };
        let mut widths: Vec<f32> = Vec::with_capacity(atoms.len());
        for a in &atoms {
            widths.push(match a {
                Atom::Word { text, st, .. } => { let s = self.st(*st); font::width_f(text, self.size_of(s), s.bold) }
                Atom::Space { st } => { let s = self.st(*st); font::width_f(" ", self.size_of(s), s.bold) }
                Atom::Break => 0.0,
                Atom::Img { w, .. } => *w as f32,
                Atom::Field { w, .. } => *w as f32,
            });
        }
        let mut k = 0;
        while k < atoms.len() {
            let a = &atoms[k];
            let mut aw = widths[k];
            let ah = match a {
                Atom::Word { st, .. } | Atom::Space { st } => lh_of(self, *st),
                Atom::Img { h, w: iw, .. } => { if *iw > w { aw = w as f32; (*h as i64 * w as i64 / (*iw).max(1) as i64) as i32 } else { *h } }
                Atom::Field { h, .. } => *h + 4,
                Atom::Break => lh_of(self, block),
            };
            if let Atom::Break = a {
                let h = if cur.is_empty() { ah } else { lineh };
                lines.push((core::mem::take(&mut cur), cx, h));
                cx = 0.0; lineh = 0; k += 1;
                continue;
            }
            if let Atom::Space { .. } = a {
                if cur.is_empty() { k += 1; continue; }
            }
            if cx + aw > w as f32 && !cur.is_empty() && !nowrap && !matches!(a, Atom::Space { .. }) {
                // Leerzeichen am Zeilenende entfernen
                while let Some(last) = cur.last() { if matches!(atoms[last.a], Atom::Space { .. }) { cx -= last.w; cur.pop(); } else { break; } }
                lines.push((core::mem::take(&mut cur), cx, lineh));
                cx = 0.0; lineh = 0;
                continue;
            }
            // ueberlanges Wort allein in der Zeile: Zeichen fuer Zeichen umbrechen
            if aw > w as f32 && cur.is_empty() && !nowrap {
                if let Atom::Word { text, st, link } = a {
                    let s = self.st(*st).clone();
                    let size = self.size_of(&s);
                    let adv = font::advances(text, size, s.bold);
                    let mut acc = 0.0;
                    let mut cut = 0;
                    for (ci, (bi, _)) in text.char_indices().enumerate() {
                        if acc + adv[ci] > w as f32 && ci > 0 { cut = bi; break; }
                        acc += adv[ci];
                    }
                    if cut > 0 {
                        let (head, tail) = (text[..cut].to_string(), text[cut..].to_string());
                        let (st2, link2) = (*st, link.clone());
                        atoms[k] = Atom::Word { text: head, st: st2, link: link2.clone() };
                        atoms.insert(k + 1, Atom::Word { text: tail.clone(), st: st2, link: link2 });
                        widths[k] = acc;
                        widths.insert(k + 1, font::width_f(&tail, size, s.bold));
                        continue;
                    }
                }
            }
            cur.push(Placed { x: cx, w: aw, h: ah, a: k });
            cx += aw;
            lineh = lineh.max(ah);
            k += 1;
        }
        while let Some(last) = cur.last() { if matches!(atoms[last.a], Atom::Space { .. }) { cx -= last.w; cur.pop(); } else { break; } }
        if !cur.is_empty() { lines.push((cur, cx, lineh)); }

        // Zeilen ausgeben
        let mut cy = y;
        for (line, lw, lh) in lines {
            let lw = libm::ceilf(lw) as i32;
            let off = match align { Align::Center => (w - lw) / 2, Align::Right => w - lw, _ => 0 }.max(0);
            // zusammenhaengende Woerter gleichen Stils zu einem Text verbinden
            let mut i = 0;
            while i < line.len() {
                let p = &line[i];
                let px = x + off + libm::roundf(p.x) as i32;
                match &atoms[p.a] {
                    Atom::Word { st, .. } | Atom::Space { st } => {
                        let st0 = *st;
                        let link0 = if let Atom::Word { link, .. } = &atoms[p.a] { link.clone() } else { None };
                        let s = self.st(st0).clone();
                        let size = self.size_of(&s);
                        let mut text = String::new();
                        let mut j = i;
                        let mut wsum = 0.0f32;
                        while j < line.len() {
                            let (same, t) = match &atoms[line[j].a] {
                                Atom::Word { st: s2, link: l2, text: t2 } => (self.same_style(*s2, st0) && *l2 == link0, Some(t2.as_str())),
                                Atom::Space { st: s2 } => (self.same_style(*s2, st0), None),
                                _ => (false, None),
                            };
                            if !same { break; }
                            match t { Some(t) => text.push_str(t), None => text.push(' ') }
                            wsum += line[j].w;
                            j += 1;
                        }
                        let (_, tlh) = font::line_metrics(size);
                        let ty = cy + lh - (lh - tlh) / 2 - tlh;
                        let wsum = libm::ceilf(wsum) as i32;
                        if let Some(bg) = s.bg { if self.i.dom.tag(st0) != "body" { self.out.items.push(Item::Rect { x: px - 2, y: ty, w: wsum + 4, h: tlh, color: bg, radius: s.radius as i32 }); } }
                        let col = if let Some(_) = link0 { s.color } else { s.color };
                        if !text.trim().is_empty() {
                            self.out.items.push(Item::Text { x: px, y: ty, text, size, bold: s.bold, mono: s.mono, color: col, underline: s.underline, strike: s.strike });
                        }
                        if let Some(l) = link0 { self.out.links.push(LinkBox { x: px, y: cy, w: wsum, h: lh, href: l }); }
                        i = j.max(i + 1);
                    }
                    Atom::Img { src, alt, link, h: ih, w: iw } => {
                        let (dw, dh) = if *iw > w { (w, (*ih as i64 * w as i64 / (*iw).max(1) as i64) as i32) } else { (*iw, *ih) };
                        let iy = cy + lh - dh;
                        let loaded = src.as_deref().and_then(|s| (self.i.image_size)(s)).is_some();
                        match src {
                            Some(s) if loaded => self.out.items.push(Item::Image { x: px, y: iy, w: dw, h: dh, src: s.clone() }),
                            _ => self.out.items.push(Item::Placeholder { x: px, y: iy, w: dw, h: dh, alt: alt.clone() }),
                        }
                        if let Some(l) = link { self.out.links.push(LinkBox { x: px, y: iy, w: dw, h: dh, href: l.clone() }); }
                        i += 1;
                    }
                    Atom::Field { node, kind, w: fw, h: fh } => {
                        let fy = cy + (lh - fh) / 2;
                        let size = self.size_of(self.st(*node)).max(13);
                        self.out.items.push(Item::Field { x: px, y: fy, w: *fw, h: *fh, node: *node });
                        self.out.fields.push(FieldBox { x: px, y: fy, w: *fw, h: *fh, node: *node, kind: *kind, size });
                        i += 1;
                    }
                    _ => i += 1,
                }
            }
            cy += lh;
        }
        cy - y
    }

    fn same_style(&self, a: usize, b: usize) -> bool {
        if a == b { return true; }
        let (x, y) = (self.st(a), self.st(b));
        x.color == y.color && x.font_size == y.font_size && x.bold == y.bold && x.mono == y.mono && x.underline == y.underline && x.bg == y.bg && x.strike == y.strike
    }

    // ------------------------------------------------------------ Breitenschaetzung

    /// Natuerliche Breite (ohne Umbruch, begrenzt)
    fn intrinsic(&mut self, n: usize) -> f32 {
        if let Some(v) = self.intrinsic.get(&n) { return *v; }
        let dom = self.i.dom;
        let v = match &dom.nodes[n].kind {
            Kind::Text(t) => {
                let p = dom.nodes[n].parent;
                let s = self.st(p);
                let t = collapse(t);
                if t.len() > 400 { 2000.0 } else { font::width(&t, self.size_of(s), s.bold) as f32 }
            }
            Kind::Element { tag, .. } => {
                if !self.displayed(n) { 0.0 } else {
                    let st = self.st(n).clone();
                    let deco = self.px(st.padding[1], 0.0) + self.px(st.padding[3], 0.0) + st.border[1] + st.border[3] + self.px(st.margin[1], 0.0) + self.px(st.margin[3], 0.0);
                    if let Len::Px(w) = st.width { w * self.i.zoom + self.px(st.margin[1], 0.0) + self.px(st.margin[3], 0.0) }
                    else if tag == "img" {
                        dom.attr(n, "width").and_then(|v| v.parse::<f32>().ok()).unwrap_or(120.0) * self.i.zoom
                    } else if self.field_kind(n).is_some() { 180.0 }
                    else {
                        let kids = dom.nodes[n].children.clone();
                        let (mut inl, mut blk) = (0.0f32, 0.0f32);
                        for c in kids {
                            let w = self.intrinsic(c);
                            if self.displayed(c) && self.block_level(c) && !(st.display == Display::Flex && !st.flex_col) { blk = blk.max(w); inl = 0.0; }
                            else { inl += w; blk = blk.max(inl); }
                        }
                        blk.max(inl) + deco
                    }
                }
            }
        };
        let v = v.min(4000.0);
        self.intrinsic.insert(n, v);
        v
    }

    // ------------------------------------------------------------ Flex (Zeile)

    fn flex_row(&mut self, n: usize, x: i32, y: i32, w: i32) -> i32 {
        let kids: Vec<usize> = self.i.dom.nodes[n].children.iter().copied().filter(|&c| self.displayed(c)).collect();
        // Textknoten nur mit Inhalt
        let kids: Vec<usize> = kids.into_iter().filter(|&c| match &self.i.dom.nodes[c].kind { Kind::Text(t) => !t.trim().is_empty(), _ => true }).collect();
        if kids.is_empty() { return 0; }
        let gap = 12;
        let mut widths: Vec<i32> = kids.iter().map(|&c| (libm::ceilf(self.intrinsic(c)) as i32 + 2).max(8)).collect();
        let total: i32 = widths.iter().sum::<i32>() + gap * (kids.len() as i32 - 1);
        // passt nicht: gleichmaessig verkleinern, ab einer Mindestbreite umbrechen
        if total > w {
            let each = ((w - gap * (kids.len() as i32 - 1)) / kids.len() as i32).max(1);
            if each >= 140 { for v in widths.iter_mut() { *v = (*v).min(each.max(w * 2 / 10)); } }
        }
        let mut cx = x;
        let mut cy = y;
        let mut rowh = 0;
        for (k, &c) in kids.iter().enumerate() {
            let cw = widths[k].min(w);
            if cx > x && cx + cw > x + w { cx = x; cy += rowh + 6; rowh = 0; }
            let h = if self.block_level(c) {
                let mt = self.px(self.st(c).margin[0], w as f32) as i32;
                let (h, _, mb) = self.block(c, cx, cy + mt, cw);
                h + mt + mb
            } else {
                self.inline_run(n, &[c], cx, cy, cw)
            };
            rowh = rowh.max(h);
            cx += cw + gap;
        }
        cy + rowh - y
    }

    // ------------------------------------------------------------ Tabellen

    fn rows_of(&self, n: usize, out: &mut Vec<usize>) {
        for &c in &self.i.dom.nodes[n].children {
            match self.i.dom.tag(c) {
                "tr" => out.push(c),
                "thead" | "tbody" | "tfoot" => self.rows_of(c, out),
                _ => {}
            }
        }
    }

    fn table(&mut self, n: usize, x: i32, y: i32, w: i32) -> i32 {
        let dom = self.i.dom;
        let mut rows = Vec::new();
        self.rows_of(n, &mut rows);
        let mut cy = y;
        // Ueberschrift
        for &c in &dom.nodes[n].children.clone() {
            if dom.tag(c) == "caption" { let (h, _, _) = self.block(c, x, cy, w); cy += h; }
        }
        if rows.is_empty() { return cy - y + self.children(n, x, cy, w); }
        let cells: Vec<Vec<(usize, usize)>> = rows.iter().map(|&r| {
            dom.nodes[r].children.iter().copied().filter(|&c| matches!(dom.tag(c), "td" | "th") && self.displayed(c))
                .map(|c| (c, dom.attr(c, "colspan").and_then(|v| v.parse::<usize>().ok()).unwrap_or(1).clamp(1, 20))).collect()
        }).collect();
        let ncols = cells.iter().map(|r| r.iter().map(|c| c.1).sum::<usize>()).max().unwrap_or(1).clamp(1, 40);
        let spacing = 2;
        let border = dom.attr(n, "border").map_or(false, |b| b != "0");
        // Wunschbreiten je Spalte
        let mut pref = vec![20.0f32; ncols];
        for r in &cells {
            let mut col = 0;
            for &(c, span) in r {
                if col >= ncols { break; }
                let iw = self.intrinsic(c) + 10.0;
                if span == 1 { pref[col] = pref[col].max(iw.min(w as f32 * 0.8)); }
                col += span;
            }
        }
        let avail = (w - spacing * (ncols as i32 + 1)).max(ncols as i32 * 10) as f32;
        let sum: f32 = pref.iter().sum();
        let table_w = self.st(n).width;
        let widths: Vec<i32> = if sum > avail || table_w != Len::Auto {
            let target = if table_w != Len::Auto { self.px(table_w, w as f32).min(w as f32) - spacing as f32 * (ncols as f32 + 1.0) } else { avail };
            pref.iter().map(|p| (p / sum * target).max(16.0) as i32).collect()
        } else { pref.iter().map(|p| *p as i32).collect() };
        for (ri, r) in cells.iter().enumerate() {
            let mut col = 0;
            let mut cx = x + spacing;
            let mut rowh = 0;
            let row_bg = self.st(rows[ri]).bg;
            let row_start = self.out.items.len();
            if let Some(bg) = row_bg { self.out.items.push(Item::Rect { x, y: cy, w: widths.iter().sum::<i32>() + spacing * (ncols as i32 + 1), h: 0, color: bg, radius: 0 }); }
            let mut cell_boxes = Vec::new();
            for &(c, span) in r {
                if col >= ncols { break; }
                let cw: i32 = widths[col..(col + span).min(ncols)].iter().sum::<i32>() + spacing * (span as i32 - 1);
                let (h, _, _) = self.block(c, cx, cy + spacing, cw);
                cell_boxes.push((cx, cw));
                rowh = rowh.max(h);
                cx += cw + spacing;
                col += span;
            }
            if let Some(Item::Rect { h, .. }) = self.out.items.get_mut(row_start) { if row_bg.is_some() { *h = rowh + spacing * 2; } }
            if border {
                for (bx, bw) in cell_boxes { self.out.items.push(Item::Border { x: bx, y: cy + spacing, w: bw, h: rowh, b: [1; 4], color: 0xB0B4BC }); }
            }
            cy += rowh + spacing;
        }
        cy + spacing - y
    }
}

/// Seite setzen
pub fn layout(i: &Input) -> Layout {
    let mut l = L {
        i,
        out: Layout { items: Vec::new(), links: Vec::new(), fields: Vec::new(), anchors: Vec::new(), height: 0, width: i.width, bg: 0xFFFFFF, wanted_images: Vec::new() },
        intrinsic: BTreeMap::new(),
        depth: 0,
    };
    // Seitenhintergrund: von <html> oder <body>
    let dom = i.dom;
    for tag in ["html", "body"] {
        if let Some(n) = dom.find(tag) { if let Some(bg) = i.styles[n].bg { l.out.bg = bg; } }
    }
    let root = dom.find("html").unwrap_or(0);
    let h = if root == 0 { l.children(0, 0, 0, i.width) } else { let (h, mt, mb) = l.block(root, 0, 0, i.width); h + mt + mb };
    // body-Hintergrund nicht doppelt als Rechteck zeichnen
    let bg = l.out.bg;
    l.out.items.retain(|it| !matches!(it, Item::Rect { color, x: 0, y: 0, .. } if *color == bg));
    l.out.height = h + 16;
    l.out
}
