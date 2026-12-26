//! Dateimanager: Ordner durchsuchen, Dateien ansehen und bearbeiten,
//! neu anlegen, umbenennen, loeschen.

extern crate alloc;

use super::apps::{App, AppKind, Ev};
use super::ui::{self, hit, TEXT, TEXT_DIM};
use super::Sys;
use crate::gfx::{Font, Screen};
use crate::idt::ticks;
use crate::{fs, input, sfmt};
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

const W: i32 = 640;
const H: i32 = 430;
const ROW: i32 = 26;
const LIST_Y: i32 = 76;
const ROWS: usize = 11;
const MAX_EDIT: usize = 32 * 1024;

#[derive(Clone, Copy, PartialEq)]
enum Ask {
    NewDir,
    NewFile,
    Rename,
}

enum Mode {
    List,
    Prompt(Ask, String),
    View { path: String, lines: Vec<String>, text: String, editable: bool, dirty: bool, scroll: usize, note: &'static str },
}

pub struct Files {
    cwd: String,
    entries: Vec<fs::DirEntry>,
    sel: Option<usize>,
    scroll: usize,
    mode: Mode,
    last_click: (usize, u64),
    confirm_delete: bool,
    error: Option<String>,
}

fn human(n: u64) -> String {
    if n < 1024 { format!("{} B", n) }
    else if n < 1024 * 1024 { format!("{}.{} KiB", n / 1024, (n % 1024) * 10 / 1024) }
    else { format!("{}.{} MiB", n >> 20, ((n >> 10) % 1024) * 10 / 1024) }
}

fn join(dir: &str, name: &str) -> String {
    if dir == "/" { format!("/{}", name) } else { format!("{}/{}", dir, name) }
}

fn valid_name(n: &str) -> bool {
    !n.is_empty() && n != "." && n != ".." && !n.contains('/') && n.chars().count() <= 60
}

fn folder_icon(s: &mut Screen, x: i32, y: i32, acc: u32) {
    s.round_rect_a(x, y + 2, 9, 5, 2, acc, 200);
    s.round_rect_a(x, y + 4, 18, 12, 3, acc, 150);
    s.round_outline(x, y + 4, 18, 12, 3, acc, 255);
}

fn file_icon(s: &mut Screen, x: i32, y: i32, c: u32) {
    s.round_rect_a(x + 2, y, 14, 18, 2, c, 60);
    s.round_outline(x + 2, y, 14, 18, 2, c, 220);
    for i in 0..3 { s.rect_a(x + 5, y + 5 + i * 4, 8, 1, c, 200); }
}

/// Text in Zeilen umbrechen, die in `cols` Zeichen passen
fn wrap(text: &str, cols: usize) -> Vec<String> {
    let mut out = Vec::new();
    for line in text.split('\n') {
        let chars: Vec<char> = line.chars().collect();
        if chars.is_empty() { out.push(String::new()); continue; }
        for chunk in chars.chunks(cols.max(1)) {
            out.push(chunk.iter().collect());
        }
    }
    out
}

fn hexdump(data: &[u8]) -> Vec<String> {
    let mut out = Vec::new();
    for (i, chunk) in data.chunks(16).take(256).enumerate() {
        let mut l = format!("{:06X}  ", i * 16);
        for b in chunk { l.push_str(&format!("{:02X} ", b)); }
        for _ in chunk.len()..16 { l.push_str("   "); }
        l.push(' ');
        for &b in chunk { l.push(if (0x20..0x7F).contains(&b) { b as char } else { '.' }); }
        out.push(l);
    }
    if data.len() > 4096 { out.push(format!("... ({} weitere Bytes)", data.len() - 4096)); }
    out
}

impl Files {
    pub fn new() -> Self {
        let mut f = Files {
            cwd: String::from("/"),
            entries: Vec::new(),
            sel: None,
            scroll: 0,
            mode: Mode::List,
            last_click: (usize::MAX, 0),
            confirm_delete: false,
            error: None,
        };
        f.refresh();
        f
    }

