//! CSS: Stylesheets lesen, Selektoren zuordnen, Kaskade berechnen.
//! Unterstuetzt die wichtigsten Eigenschaften fuer Text, Farben, Abstaende,
//! Rahmen, Breiten und Listen, dazu CSS-Variablen (var()) und @media.

extern crate alloc;

use super::html::{Dom, Kind};
use alloc::collections::BTreeMap;
use alloc::rc::Rc;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Display { None, Block, Inline, InlineBlock, ListItem, Table, Row, Cell, Flex }

#[derive(Clone, Copy, PartialEq)]
pub enum Align { Left, Center, Right, Justify }

#[derive(Clone, Copy, PartialEq)]
pub enum Len { Px(f32), Pct(f32), Auto }

impl Len {
    pub fn resolve(self, base: f32) -> f32 {
        match self { Len::Px(v) => v, Len::Pct(p) => base * p / 100.0, Len::Auto => 0.0 }
    }
}

#[derive(Clone)]
pub struct Style {
    pub display: Display,
    pub color: u32,
    pub bg: Option<u32>,
    pub font_size: f32,
    pub bold: bool,
    pub italic: bool,
    pub mono: bool,
    pub underline: bool,
    pub strike: bool,
    pub align: Align,
    pub margin: [Len; 4], // oben, rechts, unten, links
    pub padding: [Len; 4],
    pub border: [f32; 4],
    pub border_color: u32,
    pub radius: f32,
    pub width: Len,
    pub max_width: Len,
    pub height: Len,
    pub line_height: f32,
    pub pre: bool,
    pub nowrap: bool,
    pub list_none: bool,
    pub hidden: bool,
    pub upper: bool,
    pub flex_col: bool, // flex-direction: column (Standard ist Zeile)
    pub vars: Rc<Vec<(String, String)>>,
}

impl Style {
    pub fn root() -> Style {
        Style {
            display: Display::Block, color: 0x1A1D23, bg: None, font_size: 16.0, bold: false, italic: false, mono: false,
            underline: false, strike: false, align: Align::Left, margin: [Len::Px(0.0); 4], padding: [Len::Px(0.0); 4],
            border: [0.0; 4], border_color: 0x808080, radius: 0.0, width: Len::Auto, max_width: Len::Auto, height: Len::Auto,
            line_height: 1.4, pre: false, nowrap: false, list_none: false, hidden: false, upper: false, flex_col: false,
            vars: Rc::new(Vec::new()),
        }
    }
    /// Startwerte fuer ein Kind: vererbbare Eigenschaften uebernehmen
    fn inherit(&self) -> Style {
        Style {
            display: Display::Inline, bg: None, margin: [Len::Px(0.0); 4], padding: [Len::Px(0.0); 4], border: [0.0; 4],
            border_color: self.color, radius: 0.0, width: Len::Auto, max_width: Len::Auto, height: Len::Auto, flex_col: false,
            strike: false,
            ..self.clone()
        }
    }
}

// ------------------------------------------------------------------ Selektoren

#[derive(Default, Clone)]
struct Compound {
    tag: Option<String>,
    id: Option<String>,
    classes: Vec<String>,
    attrs: Vec<(String, Option<String>)>,
    first_child: bool,
    last_child: bool,
    never: bool, // :hover usw. – trifft nie zu
}

#[derive(Clone, Copy, PartialEq)]
enum Comb { Desc, Child, Adj, Sib }

#[derive(Clone)]
struct Selector {
    parts: Vec<(Comb, Compound)>, // von rechts nach links; parts[0] = rechtestes
    spec: u32,
}

struct Rule {
    sel: Selector,
    decls: Rc<Vec<Decl>>,
    order: u32,
}

#[derive(Clone)]
pub struct Decl {
    pub prop: String,
    pub value: String,
    pub important: bool,
}

#[derive(Default)]
pub struct Sheet {
    rules: Vec<Rule>,
    by_id: BTreeMap<String, Vec<usize>>,
    by_class: BTreeMap<String, Vec<usize>>,
    by_tag: BTreeMap<String, Vec<usize>>,
    universal: Vec<usize>,
    order: u32,
}

