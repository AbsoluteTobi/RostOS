//! Programme (.rapp): laden, als Prozess in Ring 3 starten, Systemaufrufe.
//!
//! Ein .rapp ist eine statische ELF64-Datei fuer x86-64, gelinkt an USER_BASE.
//! Jedes Programm hat einen eigenen Adressraum; es kann weder den Kernel noch
//! andere Programme lesen oder beschaedigen. Stuerzt es ab, wird nur es beendet.
//!
//! Systemaufrufe: `int 0x80`, Nummer in rax, Argumente in rdi, rsi, rdx, r10,
//! Ergebnis in rax (u64::MAX = Fehler).
//!
//!   0 exit(code)                     6 datei_schreiben(pfad, plen, buf, len)
//!   1 ausgabe(text, len)             7 fenster_oeffnen(w, h, titel, tlen) -> id
//!   2 schlafen(ms)                   8 fenster_zeigen(id, pixel)
//!   3 zeit_ms() -> ms                9 fenster_ereignis(id, *ereignis) -> 0/1
//!   4 speicher_mehr(bytes) -> alt   10 zufall() -> u64
//!   5 datei_lesen(pfad, plen, buf, len) -> bytes      11 abgeben()

extern crate alloc;

use crate::idt::Frame;
use crate::memory::{self, USER_BASE, USER_SIZE};
use crate::sched::{self, State};
use crate::sync::SpinLock;
use alloc::collections::VecDeque;
use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};

const STACK_TOP: u64 = USER_BASE + USER_SIZE;
const STACK_SIZE: u64 = 256 * 1024;
const HEAP_LIMIT: u64 = STACK_TOP - STACK_SIZE - 16 * 1024 * 1024;
const OUT_MAX: usize = 64 * 1024;
const PAGE: u64 = 4096;

pub const DIR: &str = "/programme";

pub(crate) struct Proc {
    pub(crate) id: u32,
    pub(crate) name: String,
    pub(crate) cr3: u64,
    pub(crate) frames: Vec<u64>,
    pub(crate) brk: u64,
    pub(crate) out: String,
    pub(crate) done: Option<String>,
    delivered: bool,
    pub released: bool,
    watched: bool,
    /// Zustand der Linux-Schicht (None = normales .rapp)
    pub(crate) linux: Option<alloc::boxed::Box<crate::linux::State>>,
    /// Linux-Thread: Kennung des Haupt-Threads (0 = eigener Prozess)
    pub(crate) thread_of: u32,
    /// set_tid_address / CLONE_CHILD_CLEARTID: beim Ende 0 schreiben + futex wecken
    pub(crate) clear_tid: u64,
    /// laufender Linux-Systemaufruf (fuer SA_RESTART) und: wartet er auf den Dateidienst?
    pub(crate) sys_nr: u64,
    pub(crate) in_service: bool,
    /// vfork: benutzt den Speicher dieses Prozesses / dieser Task wartet darauf
    pub(crate) vfork_of: u32,
    pub(crate) vfork_task: u32,
}

pub(crate) static LOCK: SpinLock = SpinLock::new();
static mut PROCS: Vec<Proc> = Vec::new();
static mut NOTES: Vec<String> = Vec::new();

fn procs() -> &'static mut Vec<Proc> {
    unsafe { &mut *core::ptr::addr_of_mut!(PROCS) }
}

pub(crate) fn find(id: u32) -> Option<&'static mut Proc> {
    procs().iter_mut().find(|p| p.id == id)
}

pub(crate) fn note(s: String) {
    crate::klog::log(&s);
    unsafe { (*core::ptr::addr_of_mut!(NOTES)).push(s) };
}

/// Meldungen fuer den Desktop (Abstuerze usw.)
pub fn take_notes() -> Vec<String> {
    let _g = LOCK.lock();
    unsafe { core::mem::take(&mut *core::ptr::addr_of_mut!(NOTES)) }
}

// ------------------------------------------------------------------ ELF laden

