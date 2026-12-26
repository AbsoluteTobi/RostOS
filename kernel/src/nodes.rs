//! RostNodes – visuelle Programmiersprache (aehnlich Unreal-Blueprints).
//!
//! Ein Programm ist ein Graph aus Nodes. Weisse Ausfuehrungs-Pins legen die
//! Reihenfolge fest, farbige Daten-Pins liefern Werte (Zahl, Text, Bool, Farbe).
//! Reine Nodes (Mathe, Logik) werden bei Bedarf berechnet, Aktions-Nodes laufen,
//! wenn ein Ausfuehrungs-Strang sie erreicht.

extern crate alloc;

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Pin { Exec, Num, Text, Bool, Color, Any }

impl Pin {
    pub fn color(self) -> u32 {
        match self {
            Pin::Exec => 0xF2F4F8, Pin::Num => 0x5FD3FF, Pin::Text => 0xFF7AC8, Pin::Bool => 0xFF5D5D,
            Pin::Color => 0xFFC24D, Pin::Any => 0xB6A6FF,
        }
    }
    /// Darf eine Leitung von `self` (Ausgang) nach `to` (Eingang) gehen?
    pub fn fits(self, to: Pin) -> bool {
        match (self, to) {
            (Pin::Exec, Pin::Exec) => true,
            (Pin::Exec, _) | (_, Pin::Exec) => false,
            (_, Pin::Any) | (Pin::Any, _) | (_, Pin::Text) => true,
            (Pin::Num, Pin::Color) | (Pin::Color, Pin::Num) | (Pin::Num, Pin::Bool) => true,
            (a, b) => a == b,
        }
    }
}

pub struct Def {
    pub id: &'static str,
    pub title: &'static str,
    pub cat: &'static str,
    pub ins: &'static [(&'static str, Pin, &'static str)], // Name, Typ, Standardwert
    pub outs: &'static [(&'static str, Pin)],
}

impl Def {
    pub fn pure(&self) -> bool { !self.ins.iter().any(|p| p.1 == Pin::Exec) && !self.outs.iter().any(|p| p.1 == Pin::Exec) }
}

pub const CATS: &[(&str, u32)] = &[
    ("Ereignisse", 0xC2324A), ("Ablauf", 0x5A6273), ("Variablen", 0x2E9E62), ("Mathe", 0x1F8EA8),
    ("Logik", 0xA8461F), ("Text", 0xA0337A), ("Zeichnen", 0x2F5FD0), ("Aktionen", 0x6A47C2),
];

pub fn cat_color(c: &str) -> u32 {
    CATS.iter().find(|(n, _)| *n == c).map(|(_, col)| *col).unwrap_or(0x555555)
}

const E: Pin = Pin::Exec;
const N: Pin = Pin::Num;
const T: Pin = Pin::Text;
const B: Pin = Pin::Bool;
const C: Pin = Pin::Color;
const A: Pin = Pin::Any;