fn parse_compound(s: &str) -> Option<Compound> {
    let mut c = Compound::default();
    let b = s.as_bytes();
    let mut i = 0;
    let ident_end = |from: usize| -> usize {
        let mut j = from;
        while j < b.len() && (b[j].is_ascii_alphanumeric() || b[j] == b'-' || b[j] == b'_' || b[j] >= 0x80 || b[j] == b'\\') { j += 1; }
        j
    };
    while i < b.len() {
        match b[i] {
            b'*' => i += 1,
            b'#' => { let e = ident_end(i + 1); c.id = Some(s[i + 1..e].to_string()); i = e; }
            b'.' => { let e = ident_end(i + 1); c.classes.push(s[i + 1..e].to_string()); i = e; }
            b'[' => {
                let e = s[i..].find(']')? + i;
                let inner = &s[i + 1..e];
                if let Some((k, v)) = inner.split_once('=') {
                    let op = k.chars().last().unwrap_or(' ');
                    // [a^=b] usw. werden (noch) nicht ausgewertet: Regel nie anwenden
                    if "~|^$*".contains(op) { c.never = true; }
                    else { c.attrs.push((k.trim().to_ascii_lowercase(), Some(v.trim().trim_matches(|q| q == '"' || q == '\'').to_string()))); }
                } else {
                    c.attrs.push((inner.trim().to_ascii_lowercase(), None));
                }
                i = e + 1;
            }
            b':' => {
                let double = i + 1 < b.len() && b[i + 1] == b':';
                let st = if double { i + 2 } else { i + 1 };
                let e = ident_end(st);
                let name = &s[st..e];
                let mut j = e;
                if j < b.len() && b[j] == b'(' {
                    j = s[j..].find(')').map(|x| x + j + 1).unwrap_or(b.len());
                    c.never = true; // :not(), :nth-child() ... nicht unterstuetzt
                }
                match name {
                    "first-child" => c.first_child = true,
                    "last-child" => c.last_child = true,
                    "link" | "root" | "any-link" => {}
                    _ => c.never = true,
                }
                if double { c.never = true; }
                i = j;
            }
            _ if b[i].is_ascii_alphabetic() => { let e = ident_end(i); c.tag = Some(s[i..e].to_ascii_lowercase()); i = e; }
            _ => return None,
        }
    }
    Some(c)
}

fn parse_selector(s: &str) -> Option<Selector> {
    let s = s.trim();
    if s.is_empty() { return None; }
    // Folge aus Teilselektoren und Kombinatoren, z. B. "div > p a"
    let mut comps: Vec<Compound> = Vec::new();
    let mut combs: Vec<Comb> = Vec::new(); // combs[i] steht zwischen comps[i] und comps[i+1]
    let mut cur = String::new();
    let mut depth = 0;
    let mut pending: Option<Comb> = None;
    for ch in s.chars() {
        let sep = depth == 0 && (ch.is_whitespace() || ch == '>' || ch == '+' || ch == '~');
        if !sep {
            if ch == '[' || ch == '(' { depth += 1; }
            if ch == ']' || ch == ')' { depth -= 1; }
            if cur.is_empty() && !comps.is_empty() { combs.push(pending.take().unwrap_or(Comb::Desc)); }
            cur.push(ch);
            continue;
        }
        if !cur.is_empty() { comps.push(parse_compound(&cur)?); cur.clear(); }
        match ch {
            '>' => pending = Some(Comb::Child),
            '+' => pending = Some(Comb::Adj),
            '~' => pending = Some(Comb::Sib),
            _ => {}
        }
    }
    if !cur.is_empty() { comps.push(parse_compound(&cur)?); }
    if comps.is_empty() || combs.len() + 1 != comps.len() { return None; }
    // von rechts nach links; parts[j].0 = Kombinator zum naechsten Teil links davon
    let n = comps.len();
    let mut out: Vec<(Comb, Compound)> = Vec::new();
    for j in 0..n {
        let idx = n - 1 - j;
        let comb = if idx > 0 { combs[idx - 1] } else { Comb::Desc };
        out.push((comb, comps[idx].clone()));
    }
    let mut spec = 0;
    for (_, c) in &out {
        if c.id.is_some() { spec += 10000; }
        spec += 100 * (c.classes.len() + c.attrs.len() + c.first_child as usize + c.last_child as usize) as u32;
        if c.tag.is_some() { spec += 1; }
    }
    Some(Selector { parts: out, spec })
}