    fn refresh(&mut self) {
        match fs::list(&self.cwd) {
            Ok(e) => { self.entries = e; self.error = None; }
            Err(e) => {
                self.entries.clear();
                self.error = Some(String::from(if fs::mounted() { e } else { "Kein Laufwerk eingehängt" }));
            }
        }
        if let Some(s) = self.sel { if s >= self.entries.len() { self.sel = None; } }
        self.scroll = self.scroll.min(self.entries.len().saturating_sub(ROWS));
        self.confirm_delete = false;
    }

    fn go(&mut self, dir: String) {
        self.cwd = dir;
        self.sel = None;
        self.scroll = 0;
        self.refresh();
    }

    fn up(&mut self) {
        if self.cwd == "/" { return; }
        let p = match self.cwd.rfind('/') { Some(0) | None => String::from("/"), Some(i) => String::from(&self.cwd[..i]) };
        let old = String::from(self.cwd.rsplit('/').next().unwrap_or(""));
        self.go(p);
        // den Ordner, aus dem man kommt, markieren
        if let Some(i) = self.entries.iter().position(|e| e.name == old) { self.select(i); }
    }

    fn select(&mut self, i: usize) {
        self.sel = Some(i);
        self.confirm_delete = false;
        if i < self.scroll { self.scroll = i; }
        if i >= self.scroll + ROWS { self.scroll = i + 1 - ROWS; }
    }

    fn open_selected(&mut self, sys: &mut Sys) {
        let Some(i) = self.sel else { return };
        let Some(e) = self.entries.get(i) else { return };
        let path = join(&self.cwd, &e.name);
        if e.dir { self.go(path); return; }
        if e.name.ends_with(".rnode") {
            // in /programme liegen fertige Apps: starten; sonst im Editor oeffnen
            sys.action = Some(if path.starts_with("/programme/") { super::Action::PlayNodes(path) } else { super::Action::OpenNodes(path) });
            return;
        }
        // Bilder: mit dem Bildbetrachter (Linux-Programm weston-image) oeffnen
        let lower = e.name.to_lowercase();
        if (lower.ends_with(".png") || lower.ends_with(".jpg") || lower.ends_with(".jpeg")) && fs::exists("/bin/weston-image") {
            sys.action = Some(super::Action::Run(alloc::string::String::from("/bin/weston-image"), alloc::vec![path]));
            return;
        }
        if e.name.ends_with(".rapp") {
            match crate::proc::start_file(&path, false) {
                Ok(_) => sys.toast(format!("'{}' gestartet", e.name)),
                Err(err) => sys.toast(format!("Start fehlgeschlagen: {}", err)),
            }
            return;
        }
        match fs::read(&path) {
            Ok(data) => {
                let cols = ((W - 48) / Screen::twidth("M", Font::Small).max(1)) as usize;
                let system = path == super::persist::PATH;
                match core::str::from_utf8(&data) {
                    Ok(t) => {
                        let editable = !system && data.len() <= MAX_EDIT;
                        let note = if system { "Wird vom Desktop automatisch geschrieben" }
                            else if !editable { "Zu groß zum Bearbeiten (nur ansehen)" }
                            else { "Tippen zum Bearbeiten" };
                        self.mode = Mode::View { path, lines: wrap(t, cols), text: String::from(t), editable, dirty: false, scroll: 0, note };
                    }
                    Err(_) => {
                        self.mode = Mode::View { path, lines: hexdump(&data), text: String::new(), editable: false, dirty: false, scroll: 0, note: "Binärdatei (Hex-Ansicht)" };
                    }
                }
            }
            Err(e) => sys.toast(format!("Öffnen fehlgeschlagen: {}", e)),
        }
    }

