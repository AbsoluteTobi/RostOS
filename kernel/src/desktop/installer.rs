//! Installationsfenster: RostOS auf eine SATA- oder NVMe-Platte schreiben.

extern crate alloc;

use super::apps::{App, AppKind, Ev};
use super::Action;
use super::ui::{self, hit, TEXT, TEXT_DIM};
use super::Sys;
use crate::blk::{self, Content};
use crate::gfx::{Font, Screen};
use crate::install;
use crate::sfmt;
use alloc::vec::Vec;
use core::sync::atomic::Ordering;

const W: i32 = 600;
const H: i32 = 440;
const RED: u32 = 0xFF4D6D;
const GREEN: u32 = 0x3DFF9A;

#[derive(PartialEq)]
enum Step {
    Choose,
    Confirm,
    Running,
    Done,
}

pub struct Installer {
    disks: Vec<(blk::Info, Content)>,
    sel: Option<usize>,
    understood: bool,
    step: Step,
}

impl Installer {
    pub fn new() -> Self {
        let disks = (0..blk::count()).filter_map(|i| Some((blk::info(i)?, blk::content(i)))).collect();
        let step = if install::RUNNING.load(Ordering::Relaxed) { Step::Running } else { Step::Choose };
        Installer { disks, sel: None, understood: false, step }
    }

    fn selected_ok(&self) -> bool {
        match self.sel.and_then(|i| self.disks.get(i)) {
            Some((info, c)) => info.kind != "RAM" && info.sectors >= install::MIN_SECTORS && (*c == Content::Blank || self.understood),
            None => false,
        }
    }

    fn gib(sectors: u64) -> alloc::string::String {
        let mib = sectors / 2048;
        if mib >= 10 * 1024 { alloc::format!("{} GiB", mib / 1024) } else { alloc::format!("{} MiB", mib) }
    }
}

impl App for Installer {
    fn kind(&self) -> AppKind { AppKind::Installer }
    fn size(&self) -> (i32, i32) { (W, H) }