fn split_top(s: &str, sep: char) -> Vec<&str> {
    let mut out = Vec::new();
    let (mut depth, mut start, mut q) = (0i32, 0, None::<char>);
    for (i, c) in s.char_indices() {
        if let Some(qc) = q { if c == qc { q = None; } continue; }
        match c {
            '"' | '\'' => q = Some(c),
            '(' | '[' => depth += 1,
            ')' | ']' => depth -= 1,
            _ if c == sep && depth == 0 => { out.push(&s[start..i]); start = i + c.len_utf8(); }
            _ => {}
        }
    }
    out.push(&s[start..]);
    out
}

pub fn parse_decls(s: &str) -> Vec<Decl> {
    let mut out = Vec::new();
    for d in split_top(s, ';') {
        let Some((p, v)) = d.split_once(':') else { continue };
        let prop = p.trim().to_ascii_lowercase();
        let mut value = v.trim().to_string();
        let mut important = false;
        if let Some(i) = value.to_ascii_lowercase().find("!important") { value.truncate(i); value = value.trim().to_string(); important = true; }
        if !prop.is_empty() && !value.is_empty() { out.push(Decl { prop, value, important }); }
    }
    out
}

fn strip_comments(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find("/*") {
        out.push_str(&rest[..i]);
        rest = match rest[i + 2..].find("*/") { Some(e) => &rest[i + 2 + e + 2..], None => "" };
    }
    out.push_str(rest);
    out
}

/// Passt eine @media-Bedingung zu einem Bildschirm dieser Breite?
fn media_ok(cond: &str, vw: f32) -> bool {
    let c = cond.to_ascii_lowercase();
    if c.contains("print") && !c.contains("screen") { return false; }
    if c.contains("prefers-color-scheme: dark") || c.contains("prefers-color-scheme:dark") { return false; }
    for part in c.split("and") {
        let p = part.trim().trim_start_matches('(').trim_end_matches(')');
        if let Some((k, v)) = p.split_once(':') {
            let px = parse_len(v.trim(), 16.0, 16.0, vw, 800.0).map(|l| l.resolve(vw)).unwrap_or(0.0);
            match k.trim() {
                "min-width" if vw < px => return false,
                "max-width" if vw > px => return false,
                _ => {}
            }
        }
    }
    true
}

impl Sheet {
    pub fn parse(&mut self, src: &str, vw: f32) {
        let s = strip_comments(src);
        self.parse_block(&s, vw, 0);
    }

    fn parse_block(&mut self, s: &str, vw: f32, depth: u32) {
        let b = s.as_bytes();
        let mut i = 0;
        while i < b.len() {
            // Kopf bis "{" oder ";"
            let start = i;
            while i < b.len() && b[i] != b'{' && b[i] != b';' && b[i] != b'}' { i += 1; }
            if i >= b.len() { break; }
            if b[i] != b'{' { i += 1; continue; }
            let head = s[start..i].trim().to_string();
            // passenden Block finden
            let mut d = 0;
            let body_start = i + 1;
            while i < b.len() {
                if b[i] == b'{' { d += 1; } else if b[i] == b'}' { d -= 1; if d == 0 { break; } }
                i += 1;
            }
            let body = &s[body_start..i.min(s.len())];
            i += 1;
            if let Some(at) = head.strip_prefix('@') {
                let name = at.split_whitespace().next().unwrap_or("").to_ascii_lowercase();
                if depth < 4 && ((name == "media" && media_ok(&at[5..], vw)) || name == "supports" || name == "layer" || name == "container") {
                    self.parse_block(body, vw, depth + 1);
                }
                continue;
            }
            if self.rules.len() > 20_000 { return; }
            let decls = Rc::new(parse_decls(body));
            if decls.is_empty() { continue; }
            for sel in split_top(&head, ',') {
                let Some(sel) = parse_selector(sel) else { continue };
                if sel.parts.iter().any(|(_, c)| c.never) { continue; }
                self.order += 1;
                let idx = self.rules.len();
                let right = &sel.parts[0].1;
                if let Some(id) = &right.id { self.by_id.entry(id.clone()).or_default().push(idx); }
                else if let Some(c) = right.classes.first() { self.by_class.entry(c.clone()).or_default().push(idx); }
                else if let Some(t) = &right.tag { self.by_tag.entry(t.clone()).or_default().push(idx); }
                else { self.universal.push(idx); }
                self.rules.push(Rule { sel, decls: decls.clone(), order: self.order });
            }
        }
    }
}

// ------------------------------------------------------------------ Zuordnung

fn classes_of(dom: &Dom, n: usize) -> Vec<&str> {
    dom.attr(n, "class").map(|c| c.split_whitespace().collect()).unwrap_or_default()
}

