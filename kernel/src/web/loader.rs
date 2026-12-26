//! Laden im Hintergrund: Seiten, Stylesheets und Bilder werden von eigenen
//! Kernel-Tasks geholt, damit die Oberflaeche fluessig bleibt.

extern crate alloc;

use super::html::{self, Dom};
use crate::http;
use alloc::collections::VecDeque;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

pub struct Image {
    pub w: i32,
    pub h: i32,
    pub px: Vec<u32>, // 0xAARRGGBB
}

pub enum Content {
    Html,
    Image(Image),
    Text,
    Saved(String),
}

pub struct Page {
    pub url: String,
    pub status: u16,
    pub secure: bool,
    pub dom: Dom,
    pub css: Vec<String>,
    pub content: Content,
}

pub enum Done {
    Page(Result<Page, String>),
    Image(String, Result<Image, String>),
}

struct Job {
    id: u64,
    url: String,
    post: Option<Vec<u8>>,
    image: bool,
}

static LOCK: AtomicBool = AtomicBool::new(false);
static mut JOBS: VecDeque<Job> = VecDeque::new();
static mut DONE: Vec<(u64, Done)> = Vec::new();
static NEXT: AtomicU64 = AtomicU64::new(1);
static STARTED: AtomicBool = AtomicBool::new(false);
static mut CANCELLED: Vec<u64> = Vec::new();

fn with<R>(f: impl FnOnce(&mut VecDeque<Job>, &mut Vec<(u64, Done)>, &mut Vec<u64>) -> R) -> R {
    while LOCK.compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed).is_err() { crate::sched::yield_now(); }
    let r = unsafe { f(&mut *core::ptr::addr_of_mut!(JOBS), &mut *core::ptr::addr_of_mut!(DONE), &mut *core::ptr::addr_of_mut!(CANCELLED)) };
    LOCK.store(false, Ordering::Release);
    r
}

fn start_workers() {
    if STARTED.swap(true, Ordering::AcqRel) { return; }
    for name in ["browser-laden-1", "browser-laden-2", "browser-laden-3"] {
        crate::sched::spawn_ex(name, worker, false, crate::sched::PRIO_NORMAL);
    }
}

/// Seite laden (vorne in die Warteschlange). Liefert die Auftragsnummer.
pub fn load_page(url: &str, post: Option<Vec<u8>>) -> u64 {
    start_workers();
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    with(|q, _, _| q.push_front(Job { id, url: url.to_string(), post, image: false }));
    id
}

pub fn load_image(url: &str) -> u64 {
    start_workers();
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    with(|q, _, _| q.push_back(Job { id, url: url.to_string(), post: None, image: true }));
    id
}

/// Auftraege verwerfen (z. B. Tab geschlossen oder neue Seite)
pub fn cancel(ids: &[u64]) {
    with(|q, d, c| {
        q.retain(|j| !ids.contains(&j.id));
        d.retain(|(id, _)| !ids.contains(id));
        c.extend_from_slice(ids);
        if c.len() > 1000 { c.drain(..500); }
    });
}

/// Fertige Auftraege abholen
pub fn take(ids: &[u64]) -> Vec<(u64, Done)> {
    with(|_, d, _| {
        let mut out = Vec::new();
        let mut i = 0;
        while i < d.len() {
            if ids.contains(&d[i].0) { out.push(d.swap_remove(i)); } else { i += 1; }
        }
        out
    })
}

fn worker() {
    loop {
        let job = with(|q, _, _| q.pop_front());
        let Some(job) = job else { crate::sched::sleep_ms(5); continue; };
        let done = if job.image {
            Done::Image(job.url.clone(), http::fetch(&job.url).and_then(|r| {
                if r.status >= 400 { return Err(format!("HTTP {}", r.status)); }
                decode_image(&r.body).ok_or_else(|| String::from("Bildformat nicht unterstützt"))
            }))
        } else {
            Done::Page(page(&job.url, job.post))
        };
        with(|_, d, c| {
            if !c.contains(&job.id) { d.push((job.id, done)); }
        });
    }
}