pub static DEFS: &[Def] = &[
    // Ereignisse
    Def { id: "start", title: "Beim Start", cat: "Ereignisse", ins: &[], outs: &[("", E)] },
    Def { id: "tick", title: "Jedes Bild", cat: "Ereignisse", ins: &[], outs: &[("", E), ("Delta (s)", N)] },
    Def { id: "key", title: "Taste gedrückt", cat: "Ereignisse", ins: &[], outs: &[("", E), ("Zeichen", T)] },
    Def { id: "click", title: "Mausklick", cat: "Ereignisse", ins: &[], outs: &[("", E), ("X", N), ("Y", N)] },
    // Ablauf
    Def { id: "if", title: "Wenn", cat: "Ablauf", ins: &[("", E, ""), ("Bedingung", B, "false")], outs: &[("Wahr", E), ("Falsch", E)] },
    Def { id: "for", title: "Zählschleife", cat: "Ablauf", ins: &[("", E, ""), ("Von", N, "0"), ("Bis", N, "9")], outs: &[("Schleife", E), ("Index", N), ("Fertig", E)] },
    Def { id: "seq", title: "Nacheinander", cat: "Ablauf", ins: &[("", E, "")], outs: &[("Dann 1", E), ("Dann 2", E), ("Dann 3", E)] },
    Def { id: "delay", title: "Warten", cat: "Ablauf", ins: &[("", E, ""), ("Sekunden", N, "1")], outs: &[("", E)] },
    // Variablen
    Def { id: "set", title: "Variable setzen", cat: "Variablen", ins: &[("", E, ""), ("Name", T, "x"), ("Wert", A, "0")], outs: &[("", E), ("Wert", A)] },
    Def { id: "get", title: "Variable lesen", cat: "Variablen", ins: &[("Name", T, "x")], outs: &[("Wert", A)] },
    // Mathe
    Def { id: "add", title: "Plus", cat: "Mathe", ins: &[("A", N, "0"), ("B", N, "0")], outs: &[("Ergebnis", N)] },
    Def { id: "sub", title: "Minus", cat: "Mathe", ins: &[("A", N, "0"), ("B", N, "0")], outs: &[("Ergebnis", N)] },
    Def { id: "mul", title: "Mal", cat: "Mathe", ins: &[("A", N, "1"), ("B", N, "1")], outs: &[("Ergebnis", N)] },
    Def { id: "div", title: "Geteilt", cat: "Mathe", ins: &[("A", N, "1"), ("B", N, "1")], outs: &[("Ergebnis", N)] },
    Def { id: "mod", title: "Rest", cat: "Mathe", ins: &[("A", N, "0"), ("B", N, "2")], outs: &[("Ergebnis", N)] },
    Def { id: "rand", title: "Zufallszahl", cat: "Mathe", ins: &[("Min", N, "0"), ("Max", N, "100")], outs: &[("Zahl", N)] },
    Def { id: "sin", title: "Sinus (Grad)", cat: "Mathe", ins: &[("Winkel", N, "0")], outs: &[("Ergebnis", N)] },
    Def { id: "cos", title: "Kosinus (Grad)", cat: "Mathe", ins: &[("Winkel", N, "0")], outs: &[("Ergebnis", N)] },
    Def { id: "abs", title: "Betrag", cat: "Mathe", ins: &[("Zahl", N, "0")], outs: &[("Ergebnis", N)] },
    Def { id: "time", title: "Zeit (s)", cat: "Mathe", ins: &[], outs: &[("Sekunden", N)] },
    // Logik
    Def { id: "gt", title: "Größer als", cat: "Logik", ins: &[("A", N, "0"), ("B", N, "0")], outs: &[("Ergebnis", B)] },
    Def { id: "lt", title: "Kleiner als", cat: "Logik", ins: &[("A", N, "0"), ("B", N, "0")], outs: &[("Ergebnis", B)] },
    Def { id: "eq", title: "Gleich", cat: "Logik", ins: &[("A", A, "0"), ("B", A, "0")], outs: &[("Ergebnis", B)] },
    Def { id: "and", title: "Und", cat: "Logik", ins: &[("A", B, "false"), ("B", B, "false")], outs: &[("Ergebnis", B)] },
    Def { id: "or", title: "Oder", cat: "Logik", ins: &[("A", B, "false"), ("B", B, "false")], outs: &[("Ergebnis", B)] },
    Def { id: "not", title: "Nicht", cat: "Logik", ins: &[("A", B, "false")], outs: &[("Ergebnis", B)] },
    // Text
    Def { id: "concat", title: "Text verbinden", cat: "Text", ins: &[("A", T, ""), ("B", T, "")], outs: &[("Text", T)] },
    Def { id: "len", title: "Textlänge", cat: "Text", ins: &[("Text", T, "")], outs: &[("Länge", N)] },
    // Zeichnen
    Def { id: "clear", title: "Bild füllen", cat: "Zeichnen", ins: &[("", E, ""), ("Farbe", C, "#0B0F17")], outs: &[("", E)] },
    Def { id: "rect", title: "Rechteck", cat: "Zeichnen", ins: &[("", E, ""), ("X", N, "10"), ("Y", N, "10"), ("Breite", N, "50"), ("Höhe", N, "30"), ("Farbe", C, "#3DFFA2")], outs: &[("", E)] },
    Def { id: "circle", title: "Kreis", cat: "Zeichnen", ins: &[("", E, ""), ("X", N, "100"), ("Y", N, "100"), ("Radius", N, "20"), ("Farbe", C, "#3DFFA2")], outs: &[("", E)] },
    Def { id: "text", title: "Text zeichnen", cat: "Zeichnen", ins: &[("", E, ""), ("X", N, "10"), ("Y", N, "10"), ("Text", T, "Hallo"), ("Größe", N, "18"), ("Farbe", C, "#FFFFFF")], outs: &[("", E)] },
    Def { id: "rgb", title: "Farbe aus RGB", cat: "Zeichnen", ins: &[("Rot", N, "255"), ("Grün", N, "255"), ("Blau", N, "255")], outs: &[("Farbe", C)] },
    Def { id: "size", title: "Bildgröße", cat: "Zeichnen", ins: &[], outs: &[("Breite", N), ("Höhe", N)] },
    // Aktionen
    Def { id: "print", title: "Ausgabe", cat: "Aktionen", ins: &[("", E, ""), ("Text", T, "Hallo RostOS!")], outs: &[("", E)] },
    Def { id: "tone", title: "Ton spielen", cat: "Aktionen", ins: &[("", E, ""), ("Frequenz", N, "440"), ("Dauer (ms)", N, "150")], outs: &[("", E)] },
];

