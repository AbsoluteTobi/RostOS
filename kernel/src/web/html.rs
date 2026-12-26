//! HTML-Parser: macht aus HTML-Text einen Dokumentbaum (DOM).
//! Fehlertolerant wie echte Browser: fehlende End-Tags werden ergaenzt,
//! falsch verschachtelte ignoriert.

extern crate alloc;

use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

pub enum Kind {
    Element { tag: String, attrs: Vec<(String, String)> },
    Text(String),
}

pub struct Node {
    pub kind: Kind,
    pub parent: usize,
    pub children: Vec<usize>,
}

pub struct Dom {
    pub nodes: Vec<Node>,
}

impl Dom {
    pub fn tag(&self, i: usize) -> &str {
        match &self.nodes[i].kind { Kind::Element { tag, .. } => tag, Kind::Text(_) => "" }
    }
    pub fn attr(&self, i: usize, name: &str) -> Option<&str> {
        match &self.nodes[i].kind {
            Kind::Element { attrs, .. } => attrs.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str()),
            _ => None,
        }
    }
    /// Erstes Element mit diesem Tag (Tiefensuche)
    pub fn find(&self, tag: &str) -> Option<usize> {
        (0..self.nodes.len()).find(|&i| self.tag(i) == tag)
    }
    /// Gesamter Text unterhalb eines Knotens
    pub fn text_of(&self, i: usize) -> String {
        let mut s = String::new();
        self.collect_text(i, &mut s);
        s
    }
    fn collect_text(&self, i: usize, out: &mut String) {
        match &self.nodes[i].kind {
            Kind::Text(t) => out.push_str(t),
            Kind::Element { .. } => for &c in &self.nodes[i].children { self.collect_text(c, out); },
        }
    }
    pub fn title(&self) -> String {
        self.find("title").map(|t| collapse(&self.text_of(t))).unwrap_or_default()
    }
}

pub fn collapse(s: &str) -> String {
    let mut out = String::new();
    let mut sp = false;
    for c in s.chars() {
        if c.is_whitespace() { sp = true; } else {
            if sp && !out.is_empty() { out.push(' '); }
            sp = false;
            out.push(c);
        }
    }
    out
}

const VOID: &[&str] = &["area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "param", "source", "track", "wbr", "keygen"];
const RAW: &[&str] = &["script", "style", "textarea", "title", "noscript", "xmp", "template", "svg"];
/// Diese Start-Tags schliessen ein offenes <p>
const CLOSES_P: &[&str] = &["address", "article", "aside", "blockquote", "details", "div", "dl", "fieldset", "figcaption", "figure",
    "footer", "form", "h1", "h2", "h3", "h4", "h5", "h6", "header", "hr", "main", "menu", "nav", "ol", "p", "pre", "section", "table", "ul"];

/// HTML-Zeichenreferenz (&amp; &#228; ...) aufloesen
fn entity(name: &str) -> Option<char> {
    if let Some(n) = name.strip_prefix('#') {
        let v = if let Some(h) = n.strip_prefix('x').or_else(|| n.strip_prefix('X')) { u32::from_str_radix(h, 16).ok()? } else { n.parse().ok()? };
        return char::from_u32(v).or(Some('?'));
    }
    Some(match name {
        "amp" => '&', "lt" => '<', "gt" => '>', "quot" => '"', "apos" => '\'', "nbsp" => '\u{a0}',
        "copy" => '©', "reg" => '®', "trade" => '™', "euro" => '€', "pound" => '£', "yen" => '¥', "cent" => '¢',
        "auml" => 'ä', "ouml" => 'ö', "uuml" => 'ü', "Auml" => 'Ä', "Ouml" => 'Ö', "Uuml" => 'Ü', "szlig" => 'ß',
        "eacute" => 'é', "egrave" => 'è', "aacute" => 'á', "agrave" => 'à', "ccedil" => 'ç', "ntilde" => 'ñ',
        "mdash" => '—', "ndash" => '–', "hellip" => '…', "laquo" => '«', "raquo" => '»', "bull" => '•', "middot" => '·',
        "times" => '×', "divide" => '÷', "deg" => '°', "plusmn" => '±', "para" => '¶', "sect" => '§',
        "lsquo" => '‘', "rsquo" => '’', "ldquo" => '“', "rdquo" => '”', "sbquo" => '‚', "bdquo" => '„',
        "larr" => '←', "rarr" => '→', "uarr" => '↑', "darr" => '↓', "hearts" => '♥', "check" => '✓',
        "shy" => '\u{ad}', "zwj" | "zwnj" | "lrm" | "rlm" => '\u{200b}', "thinsp" | "ensp" | "emsp" => ' ',
        "frac12" => '½', "frac14" => '¼', "sup2" => '²', "sup3" => '³', "micro" => 'µ', "iexcl" => '¡', "iquest" => '¿',
        _ => return None,
    })
}

pub fn decode_entities(s: &str) -> String {
    if !s.contains('&') { return s.to_string(); }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let end = rest[1..].find(|c: char| !(c.is_ascii_alphanumeric() || c == '#')).map(|e| e + 1).unwrap_or(rest.len());
        let name = &rest[1..end];
        match (end < 33).then(|| entity(name)).flatten() {
            Some(c) => {
                out.push(c);
                rest = &rest[end..];
                if rest.starts_with(';') { rest = &rest[1..]; }
            }
            None => { out.push('&'); rest = &rest[1..]; }
        }
    }
    out.push_str(rest);
    out
}