    fn confirm_prompt(&mut self, sys: &mut Sys) {
        let Mode::Prompt(ask, name) = core::mem::replace(&mut self.mode, Mode::List) else { return };
        let name = String::from(name.trim());
        if !valid_name(&name) {
            sys.toast("Ungültiger Name");
            self.mode = Mode::Prompt(ask, name);
            return;
        }
        let path = join(&self.cwd, &name);
        let r = match ask {
            Ask::NewDir => fs::mkdir(&path),
            Ask::NewFile => if fs::exists(&path) { Err("Existiert bereits") } else { fs::write(&path, b"") },
            Ask::Rename => match self.sel.and_then(|i| self.entries.get(i)) {
                Some(e) => fs::rename(&join(&self.cwd, &e.name), &path),
                None => Err("Nichts ausgewählt"),
            },
        };
        match r {
            Ok(()) => {
                self.refresh();
                if let Some(i) = self.entries.iter().position(|e| e.name == name) { self.select(i); }
                if ask == Ask::NewFile { self.open_selected(sys); }
            }
            Err(e) => { sys.toast(format!("Fehler: {}", e)); self.mode = Mode::Prompt(ask, name); }
        }
    }

    fn delete_selected(&mut self, sys: &mut Sys) {
        let Some(e) = self.sel.and_then(|i| self.entries.get(i)) else { return };
        if !self.confirm_delete { self.confirm_delete = true; return; }
        let path = join(&self.cwd, &e.name);
        match fs::delete(&path) {
            Ok(()) => { sys.toast(format!("'{}' gelöscht", e.name)); self.refresh(); }
            Err(err) => { sys.toast(format!("Löschen fehlgeschlagen: {}", err)); self.confirm_delete = false; }
        }
    }

    fn save_view(&mut self, sys: &mut Sys) {
        if let Mode::View { path, text, dirty, .. } = &mut self.mode {
            match fs::write(path, text.as_bytes()) {
                Ok(()) => { *dirty = false; sys.toast("Gespeichert"); }
                Err(e) => sys.toast(format!("Speichern fehlgeschlagen: {}", e)),
            }
        }
    }

    fn close_view(&mut self) {
        self.mode = Mode::List;
        let sel = self.sel;
        self.refresh();
        if let Some(i) = sel { if i < self.entries.len() { self.select(i); } }
    }

    // ------------------------------------------------------------ Zeichnen

