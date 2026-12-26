//! RostBrowser: Web-Browser im RostOS-Design.
//! Tabs, Verlauf, Lesezeichen, HTTPS mit Zertifikatspruefung, Formulare
//! (Suche), Bilder (PNG/JPEG), Zoom. Ohne JavaScript.

extern crate alloc;

use super::apps::{App, AppKind, Ev};
use super::ui::{self, hit, TEXT, TEXT_DIM};
use super::Sys;
use crate::font;
use crate::gfx::{Font, Screen};
use crate::http::{self, Url};
use crate::input;
use crate::web::css::{self, Sheet, Style};
use crate::web::html::{self, Dom};
use crate::web::layout::{self, FieldKind, Item, Layout};
use crate::web::loader::{self, Content, Done, Image};
use alloc::collections::BTreeMap;
use alloc::format;
use alloc::rc::Rc;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

const TABS_H: i32 = 34;
const BAR_H: i32 = 44;
const MARKS_H: i32 = 30;
const STATUS_H: i32 = 22;
const START: &str = "rost://start";
const BOOKMARK_FILE: &str = "/system/lesezeichen.txt";
const SEARCH: &str = "https://html.duckduckgo.com/html/?q=";

enum ImgState {
    Loading(u64),
    Ready(Image),
    Failed,
}

struct PageState {
    dom: Dom,
    css: Vec<String>,
    base: Option<Url>,
    sheets: Option<(i32, Vec<Sheet>)>,
    styles: Option<Vec<Style>>,
    layout: Option<Layout>,
    layout_w: i32,
    layout_zoom: f32,
    dirty: bool,
}

struct Tab {
    url: String,
    title: String,
    history: Vec<String>,
    hpos: usize,
    job: Option<u64>,
    post: Option<Vec<u8>>,
    load_start: u64,
    error: Option<String>,
    page: Option<PageState>,
    scroll: i32,
    secure: bool,
    images: BTreeMap<String, ImgState>,
    scaled: BTreeMap<(String, i32, i32), Vec<u32>>,
    values: BTreeMap<usize, String>,
    checked: BTreeMap<usize, bool>,
    focus: Option<usize>,
    fragment: Option<String>,
    last_relayout: u64,
}

impl Tab {
    fn new() -> Tab {
        Tab {
            url: String::new(), title: String::from("Neuer Tab"), history: Vec::new(), hpos: 0, job: None, post: None,
            load_start: 0, error: None, page: None, scroll: 0, secure: false, images: BTreeMap::new(), scaled: BTreeMap::new(),
            values: BTreeMap::new(), checked: BTreeMap::new(), focus: None, fragment: None, last_relayout: 0,
        }
    }
    fn image_jobs(&self) -> Vec<u64> {
        self.images.values().filter_map(|s| if let ImgState::Loading(j) = s { Some(*j) } else { None }).collect()
    }
}

pub struct Browser {
    w: i32,
    h: i32,
    tabs: Vec<Tab>,
    cur: usize,
    addr: String,
    addr_focus: bool,
    hover: Option<String>,
    scroll_drag: Option<(i32, i32)>,
    marks: Vec<(String, String)>,
    zoom: f32,
    title_buf: String,
    accent: u32,
}