fn u16le(b: &[u8], o: usize) -> Option<u16> { Some(u16::from_le_bytes(b.get(o..o + 2)?.try_into().ok()?)) }
fn u32le(b: &[u8], o: usize) -> Option<u32> { Some(u32::from_le_bytes(b.get(o..o + 4)?.try_into().ok()?)) }
fn u64le(b: &[u8], o: usize) -> Option<u64> { Some(u64::from_le_bytes(b.get(o..o + 8)?.try_into().ok()?)) }

/// Programm aus einer Datei starten
pub fn start_file(path: &str, watched: bool) -> Result<u32, String> {
    start_file_args(path, &[String::from(path)], watched)
}

/// Programm mit Argumenten starten (.rapp oder Linux-Programm)
pub fn start_file_args(path: &str, args: &[String], watched: bool) -> Result<u32, String> {
    let data = crate::fs::read(path).map_err(|e| format!("{}: {}", path, e))?;
    let name = path.rsplit('/').next().unwrap_or(path).trim_end_matches(".rapp");
    if crate::linux::is_linux_elf(&data) {
        return crate::linux::start(name, path, &data, args, watched);
    }
    start(name, &data, watched).map_err(String::from)
}

/// Programm aus einem ELF-Abbild starten. Liefert die Prozess-/Task-Nummer.
pub fn start(name: &str, elf: &[u8], watched: bool) -> Result<u32, &'static str> {
    if elf.len() < 64 || &elf[0..4] != b"\x7FELF" { return Err("keine .rapp-Datei (ELF fehlt)"); }
    if elf[4] != 2 || elf[5] != 1 || u16le(elf, 18) != Some(0x3E) { return Err("falsche Architektur (x86-64 nötig)"); }
    if u16le(elf, 16) != Some(2) { return Err("kein ausführbares Programm"); }
    let entry = u64le(elf, 24).ok_or("ELF kaputt")?;
    let phoff = u64le(elf, 32).ok_or("ELF kaputt")? as usize;
    let phentsize = u16le(elf, 54).ok_or("ELF kaputt")? as usize;
    let phnum = u16le(elf, 56).ok_or("ELF kaputt")? as usize;
    if !(USER_BASE..USER_BASE + USER_SIZE).contains(&entry) { return Err("Startadresse außerhalb des Programmbereichs"); }

    let mut frames = Vec::new();
    let cr3 = memory::new_address_space(&mut frames).ok_or("kein Speicher")?;
    let fail = |frames: &Vec<u64>, e: &'static str| { memory::free_frames(frames); Err(e) };
    let mut top = USER_BASE;
    for i in 0..phnum {
        let ph = phoff + i * phentsize;
        if u32le(elf, ph) != Some(1) { continue; } // nur PT_LOAD
        let (Some(off), Some(va), Some(filesz), Some(memsz)) = (u64le(elf, ph + 8), u64le(elf, ph + 16), u64le(elf, ph + 32), u64le(elf, ph + 40)) else {
            return fail(&frames, "ELF kaputt");
        };
        if va < USER_BASE || va.checked_add(memsz).map_or(true, |e| e > HEAP_LIMIT) || filesz > memsz {
            return fail(&frames, "Programmteil außerhalb des erlaubten Bereichs");
        }
        if off.checked_add(filesz).map_or(true, |e| e > elf.len() as u64) { return fail(&frames, "ELF abgeschnitten"); }
        let mut page = va & !(PAGE - 1);
        while page < va + memsz {
            let Some(phys) = memory::map_user_page(cr3, page, &mut frames) else { return fail(&frames, "kein Speicher") };
            // Dateiinhalt in diese Seite kopieren (Rest bleibt genullt)
            let s = page.max(va);
            let e = (page + PAGE).min(va + filesz);
            if e > s {
                unsafe {
                    core::ptr::copy_nonoverlapping(
                        elf.as_ptr().add((off + (s - va)) as usize),
                        (phys + (s - page)) as *mut u8,
                        (e - s) as usize,
                    );
                }
            }
            page += PAGE;
        }
        top = top.max((va + memsz + PAGE - 1) & !(PAGE - 1));
    }
    if top == USER_BASE { return fail(&frames, "Programm ist leer"); }
    // Luecken zwischen den Programmteilen auch einblenden: der Bereich
    // USER_BASE..brk ist damit lueckenlos gueltig (wichtig fuer die Zeigerpruefung)
    let mut page = USER_BASE;
    while page < top {
        if memory::map_user_page(cr3, page, &mut frames).is_none() { return fail(&frames, "kein Speicher"); }
        page += PAGE;
    }
    let mut sp = STACK_TOP - STACK_SIZE;
    while sp < STACK_TOP {
        if memory::map_user_page(cr3, sp, &mut frames).is_none() { return fail(&frames, "kein Speicher"); }
        sp += PAGE;
    }

    let _g = LOCK.lock();
    let leaked: &'static str = alloc::boxed::Box::leak(String::from(name).into_boxed_str());
    let id = sched::spawn_user(leaked, cr3, entry, STACK_TOP - 8);
    if id == 0 { drop(_g); memory::free_frames(&frames); return Err("Task konnte nicht starten"); }
    procs().push(Proc {
        id, name: String::from(name), cr3, frames, brk: top, out: String::new(),
        done: None, delivered: false, released: false, watched, linux: None, thread_of: 0, clear_tid: 0, sys_nr: 0, in_service: false, vfork_of: 0, vfork_task: 0,
    });
    Ok(id)
}