pub fn def_index(id: &str) -> Option<usize> { DEFS.iter().position(|d| d.id == id) }

// ------------------------------------------------------------------ Werte

#[derive(Clone, Debug)]
pub enum Value { Num(f64), Text(String), Bool(bool) }

impl Value {
    pub fn num(&self) -> f64 {
        match self {
            Value::Num(n) => *n,
            Value::Bool(b) => *b as u8 as f64,
            Value::Text(t) => parse_num(t).or_else(|| parse_color(t).map(|c| c as f64)).unwrap_or(0.0),
        }
    }
    pub fn text(&self) -> String {
        match self {
            Value::Num(n) => fmt_num(*n),
            Value::Bool(b) => String::from(if *b { "wahr" } else { "falsch" }),
            Value::Text(t) => t.clone(),
        }
    }
    pub fn bool(&self) -> bool {
        match self {
            Value::Bool(b) => *b,
            Value::Num(n) => *n != 0.0,
            Value::Text(t) => { let l = t.trim().to_ascii_lowercase(); !(l.is_empty() || l == "false" || l == "falsch" || l == "0") }
        }
    }
    pub fn color(&self) -> u32 {
        match self {
            Value::Text(t) => parse_color(t).unwrap_or(0xFFFFFF),
            other => (other.num() as i64).clamp(0, 0xFFFFFF) as u32,
        }
    }
}

pub fn parse_num(s: &str) -> Option<f64> {
    let s = s.trim().replace(',', ".");
    if s.is_empty() { return None; }
    s.parse::<f64>().ok()
}

pub fn parse_color(s: &str) -> Option<u32> {
    let h = s.trim().strip_prefix('#')?;
    match h.len() {
        6 => u32::from_str_radix(h, 16).ok(),
        3 => { let v = u32::from_str_radix(h, 16).ok()?; Some(((v >> 8) & 15) * 0x110000 | ((v >> 4) & 15) * 0x1100 | (v & 15) * 0x11) }
        _ => None,
    }
}

pub fn fmt_num(n: f64) -> String {
    if n.is_nan() { return String::from("keine Zahl"); }
    if libm::fabs(n - libm::round(n)) < 1e-9 && libm::fabs(n) < 1e15 { return format!("{}", n as i64); }
    let s = format!("{:.3}", n);
    String::from(s.trim_end_matches('0').trim_end_matches('.'))
}

/// Konstante eines Eingangs als Wert lesen
fn const_value(pin: Pin, s: &str) -> Value {
    match pin {
        Pin::Num => Value::Num(parse_num(s).unwrap_or(0.0)),
        Pin::Bool => Value::Bool(Value::Text(s.to_string()).bool()),
        Pin::Color => Value::Num(parse_color(s).unwrap_or(0xFFFFFF) as f64),
        _ => match parse_num(s) { Some(n) if pin == Pin::Any => Value::Num(n), _ => Value::Text(s.to_string()) },
    }
}

// ------------------------------------------------------------------ Graph

#[derive(Clone)]
pub struct Node {
    pub def: usize,
    pub x: i32,
    pub y: i32,
    pub consts: Vec<String>,
}

#[derive(Clone, Copy, PartialEq)]
pub struct Link { pub from: usize, pub out: usize, pub to: usize, pub inp: usize }