struct Builder {
    dom: Dom,
    stack: Vec<usize>,
}

impl Builder {
    fn cur(&self) -> usize { *self.stack.last().unwrap() }
    fn add(&mut self, kind: Kind) -> usize {
        let parent = self.cur();
        let i = self.dom.nodes.len();
        self.dom.nodes.push(Node { kind, parent, children: Vec::new() });
        self.dom.nodes[parent].children.push(i);
        i
    }
    fn open_has(&self, tag: &str) -> bool {
        self.stack.iter().skip(1).any(|&i| self.dom.tag(i) == tag)
    }
    fn close(&mut self, tag: &str) {
        if let Some(p) = self.stack.iter().rposition(|&i| self.dom.tag(i) == tag) {
            if p > 0 { self.stack.truncate(p); }
        }
    }
    fn text(&mut self, t: &str) {
        if t.is_empty() { return; }
        let t = decode_entities(t);
        // an vorigen Text anhaengen
        let cur = self.cur();
        if let Some(&last) = self.dom.nodes[cur].children.last() {
            if let Kind::Text(prev) = &mut self.dom.nodes[last].kind { prev.push_str(&t); return; }
        }
        self.add(Kind::Text(t));
    }
    fn start(&mut self, tag: String, attrs: Vec<(String, String)>) {
        // implizite Schliessungen
        let t = tag.as_str();
        if CLOSES_P.contains(&t) && self.open_has("p") { self.close("p"); }
        match t {
            "li" => {
                // offenes <li> derselben Liste schliessen (nicht das einer aeusseren Liste)
                let near = self.stack.iter().rev().map(|&i| self.dom.tag(i)).find(|t| *t == "li" || *t == "ul" || *t == "ol");
                if near == Some("li") { self.close("li"); }
            }
            "dt" | "dd" => { if self.dom.tag(self.cur()) == "dt" || self.dom.tag(self.cur()) == "dd" { let c = String::from(self.dom.tag(self.cur())); self.close(&c); } }
            "tr" => { if self.dom.tag(self.cur()) == "td" || self.dom.tag(self.cur()) == "th" { let c = String::from(self.dom.tag(self.cur())); self.close(&c); } if self.dom.tag(self.cur()) == "tr" { self.close("tr"); } }
            "td" | "th" => { if self.dom.tag(self.cur()) == "td" || self.dom.tag(self.cur()) == "th" { let c = String::from(self.dom.tag(self.cur())); self.close(&c); } }
            "option" => { if self.dom.tag(self.cur()) == "option" { self.close("option"); } }
            "a" => { if self.open_has("a") { self.close("a"); } }
            _ => {}
        }
        let void = VOID.contains(&t);
        let i = self.add(Kind::Element { tag, attrs });
        if !void { self.stack.push(i); }
        if self.stack.len() > 400 { self.stack.truncate(400); }
    }
}