/// Linux-Programm als Prozess anmelden (Adressraum ist schon fertig)
pub(crate) fn register_linux(name: &str, cr3: u64, frames: Vec<u64>, entry: u64, rsp: u64, st: crate::linux::State, watched: bool) -> Result<u32, &'static str> {
    let _g = LOCK.lock();
    let leaked: &'static str = alloc::boxed::Box::leak(String::from(name).into_boxed_str());
    let id = sched::spawn_user(leaked, cr3, entry, rsp);
    if id == 0 { drop(_g); memory::free_frames(&frames); return Err("Task konnte nicht starten"); }
    procs().push(Proc {
        id, name: String::from(name), cr3, frames, brk: 0, out: String::new(),
        done: None, delivered: false, released: false, watched, linux: Some(alloc::boxed::Box::new(st)), thread_of: 0, clear_tid: 0, sys_nr: 0, in_service: false, vfork_of: 0, vfork_task: 0,
    });
    Ok(id)
}

/// Kind eines Linux-Programms anmelden (fork): startet mit dem kopierten Registerzustand
pub(crate) fn register_linux_child(name: &str, cr3: u64, frames: Vec<u64>, frame: &Frame, fs_base: u64, st: crate::linux::State) -> Option<u32> {
    let leaked: &'static str = alloc::boxed::Box::leak(String::from(name).into_boxed_str());
    let id = sched::spawn_user_frame(leaked, cr3, frame, fs_base);
    if id == 0 { memory::free_frames(&frames); return None; }
    procs().push(Proc {
        id, name: String::from(name), cr3, frames, brk: 0, out: String::new(),
        done: None, delivered: false, released: false, watched: false, linux: Some(alloc::boxed::Box::new(st)), thread_of: 0, clear_tid: 0, sys_nr: 0, in_service: false, vfork_of: 0, vfork_task: 0,
    });
    Some(id)
}

// ------------------------------------------------------------------ Lebenszyklus

/// vfork-Kind endete, ohne ein Programm zu starten: der Speicher gehoert den Eltern
fn release_vfork(id: u32, parent: u32) {
    let (frames, wakes) = {
        let _g = LOCK.lock();
        let Some(p) = find(id) else { return };
        if p.done.is_none() { p.done = Some(String::from("beendet")); }
        p.released = true;
        p.cr3 = 0;
        let own = core::mem::take(&mut p.frames);
        let wakes = crate::linux::on_exit_locked(id);
        procs().retain(|q| q.id != id);
        let last = threads_of(parent).is_empty();
        let mut free = Vec::new();
        match find(parent) {
            Some(l) => {
                l.frames.extend(own);
                // Eltern inzwischen beendet und das hier der letzte Nutzer?
                if last && l.released && l.cr3 == u64::MAX {
                    l.cr3 = 0;
                    free = core::mem::take(&mut l.frames);
                    if !l.watched || l.delivered { procs().retain(|q| q.id != parent); }
                }
            }
            None => free = own,
        }
        (free, wakes)
    };
    for (pid, rax) in wakes { sched::wake(pid, rax); }
    crate::linux::notify_parents();
    memory::free_frames(&frames);
}