#[derive(Clone, Default)]
pub struct Graph {
    pub nodes: Vec<Option<Node>>,
    pub links: Vec<Link>,
}

impl Graph {
    /// Beispiel-Layout: x-Abstaende strecken, damit sich Nodes nicht ueberlappen
    fn add_ex(&mut self, id: &str, x: i32, y: i32, consts: &[&str]) -> usize { self.add(id, x * 13 / 10, y, consts) }

    pub fn add(&mut self, id: &str, x: i32, y: i32, consts: &[&str]) -> usize {
        let d = def_index(id).unwrap_or(0);
        let mut c: Vec<String> = DEFS[d].ins.iter().map(|p| p.2.to_string()).collect();
        for (i, v) in consts.iter().enumerate() {
            // Konstanten gelten fuer die Daten-Eingaenge der Reihe nach
            let data: Vec<usize> = DEFS[d].ins.iter().enumerate().filter(|(_, p)| p.1 != Pin::Exec).map(|(k, _)| k).collect();
            if let Some(&k) = data.get(i) { c[k] = v.to_string(); }
        }
        self.nodes.push(Some(Node { def: d, x, y, consts: c }));
        self.nodes.len() - 1
    }

    pub fn node(&self, i: usize) -> Option<&Node> { self.nodes.get(i).and_then(|n| n.as_ref()) }

    /// Verbinden; ersetzt bestehende Leitungen, wo nur eine erlaubt ist
    pub fn connect(&mut self, from: usize, out: usize, to: usize, inp: usize) -> bool {
        let (Some(a), Some(b)) = (self.node(from), self.node(to)) else { return false };
        if from == to { return false; }
        let (pa, pb) = (DEFS[a.def].outs[out].1, DEFS[b.def].ins[inp].1);
        if !pa.fits(pb) { return false; }
        if pa == Pin::Exec {
            self.links.retain(|l| !(l.from == from && l.out == out)); // ein Ausfuehrungs-Ausgang -> ein Ziel
        } else {
            self.links.retain(|l| !(l.to == to && l.inp == inp)); // ein Daten-Eingang <- eine Quelle
        }
        self.links.push(Link { from, out, to, inp });
        true
    }

    pub fn remove_node(&mut self, i: usize) {
        if let Some(n) = self.nodes.get_mut(i) { *n = None; }
        self.links.retain(|l| l.from != i && l.to != i);
    }

    pub fn input_link(&self, to: usize, inp: usize) -> Option<Link> {
        self.links.iter().copied().find(|l| l.to == to && l.inp == inp)
    }

    // ---------------------------------------------------------- Datei

    pub fn save(&self) -> String {
        let mut map = BTreeMap::new();
        let mut s = String::from("rostnodes 1\n");
        for (i, n) in self.nodes.iter().enumerate() {
            let Some(n) = n else { continue };
            map.insert(i, map.len());
            s.push_str(&format!("n {} {} {}", DEFS[n.def].id, n.x, n.y));
            for c in &n.consts { s.push('\t'); s.push_str(&c.replace('\t', " ").replace('\n', " ")); }
            s.push('\n');
        }
        for l in &self.links {
            if let (Some(a), Some(b)) = (map.get(&l.from), map.get(&l.to)) { s.push_str(&format!("l {} {} {} {}\n", a, l.out, b, l.inp)); }
        }
        s
    }

    pub fn load(text: &str) -> Option<Graph> {
        let mut g = Graph::default();
        let mut lines = text.lines();
        if !lines.next()?.starts_with("rostnodes") { return None; }
        for line in lines {
            if let Some(rest) = line.strip_prefix("n ") {
                let mut parts = rest.split('\t');
                let head: Vec<&str> = parts.next()?.split(' ').collect();
                let d = def_index(head.first()?)?;
                let x = head.get(1)?.parse().ok()?;
                let y = head.get(2)?.parse().ok()?;
                let mut consts: Vec<String> = DEFS[d].ins.iter().map(|p| p.2.to_string()).collect();
                for (k, c) in parts.enumerate() { if k < consts.len() { consts[k] = c.to_string(); } }
                g.nodes.push(Some(Node { def: d, x, y, consts }));
            } else if let Some(rest) = line.strip_prefix("l ") {
                let v: Vec<usize> = rest.split(' ').filter_map(|p| p.parse().ok()).collect();
                if v.len() == 4 { g.connect(v[0], v[1], v[2], v[3]); }
            }
        }
        Some(g)
    }
}