fn elem_siblings(dom: &Dom, n: usize) -> (Option<usize>, bool, bool) {
    let p = dom.nodes[n].parent;
    let elems: Vec<usize> = dom.nodes[p].children.iter().copied().filter(|&c| matches!(dom.nodes[c].kind, Kind::Element { .. })).collect();
    let pos = elems.iter().position(|&c| c == n).unwrap_or(0);
    (if pos > 0 { Some(elems[pos - 1]) } else { None }, pos == 0, pos + 1 == elems.len())
}

fn match_compound(dom: &Dom, n: usize, c: &Compound) -> bool {
    if !matches!(dom.nodes[n].kind, Kind::Element { .. }) || n == 0 { return false; }
    if let Some(t) = &c.tag { if dom.tag(n) != t { return false; } }
    if let Some(id) = &c.id { if dom.attr(n, "id") != Some(id.as_str()) { return false; } }
    if !c.classes.is_empty() {
        let cl = classes_of(dom, n);
        if !c.classes.iter().all(|x| cl.contains(&x.as_str())) { return false; }
    }
    for (k, v) in &c.attrs {
        match (dom.attr(n, k), v) {
            (None, _) => return false,
            (Some(a), Some(v)) if a != v => return false,
            _ => {}
        }
    }
    if c.first_child || c.last_child {
        let (_, first, last) = elem_siblings(dom, n);
        if c.first_child && !first { return false; }
        if c.last_child && !last { return false; }
    }
    true
}

fn match_sel(dom: &Dom, n: usize, sel: &Selector) -> bool {
    if !match_compound(dom, n, &sel.parts[0].1) { return false; }
    let mut cur = n;
    for k in 1..sel.parts.len() {
        let comb = sel.parts[k - 1].0;
        let c = &sel.parts[k].1;
        match comb {
            Comb::Child => {
                cur = dom.nodes[cur].parent;
                if cur == 0 || !match_compound(dom, cur, c) { return false; }
            }
            Comb::Desc => {
                let mut p = dom.nodes[cur].parent;
                loop {
                    if p == 0 { return false; }
                    if match_compound(dom, p, c) { cur = p; break; }
                    p = dom.nodes[p].parent;
                }
            }
            Comb::Adj | Comb::Sib => {
                let (prev, _, _) = elem_siblings(dom, cur);
                match prev { Some(pv) if match_compound(dom, pv, c) => cur = pv, _ => return false }
            }
        }
    }
    true
}

impl Sheet {
    /// Alle passenden Deklarationen, nach Spezifitaet und Reihenfolge sortiert
    fn matching(&self, dom: &Dom, n: usize) -> Vec<(u32, u32, Rc<Vec<Decl>>)> {
        let mut cand: Vec<usize> = Vec::new();
        if let Some(id) = dom.attr(n, "id") { if let Some(v) = self.by_id.get(id) { cand.extend(v); } }
        for c in classes_of(dom, n) { if let Some(v) = self.by_class.get(c) { cand.extend(v); } }
        if let Some(v) = self.by_tag.get(dom.tag(n)) { cand.extend(v); }
        cand.extend(&self.universal);
        let mut out: Vec<(u32, u32, Rc<Vec<Decl>>)> = cand.into_iter()
            .filter(|&r| match_sel(dom, n, &self.rules[r].sel))
            .map(|r| (self.rules[r].sel.spec, self.rules[r].order, self.rules[r].decls.clone()))
            .collect();
        out.sort_by(|a, b| (a.0, a.1).cmp(&(b.0, b.1)));
        out
    }
}

// ------------------------------------------------------------------ Werte