/// Vom Planer: Task eines Programms wurde abgeraeumt -> Speicher freigeben
pub fn release(id: u32) {
    // Linux-Thread: nur den Eintrag entfernen; der Speicher gehoert dem Haupt-Thread
    let thread_leader = { let _g = LOCK.lock(); find(id).map_or(0, |p| p.thread_of) };
    let vfork_of = { let _g = LOCK.lock(); find(id).map_or(0, |p| p.vfork_of) };
    if vfork_of != 0 { return release_vfork(id, vfork_of); }
    if thread_leader != 0 {
        let frames = {
            let _g = LOCK.lock();
            if let Some(p) = find(id) { p.released = true; p.cr3 = 0; }
            procs().retain(|q| q.id != id);
            // war der Haupt-Thread schon fertig und das hier der letzte Thread? Dann Speicher frei
            let last = threads_of(thread_leader).is_empty();
            match find(thread_leader) {
                Some(l) if last && l.released && l.cr3 == u64::MAX => {
                    l.cr3 = 0;
                    let f = core::mem::take(&mut l.frames);
                    if !l.watched || l.delivered { procs().retain(|q| q.id != thread_leader); }
                    f
                }
                _ => Vec::new(),
            }
        };
        memory::free_frames(&frames);
        return;
    }
    // Haupt-Thread mit noch laufenden Threads: diese beenden, Speicher erst danach freigeben
    let pending = { let _g = LOCK.lock(); threads_of(id) };
    if !pending.is_empty() {
        let wakes = {
            let _g = LOCK.lock();
            let Some(p) = find(id) else { return };
            if p.done.is_none() { p.done = Some(String::from("beendet")); }
            p.released = true;
            let lz = memory::lazy_take(p.cr3);
            p.frames.extend(lz);
            p.cr3 = u64::MAX; // Markierung: Speicher wird vom letzten Thread freigegeben
            if p.linux.is_some() { crate::linux::on_exit_locked(id) } else { Vec::new() }
        };
        for (pid, rax) in wakes { sched::wake(pid, rax); }
        crate::linux::notify_parents();
        for t in pending { sched::kill(t); }
        windows_close_pid(id);
        return;
    }
    let (frames, wakes) = {
        let _g = LOCK.lock();
        let Some(p) = find(id) else { return };
        if p.done.is_none() { p.done = Some(String::from("beendet")); }
        p.released = true;
        let mut f = core::mem::take(&mut p.frames);
        f.extend(memory::lazy_take(p.cr3));
        p.cr3 = 0;
        // Linux: Eltern benachrichtigen (wait4), Pipes schliessen
        let wakes = if p.linux.is_some() { crate::linux::on_exit_locked(id) } else { Vec::new() };
        if let Some(p) = find(id) { if !p.watched || p.delivered { procs().retain(|q| q.id != id); } }
        (f, wakes)
    };
    for (pid, rax) in wakes { sched::wake(pid, rax); }
    crate::linux::notify_parents();
    memory::free_frames(&frames);
    windows_close_pid(id);
}

/// Aus dem Fehler-Handler: Programm ist abgestuerzt
pub fn crashed(id: u32, reason: &str, addr: u64) {
    let _g = LOCK.lock();
    if let Some(p) = find(id) {
        let msg = format!("abgestürzt: {} (Adresse {:#x})", reason, addr);
        // Linux-Eltern (z. B. bash) sehen: beendet durch Signal 11 (SIGSEGV)
        crate::linux::mark_crashed(p);
        note(format!("Programm '{}' {}. RostOS läuft weiter.", p.name, msg));
        p.done = Some(msg);
    }
}

/// Tastatureingabe an ein laufendes Programm (Linux: Standardeingabe)
pub fn push_input(id: u32, data: &[u8], eof: bool) { crate::linux::push_input(id, data, eof); }