// ------------------------------------------------------------------ Ausfuehrung

pub enum Cmd {
    Clear(u32),
    Rect(i32, i32, i32, i32, u32),
    Circle(i32, i32, i32, u32),
    Text(i32, i32, String, u16, u32),
}

pub const CANVAS_W: i32 = 480;
pub const CANVAS_H: i32 = 300;
const STEP_LIMIT: u32 = 200_000;

pub struct Vm {
    vars: BTreeMap<String, Value>,
    outputs: BTreeMap<(usize, usize), Value>,
    pub cmds: Vec<Cmd>,
    pub log: Vec<String>,
    /// Ausfuehrungs-Leitungen, die gerade benutzt wurden (Index, aktiv bis)
    pub glow: BTreeMap<usize, u64>,
    delays: Vec<(u64, usize, usize)>,
    steps: u32,
    depth: u32,
    pub error: Option<String>,
    now: u64,
    start_ms: u64,
}

impl Vm {
    pub fn new(now: u64) -> Vm {
        Vm { vars: BTreeMap::new(), outputs: BTreeMap::new(), cmds: Vec::new(), log: Vec::new(), glow: BTreeMap::new(),
             delays: Vec::new(), steps: 0, depth: 0, error: None, now, start_ms: now }
    }

    pub fn vars(&self) -> &BTreeMap<String, Value> { &self.vars }

    fn say(&mut self, s: String) {
        self.log.push(s);
        if self.log.len() > 200 { self.log.remove(0); }
    }

    fn fail(&mut self, s: &str) {
        if self.error.is_none() { self.error = Some(s.to_string()); self.say(format!("Fehler: {}", s)); }
    }

    /// Wert an Eingang `inp` von Node `n`
    fn input(&mut self, g: &Graph, n: usize, inp: usize) -> Value {
        let node = g.node(n).unwrap();
        let pin = DEFS[node.def].ins[inp].1;
        match g.input_link(n, inp) {
            Some(l) => {
                let src = g.node(l.from).unwrap();
                if DEFS[src.def].pure() { self.pure(g, l.from, l.out) }
                else { self.outputs.get(&(l.from, l.out)).cloned().unwrap_or(Value::Num(0.0)) }
            }
            None => const_value(pin, &node.consts[inp]),
        }
    }

    fn pure(&mut self, g: &Graph, n: usize, out: usize) -> Value {
        self.depth += 1;
        if self.depth > 300 { self.fail("Zu tief verschachtelt (Kreis in den Datenleitungen?)"); self.depth -= 1; return Value::Num(0.0); }
        let id = DEFS[g.node(n).unwrap().def].id;
        let num = |vm: &mut Vm, k: usize| vm.input(g, n, k).num();
        let v = match id {
            "get" => { let name = self.input(g, n, 0).text(); self.vars.get(&name).cloned().unwrap_or(Value::Num(0.0)) }
            "add" => Value::Num(num(self, 0) + num(self, 1)),
            "sub" => Value::Num(num(self, 0) - num(self, 1)),
            "mul" => Value::Num(num(self, 0) * num(self, 1)),
            "div" => { let b = num(self, 1); if b == 0.0 { self.fail("Geteilt durch 0"); Value::Num(0.0) } else { Value::Num(num(self, 0) / b) } }
            "mod" => { let b = num(self, 1); if b == 0.0 { Value::Num(0.0) } else { Value::Num(libm::fmod(num(self, 0), b)) } }
            "rand" => {
                let (lo, hi) = (num(self, 0), num(self, 1));
                let mut r = [0u8; 8];
                crate::libc_shim::fill_random(&mut r);
                let f = (u64::from_le_bytes(r) >> 11) as f64 / (1u64 << 53) as f64;
                Value::Num(libm::floor(lo + f * (hi - lo + 1.0)).min(hi))
            }
            "sin" => Value::Num(libm::sin(num(self, 0) * core::f64::consts::PI / 180.0)),
            "cos" => Value::Num(libm::cos(num(self, 0) * core::f64::consts::PI / 180.0)),
            "abs" => Value::Num(libm::fabs(num(self, 0))),
            "time" => Value::Num((self.now - self.start_ms) as f64 / 1000.0),
            "gt" => Value::Bool(num(self, 0) > num(self, 1)),
            "lt" => Value::Bool(num(self, 0) < num(self, 1)),
            "eq" => { let (a, b) = (self.input(g, n, 0), self.input(g, n, 1)); Value::Bool(a.text() == b.text()) }
            "and" => Value::Bool(self.input(g, n, 0).bool() && self.input(g, n, 1).bool()),
            "or" => Value::Bool(self.input(g, n, 0).bool() || self.input(g, n, 1).bool()),
            "not" => Value::Bool(!self.input(g, n, 0).bool()),
            "concat" => { let a = self.input(g, n, 0).text(); let b = self.input(g, n, 1).text(); Value::Text(a + &b) }
            "len" => Value::Num(self.input(g, n, 0).text().chars().count() as f64),
            "rgb" => {
                let c = |v: f64| (v.clamp(0.0, 255.0)) as u32;
                Value::Text(format!("#{:06X}", (c(num(self, 0)) << 16) | (c(num(self, 1)) << 8) | c(num(self, 2))))
            }
            "size" => Value::Num(if out == 0 { CANVAS_W as f64 } else { CANVAS_H as f64 }),
            _ => Value::Num(0.0),
        };
        self.depth -= 1;
        v
    }