fn start_page(acc: u32) -> String {
    format!(r##"<html><head><title>Neuer Tab</title><style>
body {{ background:#0B0F17; color:#DCE3F0; margin:0; }}
.wrap {{ max-width:820px; margin:0 auto; padding:64px 24px 40px; text-align:center; }}
h1 {{ font-size:46px; color:#{a:06X}; margin:0 0 4px; }}
.sub {{ color:#8A93A8; margin:0 0 34px; }}
form {{ margin:0 0 40px; }}
input.q {{ width:520px; font-size:18px; }}
.tiles {{ display:flex; }}
a.tile {{ display:block; background:#131926; border:1px solid #22304A; border-radius:14px; padding:14px 16px; margin:6px; color:#DCE3F0; text-decoration:none; width:170px; text-align:left; }}
.tile b {{ color:#{a:06X}; font-size:17px; }}
.tile span {{ color:#8A93A8; font-size:13px; }}
.hint {{ color:#5F6880; font-size:13px; margin-top:40px; }}
</style></head><body><div class="wrap">
<h1>RostBrowser</h1><p class="sub">Schnell, ohne Tracking-Skripte, direkt in RostOS.</p>
<form action="https://html.duckduckgo.com/html/" method="get"><input class="q" name="q" placeholder="Im Web suchen (DuckDuckGo) oder Adresse eingeben"> <input type="submit" value="Suchen"></form>
<div class="tiles">
<a class="tile" href="https://de.wikipedia.org/wiki/Wikipedia:Hauptseite"><b>Wikipedia</b><br><span>Die freie Enzyklopädie</span></a>
<a class="tile" href="https://html.duckduckgo.com/html/"><b>DuckDuckGo</b><br><span>Suche ohne JavaScript</span></a>
<a class="tile" href="https://news.ycombinator.com/"><b>Hacker News</b><br><span>Technik-Nachrichten</span></a>
<a class="tile" href="https://lite.cnn.com/"><b>CNN Lite</b><br><span>Nachrichten als Text</span></a>
</div>
<p class="hint">Seiten, die stark auf JavaScript setzen (z. B. claude.ai), zeigt RostBrowser noch nicht richtig an.</p>
</div></body></html>"##, a = acc)
}

fn error_page(url: &str, msg: &str) -> String {
    let esc = |s: &str| s.replace('&', "&amp;").replace('<', "&lt;");
    format!(r#"<html><head><title>Fehler</title></head><body style="background:#0B0F17;color:#DCE3F0;margin:0">
<div style="max-width:700px;margin:0 auto;padding:80px 24px"><h1 style="color:#FF5D7A;font-size:34px">Seite kann nicht geladen werden</h1>
<p style="color:#8A93A8">{}</p><p style="font-size:18px">{}</p><p style="color:#8A93A8">Neu laden mit dem Kreis-Pfeil oben links oder F5.</p></div></body></html>"#, esc(url), esc(msg))
}

impl Browser {
    pub fn new() -> Self {
        let bi = crate::boot_info();
        let (sw, sh) = (bi.width as i32, bi.height as i32);
        let w = (sw - 60).clamp(560, 1600);
        let h = (sh - 140).clamp(380, 1000);
        let mut b = Browser {
            w, h, tabs: Vec::new(), cur: 0, addr: String::new(), addr_focus: false, hover: None, scroll_drag: None,
            marks: Vec::new(), zoom: 1.0, title_buf: String::from("RostBrowser"), accent: 0x3DFFA2,
        };
        b.load_marks();
        b.new_tab(START);
        b
    }

    fn tab(&mut self) -> &mut Tab { &mut self.tabs[self.cur] }

    fn content_rect(&self) -> (i32, i32, i32, i32) {
        let top = TABS_H + BAR_H + if self.marks.is_empty() { 0 } else { MARKS_H };
        (0, top, self.w - 12, self.h - top - STATUS_H)
    }

    // ------------------------------------------------------------ Lesezeichen

    fn load_marks(&mut self) {
        self.marks.clear();
        match crate::fs::read(BOOKMARK_FILE) {
            Ok(d) => {
                for line in loader::decode_text(&d).lines() {
                    if let Some((u, t)) = line.split_once('\t') { self.marks.push((u.to_string(), t.to_string())); }
                }
            }
            Err(_) => {
                for (u, t) in [("https://de.wikipedia.org/", "Wikipedia"), ("https://html.duckduckgo.com/html/", "DuckDuckGo"), ("https://news.ycombinator.com/", "Hacker News")] {
                    self.marks.push((u.to_string(), t.to_string()));
                }
            }
        }
    }

    fn save_marks(&self) {
        let mut s = String::new();
        for (u, t) in &self.marks { s.push_str(&format!("{}\t{}\n", u, t.replace('\t', " "))); }
        if !crate::fs::is_dir("/system") { let _ = crate::fs::mkdir("/system"); }
        let _ = crate::fs::write(BOOKMARK_FILE, s.as_bytes());
    }

    fn toggle_mark(&mut self, sys: &mut Sys) {
        let (url, title) = (self.tabs[self.cur].url.clone(), self.tabs[self.cur].title.clone());
        if url.is_empty() || url == START { return; }
        if let Some(i) = self.marks.iter().position(|(u, _)| *u == url) {
            self.marks.remove(i);
            sys.toast("Lesezeichen entfernt");
        } else {
            let mut t: String = title.chars().take(28).collect();
            if t.is_empty() { t = url.clone(); }
            self.marks.push((url, t));
            sys.toast("Lesezeichen gespeichert");
        }
        self.save_marks();
    }

    // ------------------------------------------------------------ Navigation

    fn new_tab(&mut self, url: &str) {
        self.tabs.push(Tab::new());
        self.cur = self.tabs.len() - 1;
        self.navigate(url, None, true);
    }

    fn close_tab(&mut self, i: usize) {
        let t = &self.tabs[i];
        let mut jobs = t.image_jobs();
        if let Some(j) = t.job { jobs.push(j); }
        loader::cancel(&jobs);
        self.tabs.remove(i);
        if self.tabs.is_empty() { self.new_tab(START); }
        if self.cur >= self.tabs.len() { self.cur = self.tabs.len() - 1; }
        self.addr = self.tabs[self.cur].url.clone();
    }

    /// Eingabe der Adressleiste in eine Adresse verwandeln
    fn to_url(input: &str) -> String {
        let s = input.trim();
        if s.starts_with("http://") || s.starts_with("https://") || s.starts_with("rost://") { return s.to_string(); }
        if !s.contains(' ') && (s.contains('.') || s.starts_with("localhost")) && !s.ends_with('.') {
            return format!("https://{}", s);
        }
        format!("{}{}", SEARCH, http::url_encode(s))
    }

    fn navigate(&mut self, url: &str, post: Option<Vec<u8>>, push: bool) {
        let acc = self.accent;
        let t = &mut self.tabs[self.cur];
        // gleiche Seite, nur Sprungmarke?
        if post.is_none() {
            if let Some((base, frag)) = url.split_once('#') {
                if base == t.url.split('#').next().unwrap_or("") && t.page.is_some() {
                    // sofort zur Sprungmarke, wenn die Seite schon gesetzt ist
                    let y = t.page.as_ref().and_then(|p| p.layout.as_ref()).and_then(|l| l.anchors.iter().find(|(id, _)| id == frag).map(|(_, y)| *y));
                    match y { Some(y) => t.scroll = y, None => t.fragment = Some(frag.to_string()) }
                    t.url = url.to_string();
                    self.addr = url.to_string();
                    return;
                }
            }
        }
        let mut jobs = t.image_jobs();
        if let Some(j) = t.job.take() { jobs.push(j); }
        loader::cancel(&jobs);
        if push {
            t.history.truncate(t.hpos + if t.history.is_empty() { 0 } else { 1 });
            t.history.push(url.to_string());
            t.hpos = t.history.len() - 1;
        }
        t.url = url.to_string();
        t.error = None;
        t.focus = None;
        t.fragment = url.split_once('#').map(|(_, f)| f.to_string());
        t.post = post.clone();
        if url == START {
            t.secure = true;
            t.title = String::from("Neuer Tab");
            Self::show(t, html::parse(&start_page(acc)), Vec::new(), None);
        } else {
            t.job = Some(loader::load_page(url, post));
            t.load_start = crate::idt::ticks();
        }
        self.addr = url.to_string();
    }

    fn show(t: &mut Tab, dom: Dom, mut css: Vec<String>, base: Option<Url>) {
        // interne Seiten: eingebettetes CSS selbst einsammeln
        if css.is_empty() {
            for n in 0..dom.nodes.len() { if dom.tag(n) == "style" { css.push(dom.text_of(n)); } }
        }
        let title = dom.title();
        if !title.is_empty() { t.title = title; }
        t.images.clear();
        t.scaled.clear();
        t.values.clear();
        t.checked.clear();
        t.scroll = 0;
        t.page = Some(PageState { dom, css, base, sheets: None, styles: None, layout: None, layout_w: 0, layout_zoom: 0.0, dirty: true });
    }

    fn back(&mut self) {
        let t = self.tab();
        if t.hpos > 0 { t.hpos -= 1; let u = t.history[t.hpos].clone(); self.navigate(&u, None, false); }
    }

    fn forward(&mut self) {
        let t = self.tab();
        if t.hpos + 1 < t.history.len() { t.hpos += 1; let u = t.history[t.hpos].clone(); self.navigate(&u, None, false); }
    }

    fn reload(&mut self) {
        let (u, p) = (self.tabs[self.cur].url.clone(), self.tabs[self.cur].post.clone());
        if !u.is_empty() { self.navigate(&u, p, false); }
    }

    // ------------------------------------------------------------ Laden & Layout

    fn poll(&mut self, sys: &mut Sys) {
        self.accent = sys.accent;
        let now = crate::idt::ticks();
        for ti in 0..self.tabs.len() {
            let t = &mut self.tabs[ti];
            let mut ids = t.image_jobs();
            if let Some(j) = t.job { ids.push(j); }
            if ids.is_empty() { continue; }
            for (id, done) in loader::take(&ids) {
                match done {
                    Done::Page(res) => {
                        if t.job != Some(id) { continue; }
                        t.job = None;
                        match res {
                            Ok(p) => {
                                let shown_url = if let Some(f) = &t.fragment { format!("{}#{}", p.url, f) } else { p.url.clone() };
                                t.secure = p.secure;
                                let base = p.dom.find("base").and_then(|b| p.dom.attr(b, "href")).and_then(|h| Url::parse(&p.url).and_then(|u| u.join(h))).and_then(|u| Url::parse(&u)).or_else(|| Url::parse(&p.url));
                                // <meta http-equiv="refresh" content="0;url=...">
                                let refresh = (0..p.dom.nodes.len()).find(|&n| p.dom.tag(n) == "meta" && p.dom.attr(n, "http-equiv").map_or(false, |v| v.eq_ignore_ascii_case("refresh")))
                                    .and_then(|n| p.dom.attr(n, "content")).and_then(|c| {
                                        let (d, rest) = c.split_once(';')?;
                                        if d.trim().parse::<f32>().ok()? > 3.0 { return None; }
                                        let u = rest.trim().trim_start_matches(|c: char| c == 'u' || c == 'U' || c == 'r' || c == 'R' || c == 'l' || c == 'L').trim_start_matches('=').trim_matches(|c| c == '\'' || c == '"');
                                        base.as_ref()?.join(u)
                                    });
                                t.url = shown_url;
                                if let Some(h) = t.history.get_mut(t.hpos) { *h = t.url.clone(); }
                                let title_fallback = p.url.clone();
                                let img = if let Content::Image(i) = p.content { Some(i) } else { None };
                                Self::show(t, p.dom, p.css, base);
                                if t.title == "Neuer Tab" || t.title.is_empty() { t.title = title_fallback; }
                                if let Some(i) = img { t.images.insert(p.url.clone(), ImgState::Ready(i)); }
                                if ti == self.cur { self.addr = t.url.clone(); }
                                if let Some(r) = refresh { if ti == self.cur { self.navigate(&r, None, false); return; } }
                            }
                            Err(e) => {
                                t.error = Some(e.clone());
                                let url = t.url.clone();
                                t.title = String::from("Fehler");
                                Self::show(t, html::parse(&error_page(&url, &e)), Vec::new(), None);
                            }
                        }
                    }
                    Done::Image(url, res) => {
                        t.images.insert(url, match res { Ok(i) => ImgState::Ready(i), Err(_) => ImgState::Failed });
                        if let Some(p) = &mut t.page { p.dirty = true; }
                    }
                }
            }
            let _ = now;
        }
    }

    fn relayout(&mut self) {
        let (_, _, cw, _) = self.content_rect();
        let zoom = self.zoom;
        let now = crate::idt::ticks();
        let t = &mut self.tabs[self.cur];
        let Some(p) = &mut t.page else { return };
        let need = p.layout.is_none() || p.layout_w != cw || p.layout_zoom != zoom || (p.dirty && now - t.last_relayout > 300);
        if !need { return; }
        let vw = cw as f32 / zoom;
        if p.sheets.as_ref().map_or(true, |(w, _)| *w != cw) {
            let mut ua = Sheet::default();
            ua.parse(css::UA_CSS, vw);
            let mut author = Sheet::default();
            for c in &p.css { author.parse(c, vw); }
            p.sheets = Some((cw, alloc::vec![ua, author]));
            p.styles = None;
        }
        if p.styles.is_none() {
            let sh = &p.sheets.as_ref().unwrap().1;
            let refs: Vec<&Sheet> = sh.iter().collect();
            p.styles = Some(css::compute(&p.dom, &refs, vw, (self.h) as f32 / zoom));
        }
        let images = &t.images;
        let base = p.base.clone();
        let values = &t.values;
        let dom = &p.dom;
        let size_fn = |src: &str| -> Option<(i32, i32)> { match images.get(src) { Some(ImgState::Ready(i)) => Some((i.w, i.h)), _ => None } };
        let resolve_fn = |h: &str| -> Option<String> { match &base { Some(b) => b.join(h), None => if h.starts_with("http") || h.starts_with("rost:") { Some(h.to_string()) } else { None } } };
        let field_fn = |n: usize| -> String { field_value(dom, values, n) };
        let input = layout::Input { dom: &p.dom, styles: p.styles.as_ref().unwrap(), width: cw, zoom, image_size: &size_fn, resolve: &resolve_fn, field_text: &field_fn };
        let lay = layout::layout(&input);
        let wanted = lay.wanted_images.clone();
        p.layout = Some(lay);
        p.layout_w = cw;
        p.layout_zoom = zoom;
        p.dirty = false;
        t.last_relayout = now;
        // fehlende Bilder anfordern (hoechstens 60 pro Seite)
        for u in wanted {
            if t.images.len() >= 60 { break; }
            if !t.images.contains_key(&u) {
                let j = loader::load_image(&u);
                t.images.insert(u, ImgState::Loading(j));
            }
        }
        // Sprungmarke anfahren
        if let Some(f) = t.fragment.take() {
            if let Some(y) = p.layout.as_ref().unwrap().anchors.iter().find(|(id, _)| *id == f).map(|(_, y)| *y) { t.scroll = y; }
        }
    }

    // ------------------------------------------------------------ Formulare

    fn form_of(dom: &Dom, n: usize) -> Option<usize> {
        let mut p = n;
        for _ in 0..60 {
            if dom.tag(p) == "form" { return Some(p); }
            if p == 0 { return None; }
            p = dom.nodes[p].parent;
        }
        None
    }

    fn submit(&mut self, from: usize) {
        let t = &self.tabs[self.cur];
        let Some(p) = &t.page else { return };
        let dom = &p.dom;
        let Some(form) = Self::form_of(dom, from) else { return };
        let mut pairs: Vec<(String, String)> = Vec::new();
        let mut stack = alloc::vec![form];
        while let Some(n) = stack.pop() {
            for &c in dom.nodes[n].children.iter().rev() { stack.push(c); }
            let tag = dom.tag(n);
            let Some(name) = dom.attr(n, "name").filter(|s| !s.is_empty()) else { continue };
            let ty = dom.attr(n, "type").unwrap_or("text").to_ascii_lowercase();
            match tag {
                "input" => match ty.as_str() {
                    "submit" | "image" | "button" | "reset" => if n == from { pairs.push((name.to_string(), dom.attr(n, "value").unwrap_or("").to_string())); },
                    "checkbox" | "radio" => if *t.checked.get(&n).unwrap_or(&dom.attr(n, "checked").is_some()) { pairs.push((name.to_string(), dom.attr(n, "value").unwrap_or("on").to_string())); },
                    _ => pairs.push((name.to_string(), field_value(dom, &t.values, n))),
                },
                "textarea" | "select" => pairs.push((name.to_string(), field_value_raw(dom, &t.values, n))),
                "button" if n == from => pairs.push((name.to_string(), dom.attr(n, "value").unwrap_or("").to_string())),
                _ => {}
            }
        }
        let query: Vec<String> = pairs.iter().map(|(k, v)| format!("{}={}", http::url_encode(k), http::url_encode(v))).collect();
        let query = query.join("&");
        let action = dom.attr(form, "action").unwrap_or("");
        let method = dom.attr(form, "method").unwrap_or("get").to_ascii_lowercase();
        let target = match &p.base { Some(b) => b.join(action), None => Url::parse(action).map(|u| u.to_string()) };
        let Some(target) = target else { return };
        if method == "post" {
            self.navigate(&target, Some(query.into_bytes()), true);
        } else {
            let base = target.split('?').next().unwrap_or(&target).to_string();
            self.navigate(&format!("{}?{}", base, query), None, true);
        }
    }

    // ------------------------------------------------------------ Zeichnen

    fn draw_page(&mut self, s: &mut Screen) {
        let (cx, cy, cw, ch) = self.content_rect();
        let t = &mut self.tabs[self.cur];
        let Some(p) = &t.page else {
            s.rect(cx, cy, cw, ch, 0xFFFFFF);
            return;
        };
        let Some(lay) = &p.layout else { s.rect(cx, cy, cw, ch, 0xFFFFFF); return; };
        let max_scroll = (lay.height - ch).max(0);
        t.scroll = t.scroll.clamp(0, max_scroll);
        let sc = t.scroll;
        let clip = s.clip_save();
        s.clip_to(cx, cy, cw, ch);
        s.rect(cx, cy, cw, ch, lay.bg);
        let (top, bot) = (sc - 40, sc + ch + 40);
        for it in &lay.items {
            if it.bottom() < top || it.top() > bot { continue; }
            match it {
                Item::Rect { x, y, w, h, color, radius } => {
                    if *radius > 1 { s.round_rect(cx + x, cy + y - sc, *w, *h, (*radius).min(*h / 2), *color); }
                    else { s.rect(cx + x, cy + y - sc, *w, *h, *color); }
                }
                Item::Border { x, y, w, h, b, color } => {
                    let (x, y) = (cx + x, cy + y - sc);
                    if b[0] > 0 { s.rect(x, y, *w, b[0], *color); }
                    if b[2] > 0 { s.rect(x, y + h - b[2], *w, b[2], *color); }
                    if b[3] > 0 { s.rect(x, y, b[3], *h, *color); }
                    if b[1] > 0 { s.rect(x + w - b[1], y, b[1], *h, *color); }
                }
                Item::Text { x, y, text, size, bold, mono, color, underline, strike } => {
                    let (x, y) = (cx + x, cy + y - sc);
                    let w = if *mono { s.ttext(x, y + (*size as i32 - 16) / 2, text, Font::Small, *color) } else { font::draw(s, x, y, text, *size, *bold, *color) };
                    let (asc, lh) = font::line_metrics(*size);
                    if *underline { s.rect(x, y + asc + 2, w, 1.max(*size as i32 / 14), *color); }
                    if *strike { s.rect(x, y + lh / 2, w, 1, *color); }
                }
                Item::Image { x, y, w, h, src } => {
                    let key = (src.to_string(), *w, *h);
                    if !t.scaled.contains_key(&key) {
                        if let Some(ImgState::Ready(img)) = t.images.get(&**src) {
                            if t.scaled.len() > 80 { t.scaled.clear(); }
                            let px = if img.w == *w && img.h == *h { img.px.clone() } else { loader::scale(img, *w, *h) };
                            t.scaled.insert(key.clone(), px);
                        }
                    }
                    if let Some(px) = t.scaled.get(&key) { s.blit_alpha(cx + x, cy + y - sc, *w, *h, px); }
                }
                Item::Placeholder { x, y, w, h, alt } => {
                    let (x, y) = (cx + x, cy + y - sc);
                    if *w > 2 && *h > 2 {
                        s.rect(x, y, *w, *h, 0xE9ECF2);
                        s.frame_rect(x, y, *w, *h, 1, 0xC9CED8);
                        if !alt.is_empty() && *h >= 16 {
                            let c = s.clip_save();
                            s.clip_to(x + 2, y, w - 4, *h);
                            font::draw(s, x + 4, y + (h - 18) / 2, alt, 13, false, 0x6B7385);
                            s.clip_restore(c);
                        }
                    }
                }
                Item::Field { .. } => {}
            }
        }
        // Formularfelder obenauf
        let acc = self.accent;
        for f in &lay.fields {
            if f.y + f.h < top || f.y > bot { continue; }
            let (x, y) = (cx + f.x, cy + f.y - sc);
            let focused = t.focus == Some(f.node);
            match f.kind {
                FieldKind::Submit | FieldKind::Button => {
                    s.round_rect(x, y, f.w, f.h, 6, 0xE4E8F0);
                    s.round_outline(x, y, f.w, f.h, 6, 0xA9B0BE, 255);
                    let label = field_value(&p.dom, &t.values, f.node);
                    let tw = font::width(&label, f.size, false);
                    font::draw(s, x + (f.w - tw) / 2, y + (f.h - font::line_metrics(f.size).1) / 2, &label, f.size, false, 0x1A1D23);
                }
                FieldKind::Checkbox | FieldKind::Radio => {
                    let on = *t.checked.get(&f.node).unwrap_or(&p.dom.attr(f.node, "checked").is_some());
                    s.round_rect(x, y, f.w, f.h, if f.kind == FieldKind::Radio { 9 } else { 3 }, 0xFFFFFF);
                    s.round_outline(x, y, f.w, f.h, if f.kind == FieldKind::Radio { 9 } else { 3 }, 0x8A92A3, 255);
                    if on { s.round_rect(x + 4, y + 4, f.w - 8, f.h - 8, if f.kind == FieldKind::Radio { 5 } else { 2 }, 0x2563EB); }
                }
                _ => {
                    s.round_rect(x, y, f.w, f.h, 6, 0xFFFFFF);
                    s.round_outline(x, y, f.w, f.h, 6, if focused { acc } else { 0x9AA2B2 }, 255);
                    if focused { s.round_outline(x - 1, y - 1, f.w + 2, f.h + 2, 7, acc, 120); }
                    let mut v = field_value_raw(&p.dom, &t.values, f.node);
                    if f.kind == FieldKind::Password { v = "•".repeat(v.chars().count()); }
                    let c = s.clip_save();
                    s.clip_to(x + 6, y, f.w - 12, f.h);
                    let lh = font::line_metrics(f.size).1;
                    let ty = if f.kind == FieldKind::TextArea { y + 6 } else { y + (f.h - lh) / 2 };
                    if v.is_empty() && !focused {
                        let ph = p.dom.attr(f.node, "placeholder").unwrap_or("");
                        font::draw(s, x + 8, ty, ph, f.size, false, 0x8A92A3);
                    } else {
                        // Ende des Textes sichtbar halten
                        let tw = font::width(&v, f.size, false);
                        let off = (tw - (f.w - 20)).max(0);
                        let w = font::draw(s, x + 8 - off, ty, &v, f.size, false, 0x1A1D23);
                        if focused && (crate::idt::ticks() / 500) % 2 == 0 { s.rect(x + 9 - off + w, ty + 2, 2, lh - 4, 0x1A1D23); }
                    }
                    if f.kind == FieldKind::Select {
                        s.rect(x + f.w - 24, y + 4, 1, f.h - 8, 0xC9CED8);
                        let (mx, my) = (x + f.w - 13, y + f.h / 2 - 2);
                        for k in 0..5 { s.rect(mx - 5 + k, my + k, 11 - 2 * k, 1, 0x4B5263); }
                    }
                    s.clip_restore(c);
                }
            }
        }
        s.clip_restore(clip);
        // Bildlaufleiste
        if lay.height > ch {
            let bx = cx + cw;
            s.rect(bx, cy, 12, ch, 0x0E121A);
            let bh = ((ch as i64 * ch as i64 / lay.height as i64) as i32).max(30);
            let by = cy + ((ch - bh) as i64 * sc as i64 / max_scroll.max(1) as i64) as i32;
            s.round_rect(bx + 2, by, 8, bh, 4, if self.scroll_drag.is_some() { acc } else { 0x4A5368 });
        } else {
            s.rect(cx + cw, cy, 12, ch, 0x0E121A);
        }
    }

    fn draw_chrome(&mut self, s: &mut Screen, mx: i32, my: i32) {
        let acc = self.accent;
        let w = self.w;
        // Tab-Leiste
        s.rect(0, 0, w, TABS_H, 0x080B12);
        let n = self.tabs.len() as i32;
        let tw = ((w - 60) / n.max(1)).clamp(80, 240);
        for (i, t) in self.tabs.iter().enumerate() {
            let x = 8 + i as i32 * (tw + 4);
            let cur = i == self.cur;
            let hov = hit(mx, my, x, 4, tw, TABS_H - 4);
            s.round_rect_a(x, 5, tw, TABS_H - 5, 9, if cur { 0x1A2232 } else { 0x111723 }, 255);
            if cur { s.rect_a(x + 10, 5, tw - 20, 2, acc, 230); }
            // Ladeanzeige oder Schloss
            if t.job.is_some() {
                let ph = ((crate::idt::ticks() / 80) % 8) as i32;
                for k in 0..3 { s.circle_a(x + 14 + k * 5, TABS_H / 2 + 2, 2, acc, if (ph / 2) % 3 == k { 255 } else { 80 }); }
            } else {
                s.circle_a(x + 18, TABS_H / 2 + 2, 4, if t.secure { acc } else { 0x6B7385 }, 200);
            }
            let c = s.clip_save();
            s.clip_to(x + 30, 5, tw - 56, TABS_H - 5);
            font::draw(s, x + 32, 11, &t.title, 13, cur, if cur { 0xE8EDF7 } else { 0x9AA3B8 });
            s.clip_restore(c);
            if hov || cur {
                let hx = hit(mx, my, x + tw - 22, 10, 16, 16);
                s.circle_a(x + tw - 14, TABS_H / 2 + 2, 8, 0xFF5D7A, if hx { 220 } else { 0 });
                s.line(x + tw - 17, TABS_H / 2 - 1, x + tw - 11, TABS_H / 2 + 5, 0xC9D1E0);
                s.line(x + tw - 11, TABS_H / 2 - 1, x + tw - 17, TABS_H / 2 + 5, 0xC9D1E0);
            }
        }
        let px = 8 + n * (tw + 4);
        if px + 28 < w {
            let hov = hit(mx, my, px, 6, 26, 24);
            s.round_rect_a(px, 7, 26, 22, 7, acc, if hov { 90 } else { 30 });
            s.rect(px + 8, 17, 10, 2, TEXT);
            s.rect(px + 12, 13, 2, 10, TEXT);
        }

        // Werkzeugleiste
        let y = TABS_H;
        s.rect(0, y, w, BAR_H, 0x1A2232);
        let t = &self.tabs[self.cur];
        let can_back = t.hpos > 0;
        let can_fwd = t.hpos + 1 < t.history.len();
        let btn = |s: &mut Screen, i: i32, enabled: bool| -> (i32, bool) {
            let bx = 8 + i * 36;
            let hov = enabled && hit(mx, my, bx, y + 6, 32, 32);
            if hov { s.round_rect_a(bx, y + 6, 32, 32, 8, acc, 50); }
            (bx, enabled)
        };
        let col = |e: bool| if e { 0xDCE3F0 } else { 0x4A5368 };
        let (bx, e) = btn(s, 0, can_back);
        for k in 0..6 { s.rect(bx + 10 + k, y + 22 - k, 2, 1 + 2 * k, col(e)); }
        s.rect(bx + 14, y + 21, 10, 2, col(e));
        let (bx, e) = btn(s, 1, can_fwd);
        for k in 0..6 { s.rect(bx + 21 - k, y + 22 - k, 2, 1 + 2 * k, col(e)); }
        s.rect(bx + 8, y + 21, 10, 2, col(e));
        let (bx, _) = btn(s, 2, true);
        if t.job.is_some() {
            s.line(bx + 10, y + 16, bx + 22, y + 28, 0xDCE3F0);
            s.line(bx + 22, y + 16, bx + 10, y + 28, 0xDCE3F0);
        } else {
            s.circle_a(bx + 16, y + 22, 8, 0xDCE3F0, 255);
            s.circle_a(bx + 16, y + 22, 6, 0x1A2232, 255);
            s.rect(bx + 18, y + 12, 6, 6, 0x1A2232);
            for k in 0..4 { s.rect(bx + 19 + k, y + 13 + k, 4 - k, 1, 0xDCE3F0); }
        }
        let (bx, _) = btn(s, 3, true);
        for k in 0..7 { s.rect(bx + 16 - k, y + 14 + k, 2 * k + 1, 1, 0xDCE3F0); }
        s.rect(bx + 11, y + 21, 11, 8, 0xDCE3F0);
        s.rect(bx + 15, y + 24, 3, 5, 0x1A2232);

        // Adressleiste
        let ax = 8 + 4 * 36 + 8;
        let aw = w - ax - 150;
        s.round_rect(ax, y + 6, aw, 32, 10, if self.addr_focus { 0x0C1019 } else { 0x111723 });
        s.round_outline(ax, y + 6, aw, 32, 10, if self.addr_focus { acc } else { 0x2A3448 }, 255);
        let secure = t.secure || t.url == START;
        let lx = ax + 12;
        let mut tx = ax + 34;
        if !self.addr_focus && t.url.starts_with("http://") {
            s.round_rect(ax + 6, y + 12, 86, 20, 6, 0x3A1E28);
            font::draw(s, ax + 12, y + 14, "Nicht sicher", 12, false, 0xFF8FA3);
            tx = ax + 100;
        } else {
            // Schloss
            let c = if secure { acc } else { 0x6B7385 };
            s.round_rect(lx, y + 21, 12, 10, 2, c);
            s.round_outline(lx + 2, y + 14, 8, 10, 4, c, 255);
        }
        let c = s.clip_save();
        s.clip_to(tx, y + 6, ax + aw - tx - 8, 32);
        let shown = if self.addr_focus { self.addr.clone() } else if t.url == START { String::new() } else { t.url.clone() };
        if shown.is_empty() && !self.addr_focus {
            font::draw(s, tx, y + 14, "Suchen oder Adresse eingeben", 15, false, 0x6B7385);
        } else {
            let tw = font::width(&shown, 15, false);
            let off = if self.addr_focus { (tw - (ax + aw - tx - 20)).max(0) } else { 0 };
            let ww = font::draw(s, tx - off, y + 14, &shown, 15, false, 0xE8EDF7);
            if self.addr_focus && (crate::idt::ticks() / 500) % 2 == 0 { s.rect(tx - off + ww + 1, y + 14, 2, 18, acc); }
        }
        s.clip_restore(c);

        // rechte Knoepfe: Lesezeichen, Zoom
        let rx = w - 142;
        let marked = self.marks.iter().any(|(u, _)| *u == t.url);
        let hov = hit(mx, my, rx, y + 6, 32, 32);
        if hov { s.round_rect_a(rx, y + 6, 32, 32, 8, acc, 50); }
        star(s, rx + 16, y + 22, if marked { acc } else { 0xDCE3F0 }, marked);
        for (k, lbl) in ["A-", "A+"].iter().enumerate() {
            let zx = rx + 38 + k as i32 * 34;
            if hit(mx, my, zx, y + 6, 30, 32) { s.round_rect_a(zx, y + 6, 30, 32, 8, acc, 50); }
            font::draw(s, zx + 6, y + 13, lbl, 14, true, 0xDCE3F0);
        }
        font::draw(s, rx + 108, y + 15, &format!("{}%", (self.zoom * 100.0) as i32), 12, false, TEXT_DIM);

        // Ladebalken
        if t.job.is_some() {
            let el = (crate::idt::ticks() - t.load_start) as i32;
            let p = (w as f32 * (1.0 - 1.0 / (1.0 + el as f32 / 1500.0))) as i32;
            s.rect(0, y + BAR_H - 2, p, 2, acc);
        } else {
            s.rect(0, y + BAR_H - 1, w, 1, 0x2A3448);
        }

        // Lesezeichenleiste
        if !self.marks.is_empty() {
            let my0 = TABS_H + BAR_H;
            s.rect(0, my0, w, MARKS_H, 0x141B28);
            let mut x = 10;
            for (u, title) in &self.marks {
                let tw = font::width(title, 13, false) + 20;
                if x + tw > w - 10 { break; }
                let hov = hit(mx, my, x, my0 + 4, tw, MARKS_H - 8);
                s.round_rect_a(x, my0 + 4, tw, MARKS_H - 8, 7, acc, if hov { 60 } else { 18 });
                font::draw(s, x + 10, my0 + 7, title, 13, false, 0xDCE3F0);
                let _ = u;
                x += tw + 6;
            }
            s.rect(0, my0 + MARKS_H - 1, w, 1, 0x2A3448);
        }

        // Statusleiste
        let sy = self.h - STATUS_H;
        s.rect(0, sy, w, STATUS_H, 0x080B12);
        let status = if let Some(h) = &self.hover { h.clone() }
            else if t.job.is_some() { format!("Lade {} ...", t.url) }
            else if let Some(e) = &t.error { format!("Fehler: {}", e) }
            else if t.secure && t.url.starts_with("https://") { String::from("Verbindung verschlüsselt (TLS), Zertifikat geprüft") }
            else if t.url.starts_with("http://") { String::from("Unverschlüsselte Verbindung") }
            else { String::from("Bereit") };
        let c = s.clip_save();
        s.clip_to(8, sy, w - 16, STATUS_H);
        font::draw(s, 10, sy + 3, &status, 12, false, TEXT_DIM);
        s.clip_restore(c);
    }

    // ------------------------------------------------------------ Eingaben

    fn click_content(&mut self, x: i32, y: i32, sys: &mut Sys) {
        let (cx, cy, _, _) = self.content_rect();
        let t = &mut self.tabs[self.cur];
        let Some(p) = &t.page else { return };
        let Some(lay) = &p.layout else { return };
        let (px, py) = (x - cx, y - cy + t.scroll);
        if let Some(f) = lay.fields.iter().find(|f| px >= f.x && px < f.x + f.w && py >= f.y && py < f.y + f.h) {
            let (node, kind) = (f.node, f.kind);
            match kind {
                FieldKind::Submit => { t.focus = None; self.submit(node); }
                FieldKind::Button => {}
                FieldKind::Checkbox => {
                    let cur = *t.checked.get(&node).unwrap_or(&p.dom.attr(node, "checked").is_some());
                    t.checked.insert(node, !cur);
                }
                FieldKind::Radio => {
                    let name = p.dom.attr(node, "name").unwrap_or("").to_string();
                    let others: Vec<usize> = lay.fields.iter().filter(|g| g.kind == FieldKind::Radio && p.dom.attr(g.node, "name").unwrap_or("") == name).map(|g| g.node).collect();
                    for o in others { t.checked.insert(o, o == node); }
                }
                FieldKind::Select => {
                    // naechste Option waehlen
                    let opts: Vec<usize> = p.dom.nodes[node].children.iter().copied().filter(|&c| p.dom.tag(c) == "option").collect();
                    if !opts.is_empty() {
                        let cur = field_value_raw(&p.dom, &t.values, node);
                        let idx = opts.iter().position(|&o| option_value(&p.dom, o) == cur).map(|i| (i + 1) % opts.len()).unwrap_or(0);
                        t.values.insert(node, option_value(&p.dom, opts[idx]));
                        p_dirty(t);
                    }
                }
                _ => { t.focus = Some(node); self.addr_focus = false; }
            }
            return;
        }
        t.focus = None;
        if let Some(l) = lay.links.iter().rev().find(|l| px >= l.x && px < l.x + l.w && py >= l.y && py < l.y + l.h) {
            let href = l.href.to_string();
            if href.starts_with("http://") || href.starts_with("https://") || href.starts_with("rost://") {
                self.navigate(&href, None, true);
            } else {
                sys.toast("Diese Art Link wird nicht unterstützt");
            }
        }
    }

    fn scroll_by(&mut self, d: i32) {
        let t = self.tab();
        t.scroll = (t.scroll + d).max(0);
    }
}

fn p_dirty(t: &mut Tab) {
    if let Some(p) = &mut t.page { p.dirty = true; p.layout = None; }
}

fn option_value(dom: &Dom, o: usize) -> String {
    dom.attr(o, "value").map(|s| s.to_string()).unwrap_or_else(|| html::collapse(&dom.text_of(o)))
}

/// Wert eines Felds fuer die Anzeige (bei Knoepfen die Beschriftung)
fn field_value(dom: &Dom, values: &BTreeMap<usize, String>, n: usize) -> String {
    let tag = dom.tag(n);
    let ty = dom.attr(n, "type").unwrap_or("").to_ascii_lowercase();
    if tag == "button" { return html::collapse(&dom.text_of(n)); }
    if tag == "input" && (ty == "submit" || ty == "button" || ty == "reset" || ty == "image") {
        return dom.attr(n, "value").map(|s| s.to_string()).unwrap_or_else(|| String::from(if ty == "reset" { "Zurücksetzen" } else { "Senden" }));
    }
    if tag == "select" {
        let v = field_value_raw(dom, values, n);
        let opts: Vec<usize> = dom.nodes[n].children.iter().copied().filter(|&c| dom.tag(c) == "option").collect();
        return opts.iter().find(|&&o| option_value(dom, o) == v).map(|&o| html::collapse(&dom.text_of(o))).unwrap_or(v);
    }
    field_value_raw(dom, values, n)
}

/// Gespeicherter oder voreingestellter Wert eines Felds
fn field_value_raw(dom: &Dom, values: &BTreeMap<usize, String>, n: usize) -> String {
    if let Some(v) = values.get(&n) { return v.clone(); }
    match dom.tag(n) {
        "textarea" => dom.text_of(n),
        "select" => {
            let opts: Vec<usize> = dom.nodes[n].children.iter().copied().filter(|&c| dom.tag(c) == "option").collect();
            opts.iter().find(|&&o| dom.attr(o, "selected").is_some()).or(opts.first()).map(|&o| option_value(dom, o)).unwrap_or_default()
        }
        _ => dom.attr(n, "value").unwrap_or("").to_string(),
    }
}

fn star(s: &mut Screen, cx: i32, cy: i32, c: u32, filled: bool) {
    let pts: [(i32, i32); 10] = [(0, -9), (3, -3), (9, -3), (4, 1), (6, 8), (0, 4), (-6, 8), (-4, 1), (-9, -3), (-3, -3)];
    for i in 0..10 {
        let (a, b) = (pts[i], pts[(i + 1) % 10]);
        s.line(cx + a.0, cy + a.1, cx + b.0, cy + b.1, c);
    }
    if filled { s.circle_a(cx, cy, 4, c, 255); s.rect(cx - 5, cy - 2, 10, 4, c); }
}

impl App for Browser {
    fn kind(&self) -> AppKind { AppKind::Browser }
    fn size(&self) -> (i32, i32) { (self.w, self.h) }
    fn resizable(&self) -> bool { true }
    fn resize(&mut self, w: i32, h: i32) { self.w = w.max(500); self.h = h.max(300); }
    fn title(&self) -> Option<&str> { Some(&self.title_buf) }

    fn draw(&mut self, s: &mut Screen, sys: &mut Sys, mx: i32, my: i32) {
        self.poll(sys);
        self.relayout();
        let t = &self.tabs[self.cur];
        // Fenstertitel: die Titelschrift kennt nur Latin-1
        let clean: String = t.title.chars().take(60).map(|c| match c {
            '–' | '—' | '‒' | '−' => '-',
            '‘' | '’' => '\'',
            '“' | '”' | '„' => '"',
            c if (c as u32) < 256 => c,
            _ => '?',
        }).collect();
        self.title_buf = format!("{} - RostBrowser", clean);
        // Linkziel unter der Maus
        let (cx, cy, cw, ch) = self.content_rect();
        self.hover = None;
        if hit(mx, my, cx, cy, cw, ch) {
            if let Some(p) = &t.page { if let Some(l) = &p.layout {
                let (px, py) = (mx - cx, my - cy + t.scroll);
                if let Some(link) = l.links.iter().rev().find(|l| px >= l.x && px < l.x + l.w && py >= l.y && py < l.y + l.h) { self.hover = Some(link.href.to_string()); }
            } }
        }
        self.draw_page(s);
        self.draw_chrome(s, mx, my);
    }

    fn event(&mut self, ev: Ev, sys: &mut Sys) {
        let (cx, cy, cw, ch) = self.content_rect();
        if let Ev::Scroll(d, _, _) = ev { self.scroll_by(d * 72); return; }
        match ev {
            Ev::Down(x, y) => {
                // Tabs
                if y < TABS_H {
                    let n = self.tabs.len() as i32;
                    let tw = ((self.w - 60) / n.max(1)).clamp(80, 240);
                    for i in 0..self.tabs.len() {
                        let tx = 8 + i as i32 * (tw + 4);
                        if hit(x, y, tx, 4, tw, TABS_H - 4) {
                            if hit(x, y, tx + tw - 22, 10, 16, 16) { self.close_tab(i); }
                            else { self.cur = i; self.addr = self.tabs[i].url.clone(); self.addr_focus = false; }
                            return;
                        }
                    }
                    let px = 8 + n * (tw + 4);
                    if hit(x, y, px, 6, 26, 24) { self.new_tab(START); self.addr.clear(); self.addr_focus = true; }
                    return;
                }
                // Werkzeugleiste
                if y < TABS_H + BAR_H {
                    let by = TABS_H + 6;
                    self.addr_focus = false;
                    if hit(x, y, 8, by, 32, 32) { self.back(); }
                    else if hit(x, y, 44, by, 32, 32) { self.forward(); }
                    else if hit(x, y, 80, by, 32, 32) {
                        if let Some(j) = self.tabs[self.cur].job.take() { loader::cancel(&[j]); } else { self.reload(); }
                    }
                    else if hit(x, y, 116, by, 32, 32) { self.navigate(START, None, true); }
                    else if hit(x, y, 160, by, self.w - 160 - 150, 32) {
                        self.addr_focus = true;
                        self.addr.clear(); // Tippen ersetzt die Adresse
                    }
                    else {
                        let rx = self.w - 142;
                        if hit(x, y, rx, by, 32, 32) { self.toggle_mark(sys); }
                        else if hit(x, y, rx + 38, by, 30, 32) { self.zoom = (self.zoom - 0.1).max(0.5); }
                        else if hit(x, y, rx + 72, by, 30, 32) { self.zoom = (self.zoom + 0.1).min(3.0); }
                    }
                    return;
                }
                // Lesezeichenleiste
                if !self.marks.is_empty() && y < TABS_H + BAR_H + MARKS_H {
                    let mut bx = 10;
                    for (u, title) in self.marks.clone() {
                        let tw = font::width(&title, 13, false) + 20;
                        if hit(x, y, bx, TABS_H + BAR_H + 4, tw, MARKS_H - 8) { self.addr_focus = false; self.navigate(&u, None, true); return; }
                        bx += tw + 6;
                    }
                    return;
                }
                self.addr_focus = false;
                // Bildlaufleiste
                if hit(x, y, cx + cw, cy, 12, ch) {
                    let sc = self.tabs[self.cur].scroll;
                    self.scroll_drag = Some((y, sc));
                    return;
                }
                if hit(x, y, cx, cy, cw, ch) { self.click_content(x, y, sys); }
            }
            Ev::Drag(_, y) => {
                if let Some((y0, s0)) = self.scroll_drag {
                    let total = self.tabs[self.cur].page.as_ref().and_then(|p| p.layout.as_ref()).map_or(ch, |l| l.height);
                    let d = ((y - y0) as i64 * total as i64 / ch.max(1) as i64) as i32;
                    self.tab().scroll = (s0 + d).max(0);
                }
            }
            Ev::Up => self.scroll_drag = None,
            Ev::Char(c) => {
                if self.addr_focus {
                    if self.addr.chars().count() < 2000 { self.addr.push(c); }
                } else if let Some(n) = self.tabs[self.cur].focus {
                    let t = self.tab();
                    let mut v = t.page.as_ref().map(|p| field_value_raw(&p.dom, &t.values, n)).unwrap_or_default();
                    v.push(c);
                    t.values.insert(n, v);
                } else if c == ' ' {
                    self.scroll_by(ch - 60);
                }
            }
            Ev::Key(k) => {
                let focus = self.tabs[self.cur].focus;
                match k {
                    input::ENTER if self.addr_focus => {
                        self.addr_focus = false;
                        let u = Self::to_url(&self.addr.clone());
                        self.navigate(&u, None, true);
                    }
                    input::ENTER if focus.is_some() => {
                        let n = focus.unwrap();
                        let is_area = self.tabs[self.cur].page.as_ref().map_or(false, |p| p.dom.tag(n) == "textarea");
                        if is_area {
                            let t = self.tab();
                            let mut v = t.page.as_ref().map(|p| field_value_raw(&p.dom, &t.values, n)).unwrap_or_default();
                            v.push('\n');
                            t.values.insert(n, v);
                        } else { self.tab().focus = None; self.submit(n); }
                    }
                    input::BACKSPACE if self.addr_focus => { self.addr.pop(); }
                    input::BACKSPACE if focus.is_some() => {
                        let n = focus.unwrap();
                        let t = self.tab();
                        let mut v = t.page.as_ref().map(|p| field_value_raw(&p.dom, &t.values, n)).unwrap_or_default();
                        v.pop();
                        t.values.insert(n, v);
                    }
                    input::BACKSPACE => self.back(),
                    input::ESC => { self.addr_focus = false; self.tab().focus = None; self.addr = self.tabs[self.cur].url.clone(); }
                    input::F5 => self.reload(),
                    input::UP if !self.addr_focus => self.scroll_by(-50),
                    input::DOWN if !self.addr_focus => self.scroll_by(50),
                    input::PGUP => self.scroll_by(-(ch - 60)),
                    input::PGDN => self.scroll_by(ch - 60),
                    input::HOME if !self.addr_focus && focus.is_none() => self.tab().scroll = 0,
                    input::END if !self.addr_focus && focus.is_none() => self.tab().scroll = i32::MAX / 2,
                    _ => {}
                }
            }
            _ => {}
        }
    }
}

impl Drop for Browser {
    fn drop(&mut self) {
        let mut jobs = Vec::new();
        for t in &self.tabs { jobs.extend(t.image_jobs()); if let Some(j) = t.job { jobs.push(j); } }
        loader::cancel(&jobs);
    }
}

#[allow(dead_code)]
fn _unused(_: Rc<str>) {}