    fn draw(&mut self, s: &mut Screen, sys: &mut Sys, mx: i32, my: i32) {
        let acc = sys.accent;
        if self.step == Step::Running && !install::RUNNING.load(Ordering::Relaxed) && install::result().is_some() {
            self.step = Step::Done;
        }
        match self.step {
            Step::Choose => {
                s.ttext(20, 12, "RostOS auf eine Platte installieren", Font::Normal, TEXT);
                s.ttext(20, 38, "Danach startet der PC RostOS ohne USB-Stick (BIOS und UEFI).", Font::Small, TEXT_DIM);
                if self.disks.is_empty() {
                    s.ttext(20, 90, "Keine SATA- oder NVMe-Platte gefunden.", Font::Normal, RED);
                    s.ttext(20, 118, "Tipp: Im BIOS den SATA-Modus auf \"AHCI\" stellen (nicht RAID/RST).", Font::Small, TEXT_DIM);
                    return;
                }
                let vol = crate::fs::volume();
                for (i, (info, c)) in self.disks.iter().enumerate().take(4) {
                    let y = 66 + i as i32 * 54;
                    let selected = self.sel == Some(i);
                    let hov = hit(mx, my, 16, y, W - 32, 48);
                    s.round_rect_a(16, y, W - 32, 48, 10, if selected { acc } else { 0xFFFFFF }, if selected { 60 } else if hov { 22 } else { 12 });
                    if selected { s.round_outline(16, y, W - 32, 48, 10, acc, 220); }
                    ui::icon(s, ui::Icon::Memory, 24, y + 9, 30, acc, selected);
                    let mut model = info.model.clone();
                    while Screen::twidth(&model, Font::Small) > 300 { model.pop(); }
                    s.ttext(66, y + 6, sfmt!("Platte {}: {} {}", i + 1, info.kind, model).as_str(), Font::Small, TEXT);
                    let (txt, col) = match c {
                        Content::Blank => ("leer", GREEN),
                        Content::RostOS => ("RostOS installiert (wird überschrieben)", 0xFFC24D),
                        other => (blk::content_name(*other), RED),
                    };
                    let active = if vol.map_or(false, |v| v.disk == i) { "  · gerade in Benutzung" } else { "" };
                    s.ttext(66, y + 26, sfmt!("{} · {}{}", Self::gib(info.sectors), txt, active).as_str(), Font::Small, col);
                }
                let by = H - 132;
                if let Some((info, c)) = self.sel.and_then(|i| self.disks.get(i)) {
                    if info.sectors < install::MIN_SECTORS {
                        s.ttext(20, by + 10, "Diese Platte ist zu klein (mindestens 256 MiB).", Font::Small, RED);
                    } else if *c != Content::Blank {
                        s.round_rect_a(16, by, W - 32, 64, 10, RED, 40);
                        s.round_outline(16, by, W - 32, 64, 10, RED, 200);
                        s.ttext(28, by + 8, "ACHTUNG: Alles auf dieser Platte wird gelöscht,", Font::Small, TEXT);
                        s.ttext(28, by + 26, "auch Windows und alle Dateien darauf!", Font::Small, TEXT);
                        ui::checkbox(s, 28, by + 44, self.understood, RED);
                        s.ttext(52, by + 43, "Ich habe verstanden, dass alles gelöscht wird", Font::Small, TEXT_DIM);
                    } else {
                        s.ttext(20, by + 10, "Die Platte ist leer, es geht nichts verloren.", Font::Small, GREEN);
                    }
                }
                let ok = self.selected_ok();
                ui::button(s, W - 196, H - 52, 180, 36, "Weiter", if ok { acc } else { TEXT_DIM }, ok && hit(mx, my, W - 196, H - 52, 180, 36), ok);
            }
            Step::Confirm => {
                let (info, _) = &self.disks[self.sel.unwrap()];
                s.ttext(20, 20, "Letzte Frage", Font::Normal, TEXT);
                s.ttext(20, 64, sfmt!("RostOS wirklich auf Platte {} installieren?", self.sel.unwrap() + 1).as_str(), Font::Normal, TEXT);
                s.ttext(20, 96, sfmt!("{} {} ({})", info.kind, info.model, Self::gib(info.sectors)).as_str(), Font::Small, acc);
                s.ttext(20, 130, "Alle Daten darauf werden endgültig gelöscht.", Font::Small, RED);
                s.ttext(20, 150, "Das kann nicht rückgängig gemacht werden.", Font::Small, RED);
                s.ttext(20, 190, "Deine RostOS-Einstellungen werden mitgenommen.", Font::Small, TEXT_DIM);
                ui::button(s, 20, H - 52, 160, 36, "Abbrechen", acc, hit(mx, my, 20, H - 52, 160, 36), false);
                ui::button(s, W - 236, H - 52, 220, 36, "Ja, installieren", RED, hit(mx, my, W - 236, H - 52, 220, 36), true);
            }
            Step::Running | Step::Done => {
                let p = install::PROGRESS.load(Ordering::Relaxed) as i32;
                let res = install::result();
                let failed = matches!(res, Some(Err(_)));
                s.ttext(20, 20, if self.step == Step::Done && !failed { "Installation abgeschlossen" } else if failed { "Installation fehlgeschlagen" } else { "RostOS wird installiert ..." }, Font::Normal, TEXT);
                s.round_rect_a(20, 80, W - 40, 22, 11, 0xFFFFFF, 20);
                let bw = ((W - 40) * p / 1000).max(22);
                s.round_rect_a(20, 80, bw, 22, 11, if failed { RED } else { acc }, 230);
                s.ttext(20, 114, sfmt!("{}%  ·  {}", p / 10, install::status()).as_str(), Font::Small, if failed { RED } else { TEXT_DIM });
                if self.step == Step::Running {
                    s.ttext(20, 160, "Bitte den PC jetzt nicht ausschalten.", Font::Small, TEXT_DIM);
                } else if !failed {
                    s.ttext(20, 160, "So geht's weiter:", Font::Small, TEXT);
                    s.ttext(20, 184, "1. USB-Stick abziehen", Font::Small, TEXT_DIM);
                    s.ttext(20, 204, "2. Neu starten", Font::Small, TEXT_DIM);
                    s.ttext(20, 224, "3. Falls Windows startet: im Bootmenü (F12/F9/Esc) die Platte wählen", Font::Small, TEXT_DIM);
                    s.ttext(20, 244, "   oder im BIOS die Boot-Reihenfolge ändern.", Font::Small, TEXT_DIM);
                    ui::button(s, W - 196, H - 52, 180, 36, "Neu starten", acc, hit(mx, my, W - 196, H - 52, 180, 36), true);
                } else {
                    s.ttext(20, 160, "Die Platte ist eventuell nicht startfähig. Du kannst es erneut versuchen.", Font::Small, TEXT_DIM);
                    ui::button(s, W - 196, H - 52, 180, 36, "Zurück", acc, hit(mx, my, W - 196, H - 52, 180, 36), false);
                }
            }
        }
    }

    fn event(&mut self, ev: Ev, sys: &mut Sys) {
        let Ev::Down(mx, my) = ev else { return };
        match self.step {
            Step::Choose => {
                for i in 0..self.disks.len().min(4) {
                    if hit(mx, my, 16, 66 + i as i32 * 54, W - 32, 48) {
                        if self.sel != Some(i) { self.understood = false; }
                        self.sel = Some(i);
                    }
                }
                let by = H - 132;
                if hit(mx, my, 20, by + 38, 400, 24) { self.understood = !self.understood; }
                if self.selected_ok() && hit(mx, my, W - 196, H - 52, 180, 36) { self.step = Step::Confirm; }
            }
            Step::Confirm => {
                if hit(mx, my, 20, H - 52, 160, 36) { self.step = Step::Choose; }
                if hit(mx, my, W - 236, H - 52, 220, 36) {
                    install::start(self.sel.unwrap());
                    self.step = Step::Running;
                }
            }
            Step::Done => {
                if hit(mx, my, W - 196, H - 52, 180, 36) {
                    if matches!(install::result(), Some(Ok(()))) {
                        sys.action = Some(Action::Reboot);
                    } else {
                        *self = Installer::new();
                    }
                }
            }
            Step::Running => {}
        }
    }
}