    /// Ausfuehrung ueber Ausgang `out` von Node `n` weitergeben
    fn follow(&mut self, g: &Graph, n: usize, out: usize) {
        let targets: Vec<(usize, Link)> = g.links.iter().enumerate().filter(|(_, l)| l.from == n && l.out == out).map(|(i, l)| (i, *l)).collect();
        for (li, l) in targets {
            self.glow.insert(li, self.now + 250);
            self.run(g, l.to);
        }
    }

    fn run(&mut self, g: &Graph, n: usize) {
        if self.error.is_some() { return; }
        self.steps += 1;
        if self.steps > STEP_LIMIT { self.fail("Zu viele Schritte in einem Bild (Endlosschleife?)"); return; }
        if self.depth > 400 { self.fail("Ablauf zu tief verschachtelt"); return; }
        let Some(node) = g.node(n) else { return };
        self.depth += 1;
        let id = DEFS[node.def].id;
        match id {
            "if" => { let c = self.input(g, n, 1).bool(); self.follow(g, n, if c { 0 } else { 1 }); }
            "for" => {
                let (a, b) = (self.input(g, n, 1).num() as i64, self.input(g, n, 2).num() as i64);
                if b - a > 100_000 { self.fail("Schleife zu lang (über 100000 Durchläufe)"); }
                else {
                    let mut i = a;
                    while i <= b && self.error.is_none() {
                        self.outputs.insert((n, 1), Value::Num(i as f64));
                        self.follow(g, n, 0);
                        i += 1;
                    }
                    self.follow(g, n, 2);
                }
            }
            "seq" => { for k in 0..3 { self.follow(g, n, k); } }
            "delay" => {
                let s = self.input(g, n, 1).num().clamp(0.0, 3600.0);
                self.delays.push((self.now + (s * 1000.0) as u64, n, 0));
            }
            "set" => {
                let name = self.input(g, n, 1).text();
                let v = self.input(g, n, 2);
                self.outputs.insert((n, 1), v.clone());
                self.vars.insert(name, v);
                self.follow(g, n, 0);
            }
            "print" => { let t = self.input(g, n, 1).text(); self.say(t); self.follow(g, n, 0); }
            "tone" => {
                let (f, d) = (self.input(g, n, 1).num() as f32, self.input(g, n, 2).num() as u32);
                crate::sound::tone(crate::sound::Wave::Square, f.clamp(20.0, 8000.0), d.min(3000));
                self.follow(g, n, 0);
            }
            "clear" => {
                let c = self.input(g, n, 1).color();
                self.cmds.clear();
                self.cmds.push(Cmd::Clear(c));
                self.follow(g, n, 0);
            }
            "rect" => {
                let v: Vec<f64> = (1..5).map(|k| self.input(g, n, k).num()).collect();
                let c = self.input(g, n, 5).color();
                self.draw(Cmd::Rect(v[0] as i32, v[1] as i32, v[2] as i32, v[3] as i32, c));
                self.follow(g, n, 0);
            }
            "circle" => {
                let v: Vec<f64> = (1..4).map(|k| self.input(g, n, k).num()).collect();
                let c = self.input(g, n, 4).color();
                self.draw(Cmd::Circle(v[0] as i32, v[1] as i32, v[2] as i32, c));
                self.follow(g, n, 0);
            }
            "text" => {
                let (x, y) = (self.input(g, n, 1).num() as i32, self.input(g, n, 2).num() as i32);
                let t = self.input(g, n, 3).text();
                let size = self.input(g, n, 4).num().clamp(8.0, 64.0) as u16;
                let c = self.input(g, n, 5).color();
                self.draw(Cmd::Text(x, y, t, size, c));
                self.follow(g, n, 0);
            }
            _ => {}
        }
        self.depth -= 1;
    }