pub fn parse_color(v: &str) -> Option<u32> {
    let v = v.trim().to_ascii_lowercase();
    if let Some(h) = v.strip_prefix('#') {
        if !h.is_ascii() { return None; } // sonst laege der Schnitt mitten in einem Zeichen
        let x = |s: &str| u32::from_str_radix(s, 16).ok();
        return match h.len() {
            3 | 4 => { let r = x(&h[0..1])?; let g = x(&h[1..2])?; let b = x(&h[2..3])?; Some((r * 17) << 16 | (g * 17) << 8 | b * 17) }
            6 | 8 => x(&h[0..6]),
            _ => None,
        };
    }
    if v.starts_with("rgb") {
        let inner = v.split('(').nth(1)?.trim_end_matches(')');
        let nums: Vec<f32> = inner.split(|c| c == ',' || c == ' ' || c == '/').filter(|s| !s.is_empty())
            .map(|s| if let Some(p) = s.strip_suffix('%') { p.parse::<f32>().unwrap_or(0.0) * 2.55 } else { s.parse::<f32>().unwrap_or(0.0) }).collect();
        if nums.len() < 3 { return None; }
        if nums.len() >= 4 && nums[3] < 0.3 { return None; } // fast durchsichtig
        return Some(((nums[0].clamp(0.0, 255.0) as u32) << 16) | ((nums[1].clamp(0.0, 255.0) as u32) << 8) | nums[2].clamp(0.0, 255.0) as u32);
    }
    Some(match v.as_str() {
        "black" => 0x000000, "white" => 0xFFFFFF, "red" => 0xFF0000, "green" => 0x008000, "blue" => 0x0000FF,
        "yellow" => 0xFFFF00, "orange" => 0xFFA500, "purple" => 0x800080, "gray" | "grey" => 0x808080,
        "silver" => 0xC0C0C0, "maroon" => 0x800000, "navy" => 0x000080, "teal" => 0x008080, "olive" => 0x808000,
        "lime" => 0x00FF00, "aqua" | "cyan" => 0x00FFFF, "fuchsia" | "magenta" => 0xFF00FF, "pink" => 0xFFC0CB,
        "brown" => 0xA52A2A, "darkgray" | "darkgrey" => 0xA9A9A9, "lightgray" | "lightgrey" => 0xD3D3D3,
        "darkblue" => 0x00008B, "darkred" => 0x8B0000, "darkgreen" => 0x006400, "gold" => 0xFFD700,
        "whitesmoke" => 0xF5F5F5, "gainsboro" => 0xDCDCDC, "dimgray" | "dimgrey" => 0x696969, "lightblue" => 0xADD8E6,
        "steelblue" => 0x4682B4, "royalblue" => 0x4169E1, "crimson" => 0xDC143C, "tomato" => 0xFF6347,
        "beige" => 0xF5F5DC, "ivory" => 0xFFFFF0, "linen" => 0xFAF0E6, "aliceblue" => 0xF0F8FF, "lightyellow" => 0xFFFFE0,
        "indigo" => 0x4B0082, "violet" => 0xEE82EE, "coral" => 0xFF7F50, "salmon" => 0xFA8072, "khaki" => 0xF0E68C,
        _ => return None,
    })
}

/// Laenge lesen: px, em, rem, %, pt, vw, vh, 0
pub fn parse_len(v: &str, em: f32, rem: f32, vw: f32, vh: f32) -> Option<Len> {
    let v = v.trim();
    if v == "auto" { return Some(Len::Auto); }
    if v == "0" { return Some(Len::Px(0.0)); }
    let num = |s: &str| s.trim().parse::<f32>().ok();
    if let Some(n) = v.strip_suffix("px") { return num(n).map(Len::Px); }
    if let Some(n) = v.strip_suffix("rem") { return num(n).map(|x| Len::Px(x * rem)); }
    if let Some(n) = v.strip_suffix("em") { return num(n).map(|x| Len::Px(x * em)); }
    if let Some(n) = v.strip_suffix('%') { return num(n).map(Len::Pct); }
    if let Some(n) = v.strip_suffix("pt") { return num(n).map(|x| Len::Px(x * 4.0 / 3.0)); }
    if let Some(n) = v.strip_suffix("vw") { return num(n).map(|x| Len::Px(x * vw / 100.0)); }
    if let Some(n) = v.strip_suffix("vh") { return num(n).map(|x| Len::Px(x * vh / 100.0)); }
    if let Some(n) = v.strip_suffix("ch") { return num(n).map(|x| Len::Px(x * em * 0.55)); }
    None
}

fn subst_vars(v: &str, vars: &[(String, String)], depth: u32) -> String {
    if !v.contains("var(") || depth > 4 { return v.to_string(); }
    let mut out = String::new();
    let mut rest = v;
    while let Some(i) = rest.find("var(") {
        out.push_str(&rest[..i]);
        let inner_start = i + 4;
        // passende Klammer
        let mut d = 1;
        let mut e = inner_start;
        for (k, c) in rest[inner_start..].char_indices() {
            if c == '(' { d += 1; } else if c == ')' { d -= 1; if d == 0 { e = inner_start + k; break; } }
        }
        if d != 0 { e = rest.len(); }
        let inner = &rest[inner_start..e];
        let (name, fallback) = match inner.split_once(',') { Some((a, b)) => (a.trim(), Some(b.trim())), None => (inner.trim(), None) };
        let val = vars.iter().rev().find(|(k, _)| k == name).map(|(_, v)| v.as_str()).or(fallback).unwrap_or("");
        out.push_str(&subst_vars(val, vars, depth + 1));
        rest = if e < rest.len() { &rest[e + 1..] } else { "" };
    }
    out.push_str(rest);
    out
}