    fn draw_list(&mut self, s: &mut Screen, sys: &mut Sys, mx: i32, my: i32) {
        let acc = sys.accent;
        ui::button(s, 12, 10, 64, 30, "Hoch", acc, hit(mx, my, 12, 10, 64, 30), false);
        // Pfad (von links kuerzen, falls zu lang)
        let mut path = self.cwd.clone();
        let max = 300;
        if Screen::twidth(&path, Font::Normal) > max {
            while Screen::twidth(&path, Font::Normal) > max - 20 && path.len() > 1 { path.remove(0); }
            path.insert(0, '…');
        }
        s.round_rect_a(86, 10, 316, 30, 8, 0xFFFFFF, 14);
        s.ttext(96, 15, &path, Font::Normal, TEXT);
        ui::button(s, 410, 10, 108, 30, "Neuer Ordner", acc, hit(mx, my, 410, 10, 108, 30), false);
        ui::button(s, 524, 10, 104, 30, "Neue Datei", acc, hit(mx, my, 524, 10, 104, 30), false);

        // Kopfzeile
        s.ttext(46, 52, "Name", Font::Small, TEXT_DIM);
        s.ttext(360, 52, "Größe", Font::Small, TEXT_DIM);
        s.ttext(468, 52, "Geändert", Font::Small, TEXT_DIM);
        s.rect_a(12, 70, W - 24, 1, 0xFFFFFF, 30);

        if let Some(e) = &self.error {
            s.ttext_center(0, LIST_Y + 60, W, e, Font::Normal, TEXT_DIM);
        } else if self.entries.is_empty() {
            s.ttext_center(0, LIST_Y + 60, W, "Dieser Ordner ist leer", Font::Normal, TEXT_DIM);
        }
        for (row, i) in (self.scroll..self.entries.len()).take(ROWS).enumerate() {
            let e = &self.entries[i];
            let y = LIST_Y + row as i32 * ROW;
            let selected = self.sel == Some(i);
            let hov = hit(mx, my, 12, y, W - 44, ROW - 2);
            if selected { s.round_rect_a(12, y, W - 44, ROW - 2, 6, acc, 60); }
            else if hov { s.round_rect_a(12, y, W - 44, ROW - 2, 6, 0xFFFFFF, 14); }
            if e.dir { folder_icon(s, 20, y + 3, acc); } else { file_icon(s, 20, y + 3, TEXT_DIM); }
            let mut name = e.name.clone();
            while Screen::twidth(&name, Font::Small) > 290 { name.pop(); }
            s.ttext(46, y + 4, &name, Font::Small, if e.dir { TEXT } else { TEXT });
            if !e.dir {
                let sz = human(e.size);
                s.ttext(360, y + 4, &sz, Font::Small, TEXT_DIM);
                if e.compressed { s.ttext(360 + Screen::twidth(&sz, Font::Small) + 6, y + 4, "LZ4", Font::Small, acc); }
            }
            s.ttext(468, y + 4, &fs::stamp_str(e.mtime), Font::Small, TEXT_DIM);
        }
        // Rollbalken
        let n = self.entries.len();
        if n > ROWS {
            let track = ROWS as i32 * ROW;
            let bh = (track * ROWS as i32 / n as i32).max(20);
            let by = LIST_Y + (track - bh) * self.scroll as i32 / (n - ROWS) as i32;
            s.round_rect_a(W - 24, LIST_Y, 8, track, 4, 0xFFFFFF, 16);
            s.round_rect_a(W - 24, by, 8, bh, 4, acc, 180);
        }

        // Fusszeile
        let fy = H - 50;
        s.rect_a(12, fy - 8, W - 24, 1, 0xFFFFFF, 30);
        if let Mode::Prompt(ask, text) = &self.mode {
            let label = match ask { Ask::NewDir => "Ordnername:", Ask::NewFile => "Dateiname:", Ask::Rename => "Neuer Name:" };
            s.ttext(16, fy + 7, label, Font::Small, TEXT_DIM);
            s.round_rect_a(110, fy, 330, 32, 8, 0xFFFFFF, 20);
            s.round_outline(110, fy, 330, 32, 8, acc, 200);
            let mut t = text.clone();
            while Screen::twidth(&t, Font::Small) > 300 { t.remove(0); }
            s.ttext(120, fy + 7, &t, Font::Small, TEXT);
            if (ticks() / 500) % 2 == 0 {
                s.rect(122 + Screen::twidth(&t, Font::Small), fy + 7, 2, 18, acc);
            }
            ui::button(s, 450, fy, 84, 32, "OK", acc, hit(mx, my, 450, fy, 84, 32), true);
            ui::button(s, 540, fy, 88, 32, "Abbrechen", acc, hit(mx, my, 540, fy, 88, 32), false);
            return;
        }
        let info = match self.sel.and_then(|i| self.entries.get(i)) {
            Some(e) if e.dir => sfmt!("Ordner '{}'", e.name),
            Some(e) if e.compressed && e.size > 0 => sfmt!("{} · auf Disk {} ({}%)", human(e.size), human(e.stored), e.stored * 100 / e.size.max(1)),
            Some(e) => sfmt!("{}", human(e.size)),
            None => sfmt!("{} Einträge", self.entries.len()),
        };
        s.ttext(16, fy + 7, info.as_str(), Font::Small, TEXT_DIM);
        let has = self.sel.is_some();
        let c = if has { acc } else { TEXT_DIM };
        ui::button(s, 300, fy, 90, 32, "Öffnen", c, has && hit(mx, my, 300, fy, 90, 32), false);
        ui::button(s, 396, fy, 112, 32, "Umbenennen", c, has && hit(mx, my, 396, fy, 112, 32), false);
        let del = if self.confirm_delete { "Wirklich?" } else { "Löschen" };
        let dc = if self.confirm_delete { 0xFF4D6D } else { c };
        ui::button(s, 514, fy, 114, 32, del, dc, has && hit(mx, my, 514, fy, 114, 32), self.confirm_delete);
    }