/// Ist das ein Linux-Programm? (Terminal leitet dann Eingaben weiter)
pub fn is_linux(id: u32) -> bool {
    let _g = LOCK.lock();
    find(id).map_or(false, |p| (p.linux.is_some() || p.thread_of != 0) && !p.released)
}

/// Linux-Thread im selben Adressraum anlegen (pthread_create)
pub(crate) fn register_linux_thread(name: &str, leader: u32, cr3: u64, frame: &Frame, fs_base: u64, clear_tid: u64) -> Option<u32> {
    let leaked: &'static str = alloc::boxed::Box::leak(String::from(name).into_boxed_str());
    let id = sched::spawn_user_frame(leaked, cr3, frame, fs_base);
    if id == 0 { return None; }
    procs().push(Proc {
        id, name: String::from(name), cr3, frames: Vec::new(), brk: 0, out: String::new(),
        done: None, delivered: true, released: false, watched: false, linux: None, thread_of: leader, clear_tid, sys_nr: 0, in_service: false, vfork_of: 0, vfork_task: 0,
    });
    Some(id)
}

/// Gehoert dieser Adressraum noch einem lebenden Programm? (Aufrufer haelt LOCK)
pub(crate) fn cr3_live(cr3: u64) -> bool { procs().iter().any(|p| p.cr3 == cr3 && !p.released) }

/// Lebende Threads eines Prozesses
/// Alle Tasks, die den Speicher dieses Prozesses mitbenutzen (Threads, vfork-Kinder)
pub(crate) fn threads_of(leader: u32) -> Vec<u32> {
    procs().iter().filter(|p| (p.thread_of == leader || p.vfork_of == leader) && !p.released).map(|p| p.id).collect()
}

/// Programm samt allen Kindprozessen beenden
pub fn kill_tree(id: u32) {
    if is_linux(id) { crate::linux::kill_session(id); } else { kill(id); }
}

/// Programm beenden (z. B. Fenster geschlossen)
pub fn kill(id: u32) {
    {
        let _g = LOCK.lock();
        if let Some(p) = find(id) { if p.done.is_none() { p.done = Some(String::from("beendet (vom Benutzer)")); } }
    }
    sched::kill(id);
}

/// Neue Ausgabe eines Programms abholen; beim Ende kommt einmal die Schlussmeldung
pub fn take_output(id: u32) -> Option<(String, Option<String>)> {
    let _g = LOCK.lock();
    let p = find(id)?;
    let out = core::mem::take(&mut p.out);
    let mut fin = None;
    if p.released && !p.delivered {
        fin = p.done.clone();
        p.delivered = true;
    }
    if p.delivered && p.released { procs().retain(|q| q.id != id); }
    Some((out, fin))
}

/// Belegter Speicher eines Programms in KiB (None = kein Programm)
pub fn mem_kib(id: u32) -> Option<u64> {
    let _g = LOCK.lock();
    find(id).filter(|p| !p.released).map(|p| p.frames.len() as u64 * 4 + memory::lazy_kib(p.cr3))
}

/// Laufendes Programm fuer den System-Monitor
pub struct ProgInfo { pub id: u32, pub name: String, pub linux: bool, pub tids: Vec<u32>, pub mem_kib: u64 }

/// Alle laufenden Programme (Linux und .rapp), ohne ihre Threads als eigene Eintraege
/// Alle Linux-Prozesse (Haupt-Threads); Aufrufer haelt LOCK
pub fn linux_ids() -> Vec<u32> {
    procs().iter().filter(|p| p.linux.is_some() && p.thread_of == 0 && p.done.is_none()).map(|p| p.id).collect()
}

pub fn programs() -> Vec<ProgInfo> {
    let _g = LOCK.lock();
    procs().iter().filter(|p| !p.released && p.thread_of == 0).map(|p| {
        let mut tids = threads_of(p.id);
        tids.push(p.id);
        let name = p.name.rsplit('/').next().unwrap_or(&p.name);
        ProgInfo { id: p.id, name: String::from(name), linux: p.linux.is_some(), tids, mem_kib: p.frames.len() as u64 * 4 + memory::lazy_kib(p.cr3) }
    }).collect()
}