/// Bytes als Text lesen: UTF-8, sonst Latin-1/Windows-1252
pub fn decode_text(b: &[u8]) -> String {
    match core::str::from_utf8(b) {
        Ok(s) => s.to_string(),
        Err(_) => b.iter().map(|&c| c as char).collect(),
    }
}

fn page(url: &str, post: Option<Vec<u8>>) -> Result<Page, String> {
    let r = match &post {
        Some(body) => http::request("POST", url, Some(("application/x-www-form-urlencoded", body))),
        None => http::fetch(url),
    }?;
    let secure = r.url.starts_with("https://");
    let ct = r.content_type();
    let final_url = r.url.clone();
    if ct.starts_with("image/") {
        let img = decode_image(&r.body).ok_or_else(|| format!("Bildformat {} wird noch nicht unterstützt", ct))?;
        let dom = html::parse(&format!("<html><body style=\"margin:0;background:#1b1e26;text-align:center\"><img src=\"{}\"></body></html>", final_url.replace('"', "%22")));
        return Ok(Page { url: final_url, status: r.status, secure, dom, css: Vec::new(), content: Content::Image(img) });
    }
    let is_html = ct.is_empty() || ct.contains("html") || ct.contains("xml");
    if !is_html && !ct.starts_with("text/") && ct != "application/json" && ct != "application/javascript" {
        // Datei herunterladen
        let name = final_url.split('?').next().unwrap_or("").rsplit('/').next().filter(|n| !n.is_empty()).unwrap_or("download").to_string();
        let _ = crate::fs::mkdir("/downloads");
        let path = format!("/downloads/{}", name);
        crate::fs::write(&path, &r.body).map_err(|e| format!("Speichern fehlgeschlagen: {}", e))?;
        let dom = html::parse(&format!("<html><body><h2>Datei gespeichert</h2><p>{} ({} KB) liegt jetzt unter <b>{}</b>.</p></body></html>", name, r.body.len() / 1024, path));
        return Ok(Page { url: final_url, status: r.status, secure, dom, css: Vec::new(), content: Content::Saved(path) });
    }
    let text = decode_text(&r.body);
    if !is_html {
        let esc = text.replace('&', "&amp;").replace('<', "&lt;");
        let dom = html::parse(&format!("<html><body><pre>{}</pre></body></html>", esc));
        return Ok(Page { url: final_url, status: r.status, secure, dom, css: Vec::new(), content: Content::Text });
    }
    let dom = html::parse(&text);
    // Stylesheets: eingebettete und verlinkte (hoechstens 8)
    let base = http::Url::parse(&final_url);
    let mut css = Vec::new();
    let mut links = 0;
    for n in 0..dom.nodes.len() {
        match dom.tag(n) {
            "style" => css.push(dom.text_of(n)),
            "link" if links < 8 => {
                let rel = dom.attr(n, "rel").unwrap_or("").to_ascii_lowercase();
                let media = dom.attr(n, "media").unwrap_or("all").to_ascii_lowercase();
                if rel.split_whitespace().any(|r| r == "stylesheet") && !media.contains("print") {
                    if let (Some(h), Some(b)) = (dom.attr(n, "href"), base.as_ref()) {
                        if let Some(u) = b.join(h) {
                            links += 1;
                            if let Ok(cr) = http::fetch(&u) {
                                if cr.status < 400 && cr.body.len() < 2 * 1024 * 1024 { css.push(decode_text(&cr.body)); }
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }
    Ok(Page { url: final_url, status: r.status, secure, dom, css, content: Content::Html })
}

// ------------------------------------------------------------------ Bilder

const MAX_DIM: usize = 1600;

pub fn decode_image(data: &[u8]) -> Option<Image> {
    use zune_core::colorspace::ColorSpace;
    use zune_core::options::DecoderOptions;
    let (w, h, rgba): (usize, usize, Vec<u8>) = if data.starts_with(b"\x89PNG") {
        let opts = DecoderOptions::default().png_set_strip_to_8bit(true).png_set_add_alpha_channel(true).set_max_width(8192).set_max_height(8192);
        let mut d = zune_png::PngDecoder::new_with_options(data, opts);
        d.decode_headers().ok()?;
        let (w, h) = d.get_dimensions()?;
        let raw = d.decode_raw().ok()?;
        let ch = raw.len() / (w * h).max(1);
        let rgba = match ch {
            4 => raw,
            3 => raw.chunks(3).flat_map(|p| [p[0], p[1], p[2], 255]).collect(),
            2 => raw.chunks(2).flat_map(|p| [p[0], p[0], p[0], p[1]]).collect(),
            1 => raw.iter().flat_map(|&g| [g, g, g, 255]).collect(),
            _ => return None,
        };
        (w, h, rgba)
    } else if data.starts_with(&[0xFF, 0xD8]) {
        let opts = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::RGBA).set_max_width(8192).set_max_height(8192);
        let mut d = zune_jpeg::JpegDecoder::new_with_options(data, opts);
        d.decode_headers().ok()?;
        let info = d.info()?;
        let (w, h) = (info.width as usize, info.height as usize);
        let px = d.decode().ok()?;
        let ch = px.len() / (w * h).max(1);
        let rgba = if ch == 4 { px } else if ch == 3 { px.chunks(3).flat_map(|p| [p[0], p[1], p[2], 255]).collect() } else { px.iter().flat_map(|&g| [g, g, g, 255]).collect() };
        (w, h, rgba)
    } else {
        return None;
    };
    if w == 0 || h == 0 || rgba.len() < w * h * 4 { return None; }
    // sehr grosse Bilder verkleinern (spart Speicher)
    let scale = ((w.max(h) + MAX_DIM - 1) / MAX_DIM).max(1);
    let (ow, oh) = (w / scale, h / scale);
    let mut px = Vec::with_capacity(ow * oh);
    for y in 0..oh {
        for x in 0..ow {
            let i = ((y * scale) * w + x * scale) * 4;
            px.push((rgba[i + 3] as u32) << 24 | (rgba[i] as u32) << 16 | (rgba[i + 1] as u32) << 8 | rgba[i + 2] as u32);
        }
    }
    Some(Image { w: ow as i32, h: oh as i32, px })
}

/// Bild auf Anzeigegroesse bringen (Flaechenmittel beim Verkleinern)
pub fn scale(img: &Image, dw: i32, dh: i32) -> Vec<u32> {
    let (dw, dh) = (dw.max(1) as usize, dh.max(1) as usize);
    let (sw, sh) = (img.w as usize, img.h as usize);
    let mut out = Vec::with_capacity(dw * dh);
    for y in 0..dh {
        let sy0 = y * sh / dh;
        let sy1 = ((y + 1) * sh / dh).max(sy0 + 1).min(sh);
        for x in 0..dw {
            let sx0 = x * sw / dw;
            let sx1 = ((x + 1) * sw / dw).max(sx0 + 1).min(sw);
            let (mut a, mut r, mut g, mut b, mut n) = (0u32, 0u32, 0u32, 0u32, 0u32);
            let step_y = ((sy1 - sy0) / 4).max(1);
            let step_x = ((sx1 - sx0) / 4).max(1);
            let mut yy = sy0;
            while yy < sy1 {
                let mut xx = sx0;
                while xx < sx1 {
                    let p = img.px[yy * sw + xx];
                    a += p >> 24; r += (p >> 16) & 255; g += (p >> 8) & 255; b += p & 255; n += 1;
                    xx += step_x;
                }
                yy += step_y;
            }
            let n = n.max(1);
            out.push((a / n) << 24 | (r / n) << 16 | (g / n) << 8 | b / n);
        }
    }
    out
}