    fn draw_view(&mut self, s: &mut Screen, sys: &mut Sys, mx: i32, my: i32) {
        let acc = sys.accent;
        let Mode::View { path, lines, editable, dirty, scroll, note, .. } = &self.mode else { return };
        ui::button(s, 12, 10, 84, 30, "Zurück", acc, hit(mx, my, 12, 10, 84, 30), false);
        let mut title = path.clone();
        if *dirty { title.push_str("  •"); }
        while Screen::twidth(&title, Font::Normal) > 400 { title.remove(0); }
        s.ttext(108, 15, &title, Font::Normal, TEXT);
        if *editable {
            ui::button(s, 528, 10, 100, 30, "Speichern", acc, hit(mx, my, 528, 10, 100, 30), *dirty);
        }
        s.round_rect_a(12, 50, W - 24, H - 100, 8, 0x000000, 90);
        let lh = 18;
        let vis = ((H - 112) / lh) as usize;
        for (r, l) in lines.iter().skip(*scroll).take(vis).enumerate() {
            s.ttext(22, 56 + r as i32 * lh, l, Font::Small, TEXT);
        }
        // Schreibmarke am Textende
        if *editable && (ticks() / 500) % 2 == 0 {
            let last = lines.len().saturating_sub(1);
            if last >= *scroll && last < *scroll + vis {
                let lw = Screen::twidth(lines.last().map(|x| x.as_str()).unwrap_or(""), Font::Small);
                s.rect(23 + lw, 57 + (last - *scroll) as i32 * lh, 2, 16, acc);
            }
        }
        let status = sfmt!("{}  ·  Zeile {}-{} von {}  ·  Pfeiltasten scrollen", note, scroll + 1, (scroll + vis).min(lines.len()), lines.len());
        s.ttext(16, H - 40, status.as_str(), Font::Small, TEXT_DIM);
    }

    fn rewrap(&mut self) {
        let cols = ((W - 48) / Screen::twidth("M", Font::Small).max(1)) as usize;
        if let Mode::View { lines, text, scroll, .. } = &mut self.mode {
            *lines = wrap(text, cols);
            let vis = ((H - 112) / 18) as usize;
            *scroll = lines.len().saturating_sub(vis);
        }
    }
}

impl App for Files {
    fn kind(&self) -> AppKind { AppKind::Files }
    fn size(&self) -> (i32, i32) { (W, H) }

    fn draw(&mut self, s: &mut Screen, sys: &mut Sys, mx: i32, my: i32) {
        if matches!(self.mode, Mode::View { .. }) { self.draw_view(s, sys, mx, my); }
        else { self.draw_list(s, sys, mx, my); }
    }