pub fn count_running() -> usize {
    let _g = LOCK.lock();
    procs().iter().filter(|p| !p.released).count()
}

// ------------------------------------------------------------------ Systemaufrufe

/// Liegt [ptr, ptr+len) vollstaendig im Speicher des Programms?
pub(crate) fn user_ok(p: &Proc, ptr: u64, len: u64) -> bool {
    if p.linux.is_some() { return memory::user_range_mapped(p.cr3, ptr, len); }
    let Some(end) = ptr.checked_add(len) else { return false };
    (ptr >= USER_BASE && end <= p.brk) || (ptr >= STACK_TOP - STACK_SIZE && end <= STACK_TOP)
}

fn user_str(p: &Proc, ptr: u64, len: u64, max: u64) -> Option<String> {
    if len > max || !user_ok(p, ptr, len) { return None; }
    String::from_utf8(crate::linux::get_bytes(p.cr3, ptr, len as usize)?).ok()
}

const ERR: u64 = u64::MAX;

/// Einsprung aus dem Interrupt 0x80 (laeuft im Adressraum des Programms)
pub fn syscall(f: &mut Frame) {
    let id = sched::current_id();
    let (a, b, c, d) = (f.rdi, f.rsi, f.rdx, f.r10);
    match f.rax {
        0 => {
            {
                let _g = LOCK.lock();
                if let Some(p) = find(id) { p.done = Some(format!("beendet (Code {})", a as i64)); }
            }
            sched::exit_current(f);
        }
        1 => {
            let _g = LOCK.lock();
            f.rax = ERR;
            if let Some(p) = find(id) {
                if let Some(s) = user_str(p, a, b, 64 * 1024) {
                    if p.out.len() + s.len() > OUT_MAX { p.out.clear(); }
                    p.out.push_str(&s);
                    f.rax = b;
                }
            }
        }
        2 => {
            f.rax = 0;
            let ms = a.min(3_600_000);
            sched::block_current(f, State::Sleeping(crate::idt::ticks() + ms * crate::idt::TIMER_HZ / 1000));
        }
        3 => f.rax = crate::idt::ticks() * 1000 / crate::idt::TIMER_HZ,
        4 => {
            let _g = LOCK.lock();
            f.rax = ERR;
            if let Some(p) = find(id) {
                let old = p.brk;
                let new = (old + a + PAGE - 1) & !(PAGE - 1);
                if a <= HEAP_LIMIT - USER_BASE && new <= HEAP_LIMIT {
                    let mut page = old;
                    let mut ok = true;
                    while page < new {
                        if memory::map_user_page(p.cr3, page, &mut p.frames).is_none() { ok = false; break; }
                        page += PAGE;
                    }
                    if ok { p.brk = new; f.rax = old; }
                }
            }
        }
        5 | 6 => {
            // Dateizugriffe erledigt ein Kernel-Dienst; das Programm wartet so lange
            let req = {
                let _g = LOCK.lock();
                find(id).and_then(|p| {
                    let path = user_str(p, a, b, 255)?;
                    if !user_ok(p, c, d) || d > 16 * 1024 * 1024 { return None; }
                    let data = if f.rax == 6 {
                        crate::linux::get_bytes(p.cr3, c, d as usize)?
                    } else { Vec::new() };
                    Some(Req { pid: id, cr3: p.cr3, write: f.rax == 6, path, buf: c, len: d, data, linux: None })
                })
            };
            match req {
                Some(r) => {
                    sched::block_current_then(f, State::Blocked, move || queue_push(r));
                }
                None => f.rax = ERR,
            }
        }
        7 => {
            let _g = LOCK.lock();
            f.rax = ERR;
            if let Some(p) = find(id) {
                let title = user_str(p, c, d, 64).unwrap_or_else(|| p.name.clone());
                if (16..=1600).contains(&a) && (16..=1000).contains(&b) {
                    f.rax = window_open(id, a as u32, b as u32, title) as u64;
                }
            }
        }
        8 => {
            let _g = LOCK.lock();
            f.rax = ERR;
            if let Some(p) = find(id) {
                let pptr = b;
                window_present(a as u32, id, |w, h| user_ok(p, pptr, w as u64 * h as u64 * 4), p.cr3, pptr);
                f.rax = 0;
            }
        }
        9 => {
            let _g = LOCK.lock();
            f.rax = ERR;
            if let Some(p) = find(id) {
                if user_ok(p, b, 16) {
                    f.rax = match window_event(a as u32, id) {
                        Some(ev) => {
                            let mut e = [0u8; 16];
                            for (k, x) in ev.iter().enumerate() { e[k * 4..k * 4 + 4].copy_from_slice(&x.to_le_bytes()); }
                            memory::write_user(p.cr3, b, &e) as u64
                        }
                        None => 0,
                    };
                }
            }
        }
        10 => {
            let t = crate::arch::rdtsc();
            let mut x = t ^ (t << 13) ^ (id as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
            x ^= x >> 7;
            x ^= x << 17;
            f.rax = x;
        }
        11 => {
            f.rax = 0;
            sched::schedule(f, true);
        }
        _ => f.rax = ERR,
    }
}

// ------------------------------------------------------------------ Dateidienst

/// In den Speicher eines Programms schreiben, das gerade auf einen Kernel-Task wartet. Es kann
/// inzwischen beendet sein (anderer Thread, Signal): dann gehoeren die Seiten schon jemand
/// anderem. Deshalb unter der Sperre pruefen UND schreiben, in Stuecken, damit die Sperre kurz bleibt.
pub(crate) fn write_alive(pid: u32, cr3: u64, va: u64, data: &[u8]) -> bool {
    let mut o = 0;
    while o < data.len() {
        let n = (data.len() - o).min(64 * 1024);
        let _g = LOCK.lock();
        if !find(pid).map_or(false, |p| p.cr3 == cr3 && !p.released) { return false; }
        if !memory::write_user(cr3, va + o as u64, &data[o..o + n]) { return false; }
        o += n;
    }
    true
}

pub(crate) struct Req {
    pub(crate) pid: u32,
    pub(crate) cr3: u64,
    pub(crate) write: bool,
    pub(crate) path: String,
    pub(crate) buf: u64,
    pub(crate) len: u64,
    pub(crate) data: Vec<u8>,
    /// Auftrag der Linux-Schicht (Datei oeffnen, stat, ...)
    pub(crate) linux: Option<crate::linux::Op>,
}

static QLOCK: SpinLock = SpinLock::new();
static mut QUEUE: VecDeque<Req> = VecDeque::new();
static SERVICE: AtomicBool = AtomicBool::new(false);

pub(crate) fn queue_push(r: Req) {
    let _g = QLOCK.lock();
    unsafe { (*core::ptr::addr_of_mut!(QUEUE)).push_back(r) };
}

fn queue_pop() -> Option<Req> {
    let _g = QLOCK.lock();
    unsafe { (*core::ptr::addr_of_mut!(QUEUE)).pop_front() }
}

/// Kernel-Task, der Dateizugriffe fuer Programme ausfuehrt
pub fn start_service() {
    if SERVICE.swap(true, Ordering::AcqRel) { return; }
    sched::spawn_ex("programmdienst", service, false, sched::PRIO_NORMAL);
}

fn service() {
    let mut idle = 0u32;
    loop {
        let Some(r) = queue_pop() else {
            sched::sleep_ms(2);
            // beendete Programme zuegig aufraeumen (Speicher frei, Eltern wecken)
            idle += 1;
            if idle % 25 == 0 { sched::reap(); }
            continue;
        };
        if let Some(op) = r.linux {
            let rax = crate::linux::service(r.pid, r.cr3, op);
            if rax != crate::linux::NO_WAKE { sched::wake(r.pid, rax); }
            continue;
        }
        // /system (Einstellungen, PIN, Update-Quelle) ist auch fuer .rapp-Programme tabu
        if r.path == "/system" || r.path.starts_with("/system/") { sched::wake(r.pid, ERR); continue; }
        let result = if r.write {
            crate::fs::write(&r.path, &r.data).map(|_| 0).unwrap_or(ERR)
        } else {
            match crate::fs::read(&r.path) {
                Ok(data) => {
                    let n = data.len().min(r.len as usize);
                    write_alive(r.pid, r.cr3, r.buf, &data[..n]);
                    n as u64
                }
                Err(_) => ERR,
            }
        };
        sched::wake(r.pid, result);
    }
}

// ------------------------------------------------------------------ Fenster

pub struct PWin {
    pub id: u32,
    pub pid: u32,
    pub w: u32,
    pub h: u32,
    pub title: String,
    pub px: Vec<u32>,
    events: VecDeque<[u32; 4]>,
}

static WLOCK: SpinLock = SpinLock::new();
static mut WINS: Vec<PWin> = Vec::new();
static mut NEW_WINS: Vec<u32> = Vec::new();
static mut NEXT_WIN: u32 = 1;

fn wins() -> &'static mut Vec<PWin> {
    unsafe { &mut *core::ptr::addr_of_mut!(WINS) }
}