    fn draw(&mut self, c: Cmd) {
        if self.cmds.len() > 6000 { self.cmds.drain(1..1000); }
        self.cmds.push(c);
    }

    fn fire_event(&mut self, g: &Graph, id: &str, outs: &[Value]) {
        let ev: Vec<usize> = g.nodes.iter().enumerate().filter(|(_, n)| n.as_ref().map_or(false, |n| DEFS[n.def].id == id)).map(|(i, _)| i).collect();
        for n in ev {
            for (k, v) in outs.iter().enumerate() { self.outputs.insert((n, k + 1), v.clone()); }
            self.depth = 0;
            self.follow(g, n, 0);
        }
    }

    pub fn start(&mut self, g: &Graph) {
        self.steps = 0;
        self.cmds.push(Cmd::Clear(0x0B0F17));
        self.fire_event(g, "start", &[]);
    }

    /// Ein Bild weiter (etwa 60 mal pro Sekunde)
    pub fn frame(&mut self, g: &Graph, now: u64, dt: f64) {
        self.now = now;
        self.steps = 0;
        self.glow.retain(|_, until| *until > now);
        // abgelaufene "Warten"-Nodes fortsetzen
        let due: Vec<(u64, usize, usize)> = self.delays.iter().copied().filter(|d| d.0 <= now).collect();
        self.delays.retain(|d| d.0 > now);
        for (_, n, out) in due { self.depth = 0; self.follow(g, n, out); }
        self.fire_event(g, "tick", &[Value::Num(dt)]);
    }

    pub fn key(&mut self, g: &Graph, c: char) {
        self.steps = 0;
        self.fire_event(g, "key", &[Value::Text(c.to_string())]);
    }

    pub fn click(&mut self, g: &Graph, x: i32, y: i32) {
        self.steps = 0;
        self.fire_event(g, "click", &[Value::Num(x as f64), Value::Num(y as f64)]);
    }
}

// ------------------------------------------------------------------ Beispiel