    fn event(&mut self, ev: Ev, sys: &mut Sys) {
        // ---- Datei-Ansicht / Editor
        if let Mode::View { editable, text, dirty, scroll, lines, .. } = &mut self.mode {
            let vis = ((H - 112) / 18) as usize;
            let maxs = lines.len().saturating_sub(vis);
            let mut changed = false;
            match ev {
                Ev::Scroll(d, _, _) => { *scroll = (*scroll as i32 + d * 3).clamp(0, maxs as i32) as usize; }
                Ev::Down(mx, my) => {
                    if hit(mx, my, 12, 10, 84, 30) { self.close_view(); return; }
                    if *editable && hit(mx, my, 528, 10, 100, 30) { self.save_view(sys); return; }
                }
                Ev::Key(input::ESC) => { self.close_view(); return; }
                Ev::Key(input::UP) => *scroll = scroll.saturating_sub(1),
                Ev::Key(input::DOWN) => *scroll = (*scroll + 1).min(maxs),
                Ev::Key(input::LEFT) => *scroll = scroll.saturating_sub(vis),
                Ev::Key(input::RIGHT) => *scroll = (*scroll + vis).min(maxs),
                Ev::Key(input::BACKSPACE) if *editable => { text.pop(); *dirty = true; changed = true; }
                Ev::Key(input::ENTER) if *editable && text.len() < MAX_EDIT => { text.push('\n'); *dirty = true; changed = true; }
                Ev::Char(c) if *editable && text.len() < MAX_EDIT => { text.push(c); *dirty = true; changed = true; }
                _ => {}
            }
            if changed { self.rewrap(); }
            return;
        }

        // ---- Namenseingabe
        if let Mode::Prompt(_, text) = &mut self.mode {
            match ev {
                Ev::Char(c) => { if text.chars().count() < 60 && c != '/' { text.push(c); } }
                Ev::Key(input::BACKSPACE) => { text.pop(); }
                Ev::Key(input::ENTER) => self.confirm_prompt(sys),
                Ev::Key(input::ESC) => self.mode = Mode::List,
                Ev::Down(mx, my) => {
                    let fy = H - 50;
                    if hit(mx, my, 450, fy, 84, 32) { self.confirm_prompt(sys); }
                    else if hit(mx, my, 540, fy, 88, 32) { self.mode = Mode::List; }
                }
                _ => {}
            }
            return;
        }

        // ---- Liste
        let n = self.entries.len();
        if let Ev::Scroll(d, _, _) = ev {
            let maxs = n.saturating_sub(ROWS) as i32;
            self.scroll = (self.scroll as i32 + d * 3).clamp(0, maxs) as usize;
            return;
        }
        match ev {
            Ev::Down(mx, my) => {
                let fy = H - 50;
                if hit(mx, my, 12, 10, 64, 30) { self.up(); return; }
                if hit(mx, my, 410, 10, 108, 30) { self.mode = Mode::Prompt(Ask::NewDir, String::new()); return; }
                if hit(mx, my, 524, 10, 104, 30) { self.mode = Mode::Prompt(Ask::NewFile, String::new()); return; }
                if self.sel.is_some() {
                    if hit(mx, my, 300, fy, 90, 32) { self.open_selected(sys); return; }
                    if hit(mx, my, 396, fy, 112, 32) {
                        let name = self.entries[self.sel.unwrap()].name.clone();
                        self.mode = Mode::Prompt(Ask::Rename, name);
                        return;
                    }
                    if hit(mx, my, 514, fy, 114, 32) { self.delete_selected(sys); return; }
                }
                // Rollbalken anklicken
                if n > ROWS && hit(mx, my, W - 30, LIST_Y, 20, ROWS as i32 * ROW) {
                    let rel = (my - LIST_Y).clamp(0, ROWS as i32 * ROW) as usize;
                    self.scroll = rel * (n - ROWS) / (ROWS * ROW as usize);
                    return;
                }
                if my >= LIST_Y && my < LIST_Y + ROWS as i32 * ROW && mx < W - 32 {
                    let i = self.scroll + ((my - LIST_Y) / ROW) as usize;
                    if i < n {
                        let now = if sys.press_time != 0 { sys.press_time } else { ticks() };
                        let double = self.last_click.0 == i && now.saturating_sub(self.last_click.1) < 500;
                        self.select(i);
                        self.last_click = (i, now);
                        if double { self.last_click = (usize::MAX, 0); self.open_selected(sys); }
                    } else {
                        self.sel = None;
                        self.confirm_delete = false;
                    }
                }
            }
            Ev::Key(input::UP) => { if n > 0 { self.select(self.sel.map_or(0, |s| s.saturating_sub(1))); } }
            Ev::Key(input::DOWN) => { if n > 0 { self.select(self.sel.map_or(0, |s| (s + 1).min(n - 1))); } }
            Ev::Key(input::ENTER) => self.open_selected(sys),
            Ev::Key(input::BACKSPACE) => self.up(),
            _ => {}
        }
    }
}