fn window_open(pid: u32, w: u32, h: u32, title: String) -> u32 {
    let _g = WLOCK.lock();
    let id = unsafe { let i = NEXT_WIN; NEXT_WIN += 1; i };
    wins().push(PWin { id, pid, w, h, title, px: vec![0x101018; (w * h) as usize], events: VecDeque::new() });
    unsafe { (*core::ptr::addr_of_mut!(NEW_WINS)).push(id) };
    id
}

fn window_present(id: u32, pid: u32, ok: impl Fn(u32, u32) -> bool, cr3: u64, ptr: u64) {
    let _g = WLOCK.lock();
    if let Some(w) = wins().iter_mut().find(|w| w.id == id && w.pid == pid) {
        if ok(w.w, w.h) {
            // ueber die physischen Seiten: der Kernel greift nie direkt auf Programmspeicher zu (SMAP)
            let dst = unsafe { core::slice::from_raw_parts_mut(w.px.as_mut_ptr() as *mut u8, w.px.len() * 4) };
            memory::read_user(cr3, ptr, dst);
        }
    }
}

fn window_event(id: u32, pid: u32) -> Option<[u32; 4]> {
    let _g = WLOCK.lock();
    wins().iter_mut().find(|w| w.id == id && w.pid == pid)?.events.pop_front()
}