fn four<T: Copy>(vals: &[T]) -> Option<[T; 4]> {
    match vals.len() {
        1 => Some([vals[0]; 4]),
        2 => Some([vals[0], vals[1], vals[0], vals[1]]),
        3 => Some([vals[0], vals[1], vals[2], vals[1]]),
        4 => Some([vals[0], vals[1], vals[2], vals[3]]),
        _ => None,
    }
}

fn apply(st: &mut Style, parent: &Style, d: &Decl, vw: f32, vh: f32) {
    let value = subst_vars(&d.value, &st.vars, 0);
    let v = value.trim();
    let vl = v.to_ascii_lowercase();
    let em = st.font_size;
    let len = |s: &str| parse_len(s, em, 16.0, vw, vh);
    let lens = |s: &str| -> Option<Vec<Len>> { s.split_whitespace().map(|p| parse_len(p, em, 16.0, vw, vh)).collect() };
    match d.prop.as_str() {
        "display" => st.display = match vl.as_str() {
            "none" => Display::None, "block" | "flow-root" | "grid" | "inline-grid" => Display::Block,
            "flex" | "inline-flex" => Display::Flex, "inline" | "contents" => Display::Inline, "inline-block" => Display::InlineBlock,
            "list-item" => Display::ListItem, "table" | "inline-table" => Display::Table, "table-row" => Display::Row,
            "table-cell" => Display::Cell, "table-row-group" | "table-header-group" | "table-footer-group" => Display::Block,
            _ => st.display,
        },
        "color" => if let Some(c) = parse_color(v) { st.color = c; } else if vl == "inherit" { st.color = parent.color; },
        "background-color" => st.bg = parse_color(v),
        "background" => {
            if let Some(c) = v.split_whitespace().find_map(parse_color) { st.bg = Some(c); }
            else if vl == "none" || vl == "transparent" { st.bg = None; }
        }
        "font-size" => {
            let px = match vl.as_str() {
                "xx-small" => Some(9.0), "x-small" => Some(10.0), "small" => Some(13.0), "medium" => Some(16.0),
                "large" => Some(18.0), "x-large" => Some(24.0), "xx-large" => Some(32.0),
                "smaller" => Some(parent.font_size * 0.83), "larger" => Some(parent.font_size * 1.2),
                _ => match parse_len(v, parent.font_size, 16.0, vw, vh) { Some(Len::Px(p)) => Some(p), Some(Len::Pct(p)) => Some(parent.font_size * p / 100.0), _ => None },
            };
            if let Some(p) = px { st.font_size = p.clamp(6.0, 96.0); }
        }
        "font-weight" => st.bold = vl == "bold" || vl == "bolder" || vl.parse::<u32>().map_or(false, |w| w >= 600),
        "font-style" => st.italic = vl == "italic" || vl == "oblique",
        "font-family" => st.mono = vl.contains("mono") || vl.contains("courier") || vl.contains("consolas"),
        "font" => {
            if vl.contains("bold") { st.bold = true; }
            if let Some(px) = v.split_whitespace().find_map(|p| match parse_len(p.split('/').next().unwrap_or(""), parent.font_size, 16.0, vw, vh) { Some(Len::Px(x)) if x > 4.0 => Some(x), _ => None }) {
                st.font_size = px.clamp(6.0, 96.0);
            }
        }
        "text-decoration" | "text-decoration-line" => { st.underline = vl.contains("underline"); st.strike = vl.contains("line-through"); }
        "text-align" => st.align = match vl.as_str() { "center" => Align::Center, "right" | "end" => Align::Right, "justify" => Align::Justify, _ => Align::Left },
        "text-transform" => st.upper = vl == "uppercase",
        "margin" => if let Some(l) = lens(v).and_then(|l| four(&l)) { st.margin = l; },
        "margin-top" => if let Some(l) = len(v) { st.margin[0] = l; },
        "margin-right" => if let Some(l) = len(v) { st.margin[1] = l; },
        "margin-bottom" => if let Some(l) = len(v) { st.margin[2] = l; },
        "margin-left" => if let Some(l) = len(v) { st.margin[3] = l; },
        "margin-inline" => if let Some(l) = lens(v) { st.margin[1] = l[0]; st.margin[3] = *l.get(1).unwrap_or(&l[0]); },
        "margin-block" => if let Some(l) = lens(v) { st.margin[0] = l[0]; st.margin[2] = *l.get(1).unwrap_or(&l[0]); },
        "padding" => if let Some(l) = lens(v).and_then(|l| four(&l)) { st.padding = l; },
        "padding-top" => if let Some(l) = len(v) { st.padding[0] = l; },
        "padding-right" => if let Some(l) = len(v) { st.padding[1] = l; },
        "padding-bottom" => if let Some(l) = len(v) { st.padding[2] = l; },
        "padding-left" => if let Some(l) = len(v) { st.padding[3] = l; },
        "padding-inline" => if let Some(l) = lens(v) { st.padding[1] = l[0]; st.padding[3] = *l.get(1).unwrap_or(&l[0]); },
        "padding-block" => if let Some(l) = lens(v) { st.padding[0] = l[0]; st.padding[2] = *l.get(1).unwrap_or(&l[0]); },
        "border" | "border-top" | "border-right" | "border-bottom" | "border-left" => {
            let mut w = None;
            for p in v.split_whitespace() {
                if let Some(c) = parse_color(p) { st.border_color = c; }
                else if let Some(Len::Px(x)) = len(p) { w = Some(x); }
                else if p == "thin" { w = Some(1.0); } else if p == "medium" { w = Some(3.0); } else if p == "thick" { w = Some(5.0); }
                else if p == "none" || p == "hidden" { w = Some(0.0); }
                else if p == "solid" || p == "dashed" || p == "dotted" || p == "double" { if w.is_none() { w = Some(3.0); } }
            }
            let w = w.unwrap_or(0.0).min(20.0);
            match d.prop.as_str() { "border" => st.border = [w; 4], "border-top" => st.border[0] = w, "border-right" => st.border[1] = w, "border-bottom" => st.border[2] = w, _ => st.border[3] = w }
        }
        "border-width" => if let Some(l) = lens(v).and_then(|l| four(&l)) { st.border = [l[0].resolve(0.0), l[1].resolve(0.0), l[2].resolve(0.0), l[3].resolve(0.0)]; },
        "border-color" => if let Some(c) = v.split_whitespace().find_map(parse_color) { st.border_color = c; },
        "border-radius" => if let Some(Len::Px(r)) = v.split_whitespace().next().and_then(|p| len(p)) { st.radius = r.min(40.0); },
        "width" => if let Some(l) = len(v) { st.width = l; },
        "max-width" => if let Some(l) = len(v) { st.max_width = l; } else if vl == "none" { st.max_width = Len::Auto; },
        "height" => if let Some(l) = len(v) { st.height = l; },
        "line-height" => {
            if vl == "normal" { st.line_height = 1.3; }
            else if let Ok(n) = vl.parse::<f32>() { st.line_height = n.clamp(0.8, 3.0); }
            else if let Some(Len::Px(px)) = len(v) { st.line_height = (px / st.font_size).clamp(0.8, 3.0); }
            else if let Some(Len::Pct(p)) = len(v) { st.line_height = (p / 100.0).clamp(0.8, 3.0); }
        }
        "white-space" => { st.pre = vl.starts_with("pre") && vl != "pre-line"; st.nowrap = vl == "nowrap"; }
        "list-style" | "list-style-type" => st.list_none = vl.contains("none"),
        "visibility" => st.hidden = vl == "hidden" || vl == "collapse",
        "flex-direction" => st.flex_col = vl.starts_with("column"),
        _ => {}
    }
}