pub fn parse(src: &str) -> Dom {
    let mut b = Builder { dom: Dom { nodes: vec![Node { kind: Kind::Element { tag: String::from("#document"), attrs: Vec::new() }, parent: 0, children: Vec::new() }] }, stack: vec![0] };
    let bytes = src.as_bytes();
    let mut i = 0;
    let mut text_start = 0;
    while i < bytes.len() {
        if bytes[i] != b'<' { i += 1; continue; }
        // Text davor
        b.text(&src[text_start..i]);
        let rest = &src[i..];
        if rest.starts_with("<!--") {
            i += rest.find("-->").map(|e| e + 3).unwrap_or(rest.len());
            text_start = i;
            continue;
        }
        if rest.starts_with("<!") || rest.starts_with("<?") {
            i += rest.find('>').map(|e| e + 1).unwrap_or(rest.len());
            text_start = i;
            continue;
        }
        let closing = rest.starts_with("</");
        let name_start = if closing { 2 } else { 1 };
        let name_len = rest[name_start..].find(|c: char| c.is_whitespace() || c == '>' || c == '/').unwrap_or(rest.len() - name_start);
        let name = rest[name_start..name_start + name_len].to_ascii_lowercase();
        if name.is_empty() || !name.chars().next().unwrap().is_ascii_alphabetic() {
            // kein Tag, "<" als Text behandeln
            i += 1;
            continue;
        }
        // Ende des Tags finden (Anfuehrungszeichen beachten)
        let mut j = i + name_start + name_len;
        let mut quote = 0u8;
        while j < bytes.len() {
            let c = bytes[j];
            if quote != 0 { if c == quote { quote = 0; } }
            else if c == b'"' || c == b'\'' { quote = c; }
            else if c == b'>' { break; }
            j += 1;
        }
        let inner = &src[i + name_start + name_len..j.min(src.len())];
        i = (j + 1).min(src.len());
        text_start = i;
        if closing {
            if name == "p" && !b.open_has("p") { b.start(String::from("p"), Vec::new()); }
            if name == "br" { b.start(String::from("br"), Vec::new()); continue; }
            b.close(&name);
            continue;
        }
        let attrs = parse_attrs(inner);
        let raw = RAW.contains(&name.as_str());
        b.start(name.clone(), attrs);
        if raw {
            // Rohtext bis zum passenden End-Tag
            let end_tag = alloc::format!("</{}", name);
            let lower = src[i..].to_ascii_lowercase();
            let e = lower.find(&end_tag).unwrap_or(lower.len());
            let content = &src[i..i + e];
            if name == "textarea" || name == "title" { b.text(content); }
            else if name == "style" || name == "script" {
                let n = b.cur();
                let idx = b.dom.nodes.len();
                b.dom.nodes.push(Node { kind: Kind::Text(String::from(content)), parent: n, children: Vec::new() });
                b.dom.nodes[n].children.push(idx);
            }
            i += e;
            i += src[i..].find('>').map(|x| x + 1).unwrap_or(src.len() - i);
            text_start = i;
            b.close(&name);
        }
    }
    b.text(&src[text_start.min(src.len())..]);
    b.dom
}

fn parse_attrs(s: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        while i < b.len() && (b[i].is_ascii_whitespace() || b[i] == b'/') { i += 1; }
        let ns = i;
        while i < b.len() && !b[i].is_ascii_whitespace() && b[i] != b'=' && b[i] != b'>' && b[i] != b'/' { i += 1; }
        if ns == i { i += 1; continue; }
        let name = s[ns..i].to_ascii_lowercase();
        while i < b.len() && b[i].is_ascii_whitespace() { i += 1; }
        let mut value = String::new();
        if i < b.len() && b[i] == b'=' {
            i += 1;
            while i < b.len() && b[i].is_ascii_whitespace() { i += 1; }
            if i < b.len() && (b[i] == b'"' || b[i] == b'\'') {
                let q = b[i];
                i += 1;
                let vs = i;
                while i < b.len() && b[i] != q { i += 1; }
                value = decode_entities(&s[vs..i.min(s.len())]);
                i += 1;
            } else {
                let vs = i;
                while i < b.len() && !b[i].is_ascii_whitespace() && b[i] != b'>' { i += 1; }
                value = decode_entities(&s[vs..i]);
            }
        }
        if out.len() < 64 { out.push((name, value)); }
    }
    out
}