fn windows_close_pid(pid: u32) {
    let _g = WLOCK.lock();
    wins().retain(|w| w.pid != pid);
}

/// Vom Desktop: neu geoeffnete Programmfenster
pub fn take_new_windows() -> Vec<u32> {
    let _g = WLOCK.lock();
    unsafe { core::mem::take(&mut *core::ptr::addr_of_mut!(NEW_WINS)) }
}

/// Vom Desktop: mit einem Programmfenster arbeiten (None = Programm beendet)
pub fn with_window<R>(id: u32, f: impl FnOnce(&mut PWin) -> R) -> Option<R> {
    let _g = WLOCK.lock();
    wins().iter_mut().find(|w| w.id == id).map(f)
}

impl PWin {
    pub fn push_event(&mut self, ev: [u32; 4]) {
        if self.events.len() < 256 { self.events.push_back(ev); }
    }
}

// ------------------------------------------------------------------ Mitgelieferte Programme

pub static BUNDLED: &[(&str, &[u8])] = &[
    ("hallo.rapp", include_bytes!("../../build/apps/hallo.rapp")),
    ("plasma.rapp", include_bytes!("../../build/apps/plasma.rapp")),
    ("absturz.rapp", include_bytes!("../../build/apps/absturz.rapp")),
];

/// Mitgelieferte Programme nach /programme schreiben (fehlende oder veraltete)
pub fn install_bundled() -> usize {
    if !crate::fs::mounted() { return 0; }
    if !crate::fs::is_dir(DIR) { let _ = crate::fs::mkdir(DIR); }
    let mut n = 0;
    for (name, data) in BUNDLED {
        let path = format!("{}/{}", DIR, name);
        let same = crate::fs::read(&path).map_or(false, |d| d == *data);
        if !same && crate::fs::write(&path, data).is_ok() { n += 1; }
    }
    n
}