/// Stil aller Knoten berechnen. Liefert einen Stil pro DOM-Knoten.
pub fn compute(dom: &Dom, sheets: &[&Sheet], vw: f32, vh: f32) -> Vec<Style> {
    let mut styles: Vec<Option<Style>> = vec![None; dom.nodes.len()];
    styles[0] = Some(Style::root());
    // DOM in Dokumentreihenfolge: Eltern kommen vor Kindern
    let mut stack = vec![0usize];
    while let Some(n) = stack.pop() {
        for &c in dom.nodes[n].children.iter().rev() { stack.push(c); }
        if n == 0 { continue; }
        let parent = styles[dom.nodes[n].parent].clone().unwrap_or_else(Style::root);
        let mut st = parent.inherit();
        if let Kind::Element { .. } = &dom.nodes[n].kind {
            let mut decls: Vec<(u32, u32, Rc<Vec<Decl>>)> = Vec::new();
            for sh in sheets { decls.extend(sh.matching(dom, n)); }
            decls.sort_by(|a, b| (a.0, a.1).cmp(&(b.0, b.1)));
            let inline = dom.attr(n, "style").map(parse_decls).unwrap_or_default();
            // eigene CSS-Variablen sammeln
            let mut own: Vec<(String, String)> = Vec::new();
            for (_, _, ds) in &decls { for d in ds.iter() { if d.prop.starts_with("--") { own.push((d.prop.clone(), d.value.clone())); } } }
            for d in &inline { if d.prop.starts_with("--") { own.push((d.prop.clone(), d.value.clone())); } }
            if !own.is_empty() {
                let mut v: Vec<(String, String)> = (*st.vars).clone();
                v.extend(own);
                st.vars = Rc::new(v);
            }
            // font-size zuerst (em-Werte haengen davon ab)
            for pass in 0..2 {
                for important in [false, true] {
                    for (_, _, ds) in &decls {
                        for d in ds.iter().filter(|d| d.important == important && (d.prop == "font-size" || d.prop == "font") == (pass == 0)) {
                            apply(&mut st, &parent, d, vw, vh);
                        }
                    }
                    for d in inline.iter().filter(|d| d.important == important && (d.prop == "font-size" || d.prop == "font") == (pass == 0)) {
                        apply(&mut st, &parent, d, vw, vh);
                    }
                }
            }
        }
        styles[n] = Some(st);
    }
    styles.into_iter().map(|s| s.unwrap_or_else(Style::root)).collect()
}