/// Beispielprojekt: springender Ball, Klick = neue Farbe + Ton
pub fn example() -> Graph {
    let mut g = Graph::default();
    // Start: Variablen setzen
    let st = g.add_ex("start", 40, 40, &[]);
    let s1 = g.add_ex("set", 200, 30, &["x", "120"]);
    let s2 = g.add_ex("set", 420, 30, &["y", "80"]);
    let s3 = g.add_ex("set", 640, 30, &["vx", "4"]);
    let s4 = g.add_ex("set", 860, 30, &["vy", "3"]);
    let s5 = g.add_ex("set", 1080, 30, &["farbe", "#3DFFA2"]);
    let pr = g.add_ex("print", 1300, 30, &["Ball-Demo läuft! Klick in die Vorschau = neue Farbe"]);
    for (a, b) in [(st, s1), (s1, s2), (s2, s3), (s3, s4), (s4, s5), (s5, pr)] { g.connect(a, 0, b, 0); }

    // Jedes Bild: Hintergrund, bewegen, abprallen, zeichnen
    let tk = g.add_ex("tick", 40, 260, &[]);
    let cl = g.add_ex("clear", 200, 250, &["#0B0F17"]);
    let sx = g.add_ex("set", 420, 250, &["x"]);
    let gx = g.add_ex("get", 250, 420, &["x"]);
    let gvx = g.add_ex("get", 250, 500, &["vx"]);
    let ax = g.add_ex("add", 420, 440, &[]);
    let sy = g.add_ex("set", 640, 250, &["y"]);
    let gy = g.add_ex("get", 470, 580, &["y"]);
    let gvy = g.add_ex("get", 470, 660, &["vy"]);
    let ay = g.add_ex("add", 640, 600, &[]);
    g.connect(tk, 0, cl, 0); g.connect(cl, 0, sx, 0); g.connect(sx, 0, sy, 0);
    g.connect(gx, 0, ax, 0); g.connect(gvx, 0, ax, 1); g.connect(ax, 0, sx, 2);
    g.connect(gy, 0, ay, 0); g.connect(gvy, 0, ay, 1); g.connect(ay, 0, sy, 2);
    // links/rechts abprallen
    let ifx = g.add_ex("if", 860, 250, &[]);
    let gx2 = g.add_ex("get", 700, 760, &["x"]);
    let lt1 = g.add_ex("lt", 860, 760, &["", "18"]);
    let gt1 = g.add_ex("gt", 860, 850, &["", "462"]);
    let orx = g.add_ex("or", 1040, 790, &[]);
    g.connect(gx2, 0, lt1, 0); g.connect(gx2, 0, gt1, 0); g.connect(lt1, 0, orx, 0); g.connect(gt1, 0, orx, 1); g.connect(orx, 0, ifx, 1);
    let svx = g.add_ex("set", 1080, 250, &["vx"]);
    let gvx2 = g.add_ex("get", 1060, 450, &["vx"]);
    let mx = g.add_ex("mul", 1240, 450, &["", "-1"]);
    g.connect(gvx2, 0, mx, 0); g.connect(mx, 0, svx, 2);
    g.connect(sy, 0, ifx, 0); g.connect(ifx, 0, svx, 0);
    // oben/unten abprallen
    let ify = g.add_ex("if", 1300, 250, &[]);
    let gy2 = g.add_ex("get", 1220, 600, &["y"]);
    let lt2 = g.add_ex("lt", 1380, 600, &["", "18"]);
    let gt2 = g.add_ex("gt", 1380, 690, &["", "282"]);
    let ory = g.add_ex("or", 1560, 630, &[]);
    g.connect(gy2, 0, lt2, 0); g.connect(gy2, 0, gt2, 0); g.connect(lt2, 0, ory, 0); g.connect(gt2, 0, ory, 1); g.connect(ory, 0, ify, 1);
    g.connect(svx, 0, ify, 0); g.connect(ifx, 1, ify, 0);
    let svy = g.add_ex("set", 1520, 250, &["vy"]);
    let gvy2 = g.add_ex("get", 1520, 450, &["vy"]);
    let my = g.add_ex("mul", 1700, 450, &["", "-1"]);
    g.connect(gvy2, 0, my, 0); g.connect(my, 0, svy, 2);
    g.connect(ify, 0, svy, 0);
    // Ball zeichnen
    let ci = g.add_ex("circle", 1760, 250, &["", "", "16"]);
    let gx3 = g.add_ex("get", 1740, 560, &["x"]);
    let gy3 = g.add_ex("get", 1740, 640, &["y"]);
    let gf = g.add_ex("get", 1740, 720, &["farbe"]);
    g.connect(gx3, 0, ci, 1); g.connect(gy3, 0, ci, 2); g.connect(gf, 0, ci, 4);
    g.connect(svy, 0, ci, 0); g.connect(ify, 1, ci, 0);
    let tx = g.add_ex("text", 1980, 250, &["12", "10", "RostNodes", "16", "#8A93A8"]);
    g.connect(ci, 0, tx, 0);

    // Klick: neue Zufallsfarbe + Ton
    let ck = g.add_ex("click", 40, 980, &[]);
    let sf = g.add_ex("set", 420, 970, &["farbe"]);
    let rgb = g.add_ex("rgb", 240, 1080, &[]);
    for k in 0..3 {
        let r = g.add_ex("rand", 40, 1080 + k as i32 * 90, &["60", "255"]);
        g.connect(r, 0, rgb, k);
    }
    g.connect(rgb, 0, sf, 2);
    let tn = g.add_ex("tone", 640, 970, &["660", "80"]);
    g.connect(ck, 0, sf, 0); g.connect(sf, 0, tn, 0);
    g
}