/// Standard-Stylesheet des Browsers (wie in Firefox, gekuerzt)
pub const UA_CSS: &str = r#"
html, body, div, p, h1, h2, h3, h4, h5, h6, ul, ol, li, dl, dt, dd, blockquote, pre, form, fieldset, table, header, footer,
nav, section, article, aside, main, figure, figcaption, address, hr, details, summary, center, menu, legend, caption, hgroup, search { display: block; }
head, script, style, title, meta, link, noscript, template, svg, iframe, object, embed, canvas, video, audio, map, datalist, dialog, base, param, source, track { display: none; }
li { display: list-item; }
table { display: table; border-spacing: 2px; }
tr { display: table-row; }
td, th { display: table-cell; padding: 2px 4px; }
th { font-weight: bold; text-align: center; }
thead, tbody, tfoot { display: block; }
body { margin: 8px; }
p, dl, figure, blockquote { margin: 1em 0; }
blockquote { margin-left: 40px; margin-right: 40px; }
h1 { font-size: 2em; margin: 0.67em 0; font-weight: bold; }
h2 { font-size: 1.5em; margin: 0.83em 0; font-weight: bold; }
h3 { font-size: 1.17em; margin: 1em 0; font-weight: bold; }
h4 { margin: 1.33em 0; font-weight: bold; }
h5 { font-size: 0.83em; margin: 1.67em 0; font-weight: bold; }
h6 { font-size: 0.67em; margin: 2.33em 0; font-weight: bold; }
ul, ol, menu { margin: 1em 0; padding-left: 40px; }
li ul, li ol { margin: 0; }
dd { margin-left: 40px; }
b, strong, th, dt { font-weight: bold; }
i, em, cite, var, dfn { font-style: italic; }
a { color: #0B57D0; text-decoration: underline; }
u, ins { text-decoration: underline; }
s, strike, del { text-decoration: line-through; }
code, kbd, samp, tt, pre { font-family: monospace; }
pre { white-space: pre; margin: 1em 0; }
small { font-size: smaller; }
big { font-size: larger; }
sub, sup { font-size: smaller; }
center { text-align: center; }
hr { border: 1px solid #C8CCD4; margin: 0.5em 0; }
mark { background-color: #FFF59D; }
fieldset { border: 1px solid #C0C0C0; margin: 0 2px; padding: 0.35em 0.75em 0.625em; }
img { display: inline; }
input, button, select, textarea { display: inline-block; }
button { padding: 2px 8px; }
[hidden] { display: none; }
"#;
