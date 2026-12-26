//! Linux-Schicht: fuehrt unveraenderte Linux-Programme (x86-64, ELF) auf dem
//! RostOS-Kernel aus. Der Kernel bleibt RostOS – er beantwortet nur die
//! Systemaufrufe so, wie Linux es tun wuerde (aehnlich wie WSL 1).
//!
//! Schritt 1: statische PIE-Programme (z. B. `gcc -static-pie`, Rust/Go statisch).
//! Der Befehl `syscall` ist beim Programm nicht freigeschaltet und loest
//! "ungueltiger Befehl" aus; der Fehler-Handler leitet ihn hierher.

extern crate alloc;

use alloc::boxed::Box;
use crate::idt::Frame;
use crate::memory::{self, USER_BASE, USER_SIZE};
use crate::proc::{self, Req};
use crate::sched::{self, State as TaskState};
use alloc::format;
use alloc::string::{String, ToString};
use alloc::sync::Arc;
use alloc::vec;
use alloc::collections::{BTreeMap, VecDeque};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};

const PAGE: u64 = 4096;
const STACK_TOP: u64 = USER_BASE + USER_SIZE;
const STACK_SIZE: u64 = 8 * 1024 * 1024; // wie Linux; belegt wird erst beim Benutzen
/// Ladeadresse fuer positionsunabhaengige Programme (PIE)
const LOAD_BIAS: u64 = USER_BASE + 0x40_0000;
/// Hoechste Dateigroesse fuer Linux-Programme (Dateien werden im Speicher bearbeitet)
const MAX_FILE: usize = 1 << 30;
const BRK_LIMIT: u64 = USER_BASE + 0x1_0000_0000; // Programm + brk in den ersten 4 GiB
const MMAP_END: u64 = STACK_TOP - STACK_SIZE - 16 * 1024 * 1024;

// Fehlercodes (negativ zurueckgegeben)
const EIO: i64 = 5;
const ENOENT: i64 = 2;
const EBADF: i64 = 9;
const EAGAIN: i64 = 11;
const ENOMEM: i64 = 12;
const EFAULT: i64 = 14;
const EEXIST: i64 = 17;
const ENOTDIR: i64 = 20;
const EISDIR: i64 = 21;
const EINVAL: i64 = 22;
const ENOTTY: i64 = 25;
const ESPIPE: i64 = 29;
const ERANGE: i64 = 34;
const ENOSYS: i64 = 38;

fn err(e: i64) -> u64 { (-e) as u64 }

/// Sekunden seit 1970 beim Systemstart (fuer clock_gettime)
static EPOCH_AT_BOOT: AtomicU64 = AtomicU64::new(0);

// ------------------------------------------------------------------ Zustand

#[derive(Clone, PartialEq)]
pub enum Kind { Stdin, Stdout, Stderr, File, Dir, PipeR(usize), PipeW(usize), Null, /** /dev/zero */ Zero, /** /dev/urandom */ Random, Sock(usize), Unix(usize), Shm(usize), Epoll(usize), Timer(usize), Event(usize), PtyM(usize), PtyS(usize) }

/// Pipe zwischen zwei Prozessen (Zugriff nur unter proc::LOCK)
struct Pipe {
    buf: VecDeque<u8>,
    readers: u32,
    writers: u32,
    /// wartende Leser (der Reihe nach): Prozess, Adressraum, Puffer, Laenge
    wait: VecDeque<(u32, u64, u64, u64)>,
    /// mitgeschickte Dateien (Unix-Sockets, SCM_RIGHTS): je Nachricht ein Paket
    /// mitgeschickte Dateien (SCM_RIGHTS) mit der Stelle im Datenstrom, zu der sie gehoeren
    fds: VecDeque<(u64, Vec<OpenFile>)>,
    /// bisher gelesene Bytes
    rpos: u64,
    /// Laengen der Nachrichten, wenn die Grenzen zaehlen (SOCK_SEQPACKET, SOCK_DGRAM)
    msgs: Option<VecDeque<usize>>,
}

impl Pipe {
    /// Hoechstens n Bytes entnehmen; bei Nachrichten genau eine (der Rest verfaellt, wie unter Linux)
    fn take(&mut self, n: usize) -> Vec<u8> {
        let whole = self.msgs.as_mut().and_then(|m| m.pop_front()).unwrap_or(n);
        self.rpos += whole as u64;
        let mut d: Vec<u8> = self.buf.drain(..whole).collect();
        d.truncate(n);
        d
    }
    /// Platz fuer n weitere Bytes besorgen. false = Arbeitsspeicher knapp (dann ablehnen statt abstuerzen)
    fn room(&mut self, n: usize) -> bool {
        self.buf.capacity() - self.buf.len() >= n || (enough_ram(2 * (self.buf.len() + n) as u64) && self.buf.try_reserve(n).is_ok())
    }
    /// Dateien an der jetzigen Stelle des Datenstroms
    fn add_files(&mut self, files: Vec<OpenFile>) { let at = self.rpos + self.buf.len() as u64; self.fds.push_back((at, files)); }
    /// Bereits ueberlesene Dateien (read statt recvmsg) schliessen
    fn drop_files(&mut self, wakes: &mut Vec<(u32, u64)>) {
        while self.fds.front().map_or(false, |f| f.0 < self.rpos) { for fl in self.fds.pop_front().unwrap().1 { close_file(&fl, wakes); } }
    }
    /// Wartende Leser bedienen, solange Daten da sind (unter proc::LOCK). Geweckt wird sofort, noch
    /// unter der Sperre: sonst koennte ein Signal den Leser abbrechen, obwohl er schon Daten hat.
    fn serve(&mut self) {
        while !self.buf.is_empty() {
            let Some((pid, cr3, buf, len)) = self.wait.pop_front() else { break };
            let chunk = self.take((len as usize).min(self.buf.len()));
            memory::write_user(cr3, buf, &chunk);
            sched::wake(pid, chunk.len() as u64);
        }
    }
    /// Dateiende: alle wartenden Leser wecken
    fn wake_all(&mut self, val: u64, wakes: &mut Vec<(u32, u64)>) {
        for (pid, _, _, _) in self.wait.drain(..) { wakes.push((pid, val)); }
    }
}

/// Task wartet nicht mehr auf Pipes (Signal oder Ende): sonst gingen Daten an ihn verloren
fn pipes_forget(id: u32) {
    for p in pipes().iter_mut().flatten() { p.wait.retain(|w| w.0 != id); }
}

static mut PIPES: Vec<Option<Pipe>> = Vec::new();
fn pipes() -> &'static mut Vec<Option<Pipe>> { unsafe { &mut *core::ptr::addr_of_mut!(PIPES) } }

/// Rueckgabewert fuer den Dateidienst: Task nicht wecken (execve hat ihn schon gestartet)
const TRACE: bool = false;
/// auch: ROSTOS_TRACE=1 bash build.sh (Standard: aus)
pub const NTRACE: bool = option_env!("ROSTOS_TRACE").is_some();
pub const NO_WAKE: u64 = u64::MAX - 0x1000;

pub struct OpenFile {
    kind: Kind,
    path: String,
    writable: bool,
    append: bool,
    /// beim Start eines anderen Programms (exec) schliessen (O_CLOEXEC); gilt je Dateinummer
    cloexec: bool,
    entries: Vec<(String, bool)>,
    desc: Desc,
}

/// Inhalt und Position einer offenen Datei. Nach dup/fork zeigen alle Kopien auf dasselbe
/// (wie unter Linux): Was ein Kindprozess schreibt, verschiebt auch die Position der Eltern.
pub struct DescData {
    ino: Arc<Inode>,
    pos: usize,
    /// O_NONBLOCK bei Pipes (Sockets merken es sich selbst)
    nonblock: bool,
}

/// Eine geoeffnete Datei auf dem Laufwerk. Wer denselben Pfad oeffnet, bekommt denselben
/// Inhalt (z. B. mehrere Verbindungen zu einer Datenbank). Zugriff nur unter proc::LOCK
struct Inode(core::cell::UnsafeCell<InodeData>);
pub struct InodeData {
    /// jetziger Pfad (aendert sich beim Umbenennen)
    name: String,
    /// geteilt mit Datei-Cache und anderen Programmen; kopiert wird erst beim Schreiben
    data: Arc<Vec<u8>>,
    /// geaendert, aber noch nicht gesichert
    dirty: bool,
    /// geloescht oder ersetzt: nicht mehr sichern
    gone: bool,
    /// Sperren von Programmen (fcntl, flock)
    locks: Vec<FileLock>,
}

/// Beratende Sperre auf einem Bereich [start, end). kind: 0 = fcntl (gehoert dem Prozess),
/// 1 = fcntl OFD, 2 = flock (gehoeren der geoeffneten Datei; owner = Adresse ihrer Beschreibung)
struct FileLock { kind: u8, owner: u64, start: u64, end: u64, write: bool }

impl FileLock {
    fn stands(&self) -> bool { self.kind != 0 || proc::find(self.owner as u32).map_or(false, |p| p.done.is_none()) }
}

/// Wer haelt eine Sperre, die der gewuenschten im Weg steht? (unter proc::LOCK)
fn lock_conflict<'a>(d: &'a mut InodeData, w: &FileLock) -> Option<&'a FileLock> {
    d.locks.retain(|l| l.stands());
    // flock und fcntl wissen nichts voneinander
    d.locks.iter().find(|l| (l.kind == 2) == (w.kind == 2) && (l.kind, l.owner) != (w.kind, w.owner) && (l.write || w.write) && l.start < w.end && w.start < l.end)
}

/// Eigene Sperren im Bereich ersetzen (on) oder aufheben
fn lock_put(d: &mut InodeData, w: FileLock, on: bool) {
    let mut keep = Vec::new();
    for l in core::mem::take(&mut d.locks) {
        if (l.kind, l.owner) != (w.kind, w.owner) || l.end <= w.start || l.start >= w.end { keep.push(l); continue; }
        if l.start < w.start { keep.push(FileLock { end: w.start, ..l }); }
        if l.end > w.end { keep.push(FileLock { start: w.end, ..l }); }
    }
    if on { keep.push(w); }
    d.locks = keep;
}

/// Sperre setzen/aufheben. what: 0 = lesen, 1 = schreiben, 2 = aufheben. None = belegt
fn lock_try(id: u32, fd: u64, kind: u8, range: (u64, u64), what: u16) -> Option<u64> {
    let _g = proc::LOCK.lock();
    let me = tgid(id) as u64;
    let Some(fl) = st(id).and_then(|s| s.fds.get_mut(fd as usize)).and_then(|e| e.as_mut()) else { return Some(err(EBADF)) };
    let owner = if kind == 0 { me } else { Arc::as_ptr(&fl.desc.0) as *const u8 as u64 };
    let w = FileLock { kind, owner, start: range.0, end: range.1, write: what == 1 };
    if what != 2 && lock_conflict(fl, &w).is_some() { return None; }
    lock_put(fl, w, what != 2);
    Some(0)
}

impl core::ops::Deref for DescData {
    type Target = InodeData;
    fn deref(&self) -> &InodeData { unsafe { &*self.ino.0.get() } }
}
impl core::ops::DerefMut for DescData {
    fn deref_mut(&mut self) -> &mut InodeData { unsafe { &mut *self.ino.0.get() } }
}

/// Geoeffnete Dateien nach Pfad (unter proc::LOCK)
static mut INODES: BTreeMap<String, alloc::sync::Weak<Inode>> = BTreeMap::new();
fn inodes() -> &'static mut BTreeMap<String, alloc::sync::Weak<Inode>> { unsafe { &mut *core::ptr::addr_of_mut!(INODES) } }
/// Ist die Datei gerade offen? (unter proc::LOCK)
fn inode_of(path: &str) -> Option<Arc<Inode>> { inodes().get(path).and_then(|w| w.upgrade()) }
fn inode_mut(i: &Arc<Inode>) -> &mut InodeData { unsafe { &mut *i.0.get() } }
/// Groesse einer offenen Datei (auf dem Laufwerk steht evtl. noch der alte Stand)
fn open_size(path: &str) -> Option<u64> { let _g = proc::LOCK.lock(); inode_of(path).map(|i| inode_mut(&i).data.len() as u64) }

/// Zugriff nur unter proc::LOCK
#[derive(Clone)]
struct Desc(Arc<core::cell::UnsafeCell<DescData>>);

impl Desc {
    fn new(data: Arc<Vec<u8>>, dirty: bool) -> Desc { Desc(Arc::new(core::cell::UnsafeCell::new(DescData { ino: Arc::new(Inode(core::cell::UnsafeCell::new(InodeData { name: String::new(), data, dirty, gone: false, locks: Vec::new() }))), pos: 0, nonblock: false }))) }
    fn of(ino: Arc<Inode>) -> Desc { Desc(Arc::new(core::cell::UnsafeCell::new(DescData { ino, pos: 0, nonblock: false }))) }
}
impl core::ops::Deref for OpenFile {
    type Target = DescData;
    fn deref(&self) -> &DescData { unsafe { &*self.desc.0.get() } }
}
impl core::ops::DerefMut for OpenFile {
    fn deref_mut(&mut self) -> &mut DescData { unsafe { &mut *self.desc.0.get() } }
}

impl OpenFile {
    /// Muss der Inhalt gesichert werden? Dann (Pfad, Inhalt) und als gesichert vermerken
    fn unsaved(&mut self) -> Option<(String, Arc<Vec<u8>>)> {
        if !matches!(self.kind, Kind::File) || !self.dirty { return None; }
        self.dirty = false;
        if self.gone { return None; }
        Some((self.name.clone(), self.data.clone()))
    }
    fn std(kind: Kind) -> OpenFile {
        OpenFile { kind, path: String::new(), writable: true, append: false, cloexec: false, entries: Vec::new(), desc: Desc::new(Arc::new(Vec::new()), false) }
    }
}

pub struct State {
    fds: Vec<Option<OpenFile>>,
    brk_start: u64,
    brk: u64,
    mmap_next: u64,
    /// freigegebene Adressbereiche (munmap), sortiert: werden fuer neue mmap wiederverwendet
    free_ranges: Vec<(u64, u64)>,
    /// gerade freigegeben (Start, Laenge, Tick): erst nach kurzer Wartezeit wiederverwendbar,
    /// bis alle Kerne ihren TLB geleert haben
    free_pending: Vec<(u64, u64, u64)>,
    cwd: String,
    exe: String,
    warned: Vec<u64>,
    /// Sitzung: Prozess, dem Terminal-Ein- und -Ausgabe gehoeren (0 = dieser selbst)
    session: u32,
    /// Prozessgruppe (0 = wie die Sitzung)
    pgid: u32,
    parent: u32,
    children: Vec<u32>,
    exited: Vec<(u32, i32)>,
    /// wait4: (gesuchter Prozess, Zeiger auf Status)
    wait: Option<(i64, u64)>,
    exit_status: i32,
    stdin: VecDeque<u8>,
    stdin_eof: bool,
    stdin_wait: Option<(u32, u64, u64, u64)>,
    /// Eltern schon benachrichtigt?
    notified: bool,
    /// Signal-Handler: (Handler, Flags, Restorer, Maske) je Signal 0..64
    sig_act: Vec<(u64, u64, u64, u64)>,
    sig_mask: u64,
    /// Bit n-1 = Signal n (wie sig_mask und sigset_t)
    sig_pending: u64,
    /// ppoll/pselect/sigsuspend tauschen die Maske nur fuer die Dauer des Aufrufs: (Task, alte Maske)
    mask_back: Option<(u32, u64)>,
    /// Absender des zuletzt geschickten Signals je Nummer (fuer siginfo)
    sig_from: [u32; 65],
    /// Rechenzeit (ms): beim Beenden gemessen / aller beendeten Kinder
    cpu_exit: u64,
    child_cpu: u64,
    thread_cpu: u64,
    /// eingeblendeter geteilter Speicher (memfd), je zusammenhaengendem Bereich ein
    /// Eintrag (Objekt, Anfang, Ende)
    shm_maps: Vec<(usize, u64, u64)>,
    /// riesige Reservierungen ohne Zugriffsrecht (Start, Laenge): Seiten entstehen erst bei mprotect
    big: Vec<(u64, u64)>,
    /// Kaefig: gilt auch fuer alle Kinder und laesst sich nie wieder ablegen
    cage: Option<Arc<Cage>>,
}

impl Drop for State {
    fn drop(&mut self) {
        // Einblendungen geteilten Speichers loesen (Aufruf unter proc::LOCK beim Freigeben)
        for &(i, _, _) in &self.shm_maps { shm_release(i, false); }
    }
}

impl State {
    fn new(exe: &str, brk: u64, mmap_next: u64) -> State {
        State {
            fds: vec![Some(OpenFile::std(Kind::Stdin)), Some(OpenFile::std(Kind::Stdout)), Some(OpenFile::std(Kind::Stderr))],
            brk_start: brk, brk, mmap_next, free_ranges: Vec::new(), free_pending: Vec::new(), cwd: String::from("/"), exe: String::from(exe), warned: Vec::new(),
            session: 0, pgid: 0, parent: 0, children: Vec::new(), exited: Vec::new(), wait: None, exit_status: 0,
            cage: None, stdin: VecDeque::new(), stdin_eof: false, stdin_wait: None, notified: false,
            sig_act: vec![(0, 0, 0, 0); 65], sig_mask: 0, sig_pending: 0, mask_back: None, sig_from: [0; 65], cpu_exit: 0, child_cpu: 0, thread_cpu: 0, shm_maps: Vec::new(), big: Vec::new(),
        }
    }
}

/// Dateiinhalt zum Aendern holen (Platz fuer `need` Byte). Ist er geteilt, wird er vorher
/// kopiert. None = zu wenig Speicher (statt den Kernel anzuhalten).
fn own_data(fl: &mut OpenFile, need: usize) -> Option<&mut Vec<u8>> {
    if Arc::get_mut(&mut fl.data).is_none() {
        let mut v = Vec::new();
        v.try_reserve(need.max(fl.data.len())).ok()?;
        v.extend_from_slice(&fl.data);
        fl.data = Arc::new(v);
    }
    let d = Arc::get_mut(&mut fl.data)?;
    if need > d.len() { d.try_reserve(need - d.len()).ok()?; }
    Some(d)
}

/// Datei-Eintrag verdoppeln (dup, fork): Pipes zaehlen mit
fn dup_file(fl: &OpenFile) -> OpenFile {
    match fl.kind {
        Kind::PipeR(i) => if let Some(Some(p)) = pipes().get_mut(i) { p.readers += 1; },
        Kind::PipeW(i) => if let Some(Some(p)) = pipes().get_mut(i) { p.writers += 1; },
        Kind::Sock(i) => if let Some(Some(s)) = socks().get_mut(i) { s.refs += 1; },
        Kind::Unix(i) => if let Some(Some(u)) = unixs().get_mut(i) { u.refs += 1; },
        Kind::Shm(i) => if let Some(Some(m)) = shms().get_mut(i) { m.refs += 1; },
        Kind::Epoll(i) | Kind::Timer(i) | Kind::Event(i) => if let Some(Some(o)) = evobjs().get_mut(i) { o.refs += 1; },
        Kind::PtyM(i) => if let Some(Some(p)) = ptys().get_mut(i) { p.mrefs += 1; },
        Kind::PtyS(i) => if let Some(Some(p)) = ptys().get_mut(i) { p.srefs += 1; },
        _ => {}
    }
    OpenFile { kind: fl.kind.clone(), path: fl.path.clone(), writable: fl.writable, append: fl.append, cloexec: false, entries: fl.entries.clone(), desc: fl.desc.clone() }
}

/// Datei-Eintrag schliessen; liefert Prozesse, die geweckt werden muessen
fn close_file(fl: &OpenFile, wakes: &mut Vec<(u32, u64)>) {
    // letzte Kopie dieser geoeffneten Datei: ihre Sperren fallen weg
    if !fl.locks.is_empty() && Arc::strong_count(&fl.desc.0) == 1 {
        let o = Arc::as_ptr(&fl.desc.0) as *const u8 as u64;
        inode_mut(&fl.ino).locks.retain(|l| l.kind == 0 || l.owner != o);
    }
    match fl.kind {
        Kind::PipeR(i) => if let Some(Some(p)) = pipes().get_mut(i) {
            p.readers = p.readers.saturating_sub(1);
            if p.readers == 0 && p.writers == 0 { pipes()[i] = None; }
        },
        Kind::PipeW(i) => if let Some(Some(p)) = pipes().get_mut(i) {
            p.writers = p.writers.saturating_sub(1);
            if p.writers == 0 {
                p.wake_all(0, wakes); // Dateiende fuer die Leser
                if p.readers == 0 { pipes()[i] = None; }
            }
        },
        Kind::Sock(i) => if let Some(Some(s)) = socks().get_mut(i) {
            s.refs = s.refs.saturating_sub(1);
            if s.refs == 0 {
                if s.tcp && s.connected { let p = s.port as u32; nq(|_, _, c| c.push(p)); }
                if s.tcp && s.listening { let p = 0x1_0000 | s.bound as u32; nq(|_, _, c| c.push(p)); }
                socks()[i] = None;
            }
        },
        Kind::Unix(i) => unix_unref(i, wakes),
        Kind::Shm(i) => shm_release(i, true),
        Kind::Epoll(i) | Kind::Timer(i) | Kind::Event(i) => if let Some(Some(o)) = evobjs().get_mut(i) {
            o.refs = o.refs.saturating_sub(1);
            if o.refs == 0 { evobjs()[i] = None; }
        },
        Kind::PtyM(i) | Kind::PtyS(i) => pty_unref(i, matches!(fl.kind, Kind::PtyM(_)), wakes),
        _ => {}
    }
}

/// Auftraege fuer den Dateidienst (laeuft als normaler Kernel-Task)
pub enum Op {
    Open { path: String, flags: u64, dirfd_ok: bool },
    Stat { path: String, buf: u64 },
    Statx { path: String, buf: u64 },
    StatFs { buf: u64 },
    Mkdir(String),
    Unlink(String),
    Chdir(String),
    Flush { path: String, data: Arc<Vec<u8>> },
    /// geaenderte Dateien sichern, Ergebnis = nr (Programmende: der Ende-Aufruf wird damit wiederholt)
    FlushExit { files: Vec<(String, Arc<Vec<u8>>)>, nr: u64 },
    /// Datei sichern (falls angegeben), dann alle vorgemerkten Aenderungen dauerhaft machen
    Sync(Option<(String, Arc<Vec<u8>>)>),
    /// keep: vorhandenes Ziel nicht ersetzen (RENAME_NOREPLACE)
    Rename { from: String, to: String, keep: bool },
    Link(String, String),
    Exec { path: String, argv: Vec<String>, envp: Vec<String> },
}

// ------------------------------------------------------------------ Laden

fn rd16(b: &[u8], o: usize) -> Option<u16> { Some(u16::from_le_bytes(b.get(o..o + 2)?.try_into().ok()?)) }
fn rd32(b: &[u8], o: usize) -> Option<u32> { Some(u32::from_le_bytes(b.get(o..o + 4)?.try_into().ok()?)) }
fn rd64(b: &[u8], o: usize) -> Option<u64> { Some(u64::from_le_bytes(b.get(o..o + 8)?.try_into().ok()?)) }

/// Ist das ein Linux-Programm (ELF x86-64, nicht fuer RostOS gelinkt)?
pub fn is_linux_elf(elf: &[u8]) -> bool {
    if elf.len() < 64 || &elf[0..4] != b"\x7FELF" || elf[4] != 2 || rd16(elf, 18) != Some(0x3E) { return false; }
    let t = rd16(elf, 16).unwrap_or(0);
    let entry = rd64(elf, 24).unwrap_or(0);
    // .rapp: ET_EXEC im RostOS-Programmbereich. Alles andere behandeln wir als Linux.
    !(t == 2 && (USER_BASE..USER_BASE + USER_SIZE).contains(&entry))
}

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

fn init_clock() {
    if EPOCH_AT_BOOT.load(Ordering::Relaxed) != 0 { return; }
    let t = crate::rtc::read();
    // Die Uhr laeuft in Ortszeit (Wien); Linux erwartet UTC -> grob 1 Stunde abziehen
    let days = days_from_civil(t.year as i64, t.month.max(1) as i64, t.day.max(1) as i64);
    let now = days * 86400 + t.hour as i64 * 3600 + t.min as i64 * 60 + t.sec as i64 - 3600;
    let up = crate::idt::ticks() / 1000;
    EPOCH_AT_BOOT.store((now as u64).saturating_sub(up), Ordering::Relaxed);
}

struct Loaded { top: u64, phdr: u64, entry: u64, phnum: u64, phent: u64 }

/// ELF-Abbild an `bias` in den Adressraum laden
fn load_elf(cr3: u64, frames: &mut Vec<u64>, elf: &[u8], bias: u64, limit: u64) -> Result<Loaded, &'static str> {
    let entry0 = rd64(elf, 24).ok_or("ELF kaputt")?;
    let phoff = rd64(elf, 32).ok_or("ELF kaputt")? as usize;
    let phent = rd16(elf, 54).ok_or("ELF kaputt")? as usize;
    let phnum = rd16(elf, 56).ok_or("ELF kaputt")? as usize;
    let mut top = 0u64;
    let mut phdr_addr = 0u64;
    let mut segs: Vec<(u64, u64, u64)> = Vec::new(); // Seitenbereich und Rechte wie bei mprotect
    let mut total = 0u64;
    if phnum > 512 { return Err("ELF kaputt"); }
    for i in 0..phnum {
        let ph = phoff + i * phent;
        let ty = rd32(elf, ph).unwrap_or(0);
        if ty == 6 { phdr_addr = bias.wrapping_add(rd64(elf, ph + 16).unwrap_or(0)); }
        if ty != 1 { continue; }
        let (Some(off), Some(va), Some(filesz), Some(memsz)) = (rd64(elf, ph + 8), rd64(elf, ph + 16), rd64(elf, ph + 32), rd64(elf, ph + 40)) else {
            return Err("ELF kaputt");
        };
        let va = va.wrapping_add(bias);
        // beliebig viele, sich ueberdeckende Teile wuerden den Lader stundenlang beschaeftigen
        total = total.saturating_add(memsz);
        if total > 8 << 30 { return Err("Programm ist zu groß"); }
        if va < USER_BASE || va.checked_add(memsz).map_or(true, |e| e > limit) || filesz > memsz || off.checked_add(filesz).map_or(true, |e| e > elf.len() as u64) {
            return Err("Programmteil außerhalb des erlaubten Bereichs");
        }
        if phdr_addr == 0 && off == 0 { phdr_addr = va + phoff as u64; }
        let mut page = va & !(PAGE - 1);
        while page < va + memsz {
            let phys = memory::map_user_page(cr3, page, frames).ok_or("kein Speicher")?;
            let s = page.max(va);
            let e = (page + PAGE).min(va + filesz);
            if e > s {
                unsafe { core::ptr::copy_nonoverlapping(elf.as_ptr().add((off + (s - va)) as usize), (phys + (s - page)) as *mut u8, (e - s) as usize); }
            }
            page += PAGE;
        }
        top = top.max((va + memsz + PAGE - 1) & !(PAGE - 1));
        let fl = rd32(elf, ph + 4).unwrap_or(0) as u64;
        segs.push((va & !(PAGE - 1), (va + memsz + PAGE - 1) & !(PAGE - 1), (fl >> 2 & 1) | (fl & 2) | (fl & 1) << 2));
    }
    if top == 0 { return Err("Programm ist leer"); }
    // Rechte je Programmteil: Code nie beschreibbar, Daten nie ausfuehrbar. Teilen sich zwei Teile
    // eine Seite, gelten dort beide Rechte
    for &(a, b, prot) in &segs { memory::set_user_prot(cr3, a, b - a, prot); }
    for &(a, b, _) in &segs {
        for page in [a, b.wrapping_sub(PAGE)] {
            let both = segs.iter().filter(|s| s.0 <= page && page < s.1).fold(0, |p, s| p | s.2);
            if both != 0 { memory::set_user_prot(cr3, page, PAGE, both); }
        }
    }
    Ok(Loaded { top, phdr: phdr_addr, entry: entry0.wrapping_add(bias), phnum: phnum as u64, phent: phent as u64 })
}

fn interp_path(elf: &[u8]) -> Option<String> {
    let phoff = rd64(elf, 32)? as usize;
    let phent = rd16(elf, 54)? as usize;
    let phnum = rd16(elf, 56)? as usize;
    for i in 0..phnum {
        let ph = phoff + i * phent;
        if rd32(elf, ph) == Some(3) {
            let off = rd64(elf, ph + 8)? as usize;
            let sz = rd64(elf, ph + 32)? as usize;
            let raw = elf.get(off..off + sz)?;
            let end = raw.iter().position(|&c| c == 0).unwrap_or(raw.len());
            return core::str::from_utf8(&raw[..end]).ok().map(String::from);
        }
    }
    None
}

/// Fertiges Programmabbild (neuer Adressraum mit Programm, Lader und Startstapel)
pub struct Image { cr3: u64, frames: Vec<u64>, entry: u64, rsp: u64, top: u64, mmap_next: u64 }

/// Umgebungsvariablen fuer Programme, die direkt aus dem RostOS-Terminal starten
fn default_env() -> Vec<String> {
    ["PATH=/bin:/usr/bin:/programme", "HOME=/", "USER=rost", "TERM=xterm-256color", "LANG=C.UTF-8", "PWD=/", "PS1=\\[\\e[1;34m\\]\\w\\[\\e[0m\\] $ ", "SHELL=/bin/bash", "DISPLAY=:1", "XDG_RUNTIME_DIR=/run", "WAYLAND_DISPLAY=wayland-0", "LS_COLORS=di=01;34:ln=01;36:ex=01;32:*.tgz=01;31:*.gz=01;31:*.zip=01;31:*.tar=01;31:*.xz=01;31:*.png=01;35:*.jpg=01;35:*.bmp=01;35:*.rnode=01;33:*.rapp=01;32:*.sh=32"]
        .iter().map(|s| String::from(*s)).collect()
}

/// Programmabbild aufbauen. Laeuft im Kernel-Kontext (darf das Dateisystem benutzen).
fn build_image(path: &str, elf: &[u8], args: &[String], env: &[String]) -> Result<Image, String> {
    init_clock();
    if elf.len() < 64 || &elf[0..4] != b"\x7FELF" || elf[4] != 2 || rd16(elf, 18) != Some(0x3E) {
        return Err(String::from("kein Linux-Programm für x86-64"));
    }
    let etype = rd16(elf, 16).ok_or("ELF kaputt")?;
    if etype != 2 && etype != 3 { return Err(String::from("kein ausführbares Linux-Programm")); }
    let entry0 = rd64(elf, 24).ok_or("ELF kaputt")?;
    // ASLR: Programm, Programmlader, mmap-Bereich, brk und Stapel liegen bei jedem Start woanders
    let mut rb = [0u8; 32];
    crate::libc_shim::fill_random(&mut rb);
    let r = |i: usize, n: u64| u32::from_le_bytes([rb[i], rb[i + 1], rb[i + 2], rb[i + 3]]) as u64 % n;
    let bias = if etype == 3 { LOAD_BIAS + r(0, 65536) * PAGE } else { 0 };
    if etype == 2 && !(USER_BASE..MMAP_END).contains(&entry0) {
        return Err(String::from("Programm ist fest an eine niedrige Adresse gebunden (kein PIE) – das unterstützt die Linux-Schicht noch nicht"));
    }
    // Dynamisch gelinkt? Dann den Programmlader (ld-linux) mitladen
    let interp = match interp_path(elf) {
        None => None,
        Some(ip) => match crate::fs::read_shared(&ip) {
            Ok(d) => Some(d),
            Err(_) => return Err(format!("Programmlader {} fehlt (Linux-Bibliotheken nicht installiert)", ip)),
        },
    };
    let mut frames = Vec::new();
    let cr3 = memory::new_address_space(&mut frames).ok_or("kein Speicher")?;
    let main = match load_elf(cr3, &mut frames, elf, bias, BRK_LIMIT) {
        Ok(l) => l,
        Err(e) => { memory::free_frames(&frames); return Err(String::from(e)); }
    };
    let ld_base = BRK_LIMIT + r(4, 1 << 20) * PAGE; // irgendwo in 4 GiB
    let mut mmap_next = ld_base;
    let (start_at, interp_base) = match &interp {
        None => (main.entry, 0),
        Some(ld) => match load_elf(cr3, &mut frames, ld, ld_base, MMAP_END) {
            Ok(l) => { mmap_next = l.top + 16 * PAGE + r(8, 1 << 18) * PAGE; (l.entry, ld_base) }
            Err(e) => { memory::free_frames(&frames); return Err(format!("Programmlader: {}", e)); }
        },
    };
    let fail = |frames: &Vec<u64>, e: &str| -> Result<Image, String> { memory::free_frames(frames); Err(String::from(e)) };
    let mut sp = STACK_TOP - STACK_SIZE;
    while sp < STACK_TOP {
        if !memory::reserve_user_page(cr3, sp, &mut frames, false) { return fail(&frames, "kein Speicher"); }
        sp += PAGE;
    }
    memory::set_user_nx(cr3, STACK_TOP - STACK_SIZE, STACK_SIZE, true);
    // Startstapel wie unter Linux: argc, argv, envp, Hilfsvektor (auxv)
    let mut blob: Vec<u8> = Vec::new();
    let mut argv_off = Vec::new();
    for a in args { argv_off.push(blob.len()); blob.extend_from_slice(a.as_bytes()); blob.push(0); }
    let mut env_off = Vec::new();
    for e in env.iter() { env_off.push(blob.len()); blob.extend_from_slice(e.as_bytes()); blob.push(0); }
    let plat_off = blob.len(); blob.extend_from_slice(b"x86_64\0");
    let exec_off = blob.len(); blob.extend_from_slice(path.as_bytes()); blob.push(0);
    while blob.len() % 16 != 0 { blob.push(0); }
    let rand_off = blob.len();
    let mut rnd = [0u8; 16];
    crate::libc_shim::fill_random(&mut rnd);
    blob.extend_from_slice(&rnd);
    if blob.len() > (STACK_SIZE / 2) as usize { return fail(&frames, "Argumente zu lang"); }
    let blob_addr = (STACK_TOP - 64 - r(12, 512) * 16 - blob.len() as u64) & !15;
    let aux: [(u64, u64); 17] = [
        (3, main.phdr), (4, main.phent), (5, main.phnum), (6, PAGE), (7, interp_base), (8, 0), (9, main.entry),
        (11, 0), (12, 0), (13, 0), (14, 0), (16, 0x178bfbff), (17, 100), (23, 0),
        (25, blob_addr + rand_off as u64), (15, blob_addr + plat_off as u64), (31, blob_addr + exec_off as u64),
    ];
    let mut words: Vec<u64> = Vec::new();
    words.push(args.len() as u64);
    for o in &argv_off { words.push(blob_addr + *o as u64); }
    words.push(0);
    for o in &env_off { words.push(blob_addr + *o as u64); }
    words.push(0);
    for (k, v) in aux.iter() { words.push(*k); words.push(*v); }
    words.push(0); words.push(0);
    let rsp = (blob_addr - words.len() as u64 * 8) & !15;
    let mut wb = Vec::with_capacity(words.len() * 8);
    for w in &words { wb.extend_from_slice(&w.to_le_bytes()); }
    if !memory::write_user(cr3, blob_addr, &blob) || !memory::write_user(cr3, rsp, &wb) {
        return fail(&frames, "Startstapel konnte nicht angelegt werden");
    }
    // brk beginnt mit zufaelligem Abstand hinter dem Programm
    let brk0 = (main.top + r(16, 8192) * PAGE).min(BRK_LIMIT - 0x1000_0000);
    Ok(Image { cr3, frames, entry: start_at, rsp, top: brk0.max(main.top), mmap_next })
}

/// Linux-Programm starten. args[0] = Programmname.
pub fn start(name: &str, path: &str, elf: &[u8], args: &[String], watched: bool) -> Result<u32, String> {
    let img = build_image(path, elf, args, &default_env())?;
    let st = State::new(path, img.top, img.mmap_next);
    proc::register_linux(name, img.cr3, img.frames, img.entry, img.rsp, st, watched).map_err(String::from)
}

// ------------------------------------------------------------------ Hilfen

fn resolve(cwd: &str, p: &str) -> String {
    let full = if p.starts_with('/') { String::from(p) } else if cwd == "/" { format!("/{}", p) } else { format!("{}/{}", cwd, p) };
    let mut parts: Vec<&str> = Vec::new();
    for c in full.split('/') {
        match c { "" | "." => {}, ".." => { parts.pop(); }, c => parts.push(c) }
    }
    if parts.is_empty() { String::from("/") } else { format!("/{}", parts.join("/")) }
}

/// Nullterminierten Text aus dem Programmspeicher lesen
fn cstr(cr3: u64, ptr: u64, max: usize) -> Option<String> {
    let mut v = Vec::new();
    let mut a = ptr;
    while v.len() < max {
        let phys = memory::user_page_phys(cr3, a)?;
        let b = unsafe { *(phys as *const u8) };
        if b == 0 { return String::from_utf8(v).ok(); }
        v.push(b);
        a += 1;
    }
    None
}

/// Zugriff auf den Speicher eines Programms absichern. Im eigenen Systemaufruf lebt es sicher noch.
/// Aus einem Kernel-Task (netzdienst, programmdienst) kann es inzwischen beendet sein, und seine
/// Seiten gehoeren dann schon jemand anderem: also Sperre halten, solange kopiert wird.
fn user_guard(cr3: u64) -> Option<Option<crate::sync::Guard<'static>>> {
    let cur: u64;
    unsafe { core::arch::asm!("mov {}, cr3", out(reg) cur, options(nomem, nostack)) };
    if cur & 0x000F_FFFF_FFFF_F000 == cr3 || proc::LOCK.held_by_me() { return Some(None); }
    let g = proc::LOCK.lock();
    if proc::cr3_live(cr3) { Some(Some(g)) } else { None }
}

const COPY_STEP: usize = 64 * 1024; // so viel am Stueck, dann kurz die Sperre freigeben

fn put(cr3: u64, ptr: u64, data: &[u8]) -> bool {
    for (k, d) in data.chunks(COPY_STEP).enumerate() {
        let Some(_g) = user_guard(cr3) else { return false };
        let Some(a) = ptr.checked_add((k * COPY_STEP) as u64) else { return false };
        if !memory::write_user(cr3, a, d) { return false; }
    }
    true
}

pub(crate) fn get_bytes(cr3: u64, ptr: u64, len: usize) -> Option<Vec<u8>> {
    if ptr.checked_add(len as u64)? > memory::USER_BASE + memory::USER_SIZE { return None; }
    { let _g = user_guard(cr3)?; if !memory::user_range_mapped(cr3, ptr, len as u64) { return None; } }
    // ueber die physischen Seiten lesen: klappt auch aus anderen Tasks (netzdienst)
    if len > 64 << 10 && !enough_ram(len as u64) { return None; }
    let mut v = vec![0u8; len];
    for (k, d) in v.chunks_mut(COPY_STEP).enumerate() {
        let _g = user_guard(cr3)?;
        if !memory::read_user(cr3, ptr + (k * COPY_STEP) as u64, d) { return None; }
    }
    Some(v)
}

fn stat_bytes(size: u64, dir: bool, chr: bool, ino: u64) -> [u8; 144] {
    let mut b = [0u8; 144];
    let mode: u32 = if dir { 0o040755 } else if chr { 0o020620 } else { 0o100644 };
    b[0..8].copy_from_slice(&1u64.to_le_bytes());
    b[8..16].copy_from_slice(&ino.to_le_bytes());
    b[16..24].copy_from_slice(&1u64.to_le_bytes());
    b[24..28].copy_from_slice(&mode.to_le_bytes());
    b[48..56].copy_from_slice(&size.to_le_bytes());
    b[56..64].copy_from_slice(&4096u64.to_le_bytes());
    b[64..72].copy_from_slice(&size.div_ceil(512).to_le_bytes());
    let t = EPOCH_AT_BOOT.load(Ordering::Relaxed);
    for o in [72usize, 88, 104] { b[o..o + 8].copy_from_slice(&t.to_le_bytes()); }
    b
}

/// Dateien, die es nur virtuell gibt (/proc, /etc): Infos ueber RostOS fuer Linux-Programme
fn virtual_file(path: &str) -> Option<Vec<u8>> {
    let t = match path {
        "/proc/mounts" | "/etc/mtab" | "/proc/self/mounts" => String::from("rostfs / rostfs rw 0 0\n"),
        "/proc/cpuinfo" => {
            let n = crate::smp::CPU_COUNT.load(Ordering::Relaxed).max(1);
            let mhz = crate::TPMS.load(Ordering::Relaxed) / 1000;
            let mut o = String::new();
            for i in 0..n { o.push_str(&format!("processor\t: {}\nvendor_id\t: RostOS\nmodel name\t: x86-64 CPU\ncpu MHz\t\t: {}\n\n", i, mhz)); }
            o
        }
        "/proc/meminfo" => {
            let m = memory::stats();
            format!("MemTotal:       {} kB\nMemFree:        {} kB\nMemAvailable:   {} kB\n", m.frames_total * 4, m.frames_free * 4, m.frames_free * 4)
        }
        "/proc/uptime" => { let t = crate::idt::ticks(); format!("{}.{:02} 0.00\n", t / 1000, t % 1000 / 10) }
        "/sys/devices/system/cpu/present" | "/sys/devices/system/cpu/possible" | "/sys/devices/system/cpu/online" => format!("0-{}\n", crate::smp::CPU_COUNT.load(Ordering::Relaxed).max(1) - 1),
        "/proc/filesystems" => String::from("nodev\tproc\nnodev\ttmpfs\n\trostfs\n"),
        "/proc/version" => format!("{} (Linux-Schicht, kein Linux-Kernel)\n", crate::desktop::prefs::VERSION),
        "/etc/os-release" => String::from("NAME=\"RostOS\"\nPRETTY_NAME=\"RostOS 0.8\"\nID=rostos\nVERSION_ID=0.8\nHOME_URL=\"\"\n"),
        "/etc/hostname" => String::from("rostos\n"),
        "/etc/resolv.conf" => {
            let d = crate::net::status().map(|s| s.dns).unwrap_or([0; 4]);
            let d = if d == [0; 4] { [1, 1, 1, 1] } else { d };
            format!("# RostOS (vom Netzwerk)\nnameserver {}.{}.{}.{}\noptions timeout:2 attempts:2\n", d[0], d[1], d[2], d[3])
        }
"/etc/bash.bashrc" => String::from("# RostOS\nalias ls='ls --color=auto'\nalias ll='ls -l --color=auto'\nalias grep='grep --color=auto'\n"),
        "/etc/hosts" => String::from("127.0.0.1 localhost rostos\n"),
        "/etc/nsswitch.conf" => String::from("hosts: files dns\nnetworks: files\n"),
        "/etc/host.conf" => String::from("multi on\n"),
        "/etc/passwd" => String::from("root:x:0:0:root:/:/bin/bash\n"),
        "/etc/group" => String::from("root:x:0:\n"),
        "/etc/shells" => String::from("/bin/sh\n/bin/bash\n/bin/dash\n"),
        _ => return None,
    };
    Some(t.into_bytes())
}

/// O_NONBLOCK ein-/ausschalten (fcntl, ioctl FIONBIO)
fn set_nonblock(id: u32, fd: u64, on: bool) {
    {
        let _g = proc::LOCK.lock();
        if let Some(fl) = st(id).and_then(|s| s.fds.get_mut(fd as usize)).and_then(|e| e.as_mut()) { if matches!(fl.kind, Kind::PipeR(_) | Kind::PipeW(_)) { fl.nonblock = on; } }
    }
    if let Some((si, _)) = sock_of(id, fd) {
        let _g = proc::LOCK.lock();
        if let Some(Some(s)) = socks().get_mut(si) { s.nonblock = on; }
    }
    if let Some(u) = unix_of(id, fd) {
        let _g = proc::LOCK.lock();
        if let Some(Some(x)) = unixs().get_mut(u) { x.nonblock = on; }
    }
    {
        let _g = proc::LOCK.lock();
        if let Some(i) = evobj_idx(id, fd) { if let Some(Some(o)) = evobjs().get_mut(i) { o.nonblock = on; } }
    }
    if let Some((i, true)) = pty_of(id, fd) {
        let _g = proc::LOCK.lock();
        if let Some(Some(t)) = ptys().get_mut(i) { t.mnonblock = on; }
    }
}

/// ioctl FIONREAD: Wie viele Bytes lassen sich sofort lesen?
fn bytes_waiting(id: u32, fd: u64) -> Option<u32> {
    if let Some((_, s)) = sock_of(id, fd) {
        if !s.connected { return Some(0); }
        let mut b = vec![0u8; 65536];
        return Some(crate::net::sock_read_now(s.port, &mut b, true).flatten().unwrap_or(0) as u32);
    }
    let _g = proc::LOCK.lock();
    let fl = st(id)?.fds.get(fd as usize)?.as_ref()?;
    let pi = match fl.kind {
        Kind::File => return Some(fl.data.len().saturating_sub(fl.pos) as u32),
        Kind::PipeR(i) => i,
        Kind::Unix(u) => match unix_rx(u) { Some(i) => i, None => return Some(0) },
        _ => return None,
    };
    Some(pipes().get(pi)?.as_ref()?.buf.len() as u32)
}

/// Dateinummer wird frei: aus den epoll-Listen des Prozesses streichen (unter proc::LOCK)
fn epoll_forget(s: &State, fd: usize) {
    for fl in s.fds.iter().flatten() {
        if let Kind::Epoll(i) = fl.kind { if let Some(Some(o)) = evobjs().get_mut(i) { o.watch.retain(|w| w.fd != fd as i32); } }
    }
}

/// "/proc/self/fd/7" oder "/proc/<eigene Nummer>/fd/7" -> 7
fn own_fd(id: u32, path: &str) -> Option<usize> {
    let r = path.strip_prefix("/proc/")?;
    let (who, r) = r.split_once('/')?;
    if who != "self" && who.parse::<u32>().ok()? != { let _g = proc::LOCK.lock(); tgid(id) } { return None; }
    r.strip_prefix("fd/")?.parse().ok()
}

/// Dateien unter /proc/self und /proc/<Nummer> (laeuft im Dateidienst)
fn proc_file(id: u32, path: &str) -> Option<Vec<u8>> {
    let r = path.strip_prefix("/proc/")?;
    let (who, r) = r.split_once('/')?;
    let _g = proc::LOCK.lock();
    let pid = if who == "self" || who == "thread-self" { tgid(id) } else { who.parse().ok()? };
    let c = cage_id(id);
    if c != 0 && cage_id(pid) != c { return None; }
    let p = proc::find(pid)?;
    let s = p.linux.as_deref()?;
    // /proc/self/task/<Thread>/... wie der Prozess selbst
    let (num, r) = match r.strip_prefix("task/").and_then(|r| r.split_once('/')) { Some((t, r)) => (t.parse().ok()?, r), None => (pid, r) };
    let t = match r {
        // Bereiche, nach denen Programme suchen (glibc: Stapel des Haupt-Threads)
        "maps" | "smaps" => format!("{:x}-{:x} r-xp 00000000 00:01 {} {}\n{:x}-{:x} rw-p 00000000 00:00 0 [heap]\n{:x}-{:x} rw-p 00000000 00:00 0 [stack]\n",
            USER_BASE + 0x40_0000, s.brk_start, ino_of(&s.exe), s.exe, s.brk_start, s.brk.max(s.brk_start + PAGE), STACK_TOP - STACK_SIZE, STACK_TOP),
        "stat" => {
            let pages = p.frames.len();
            format!("{} ({}) S {} {} {} 0 -1 4194304 0 0 0 0 0 0 0 0 20 0 {} 0 100 {} {} 18446744073709551615 0 0 0 0 0 0 0 0 0 0 0 0 17 0 0 0 0 0 0 0 0 0 0 0 0 0 0\n",
                num, p.name, s.parent, s.pgid, s.session, 1 + proc::threads_of(pid).len(), pages as u64 * PAGE, pages)
        }
        "statm" => format!("{0} {0} 0 0 0 {0} 0\n", p.frames.len()),
        "status" => format!("Name:\t{}\nState:\tS (sleeping)\nTgid:\t{}\nPid:\t{}\nPPid:\t{}\nUid:\t0\t0\t0\t0\nGid:\t0\t0\t0\t0\nVmSize:\t{} kB\nVmRSS:\t{} kB\nThreads:\t{}\nSeccomp:\t0\n",
            p.name, pid, num, s.parent, p.frames.len() * 4, p.frames.len() * 4, 1 + proc::threads_of(pid).len()),
        "cmdline" => format!("{}\0", s.exe),
        "comm" => format!("{}\n", p.name),
        "cgroup" => String::from("0::/\n"),
        "mountinfo" => String::from("1 0 0:1 / / rw - rostfs rostfs rw\n"),
        "oom_score_adj" => String::from("0\n"),
        _ => return None,
    };
    Some(t.into_bytes())
}

/// struct statx (256 Byte)
fn statx_bytes(size: u64, dir: bool, chr: bool, ino: u64) -> [u8; 256] {
    let mut b = [0u8; 256];
    let mode: u16 = if dir { 0o040755 } else if chr { 0o020620 } else { 0o100644 };
    b[0..4].copy_from_slice(&0x7FFu32.to_le_bytes()); // stx_mask: Basisangaben
    b[4..8].copy_from_slice(&4096u32.to_le_bytes()); // blksize
    b[16..20].copy_from_slice(&1u32.to_le_bytes()); // nlink
    b[28..30].copy_from_slice(&mode.to_le_bytes());
    b[32..40].copy_from_slice(&ino.to_le_bytes());
    b[40..48].copy_from_slice(&size.to_le_bytes());
    b[48..56].copy_from_slice(&size.div_ceil(512).to_le_bytes());
    let t = EPOCH_AT_BOOT.load(Ordering::Relaxed);
    for o in [64usize, 80, 96, 112] { b[o..o + 8].copy_from_slice(&t.to_le_bytes()); } // atime, btime, ctime, mtime
    b
}

fn ino_of(path: &str) -> u64 { crate::fs::crc32(path.as_bytes()) as u64 + 2 }

fn request(f: &mut Frame, id: u32, cr3: u64, op: Op) {
    { let _g = proc::LOCK.lock(); if let Some(p) = proc::find(id) { p.in_service = true; } }
    let r = Req { pid: id, cr3, write: false, path: String::new(), buf: 0, len: 0, data: Vec::new(), linux: Some(op) };
    sched::block_current_then(f, TaskState::Blocked, move || proc::queue_push(r));
}

fn now_ns() -> u64 { crate::idt::ticks() * 1_000_000 }

// ------------------------------------------------------------------ Systemaufrufe

/// Aus dem Fehler-Handler (#UD): ist das ein `syscall` eines Linux-Programms?
pub fn try_syscall(f: &mut Frame) -> bool {
    let id = sched::current_id();
    let cr3 = {
        let _g = proc::LOCK.lock();
        match proc::find(id) { Some(p) if p.linux.is_some() || p.thread_of != 0 => p.cr3, _ => return false }
    };
    match memory::user_page_phys(cr3, f.rip) {
        Some(a) if (f.rip & 0xFFF) != 0xFFF => {
            let b = unsafe { core::slice::from_raw_parts(a as *const u8, 2) };
            if b != [0x0F, 0x05] { return false; }
        }
        _ => return false,
    }
    // Vor dem Aufruf: Signale zustellen, die waehrend des Rechnens oder eines Dateizugriffs kamen.
    // Der Befehlszeiger steht noch auf `syscall`; nach dem Handler laeuft der Aufruf normal.
    let nr = f.rax;
    let due = {
        let _g = proc::LOCK.lock();
        if let Some(p) = proc::find(id) { p.sys_nr = nr; p.in_service = false; }
        st(id).map_or(false, |s| {
            if let Some((t, m)) = s.mask_back { if t == id { s.sig_mask = m; s.mask_back = None; } }
            s.sig_pending & !s.sig_mask != 0
        })
    };
    if due && nr != 15 && signals_due(f, id, cr3) { return true; }
    f.rip += 2;
    f.rcx = f.rip;
    f.r11 = f.rflags;
    let args = (f.rdi, f.rsi, f.rdx, f.r10);
    syscall(f, id, cr3);
    if sched::current_id() == id && (f.rax as i64) >= 0 { new_fd_flags(id, cr3, nr, args, f.rax); }
    if NTRACE && sched::current_id() == id && (f.rax as i64) < 0 && (f.rax as i64) > -4096 && f.rax != err(EAGAIN) && !matches!(nr, 157 | 3) { dbg(&format!("[{} sys {} = {}]\n", id, nr, f.rax as i64)); }
    let due = { let _g = proc::LOCK.lock(); st(id).map_or(false, |s| s.sig_pending & !s.sig_mask != 0) };
    if due {
        if sched::current_id() != id { interrupt(id); } // kam zwischen Pruefung und Einschlafen
        else if f.cs & 3 == 3 { signals_due(f, id, cr3); }
    }
    true
}

/// So viele Dateien darf ein Programm gleichzeitig offen haben (wie die harte Grenze unter Linux)
const FD_MAX: usize = 4096;
/// Sind alle Dateinummern vergeben? (unter proc::LOCK)
fn fds_full(id: u32) -> bool { st(id).map_or(true, |s| s.fds.iter().filter(|e| e.is_some()).count() + 2 > FD_MAX) }

/// Aufrufe, die neue Dateinummern liefern: *_CLOEXEC uebernehmen (open auf dem Laufwerk und accept
/// machen das selbst, weil sie warten koennen)
fn new_fd_flags(id: u32, cr3: u64, nr: u64, (a0, a1, a2, a3): (u64, u64, u64, u64), ret: u64) {
    let on = match nr {
        2 | 41 | 53 | 283 | 290 | 293 => a1 & 0x80000 != 0,
        291 => a0 & 0x80000 != 0,
        257 | 292 => a2 & 0x80000 != 0,
        319 => a1 & 1 != 0,
        72 => a1 == 1030,
        _ => false,
    };
    if !on { return; }
    let fds = match nr {
        53 | 293 => match get_bytes(cr3, if nr == 53 { a3 } else { a0 }, 8) {
            Some(b) => vec![u32::from_le_bytes(b[0..4].try_into().unwrap()) as usize, u32::from_le_bytes(b[4..8].try_into().unwrap()) as usize],
            None => return,
        },
        _ => vec![ret as usize],
    };
    let _g = proc::LOCK.lock();
    if let Some(s) = st(id) { for fd in fds { if let Some(Some(fl)) = s.fds.get_mut(fd) { fl.cloexec = true; } } }
}

/// Signal als Bit in sigset_t (Signal 1 = Bit 0)
fn sig_bit(sig: u32) -> u64 { 1 << (sig - 1) }

/// Anstehende Signale des laufenden Programms ausfuehren (Handler oder Standardaktion).
/// true = der Registerzustand wurde veraendert
fn signals_due(f: &mut Frame, id: u32, cr3: u64) -> bool {
    let fatal = {
        let _g = proc::LOCK.lock();
        st(id).and_then(|s| loop {
            let ready = s.sig_pending & !s.sig_mask;
            if ready == 0 { break None; }
            let sig = ready.trailing_zeros() + 1;
            let h = s.sig_act[sig as usize].0;
            if h > 1 { break None; }
            s.sig_pending &= !sig_bit(sig);
            if h == 0 && !sig_default_ignore(sig) { break Some(sig); }
        })
    };
    match fatal {
        Some(sig) => { finish(f, id, sig as i32, format!("abgebrochen ({} {})", sig_name(sig), sig)); true }
        None => deliver_pending(f, id, cr3, None),
    }
}

/// Maske nur fuer die Dauer eines wartenden Aufrufs setzen (ppoll, pselect, epoll_pwait, sigsuspend)
fn temp_mask(id: u32, cr3: u64, ptr: u64) -> bool {
    if ptr == 0 { return true; }
    let Some(b) = get_bytes(cr3, ptr, 8) else { return false };
    let set = u64::from_le_bytes(b[0..8].try_into().unwrap()) & !(sig_bit(9) | sig_bit(19));
    let _g = proc::LOCK.lock();
    if let Some(s) = st(id) { s.mask_back = Some((id, s.sig_mask)); s.sig_mask = set; }
    true
}

/// Diese Aufrufe laufen nach einem Handler mit SA_RESTART von selbst weiter (sonst EINTR)
fn restartable(nr: u64, f: &Frame) -> bool {
    match nr {
        0 | 1 | 19 | 20 | 43 | 44 | 45 | 46 | 47 | 61 | 72 | 73 | 247 | 288 => true,
        202 => f.r10 == 0, // futex ohne Zeitlimit
        _ => false,
    }
}

/// Wartenden Aufruf eines Programms abbrechen und das anstehende Signal zustellen.
/// Dateizugriffe werden nicht abgebrochen (wie unter Linux): das Signal kommt gleich danach.
fn interrupt(id: u32) {
    let (mut fr, cr3, nr) = {
        let _g = proc::LOCK.lock();
        let Some(s) = st(id) else { return };
        let ready = s.sig_pending & !s.sig_mask;
        if ready == 0 || s.sig_act[ready.trailing_zeros() as usize + 1].0 <= 1 { return; }
        let Some(p) = proc::find(id) else { return };
        if p.in_service { return; }
        // erst festhalten, dann abmelden: ab hier kann ihn niemand mehr wecken
        let Some(fr) = sched::hold(id) else { return };
        if s.stdin_wait.map_or(false, |w| w.0 == id) { s.stdin_wait = None; }
        s.wait = None;
        futexes().retain(|w| w.2 != id);
        pipes_forget(id);
        (fr, p.cr3, p.sys_nr)
    };
    bump_gen(id); // wartende Auftraege fuer den abgebrochenen Aufruf ungueltig machen
    if !deliver_pending(&mut fr, id, cr3, Some(nr)) { fr.rax = err(4); }
    sched::release_held(id, &fr);
}

/// Eltern, denen SIGCHLD zuzustellen ist (unter proc::LOCK)
static mut CHLDQ: Vec<u32> = Vec::new();
/// Nach on_exit_locked, ohne Sperre: wartende Eltern mit SIGCHLD unterbrechen
pub fn notify_parents() {
    let v: Vec<u32> = { let _g = proc::LOCK.lock(); unsafe { core::mem::take(&mut *core::ptr::addr_of_mut!(CHLDQ)) } };
    for p in v { interrupt(p); }
}

fn syscall(f: &mut Frame, id: u32, cr3: u64) {
    let nr = f.rax;
    if (TRACE && matches!(nr, 56 | 57 | 58 | 59 | 22 | 293 | 13 | 14 | 130 | 7 | 33)) || (NTRACE && !matches!(nr, 9 | 10 | 11 | 12 | 0 | 1 | 202 | 228 | 7 | 232 | 281 | 24)) { dbg(&format!("[{}:{} sys {} ({:#x},{:#x},{:#x})]\n", crate::idt::ticks(), id, nr, f.rdi, f.rsi, f.rdx)); }
    let (a0, a1, a2, a3, a4, a5) = (f.rdi, f.rsi, f.rdx, f.r10, f.r8, f.r9);
    match nr {
        // kill, tkill, tgkill
        62 | 200 | 234 => {
            let (target, sig) = if nr == 234 { (a1 as i32 as i64, a2) } else { (a0 as i32 as i64, a1) };
            if sig > 64 { f.rax = err(EINVAL); return; }
            let me = { let _g = proc::LOCK.lock(); tgid(id) };
            let t = if target == 0 || target == id as i64 { me } else if target < 0 { (-target) as u32 } else { target as u32 };
            let exists = { let _g = proc::LOCK.lock(); st(t).is_some() };
            if !exists { f.rax = err(3); return; } // ESRCH
            // aus dem Kaefig heraus sind fremde Programme unerreichbar
            { let _g = proc::LOCK.lock(); let c = cage_id(me); if c != 0 && cage_id(t) != c { f.rax = err(1); return; } }
            f.rax = 0;
            if sig == 0 { return; }
            if t == me {
                // an sich selbst: beim Verlassen dieses Systemaufrufs zustellen
                let _g = proc::LOCK.lock();
                if let Some(s) = st(id) { s.sig_pending |= sig_bit(sig as u32); s.sig_from[sig as usize] = me; }
            } else {
                send_signal_from(t, sig as u32, me);
            }
        }
        // exit, exit_group
        60 | 231 => {
            let is_thread = { let _g = proc::LOCK.lock(); proc::find(id).map_or(false, |p| p.thread_of != 0) };
            if nr == 231 || !is_thread {
                // geaenderte, noch offene Dateien zuerst sichern (wie Linux: Geschriebenes bleibt erhalten)
                let files: Vec<(String, Arc<Vec<u8>>)> = {
                    let _g = proc::LOCK.lock();
                    st(id).map_or(Vec::new(), |s| s.fds.iter_mut().flatten().filter_map(|fl| fl.unsaved()).collect())
                };
                if !files.is_empty() {
                    f.rip -= 2; // Ende-Aufruf danach noch einmal ausfuehren
                    request(f, id, cr3, Op::FlushExit { files, nr });
                    return;
                }
            }
            if nr == 60 && is_thread {
                // nur dieser Thread endet
                thread_cleanup(id, cr3);
                { let _g = proc::LOCK.lock(); if let Some(p) = proc::find(id) { p.done = Some(String::from("Thread beendet")); } }
                sched::exit_current(f);
                return;
            }
            // ganzer Prozess: alle Threads beenden, dann den Haupt-Thread
            let leader = { let _g = proc::LOCK.lock(); tgid(id) };
            let others: Vec<u32> = { let _g = proc::LOCK.lock(); proc::threads_of(leader).into_iter().chain(core::iter::once(leader)).filter(|&t| t != id).collect() };
            for t in others.iter() { sched::kill(*t); }
            let code = ((a0 as i32) & 0xFF) << 8;
            if is_thread {
                // exit_group aus einem Thread: Status beim Haupt-Thread vermerken
                { let _g = proc::LOCK.lock(); if let Some(s) = st(id) { s.exit_status = code; } }
                thread_cleanup(id, cr3);
                sched::exit_current(f);
                return;
            }
            if a0 as i32 != 0 {
                let name = { let _g = proc::LOCK.lock(); proc::find(id).map(|p| p.name.clone()).unwrap_or_default() };
                crate::klog::log(&format!("Linux: {} (Prozess {}) beendet mit Code {}", name, id, a0 as i32));
            }
            finish(f, id, code, format!("beendet (Code {})", a0 as i32));
        }
        // Fork-Bombe: irgendwann ist Schluss, solange RostOS noch bedienbar ist
        56 | 57 | 58 | 435 if !sched::room_for_task() || !enough_ram(0) => f.rax = err(EAGAIN),
        // zu viele offene Dateien
        2 | 22 | 32 | 41 | 43 | 53 | 85 | 213 | 257 | 283 | 284 | 288 | 290 | 291 | 293 | 319 | 437
            if { let _g = proc::LOCK.lock(); fds_full(id) } => f.rax = err(24),
        // Pipe oder Unix-Socket voll: warten, bis der Leser Platz gemacht hat
        1 | 20 | 44 | 46 if tx_full(id, a0).is_some() => {
            if tx_full(id, a0) == Some(true) || (nr > 20 && (if nr == 44 { a3 } else { a2 }) & 0x40 != 0) { f.rax = err(EAGAIN); return; }
            start_netd();
            add_check(id, Box::new(move || {
                if !alive(id, cr3) { return Some(0); }
                if tx_full(id, a0).is_some() { return None; }
                Some(match (nr, unix_of(id, a0)) {
                    (1, _) => fd_write(id, cr3, a0, a1, a2),
                    (20, _) => writev(id, cr3, a0, a1, a2),
                    (_, Some(u)) => unix_send_call(id, cr3, nr, u, a1, a2),
                    _ => err(EBADF),
                })
            }));
            sched::block_current(f, TaskState::Blocked);
        }
        41..=55 | 288 | 307 if sock_syscall(f, id, cr3, nr, [a0, a1, a2, a3, a4, a5]) => {}
        // read auf timerfd/eventfd: 8-Byte-Zaehler
        0 if evobj_of(id, a0).is_some() => evobj_read(f, id, cr3, a0, a1, a2),
        // epoll_create, epoll_create1
        213 | 291 => f.rax = evobj_new(id, EvKind::Epoll, if nr == 291 { a0 } else { 0 }),
        // epoll_ctl
        233 => f.rax = epoll_ctl(id, cr3, a0, a1, a2, a3),
        // epoll_wait, epoll_pwait, epoll_pwait2
        232 | 281 | 441 => {
            let timeout = if nr == 441 {
                if a3 == 0 { None } else { get_bytes(cr3, a3, 16).map(|b| u64::from_le_bytes(b[0..8].try_into().unwrap()) * 1000 + u64::from_le_bytes(b[8..16].try_into().unwrap()) / 1_000_000) }
            } else if (a3 as i32) < 0 { None } else { Some(a3 as i32 as u64) };
            if nr != 232 && !temp_mask(id, cr3, a4) { f.rax = err(EFAULT); return; }
            epoll_wait(f, id, cr3, a0, a1, a2, timeout);
        }
        // timerfd_create
        283 => f.rax = evobj_new(id, EvKind::Timer, a1),
        // timerfd_settime, timerfd_gettime
        286 => f.rax = timerfd_set(id, cr3, a0, a1, a2, a3),
        287 => f.rax = timerfd_get(id, cr3, a0, a1),
        // eventfd, eventfd2
        284 | 290 => {
            let r = evobj_new(id, EvKind::Event, if nr == 290 { a1 } else { 0 });
            if (r as i64) >= 0 { let _g = proc::LOCK.lock(); if let Some(i) = evobj_idx(id, r) { if let Some(Some(o)) = evobjs().get_mut(i) { o.count = a0; o.semaphore = nr == 290 && a1 & 1 != 0; } } }
            f.rax = r;
        }
        // read
        0 if sock_of(id, a0).is_some() => {
            let (si, s) = sock_of(id, a0).unwrap();
            if !memory::user_range_mapped(cr3, a1, a2) { f.rax = err(EFAULT); return; }
            sock_recv(f, id, cr3, si, s, vec![(a1, a2)], 0, 0, 0, 0);
        }
        19 if sock_of(id, a0).is_some() => {
            let (si, s) = sock_of(id, a0).unwrap();
            match read_iovs(cr3, a1, a2) { Some(v) => sock_recv(f, id, cr3, si, s, v, 0, 0, 0, 0), None => f.rax = err(EFAULT) }
        }
        1 | 20 if sock_of(id, a0).is_some() => {
            let (si, s) = sock_of(id, a0).unwrap();
            let d = if nr == 1 { get_bytes(cr3, a1, a2.min(16 << 20) as usize) } else { read_iovs(cr3, a1, a2).and_then(|v| gather(cr3, &v)) };
            match d { Some(d) => sock_send(f, id, si, s, vec![d], None), None => f.rax = err(EFAULT) }
        }
        // read
        0 => { sched::arm(); match fd_read(id, cr3, a0, a1, a2) {
            Some(r) => { sched::disarm(); f.rax = r }
            None => sched::block_armed(f, TaskState::Blocked),
        } }
        // write
        1 => { f.rax = fd_write(id, cr3, a0, a1, a2); flush_sigq(); }
        // writev
        20 => f.rax = writev(id, cr3, a0, a1, a2),
        // readv
        19 => {
            let mut total = 0u64;
            for k in 0..a2.min(64) {
                let Some(v) = get_bytes(cr3, a1 + k * 16, 16) else { break };
                let (base, len) = (u64::from_le_bytes(v[0..8].try_into().unwrap()), u64::from_le_bytes(v[8..16].try_into().unwrap()));
                let r = fd_read(id, cr3, a0, base, len).unwrap_or(0);
                if (r as i64) <= 0 { break; }
                total += r;
                if r < len { break; }
            }
            f.rax = total;
        }
        // open, openat
        2 | 257 => {
            let (pp, flags, dfd) = if nr == 2 { (a0, a1, -100i64) } else { (a1, a2, a0 as i32 as i64) };
            let Some(p) = cstr(cr3, pp, 4096) else { f.rax = err(EFAULT); return };
            let path = if p == "/proc/self/exe" { exe_of(id) } else {
                match at_path(id, dfd, &p) { Ok(x) => x, Err(e) => { f.rax = err(e); return; } }
            };
            if path == "/dev/ptmx" || path.starts_with("/dev/pts/") {
                f.rax = if cage_of(id).is_some() { err(ENOENT) } else { pty_open(id, &path, flags) };
                return;
            }
            // /proc/self/fd/N oeffnen: dieselbe Datei unter neuer Nummer (z. B. nur zum Lesen)
            if let Some(n) = own_fd(id, &path) {
                let _g = proc::LOCK.lock();
                let Some(s) = st(id) else { f.rax = err(EBADF); return };
                let Some(mut c) = s.fds.get(n).and_then(|e| e.as_ref()).map(dup_file) else { f.rax = err(ENOENT); return };
                // eigene Position, gleicher Inhalt
                let ino = c.ino.clone();
                c.desc = Desc::of(ino);
                c.writable = flags & 3 != 0;
                // im Kaefig: so darf aus "nur lesen" kein "schreiben" werden
                if c.writable && c.path.starts_with('/') && s.cage.as_ref().map_or(false, |k| !k.writes(&c.path)) { f.rax = err(13); return; }
                f.rax = add_fd_file(id, c).map_or(err(24), |fd| fd as u64);
                return;
            }
            let dev = match path.as_str() {
                "/dev/null" => Some(Kind::Null),
                "/dev/tty" => Some(Kind::Stderr),
                "/dev/zero" => Some(Kind::Zero),
                "/dev/urandom" | "/dev/random" => Some(Kind::Random),
                _ => None,
            };
            if let Some(kind) = dev {
                let _g = proc::LOCK.lock();
                let Some(s) = st(id) else { f.rax = err(EBADF); return };
                let fd = s.fds.iter().position(|e| e.is_none()).unwrap_or(s.fds.len());
                if fd == s.fds.len() { s.fds.push(None); }
                s.fds[fd] = Some(OpenFile::std(kind));
                f.rax = fd as u64;
                return;
            }
            request(f, id, cr3, Op::Open { path, flags, dirfd_ok: true });
        }
        // close
        3 => {
            let mut wakes = Vec::new();
            let flush = {
                let _g = proc::LOCK.lock();
                if let Some(s) = st(id) { epoll_forget(s, a0 as usize); }
                match st(id).and_then(|s| s.fds.get_mut(a0 as usize)).and_then(|e| e.take()) {
                    Some(mut fl) => {
                        // POSIX: schliesst ein Prozess eine Datei, sind alle seine fcntl-Sperren darauf weg
                        let me = tgid(id) as u64;
                        fl.locks.retain(|l| l.kind != 0 || l.owner != me);
                        close_file(&fl, &mut wakes);
                        fl.unsaved()
                    }
                    None => { f.rax = err(EBADF); return; }
                }
            };
            for (p, n) in wakes { sched::wake(p, n); }
            match flush { Some((path, data)) => request(f, id, cr3, Op::Flush { path, data }), None => f.rax = 0 }
        }
        // stat, lstat, newfstatat
        4 | 6 | 262 => {
            let (pp, buf, flags) = if nr == 262 { (a1, a2, a3) } else { (a0, a1, 0) };
            if nr == 262 && flags & 0x1000 != 0 {
                // AT_EMPTY_PATH: wie fstat
                f.rax = fstat(id, cr3, a0, buf);
                return;
            }
            let Some(p) = cstr(cr3, pp, 4096) else { f.rax = err(EFAULT); return };
            if p.is_empty() { f.rax = fstat(id, cr3, a0, buf); return; }
            if !memory::user_range_mapped(cr3, buf, 144) { f.rax = err(EFAULT); return; }
            let dfd = if nr == 262 { a0 as i32 as i64 } else { -100 };
            let path = if p == "/proc/self/exe" { exe_of(id) } else {
                match at_path(id, dfd, &p) { Ok(x) => x, Err(e) => { f.rax = err(e); return; } }
            };
            request(f, id, cr3, Op::Stat { path, buf });
        }
        // fstat
        5 => f.rax = fstat(id, cr3, a0, a1),
        // lseek
        8 => {
            let _g = proc::LOCK.lock();
            f.rax = match st(id).and_then(|s| s.fds.get_mut(a0 as usize)).and_then(|e| e.as_mut()) {
                None => err(EBADF),
                Some(fl) if !matches!(fl.kind, Kind::File | Kind::Dir) => err(ESPIPE),
                Some(fl) => {
                    let base = match a2 { 0 => 0i64, 1 => fl.pos as i64, 2 => fl.data.len() as i64, _ => -1 };
                    let np = base + a1 as i64;
                    if base < 0 || np < 0 { err(EINVAL) } else { fl.pos = np as usize; np as u64 }
                }
            };
        }
        // mmap
        9 => f.rax = mmap(id, cr3, a0, a1, a2, a3, a4, f.r9),
        // ftruncate: Datei kuerzen oder verlaengern (mit Groessengrenze)
        77 => {
            let _g = proc::LOCK.lock();
            f.rax = match st(id).and_then(|s| s.fds.get_mut(a0 as usize)).and_then(|e| e.as_mut()) {
                Some(fl) if matches!(fl.kind, Kind::File) && fl.writable => {
                    let n = a1 as usize;
                    if a1 as i64 > MAX_FILE as i64 || (a1 as i64) < 0 { err(27) }
                    else { match own_data(fl, n) { Some(d) => { d.resize(n, 0); fl.dirty = true; 0 } None => err(ENOMEM) } }
                }
                Some(fl) => match fl.kind { Kind::Shm(i) => shm_resize(i, a1), _ => err(EINVAL) },
                None => err(EBADF),
            };
        }
        // fallocate (memfd: Groesse sicherstellen)
        285 => {
            let _g = proc::LOCK.lock();
            f.rax = match st(id).and_then(|s| s.fds.get(a0 as usize)).and_then(|e| e.as_ref()).map(|fl| fl.kind.clone()) {
                Some(Kind::Shm(i)) => {
                    let want = a2.saturating_add(a3);
                    let cur = shms().get(i).and_then(|m| m.as_ref()).map_or(0, |m| m.size as u64);
                    if want > cur { shm_resize(i, want) } else { 0 }
                }
                Some(_) => 0,
                None => err(EBADF),
            };
        }
        // memfd_create: anonyme Datei im Speicher (geteilter Speicher, z. B. Wayland-Puffer)
        319 => {
            let _g = proc::LOCK.lock();
            let v = shms();
            let i = v.iter().position(|e| e.is_none()).unwrap_or(v.len());
            if i == v.len() { v.push(None); }
            v[i] = Some(Shm { pages: Vec::new(), size: 0, refs: 1, maps: 0 });
            f.rax = match add_fd(id, Kind::Shm(i), "/memfd") { Some(fd) => fd as u64, None => { shms()[i] = None; err(EBADF) } };
        }
        // mprotect: Ausfuehrungsrecht setzen oder entziehen
        10 => {
            if a0 & (PAGE - 1) != 0 { f.rax = err(EINVAL); return; }
            if a0 < USER_BASE || a1 > memory::USER_SIZE || a0 + a1 > USER_BASE + USER_SIZE { f.rax = err(ENOMEM); return; }
            let len = (a1 + PAGE - 1) & !(PAGE - 1);
            if a2 != 0 {
                let _g = proc::LOCK.lock();
                if let Some(p) = proc::find(tgid(id)) {
                    let hit = p.linux.as_deref().map_or(false, |s| s.big.iter().any(|&(b, l)| a0 >= b && a0 + len <= b + l));
                    if hit {
                        if len > 16 << 30 { f.rax = err(ENOMEM); return; }
                        let mut v = a0;
                        while v < a0 + len {
                            if !memory::user_reserved(cr3, v) && !memory::reserve_user_page(cr3, v, &mut p.frames, false) { f.rax = err(ENOMEM); return; }
                            v += PAGE;
                        }
                    }
                }
            }
            // Schreiben erlaubt: eigene Kopie der geteilten Bibliotheksseiten
            if a2 & 2 != 0 && !memory::cow_cache(cr3, a0, len) { f.rax = err(ENOMEM); return; }
            memory::set_user_prot(cr3, a0, len, a2);
            f.rax = 0;
        }
        // madvise: DONTNEED/FREE geben Speicher zurueck (danach wieder Nullen)
        28 => {
            if a0 & (PAGE - 1) != 0 { f.rax = err(EINVAL); return; }
            if a1 > memory::USER_SIZE { f.rax = err(ENOMEM); return; }
            if a2 == 4 { memory::discard_user(cr3, a0, (a1 + PAGE - 1) & !(PAGE - 1)); }
            f.rax = 0;
        }
        // msync, mlock...
        26 | 149 | 150 => f.rax = 0,
        // munmap
        11 => {
            if a0 & (PAGE - 1) != 0 || a1 == 0 || a1 > memory::USER_SIZE { f.rax = err(EINVAL); return; }
            let len = (a1 + PAGE - 1) & !(PAGE - 1);
            memory::unmap_user(cr3, a0, len);
            { let _g = proc::LOCK.lock(); if let Some(s) = st(id) { shm_unmap(s, a0, a0.saturating_add(len)); } }
            // Adressbereich fuer spaetere mmap merken (nur im mmap-Bereich)
            if a0 >= BRK_LIMIT && a0.saturating_add(len) <= MMAP_END {
                let _g = proc::LOCK.lock();
                if let Some(s) = st(tgid(id)) { if s.free_pending.len() < 8192 { s.free_pending.push((a0, len, crate::idt::ticks())); } }
            }
            f.rax = 0;
        }
        // mremap
        25 => f.rax = mremap(id, cr3, a0, a1, a2, a3, a4),
        // brk
        12 => f.rax = brk(id, cr3, a0),
        // rt_sigaction, rt_sigprocmask, sigaltstack, rt_sigreturn
        13 => {
            let sig = a0 as usize;
            if sig == 0 || sig > 64 { f.rax = err(EINVAL); return; }
            let _g = proc::LOCK.lock();
            let Some(s) = st(id) else { f.rax = err(EINVAL); return };
            if a2 != 0 {
                let (h, fl, r, m) = s.sig_act[sig];
                let mut b = [0u8; 32];
                b[0..8].copy_from_slice(&h.to_le_bytes()); b[8..16].copy_from_slice(&fl.to_le_bytes());
                b[16..24].copy_from_slice(&r.to_le_bytes()); b[24..32].copy_from_slice(&m.to_le_bytes());
                if !put(cr3, a2, &b) { f.rax = err(EFAULT); return; }
            }
            if a1 != 0 {
                if sig == 9 || sig == 19 { f.rax = err(EINVAL); return; } // SIGKILL/SIGSTOP nicht aenderbar
                let Some(b) = get_bytes(cr3, a1, 32) else { f.rax = err(EFAULT); return };
                let r = |o: usize| u64::from_le_bytes(b[o..o + 8].try_into().unwrap());
                s.sig_act[sig] = (r(0), r(8), r(16), r(24));
            }
            f.rax = 0;
        }
        // rt_sigprocmask(how, set, oldset)
        14 => {
            let _g = proc::LOCK.lock();
            let Some(s) = st(id) else { f.rax = err(EINVAL); return };
            if a2 != 0 && !put(cr3, a2, &s.sig_mask.to_le_bytes()) { f.rax = err(EFAULT); return; }
            if a1 != 0 {
                let Some(b) = get_bytes(cr3, a1, 8) else { f.rax = err(EFAULT); return };
                let set = u64::from_le_bytes(b[0..8].try_into().unwrap()) & !((1 << 8) | (1 << 18)); // KILL/STOP nie sperren
                s.sig_mask = match a0 { 0 => s.sig_mask | set, 1 => s.sig_mask & !set, 2 => set, _ => { f.rax = err(EINVAL); return; } };
            }
            f.rax = 0;
        }
        // rt_sigpending
        127 => {
            let v = { let _g = proc::LOCK.lock(); st(id).map_or(0, |s| s.sig_pending & s.sig_mask) };
            f.rax = if put(cr3, a0, &v.to_le_bytes()) { 0 } else { err(EFAULT) };
        }
        // pause, rt_sigsuspend(maske): warten, bis ein Signal-Handler gelaufen ist
        34 | 130 => {
            if nr == 130 && !temp_mask(id, cr3, a0) { f.rax = err(EFAULT); return; }
            f.rax = err(4);
            sched::block_current(f, TaskState::Blocked);
        }
        // sigaltstack
        131 => { if a1 != 0 { put(cr3, a1, &[0u8; 24]); } f.rax = 0; }
        // rt_sigreturn: Zustand vor dem Signal-Handler wiederherstellen
        15 => { sigreturn(f, id, cr3); return; }
        // ioctl
        16 if pty_of(id, a0).is_some() => { let (i, m) = pty_of(id, a0).unwrap(); f.rax = pty_ioctl(id, cr3, i, m, a1, a2); }
        16 => {
            let is_tty = { let _g = proc::LOCK.lock(); st(id).and_then(|s| s.fds.get(a0 as usize)).and_then(|e| e.as_ref()).map_or(false, |fl| matches!(fl.kind, Kind::Stdin | Kind::Stdout | Kind::Stderr)) };
            f.rax = match a1 {
                0x541B => match bytes_waiting(id, a0) { Some(n) => if put(cr3, a2, &n.to_le_bytes()) { 0 } else { err(EFAULT) }, None => err(ENOTTY) }, // FIONREAD
                0x5421 => match get_bytes(cr3, a2, 4) { Some(b) => { set_nonblock(id, a0, b != [0, 0, 0, 0]); 0 } None => err(EFAULT) }, // FIONBIO
                0x5450 | 0x5451 => { // FIONCLEX, FIOCLEX
                    let _g = proc::LOCK.lock();
                    match st(id).and_then(|s| s.fds.get_mut(a0 as usize)).and_then(|e| e.as_mut()) { Some(fl) => { fl.cloexec = a1 == 0x5451; 0 } None => err(EBADF) }
                }
                0x5401 if is_tty => { // TCGETS: struct termios des Kernels (36 Byte)
                    let mut t = [0u8; 36];
                    t[0..4].copy_from_slice(&0x500u32.to_le_bytes());   // ICRNL|IXON
                    t[4..8].copy_from_slice(&0x5u32.to_le_bytes());     // OPOST|ONLCR
                    t[8..12].copy_from_slice(&0xBFu32.to_le_bytes());   // CS8|CREAD|B38400
                    t[12..16].copy_from_slice(&0x8A3Bu32.to_le_bytes()); // ISIG|ICANON|ECHO...
                    if a2 != 0 && !put(cr3, a2, &t) { err(EFAULT) } else { 0 }
                }
                0x5413 if is_tty => { // TIOCGWINSZ: 30 Zeilen, 100 Spalten
                    let mut w = [0u8; 8];
                    w[0..2].copy_from_slice(&30u16.to_le_bytes());
                    w[2..4].copy_from_slice(&100u16.to_le_bytes());
                    if put(cr3, a2, &w) { 0 } else { err(EFAULT) }
                }
                0x5402..=0x5404 if is_tty => 0,
                0x540F if is_tty => { let l = { let _g = proc::LOCK.lock(); leader(id) }; if put(cr3, a2, &(l as u32).to_le_bytes()) { 0 } else { err(EFAULT) } }
                0x5410 if is_tty => 0,
                _ => err(ENOTTY),
            };
        }
        // pread64
        17 => f.rax = pread(id, cr3, a0, a1, a2, a3),
        // pwrite64: schreiben an fester Stelle, ohne die Position zu aendern (Datenbanken)
        18 => f.rax = pwrite(id, cr3, a0, a1, a2, a3),
        // preadv, pwritev (auch v2; Flags sind nur Hinweise)
        295 | 296 | 327 | 328 => {
            let Some(v) = read_iovs(cr3, a1, a2) else { f.rax = err(EFAULT); return };
            let rd = nr == 295 || nr == 327;
            // v2 mit Versatz -1: an der aktuellen Position
            let cur = nr >= 327 && a3 as i64 == -1;
            let (mut total, mut res) = (0u64, 0u64);
            for (base, len) in v {
                if len == 0 { continue; }
                let r = match (rd, cur) {
                    (true, true) => fd_read(id, cr3, a0, base, len).unwrap_or(0),
                    (false, true) => fd_write(id, cr3, a0, base, len),
                    (true, false) => pread(id, cr3, a0, base, len, a3 + total),
                    (false, false) => pwrite(id, cr3, a0, base, len, a3 + total),
                };
                if (r as i64) < 0 { res = r; break; }
                total += r;
                if r < len { break; }
            }
            f.rax = if total == 0 { res } else { total };
        }
        // access, faccessat, faccessat2
        21 | 269 | 439 => {
            let pp = if nr == 21 { a0 } else { a1 };
            let Some(p) = cstr(cr3, pp, 4096) else { f.rax = err(EFAULT); return };
            let path = match at_path(id, if nr == 21 { -100 } else { a0 as i32 as i64 }, &p) { Ok(x) => x, Err(e) => { f.rax = err(e); return; } };
            request(f, id, cr3, Op::Stat { path, buf: 0 });
        }
        // sched_yield
        24 => { f.rax = 0; sched::schedule(f, true); }
        // dup, dup2, dup3
        32 | 33 | 292 => {
            let mut wakes = Vec::new();
            let mut save = None;
            {
                let _g = proc::LOCK.lock();
                f.rax = match st(id) {
                    None => err(EBADF),
                    Some(s) => match s.fds.get(a0 as usize).and_then(|e| e.as_ref()) {
                        None => err(EBADF),
                        Some(fl) => {
                            let mut copy = dup_file(fl);
                            copy.cloexec = nr == 292 && a2 & 0x80000 != 0;
                            let target = if nr == 32 { s.fds.iter().position(|e| e.is_none()).unwrap_or(s.fds.len()) } else { a1 as usize };
                            if target >= FD_MAX { close_file(&copy, &mut wakes); err(EBADF) }
                            else if nr != 32 && target == a0 as usize { close_file(&copy, &mut wakes); target as u64 }
                            else {
                                while s.fds.len() <= target { s.fds.push(None); }
                                if s.fds[target].is_some() { epoll_forget(s, target); }
                                if let Some(mut old) = s.fds[target].take() {
                                    // Geschriebenes nicht verlieren (sh: echo ... >> datei)
                                    save = old.unsaved();
                                    close_file(&old, &mut wakes);
                                }
                                s.fds[target] = Some(copy);
                                target as u64
                            }
                        }
                    },
                };
            }
            for (p, n) in wakes { sched::wake(p, n); }
            if let Some(file) = save { let nr = f.rax; request(f, id, cr3, Op::FlushExit { files: vec![file], nr }); }
        }
        // close_range(von, bis, flags)
        436 => {
            let (mut wakes, mut files) = (Vec::new(), Vec::new());
            {
                let _g = proc::LOCK.lock();
                let Some(s) = st(id) else { f.rax = err(EBADF); return };
                if a0 > a1 { f.rax = err(EINVAL); return; }
                if a2 & 4 == 0 { for k in a0..a1.saturating_add(1).min(s.fds.len() as u64) { if s.fds[k as usize].is_some() { epoll_forget(s, k as usize); } } }
                for e in s.fds.iter_mut().skip(a0 as usize).take((a1 - a0).min(4096) as usize + 1) {
                    if a2 & 4 != 0 { if let Some(fl) = e { fl.cloexec = true; } continue; }
                    let Some(mut fl) = e.take() else { continue };
                    files.extend(fl.unsaved());
                    close_file(&fl, &mut wakes);
                }
            }
            for (p, n) in wakes { sched::wake(p, n); }
            f.rax = 0;
            if !files.is_empty() { request(f, id, cr3, Op::FlushExit { files, nr: 0 }); }
        }
        // pipe, pipe2
        22 | 293 => {
            let _g = proc::LOCK.lock();
            let Some(s) = st(id) else { f.rax = err(EBADF); return };
            let pi = match pipes().iter().position(|p| p.is_none()) { Some(i) => i, None => { pipes().push(None); pipes().len() - 1 } };
            pipes()[pi] = Some(Pipe { buf: VecDeque::new(), readers: 1, writers: 1, wait: VecDeque::new(), fds: VecDeque::new(), rpos: 0, msgs: None });
            let mut fdv = [0usize; 2];
            for (k, kind) in [Kind::PipeR(pi), Kind::PipeW(pi)].into_iter().enumerate() {
                let fd = s.fds.iter().position(|e| e.is_none()).unwrap_or(s.fds.len());
                if fd == s.fds.len() { s.fds.push(None); }
                let mut fl = OpenFile::std(kind);
                fl.nonblock = nr == 293 && a1 & 0x800 != 0;
                s.fds[fd] = Some(fl);
                fdv[k] = fd;
            }
            let mut b = [0u8; 8];
            b[0..4].copy_from_slice(&(fdv[0] as u32).to_le_bytes());
            b[4..8].copy_from_slice(&(fdv[1] as u32).to_le_bytes());
            f.rax = if put(cr3, a0, &b) { 0 } else { err(EFAULT) };
        }
        // clone, fork, vfork
        56 => {
            if a0 & 0x100 != 0 && a0 & 0x4000 == 0 { clone_thread(f, id, cr3, a0, a1, a2, a3, a4); }
            else { fork(f, id, cr3, a0, a1, a2, a3, a4); }
        }
        57 => fork(f, id, cr3, 17, 0, 0, 0, 0),
        58 => fork(f, id, cr3, 0x4111, 0, 0, 0, 0),
        // execve
        59 => {
            let Some(p) = cstr(cr3, a0, 4096) else { f.rax = err(EFAULT); return };
            let mut list = |ptr: u64| -> Option<Vec<String>> {
                let mut v = Vec::new();
                if ptr == 0 { return Some(v); }
                for k in 0..4096u64 {
                    let w = get_bytes(cr3, ptr + k * 8, 8)?;
                    let a = u64::from_le_bytes(w.try_into().ok()?);
                    if a == 0 { break; }
                    v.push(cstr(cr3, a, 128 * 1024)?);
                }
                Some(v)
            };
            let (Some(argv), Some(envp)) = (list(a1), list(a2)) else { f.rax = err(EFAULT); return };
            // Browser starten so ihre eigenen Unterprozesse
            let path = if p == "/proc/self/exe" { exe_of(id) } else { resolve(&cwd_of(id), &p) };
            request(f, id, cr3, Op::Exec { path, argv, envp });
        }
        // waitid(Art, Nummer, siginfo, Optionen): nur beendete Kinder (WEXITED)
        247 => {
            let pid = match a0 { 0 => -1, 1 => a1 as i32 as i64, _ => { f.rax = err(EINVAL); return; } };
            if a3 & 4 == 0 { f.rax = err(EINVAL); return; }
            let (keep, nohang) = (a3 & 0x100_0000 != 0, a3 & 1 != 0);
            if let Some(r) = waitid_try(id, cr3, pid, a2, keep, nohang) { f.rax = r; return; }
            start_netd();
            add_check(id, Box::new(move || if alive(id, cr3) { waitid_try(id, cr3, pid, a2, keep, false) } else { Some(0) }));
            sched::block_current(f, TaskState::Blocked);
        }
        // wait4
        61 => wait4(f, id, cr3, a0 as i32 as i64, a1, a2),
        // poll, ppoll
        7 | 271 => {
            let n = a1.min(1024);
            let mut entries = Vec::new();
            for k in 0..n {
                let Some(b) = get_bytes(cr3, a0 + k * 8, 8) else { f.rax = err(EFAULT); return };
                entries.push((i32::from_le_bytes([b[0], b[1], b[2], b[3]]), u16::from_le_bytes([b[4], b[5]])));
            }
            let timeout = if nr == 7 {
                if (a2 as i32) < 0 { None } else { Some(a2 as i32 as u64) }
            } else if a2 == 0 { None } else {
                get_bytes(cr3, a2, 16).map(|b| u64::from_le_bytes(b[0..8].try_into().unwrap()).min(86_400) * 1000 + u64::from_le_bytes(b[8..16].try_into().unwrap()) / 1_000_000)
            };
            if nr == 271 && !temp_mask(id, cr3, a3) { f.rax = err(EFAULT); return; }
            do_poll(f, id, cr3, entries, timeout, PollOut::Poll(a0));
        }
        // select, pselect6
        23 | 270 => {
            let n = a0.min(1024);
            let bytes = ((n + 63) / 64 * 8) as usize;
            let rd = if a1 != 0 { get_bytes(cr3, a1, bytes) } else { None }.unwrap_or_else(|| vec![0; bytes]);
            let wr = if a2 != 0 { get_bytes(cr3, a2, bytes) } else { None }.unwrap_or_else(|| vec![0; bytes]);
            let mut entries = Vec::new();
            for fd in 0..n as usize {
                let bit = 1u8 << (fd % 8);
                entries.push((if rd[fd / 8] & bit != 0 { fd as i32 } else { -1 }, 1u16));
                entries.push((if wr[fd / 8] & bit != 0 { fd as i32 } else { -1 }, 4u16));
            }
            let timeout = if a4 == 0 { None } else {
                get_bytes(cr3, a4, 16).map(|b| {
                    let sec = u64::from_le_bytes(b[0..8].try_into().unwrap()).min(86_400);
                    let sub = u64::from_le_bytes(b[8..16].try_into().unwrap());
                    sec * 1000 + if nr == 23 { sub / 1000 } else { sub / 1_000_000 }
                })
            };
            if nr == 270 && a5 != 0 {
                let ok = get_bytes(cr3, a5, 8).map_or(false, |b| temp_mask(id, cr3, u64::from_le_bytes(b[0..8].try_into().unwrap())));
                if !ok { f.rax = err(EFAULT); return; }
            }
            do_poll(f, id, cr3, entries, timeout, PollOut::Select { n, rd: a1, wr: a2, ex: a3 });
        }
        // getrusage (Rechenzeit), times
        98 | 100 => {
            let ids = { let _g = proc::LOCK.lock(); let t = tgid(id); let mut v = proc::threads_of(t); v.push(t); v };
            let own = sched::cpu_ms(&ids) + { let _g = proc::LOCK.lock(); st(tgid(id)).map_or(0, |s| s.thread_cpu) };
            let kids = { let _g = proc::LOCK.lock(); st(id).map_or(0, |s| s.child_cpu) };
            if nr == 98 {
                let ms = match a0 as i64 { -1 => kids, 1 => sched::cpu_ms(&[id]), _ => own };
                let mut b = [0u8; 144];
                b[0..8].copy_from_slice(&(ms / 1000).to_le_bytes());
                b[8..16].copy_from_slice(&(ms % 1000 * 1000).to_le_bytes());
                if a1 != 0 { put(cr3, a1, &b); }
                f.rax = 0;
            } else {
                let mut b = [0u8; 32];
                b[0..8].copy_from_slice(&(own / 10).to_le_bytes());
                b[16..24].copy_from_slice(&(kids / 10).to_le_bytes());
                if a0 != 0 { put(cr3, a0, &b); }
                f.rax = crate::idt::ticks() / 10;
            }
        }
        // fsync, fdatasync: geaenderten Inhalt jetzt auf das Laufwerk schreiben
        74 | 75 => {
            let todo = {
                let _g = proc::LOCK.lock();
                match st(id).and_then(|s| s.fds.get_mut(a0 as usize)).and_then(|e| e.as_mut()) {
                    None => { f.rax = err(EBADF); return; }
                    Some(fl) => fl.unsaved(),
                }
            };
            request(f, id, cr3, Op::Sync(todo));
        }
        // sync, syncfs
        162 | 306 => request(f, id, cr3, Op::Sync(None)),
        // nanosleep, clock_nanosleep
        35 | 230 => {
            let ts = if nr == 35 { a0 } else { a2 };
            match get_bytes(cr3, ts, 16) {
                None => f.rax = err(EFAULT),
                Some(b) => {
                    let s = u64::from_le_bytes(b[0..8].try_into().unwrap());
                    let ns = u64::from_le_bytes(b[8..16].try_into().unwrap());
                    let ms = (s.min(86_400) * 1000 + ns / 1_000_000).max(1);
                    f.rax = 0;
                    sched::block_current(f, TaskState::Sleeping(crate::idt::ticks() + ms * crate::idt::TIMER_HZ / 1000));
                }
            }
        }
        // getpid, gettid
        39 => { let _g = proc::LOCK.lock(); f.rax = tgid(id) as u64; }
        186 => f.rax = id as u64,
        110 => { let _g = proc::LOCK.lock(); f.rax = st(id).map_or(1, |s| if s.parent != 0 { s.parent as u64 } else { 1 }); }
        // uname
        63 => {
            let mut b = [0u8; 390];
            for (k, s) in ["Linux", "rostos", "6.8.0-rostos", "#1 RostOS-Linux-Schicht", "x86_64", "(none)"].iter().enumerate() {
                b[k * 65..k * 65 + s.len()].copy_from_slice(s.as_bytes());
            }
            f.rax = if put(cr3, a0, &b) { 0 } else { err(EFAULT) };
        }
        // fcntl
        // fcntl-Sperren: F_GETLK, F_SETLK, F_SETLKW und dasselbe je geoeffneter Datei (OFD)
        72 if matches!(a1, 5..=7 | 36..=38) => {
            let (kind, cmd) = if a1 >= 36 { (1, a1 - 31) } else { (0, a1) };
            let Some(mut b) = get_bytes(cr3, a2, 32) else { f.rax = err(EFAULT); return };
            let what = u16::from_le_bytes([b[0], b[1]]);
            let num = |o: usize| i64::from_le_bytes(b[o..o + 8].try_into().unwrap());
            let (off, len) = (num(8), num(16));
            let base = {
                let _g = proc::LOCK.lock();
                let Some(fl) = st(id).and_then(|s| s.fds.get(a0 as usize)).and_then(|e| e.as_ref()) else { f.rax = err(EBADF); return };
                match u16::from_le_bytes([b[2], b[3]]) { 0 => 0, 1 => fl.pos as i64, 2 => fl.data.len() as i64, _ => -1 }
            };
            let from = base.saturating_add(off);
            let (from, to) = if len < 0 { (from.saturating_add(len), from) } else { (from, if len == 0 { i64::MAX } else { from.saturating_add(len) }) };
            if base < 0 || from < 0 || what > 2 { f.rax = err(EINVAL); return; }
            let range = (from as u64, to as u64);
            if cmd == 5 {
                let _g = proc::LOCK.lock();
                let me = tgid(id) as u64;
                let Some(fl) = st(id).and_then(|s| s.fds.get_mut(a0 as usize)).and_then(|e| e.as_mut()) else { f.rax = err(EBADF); return };
                let owner = if kind == 0 { me } else { Arc::as_ptr(&fl.desc.0) as *const u8 as u64 };
                match lock_conflict(fl, &FileLock { kind, owner, start: range.0, end: range.1, write: what == 1 }) {
                    None => b[0..2].copy_from_slice(&2u16.to_le_bytes()), // F_UNLCK: frei
                    Some(l) => {
                        b[0..2].copy_from_slice(&(l.write as u16).to_le_bytes());
                        b[2..4].copy_from_slice(&0u16.to_le_bytes());
                        b[8..16].copy_from_slice(&l.start.to_le_bytes());
                        b[16..24].copy_from_slice(&(if l.end == i64::MAX as u64 { 0 } else { l.end - l.start }).to_le_bytes());
                        b[24..28].copy_from_slice(&(if l.kind == 0 { l.owner as i32 } else { -1 }).to_le_bytes());
                    }
                }
                f.rax = if put(cr3, a2, &b) { 0 } else { err(EFAULT) };
                return;
            }
            lock_wait(f, id, cr3, a0, kind, range, what, cmd == 7);
        }
        // flock
        73 => {
            let what = match a1 & 0xB { 1 => 0, 2 => 1, 8 => 2, _ => { f.rax = err(EINVAL); return; } };
            lock_wait(f, id, cr3, a0, 2, (0, i64::MAX as u64), what, a1 & 4 == 0);
        }
        72 => f.rax = match a1 {
            0 | 1030 => { // F_DUPFD: freie Nummer ab a2
                let _g = proc::LOCK.lock();
                match st(id) {
                    Some(s) => match s.fds.get(a0 as usize).and_then(|e| e.as_ref()).map(dup_file) {
                        Some(copy) => {
                            let mut t = a2.min(FD_MAX as u64) as usize;
                            while t < s.fds.len() && s.fds[t].is_some() { t += 1; }
                            if t >= FD_MAX { close_file(&copy, &mut Vec::new()); err(24) } else {
                                while s.fds.len() <= t { s.fds.push(None); }
                                s.fds[t] = Some(copy);
                                t as u64
                            }
                        }
                        None => err(EBADF),
                    },
                    None => err(EBADF),
                }
            }
            1 | 2 => { // F_GETFD, F_SETFD
                let _g = proc::LOCK.lock();
                match st(id).and_then(|s| s.fds.get_mut(a0 as usize)).and_then(|e| e.as_mut()) {
                    None => err(EBADF),
                    Some(fl) if a1 == 1 => fl.cloexec as u64,
                    Some(fl) => { fl.cloexec = a2 & 1 != 0; 0 }
                }
            }
            3 => 2 | { let _g = proc::LOCK.lock(); st(id).and_then(|s| s.fds.get(a0 as usize)).and_then(|e| e.as_ref()).map_or(0, |fl| if fl.nonblock { 0x800 } else { 0 }) }
                  | sock_of(id, a0).map_or(0, |(_, s)| if s.nonblock { 0x800 } else { 0 })
                  | unix_of(id, a0).map_or(0, |u| { let _g = proc::LOCK.lock(); unixs().get(u).and_then(|x| x.as_ref()).map_or(0, |x| if x.nonblock { 0x800 } else { 0 }) }), // F_GETFL
            1033 | 1034 => 0, // F_ADD_SEALS / F_GET_SEALS
            4 => { // F_SETFL: O_NONBLOCK merken
                set_nonblock(id, a0, a2 & 0x800 != 0);
                0
            }
            _ => 0,
        },
        // getcwd
        79 => {
            let c = cwd_of(id);
            if c.len() + 1 > a1 as usize { f.rax = err(ERANGE); return; }
            let mut b = c.into_bytes(); b.push(0);
            f.rax = if put(cr3, a0, &b) { b.len() as u64 } else { err(EFAULT) };
        }
        // chdir
        80 => {
            let Some(p) = cstr(cr3, a0, 4096) else { f.rax = err(EFAULT); return };
            let path = resolve(&cwd_of(id), &p);
            request(f, id, cr3, Op::Chdir(path));
        }
        // rename, renameat, renameat2
        82 | 264 | 316 => {
            let (pa, pb) = if nr == 82 { (a0, a1) } else { (a1, a3) };
            let (Some(x), Some(y)) = (cstr(cr3, pa, 4096), cstr(cr3, pb, 4096)) else { f.rax = err(EFAULT); return };
            let (da, db) = if nr == 82 { (-100, -100) } else { (a0 as i32 as i64, a2 as i32 as i64) };
            let flags = if nr == 316 { a4 & 0xffff_ffff } else { 0 };
            // nur RENAME_NOREPLACE; Tauschen (RENAME_EXCHANGE) gibt es nicht
            if flags & !1 != 0 { f.rax = err(EINVAL); return; }
            match (at_path(id, da, &x), at_path(id, db, &y)) {
                (Ok(from), Ok(to)) => request(f, id, cr3, Op::Rename { from, to, keep: flags & 1 != 0 }),
                (Err(e), _) | (_, Err(e)) => f.rax = err(e),
            }
        }
        // link, linkat: RostFS kennt keine harten Links -> Kopie (reicht z. B. fuer Sperrdateien)
        86 | 265 => {
            let (pa, pb) = if nr == 86 { (a0, a1) } else { (a1, a3) };
            let (Some(x), Some(y)) = (cstr(cr3, pa, 4096), cstr(cr3, pb, 4096)) else { f.rax = err(EFAULT); return };
            let (da, db) = if nr == 86 { (-100, -100) } else { (a0 as i32 as i64, a2 as i32 as i64) };
            match (at_path(id, da, &x), at_path(id, db, &y)) {
                (Ok(x), Ok(y)) => request(f, id, cr3, Op::Link(x, y)),
                (Err(e), _) | (_, Err(e)) => f.rax = err(e),
            }
        }
        // mkdir, mkdirat
        83 | 258 => {
            let pp = if nr == 83 { a0 } else { a1 };
            let Some(p) = cstr(cr3, pp, 4096) else { f.rax = err(EFAULT); return };
            match at_path(id, if nr == 83 { -100 } else { a0 as i32 as i64 }, &p) {
                Ok(x) => request(f, id, cr3, Op::Mkdir(x)), Err(e) => f.rax = err(e),
            }
        }
        // rmdir, unlink, unlinkat
        84 | 87 | 263 => {
            let pp = if nr == 263 { a1 } else { a0 };
            let Some(p) = cstr(cr3, pp, 4096) else { f.rax = err(EFAULT); return };
            match at_path(id, if nr == 263 { a0 as i32 as i64 } else { -100 }, &p) {
                Ok(x) => request(f, id, cr3, Op::Unlink(x)), Err(e) => f.rax = err(e),
            }
        }
        // readlink, readlinkat
        89 | 267 => {
            let (pp, buf, len) = if nr == 89 { (a0, a1, a2) } else { (a1, a2, a3) };
            let p = cstr(cr3, pp, 4096).unwrap_or_default();
            if p == "/proc/self/exe" {
                let e = exe_of(id);
                let n = e.len().min(len as usize);
                f.rax = if put(cr3, buf, &e.as_bytes()[..n]) { n as u64 } else { err(EFAULT) };
            } else if let Some(n) = own_fd(id, &p) {
                let t = { let _g = proc::LOCK.lock(); st(id).and_then(|s| s.fds.get(n)).and_then(|e| e.as_ref()).map(|fl| if fl.path.is_empty() { String::from("/dev/pts/0") } else { fl.path.clone() }) };
                f.rax = match t { Some(t) => { let n = t.len().min(len as usize); if put(cr3, buf, &t.as_bytes()[..n]) { n as u64 } else { err(EFAULT) } } None => err(ENOENT) };
            } else { f.rax = err(EINVAL); }
        }
        // umask
        95 => f.rax = 0o022,
        // gettimeofday
        96 => {
            let ns = now_ns();
            let sec = EPOCH_AT_BOOT.load(Ordering::Relaxed) + ns / 1_000_000_000;
            let mut b = [0u8; 16];
            b[0..8].copy_from_slice(&sec.to_le_bytes());
            b[8..16].copy_from_slice(&((ns % 1_000_000_000) / 1000).to_le_bytes());
            f.rax = if a0 == 0 || put(cr3, a0, &b) { 0 } else { err(EFAULT) };
        }
        // getrlimit, prlimit64
        97 | 302 => {
            let (res, old) = if nr == 97 { (a0, a1) } else { (a1, a3) };
            if old != 0 {
                let (cur, max) = match res { 3 => (8 << 20, u64::MAX), 7 => (1024, FD_MAX as u64), _ => (u64::MAX, u64::MAX) };
                let mut b = [0u8; 16];
                b[0..8].copy_from_slice(&cur.to_le_bytes());
                b[8..16].copy_from_slice(&max.to_le_bytes());
                if !put(cr3, old, &b) { f.rax = err(EFAULT); return; }
            }
            f.rax = 0;
        }
        // sysinfo
        99 => {
            let m = memory::stats();
            let mut b = [0u8; 112];
            b[0..8].copy_from_slice(&(crate::idt::ticks() / 1000).to_le_bytes());
            b[32..40].copy_from_slice(&(m.frames_total * 4096).to_le_bytes());
            b[40..48].copy_from_slice(&(m.frames_free * 4096).to_le_bytes());
            b[80..82].copy_from_slice(&1u16.to_le_bytes());
            b[104..108].copy_from_slice(&1u32.to_le_bytes());
            f.rax = if put(cr3, a0, &b) { 0 } else { err(EFAULT) };
        }
        // getuid, getgid, geteuid, getegid, getpgrp, setsid...
        102 | 104 | 107 | 108 => f.rax = 0,
        // setreuid, setregid, setresuid, setresgid, setgroups, setfsuid, setfsgid: alles root
        113 | 114 | 117 | 119 | 116 | 122 | 123 => f.rax = 0,
        // getgroups: keine Zusatzgruppen
        115 => f.rax = 0,
        // getresuid, getresgid: 0, 0, 0
        118 | 120 => {
            for a in [a0, a1, a2] { if a != 0 { put(cr3, a, &0u32.to_le_bytes()); } }
            f.rax = 0;
        }
        105 | 106 => f.rax = 0,
        // setpgid(pid, pgid)
        109 => {
            let _g = proc::LOCK.lock();
            let target = if a0 == 0 { tgid(id) } else { a0 as u32 };
            let pg = if a1 == 0 { target } else { a1 as u32 };
            f.rax = match st(target) { Some(t) => { t.pgid = pg; 0 } None => err(3) }; // ESRCH
        }
        // getpgrp, getpgid
        111 | 121 => {
            let _g = proc::LOCK.lock();
            let target = if nr == 111 || a0 == 0 { id } else { a0 as u32 };
            f.rax = if st(target).is_some() { pgid_of(target) as u64 } else { err(3) };
        }
        // getsid
        124 => { let _g = proc::LOCK.lock(); f.rax = leader(id) as u64; }
        // setsid: eigene Prozessgruppe (die Sitzung bleibt fuer das RostOS-Terminal erhalten)
        112 => {
            let _g = proc::LOCK.lock();
            let me = tgid(id);
            if let Some(s) = st(me) { s.pgid = me; }
            f.rax = me as u64;
        }
        // arch_prctl
        158 => {
            f.rax = match a0 {
                // nur Adressen im Programmbereich (eine ungueltige wuerde den Kernel anhalten)
                0x1001 | 0x1002 if a1 >= 1 << 47 => err(1),
                0x1001 => { sched::set_gs_base(a1); 0 } // ARCH_SET_GS
                0x1002 => { sched::set_fs_base(a1); 0 } // ARCH_SET_FS
                0x1003 | 0x1004 => { // ARCH_GET_FS, ARCH_GET_GS
                    let v = if a0 == 0x1003 { sched::current_fs_base() } else { sched::current_gs_base() };
                    if put(cr3, a1, &v.to_le_bytes()) { 0 } else { err(EFAULT) }
                }
                _ => err(EINVAL),
            };
        }
        // time
        201 => {
            let t = EPOCH_AT_BOOT.load(Ordering::Relaxed) + crate::idt::ticks() / 1000;
            if a0 != 0 { put(cr3, a0, &t.to_le_bytes()); }
            f.rax = t;
        }
        // futex
        202 => {
            let op = a1 & 0x7F;
            match op {
                // WAIT, WAIT_BITSET
                0 | 9 => {
                    let bits = if op == 9 { a5 as u32 } else { u32::MAX };
                    if bits == 0 { f.rax = err(EINVAL); return; }
                    // Zeitlimit: WAIT relativ, WAIT_BITSET absolut (Uhr laut Flag)
                    let deadline = if a3 != 0 {
                        match get_bytes(cr3, a3, 16) {
                            None => { f.rax = err(EFAULT); return; }
                            Some(b) => {
                                let sec = u64::from_le_bytes(b[0..8].try_into().unwrap());
                                let ns = u64::from_le_bytes(b[8..16].try_into().unwrap());
                                let want_ns = sec.saturating_mul(1_000_000_000).saturating_add(ns);
                                let rel_ns = if op == 9 {
                                    let now = if a1 & 256 != 0 { EPOCH_AT_BOOT.load(Ordering::Relaxed) * 1_000_000_000 + now_ns() } else { now_ns() };
                                    want_ns.saturating_sub(now)
                                } else { want_ns };
                                if rel_ns == 0 { f.rax = err(110); return; } // ETIMEDOUT
                                Some(crate::idt::ticks() + (rel_ns / 1_000_000).max(1) * crate::idt::TIMER_HZ / 1000)
                            }
                        }
                    } else { None };
                    let g = proc::LOCK.lock();
                    let cur = get_bytes(cr3, a0, 4).map(|b| u32::from_le_bytes(b[0..4].try_into().unwrap()));
                    match cur {
                        None => { f.rax = err(EFAULT); }
                        Some(v) if v != a2 as u32 => { f.rax = err(EAGAIN); }
                        Some(_) => {
                            futexes().push((cr3, a0, id, bits));
                            drop(g);
                            match deadline {
                                Some(d) => { f.rax = err(110); sched::block_current_futex(f, TaskState::Sleeping(d)); }
                                None => { f.rax = 0; sched::block_current_futex(f, TaskState::Blocked); }
                            }
                        }
                    }
                }
                // WAKE, WAKE_BITSET
                1 | 10 => {
                    let bits = if op == 10 { a5 as u32 } else { u32::MAX };
                    f.rax = futex_wake(cr3, a0, (a2 as u32).max(0), bits) as u64;
                }
                // REQUEUE / CMP_REQUEUE: einfach alle wecken (erlaubt, nur weniger effizient)
                3 | 4 => f.rax = futex_wake(cr3, a0, u32::MAX, u32::MAX) as u64,
                // WAKE_OP: beide Adressen wecken, Operation ausfuehren
                5 => {
                    let n = futex_wake(cr3, a0, a2 as u32, u32::MAX);
                    f.rax = (n + futex_wake(cr3, a4, a3 as u32, u32::MAX)) as u64;
                }
                _ => f.rax = err(ENOSYS),
            }
        }
        // sched_getaffinity
        204 => {
            let mask = (1u64 << crate::smp::CPU_COUNT.load(Ordering::Relaxed).clamp(1, 64)) .wrapping_sub(1);
            let n = (a1 as usize).min(8);
            f.rax = if put(cr3, a2, &mask.to_le_bytes()[..n]) { n as u64 } else { err(EFAULT) };
        }
        // getdents64
        217 => f.rax = getdents(id, cr3, a0, a1, a2),
        // set_tid_address
        218 => {
            let _g = proc::LOCK.lock();
            if let Some(p) = proc::find(id) { p.clear_tid = a0; }
            f.rax = id as u64;
        }
        // clock_gettime, clock_getres
        228 | 229 => {
            let ns = now_ns();
            let (sec, nsec) = if nr == 229 { (0, 1_000_000) } else {
                match a0 { 0 | 5 | 8 | 11 => (EPOCH_AT_BOOT.load(Ordering::Relaxed) + ns / 1_000_000_000, ns % 1_000_000_000), _ => (ns / 1_000_000_000, ns % 1_000_000_000) }
            };
            let mut b = [0u8; 16];
            b[0..8].copy_from_slice(&sec.to_le_bytes());
            b[8..16].copy_from_slice(&nsec.to_le_bytes());
            f.rax = if a1 == 0 || put(cr3, a1, &b) { 0 } else { err(EFAULT) };
        }
        // set_robust_list, membarrier
        273 | 324 => f.rax = 0,
        // getrandom
        318 => {
            let n = (a1 as usize).min(1 << 20);
            let mut v = vec![0u8; n];
            crate::libc_shim::fill_random(&mut v);
            f.rax = if put(cr3, a0, &v) { n as u64 } else { err(EFAULT) };
        }
        // creat = open(pfad, O_CREAT|O_WRONLY|O_TRUNC)
        85 => {
            let Some(p) = cstr(cr3, a0, 4096) else { f.rax = err(EFAULT); return };
            let path = resolve(&cwd_of(id), &p);
            request(f, id, cr3, Op::Open { path, flags: 0x241, dirfd_ok: true });
        }
        // chmod/chown/utime und Verwandte: RostFS kennt keine Rechte -> als erledigt melden
        90 | 91 | 92 | 93 | 94 | 260 | 268 | 280 | 452 | 132 | 235 => f.rax = 0,
        // fchdir
        81 => {
            let p = { let _g = proc::LOCK.lock(); st(id).and_then(|s| s.fds.get(a0 as usize)).and_then(|e| e.as_ref()).filter(|fl| matches!(fl.kind, Kind::Dir)).map(|fl| fl.path.clone()) };
            match p { Some(p) => request(f, id, cr3, Op::Chdir(p)), None => f.rax = err(EBADF) }
        }
        // fadvise64 (nur ein Hinweis), mincore (unbekannt -> Programme kommen ohne aus)
        221 => f.rax = 0,
        27 => f.rax = err(ENOSYS),
        // openat2: Programme fallen auf openat zurueck
        437 => f.rax = err(ENOSYS),
        // alarm(Sekunden): liefert die Restzeit des alten Weckers
        37 => {
            let old = set_alarm(tgid(id), if a0 == 0 { None } else { Some((a0.min(1 << 31) * 1000, 0)) });
            f.rax = old.map_or(0, |(rest, _)| (rest + 999) / 1000);
        }
        // getitimer, setitimer: nur ITIMER_REAL (0)
        36 | 38 => {
            if a0 != 0 { f.rax = err(EINVAL); return; }
            let tv = |b: &[u8]| u64::from_le_bytes(b[0..8].try_into().unwrap()).min(1 << 31) * 1000 + u64::from_le_bytes(b[8..16].try_into().unwrap()) / 1000;
            let put_it = |addr: u64, v: Option<(u64, u64)>| {
                if addr == 0 { return; }
                let (rest, iv) = v.unwrap_or((0, 0));
                let mut b = [0u8; 32];
                b[0..8].copy_from_slice(&(iv / 1000).to_le_bytes());
                b[8..16].copy_from_slice(&((iv % 1000) * 1000).to_le_bytes());
                b[16..24].copy_from_slice(&(rest / 1000).to_le_bytes());
                b[24..32].copy_from_slice(&((rest % 1000) * 1000).to_le_bytes());
                put(cr3, addr, &b);
            };
            if nr == 36 { put_it(a1, get_alarm(tgid(id))); f.rax = 0; return; }
            let Some(b) = get_bytes(cr3, a1, 32) else { f.rax = err(EFAULT); return };
            let (iv, val) = (tv(&b[0..16]), tv(&b[16..32]));
            let old = set_alarm(tgid(id), if val == 0 { None } else { Some((val.max(1), iv)) });
            put_it(a2, old);
            f.rax = 0;
        }
        // statfs, fstatfs: Angaben ueber RostFS
        137 | 138 => {
            // ueber den Datei-Dienst: Ist das Dateisystem gerade belegt, muss gewartet werden. Das darf
            // ein Systemaufruf nie selbst tun (er laeuft auf dem Ausnahme-Stapel des Kerns)
            request(f, id, cr3, Op::StatFs { buf: a1 });
        }
        // clone3: glibc faellt dann auf clone zurueck
        435 => f.rax = err(ENOSYS),
        // statx(dirfd, path, flags, mask, buf)
        332 => {
            let Some(p) = cstr(cr3, a1, 4096) else { f.rax = err(EFAULT); return };
            if p.is_empty() && a2 & 0x1000 != 0 {
                // AT_EMPTY_PATH: Angaben ueber den offenen Dateideskriptor
                let info = {
                    let _g = proc::LOCK.lock();
                    st(id).and_then(|s| s.fds.get(a0 as usize)).and_then(|e| e.as_ref()).map(|fl| (fl.data.len() as u64, matches!(fl.kind, Kind::Dir), !matches!(fl.kind, Kind::File | Kind::Dir), ino_of(&fl.path)))
                };
                f.rax = match info {
                    Some((size, dir, chr, ino)) => if put(cr3, a4, &statx_bytes(size, dir, chr, ino)) { 0 } else { err(EFAULT) },
                    None => err(EBADF),
                };
                return;
            }
            let path = if p == "/proc/self/exe" { exe_of(id) } else {
                match at_path(id, a0 as i32 as i64, &p) { Ok(x) => x, Err(e) => { f.rax = err(e); return; } }
            };
            request(f, id, cr3, Op::Statx { path, buf: a4 });
        }
        // prctl
        157 => f.rax = match a0 {
            CAGE_NR => match cstr(cr3, a1, 8192) { Some(t) => cage_enter(id, &t), None => err(EFAULT) },
            1 | 4 | 38 | 15 => 0,          // PDEATHSIG, DUMPABLE, NO_NEW_PRIVS, SET_NAME
            3 | 23 => 1,                   // GET_DUMPABLE, CAPBSET_READ
            39 => 0,
            16 => { let mut b = [0u8; 16]; let n = exe_of(id); let n = n.rsplit('/').next().unwrap_or("").as_bytes(); let l = n.len().min(15); b[..l].copy_from_slice(&n[..l]); if put(cr3, a1, &b) { 0 } else { err(EFAULT) } }
            _ => err(EINVAL),
        },
        // Prioritaeten: RostOS plant selbst. getpriority liefert 20 - nice
        140 => f.rax = 20,
        141 | 142 | 144 | 145 | 203 | 251 | 252 => f.rax = 0,
        143 => f.rax = if put(cr3, a1, &0u32.to_le_bytes()) { 0 } else { err(EFAULT) },
        146 | 147 => f.rax = match (a0, nr) { (1 | 2, 146) => 99, (1 | 2, _) => 1, _ => 0 },
        // readahead (Hinweis)
        187 => f.rax = 0,
        // symlink, symlinkat: RostFS kennt keine; unshare: keine Namensraeume
        88 | 266 | 272 => f.rax = err(1),
        // seccomp
        317 => f.rax = err(EINVAL),
        // quotactl, inotify: gibt es nicht, Programme kommen ohne aus
        179 | 253 | 254 | 255 | 294 => f.rax = err(ENOSYS),
        // rseq, copy_file_range (Programme kopieren dann mit read/write)
        334 | 326 => f.rax = err(ENOSYS),
        _ => {
            let first = {
                let _g = proc::LOCK.lock();
                match st(id) { Some(s) if nr < 1024 && s.warned.len() < 16 && !s.warned.contains(&nr) => { s.warned.push(nr); true } _ => false }
            };
            if first { say(id, &format!("[Linux-Schicht] Systemaufruf {} wird noch nicht unterstützt\n", nr)); }
            f.rax = err(ENOSYS);
        }
    }
}

fn st(id: u32) -> Option<&'static mut State> {
    let p = proc::find(id)?;
    if p.thread_of != 0 { return proc::find(p.thread_of).and_then(|l| l.linux.as_deref_mut()); }
    p.linux.as_deref_mut()
}

/// Prozess-Kennung (bei Threads die des Haupt-Threads)
// ------------------------------------------------------------------ Wecker (alarm, setitimer)

/// (Prozess, faellig um ms, Wiederholung in ms)
static ALARM_LOCK: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
static mut ALARMS: Vec<(u32, u64, u64)> = Vec::new();
static ALARM_TASK: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

fn alarms<R>(f: impl FnOnce(&mut Vec<(u32, u64, u64)>) -> R) -> R {
    while ALARM_LOCK.compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed).is_err() { core::hint::spin_loop(); }
    let r = f(unsafe { &mut *core::ptr::addr_of_mut!(ALARMS) });
    ALARM_LOCK.store(false, Ordering::Release);
    r
}

fn now_ms_l() -> u64 { crate::idt::ticks() * 1000 / crate::idt::TIMER_HZ }

/// Wecker setzen (None = loeschen); liefert den alten als (Restzeit ms, Wiederholung ms)
fn set_alarm(pid: u32, v: Option<(u64, u64)>) -> Option<(u64, u64)> {
    let now = now_ms_l();
    let old = alarms(|a| {
        let old = a.iter().position(|e| e.0 == pid).map(|k| a.remove(k)).map(|(_, due, iv)| (due.saturating_sub(now), iv));
        if let Some((ms, iv)) = v { a.push((pid, now + ms, iv)); }
        old
    });
    if v.is_some() && !ALARM_TASK.swap(true, Ordering::AcqRel) {
        sched::spawn_ex("wecker", alarm_task, false, sched::PRIO_NORMAL);
    }
    old
}

fn get_alarm(pid: u32) -> Option<(u64, u64)> {
    let now = now_ms_l();
    alarms(|a| a.iter().find(|e| e.0 == pid).map(|&(_, due, iv)| (due.saturating_sub(now), iv)))
}

fn alarm_task() {
    loop {
        sched::sleep_ms(5);
        let now = now_ms_l();
        let due: Vec<u32> = alarms(|a| {
            let mut fire = Vec::new();
            a.retain_mut(|e| {
                if e.1 > now { return true; }
                fire.push(e.0);
                if e.2 > 0 { e.1 = now + e.2; true } else { false }
            });
            fire
        });
        for pid in due {
            if sched::is_alive(pid) { send_signal(pid, 14); } // SIGALRM
            else { alarms(|a| a.retain(|e| e.0 != pid)); }
        }
    }
}

fn tgid(id: u32) -> u32 {
    match proc::find(id) { Some(p) if p.thread_of != 0 => p.thread_of, _ => id }
}

// ------------------------------------------------------------------ futex
// Wartende: (Adressraum, Adresse, Task). Aufwachen ohne Grund ist bei futex erlaubt,
// Programme pruefen danach selbst nach.
static mut FUTEX: Vec<(u64, u64, u32, u32)> = Vec::new(); // cr3, addr, task, bitset
fn futexes() -> &'static mut Vec<(u64, u64, u32, u32)> { unsafe { &mut *core::ptr::addr_of_mut!(FUTEX) } }

fn futex_wake(cr3: u64, addr: u64, n: u32, bits: u32) -> u32 {
    let mut woken = Vec::new();
    {
        let _g = proc::LOCK.lock();
        let q = futexes();
        let mut i = 0;
        while i < q.len() && (woken.len() as u32) < n {
            if q[i].0 == cr3 && q[i].1 == addr && q[i].3 & bits != 0 { woken.push(q.remove(i).2); } else { i += 1; }
        }
    }
    for t in woken.iter() { sched::wake_any(*t, 0); }
    woken.len() as u32
}

/// Thread beendet sich: clear_tid auf 0 setzen und Wartende (pthread_join) wecken
fn thread_cleanup(id: u32, cr3: u64) {
    // Rechenzeit des Threads dem Prozess gutschreiben
    let used = sched::cpu_ms(&[id]);
    { let _g = proc::LOCK.lock(); let l = tgid(id); if let Some(s) = st(l) { s.thread_cpu += used; } }
    let ct = { let _g = proc::LOCK.lock(); proc::find(id).map_or(0, |p| p.clear_tid) };
    if ct != 0 && memory::user_range_mapped(cr3, ct, 4) {
        put(cr3, ct, &0u32.to_le_bytes());
        futex_wake(cr3, ct, u32::MAX, u32::MAX);
    }
    let _g = proc::LOCK.lock();
    futexes().retain(|w| w.2 != id);
    pipes_forget(id);
}

/// Pfad fuer *at-Systemaufrufe: relativ zu dirfd (AT_FDCWD = -100 heisst: zum Arbeitsordner)
fn at_path(id: u32, dirfd: i64, p: &str) -> Result<String, i64> {
    if p.starts_with('/') || dirfd == -100 { return Ok(resolve(&cwd_of(id), p)); }
    let _g = proc::LOCK.lock();
    match st(id).and_then(|s| s.fds.get(dirfd as usize)).and_then(|e| e.as_ref()) {
        Some(fl) if matches!(fl.kind, Kind::Dir) => Ok(resolve(&fl.path, p)),
        Some(_) => Err(ENOTDIR),
        None => Err(EBADF),
    }
}

fn cwd_of(id: u32) -> String { let _g = proc::LOCK.lock(); st(id).map(|s| s.cwd.clone()).unwrap_or_else(|| String::from("/")) }
fn exe_of(id: u32) -> String { let _g = proc::LOCK.lock(); st(id).map(|s| s.exe.clone()).unwrap_or_default() }

/// Diagnose ueber den QEMU-Port 0xE9 (-debugcon file:...), nur mit NTRACE/TRACE benutzt
static DBG_LOCK: crate::sync::SpinLock = crate::sync::SpinLock::new();
pub fn dbg(s: &str) { let _g = DBG_LOCK.lock(); for b in s.bytes() { unsafe { core::arch::asm!("out 0xE9, al", in("al") b, options(nomem, nostack)) } } }

fn say(id: u32, s: &str) {
    let _g = proc::LOCK.lock();
    if let Some(p) = proc::find(leader(id)) {
        if p.out.len() + s.len() > 64 * 1024 { p.out.clear(); }
        p.out.push_str(s);
    }
}

/// Prozess, dem die Terminal-Ein-/Ausgabe gehoert
/// Prozessgruppe (unter proc::LOCK)
fn pgid_of(id: u32) -> u32 {
    match st(id) { Some(s) if s.pgid != 0 => s.pgid, _ => leader(id) }
}

fn leader(id: u32) -> u32 {
    match st(id) { Some(s) if s.session != 0 => s.session, _ => tgid(id) }
}

fn push_out(id: u32, t: &str) {
    let l = leader(id);
    if let Some(p) = proc::find(l) {
        if p.out.len() + t.len() > 256 * 1024 { p.out.clear(); }
        p.out.push_str(t);
    }
}

fn fd_write(id: u32, cr3: u64, fd: u64, buf: u64, len: u64) -> u64 {
    let Some(data) = get_bytes(cr3, buf, len.min(16 << 20) as usize) else { return err(EFAULT) };
    // hoechstens 16 MiB auf einmal; das Programm schickt den Rest selbst nach
    let len = data.len() as u64;
    let mut wake: Vec<(u32, u64)> = Vec::new();
    let r = {
        let _g = proc::LOCK.lock();
        let Some(s) = st(id) else { return err(EBADF) };
        let kind = match s.fds.get(fd as usize).and_then(|e| e.as_ref()) { Some(fl) => fl.kind.clone(), None => return err(EBADF) };
        match kind {
            Kind::Stdout | Kind::Stderr | Kind::Stdin => { push_out(id, &String::from_utf8_lossy(&data)); len }
            Kind::Null | Kind::Zero | Kind::Random => len,
            Kind::Sock(_) | Kind::Epoll(_) | Kind::Timer(_) => err(EINVAL),
            Kind::PtyM(i) | Kind::PtyS(i) => {
                pty_write(i, matches!(kind, Kind::PtyM(_)), &data)
            }
            Kind::Event(i) => {
                if data.len() < 8 { err(EINVAL) } else {
                    let v = u64::from_le_bytes(data[..8].try_into().unwrap());
                    if let Some(Some(o)) = evobjs().get_mut(i) { o.count = o.count.saturating_add(v); o.seq += 1; }
                    8
                }
            }
            Kind::Shm(i) => {
                let fl = s.fds[fd as usize].as_mut().unwrap();
                let pos = fl.pos;
                match shm_rw(i, pos, Some(&data), None) { Ok(n) => { fl.pos += n; n as u64 } Err(e) => err(e) }
            }
            Kind::Dir => err(EISDIR),
            Kind::PipeR(_) => err(EBADF),
            Kind::Unix(_) | Kind::PipeW(_) => match (match kind { Kind::Unix(u) => unix_tx(u), Kind::PipeW(i) => Some(i), _ => None }).and_then(|i| pipes().get_mut(i)).and_then(|p| p.as_mut()) {
                None => err(32),
                Some(p) if p.readers == 0 => err(32), // EPIPE
                Some(p) => {
                    if !p.room(data.len()) { return err(ENOMEM); }
                    p.buf.extend(data.iter().copied());
                    if let Some(m) = &mut p.msgs { if !data.is_empty() { m.push_back(data.len()); } }
                    // wartenden Leser direkt bedienen
                    p.serve();
                    len
                }
            },
            Kind::File => {
                let fl = s.fds[fd as usize].as_mut().unwrap();
                if !fl.writable { return err(EBADF); }
                if fl.append { fl.pos = fl.data.len(); }
                let end = fl.pos + data.len();
                // Dateien liegen im Arbeitsspeicher: Groesse begrenzen (sonst koennte ein
                // Programm mit lseek weit hinter das Ende den Kernel-Speicher erschoepfen)
                if end > MAX_FILE { return err(27); } // EFBIG
                let pos = fl.pos;
                let Some(d) = own_data(fl, end) else { return err(ENOMEM) };
                if d.len() < end { d.resize(end, 0); }
                d[pos..end].copy_from_slice(&data);
                fl.pos = end;
                fl.dirty = true;
                len
            }
        }
    };
    for (p, n) in wake { sched::wake(p, n); }
    r
}

fn writev(id: u32, cr3: u64, fd: u64, iov: u64, n: u64) -> u64 {
    let mut total = 0u64;
    let mut res = 0u64;
    for k in 0..n.min(64) {
        let Some(v) = get_bytes(cr3, iov + k * 16, 16) else { res = err(EFAULT); break };
        let (base, len) = (u64::from_le_bytes(v[0..8].try_into().unwrap()), u64::from_le_bytes(v[8..16].try_into().unwrap()));
        if len == 0 { continue; }
        let r = fd_write(id, cr3, fd, base, len);
        if (r as i64) < 0 { res = r; break; }
        total += r;
        if r < len { break; }
    }
    if res != 0 && total == 0 { res } else { total }
}

/// Lesen ab `off`, ohne die Dateiposition zu aendern (Datei oder memfd)
fn pread(id: u32, cr3: u64, fd: u64, buf: u64, len: u64, off: u64) -> u64 {
    if (off as i64) < 0 { return err(EINVAL); }
    let _g = proc::LOCK.lock();
    let Some(fl) = st(id).and_then(|s| s.fds.get(fd as usize)).and_then(|e| e.as_ref()) else { return err(EBADF) };
    match fl.kind {
        Kind::File => {
            let o = (off as usize).min(fl.data.len());
            let n = (len as usize).min(fl.data.len() - o);
            if put(cr3, buf, &fl.data[o..o + n]) { n as u64 } else { err(EFAULT) }
        }
        Kind::Shm(i) => {
            let mut v = vec![0u8; len.min(16 << 20) as usize];
            match shm_rw(i, off as usize, None, Some(&mut v)) {
                Ok(n) => if put(cr3, buf, &v[..n]) { n as u64 } else { err(EFAULT) },
                Err(e) => err(e),
            }
        }
        Kind::Dir => err(EISDIR),
        _ => err(ESPIPE),
    }
}

/// Schreiben ab `off`, ohne die Dateiposition zu aendern
fn pwrite(id: u32, cr3: u64, fd: u64, buf: u64, len: u64, off: u64) -> u64 {
    if (off as i64) < 0 { return err(EINVAL); }
    let Some(data) = get_bytes(cr3, buf, len.min(16 << 20) as usize) else { return err(EFAULT) };
    let _g = proc::LOCK.lock();
    let Some(fl) = st(id).and_then(|s| s.fds.get_mut(fd as usize)).and_then(|e| e.as_mut()) else { return err(EBADF) };
    match fl.kind {
        Kind::File => {
            if !fl.writable { return err(EBADF); }
            if data.is_empty() { return 0; }
            // O_APPEND: haengt wie unter Linux trotzdem hinten an
            let o = if fl.append { fl.data.len() } else { off as usize };
            let end = o.saturating_add(data.len());
            if end > MAX_FILE { return err(27); } // EFBIG
            let Some(d) = own_data(fl, end) else { return err(ENOMEM) };
            if d.len() < end { d.resize(end, 0); }
            d[o..end].copy_from_slice(&data);
            fl.dirty = true;
            data.len() as u64
        }
        Kind::Shm(i) => {
            if (off as usize).saturating_add(data.len()) > MAX_FILE { return err(27); }
            match shm_rw(i, off as usize, Some(&data), None) { Ok(n) => n as u64, Err(e) => err(e) }
        }
        Kind::Dir => err(EISDIR),
        _ => err(ESPIPE),
    }
}

/// Lesen. None = keine Daten da, der Prozess wurde als wartend eingetragen.
fn fd_read(id: u32, cr3: u64, fd: u64, buf: u64, len: u64) -> Option<u64> {
    if !memory::user_range_mapped(cr3, buf, len) { return Some(err(EFAULT)); }
    let _g = proc::LOCK.lock();
    let Some(s) = st(id) else { return Some(err(EBADF)) };
    let kind = match s.fds.get(fd as usize).and_then(|e| e.as_ref()) { Some(fl) => fl.kind.clone(), None => return Some(err(EBADF)) };
    match kind {
        Kind::Stdin => {
            let l = leader(id);
            let ls = st(l)?;
            if !ls.stdin.is_empty() {
                // zeilenweise wie ein Terminal: hoechstens bis zum naechsten Zeilenende
                let line_end = ls.stdin.iter().position(|&c| c == b'\n').map_or(ls.stdin.len(), |i| i + 1);
                let n = (len as usize).min(line_end);
                let chunk: Vec<u8> = ls.stdin.drain(..n).collect();
                put(cr3, buf, &chunk);
                return Some(n as u64);
            }
            if ls.stdin_eof { ls.stdin_eof = false; return Some(0); }
            ls.stdin_wait = Some((id, cr3, buf, len));
            None
        }
        Kind::Null => Some(0),
        Kind::Zero | Kind::Random => {
            // stueckweise: die Sperre soll nicht lange gehalten werden
            let mut v = vec![0u8; (len as usize).min(64 << 10)];
            if matches!(kind, Kind::Random) { crate::libc_shim::fill_random(&mut v); }
            Some(if put(cr3, buf, &v) { v.len() as u64 } else { err(EFAULT) })
        }
        Kind::Sock(_) | Kind::Epoll(_) | Kind::Timer(_) | Kind::Event(_) => Some(err(EINVAL)),
        Kind::PtyM(i) | Kind::PtyS(i) => {
            let master = matches!(kind, Kind::PtyM(_));
            let Some(Some(t)) = ptys().get(i) else { return Some(err(EIO)) };
            let (pi, nb, other_open) = if master { (t.s2m, t.mnonblock, t.srefs > 0 || t.ever_slave == false) } else { (t.m2s, false, t.mrefs > 0) };
            match pipes().get_mut(pi).and_then(|p| p.as_mut()) {
                None => Some(err(EIO)),
                Some(p) if !p.buf.is_empty() => {
                    let n = (len as usize).min(p.buf.len());
                    let chunk: Vec<u8> = p.take(n);
                    put(cr3, buf, &chunk);
                    Some(n as u64)
                }
                Some(_) if !other_open => Some(if master { err(EIO) } else { 0 }),
                Some(_) if nb => Some(err(EAGAIN)),
                Some(p) => { p.wait.push_back((id, cr3, buf, len)); None }
            }
        }
        Kind::Shm(i) => {
            let fl = s.fds[fd as usize].as_mut().unwrap();
            let mut tmp = vec![0u8; (len as usize).min(1 << 20)];
            match shm_rw(i, fl.pos, None, Some(&mut tmp)) {
                Ok(n) => { put(cr3, buf, &tmp[..n]); fl.pos += n; Some(n as u64) }
                Err(e) => Some(err(e)),
            }
        }
        Kind::Unix(u) => {
            let nb = unixs().get(u).and_then(|x| x.as_ref()).map_or(false, |x| x.nonblock);
            match unix_rx(u).and_then(|i| pipes().get_mut(i)).and_then(|p| p.as_mut()) {
                None => Some(err(107)), // ENOTCONN
                Some(p) if !p.buf.is_empty() => {
                    let n = (len as usize).min(p.buf.len());
                    let chunk: Vec<u8> = p.take(n);
                    put(cr3, buf, &chunk);
                    Some(chunk.len() as u64)
                }
                Some(p) if p.writers == 0 => Some(0),
                Some(_) if nb => Some(err(EAGAIN)),
                Some(p) => { p.wait.push_back((id, cr3, buf, len)); None }
            }
        }
        Kind::Stdout | Kind::Stderr | Kind::PipeW(_) => Some(err(EBADF)),
        Kind::Dir => Some(err(EISDIR)),
        Kind::PipeR(i) => match pipes().get_mut(i).and_then(|p| p.as_mut()) {
            None => Some(0),
            Some(p) if !p.buf.is_empty() => {
                let n = (len as usize).min(p.buf.len());
                let chunk: Vec<u8> = p.take(n);
                put(cr3, buf, &chunk);
                Some(n as u64)
            }
            Some(p) if p.writers == 0 => Some(0),
            Some(_) if s.fds[fd as usize].as_ref().map_or(false, |fl| fl.nonblock) => Some(err(EAGAIN)),
            Some(p) => { p.wait.push_back((id, cr3, buf, len)); None }
        },
        Kind::File => {
            let fl = s.fds[fd as usize].as_mut().unwrap();
            let start = fl.pos.min(fl.data.len());
            let n = (len as usize).min(fl.data.len() - start);
            if !put(cr3, buf, &fl.data[start..start + n]) { return Some(err(EFAULT)); }
            fl.pos = start + n;
            Some(n as u64)
        }
    }
}

fn fstat(id: u32, cr3: u64, fd: u64, buf: u64) -> u64 {
    let b = {
        let _g = proc::LOCK.lock();
        let Some(s) = st(id) else { return err(EBADF) };
        match s.fds.get(fd as usize).and_then(|e| e.as_ref()) {
            None => return err(EBADF),
            Some(fl) => match fl.kind {
                Kind::Stdin | Kind::Stdout | Kind::Stderr | Kind::Null | Kind::Zero | Kind::Random => stat_bytes(0, false, true, 3 + fd),
                Kind::PipeR(_) | Kind::PipeW(_) => { let mut b = stat_bytes(0, false, false, 100 + fd); b[24..28].copy_from_slice(&0o010600u32.to_le_bytes()); b }
                Kind::PtyM(_) | Kind::PtyS(_) => stat_bytes(0, false, true, 400 + fd),
                Kind::Shm(i) => stat_bytes(shms().get(i).and_then(|m| m.as_ref()).map_or(0, |m| m.size as u64), false, false, 300 + fd),
                Kind::Sock(_) | Kind::Unix(_) | Kind::Epoll(_) | Kind::Timer(_) | Kind::Event(_) => { let mut b = stat_bytes(0, false, false, 200 + fd); b[24..28].copy_from_slice(&0o140777u32.to_le_bytes()); b }
                Kind::Dir => stat_bytes(4096, true, false, ino_of(&fl.path)),
                Kind::File => stat_bytes(fl.data.len() as u64, false, false, ino_of(&fl.path)),
            },
        }
    };
    if put(cr3, buf, &b) { 0 } else { err(EFAULT) }
}

// ------------------------------------------------------------------ Prozesse

/// vfork-Kind braucht den Speicher der Eltern nicht mehr: Eltern weiterlaufen lassen (unter proc::LOCK)
fn vfork_done(id: u32) {
    if let Some(p) = proc::find(id) {
        let t = core::mem::take(&mut p.vfork_task);
        if t != 0 { sched::wake(t, id as u64); }
    }
}

/// Vom Planer (unter proc::LOCK): Linux-Prozess ist beendet. Pipes schliessen,
/// Eltern benachrichtigen. Liefert Prozesse, die geweckt werden muessen.
pub fn on_exit_locked(id: u32) -> Vec<(u32, u64)> {
    let mut wakes = Vec::new();
    vfork_done(id);
    let Some(s) = st(id) else { return wakes };
    if s.notified { return wakes; }
    s.notified = true;
    pipes_forget(id);
    for t in proc::threads_of(id) { pipes_forget(t); }
    let mut fds = core::mem::take(&mut s.fds);
    for fl in fds.iter_mut().flatten() {
        // z. B. durch ein Signal beendet: Geschriebenes trotzdem sichern (im programmdienst)
        if let Some((path, data)) = fl.unsaved() {
            proc::queue_push(proc::Req { pid: id, cr3: 0, write: true, path: path.clone(), buf: 0, len: 0, data: Vec::new(), linux: Some(Op::Flush { path, data }) });
        }
        close_file(fl, &mut wakes);
    }
    let status = s.exit_status;
    let parent = s.parent;
    let used = s.cpu_exit + s.child_cpu;
    if parent == 0 { return wakes; }
    if let Some(pp) = proc::find(parent) {
        let pcr3 = pp.cr3;
        if let Some(ps) = pp.linux.as_deref_mut() {
            ps.child_cpu += used;
            ps.children.retain(|&c| c != id);
            match ps.wait {
                Some((t, ptr)) if t == -1 || t == id as i64 || t == 0 => {
                    ps.wait = None;
                    if ptr != 0 { memory::write_user(pcr3, ptr, &status.to_le_bytes()); }
                    sched::wake(parent, id as u64); // unter der Sperre, sonst koennte ein Signal dazwischenkommen
                }
                _ => ps.exited.push((id, status)),
            }
            if ps.sig_act[17].0 > 1 { // SIGCHLD
                ps.sig_pending |= sig_bit(17);
                ps.sig_from[17] = id;
                unsafe { (*core::ptr::addr_of_mut!(CHLDQ)).push(parent); }
            }
        }
    }
    wakes
}

/// Eingabe aus dem Terminal an ein Linux-Programm (dessen Sitzung) geben
pub fn push_input(pid: u32, data: &[u8], eof: bool) {
    let wake = {
        let _g = proc::LOCK.lock();
        let Some(s) = st(pid) else { return };
        s.stdin.extend(data.iter().copied());
        if eof { s.stdin_eof = true; }
        match s.stdin_wait.take() {
            Some((rp, rcr3, rbuf, rlen)) => {
                if !s.stdin.is_empty() {
                    let line_end = s.stdin.iter().position(|&c| c == b'\n').map_or(s.stdin.len(), |i| i + 1);
                    let n = (rlen as usize).min(line_end);
                    let chunk: Vec<u8> = s.stdin.drain(..n).collect();
                    memory::write_user(rcr3, rbuf, &chunk);
                    Some((rp, n as u64))
                } else if s.stdin_eof { s.stdin_eof = false; Some((rp, 0)) } else { s.stdin_wait = Some((rp, rcr3, rbuf, rlen)); None }
            }
            None => None,
        }
    };
    if let Some((p, n)) = wake { sched::wake(p, n); }
}

/// Strg+C im Terminal: SIGINT an alle Prozesse der Sitzung (Programme mit Handler,
/// z. B. die Bash, reagieren selbst; alle anderen werden beendet)
pub fn interrupt_session(pid: u32) {
    let ids: Vec<u32> = {
        let _g = proc::LOCK.lock();
        let mut v = Vec::new();
        for id in pid..pid + 4096 {
            match proc::find(id) {
                Some(p) if p.thread_of == 0 && p.linux.is_some() => {
                    if let Some(s) = p.linux.as_deref() { if id == pid || s.session == pid { v.push(id); } }
                }
                _ => {}
            }
        }
        v
    };
    // Kinder zuerst, dann den Sitzungsleiter
    for id in ids.iter().rev() { send_signal(*id, 2); }
}

/// Alle Prozesse einer Sitzung beenden (z. B. Esc im Terminal)
pub fn kill_session(pid: u32) {
    let ids: Vec<u32> = {
        let _g = proc::LOCK.lock();
        let mut v = Vec::new();
        for id in 1..100_000u32 {
            if id > pid + 4096 { break; }
            if let Some(s) = st(id) { if id == pid || s.session == pid { v.push(id); } }
        }
        v
    };
    for id in ids { proc::kill(id); }
}

// ------------------------------------------------------------------ Signale

fn sig_name(sig: u32) -> &'static str {
    match sig { 1 => "SIGHUP", 2 => "SIGINT", 3 => "SIGQUIT", 6 => "SIGABRT", 9 => "SIGKILL", 11 => "SIGSEGV", 13 => "SIGPIPE", 14 => "SIGALRM", 15 => "SIGTERM", _ => "Signal" }
}

/// Signale, die ohne Handler nichts tun (alle anderen beenden das Programm)
/// Standard-Aktion "ignorieren"; Anhalte-Signale (STOP, TSTP, TTIN, TTOU) werden mangels
/// Job-Steuerung ebenfalls ignoriert statt das Programm zu beenden
fn sig_default_ignore(sig: u32) -> bool { matches!(sig, 17 | 18 | 23 | 28 | 19 | 20 | 21 | 22) } // CHLD, CONT, URG, WINCH, STOP, TSTP, TTIN, TTOU

const SIG_SAVE_MAGIC: u64 = 0x5249_4753_5453_4F52; // "ROSTSGIR"
const FRAME_BYTES: usize = core::mem::size_of::<Frame>();

/// Signal an einen anderen Prozess schicken (kill, Strg+C im Terminal)
pub fn send_signal(target: u32, sig: u32) { send_signal_from(target, sig, 0) }

pub fn send_signal_from(target: u32, sig: u32, from: u32) {
    let handler = {
        let _g = proc::LOCK.lock();
        let Some(s) = st(target) else { return };
        let h = s.sig_act[sig as usize].0;
        if h == 1 || (h == 0 && sig_default_ignore(sig)) { return; } // ignoriert
        if h == 0 || sig == 9 {
            s.exit_status = sig as i32;
            0
        } else {
            s.sig_pending |= sig_bit(sig as u32);
            s.sig_from[sig as usize] = from;
            h
        }
    };
    if handler == 0 {
        // Standard: Programm (samt Threads) beenden
        { let _g = proc::LOCK.lock(); if let Some(p) = proc::find(target) {
            crate::klog::log(&format!("Linux: {} (Prozess {}) durch {} beendet (von Prozess {})", p.name, target, sig_name(sig), from));
            p.done = Some(format!("abgebrochen ({} {})", sig_name(sig), sig));
        } }
        let ths = { let _g = proc::LOCK.lock(); proc::threads_of(target) };
        for t in ths { sched::kill(t); }
        proc::kill(target);
        return;
    }
    // Wartet das Programm gerade (read, wait4, futex, sleep)? Dann den Aufruf abbrechen und den
    // Handler sofort ausfuehren. Gesperrte Signale bleiben vorgemerkt.
    interrupt(target);
}

/// Anstehendes Signal zustellen: Handler-Rahmen auf den Benutzer-Stack legen.
/// Gibt true zurueck, wenn ein Handler eingerichtet wurde.
/// `cut`: Nummer des Aufrufs, der dafuer abgebrochen wird (EINTR oder Wiederholung mit SA_RESTART)
fn deliver_pending(f: &mut Frame, id: u32, cr3: u64, cut: Option<u64>) -> bool {
    let (sig, act, old_mask, from) = {
        let _g = proc::LOCK.lock();
        let Some(s) = st(id) else { return false };
        let ready = s.sig_pending & !s.sig_mask;
        if ready == 0 { return false; }
        let sig = ready.trailing_zeros() + 1;
        let act = s.sig_act[sig as usize];
        if act.0 == 0 || act.0 == 1 { return false; }
        s.sig_pending &= !sig_bit(sig);
        // nach dem Handler gilt wieder die Maske von vor ppoll/sigsuspend
        let old = match s.mask_back { Some((t, m)) if t == id => { s.mask_back = None; m } _ => s.sig_mask };
        let mut m = s.sig_mask | act.3;
        if act.1 & 0x4000_0000 == 0 { m |= sig_bit(sig); } // ohne SA_NODEFER waehrend des Handlers sperren
        if act.1 & 0x8000_0000 != 0 { s.sig_act[sig as usize] = (0, 0, 0, 0); } // SA_RESETHAND
        s.sig_mask = m;
        (sig, act, old, s.sig_from[sig as usize])
    };
    if let Some(nr) = cut {
        if act.1 & 0x1000_0000 != 0 && restartable(nr, f) { f.rip -= 2; f.rax = nr; } else { f.rax = err(4); }
    }
    // Aufbau (von oben nach unten): Rote Zone | gesicherte Register | siginfo | ucontext | Ruecksprung
    let mut sp = f.rsp.wrapping_sub(128);
    sp = (sp - FRAME_BYTES as u64) & !15;
    let saved_at = sp;
    let bytes = unsafe { core::slice::from_raw_parts(f as *const Frame as *const u8, FRAME_BYTES) };
    if !put(cr3, saved_at, bytes) { return false; }
    sp -= 128;
    let info_at = sp;
    let mut info = [0u8; 128];
    info[0..4].copy_from_slice(&(sig as i32).to_le_bytes());
    info[16..20].copy_from_slice(&(from as i32).to_le_bytes());
    put(cr3, info_at, &info);
    sp -= 1024;
    let uc_at = sp;
    let mut uc = [0u8; 1024];
    // uc_mcontext.gregs (ab Offset 40): R8..R15, RDI, RSI, RBP, RBX, RDX, RAX, RCX, RSP, RIP, EFL
    let g = [f.r8, f.r9, f.r10, f.r11, f.r12, f.r13, f.r14, f.r15, f.rdi, f.rsi, f.rbp, f.rbx, f.rdx, f.rax, f.rcx, f.rsp, f.rip, f.rflags];
    for (k, v) in g.iter().enumerate() { uc[40 + k * 8..48 + k * 8].copy_from_slice(&v.to_le_bytes()); }
    uc[296..304].copy_from_slice(&old_mask.to_le_bytes()); // uc_sigmask
    uc[1000..1008].copy_from_slice(&SIG_SAVE_MAGIC.to_le_bytes());
    uc[1008..1016].copy_from_slice(&saved_at.to_le_bytes());
    uc[1016..1024].copy_from_slice(&old_mask.to_le_bytes());
    if !put(cr3, uc_at, &uc) { return false; }
    sp = uc_at - 8; // Ruecksprungadresse: Restorer (glibc: __restore_rt -> rt_sigreturn)
    if !put(cr3, sp, &act.2.to_le_bytes()) { return false; }
    f.rip = act.0;
    f.rsp = sp;
    f.rdi = sig as u64;
    f.rsi = info_at;
    f.rdx = uc_at;
    f.rax = 0;
    true
}

fn sigreturn(f: &mut Frame, id: u32, cr3: u64) {
    let uc = f.rsp;
    let ok = get_bytes(cr3, uc + 1000, 24).and_then(|b| {
        let magic = u64::from_le_bytes(b[0..8].try_into().unwrap());
        let saved = u64::from_le_bytes(b[8..16].try_into().unwrap());
        let mask = u64::from_le_bytes(b[16..24].try_into().unwrap());
        if magic != SIG_SAVE_MAGIC { return None; }
        get_bytes(cr3, saved, FRAME_BYTES).map(|fb| (fb, mask))
    });
    match ok {
        Some((fb, mask)) => {
            let mut nf = *f;
            unsafe { core::ptr::copy_nonoverlapping(fb.as_ptr(), &mut nf as *mut Frame as *mut u8, FRAME_BYTES); }
            // nur Benutzer-Selektoren und erlaubte Flags uebernehmen
            nf.cs = crate::gdt::USER_CS as u64;
            nf.ss = crate::gdt::USER_DS as u64;
            nf.rflags = (nf.rflags & 0xCD5) | 0x202;
            *f = nf;
            let _g = proc::LOCK.lock();
            if let Some(s) = st(id) { s.sig_mask = mask; }
        }
        None => finish(f, id, 11, String::from("abgestürzt (kaputter Signal-Rahmen)")),
    }
}

/// Neuer Thread im selben Adressraum (pthread_create ruft clone mit CLONE_VM|CLONE_THREAD)
fn clone_thread(f: &mut Frame, id: u32, cr3: u64, flags: u64, newsp: u64, ptid: u64, ctid: u64, tls: u64) {
    let fs = if flags & 0x80000 != 0 { tls } else { sched::current_fs_base() };
    let mut cf = *f;
    cf.rax = 0;
    if newsp != 0 { cf.rsp = newsp; }
    let _g = proc::LOCK.lock();
    let leader = tgid(id);
    let name = proc::find(leader).map(|p| p.name.clone()).unwrap_or_default();
    let clear = if flags & 0x0020_0000 != 0 { ctid } else { 0 }; // CLONE_CHILD_CLEARTID
    let Some(t) = proc::register_linux_thread(&name, leader, cr3, &cf, fs, clear) else { f.rax = err(EAGAIN); return };
    if flags & 0x0010_0000 != 0 && ptid != 0 { put(cr3, ptid, &t.to_le_bytes()); } // CLONE_PARENT_SETTID
    if flags & 0x0100_0000 != 0 && ctid != 0 { put(cr3, ctid, &t.to_le_bytes()); } // CLONE_CHILD_SETTID
    f.rax = t as u64;
}

fn fork(f: &mut Frame, id: u32, cr3: u64, flags: u64, newsp: u64, ptid: u64, ctid: u64, tls: u64) {
    // eigene Namensraeume (CLONE_NEW*, Sandbox) gibt es nicht
    if flags & 0x7E02_0000 != 0 { f.rax = err(1); return; }
    let fs = if flags & 0x80000 != 0 { tls } else { sched::current_fs_base() };
    let mut child_frame = *f;
    child_frame.rax = 0;
    if newsp != 0 { child_frame.rsp = newsp; }
    // CLONE_VM|CLONE_VFORK (posix_spawn, vfork): das Kind benutzt den Speicher der Eltern, bis es
    // ein anderes Programm startet oder endet; so lange warten die Eltern. Spart das Kopieren
    let vfork = flags & 0x4100 == 0x4100;
    if vfork { sched::arm(); }
    let _g = proc::LOCK.lock();
    let Some(p) = proc::find(tgid(id)) else { f.rax = err(ENOMEM); return };
    let name = p.name.clone();
    let Some(s) = p.linux.as_deref_mut() else { f.rax = err(ENOMEM); return };
    let mut frames = Vec::new();
    let Some(ncr3) = (if vfork { Some(cr3) } else { memory::clone_user(cr3, &mut frames) }) else { memory::free_frames(&frames); f.rax = err(ENOMEM); return };
    let fds: Vec<Option<OpenFile>> = s.fds.iter().map(|e| e.as_ref().map(|fl| { let mut c = dup_file(fl); c.cloexec = fl.cloexec; c })).collect();
    let session = if s.session != 0 { s.session } else { id };
    let mut cs = State::new(&s.exe, s.brk_start, s.mmap_next);
    cs.fds = fds;
    // geteilter Speicher bleibt nach fork geteilt: Einblendungen mitzaehlen
    cs.shm_maps = s.shm_maps.clone();
    for &(i, _, _) in &cs.shm_maps { if let Some(Some(m)) = shms().get_mut(i) { m.maps += 1; } }
    cs.brk = s.brk;
    cs.free_ranges = s.free_ranges.clone();
    cs.big = s.big.clone();
    cs.cage = s.cage.clone();
    cs.cwd = s.cwd.clone();
    cs.session = session;
    cs.pgid = if s.pgid != 0 { s.pgid } else { session };
    cs.parent = id;
    cs.sig_act = s.sig_act.clone();
    cs.sig_mask = s.sig_mask;
    let Some(child) = proc::register_linux_child(&name, ncr3, frames, &child_frame, fs, cs) else { f.rax = err(ENOMEM); return };
    if flags & 0x0100_0000 != 0 && ctid != 0 { memory::write_user(ncr3, ctid, &(child as u32).to_le_bytes()); }
    if flags & 0x0010_0000 != 0 && ptid != 0 { memory::write_user(cr3, ptid, &(child as u32).to_le_bytes()); }
    if let Some(s) = st(id) { s.children.push(child); }
    f.rax = child as u64;
    if vfork {
        if let Some(c) = proc::find(child) { c.vfork_of = tgid(id); c.vfork_task = id; }
        if let Some(p) = proc::find(id) { p.in_service = true; } // nicht durch Signale abbrechen
        drop(_g);
        sched::block_armed(f, TaskState::Blocked);
    }
}

/// Sperre holen, notfalls warten
fn lock_wait(f: &mut Frame, id: u32, cr3: u64, fd: u64, kind: u8, range: (u64, u64), what: u16, wait: bool) {
    if let Some(r) = lock_try(id, fd, kind, range, what) { f.rax = r; return; }
    if !wait { f.rax = err(EAGAIN); return; }
    start_netd();
    add_check(id, Box::new(move || if alive(id, cr3) { lock_try(id, fd, kind, range, what) } else { Some(0) }));
    sched::block_current(f, TaskState::Blocked);
}

/// Beendetes Kind fuer waitid abholen. None = noch keins
fn waitid_try(id: u32, cr3: u64, pid: i64, info: u64, keep: bool, nohang: bool) -> Option<u64> {
    let _g = proc::LOCK.lock();
    let Some(s) = st(id) else { return Some(err(10)) };
    let want = |c: u32| pid <= 0 || pid == c as i64;
    let mut b = [0u8; 128];
    if let Some(k) = s.exited.iter().position(|(c, _)| want(*c)) {
        let (c, stv) = s.exited[k];
        if !keep { s.exited.remove(k); }
        let sig = stv & 0x7f;
        let (code, val) = if sig == 0 { (1, stv >> 8 & 0xff) } else { (if stv & 0x80 != 0 { 3 } else { 2 }, sig) };
        b[0..4].copy_from_slice(&17u32.to_le_bytes()); // SIGCHLD
        b[8..12].copy_from_slice(&(code as i32).to_le_bytes());
        b[16..20].copy_from_slice(&c.to_le_bytes());
        b[24..28].copy_from_slice(&(val as i32).to_le_bytes());
    } else if !s.children.iter().any(|&c| want(c)) { return Some(err(10)); } // ECHILD
    else if !nohang { return None; }
    Some(if info == 0 || put(cr3, info, &b) { 0 } else { err(EFAULT) })
}

fn wait4(f: &mut Frame, id: u32, cr3: u64, pid: i64, status: u64, options: u64) {
    sched::arm();
    if wait4_inner(f, id, cr3, pid, status, options) { sched::block_armed(f, TaskState::Blocked); } else { sched::disarm(); }
}

/// true = muss warten
fn wait4_inner(f: &mut Frame, id: u32, cr3: u64, pid: i64, status: u64, options: u64) -> bool {
    let _g = proc::LOCK.lock();
    let Some(s) = st(id) else { f.rax = err(10); return false };
    let want = |c: u32| pid == -1 || pid == 0 || pid == c as i64;
    if let Some(k) = s.exited.iter().position(|(c, _)| want(*c)) {
        let (c, stv) = s.exited.remove(k);
        if status != 0 { put(cr3, status, &stv.to_le_bytes()); }
        f.rax = c as u64;
        return false;
    }
    if !s.children.iter().any(|&c| want(c)) { f.rax = err(10); return false; } // ECHILD
    if options & 1 != 0 { f.rax = 0; return false; } // WNOHANG
    s.wait = Some((pid, status));
    true
}

/// Ende mit Status (exit-Code oder Signal)
fn finish(f: &mut Frame, id: u32, status: i32, msg: String) {
    let ids = { let _g = proc::LOCK.lock(); let mut v = proc::threads_of(id); v.push(id); v };
    let used = sched::cpu_ms(&ids);
    { let _g = proc::LOCK.lock(); if let Some(s) = st(id) { s.cpu_exit = used + s.thread_cpu; } }
    // Dateien ihrer Daten zurueckschreiben passiert beim close; hier: Pipes schliessen
    // und die Eltern sofort benachrichtigen (nicht erst beim Aufraeumen)
    let wakes = {
        let _g = proc::LOCK.lock();
        if let Some(p) = proc::find(id) {
            p.done = Some(msg);
            if let Some(s) = p.linux.as_deref_mut() { s.exit_status = status; }
        }
        on_exit_locked(id)
    };
    for (p, n) in wakes { sched::wake(p, n); }
    notify_parents();
    sched::exit_current(f);
}

fn getdents(id: u32, cr3: u64, fd: u64, buf: u64, len: u64) -> u64 {
    let _g = proc::LOCK.lock();
    let Some(s) = st(id) else { return err(EBADF) };
    let Some(fl) = s.fds.get_mut(fd as usize).and_then(|e| e.as_mut()) else { return err(EBADF) };
    if !matches!(fl.kind, Kind::Dir) { return err(ENOTDIR); }
    let mut out: Vec<u8> = Vec::new();
    while fl.pos < fl.entries.len() {
        let (name, dir) = &fl.entries[fl.pos];
        let reclen = (19 + name.len() + 1 + 7) & !7;
        if out.len() + reclen > len as usize { break; }
        let mut rec = vec![0u8; reclen];
        let full = resolve(&fl.path, name);
        rec[0..8].copy_from_slice(&ino_of(&full).to_le_bytes());
        rec[8..16].copy_from_slice(&((fl.pos + 1) as u64).to_le_bytes());
        rec[16..18].copy_from_slice(&(reclen as u16).to_le_bytes());
        rec[18] = if *dir { 4 } else { 8 };
        rec[19..19 + name.len()].copy_from_slice(name.as_bytes());
        out.extend_from_slice(&rec);
        fl.pos += 1;
    }
    if out.is_empty() && fl.pos < fl.entries.len() { return err(EINVAL); }
    if put(cr3, buf, &out) { out.len() as u64 } else { err(EFAULT) }
}

/// Freien Bereich eintragen (sortiert, Nachbarn verschmelzen)
fn free_add(v: &mut Vec<(u64, u64)>, start: u64, len: u64) {
    if len == 0 { return; }
    free_remove(v, start, len); // doppelte Freigabe nicht doppelt zaehlen
    let k = v.partition_point(|r| r.0 < start);
    v.insert(k, (start, len));
    // mit dem rechten Nachbarn verschmelzen
    if k + 1 < v.len() && v[k].0 + v[k].1 == v[k + 1].0 { v[k].1 += v[k + 1].1; v.remove(k + 1); }
    // mit dem linken Nachbarn verschmelzen
    if k > 0 && v[k - 1].0 + v[k - 1].1 == v[k].0 { v[k - 1].1 += v[k].1; v.remove(k); }
    if v.len() > 8192 { v.remove(0); } // Grenze: kleinster Verlust, nur weniger Wiederverwendung
}

/// Lange genug wartende Freigaben (50 ms) in die Liste der freien Bereiche uebernehmen
fn free_ripen(s: &mut State) {
    let now = crate::idt::ticks();
    let mut k = 0;
    while k < s.free_pending.len() {
        let (a, l, t) = s.free_pending[k];
        if now >= t + 50 { s.free_pending.swap_remove(k); free_add(&mut s.free_ranges, a, l); } else { k += 1; }
    }
}

/// Ersten passenden freien Bereich nehmen
fn free_take(v: &mut Vec<(u64, u64)>, len: u64) -> Option<u64> {
    let k = v.iter().position(|r| r.1 >= len)?;
    let a = v[k].0;
    if v[k].1 == len { v.remove(k); } else { v[k].0 += len; v[k].1 -= len; }
    Some(a)
}

/// Bereich ist (wieder) belegt (MAP_FIXED): aus der Liste entfernen
fn free_remove(v: &mut Vec<(u64, u64)>, start: u64, len: u64) {
    let end = start + len;
    let mut out = Vec::with_capacity(v.len() + 1);
    for &(a, l) in v.iter() {
        let b = a + l;
        if b <= start || a >= end { out.push((a, l)); continue; }
        if a < start { out.push((a, start - a)); }
        if b > end { out.push((end, b - end)); }
    }
    *v = out;
}

fn brk(id: u32, cr3: u64, want: u64) -> u64 {
    let _g = proc::LOCK.lock();
    let Some(p) = proc::find(tgid(id)) else { return 0 };
    let frames = &mut p.frames;
    let Some(s) = p.linux.as_deref_mut() else { return 0 };
    if want < s.brk_start || want > BRK_LIMIT { return s.brk; }
    let mut page = (s.brk + PAGE - 1) & !(PAGE - 1);
    let end = (want + PAGE - 1) & !(PAGE - 1);
    let first = page;
    while page < end {
        // nur reservieren: Speicher wird beim ersten Zugriff angelegt
        if !memory::reserve_user_page(cr3, page, frames, false) { return s.brk; }
        page += PAGE;
    }
    if end > first { memory::set_user_nx(cr3, first, end - first, true); }
    s.brk = want;
    want
}

#[allow(clippy::too_many_arguments)]
fn mmap(id: u32, cr3: u64, addr: u64, len: u64, prot: u64, flags: u64, fd: u64, off: u64) -> u64 {
    // geteilter Speicher (memfd): dieselben Seiten in jedes Programm einblenden
    if flags & 0x20 == 0 && fd as i64 >= 0 {
        let shm = { let _g = proc::LOCK.lock(); st(id).and_then(|s| s.fds.get(fd as usize)).and_then(|e| e.as_ref()).and_then(|fl| if let Kind::Shm(i) = fl.kind { Some(i) } else { None }) };
        if let Some(i) = shm { return mmap_shm(id, cr3, addr, len, prot, flags, i, off); }
    }
    if len == 0 { return err(EINVAL); }
    // sofort nutzbar hoechstens 16 GiB am Stueck, reine Reservierungen (PROT_NONE) bis zum ganzen Adressraum
    if len > if prot == 0 { memory::USER_SIZE } else { 16 << 30 } { return err(ENOMEM); }
    let len_p = (len + PAGE - 1) & !(PAGE - 1);
    // reine Reservierungen belegen erst beim Benutzen Speicher; Dateiinhalte sofort
    if flags & 0x20 == 0 && !enough_ram(len_p) { return err(ENOMEM); }
    let _g = proc::LOCK.lock();
    let Some(p) = proc::find(tgid(id)) else { return err(ENOMEM) };
    let frames = &mut p.frames;
    let Some(s) = p.linux.as_deref_mut() else { return err(ENOMEM) };
    let fixed = flags & 0x10 != 0;
    let anon = flags & 0x20 != 0;
    let start = if fixed {
        if addr & (PAGE - 1) != 0 || addr < USER_BASE || addr.checked_add(len_p).map_or(true, |e| e > MMAP_END) { return err(EINVAL); }
        free_remove(&mut s.free_ranges, addr, len_p);
        shm_unmap(s, addr, addr + len_p);
        s.free_pending.retain(|&(a, l, _)| a + l <= addr || a >= addr + len_p);
        addr
    } else if let Some(a) = { free_ripen(s); free_take(&mut s.free_ranges, len_p) } {
        a // frueher freigegebener Bereich
    } else {
        if s.mmap_next + len_p > MMAP_END { return err(ENOMEM); }
        let a = s.mmap_next;
        s.mmap_next += len_p;
        a
    };
    if anon && !fixed && prot == 0 && len_p >= 64 << 20 {
        s.big.push((start, len_p));
        return start;
    }
    let mut page = start;
    while page < start + len_p {
        // nur reservieren; angelegt wird beim ersten Zugriff
        if !memory::reserve_user_page(cr3, page, frames, fixed) { return err(ENOMEM); }
        page += PAGE;
    }
    if !anon {
        let Some(fl) = s.fds.get(fd as usize).and_then(|e| e.as_ref()) else { return err(EBADF) };
        if !matches!(fl.kind, Kind::File) { return err(EINVAL); }
        // Bibliotheken und Schriften nur lesen: Seiten mit allen Programmen teilen
        if prot & 2 == 0 && flags & 0x01 == 0 && off & (PAGE - 1) == 0 && cacheable(&fl.path) {
            let mut page = start;
            let mut ok = true;
            while page < start + len_p {
                let fo = off + (page - start);
                match pcache_page(&fl.path, &fl.data, fo) {
                    Some(phys) => { if !memory::map_cache_page(cr3, page, phys, prot & 4 == 0, frames) { return err(ENOMEM); } }
                    None => { ok = false; break; }
                }
                page += PAGE;
            }
            if ok { return start; }
            // Cache voll: normal kopieren (bereits geteilte Seiten zuerst in eigene umwandeln)
            if !memory::cow_cache(cr3, start, len_p) { return err(ENOMEM); }
            memory::set_user_prot(cr3, start, len_p, 3);
        }
        let o = (off as usize).min(fl.data.len());
        let n = (len as usize).min(fl.data.len() - o);
        if !memory::write_user(cr3, start, &fl.data[o..o + n]) { return err(EFAULT); }
    }
    memory::set_user_prot(cr3, start, len_p, prot);
    start
}

/// mremap: Einblendung verkleinern oder (durch Umhaengen der Seiten, ohne Kopie) vergroessern
fn mremap(id: u32, cr3: u64, old: u64, old_len: u64, new_len: u64, flags: u64, want: u64) -> u64 {
    if old & (PAGE - 1) != 0 || old_len == 0 || new_len == 0 || flags & !3 != 0 || flags == 2 { return err(EINVAL); }
    let round = |v: u64| v.checked_add(PAGE - 1).map(|x| x & !(PAGE - 1));
    let (Some(ol), Some(nl)) = (round(old_len), round(new_len)) else { return err(EINVAL) };
    if old < BRK_LIMIT || old.checked_add(ol).map_or(true, |e| e > MMAP_END) || nl > USER_SIZE { return err(EFAULT); }
    let _g = proc::LOCK.lock();
    let Some(p) = proc::find(tgid(id)) else { return err(ENOMEM) };
    let frames = &mut p.frames;
    let Some(s) = p.linux.as_deref_mut() else { return err(ENOMEM) };
    let now = crate::idt::ticks();
    let drop_range = |s: &mut State, a: u64, l: u64| {
        memory::unmap_user(cr3, a, l);
        shm_unmap(s, a, a + l);
        if s.free_pending.len() < 8192 { s.free_pending.push((a, l, now)); }
    };
    let fixed = flags & 2 != 0;
    if !fixed && nl <= ol {
        if nl < ol { drop_range(s, old + nl, ol - nl); }
        return old;
    }
    // Nicht eingeblendeten Bereich ablehnen; das Ausfuehrungsrecht gilt auch fuer den Zuwachs
    if !memory::user_reserved(cr3, old) || !memory::user_reserved(cr3, old + ol - PAGE) { return err(EFAULT); }
    let prot = memory::user_prot(cr3, old + ol - PAGE);
    if flags & 1 == 0 { return err(ENOMEM); }
    let to = if fixed {
        if want & (PAGE - 1) != 0 || want < BRK_LIMIT || want.checked_add(nl).map_or(true, |e| e > MMAP_END) { return err(EINVAL); }
        if want < old + ol && old < want + nl { return err(EINVAL); }
        memory::unmap_user(cr3, want, nl);
        shm_unmap(s, want, want + nl);
        free_remove(&mut s.free_ranges, want, nl);
        s.free_pending.retain(|&(a, l, _)| a + l <= want || a >= want + nl);
        want
    } else if let Some(a) = { free_ripen(s); free_take(&mut s.free_ranges, nl) } { a } else {
        if s.mmap_next + nl > MMAP_END { return err(ENOMEM); }
        let a = s.mmap_next;
        s.mmap_next += nl;
        a
    };
    let mv = ol.min(nl);
    // Zuwachs zuerst reservieren: geht das schief, bleibt die alte Einblendung unberuehrt
    let mut page = to + mv;
    while page < to + nl {
        if !memory::reserve_user_page(cr3, page, frames, false) { return err(ENOMEM); }
        page += PAGE;
    }
    if nl > mv { memory::set_user_prot(cr3, to + mv, nl - mv, prot); }
    if !memory::move_user(cr3, old, to, mv, frames) { return err(ENOMEM); }
    // geteilter Speicher zieht mit um
    let moved: Vec<(usize, u64, u64)> = s.shm_maps.iter().filter(|m| m.1 < old + mv && m.2 > old)
        .map(|&(i, a, b)| (i, to + (a.max(old) - old), to + (b.min(old + mv) - old))).collect();
    for m in moved { if let Some(Some(x)) = shms().get_mut(m.0) { x.maps += 1; s.shm_maps.push(m); } }
    drop_range(s, old, ol);
    to
}

// ------------------------------------------------------------------ Dateidienst

/// Abgestuerzt (unter proc::LOCK): Status wie bei SIGSEGV
pub(crate) fn mark_crashed(p: &mut proc::Proc) {
    if let Some(s) = p.linux.as_deref_mut() { s.exit_status = 11; }
}

/// Bleibt nach `bytes` noch genug freier Speicher fuer den Kernel (32 MiB Reserve)?
/// Sonst koennte ein Programm mit einem riesigen mmap das ganze System lahmlegen.
fn enough_ram(bytes: u64) -> bool {
    let m = memory::stats();
    let need = bytes / PAGE + 8192;
    (m.frames_free as u64) > need
}

// ------------------------------------------------------------------ Seiten-Cache fuer Bibliotheken

/// (Pfad, Dateigroesse, Seitenversatz) -> physische Seite; wird nie freigegeben (Bibliotheken
/// bleiben im Speicher), aber bei Aenderung der Datei verworfen
static PC_LOCK: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
static mut PCACHE: BTreeMap<(String, usize, u64), u64> = BTreeMap::new();
static PC_PAGES: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);
const PC_MAX: usize = 96 * 1024; // hoechstens 384 MiB

fn pcache<R>(f: impl FnOnce(&mut BTreeMap<(String, usize, u64), u64>) -> R) -> R {
    while PC_LOCK.compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed).is_err() { core::hint::spin_loop(); }
    let r = f(unsafe { &mut *core::ptr::addr_of_mut!(PCACHE) });
    PC_LOCK.store(false, Ordering::Release);
    r
}

fn cacheable(p: &str) -> bool {
    p.starts_with("/lib/") || p.starts_with("/usr/lib/") || p.starts_with("/lib64/") || p.starts_with("/usr/share/fonts/")
}

/// Seite der Datei ab `fo` aus dem Cache (bei Bedarf angelegt). None = Cache voll.
fn pcache_page(path: &str, data: &[u8], fo: u64) -> Option<u64> {
    let key = (String::from(path), data.len(), fo);
    if let Some(p) = pcache(|c| c.get(&key).copied()) { return Some(p); }
    if PC_PAGES.load(Ordering::Relaxed) >= PC_MAX { return None; }
    let phys = memory::shared_page()?;
    let o = (fo as usize).min(data.len());
    let n = (data.len() - o).min(PAGE as usize);
    unsafe { core::ptr::copy_nonoverlapping(data.as_ptr().add(o), phys as *mut u8, n) };
    let (got, dup) = pcache(|c| match c.get(&key) {
        Some(&p) => (p, true), // gleichzeitig angelegt
        None => { c.insert(key, phys); (phys, false) }
    });
    if dup { memory::free_pages(phys, 0); } else { PC_PAGES.fetch_add(1, Ordering::Relaxed); }
    Some(got)
}

/// Datei wurde geaendert: alte Seiten nicht mehr fuer neue Einblendungen verwenden
fn pcache_forget(path: &str) {
    if !cacheable(path) { return; }
    pcache(|c| c.retain(|k, _| k.0 != path));
}

// ------------------------------------------------------------------ Kaefig fuer Programme
//
// Ein Programm mit Kontakt zu fremden Inhalten (Firefox) sperrt sich vor dem Start selbst ein:
// prctl(CAGE_NR, Liste) mit Zeilen "r /ordner" (nur lesen und starten) und "w /ordner" (lesen und
// schreiben, aber nichts starten). Alles andere ist unsichtbar. Dazu: keine Server, keine fremden
// Prozesse, kein X11, keine Terminals. Der Kernel setzt das durch; selbst ein vollstaendig
// uebernommenes Programm kommt damit nicht an die uebrigen Dateien.

pub const CAGE_NR: u64 = 0x524F_5354;
struct Cage { id: u32, read: Vec<String>, write: Vec<String> }
static CAGE_IDS: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(1);

fn under(p: &str, dir: &str) -> bool { dir == "/" || p == dir || (p.starts_with(dir) && p.as_bytes().get(dir.len()) == Some(&b'/')) }
impl Cage {
    fn writes(&self, p: &str) -> bool { self.write.iter().any(|d| under(p, d)) }
    fn reads(&self, p: &str) -> bool {
        self.writes(p) || self.read.iter().any(|d| under(p, d)) || ["/proc", "/sys", "/dev"].iter().any(|d| under(p, d))
    }
    /// Lesbar oder ein Ordner auf dem Weg dorthin
    fn sees(&self, p: &str) -> bool { self.reads(p) || self.read.iter().chain(&self.write).any(|d| under(d, p)) }
    fn runs(&self, p: &str) -> bool { !self.writes(p) && self.read.iter().any(|d| under(p, d)) }
}

fn cage_of(id: u32) -> Option<Arc<Cage>> { let _g = proc::LOCK.lock(); st(id).and_then(|s| s.cage.clone()) }
/// Kennung des Kaefigs, 0 = keiner (unter proc::LOCK)
fn cage_id(id: u32) -> u32 { st(id).and_then(|s| s.cage.as_ref()).map_or(0, |c| c.id) }

fn cage_enter(id: u32, text: &str) -> u64 {
    let mut c = Cage { id: CAGE_IDS.fetch_add(1, Ordering::Relaxed), read: Vec::new(), write: Vec::new() };
    for l in text.lines() {
        let Some((k, p)) = l.split_once(' ') else { return err(EINVAL) };
        if !p.starts_with('/') || c.read.len() + c.write.len() >= 64 { return err(EINVAL); }
        let p = resolve("/", p);
        match k { "r" => c.read.push(p), "w" => c.write.push(p), _ => return err(EINVAL) }
    }
    let _g = proc::LOCK.lock();
    let Some(s) = st(id) else { return err(EINVAL) };
    if s.cage.is_some() { return err(1); } // EPERM: nie wieder aendern
    s.cage = Some(Arc::new(c));
    0
}

/// Verbietet der Kaefig diesen Dateizugriff? Ergebnis = Fehlernummer
fn cage_denies(pid: u32, op: &Op) -> Option<u64> {
    let c = cage_of(pid)?;
    let r = cage_rule(&c, op)?;
    if NTRACE { match op {
        Op::Open { path, .. } | Op::Stat { path, .. } | Op::Statx { path, .. } | Op::Chdir(path) | Op::Mkdir(path) | Op::Unlink(path) | Op::Exec { path, .. } => dbg(&format!("KAEFIG {} {}\n", path, r as i64)),
        Op::Link(a, b) | Op::Rename { from: a, to: b, .. } => dbg(&format!("KAEFIG {} -> {} {}\n", a, b, r as i64)),
        _ => {}
    } }
    Some(r)
}

fn cage_rule(c: &Cage, op: &Op) -> Option<u64> {
    // unsichtbar -> "gibt es nicht", sichtbar, aber geschuetzt -> "kein Recht"
    let see = |p: &str| if c.sees(p) { None } else { Some(err(ENOENT)) };
    let change = |p: &str| if c.writes(p) { None } else if c.sees(p) { Some(err(13)) } else { Some(err(ENOENT)) };
    match op {
        Op::Open { path, flags, .. } => if flags & (3 | 0x40 | 0x200) != 0 { change(path) } else { see(path) },
        Op::Stat { path, .. } | Op::Statx { path, .. } | Op::Chdir(path) => see(path),
        Op::Mkdir(p) => if c.sees(p) && crate::fs::is_dir(p) { Some(err(EEXIST)) } else { change(p) },
        Op::Unlink(p) => change(p),
        // Ein Verweis ist bei RostFS eine Kopie: Quelle lesen, Ziel schreiben
        Op::Link(a, b) => if c.reads(a) { change(b) } else { Some(err(ENOENT)) },
        Op::Rename { from, to, .. } => change(from).or_else(|| change(to)),
        Op::Exec { path, .. } => if c.runs(path) || (path == "/bin/sh" && c.runs("/bin/bash")) { None } else if c.sees(path) { Some(err(13)) } else { Some(err(ENOENT)) },
        // Sichern bereits geoeffneter Dateien: beim Oeffnen geprueft
        Op::Flush { .. } | Op::FlushExit { .. } | Op::Sync(_) | Op::StatFs { .. } => None,
    }
}

fn system_path(p: &str) -> bool { p == "/system" || p.starts_with("/system/") }

/// Laeuft im Kernel-Task "programmdienst": Dateisystem-Zugriffe fuer Linux-Programme
pub fn service(pid: u32, cr3: u64, op: Op) -> u64 {
    if !NTRACE { return serve(pid, cr3, op); }
    let what = match &op {
        Op::Open { path, flags, .. } => format!("open {} {:#x}", path, flags),
        Op::Stat { path, .. } | Op::Statx { path, .. } => format!("stat {}", path),
        Op::Exec { path, argv, .. } => format!("exec {} {:?}", path, argv),
        Op::Rename { from, to, .. } => format!("rename {} {}", from, to),
        Op::Mkdir(p) | Op::Unlink(p) => format!("mkdir/unlink {}", p),
        _ => return serve(pid, cr3, op),
    };
    let r = serve(pid, cr3, op);
    dbg(&format!("[{}:{} {} = {}]\n", crate::idt::ticks(), pid, what, r as i64));
    r
}

fn serve(pid: u32, cr3: u64, op: Op) -> u64 {
    // /system (Einstellungen, PIN-Pruefwert, Update-Quelle, Zertifikate) ist fuer
    // Linux-Programme tabu: ansehen (stat) ja, lesen/aendern/loeschen nein
    let blocked = match &op {
        Op::Open { path, .. } | Op::Mkdir(path) | Op::Unlink(path) | Op::Chdir(path) | Op::Flush { path, .. } | Op::Exec { path, .. } => system_path(path),
        Op::Rename { from: a, to: b, .. } | Op::Link(a, b) => system_path(a) || system_path(b),
        Op::Sync(Some((path, _))) => system_path(path),
        Op::Sync(None) => false,
        Op::FlushExit { .. } => false, // prueft jede Datei selbst
        Op::Stat { .. } | Op::Statx { .. } | Op::StatFs { .. } => false,
    };
    if blocked { return err(13); } // EACCES
    if let Some(e) = cage_denies(pid, &op) { return e; }
    match op {
        Op::Open { path, flags, dirfd_ok } => {
            if !dirfd_ok { return err(ENOSYS); }
            if let Some(data) = proc_file(pid, &path).or_else(|| virtual_file(&path)) {
                let fl = OpenFile { kind: Kind::File, path: path.clone(), writable: false, append: false, cloexec: flags & 0x80000 != 0, entries: Vec::new(), desc: Desc::new(Arc::new(data), false) };
                let _g = proc::LOCK.lock();
                let Some(p) = proc::find(tgid(pid)) else { return err(EBADF) };
                let Some(s) = p.linux.as_deref_mut() else { return err(EBADF) };
                let fd = s.fds.iter().position(|e| e.is_none()).unwrap_or(s.fds.len());
                if fd == s.fds.len() { s.fds.push(None); }
                s.fds[fd] = Some(fl);
                return fd as u64;
            }
            let acc = flags & 3;
            let creat = flags & 0x40 != 0;
            let excl = flags & 0x80 != 0;
            let trunc = flags & 0x200 != 0;
            let append = flags & 0x400 != 0;
            let want_dir = flags & 0x10000 != 0;
            let is_dir = path == "/" || crate::fs::is_dir(&path);
            let exists = is_dir || crate::fs::exists(&path);
            let mut fl = if is_dir {
                if acc != 0 { return err(EISDIR); }
                let mut entries = vec![(String::from("."), true), (String::from(".."), true)];
                if let Ok(list) = crate::fs::list(&path) { 
                    let cage = cage_of(pid);
                    let at = if path == "/" { "" } else { path.as_str() };
                    for e in list { if cage.as_ref().map_or(true, |c| c.sees(&format!("{}/{}", at, e.name))) { entries.push((e.name, e.dir)); } }
                 }
                OpenFile { kind: Kind::Dir, path: path.clone(), writable: false, append: false, cloexec: false, entries, desc: Desc::new(Arc::new(Vec::new()), false) }
            } else {
                if want_dir { return err(if exists { ENOTDIR } else { ENOENT }); }
                if exists && creat && excl { return err(EEXIST); }
                if !exists && !creat { return err(ENOENT); }
                // schon offen? Dann denselben Inhalt benutzen
                let open = { let _g = proc::LOCK.lock(); inode_of(&path) };
                let ino = match open {
                    Some(i) => i,
                    None => {
                        // neue Dateien sofort anlegen: stat, rename usw. sollen sie finden
                        if !exists { if crate::fs::write(&path, &[]).is_err() { return err(ENOENT); } }
                        let data = if exists && !trunc {
                            match crate::fs::read_shared(&path) { Ok(d) => d, Err(e) if e.starts_with("Zu wenig") => return err(ENOMEM), Err(_) => return err(ENOENT) }
                        } else { Arc::new(Vec::new()) };
                        let i = Arc::new(Inode(core::cell::UnsafeCell::new(InodeData { name: path.clone(), data, dirty: false, gone: false, locks: Vec::new() })));
                        let _g = proc::LOCK.lock();
                        let t = inodes();
                        if t.len() > 256 { t.retain(|_, w| w.strong_count() > 0); }
                        t.insert(path.clone(), Arc::downgrade(&i));
                        i
                    }
                };
                if trunc && acc != 0 {
                    let _g = proc::LOCK.lock();
                    let d = inode_mut(&ino);
                    d.data = Arc::new(Vec::new());
                    d.dirty = true;
                }
                OpenFile { kind: Kind::File, path: path.clone(), writable: acc != 0, append, cloexec: false, entries: Vec::new(), desc: Desc::of(ino) }
            };
            fl.cloexec = flags & 0x80000 != 0;
            let _g = proc::LOCK.lock();
            let Some(p) = proc::find(tgid(pid)) else { return err(EBADF) };
            if p.cr3 != cr3 { return err(EBADF); }
            let Some(s) = p.linux.as_deref_mut() else { return err(EBADF) };
            let fd = s.fds.iter().position(|e| e.is_none()).unwrap_or(s.fds.len());
            if fd >= 1024 { return err(24); }
            if fd == s.fds.len() { s.fds.push(None); }
            s.fds[fd] = Some(fl);
            fd as u64
        }
        Op::Statx { path, buf } => {
            let chr = path.starts_with("/dev/") && dev_exists(&path);
            let virt = if chr { None } else { proc_file(pid, &path).or_else(|| virtual_file(&path)).map(|d| d.len() as u64) };
            let (exists, dir, size) = if path == "/" { (true, true, 4096) } else if chr { (true, false, 0) } else if let Some(n) = virt { (true, false, n) } else {
                match crate::fs::stat(&path) {
                    Some(e) => (true, e.dir, if e.dir { 4096 } else { open_size(&path).unwrap_or(e.size) }),
                    None => (false, false, 0),
                }
            };
            if !exists { return err(ENOENT); }
            let b = statx_bytes(size, dir, chr, ino_of(&path));
            let alive = { let _g = proc::LOCK.lock(); proc::find(pid).map_or(false, |p| p.cr3 == cr3) };
            if alive && put(cr3, buf, &b) { 0 } else { err(EFAULT) }
        }
        Op::Stat { path, buf } => {
            let chr = path.starts_with("/dev/") && dev_exists(&path);
            let (exists, dir, size) = if path == "/" { (true, true, 4096) } else if chr { (true, false, 0) } else if let Some(d) = proc_file(pid, &path).or_else(|| virtual_file(&path)) { (true, false, d.len() as u64) } else {
                match crate::fs::stat(&path) {
                    Some(e) => (true, e.dir, if e.dir { 4096 } else { open_size(&path).unwrap_or(e.size) }),
                    None => (false, false, 0),
                }
            };
            if !exists { return err(ENOENT); }
            if buf == 0 { return 0; } // access()
            let b = stat_bytes(size, dir, chr, ino_of(&path));
            let alive = { let _g = proc::LOCK.lock(); proc::find(pid).map_or(false, |p| p.cr3 == cr3) };
            if alive && put(cr3, buf, &b) { 0 } else { err(EFAULT) }
        }
        Op::StatFs { buf } => {
            let (blocks, free) = crate::fs::info().map_or((262144u64, 131072u64), |i| (i.blocks, i.free_blocks));
            let mut b = [0u8; 120];
            b[0..8].copy_from_slice(&0x52535446u64.to_le_bytes()); // f_type "RSTF"
            b[8..16].copy_from_slice(&4096u64.to_le_bytes());      // f_bsize
            b[16..24].copy_from_slice(&blocks.to_le_bytes());
            b[24..32].copy_from_slice(&free.to_le_bytes());
            b[32..40].copy_from_slice(&free.to_le_bytes());
            b[40..48].copy_from_slice(&1_000_000u64.to_le_bytes()); // f_files
            b[48..56].copy_from_slice(&900_000u64.to_le_bytes());
            b[64..72].copy_from_slice(&255u64.to_le_bytes());       // f_namelen
            b[72..80].copy_from_slice(&4096u64.to_le_bytes());      // f_frsize
            if alive(pid, cr3) && put(cr3, buf, &b) { 0 } else { err(EFAULT) }
        }
        Op::Mkdir(path) => {
            if crate::fs::exists(&path) { return err(EEXIST); }
            match crate::fs::mkdir(&path) { Ok(()) => 0, Err(_) => err(ENOENT) }
        }
        Op::Unlink(path) => {
            // noch offene Dateien leben ohne Namen weiter
            { let _g = proc::LOCK.lock(); if let Some(i) = inode_of(&path) { inode_mut(&i).gone = true; } inodes().remove(&path); }
            pcache_forget(&path); match crate::fs::delete(&path) { Ok(()) => 0, Err(_) => err(ENOENT) } }
        Op::Chdir(path) => {
            if path != "/" && !crate::fs::is_dir(&path) { return err(ENOENT); }
            let _g = proc::LOCK.lock();
            if let Some(s) = st(pid) { s.cwd = path; }
            0
        }
        Op::Flush { path, data } => { pcache_forget(&path); match crate::fs::write_shared(&path, data) { Ok(()) => 0, Err(_) => err(28) } }
        Op::FlushExit { files, nr } => {
            for (path, data) in files { if !system_path(&path) { pcache_forget(&path); let _ = crate::fs::write_shared(&path, data); } }
            nr
        }
        Op::Sync(todo) => {
            let r = match todo { Some((path, data)) => { pcache_forget(&path); match crate::fs::write_shared(&path, data) { Ok(()) => 0, Err(_) => err(28) } } None => 0 };
            crate::fs::sync();
            r
        }
        Op::Link(a, b) => {
            save_open(&a);
            if crate::fs::exists(&b) { err(17) } // EEXIST
            else { match crate::fs::read_shared(&a) { Ok(d) => match crate::fs::write_shared(&b, d) { Ok(()) => 0, Err(_) => err(28) }, Err(_) => err(ENOENT) } }
        }
        Op::Rename { from: a, to: b, keep } => {
            pcache_forget(&a); pcache_forget(&b);
            if !crate::fs::exists(&a) { return err(ENOENT); }
            if keep && crate::fs::exists(&b) { return err(EEXIST); }
            if a == b { return 0; }
            let inside = format!("{}/", a);
            if b.starts_with(&inside) { return err(EINVAL); }
            let (da, db) = (crate::fs::is_dir(&a), crate::fs::exists(&b) && crate::fs::is_dir(&b));
            if db && !da { return err(EISDIR); }
            if da && !db && crate::fs::exists(&b) { return err(ENOTDIR); }
            // erst der Inhalt, dann der neue Name: nach einem Absturz ist die alte oder die neue Datei ganz da
            save_open(&a);
            if crate::fs::rename_over(&a, &b).is_err() { return err(if db { 39 } else { ENOENT }); }
            let _g = proc::LOCK.lock();
            if let Some(i) = inode_of(&b) { inode_mut(&i).gone = true; }
            inodes().remove(&b);
            // offene Dateien ziehen mit um, auch die in einem umbenannten Ordner
            let moved: Vec<String> = inodes().keys().filter(|k| **k == a || k.starts_with(&inside)).cloned().collect();
            for k in moved {
                let Some(w) = inodes().remove(&k) else { continue };
                let Some(i) = w.upgrade() else { continue };
                let n = format!("{}{}", b, &k[a.len()..]);
                inode_mut(&i).name = n.clone();
                inodes().insert(n, w);
            }
            0
        }
        Op::Exec { path, argv, envp } => exec(pid, cr3, path, argv, envp),
    }
}

/// Ungesicherte Aenderungen einer offenen Datei aufs Laufwerk bringen
fn save_open(path: &str) {
    let todo = {
        let _g = proc::LOCK.lock();
        inode_of(path).and_then(|i| { let d = inode_mut(&i); if d.dirty { d.dirty = false; Some(d.data.clone()) } else { None } })
    };
    if let Some(data) = todo { pcache_forget(path); let _ = crate::fs::write_shared(path, data); }
}

/// execve: neues Programm in den bestehenden Prozess laden
fn exec(pid: u32, cr3: u64, mut path: String, mut argv: Vec<String>, envp: Vec<String>) -> u64 {
    if path == "/bin/sh" && !crate::fs::exists(&path) { path = String::from("/bin/bash"); }
    if crate::fs::is_dir(&path) { return err(13); }
    save_open(&path);
    let Ok(mut data) = crate::fs::read_shared(&path) else { return err(ENOENT) };
    // Skript mit "#!"-Zeile: Interpreter starten
    if data.starts_with(b"#!") {
        let end = data.iter().position(|&c| c == b'\n').unwrap_or(data.len()).min(256);
        let line = String::from_utf8_lossy(&data[2..end]).trim().to_string();
        let mut parts = line.splitn(2, ' ');
        let mut interp = String::from(parts.next().unwrap_or(""));
        if interp == "/bin/sh" && !crate::fs::exists(&interp) { interp = String::from("/bin/bash"); }
        let mut nargv = vec![interp.clone()];
        if let Some(a) = parts.next() { nargv.push(String::from(a.trim())); }
        nargv.push(path.clone());
        nargv.extend(argv.into_iter().skip(1));
        argv = nargv;
        path = interp;
        if system_path(&path) || cage_of(pid).map_or(false, |c| !c.runs(&path)) { return err(13); }
        let Ok(d) = crate::fs::read_shared(&path) else { return err(ENOENT) };
        data = d;
    }
    if argv.is_empty() { argv.push(path.clone()); }
    let img = match build_image(&path, &data, &argv, &envp) { Ok(i) => i, Err(_) => return err(8) }; // ENOEXEC
    let old = {
        let _g = proc::LOCK.lock();
        let Some(p) = proc::find(pid) else { memory::free_frames(&img.frames); return err(ENOMEM) };
        if p.cr3 != cr3 { memory::free_frames(&img.frames); return err(ENOMEM); }
        let mut old = core::mem::replace(&mut p.frames, img.frames);
        let shared = p.vfork_of;
        if shared == 0 { old.extend(memory::lazy_take(cr3)); }
        p.cr3 = img.cr3;
        p.name = String::from(path.rsplit('/').next().unwrap_or(&path));
        if let Some(s) = p.linux.as_deref_mut() {
            s.brk_start = img.top; s.brk = img.top; s.mmap_next = img.mmap_next; s.free_ranges.clear(); s.free_pending.clear(); s.big.clear(); s.exe = path.clone();
            // eigene Handler gibt es im neuen Programm nicht mehr; ignorierte Signale bleiben ignoriert
            for a in s.sig_act.iter_mut() { if a.0 != 1 { *a = (0, 0, 0, 0); } }
        }
        if !sched::exec_replace(pid, img.cr3, img.entry, img.rsp) {
            // Prozess wartet nicht mehr (beendet?) -> neues Abbild wieder freigeben
            let mut newf = core::mem::replace(&mut p.frames, old);
            newf.extend(memory::lazy_take(img.cr3));
            p.cr3 = cr3;
            drop(_g);
            memory::free_frames(&newf);
            return NO_WAKE;
        }
        // nach vfork gehoeren die alten Seiten den Eltern; die duerfen jetzt weiterlaufen
        if shared != 0 {
            let extra = core::mem::take(&mut old);
            if let Some(par) = proc::find(shared) { par.frames.extend(extra); }
            vfork_done(pid);
        }
        let Some(p) = proc::find(pid) else { return NO_WAKE };
        p.vfork_of = 0;
        // O_CLOEXEC: diese Dateien bekommt das neue Programm nicht
        let (mut wakes, mut files) = (Vec::new(), Vec::new());
        if let Some(s) = p.linux.as_deref_mut() {
            for e in s.fds.iter_mut() {
                if !e.as_ref().map_or(false, |fl| fl.cloexec) { continue; }
                let mut fl = e.take().unwrap();
                files.extend(fl.unsaved());
                close_file(&fl, &mut wakes);
            }
        }
        (old, wakes, files)
    };
    let (old, wakes, files) = old;
    for (p, n) in wakes { sched::wake(p, n); }
    for (path, data) in files { if !system_path(&path) { pcache_forget(&path); let _ = crate::fs::write_shared(&path, data); } }
    memory::free_frames(&old);
    NO_WAKE
}

/// Fuer `programme`/Terminal: kurze Beschreibung
pub fn describe(elf: &[u8]) -> &'static str {
    if !is_linux_elf(elf) { return "RostOS-Programm"; }
    let phoff = rd64(elf, 32).unwrap_or(0) as usize;
    let phent = rd16(elf, 54).unwrap_or(0) as usize;
    let phnum = rd16(elf, 56).unwrap_or(0) as usize;
    if (0..phnum).any(|i| rd32(elf, phoff + i * phent) == Some(3)) { "Linux-Programm (dynamisch)" } else { "Linux-Programm (statisch)" }
}

#[allow(dead_code)]
fn _unused() -> String { "".to_string() }

// ------------------------------------------------------------------ Netzwerk (Sockets)
//
// Linux-Programme bekommen TCP und UDP ueber den RostOS-Netzwerkstapel.
// Alles, was warten muss, laeuft im Kernel-Task "netzdienst": er prueft offene
// Auftraege (Lesen, poll/select) jede Millisekunde; Verbinden und Senden laufen
// in eigenen kurzen Hilfs-Tasks, damit ein langsamer Server die anderen nicht aufhaelt.

#[derive(Clone, Copy)]
struct Sock {
    tcp: bool,
    /// lokaler Port (TCP: nach connect, UDP: gebunden)
    port: u16,
    remote: Option<(crate::net::Ip, u16)>,
    connected: bool,
    refs: u32,
    nonblock: bool,
    /// TCP: mit bind festgelegter Port; Server, wenn listening
    bound: u16,
    listening: bool,
}

static mut SOCKS: Vec<Option<Sock>> = Vec::new();
fn socks() -> &'static mut Vec<Option<Sock>> { unsafe { &mut *core::ptr::addr_of_mut!(SOCKS) } }

type Check = Box<dyn FnMut() -> Option<u64> + Send>;
type Job = Box<dyn FnOnce() -> u64 + Send>;

/// Einfache Sperre fuer die Auftragslisten (unabhaengig von proc::LOCK)
static NQ_LOCK: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
static mut CHECKS: Vec<(u32, u64, Check)> = Vec::new();
static mut JOBS: VecDeque<(u32, u64, Job)> = VecDeque::new();

/// Generation je Prozess: wird ein wartender Aufruf durch ein Signal abgebrochen (EINTR),
/// steigt sie, und noch laufende Auftraege fuer den alten Aufruf werden verworfen – sonst
/// schrieben sie spaeter in laengst anders genutzten Speicher und weckten den falschen Aufruf.
static GEN_LOCK: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
static mut GENS: BTreeMap<u32, u64> = BTreeMap::new();

fn gens<R>(f: impl FnOnce(&mut BTreeMap<u32, u64>) -> R) -> R {
    while GEN_LOCK.compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed).is_err() { core::hint::spin_loop(); }
    let r = f(unsafe { &mut *core::ptr::addr_of_mut!(GENS) });
    GEN_LOCK.store(false, Ordering::Release);
    r
}
fn gen_of(pid: u32) -> u64 { gens(|g| g.get(&pid).copied().unwrap_or(0)) }
fn bump_gen(pid: u32) { gens(|g| *g.entry(pid).or_insert(0) += 1); }
/// zu schliessende TCP-Verbindungen (Kennung) bzw. Server-Ports (0x10000 | Port)
static mut CLOSES: Vec<u32> = Vec::new();
static NETD: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
static MY_IP: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
static NEXT_UDP: core::sync::atomic::AtomicU16 = core::sync::atomic::AtomicU16::new(41000);

fn nq<R>(f: impl FnOnce(&mut Vec<(u32, u64, Check)>, &mut VecDeque<(u32, u64, Job)>, &mut Vec<u32>) -> R) -> R {
    while NQ_LOCK.compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed).is_err() { core::hint::spin_loop(); }
    let r = unsafe { f(&mut *core::ptr::addr_of_mut!(CHECKS), &mut *core::ptr::addr_of_mut!(JOBS), &mut *core::ptr::addr_of_mut!(CLOSES)) };
    NQ_LOCK.store(false, Ordering::Release);
    r
}

pub fn start_netd() {
    if NETD.swap(true, Ordering::AcqRel) { return; }
    sched::spawn_ex("netzdienst", netd, false, sched::PRIO_NORMAL);
}

/// Ergebnis zustellen. Der Prozess blockiert evtl. erst einen Augenblick spaeter.
fn deliver(pid: u32, rax: u64) {
    for _ in 0..3000 {
        match sched::try_wake(pid, rax) {
            Some(true) | None => return,
            Some(false) => sched::sleep_ms(1),
        }
    }
}

fn worker() {
    if let Some((pid, g, job)) = nq(|_, j, _| j.pop_front()) {
        let r = job();
        if gen_of(pid) == g { deliver(pid, r); }
    }
}

fn netd() {
    let mut active: Vec<(u32, u64, Check)> = Vec::new();
    loop {
        let (new, jobs, closes) = nq(|c, j, cl| (core::mem::take(c), j.len(), core::mem::take(cl)));
        active.extend(new);
        for p in closes { if p & 0x1_0000 != 0 { crate::net::sock_unlisten(p as u16); } else { crate::net::sock_close(p as u16); } }
        for _ in 0..jobs { sched::spawn_ex("netzauftrag", worker, false, sched::PRIO_NORMAL); }
        let ip = crate::net::local_ip();
        MY_IP.store(u32::from_le_bytes(ip), Ordering::Relaxed);
        if !active.is_empty() {
            crate::net::pump();
            let mut done = Vec::new();
            for (k, (pid, g, chk)) in active.iter_mut().enumerate() {
                // tot oder Aufruf inzwischen abgebrochen: verwerfen, ohne zu schreiben
                if !sched::is_alive(*pid) || gen_of(*pid) != *g { done.push((k, None)); continue; }
                if let Some(r) = chk() { done.push((k, Some((*pid, *g, r)))); }
            }
            let busy = !done.is_empty();
            for (k, r) in done.into_iter().rev() {
                active.remove(k);
                if let Some((pid, g, rax)) = r { if gen_of(pid) == g { deliver(pid, rax); } }
            }
            // gerade etwas erledigt: gleich weiter (das Programm fragt meist sofort wieder)
            if busy { sched::yield_now(); } else { sched::sleep_ms(1); }
        } else {
            sched::sleep_ms(4);
        }
    }
}

fn add_check(pid: u32, c: Check) { let g = gen_of(pid); nq(|cs, _, _| cs.push((pid, g, c))); }
fn add_job(pid: u32, j: Job) { let g = gen_of(pid); nq(|_, js, _| js.push_back((pid, g, j))); }

/// Lebt der Prozess mit diesem Adressraum noch? (dann darf in seinen Speicher geschrieben werden)
fn alive(pid: u32, cr3: u64) -> bool {
    let _g = proc::LOCK.lock();
    proc::find(pid).map_or(false, |p| p.cr3 == cr3 && !p.released)
}

fn sock_of(id: u32, fd: u64) -> Option<(usize, Sock)> {
    let _g = proc::LOCK.lock();
    match st(id)?.fds.get(fd as usize)?.as_ref()?.kind {
        Kind::Sock(i) => Some((i, (*socks().get(i)?)?)),
        _ => None,
    }
}

fn sockaddr(ip: crate::net::Ip, port: u16) -> [u8; 16] {
    let mut b = [0u8; 16];
    b[0] = 2;
    b[2..4].copy_from_slice(&port.to_be_bytes());
    b[4..8].copy_from_slice(&ip);
    b
}

fn parse_sockaddr(cr3: u64, addr: u64, len: u64) -> Result<(crate::net::Ip, u16), i64> {
    let b = get_bytes(cr3, addr, (len as usize).min(16).max(8)).ok_or(EFAULT)?;
    let fam = u16::from_le_bytes([b[0], b[1]]);
    if fam != 2 { return Err(97); } // EAFNOSUPPORT
    Ok(([b[4], b[5], b[6], b[7]], u16::from_be_bytes([b[2], b[3]])))
}

fn write_addr(cr3: u64, addr: u64, alen: u64, ip: crate::net::Ip, port: u16) {
    if addr == 0 || alen == 0 { return; }
    let room = get_bytes(cr3, alen, 4).map_or(0, |b| u32::from_le_bytes([b[0], b[1], b[2], b[3]])) as usize;
    let sa = sockaddr(ip, port);
    put(cr3, addr, &sa[..room.min(16)]);
    put(cr3, alen, &16u32.to_le_bytes());
}

fn net_err(e: &str) -> u64 {
    err(if e.contains("abgelehnt") { 111 } else if e.contains("Zeit") { 110 } else if e.contains("erreichbar") { 113 } else if e.contains("Kein Netz") { 101 } else { 104 })
}

fn sock_new(id: u32, domain: u64, ty: u64) -> u64 {
    if domain == 1 { return unix_new(id, ty); }
    // sonst nur IPv4; Programme fallen bei IPv6/Netlink selbst zurueck
    if domain != 2 { return err(97); }
    let kind = ty & 0xF;
    if kind != 1 && kind != 2 { return err(93); } // EPROTONOSUPPORT
    start_netd();
    let _g = proc::LOCK.lock();
    let Some(s) = st(id) else { return err(EBADF) };
    let v = socks();
    let si = v.iter().position(|e| e.is_none()).unwrap_or(v.len());
    if si == v.len() { v.push(None); }
    v[si] = Some(Sock { tcp: kind == 1, port: 0, remote: None, connected: false, refs: 1, nonblock: ty & 0x800 != 0, bound: 0, listening: false });
    let fd = s.fds.iter().position(|e| e.is_none()).unwrap_or(s.fds.len());
    if fd == s.fds.len() { s.fds.push(None); }
    let mut fl = OpenFile::std(Kind::Sock(si));
    fl.path = String::from("socket:");
    s.fds[fd] = Some(fl);
    fd as u64
}

fn udp_port_for(si: usize) -> u16 {
    let _g = proc::LOCK.lock();
    let Some(Some(s)) = socks().get_mut(si) else { return 0 };
    if s.port == 0 {
        let mut p = NEXT_UDP.fetch_add(1, Ordering::Relaxed);
        if p > 60000 { NEXT_UDP.store(41000, Ordering::Relaxed); p = 41000; }
        s.port = p;
    }
    s.port
}

/// connect(). TCP blockiert, bis die Verbindung steht (oder scheitert).
fn sock_connect(f: &mut Frame, id: u32, cr3: u64, fd: u64, addr: u64, len: u64) {
    let Some((si, s)) = sock_of(id, fd) else { f.rax = err(88); return }; // ENOTSOCK
    let (ip, port) = match parse_sockaddr(cr3, addr, len) { Ok(x) => x, Err(e) => { f.rax = err(e); return } };
    if !s.tcp {
        udp_port_for(si);
        let _g = proc::LOCK.lock();
        if let Some(Some(s)) = socks().get_mut(si) { s.remote = Some((ip, port)); s.connected = true; }
        f.rax = 0;
        return;
    }
    if s.connected { f.rax = err(106); return; } // EISCONN
    add_job(id, Box::new(move || match crate::net::sock_connect(ip, port) {
        Ok(lp) => {
            let _g = proc::LOCK.lock();
            match socks().get_mut(si) {
                Some(Some(s)) => { s.port = lp; s.remote = Some((ip, port)); s.connected = true; 0 }
                _ => { nq(|_, _, c| c.push(lp as u32)); err(EBADF) }
            }
        }
        Err(e) => net_err(e),
    }));
    sched::block_current(f, TaskState::Blocked);
}

/// Senden (send, sendto, sendmsg, write). `dst` = Ziel aus sendto/sendmsg.
fn sock_send(f: &mut Frame, id: u32, si: usize, s: Sock, datas: Vec<Vec<u8>>, dst: Option<(crate::net::Ip, u16)>) {
    let total: usize = datas.iter().map(|d| d.len()).sum();
    if s.tcp {
        if !s.connected { f.rax = err(107); return; } // ENOTCONN
        let port = s.port;
        add_job(id, Box::new(move || {
            let all: Vec<u8> = datas.concat();
            match crate::net::sock_send(port, &all) { Ok(()) => total as u64, Err(_) => err(32) }
        }));
    } else {
        let Some((ip, rport)) = dst.or(s.remote) else { f.rax = err(89); return }; // EDESTADDRREQ
        let lport = udp_port_for(si);
        add_job(id, Box::new(move || {
            for d in &datas { if !crate::net::udp_send(lport, ip, rport, d) { return err(113); } }
            total as u64
        }));
    }
    sched::block_current(f, TaskState::Blocked);
}

/// Empfangen. `iov` = Zielpuffer (Adresse, Laenge); `msg` = bei recvmsg die msghdr (Laengen zuruecksetzen)
fn sock_recv(f: &mut Frame, id: u32, cr3: u64, si: usize, s: Sock, iov: Vec<(u64, u64)>, flags: u64, addr: u64, alen: u64, msg: u64) {
    if s.tcp && !s.connected { f.rax = err(107); return; }
    let nonblock = s.nonblock || flags & 0x40 != 0;
    let peek = flags & 2 != 0;
    let total: usize = iov.iter().map(|v| v.1 as usize).sum::<usize>().min(1 << 20);
    let port = s.port;
    let remote = s.remote;
    let lport = if s.tcp { 0 } else { udp_port_for(si) };
    let mut buf = vec![0u8; total];
    if s.tcp {
        match crate::net::sock_read_now(port, &mut buf, peek) {
            Some(Some(n)) => {
                let mut off = 0;
                for (a, l) in &iov {
                    if off >= n { break; }
                    let k = (*l as usize).min(n - off);
                    put(cr3, *a, &buf[off..off + k]);
                    off += k;
                }
                if msg != 0 { put(cr3, msg + 40, &0u64.to_le_bytes()); put(cr3, msg + 48, &0u32.to_le_bytes()); }
                if let Some((ip, p)) = remote { write_addr(cr3, addr, alen, ip, p); }
                f.rax = n as u64;
                return;
            }
            Some(None) if nonblock => { f.rax = err(EAGAIN); return; }
            _ => {}
        }
    }
    let scatter = move |data: &[u8]| {
        let mut off = 0;
        for (a, l) in &iov {
            if off >= data.len() { break; }
            let k = (*l as usize).min(data.len() - off);
            put(cr3, *a, &data[off..off + k]);
            off += k;
        }
    };
    let chk: Check = Box::new(move || {
        if s.tcp {
            match crate::net::sock_try_read(port, &mut buf, peek) {
                Some(n) => {
                    if !alive(id, cr3) { return Some(0); }
                    scatter(&buf[..n]);
                    if msg != 0 { put(cr3, msg + 40, &0u64.to_le_bytes()); put(cr3, msg + 48, &0u32.to_le_bytes()); }
                    if let Some((ip, p)) = remote { write_addr(cr3, addr, alen, ip, p); }
                    Some(n as u64)
                }
                None if nonblock => Some(err(EAGAIN)),
                None => None,
            }
        } else {
            match crate::net::udp_take(lport) {
                Some((ip, sp, d)) => {
                    if !alive(id, cr3) { return Some(0); }
                    let n = d.len().min(total);
                    scatter(&d[..n]);
                    if msg != 0 {
                        put(cr3, msg + 40, &0u64.to_le_bytes());
                        put(cr3, msg + 48, &(if d.len() > n { 0x20u32 } else { 0 }).to_le_bytes()); // MSG_TRUNC
                        let name = get_bytes(cr3, msg, 8).map_or(0, |b| u64::from_le_bytes(b.try_into().unwrap()));
                        if name != 0 { put(cr3, name, &sockaddr(ip, sp)); put(cr3, msg + 8, &16u32.to_le_bytes()); }
                    }
                    write_addr(cr3, addr, alen, ip, sp);
                    Some(n as u64)
                }
                None if nonblock => Some(err(EAGAIN)),
                None => None,
            }
        }
    });
    add_check(id, chk);
    sched::block_current(f, TaskState::Blocked);
}

/// Bereitschaft eines Eintrags (POLLIN 1, POLLOUT 4, POLLHUP 0x10, POLLNVAL 0x20)
fn ready_of(id: u32, entries: &[(i32, u16)]) -> Vec<u16> { ready_of_ex(id, entries, false).unwrap_or_default() }

/// fast = aus dem Systemaufruf: nie warten, None wenn der Netzwerkstapel belegt ist
fn ready_of_ex(id: u32, entries: &[(i32, u16)], fast: bool) -> Option<Vec<u16>> {
    enum R { Now(u16), Tcp(u16, u16), Udp(u16, u16), Listen(u16, u16) }
    let rs: Vec<R> = {
        let _g = proc::LOCK.lock();
        let s = st(id);
        entries.iter().map(|&(fd, ev)| {
            if fd < 0 { return R::Now(0); }
            let Some(fl) = s.as_ref().and_then(|s| s.fds.get(fd as usize)).and_then(|e| e.as_ref()) else { return R::Now(0x20) };
            match fl.kind {
                Kind::Sock(i) => match socks().get(i).copied().flatten() {
                    Some(k) if k.tcp && k.listening => R::Listen(k.bound, ev),
                    Some(k) if k.tcp && !k.connected => R::Now(ev & 4),
                    Some(k) if k.tcp => R::Tcp(k.port, ev),
                    Some(k) => R::Udp(k.port, ev),
                    None => R::Now(0x20),
                },
                Kind::Unix(u) => R::Now(unix_ready(u, ev)),
                // Tastatur: nur lesbar, wenn wirklich Eingabe wartet (sonst blockiert read)
                Kind::Stdin => R::Now(match st(leader(id)) {
                    Some(ls) if !ls.stdin.is_empty() || ls.stdin_eof => ev & 1,
                    _ => 0,
                } | (ev & 4)),
                Kind::Timer(i) | Kind::Event(i) => R::Now(if evobj_ready(i) { ev & 1 } else { 0 } | (ev & 4)),
                Kind::Epoll(_) => R::Now(0),
                Kind::PtyM(i) | Kind::PtyS(i) => R::Now(pty_ready(i, matches!(fl.kind, Kind::PtyM(_)), ev)),
                Kind::PipeR(i) => match pipes().get(i).and_then(|p| p.as_ref()) {
                    Some(p) if !p.buf.is_empty() => R::Now(ev & 1),
                    Some(p) if p.writers == 0 => R::Now(0x10 | (ev & 1)),
                    Some(_) => R::Now(0),
                    None => R::Now(0x10),
                },
                Kind::PipeW(i) => match pipes().get(i).and_then(|p| p.as_ref()) {
                    Some(p) if p.readers == 0 => R::Now(8),
                    _ if pipe_full(i) => R::Now(0),
                    _ => R::Now(ev & 4),
                },
                _ => R::Now(ev & 5),
            }
        }).collect()
    };
    rs.into_iter().map(|r| Some(match r {
        R::Now(x) => x,
        R::Tcp(p, ev) => {
            let (rd, wr) = if fast { crate::net::sock_ready_now(p)? } else { crate::net::sock_ready(p) };
            (if rd { ev & 1 } else { 0 }) | (if wr { ev & 4 } else { 0 })
        }
        R::Listen(p, ev) => {
            let rd = if fast { crate::net::listen_ready_now(p)? } else { crate::net::listen_ready(p) };
            if rd { ev & 1 } else { 0 }
        }
        R::Udp(p, ev) => {
            let rd = p != 0 && if fast { crate::net::udp_ready_now(p)? } else { crate::net::udp_ready(p) };
            (if rd { ev & 1 } else { 0 }) | (ev & 4)
        }
    })).collect()
}

enum PollOut { Poll(u64), Select { n: u64, rd: u64, wr: u64, ex: u64 } }

/// poll/select: sofort beantworten, wenn moeglich; sonst im netzdienst warten
fn do_poll(f: &mut Frame, id: u32, cr3: u64, entries: Vec<(i32, u16)>, timeout_ms: Option<u64>, out: PollOut) {
    let has_sock = {
        let _g = proc::LOCK.lock();
        st(id).map_or(false, |s| entries.iter().any(|&(fd, _)| fd >= 0 && matches!(s.fds.get(fd as usize).and_then(|e| e.as_ref()).map(|fl| &fl.kind), Some(Kind::Sock(_)))))
    };
    let write_out = move |revs: &[u16]| -> u64 {
        match out {
            PollOut::Poll(addr) => {
                for (k, r) in revs.iter().enumerate() { put(cr3, addr + k as u64 * 8 + 6, &r.to_le_bytes()); }
                revs.iter().filter(|&&r| r != 0).count() as u64
            }
            PollOut::Select { n, rd, wr, ex } => {
                let bytes = ((n + 63) / 64 * 8) as usize;
                let (mut r, mut w) = (vec![0u8; bytes], vec![0u8; bytes]);
                let mut cnt = 0u64;
                for (k, rv) in revs.iter().enumerate() {
                    let fd = k as u64 / 2;
                    let bit = 1u8 << (fd % 8);
                    if k % 2 == 0 && rv & 0x31 != 0 { r[(fd / 8) as usize] |= bit; cnt += 1; }
                    if k % 2 == 1 && rv & 0x2C != 0 { w[(fd / 8) as usize] |= bit; cnt += 1; }
                }
                if rd != 0 { put(cr3, rd, &r); }
                if wr != 0 { put(cr3, wr, &w); }
                if ex != 0 { put(cr3, ex, &vec![0u8; bytes]); }
                cnt
            }
        }
    };
    // erst ohne Warten probieren (spart den Umweg ueber den netzdienst)
    if let Some(revs) = ready_of_ex(id, &entries, has_sock) {
        if revs.iter().any(|&r| r != 0) || timeout_ms == Some(0) { f.rax = write_out(&revs); return; }
    }
    let deadline = timeout_ms.map(|t| crate::idt::ticks() + t);
    start_netd();
    add_check(id, Box::new(move || {
        let revs = ready_of(id, &entries);
        let expired = deadline.map_or(false, |d| crate::idt::ticks() >= d);
        if revs.iter().any(|&r| r != 0) || expired {
            if !alive(id, cr3) { return Some(0); }
            return Some(write_out(&revs));
        }
        None
    }));
    sched::block_current(f, TaskState::Blocked);
}

fn read_iovs(cr3: u64, iov: u64, n: u64) -> Option<Vec<(u64, u64)>> {
    let mut v = Vec::new();
    for k in 0..n.min(64) {
        let b = get_bytes(cr3, iov + k * 16, 16)?;
        v.push((u64::from_le_bytes(b[0..8].try_into().unwrap()), u64::from_le_bytes(b[8..16].try_into().unwrap())));
    }
    Some(v)
}

fn gather(cr3: u64, iovs: &[(u64, u64)]) -> Option<Vec<u8>> {
    let mut d = Vec::new();
    for &(a, l) in iovs { if l > 0 { d.extend(get_bytes(cr3, a, l.min(16 << 20) as usize)?); } }
    Some(d)
}

/// Socket-Systemaufrufe. true = erledigt.
fn sock_syscall(f: &mut Frame, id: u32, cr3: u64, nr: u64, a: [u64; 6]) -> bool {
    let [a0, a1, a2, a3, a4, a5] = a;
    if nr != 41 && nr != 53 {
        if let Some(u) = unix_of(id, a0) { return unix_syscall(f, id, cr3, nr, u, a); }
    }
    match nr {
        // socket
        41 => f.rax = sock_new(id, a0, a1),
        // socketpair: nicht unterstuetzt (Programme nehmen dann eine Pipe)
        53 => f.rax = if a0 == 1 { unix_pair(id, cr3, a1, a3) } else { err(97) },
        // connect
        42 => sock_connect(f, id, cr3, a0, a1, a2),
        // sendto
        44 => {
            let Some((si, s)) = sock_of(id, a0) else { f.rax = err(88); return true };
            let Some(d) = get_bytes(cr3, a1, a2.min(16 << 20) as usize) else { f.rax = err(EFAULT); return true };
            let dst = if a4 != 0 && !s.tcp { match parse_sockaddr(cr3, a4, a5) { Ok(x) => Some(x), Err(e) => { f.rax = err(e); return true } } } else { None };
            sock_send(f, id, si, s, vec![d], dst);
        }
        // recvfrom
        45 => {
            let Some((si, s)) = sock_of(id, a0) else { f.rax = err(88); return true };
            if !memory::user_range_mapped(cr3, a1, a2) { f.rax = err(EFAULT); return true; }
            sock_recv(f, id, cr3, si, s, vec![(a1, a2)], a3, a4, a5, 0);
        }
        // sendmsg
        46 => {
            let Some((si, s)) = sock_of(id, a0) else { f.rax = err(88); return true };
            let Some(m) = get_bytes(cr3, a1, 56) else { f.rax = err(EFAULT); return true };
            let r = |o: usize| u64::from_le_bytes(m[o..o + 8].try_into().unwrap());
            let Some(d) = read_iovs(cr3, r(16), r(24)).and_then(|v| gather(cr3, &v)) else { f.rax = err(EFAULT); return true };
            let dst = if r(0) != 0 && !s.tcp { parse_sockaddr(cr3, r(0), 16).ok() } else { None };
            sock_send(f, id, si, s, vec![d], dst);
        }
        // sendmmsg (Namensaufloesung schickt A- und AAAA-Anfrage gemeinsam)
        307 => {
            let Some((si, s)) = sock_of(id, a0) else { f.rax = err(88); return true };
            let mut datas = Vec::new();
            for k in 0..a2.min(16) {
                let Some(m) = get_bytes(cr3, a1 + k * 64, 56) else { break };
                let r = |o: usize| u64::from_le_bytes(m[o..o + 8].try_into().unwrap());
                let Some(d) = read_iovs(cr3, r(16), r(24)).and_then(|v| gather(cr3, &v)) else { break };
                put(cr3, a1 + k * 64 + 56, &(d.len() as u32).to_le_bytes());
                datas.push(d);
            }
            let n = datas.len() as u64;
            if n == 0 { f.rax = err(EFAULT); return true; }
            // Ergebnis ist die Anzahl Nachrichten, nicht Bytes
            let Some((ip, rport)) = s.remote else { f.rax = err(89); return true };
            if s.tcp { sock_send(f, id, si, s, vec![datas.concat()], None); return true; }
            let lport = udp_port_for(si);
            add_job(id, Box::new(move || {
                for d in &datas { if !crate::net::udp_send(lport, ip, rport, d) { return err(113); } }
                n
            }));
            sched::block_current(f, TaskState::Blocked);
        }
        // recvmsg
        47 => {
            let Some((si, s)) = sock_of(id, a0) else { f.rax = err(88); return true };
            let Some(m) = get_bytes(cr3, a1, 56) else { f.rax = err(EFAULT); return true };
            let r = |o: usize| u64::from_le_bytes(m[o..o + 8].try_into().unwrap());
            let Some(iov) = read_iovs(cr3, r(16), r(24)) else { f.rax = err(EFAULT); return true };
            sock_recv(f, id, cr3, si, s, iov, a2, 0, 0, a1);
        }
        // shutdown: SHUT_WR (1) / SHUT_RDWR (2) schicken bei TCP ein FIN
        48 => {
            let Some((_, s)) = sock_of(id, a0) else { f.rax = err(88); return true };
            if s.tcp && s.connected && a1 >= 1 {
                let p = s.port;
                add_job(id, Box::new(move || { crate::net::sock_shutdown_write(p); 0 }));
                sched::block_current(f, TaskState::Blocked);
                return true;
            }
            f.rax = 0;
        }
        // bind
        49 => {
            let Some((si, s)) = sock_of(id, a0) else { f.rax = err(88); return true };
            let port = match parse_sockaddr(cr3, a1, a2) { Ok(x) => x.1, Err(e) => { f.rax = err(e); return true } };
            let _g = proc::LOCK.lock();
            if let Some(Some(s)) = socks().get_mut(si) { if s.tcp { s.bound = port; } else if port != 0 { s.port = port; } }
            f.rax = 0;
        }
        // listen: Server-Port oeffnen
        50 => {
            let Some((si, s)) = sock_of(id, a0) else { f.rax = err(88); return true };
            if !s.tcp || s.connected { f.rax = err(95); return true; }
            if s.listening { f.rax = 0; return true; }
            if cage_of(id).is_some() { f.rax = err(13); return true; } // Kaefig: keine Server
            let port = if s.bound != 0 { s.bound } else { NEXT_UDP.fetch_add(1, Ordering::Relaxed) };
            if !crate::net::sock_listen(port) { f.rax = err(98); return true; } // EADDRINUSE
            let _g = proc::LOCK.lock();
            match socks().get_mut(si) {
                Some(Some(s)) => { s.bound = port; s.listening = true; f.rax = 0; }
                _ => { drop(_g); nq(|_, _, c| c.push(0x1_0000 | port as u32)); f.rax = err(EBADF); }
            }
        }
        // accept, accept4
        43 | 288 => {
            let Some((_, s)) = sock_of(id, a0) else { f.rax = err(88); return true };
            if !s.listening { f.rax = err(22); return true; } // EINVAL
            let (port, addr, alen) = (s.bound, a1, a2);
            let flags = if nr == 288 { a3 } else { 0 };
            let nonblock = s.nonblock;
            // angenommene Verbindung als neuen Socket eintragen
            let install = move |h: u16, ip: crate::net::Ip, rp: u16| -> u64 {
                if !alive(id, cr3) { nq(|_, _, c| c.push(h as u32)); return 0; }
                let fd = {
                    let _g = proc::LOCK.lock();
                    let Some(st) = st(id) else { return err(EBADF) };
                    let v = socks();
                    let si = v.iter().position(|e| e.is_none()).unwrap_or(v.len());
                    if si == v.len() { v.push(None); }
                    v[si] = Some(Sock { tcp: true, port: h, remote: Some((ip, rp)), connected: true, refs: 1, nonblock: flags & 0x800 != 0, bound: port, listening: false });
                    let fd = st.fds.iter().position(|e| e.is_none()).unwrap_or(st.fds.len());
                    if fd == st.fds.len() { st.fds.push(None); }
                    let mut fl = OpenFile::std(Kind::Sock(si));
                    fl.path = String::from("socket:");
                    fl.cloexec = flags & 0x80000 != 0;
                    st.fds[fd] = Some(fl);
                    fd
                };
                write_addr(cr3, addr, alen, ip, rp);
                fd as u64
            };
            match crate::net::sock_accept_now(port) {
                Some(Some((h, ip, rp))) => { f.rax = install(h, ip, rp); return true; }
                Some(None) if nonblock => { f.rax = err(EAGAIN); return true; }
                _ => {}
            }
            start_netd();
            add_check(id, Box::new(move || {
                if !alive(id, cr3) { return Some(0); }
                crate::net::sock_accept(port).map(|(h, ip, rp)| install(h, ip, rp))
                    .or_else(|| if nonblock { Some(err(EAGAIN)) } else { None })
            }));
            sched::block_current(f, TaskState::Blocked);
        }
        // getsockname, getpeername
        51 | 52 => {
            let Some((si, s)) = sock_of(id, a0) else { f.rax = err(88); return true };
            let (ip, port) = if nr == 51 {
                let p = if s.tcp { if s.bound != 0 { s.bound } else { s.port } } else { udp_port_for(si) };
                (MY_IP.load(Ordering::Relaxed).to_le_bytes(), p)
            } else {
                match s.remote { Some(x) => x, None => { f.rax = err(107); return true } }
            };
            write_addr(cr3, a1, a2, ip, port);
            f.rax = 0;
        }
        // setsockopt
        54 => f.rax = if sock_of(id, a0).is_some() { 0 } else { err(88) },
        // getsockopt: SO_ERROR = 0, sonst sinnvolle Groessen
        55 => {
            if sock_of(id, a0).is_none() { f.rax = err(88); return true; }
            let v: u32 = match (a1, a2) { (1, 4) => 0, (1, 3) => 1, (1, 7) | (1, 8) => 212992, _ => 0 };
            if a3 != 0 { put(cr3, a3, &v.to_le_bytes()); }
            if a4 != 0 { put(cr3, a4, &4u32.to_le_bytes()); }
            f.rax = 0;
        }
        _ => return false,
    }
    true
}

// ------------------------------------------------------------------ Unix-Sockets
//
// Lokale Sockets zwischen Programmen (z. B. Wayland, D-Bus). Eine Verbindung besteht aus
// zwei Pipes (je Richtung eine). Mitgeschickte Dateien (SCM_RIGHTS) reisen als Paket in der
// Pipe mit. Namen: Pfad oder "abstrakt" (beginnt mit Nullbyte, hier als "@name").

struct UnixSock {
    refs: u32,
    nonblock: bool,
    /// verbunden: (Lese-Pipe, Schreib-Pipe)
    conn: Option<(usize, usize)>,
    /// gebundener Name
    name: Option<String>,
    listening: bool,
    /// wartende Verbindungen (fuer accept): (Lese-Pipe, Schreib-Pipe, Name der Gegenseite)
    backlog: VecDeque<(usize, usize, u32)>,
    /// Prozess der Gegenseite (SO_PEERCRED)
    peer_pid: u32,
    /// Art: 1 Datenstrom, 2 Datagramme, 5 Nachrichten der Reihe nach
    ty: u8,
    /// Kaefig, in dem der Name vergeben wurde (0 = keiner)
    cage: u32,
}

static mut UNIXS: Vec<Option<UnixSock>> = Vec::new();
fn unixs() -> &'static mut Vec<Option<UnixSock>> { unsafe { &mut *core::ptr::addr_of_mut!(UNIXS) } }

fn new_pipe() -> usize {
    let v = pipes();
    let i = v.iter().position(|p| p.is_none()).unwrap_or(v.len());
    if i == v.len() { v.push(None); }
    v[i] = Some(Pipe { buf: VecDeque::new(), readers: 1, writers: 1, wait: VecDeque::new(), fds: VecDeque::new(), rpos: 0, msgs: None });
    i
}

/// Pipe fuer einen Unix-Socket der Art ty
fn new_sock_pipe(ty: u64) -> usize {
    let i = new_pipe();
    if ty & 0xF != 1 { pipes()[i].as_mut().unwrap().msgs = Some(VecDeque::new()); }
    i
}

fn new_unix(conn: Option<(usize, usize)>, nonblock: bool, peer: u32, ty: u64) -> usize {
    let v = unixs();
    let i = v.iter().position(|e| e.is_none()).unwrap_or(v.len());
    if i == v.len() { v.push(None); }
    v[i] = Some(UnixSock { refs: 1, nonblock, conn, name: None, listening: false, backlog: VecDeque::new(), peer_pid: peer, ty: (ty & 0xF) as u8, cage: 0 });
    i
}

/// fd-Eintrag anlegen (unter proc::LOCK)
fn add_fd(id: u32, kind: Kind, path: &str) -> Option<usize> {
    let s = st(id)?;
    let fd = s.fds.iter().position(|e| e.is_none()).unwrap_or(s.fds.len());
    if fd == s.fds.len() { s.fds.push(None); }
    let mut fl = OpenFile::std(kind);
    fl.path = String::from(path);
    s.fds[fd] = Some(fl);
    Some(fd)
}

fn unix_new(id: u32, ty: u64) -> u64 {
    let kind = ty & 0xF;
    if kind != 1 && kind != 5 { return err(93); } // nur SOCK_STREAM / SOCK_SEQPACKET
    let _g = proc::LOCK.lock();
    let u = new_unix(None, ty & 0x800 != 0, 0, ty);
    match add_fd(id, Kind::Unix(u), "socket:unix") { Some(fd) => fd as u64, None => { unixs()[u] = None; err(EBADF) } }
}

fn unix_pair(id: u32, cr3: u64, ty: u64, out: u64) -> u64 {
    let _g = proc::LOCK.lock();
    let (a, b) = (new_sock_pipe(ty), new_sock_pipe(ty));
    let me = proc_tgid(id);
    let u1 = new_unix(Some((a, b)), ty & 0x800 != 0, me, ty);
    let u2 = new_unix(Some((b, a)), ty & 0x800 != 0, me, ty);
    let (Some(f1), Some(f2)) = (add_fd(id, Kind::Unix(u1), "socket:unix"), add_fd(id, Kind::Unix(u2), "socket:unix")) else { return err(EBADF) };
    let mut b8 = [0u8; 8];
    b8[..4].copy_from_slice(&(f1 as i32).to_le_bytes());
    b8[4..].copy_from_slice(&(f2 as i32).to_le_bytes());
    if !put(cr3, out, &b8) { return err(EFAULT); }
    0
}

fn proc_tgid(id: u32) -> u32 { tgid(id) }

fn unix_of(id: u32, fd: u64) -> Option<usize> {
    let _g = proc::LOCK.lock();
    match st(id)?.fds.get(fd as usize)?.as_ref()?.kind { Kind::Unix(u) => Some(u), _ => None }
}

fn unix_rx(u: usize) -> Option<usize> { unixs().get(u)?.as_ref()?.conn.map(|c| c.0) }
fn unix_tx(u: usize) -> Option<usize> { unixs().get(u)?.as_ref()?.conn.map(|c| c.1) }

/// Mehr liegt nie ungelesen in einer Pipe: sonst koennte ein Programm den Kernel-Speicher fuellen
const PIPE_MAX: usize = 4 << 20;
fn pipe_full(i: usize) -> bool { pipes().get(i).and_then(|p| p.as_ref()).map_or(false, |p| p.readers > 0 && p.buf.len() >= PIPE_MAX) }
/// Ist die Schreibseite von fd voll? Some(soll nicht warten)
fn tx_full(id: u32, fd: u64) -> Option<bool> {
    let _g = proc::LOCK.lock();
    let fl = st(id)?.fds.get(fd as usize)?.as_ref()?;
    let (p, nb) = match fl.kind {
        Kind::PipeW(i) => (i, fl.nonblock),
        Kind::Unix(u) => (unix_tx(u)?, unixs().get(u)?.as_ref()?.nonblock),
        _ => return None,
    };
    if pipe_full(p) { Some(nb) } else { None }
}

/// Letzte Referenz weg: Pipes freigeben, Namen austragen, wartende Verbindungen abweisen
fn unix_unref(u: usize, wakes: &mut Vec<(u32, u64)>) {
    let Some(Some(x)) = unixs().get_mut(u) else { return };
    x.refs = x.refs.saturating_sub(1);
    if x.refs > 0 { return; }
    let x = unixs()[u].take().unwrap();
    let mut drop_pair = |rx: usize, tx: usize, wakes: &mut Vec<(u32, u64)>| {
        if let Some(Some(p)) = pipes().get_mut(rx) {
            p.readers = p.readers.saturating_sub(1);
            if p.readers == 0 && p.writers == 0 { pipes()[rx] = None; }
        }
        if let Some(Some(p)) = pipes().get_mut(tx) {
            p.writers = p.writers.saturating_sub(1);
            if p.writers == 0 {
                p.wake_all(0, wakes);
                if p.readers == 0 { pipes()[tx] = None; }
            }
        }
    };
    if let Some((rx, tx)) = x.conn { drop_pair(rx, tx, wakes); }
    for (rx, tx, _) in x.backlog { drop_pair(rx, tx, wakes); }
}

/// poll-Bereitschaft (unter proc::LOCK)
fn unix_ready(u: usize, ev: u16) -> u16 {
    let Some(Some(x)) = unixs().get(u) else { return 0x20 };
    if x.listening { return if x.backlog.is_empty() { 0 } else { ev & 1 }; }
    let Some((rx, tx)) = x.conn else { return ev & 4 };
    let mut r = 0;
    match pipes().get(rx).and_then(|p| p.as_ref()) {
        Some(p) if !p.buf.is_empty() => r |= ev & 1,
        Some(p) if p.writers == 0 => r |= 0x10 | (ev & 1),
        None => r |= 0x10,
        _ => {}
    }
    match pipes().get(tx).and_then(|p| p.as_ref()) {
        Some(p) if p.readers > 0 => if p.buf.len() < PIPE_MAX { r |= ev & 4 },
        _ => r |= 8,
    }
    r
}

/// Name aus sockaddr_un lesen
fn unix_name(cr3: u64, addr: u64, len: u64) -> Option<String> {
    let b = get_bytes(cr3, addr, (len as usize).clamp(2, 110))?;
    if u16::from_le_bytes([b[0], b[1]]) != 1 { return None; }
    let raw = &b[2..];
    if raw.first() == Some(&0) {
        // abstrakt: Laenge bestimmt den Namen
        let n = (len as usize).saturating_sub(2).min(raw.len());
        Some(format!("@{}", String::from_utf8_lossy(&raw[1..n])))
    } else {
        let end = raw.iter().position(|&c| c == 0).unwrap_or(raw.len());
        Some(String::from_utf8_lossy(&raw[..end]).into_owned())
    }
}

fn write_unix_addr(cr3: u64, addr: u64, alen: u64, name: &str) {
    if addr == 0 || alen == 0 { return; }
    let room = get_bytes(cr3, alen, 4).map_or(0, |b| u32::from_le_bytes([b[0], b[1], b[2], b[3]])) as usize;
    let mut sa = vec![1u8, 0];
    if let Some(n) = name.strip_prefix('@') { sa.push(0); sa.extend_from_slice(n.as_bytes()); } else { sa.extend_from_slice(name.as_bytes()); sa.push(0); }
    put(cr3, addr, &sa[..room.min(sa.len())]);
    put(cr3, alen, &(sa.len() as u32).to_le_bytes());
}

/// Daten (und mitgeschickte Dateien) in die Schreib-Pipe legen. Ergebnis: Bytes oder Fehler
fn unix_send(id: u32, u: usize, data: &[u8], send_fds: &[i32]) -> u64 {
    let Some(tx) = unix_tx(u) else { return err(107) };
    // Dateien verdoppeln (der Sender behaelt seine)
    let mut batch = Vec::new();
    if !send_fds.is_empty() {
        let Some(s) = st(id) else { return err(EBADF) };
        for &fd in send_fds {
            match s.fds.get(fd as usize).and_then(|e| e.as_ref()) {
                Some(fl) => batch.push(dup_file(fl)),
                None => return err(EBADF),
            }
        }
    }
    let Some(Some(p)) = pipes().get_mut(tx) else { return err(32) };
    if p.readers == 0 { return err(32); }
    if !p.room(data.len()) {
        let mut wakes = Vec::new();
        for fl in batch { close_file(&fl, &mut wakes); }
        for (p, v) in wakes { sched::wake(p, v); }
        return err(ENOMEM);
    }
    if !batch.is_empty() { p.add_files(batch); }
    p.buf.extend(data.iter().copied());
    if let Some(m) = &mut p.msgs { if !data.is_empty() { m.push_back(data.len()); } }
    p.serve();
    data.len() as u64
}

/// Versuch zu empfangen (unter proc::LOCK). None = noch nichts da (warten)
fn unix_try_recv(id: u32, cr3: u64, u: usize, iov: &[(u64, u64)], msg: u64, flags: u64) -> Option<u64> {
    let peek = flags & 2 != 0;
    let Some(rx) = unix_rx(u) else { return Some(err(107)) };
    let total: usize = iov.iter().map(|v| v.1 as usize).sum();
    let p = pipes().get_mut(rx)?.as_mut()?;
    if p.buf.is_empty() {
        return if p.writers == 0 { Some(0) } else { None };
    }
    let whole = p.msgs.as_ref().and_then(|m| m.front().copied()).unwrap_or(p.buf.len());
    let cut = p.msgs.is_some() && whole > total;
    let mut n = total.min(whole);
    // wie Linux: Dateien kommen zusammen mit ihren Bytes an, nie frueher oder spaeter. Deshalb
    // hoechstens bis zu den naechsten Dateien lesen
    let here = p.fds.front().map_or(false, |f| f.0 <= p.rpos);
    if let Some(next) = p.fds.get(here as usize) { n = n.min((next.0 - p.rpos) as usize); }
    let data: Vec<u8> = if peek { p.buf.iter().take(n).copied().collect() } else { p.take(n) };
    let batch = if peek || !here || n == 0 { None } else { p.fds.pop_front().map(|b| b.1) };
    // read/recv ohne msghdr: mitgeschickte Dateien verfallen
    let batch = if msg == 0 { if let Some(b) = batch { let mut w = Vec::new(); for fl in b { close_file(&fl, &mut w); } for (p, v) in w { sched::wake(p, v); } } None } else { batch };
    let mut off = 0;
    for &(a, l) in iov {
        if off >= n { break; }
        let k = (l as usize).min(n - off);
        put(cr3, a, &data[off..off + k]);
        off += k;
    }
    if msg != 0 {
        let m = get_bytes(cr3, msg, 56)?;
        let ctl = u64::from_le_bytes(m[32..40].try_into().unwrap());
        let room = u64::from_le_bytes(m[40..48].try_into().unwrap()) as usize;
        let flags_in = flags;
        let mut flags = if cut { 0x20u32 } else { 0 }; // MSG_TRUNC
        let mut clen = 0usize;
        if let Some(files) = batch {
            // neue Dateinummern beim Empfaenger anlegen
            let mut nums = Vec::new();
            for mut fl in files {
                fl.cloexec = flags_in & 0x4000_0000 != 0; // MSG_CMSG_CLOEXEC
                match add_fd_file(id, fl) { Some(fd) => nums.push(fd as i32), None => break }
            }
            let need = 16 + nums.len() * 4;
            if ctl != 0 && room >= need {
                let mut c = Vec::with_capacity((need + 7) & !7);
                c.extend_from_slice(&(need as u64).to_le_bytes());
                c.extend_from_slice(&1i32.to_le_bytes()); // SOL_SOCKET
                c.extend_from_slice(&1i32.to_le_bytes()); // SCM_RIGHTS
                for n in &nums { c.extend_from_slice(&n.to_le_bytes()); }
                while c.len() % 8 != 0 { c.push(0); }
                put(cr3, ctl, &c);
                clen = c.len();
            } else {
                flags |= 8; // MSG_CTRUNC
            }
        }
        put(cr3, msg + 40, &(clen as u64).to_le_bytes());
        put(cr3, msg + 48, &flags.to_le_bytes());
        put(cr3, msg + 8, &0u32.to_le_bytes()); // kein Absendername
    }
    Some(n as u64)
}

/// fertigen Datei-Eintrag in die fd-Tabelle legen (unter proc::LOCK)
fn add_fd_file(id: u32, fl: OpenFile) -> Option<usize> {
    if fds_full(id) {
        // die Datei nicht einfach vergessen: Pipes und Sockets zaehlen ihre Besitzer
        let mut wakes = Vec::new();
        close_file(&fl, &mut wakes);
        for (p, v) in wakes { sched::wake(p, v); }
        return None;
    }
    let s = st(id)?;
    let fd = s.fds.iter().position(|e| e.is_none()).unwrap_or(s.fds.len());
    if fd == s.fds.len() { s.fds.push(None); }
    s.fds[fd] = Some(fl);
    Some(fd)
}

/// Dateinummern aus einer msghdr (SCM_RIGHTS) lesen
fn cmsg_fds(cr3: u64, m: &[u8]) -> Vec<i32> {
    let ctl = u64::from_le_bytes(m[32..40].try_into().unwrap());
    let len = u64::from_le_bytes(m[40..48].try_into().unwrap()) as usize;
    let mut out = Vec::new();
    if ctl == 0 || len < 16 { return out; }
    let Some(c) = get_bytes(cr3, ctl, len.min(4096)) else { return out };
    let mut o = 0;
    while o + 16 <= c.len() {
        let cl = u64::from_le_bytes(c[o..o + 8].try_into().unwrap()) as usize;
        let level = i32::from_le_bytes(c[o + 8..o + 12].try_into().unwrap());
        let ty = i32::from_le_bytes(c[o + 12..o + 16].try_into().unwrap());
        if cl < 16 || o + cl > c.len() { break; }
        if level == 1 && ty == 1 {
            for k in (o + 16..o + cl).step_by(4) {
                if k + 4 <= o + cl { out.push(i32::from_le_bytes(c[k..k + 4].try_into().unwrap())); }
            }
        }
        o += (cl + 7) & !7;
    }
    out
}

/// sendto/sendmsg auf einem Unix-Socket
fn unix_send_call(id: u32, cr3: u64, nr: u64, u: usize, a1: u64, a2: u64) -> u64 {
    let (data, fds) = if nr == 44 {
        (get_bytes(cr3, a1, a2.min(16 << 20) as usize), Vec::new())
    } else {
        match get_bytes(cr3, a1, 56) {
            Some(m) => {
                let r = |o: usize| u64::from_le_bytes(m[o..o + 8].try_into().unwrap());
                (read_iovs(cr3, r(16), r(24)).and_then(|v| gather(cr3, &v)), cmsg_fds(cr3, &m))
            }
            None => (None, Vec::new()),
        }
    };
    let Some(data) = data else { return err(EFAULT) };
    let _g = proc::LOCK.lock();
    unix_send(id, u, &data, &fds)
}

fn unix_syscall(f: &mut Frame, id: u32, cr3: u64, nr: u64, u: usize, a: [u64; 6]) -> bool {
    let [_a0, a1, a2, a3, a4, a5] = a;
    match nr {
        // bind
        49 => {
            let Some(name) = unix_name(cr3, a1, a2) else { f.rax = err(EINVAL); return true };
            let _g = proc::LOCK.lock();
            // im Kaefig nur Namen im eigenen Bereich (sonst koennte es sich als Fensterdienst ausgeben)
            if st(id).and_then(|s| s.cage.as_ref()).map_or(false, |c| !name.starts_with('/') || !c.writes(&resolve("/", &name))) { f.rax = err(13); return true; }
            let cage = cage_id(id);
            if unixs().iter().flatten().any(|x| x.name.as_deref() == Some(name.as_str())) { f.rax = err(98); return true; } // EADDRINUSE
            if let Some(Some(x)) = unixs().get_mut(u) { x.name = Some(name); x.cage = cage; }
            f.rax = 0;
        }
        // listen
        50 => {
            let _g = proc::LOCK.lock();
            f.rax = match unixs().get_mut(u) { Some(Some(x)) if x.name.is_some() => { x.listening = true; 0 } _ => err(EINVAL) };
        }
        // connect
        42 => {
            let Some(name) = unix_name(cr3, a1, a2) else { f.rax = err(EINVAL); return true };
            let _g = proc::LOCK.lock();
            let Some(li) = unixs().iter().position(|x| x.as_ref().map_or(false, |x| x.listening && x.name.as_deref() == Some(name.as_str()))) else {
                f.rax = err(111); return true; // ECONNREFUSED
            };
            // im Kaefig: nur die Fensterverwaltung und eigene Dienste, kein X11 (dort liest jeder alle Tasten mit)
            let c = cage_id(id);
            if c != 0 && name != "/run/wayland-0" && unixs()[li].as_ref().map_or(0, |l| l.cage) != c { f.rax = err(13); return true; }
            let ty = unixs()[li].as_ref().map_or(1, |l| l.ty) as u64;
            let (c2s, s2c) = (new_sock_pipe(ty), new_sock_pipe(ty));
            let me = tgid(id);
            if let Some(Some(l)) = unixs().get_mut(li) { l.backlog.push_back((c2s, s2c, me)); }
            let lpid = 0;
            if let Some(Some(x)) = unixs().get_mut(u) { x.conn = Some((s2c, c2s)); x.peer_pid = lpid; }
            f.rax = 0;
        }
        // accept, accept4
        43 | 288 => {
            let flags = if nr == 288 { a3 } else { 0 };
            let (addr, alen) = (a1, a2);
            let try_accept = move || -> Option<u64> {
                let _g = proc::LOCK.lock();
                let x = unixs().get_mut(u)?.as_mut()?;
                if !x.listening { return Some(err(EINVAL)); }
                let lty = x.ty as u64;
                let (rx, tx, peer) = x.backlog.pop_front()?;
                let nu = new_unix(Some((rx, tx)), flags & 0x800 != 0, peer, lty);
                let fd = add_fd(id, Kind::Unix(nu), "socket:unix")?;
                if let Some(Some(fl)) = st(id).and_then(|s| s.fds.get_mut(fd)) { fl.cloexec = flags & 0x80000 != 0; }
                if addr != 0 { write_unix_addr(cr3, addr, alen, ""); }
                Some(fd as u64)
            };
            if let Some(r) = try_accept() { f.rax = r; return true; }
            let nb = { let _g = proc::LOCK.lock(); unixs().get(u).and_then(|x| x.as_ref()).map_or(true, |x| x.nonblock) };
            if nb { f.rax = err(EAGAIN); return true; }
            start_netd();
            let mut ta = try_accept;
            add_check(id, Box::new(move || if alive(id, cr3) { ta() } else { Some(0) }));
            sched::block_current(f, TaskState::Blocked);
        }
        // sendto, sendmsg
        44 | 46 => f.rax = unix_send_call(id, cr3, nr, u, a1, a2),
        // recvfrom, recvmsg
        45 | 47 => {
            let (iov, msg, flags) = if nr == 45 {
                (vec![(a1, a2)], 0u64, a3)
            } else {
                match get_bytes(cr3, a1, 56) {
                    Some(m) => {
                        let r = |o: usize| u64::from_le_bytes(m[o..o + 8].try_into().unwrap());
                        match read_iovs(cr3, r(16), r(24)) { Some(v) => (v, a1, a2), None => { f.rax = err(EFAULT); return true } }
                    }
                    None => { f.rax = err(EFAULT); return true }
                }
            };
            let r = { let _g = proc::LOCK.lock(); unix_try_recv(id, cr3, u, &iov, msg, flags) };
            if let Some(r) = r {
                if nr == 45 && a4 != 0 { write_unix_addr(cr3, a4, a5, ""); }
                f.rax = r;
                return true;
            }
            let nb = flags & 0x40 != 0 || { let _g = proc::LOCK.lock(); unixs().get(u).and_then(|x| x.as_ref()).map_or(true, |x| x.nonblock) };
            if nb { f.rax = err(EAGAIN); return true; }
            start_netd();
            add_check(id, Box::new(move || {
                if !alive(id, cr3) { return Some(0); }
                let _g = proc::LOCK.lock();
                unix_try_recv(id, cr3, u, &iov, msg, flags)
            }));
            sched::block_current(f, TaskState::Blocked);
        }
        // shutdown: 0 nicht mehr lesen, 1 nicht mehr schreiben, 2 beides
        48 => {
            let _g = proc::LOCK.lock();
            let mut wakes = Vec::new();
            if a1 != 1 { if let Some(Some(p)) = unix_rx(u).and_then(|i| pipes().get_mut(i)) { p.readers = 0; p.writers = 0; p.wake_all(0, &mut wakes); } }
            if a1 != 0 { if let Some(Some(p)) = unix_tx(u).and_then(|i| pipes().get_mut(i)) { p.writers = 0; p.wake_all(0, &mut wakes); } }
            for (p, v) in wakes { sched::wake(p, v); }
            f.rax = 0;
        }
        // getsockname / getpeername
        51 | 52 => {
            let name = { let _g = proc::LOCK.lock(); unixs().get(u).and_then(|x| x.as_ref()).and_then(|x| x.name.clone()).unwrap_or_default() };
            write_unix_addr(cr3, a1, a2, if nr == 51 { &name } else { "" });
            f.rax = 0;
        }
        54 => f.rax = 0,
        // getsockopt: SO_PEERCRED (Prozess der Gegenseite), SO_TYPE, SO_ERROR
        55 => {
            let v: Vec<u8> = match (a1, a2) {
                (1, 17) => {
                    let pid = { let _g = proc::LOCK.lock(); unixs().get(u).and_then(|x| x.as_ref()).map_or(0, |x| x.peer_pid) };
                    let mut b = vec![0u8; 12];
                    b[..4].copy_from_slice(&pid.to_le_bytes());
                    b
                }
                (1, 3) => { let _g = proc::LOCK.lock(); (unixs().get(u).and_then(|x| x.as_ref()).map_or(1, |x| x.ty) as u32).to_le_bytes().to_vec() }
                (1, 7) | (1, 8) => 212992u32.to_le_bytes().to_vec(), // SO_SNDBUF, SO_RCVBUF
                (1, 39) => 1u32.to_le_bytes().to_vec(), // SO_DOMAIN
                _ => 0u32.to_le_bytes().to_vec(),
            };
            if a3 != 0 { put(cr3, a3, &v); }
            if a4 != 0 { put(cr3, a4, &(v.len() as u32).to_le_bytes()); }
            f.rax = 0;
        }
        _ => return false,
    }
    true
}

// ------------------------------------------------------------------ Geteilter Speicher (memfd)
//
// memfd_create liefert eine Datei im Arbeitsspeicher. Mit mmap(MAP_SHARED) sehen alle
// Programme, die sie einblenden, dieselben physischen Seiten – so tauschen z. B. ein
// Wayland-Programm und der Fenstermanager Bildpuffer aus, ohne zu kopieren.

struct Shm {
    pages: Vec<u64>,
    size: usize,
    /// offene Dateinummern
    refs: u32,
    /// Einblendungen (je Prozess und mmap)
    maps: u32,
}

static mut SHMS: Vec<Option<Shm>> = Vec::new();
fn shms() -> &'static mut Vec<Option<Shm>> { unsafe { &mut *core::ptr::addr_of_mut!(SHMS) } }

/// Groesse hoechstens 1 GiB, Seiten werden genullt angelegt (unter proc::LOCK)
fn shm_resize(i: usize, size: u64) -> u64 {
    if size > MAX_FILE as u64 { return err(27); }
    let Some(Some(m)) = shms().get_mut(i) else { return err(EBADF) };
    let need = ((size + PAGE - 1) / PAGE) as usize;
    if need > m.pages.len() && !enough_ram((need - m.pages.len()) as u64 * PAGE) { return err(ENOMEM); }
    while m.pages.len() < need {
        match memory::shared_page() { Some(p) => m.pages.push(p), None => return err(ENOMEM) }
    }
    m.size = size as usize;
    0
}

/// Lesen/Schreiben ab pos (unter proc::LOCK)
fn shm_rw(i: usize, pos: usize, data: Option<&[u8]>, out: Option<&mut [u8]>) -> Result<usize, i64> {
    if pos > MAX_FILE { return if data.is_some() { Err(27) } else { Ok(0) }; }
    let Some(Some(m)) = shms().get_mut(i) else { return Err(EBADF) };
    if let Some(d) = data {
        let end = pos + d.len();
        if end > m.size {
            if shm_resize(i, end as u64) != 0 { return Err(ENOMEM); }
        }
        let m = shms()[i].as_mut().unwrap();
        let mut k = 0;
        while k < d.len() {
            let (pg, off) = ((pos + k) / PAGE as usize, (pos + k) % PAGE as usize);
            let n = (PAGE as usize - off).min(d.len() - k);
            unsafe { core::ptr::copy_nonoverlapping(d[k..k + n].as_ptr(), (m.pages[pg] + off as u64) as *mut u8, n); }
            k += n;
        }
        return Ok(d.len());
    }
    let out = out.unwrap();
    let n = out.len().min(m.size.saturating_sub(pos));
    let mut k = 0;
    while k < n {
        let (pg, off) = ((pos + k) / PAGE as usize, (pos + k) % PAGE as usize);
        let c = (PAGE as usize - off).min(n - k);
        unsafe { core::ptr::copy_nonoverlapping((m.pages[pg] + off as u64) as *const u8, out[k..k + c].as_mut_ptr(), c); }
        k += c;
    }
    Ok(n)
}

/// Bereich wird ausgehaengt oder ueberdeckt: geteilten Speicher dort loslassen (unter proc::LOCK).
/// Ohne das blieben alle je benutzten Fensterpuffer bis zum Programmende belegt.
fn shm_unmap(s: &mut State, from: u64, to: u64) {
    let mut k = 0;
    while k < s.shm_maps.len() {
        let (i, a, b) = s.shm_maps[k];
        if b <= from || a >= to { k += 1; continue; }
        let (left, right) = (a < from, b > to);
        match (left, right) {
            (true, true) => {
                s.shm_maps[k].2 = from;
                s.shm_maps.push((i, to, b));
                if let Some(Some(m)) = shms().get_mut(i) { m.maps += 1; }
                k += 1;
            }
            (true, false) => { s.shm_maps[k].2 = from; k += 1; }
            (false, true) => { s.shm_maps[k].1 = to; k += 1; }
            (false, false) => { s.shm_maps.swap_remove(k); shm_release(i, false); }
        }
    }
}

/// Datei geschlossen (fd = true) oder Einblendung geloest; Seiten frei, wenn nichts mehr darauf zeigt
fn shm_release(i: usize, fd: bool) {
    let Some(Some(m)) = shms().get_mut(i) else { return };
    if fd { m.refs = m.refs.saturating_sub(1); } else { m.maps = m.maps.saturating_sub(1); }
    if m.refs == 0 && m.maps == 0 {
        let m = shms()[i].take().unwrap();
        memory::free_later(&m.pages);
    }
}

fn mmap_shm(id: u32, cr3: u64, addr: u64, len: u64, prot: u64, flags: u64, i: usize, off: u64) -> u64 {
    if len == 0 || off % PAGE != 0 { return err(EINVAL); }
    if len > 2 * MAX_FILE as u64 { return err(ENOMEM); }
    let len_p = (len + PAGE - 1) & !(PAGE - 1);
    let shared = flags & 1 != 0;
    let _g = proc::LOCK.lock();
    let Some(s) = st(id) else { return err(EBADF) };
    let start = if flags & 0x10 != 0 {
        if addr & (PAGE - 1) != 0 || addr < USER_BASE || addr.checked_add(len_p).map_or(true, |e| e > MMAP_END) { return err(EINVAL); }
        addr
    } else {
        if s.mmap_next + len_p > MMAP_END { return err(ENOMEM); }
        let a = s.mmap_next;
        s.mmap_next += len_p;
        a
    };
    if flags & 0x10 != 0 {
        // Was vorher dort lag, zuerst ganz aushaengen: sonst landete eine private Kopie in einer Seite,
        // die sich dieses Programm mit anderen teilt
        memory::unmap_user(cr3, start, len_p);
        shm_unmap(s, start, start + len_p);
    }
    let Some(p) = proc::find(tgid(id)) else { return err(ENOMEM) };
    let Some(Some(m)) = shms().get(i) else { return err(EBADF) };
    let pages: Vec<u64> = m.pages.clone();
    let first = (off / PAGE) as usize;
    let mut va = start;
    let mut k = first;
    while va < start + len_p {
        if shared && k < pages.len() {
            if !memory::map_user_shared(cr3, va, pages[k], &mut p.frames) { return err(ENOMEM); }
        } else {
            // privat (oder hinter dem Ende): eigene Kopie
            let Some(phys) = memory::map_user_page(cr3, va, &mut p.frames) else { return err(ENOMEM) };
            unsafe {
                if k < pages.len() { core::ptr::copy_nonoverlapping(pages[k] as *const u8, phys as *mut u8, PAGE as usize); }
                else { core::ptr::write_bytes(phys as *mut u8, 0, PAGE as usize); }
            }
        }
        va += PAGE;
        k += 1;
    }
    if shared {
        if let Some(Some(m)) = shms().get_mut(i) { m.maps += 1; }
        if let Some(s) = st(id) { s.shm_maps.push((i, start, start + len_p)); }
    }
    memory::set_user_prot(cr3, start, len_p, prot);
    start
}

// ------------------------------------------------------------------ Zugang fuer den Kernel (Wayland)
// Der eingebaute Fenstermanager spricht ueber dieselben Unix-Sockets mit Linux-Programmen.

/// Kernel lauscht auf einem Unix-Socket-Namen; liefert die Socket-Nummer
pub fn k_listen(name: &str) -> usize {
    let _g = proc::LOCK.lock();
    let u = new_unix(None, true, 0, 1);
    if let Some(Some(x)) = unixs().get_mut(u) { x.name = Some(String::from(name)); x.listening = true; }
    u
}

/// Neue Verbindung annehmen: (Lese-Pipe, Schreib-Pipe, Prozess der Gegenseite)
pub fn k_accept(u: usize) -> Option<(usize, usize, u32)> {
    let _g = proc::LOCK.lock();
    unixs().get_mut(u)?.as_mut()?.backlog.pop_front()
}

/// Alles Angekommene abholen: (Daten, Dateipakete, Gegenseite noch da?)
pub fn k_read(rx: usize) -> (Vec<u8>, Vec<OpenFile>, bool) {
    let _g = proc::LOCK.lock();
    match pipes().get_mut(rx).and_then(|p| p.as_mut()) {
        Some(p) => {
            let d: Vec<u8> = { let n = p.buf.len(); p.take(n) };
            let mut files = Vec::new();
            while let Some(b) = p.fds.pop_front() { files.extend(b.1); }
            (d, files, p.writers > 0)
        }
        None => (Vec::new(), Vec::new(), false),
    }
}

/// Daten an das Programm schicken (weckt einen wartenden Leser)
pub fn k_write(tx: usize, data: &[u8]) -> bool {
    {
        let _g = proc::LOCK.lock();
        let Some(Some(p)) = pipes().get_mut(tx) else { return false };
        if p.readers == 0 || p.buf.len() > 4 * PIPE_MAX { return false; }
        p.buf.extend(data.iter().copied());
        p.serve();
    }
    true
}

/// Verbindung schliessen
pub fn k_close(rx: usize, tx: usize) {
    let mut wakes = Vec::new();
    {
        let _g = proc::LOCK.lock();
        if let Some(Some(p)) = pipes().get_mut(rx) {
            p.readers = p.readers.saturating_sub(1);
            if p.readers == 0 && p.writers == 0 { pipes()[rx] = None; }
        }
        if let Some(Some(p)) = pipes().get_mut(tx) {
            p.writers = p.writers.saturating_sub(1);
            if p.writers == 0 {
                p.wake_all(0, &mut wakes);
                if p.readers == 0 { pipes()[tx] = None; }
            }
        }
    }
    for (p, v) in wakes { sched::wake(p, v); }
}

/// Eine erhaltene Datei wieder schliessen
pub fn k_close_file(fl: OpenFile) {
    let mut wakes = Vec::new();
    { let _g = proc::LOCK.lock(); close_file(&fl, &mut wakes); }
    for (p, v) in wakes { sched::wake(p, v); }
}

/// Geteilter Speicher hinter einer Datei: (Seiten, Groesse)
pub fn k_shm(fl: &OpenFile) -> Option<(Vec<u64>, usize)> {
    let _g = proc::LOCK.lock();
    match fl.kind {
        Kind::Shm(i) => shms().get(i)?.as_ref().map(|m| (m.pages.clone(), m.size)),
        _ => None,
    }
}

/// Neue Speicher-Datei (memfd) mit Inhalt fuer den Kernel (z. B. Tastaturbelegung fuer Wayland)
pub fn k_new_shm(content: &[u8]) -> Option<OpenFile> {
    let _g = proc::LOCK.lock();
    let v = shms();
    let i = v.iter().position(|e| e.is_none()).unwrap_or(v.len());
    if i == v.len() { v.push(None); }
    v[i] = Some(Shm { pages: Vec::new(), size: 0, refs: 1, maps: 0 });
    if shm_resize(i, content.len() as u64) != 0 { shms()[i] = None; return None; }
    shm_rw(i, 0, Some(content), None).ok()?;
    let mut fl = OpenFile::std(Kind::Shm(i));
    fl.path = String::from("/memfd");
    Some(fl)
}

/// Daten mit Dateien (SCM_RIGHTS) an ein Programm schicken; die Dateien gehen in seinen Besitz ueber
pub fn k_write_fds(tx: usize, data: &[u8], files: Vec<OpenFile>) -> bool {
    {
        let _g = proc::LOCK.lock();
        let Some(Some(p)) = pipes().get_mut(tx) else { return false };
        if !files.is_empty() { p.add_files(files); }
    }
    k_write(tx, data)
}

// ------------------------------------------------------------------ epoll, timerfd, eventfd
// Werden von Ereignisschleifen (libwayland, glib, SDL ...) gebraucht.

#[derive(Clone, Copy, PartialEq)]
enum EvKind { Epoll, Timer, Event }

struct EvObj {
    kind: EvKind,
    refs: u32,
    nonblock: bool,
    /// eventfd: Zaehler; timerfd: abgelaufene Runden
    count: u64,
    semaphore: bool,
    /// timerfd: naechster Ablauf (ms seit Start, 0 = aus) und Wiederholung (ms)
    next: u64,
    interval: u64,
    /// eventfd: wie oft geschrieben wurde (fuer EPOLLET)
    seq: u64,
    /// epoll: beobachtete Dateinummern
    watch: Vec<Watch>,
}

#[derive(Clone)]
struct Watch {
    fd: i32,
    kind: Kind,
    events: u32,
    data: u64,
    /// EPOLLET: schon gemeldete Ereignisse und Stand des Objekts dabei (siehe activity)
    seen: u16,
    act: u64,
}

const EPOLLET: u32 = 1 << 31;
const EPOLLONESHOT: u32 = 1 << 30;

/// Zahl, die sich aendert, sobald etwas Neues zum Lesen ankommt (unter proc::LOCK). EPOLLET meldet
/// nur Neues: Wer die Daten liegen laesst, wird erst bei weiteren Daten wieder geweckt.
fn activity(kind: &Kind) -> u64 {
    let pipe = |i: usize| pipes().get(i).and_then(|p| p.as_ref()).map_or(0, |p| (p.rpos + p.buf.len() as u64) * 2 + (p.writers == 0) as u64);
    match *kind {
        Kind::Sock(_) => crate::net::RX_SEQ.load(Ordering::Relaxed),
        Kind::Unix(u) => match unix_rx(u) {
            Some(i) => pipe(i),
            None => unixs().get(u).and_then(|x| x.as_ref()).map_or(0, |x| x.backlog.len() as u64),
        },
        Kind::PipeR(i) => pipe(i),
        Kind::PtyM(i) => ptys().get(i).and_then(|t| t.as_ref()).map_or(0, |t| pipe(t.s2m)),
        Kind::PtyS(i) => ptys().get(i).and_then(|t| t.as_ref()).map_or(0, |t| pipe(t.m2s)),
        Kind::Timer(i) | Kind::Event(i) => evobjs().get(i).and_then(|o| o.as_ref()).map_or(0, |o| o.seq.wrapping_add(o.next)),
        _ => 0,
    }
}

static mut EVOBJS: Vec<Option<EvObj>> = Vec::new();
fn evobjs() -> &'static mut Vec<Option<EvObj>> { unsafe { &mut *core::ptr::addr_of_mut!(EVOBJS) } }

fn evobj_new(id: u32, kind: EvKind, flags: u64) -> u64 {
    let _g = proc::LOCK.lock();
    let v = evobjs();
    let i = v.iter().position(|e| e.is_none()).unwrap_or(v.len());
    if i == v.len() { v.push(None); }
    v[i] = Some(EvObj { kind, refs: 1, nonblock: flags & 0x800 != 0, count: 0, semaphore: false, next: 0, interval: 0, seq: 0, watch: Vec::new() });
    let k = match kind { EvKind::Epoll => Kind::Epoll(i), EvKind::Timer => Kind::Timer(i), EvKind::Event => Kind::Event(i) };
    match add_fd(id, k, "anon_inode") { Some(fd) => fd as u64, None => { evobjs()[i] = None; err(EBADF) } }
}

/// Objekt-Index zu einer Dateinummer (unter proc::LOCK)
fn evobj_idx(id: u32, fd: u64) -> Option<usize> {
    match st(id)?.fds.get(fd as usize)?.as_ref()?.kind { Kind::Epoll(i) | Kind::Timer(i) | Kind::Event(i) => Some(i), _ => None }
}

fn evobj_of(id: u32, fd: u64) -> Option<usize> {
    let _g = proc::LOCK.lock();
    let i = evobj_idx(id, fd)?;
    match evobjs().get(i)?.as_ref()?.kind { EvKind::Epoll => None, _ => Some(i) }
}

/// Timer nachziehen: abgelaufene Runden zaehlen (unter proc::LOCK)
fn timer_tick(o: &mut EvObj) {
    if o.kind != EvKind::Timer || o.next == 0 { return; }
    let now = crate::idt::ticks();
    if now < o.next { return; }
    if o.interval > 0 {
        let n = (now - o.next) / o.interval + 1;
        o.count += n;
        o.next += n * o.interval;
    } else {
        o.count += 1;
        o.next = 0;
    }
}

fn evobj_ready(i: usize) -> bool {
    match evobjs().get_mut(i).and_then(|o| o.as_mut()) {
        Some(o) => { timer_tick(o); o.count > 0 }
        None => false,
    }
}

/// 8 Byte lesen: Zaehler (eventfd: auch Semaphor-Modus)
fn evobj_take(i: usize) -> Option<u64> {
    let o = evobjs().get_mut(i)?.as_mut()?;
    timer_tick(o);
    if o.count == 0 { return None; }
    Some(if o.semaphore { o.count -= 1; 1 } else { core::mem::replace(&mut o.count, 0) })
}

fn evobj_read(f: &mut Frame, id: u32, cr3: u64, fd: u64, buf: u64, len: u64) {
    if len < 8 { f.rax = err(EINVAL); return; }
    let (got, nb, i) = {
        let _g = proc::LOCK.lock();
        let Some(i) = evobj_idx(id, fd) else { f.rax = err(EBADF); return };
        (evobj_take(i), evobjs().get(i).and_then(|o| o.as_ref()).map_or(true, |o| o.nonblock), i)
    };
    if let Some(v) = got { f.rax = if put(cr3, buf, &v.to_le_bytes()) { 8 } else { err(EFAULT) }; return; }
    if nb { f.rax = err(EAGAIN); return; }
    start_netd();
    add_check(id, Box::new(move || {
        if !alive(id, cr3) { return Some(0); }
        let _g = proc::LOCK.lock();
        if evobjs().get(i).map_or(true, |o| o.is_none()) { return Some(err(EBADF)); }
        evobj_take(i).map(|v| { put(cr3, buf, &v.to_le_bytes()); 8 })
    }));
    sched::block_current(f, TaskState::Blocked);
}

fn ts_ms(b: &[u8]) -> u64 {
    u64::from_le_bytes(b[0..8].try_into().unwrap()).min(1 << 40) * 1000 + u64::from_le_bytes(b[8..16].try_into().unwrap()) / 1_000_000
}

fn timerfd_set(id: u32, cr3: u64, fd: u64, flags: u64, new: u64, old: u64) -> u64 {
    let Some(b) = get_bytes(cr3, new, 32) else { return err(EFAULT) };
    let interval = ts_ms(&b[0..16]);
    let mut value = ts_ms(&b[16..32]);
    // ganz kurze Zeiten (z. B. 1 ns) trotzdem als "jetzt" werten
    if value == 0 && (b[16..32].iter().any(|&x| x != 0)) { value = 1; }
    let _g = proc::LOCK.lock();
    let Some(i) = evobj_idx(id, fd) else { return err(EBADF) };
    let Some(Some(o)) = evobjs().get_mut(i) else { return err(EBADF) };
    if old != 0 { put(cr3, old, &[0u8; 32]); }
    let now = crate::idt::ticks();
    o.interval = interval;
    o.count = 0;
    o.next = if value == 0 { 0 } else if flags & 1 != 0 {
        // absolute Zeit (Monotonuhr = ms seit Start; Echtzeit: Startzeitpunkt abziehen)
        let boot_ms = EPOCH_AT_BOOT.load(Ordering::Relaxed) * 1000;
        if value > boot_ms + now + 10_000_000 { value.saturating_sub(boot_ms).max(1) } else { value.max(1) }
    } else { now + value };
    0
}

fn timerfd_get(id: u32, cr3: u64, fd: u64, cur: u64) -> u64 {
    let _g = proc::LOCK.lock();
    let Some(i) = evobj_idx(id, fd) else { return err(EBADF) };
    let Some(Some(o)) = evobjs().get(i) else { return err(EBADF) };
    let left = if o.next == 0 { 0 } else { o.next.saturating_sub(crate::idt::ticks()) };
    let mut b = [0u8; 32];
    b[0..8].copy_from_slice(&(o.interval / 1000).to_le_bytes());
    b[8..16].copy_from_slice(&((o.interval % 1000) * 1_000_000).to_le_bytes());
    b[16..24].copy_from_slice(&(left / 1000).to_le_bytes());
    b[24..32].copy_from_slice(&((left % 1000) * 1_000_000).to_le_bytes());
    if put(cr3, cur, &b) { 0 } else { err(EFAULT) }
}

fn epoll_ctl(id: u32, cr3: u64, epfd: u64, op: u64, fd: u64, evp: u64) -> u64 {
    let ev = if evp != 0 { get_bytes(cr3, evp, 12) } else { None };
    let _g = proc::LOCK.lock();
    let Some(i) = evobj_idx(id, epfd) else { return err(EBADF) };
    let Some(kind) = st(id).and_then(|s| s.fds.get(fd as usize)).and_then(|e| e.as_ref()).map(|fl| fl.kind.clone()) else { return err(EBADF) };
    let Some(Some(o)) = evobjs().get_mut(i) else { return err(EBADF) };
    if o.kind != EvKind::Epoll { return err(EINVAL); }
    // geschlossene Dateien fallen von selbst heraus (die Nummer kann laengst neu vergeben sein)
    o.watch.retain(|w| w.fd != fd as i32 || w.kind == kind);
    let pos = o.watch.iter().position(|w| w.fd == fd as i32);
    match op {
        1 | 3 => {
            let Some(b) = ev else { return err(EFAULT) };
            let events = u32::from_le_bytes(b[0..4].try_into().unwrap());
            let data = u64::from_le_bytes(b[4..12].try_into().unwrap());
            match (op, pos) {
                (1, Some(_)) => return err(17), // EEXIST
                (1, None) => o.watch.push(Watch { fd: fd as i32, kind, events, data, seen: 0, act: 0 }),
                (_, Some(p)) => o.watch[p] = Watch { fd: fd as i32, kind, events, data, seen: 0, act: 0 },
                (_, None) => return err(2), // ENOENT
            }
            0
        }
        2 => match pos { Some(p) => { o.watch.remove(p); 0 } None => err(2) },
        _ => err(EINVAL),
    }
}

/// Bereite Eintraege einsammeln: (Ereignisse, Nutzdaten)
fn epoll_collect(id: u32, i: usize, max: usize, fast: bool) -> Option<Vec<(u32, u64)>> {
    let watch = {
        let _g = proc::LOCK.lock();
        evobjs().get(i)?.as_ref()?.watch.clone()
    };
    // poll-Bits und epoll-Bits sind fuer IN/OUT/ERR/HUP gleich
    let entries: Vec<(i32, u16)> = watch.iter().map(|w| (if w.events & !(EPOLLET | EPOLLONESHOT) == 0 { -1 } else { w.fd }, (w.events & 0xFFFF) as u16 | 0x18)).collect();
    let revs = ready_of_ex(id, &entries, fast)?;
    let mut out = Vec::new();
    let _g = proc::LOCK.lock();
    let o = evobjs().get_mut(i)?.as_mut()?;
    for (k, r) in revs.iter().enumerate() {
        let r = *r & !0x20;
        let fd = watch[k].fd;
        let Some(w) = o.watch.iter_mut().find(|w| w.fd == fd) else { continue };
        if st(id).and_then(|s| s.fds.get(fd as usize)).and_then(|e| e.as_ref()).map_or(true, |fl| fl.kind != w.kind) { continue; }
        if w.events & EPOLLET != 0 {
            w.seen &= r;
            let act = activity(&w.kind);
            if r & !w.seen == 0 && (act == w.act || r & !4 == 0) { continue; }
            if out.len() >= max { continue; }
            w.seen = r;
            w.act = act;
        }
        if r != 0 && out.len() < max {
            out.push((r as u32, w.data));
            if w.events & EPOLLONESHOT != 0 { w.events &= EPOLLET | EPOLLONESHOT; }
        }
    }
    // reihum: sonst kaemen bei vielen bereiten Eintraegen die hinteren nie dran
    if out.len() == max && max < o.watch.len() { o.watch.rotate_left(max); }
    Some(out)
}

fn epoll_wait(f: &mut Frame, id: u32, cr3: u64, epfd: u64, evs: u64, max: u64, timeout: Option<u64>) {
    let max = (max as usize).clamp(1, 1024);
    let i = { let _g = proc::LOCK.lock(); evobj_idx(id, epfd) };
    let Some(i) = i else { f.rax = err(EBADF); return };
    let write = move |list: &[(u32, u64)]| -> u64 {
        let mut b = Vec::with_capacity(list.len() * 12);
        for (e, d) in list { b.extend_from_slice(&e.to_le_bytes()); b.extend_from_slice(&d.to_le_bytes()); }
        if !b.is_empty() { put(cr3, evs, &b); }
        list.len() as u64
    };
    if let Some(list) = epoll_collect(id, i, max, true) {
        if !list.is_empty() || timeout == Some(0) { f.rax = write(&list); return; }
    }
    let deadline = timeout.map(|t| crate::idt::ticks() + t);
    start_netd();
    add_check(id, Box::new(move || {
        if !alive(id, cr3) { return Some(0); }
        let list = epoll_collect(id, i, max, false).unwrap_or_default();
        if !list.is_empty() || deadline.map_or(false, |d| crate::idt::ticks() >= d) { return Some(write(&list)); }
        None
    }));
    sched::block_current(f, TaskState::Blocked);
}

// ------------------------------------------------------------------ Pseudo-Terminals (/dev/ptmx)
// Terminal-Programme mit Fenster (weston-terminal, spaeter andere) starten darin eine Shell.
// Einfache Zeilendisziplin: Echo, Zeilenmodus mit Loeschtaste, Strg+C, \n -> \r\n bei Ausgabe.

struct Pty {
    /// Master schreibt, Slave liest
    m2s: usize,
    /// Slave schreibt, Master liest
    s2m: usize,
    mrefs: u32,
    srefs: u32,
    ever_slave: bool,
    mnonblock: bool,
    iflag: u32,
    oflag: u32,
    lflag: u32,
    cc: [u8; 19],
    rows: u16,
    cols: u16,
    /// angefangene Zeile im Zeilenmodus
    line: Vec<u8>,
    /// Vordergrund-Prozessgruppe (fuer Strg+C)
    fg: u32,
}

static mut PTYS: Vec<Option<Pty>> = Vec::new();
fn ptys() -> &'static mut Vec<Option<Pty>> { unsafe { &mut *core::ptr::addr_of_mut!(PTYS) } }

fn dev_exists(path: &str) -> bool {
    if let Some(n) = path.strip_prefix("/dev/pts/") {
        return n.parse::<usize>().ok().map_or(false, |i| ptys().get(i).map_or(false, |p| p.is_some()));
    }
    matches!(path, "/dev/ptmx" | "/dev/null" | "/dev/tty" | "/dev/pts" | "/dev/zero" | "/dev/urandom" | "/dev/random")
}

fn pty_open(id: u32, path: &str, flags: u64) -> u64 {
    let _g = proc::LOCK.lock();
    if path == "/dev/ptmx" {
        let v = ptys();
        let i = v.iter().position(|e| e.is_none()).unwrap_or(v.len());
        if i == v.len() { v.push(None); }
        let (m2s, s2m) = (new_pipe(), new_pipe());
        let mut cc = [0u8; 19];
        cc[0] = 3; cc[1] = 0x1C; cc[2] = 0x7F; cc[3] = 0x15; cc[4] = 4; cc[6] = 1;
        v[i] = Some(Pty { m2s, s2m, mrefs: 1, srefs: 0, ever_slave: false, mnonblock: flags & 0x800 != 0,
            iflag: 0x500, oflag: 0x5, lflag: 0x8A3B, cc, rows: 24, cols: 80, line: Vec::new(), fg: 0 });
        return match add_fd(id, Kind::PtyM(i), "/dev/ptmx") { Some(fd) => fd as u64, None => err(EBADF) };
    }
    let Some(i) = path.strip_prefix("/dev/pts/").and_then(|n| n.parse::<usize>().ok()) else { return err(ENOENT) };
    match ptys().get_mut(i) {
        Some(Some(t)) => { t.srefs += 1; t.ever_slave = true; }
        _ => return err(ENOENT),
    }
    let p = String::from(path);
    match add_fd(id, Kind::PtyS(i), &p) { Some(fd) => fd as u64, None => err(EBADF) }
}

fn pty_of(id: u32, fd: u64) -> Option<(usize, bool)> {
    let _g = proc::LOCK.lock();
    match st(id)?.fds.get(fd as usize)?.as_ref()?.kind { Kind::PtyM(i) => Some((i, true)), Kind::PtyS(i) => Some((i, false)), _ => None }
}

fn pty_unref(i: usize, master: bool, wakes: &mut Vec<(u32, u64)>) {
    let Some(Some(t)) = ptys().get_mut(i) else { return };
    if master { t.mrefs = t.mrefs.saturating_sub(1); } else { t.srefs = t.srefs.saturating_sub(1); }
    // wartende Leser der Gegenseite wecken (Ende bzw. Fehler)
    let other = if master { t.m2s } else { t.s2m };
    if let Some(Some(p)) = pipes().get_mut(other) { p.wake_all(if master { 0 } else { err(EIO) }, wakes); }
    if t.mrefs == 0 && t.srefs == 0 {
        let t = ptys()[i].take().unwrap();
        pipes()[t.m2s] = None;
        pipes()[t.s2m] = None;
    }
}

fn pty_ready(i: usize, master: bool, ev: u16) -> u16 {
    let Some(Some(t)) = ptys().get(i) else { return 0x20 };
    let pi = if master { t.s2m } else { t.m2s };
    let has = pipes().get(pi).and_then(|p| p.as_ref()).map_or(false, |p| !p.buf.is_empty());
    let hup = if master { t.ever_slave && t.srefs == 0 } else { t.mrefs == 0 };
    (if has { ev & 1 } else { 0 }) | (ev & 4) | if hup { 0x10 } else { 0 }
}

/// Bytes in eine Pipe legen und ggf. den wartenden Leser bedienen
fn pipe_push(pi: usize, data: &[u8]) {
    if let Some(Some(p)) = pipes().get_mut(pi) {
        p.buf.extend(data.iter().copied());
        p.serve();
    }
}

/// Ausgabe-Umwandlung (ONLCR): \n -> \r\n
fn pty_out(t: &Pty, data: &[u8]) -> Vec<u8> {
    if t.oflag & 0x1 == 0 || t.oflag & 0x4 == 0 { return data.to_vec(); }
    let mut o = Vec::with_capacity(data.len() + 8);
    for &b in data { if b == b'\n' { o.push(b'\r'); } o.push(b); }
    o
}

/// Schreiben auf Master (Tastatur -> Programm) oder Slave (Programm -> Bildschirm)
fn pty_write(i: usize, master: bool, data: &[u8]) -> u64 {
    let Some(Some(t)) = ptys().get_mut(i) else { return err(EIO) };
    if !master {
        let o = pty_out(t, data);
        let s2m = t.s2m;
        pipe_push(s2m, &o);
        return data.len() as u64;
    }
    let canon = t.lflag & 0x2 != 0;
    let echo = t.lflag & 0x8 != 0;
    let isig = t.lflag & 0x1 != 0;
    let mut to_prog: Vec<u8> = Vec::new();
    let mut to_screen: Vec<u8> = Vec::new();
    let mut sigint = false;
    for &b0 in data {
        let b = if b0 == b'\r' && t.iflag & 0x100 != 0 { b'\n' } else { b0 };
        if isig && b == t.cc[0] { sigint = true; t.line.clear(); if echo { to_screen.extend_from_slice(b"^C\r\n"); } continue; }
        if canon {
            if b == t.cc[2] || b == 8 {
                if t.line.pop().is_some() && echo { to_screen.extend_from_slice(b"\x08 \x08"); }
                continue;
            }
            if b == t.cc[4] { to_prog.extend(t.line.drain(..)); continue; } // Strg+D
            t.line.push(b);
            if echo { if b == b'\n' { to_screen.extend_from_slice(b"\r\n"); } else { to_screen.push(b); } }
            if b == b'\n' { to_prog.extend(t.line.drain(..)); }
        } else {
            to_prog.push(b);
            if echo { to_screen.push(b); }
        }
    }
    let (m2s, s2m, fg) = (t.m2s, t.s2m, t.fg);
    if !to_prog.is_empty() { pipe_push(m2s, &to_prog); }
    if !to_screen.is_empty() { pipe_push(s2m, &to_screen); }
    if sigint && fg != 0 { SIGQ.lock_push(fg); }
    data.len() as u64
}

/// Strg+C-Signale ausserhalb von proc::LOCK zustellen
struct SigQ;
static mut SIGQ_V: Vec<u32> = Vec::new();
impl SigQ { fn lock_push(&self, pid: u32) { unsafe { (*core::ptr::addr_of_mut!(SIGQ_V)).push(pid); } } }
static SIGQ: SigQ = SigQ;
fn flush_sigq() {
    let v: Vec<u32> = { let _g = proc::LOCK.lock(); unsafe { core::mem::take(&mut *core::ptr::addr_of_mut!(SIGQ_V)) } };
    if v.is_empty() { return; }
    // Strg+C gilt der ganzen Vordergrund-Prozessgruppe (z. B. allen Teilen einer Pipeline)
    let targets: Vec<u32> = {
        let _g = proc::LOCK.lock();
        proc::linux_ids().into_iter().filter(|&p| v.contains(&pgid_of(p)) || v.contains(&p)).collect()
    };
    for pid in targets.into_iter().rev() { send_signal(pid, 2); }
}

fn pty_ioctl(id: u32, cr3: u64, i: usize, master: bool, req: u64, arg: u64) -> u64 {
    let r = {
        let _g = proc::LOCK.lock();
        let Some(Some(t)) = ptys().get_mut(i) else { return err(EIO) };
        match req {
            0x5401 => { // TCGETS
                let mut b = [0u8; 36];
                b[0..4].copy_from_slice(&t.iflag.to_le_bytes());
                b[4..8].copy_from_slice(&t.oflag.to_le_bytes());
                b[8..12].copy_from_slice(&0xBFu32.to_le_bytes());
                b[12..16].copy_from_slice(&t.lflag.to_le_bytes());
                b[17..36].copy_from_slice(&t.cc);
                if put(cr3, arg, &b) { 0 } else { err(EFAULT) }
            }
            0x5402..=0x5404 => match get_bytes(cr3, arg, 36) { // TCSETS(W/F)
                Some(b) => {
                    t.iflag = u32::from_le_bytes(b[0..4].try_into().unwrap());
                    t.oflag = u32::from_le_bytes(b[4..8].try_into().unwrap());
                    t.lflag = u32::from_le_bytes(b[12..16].try_into().unwrap());
                    t.cc.copy_from_slice(&b[17..36]);
                    if t.lflag & 0x2 == 0 && !t.line.is_empty() { let l: Vec<u8> = t.line.drain(..).collect(); let m = t.m2s; pipe_push(m, &l); }
                    0
                }
                None => err(EFAULT),
            },
            0x5413 => { // TIOCGWINSZ
                let mut w = [0u8; 8];
                w[0..2].copy_from_slice(&t.rows.to_le_bytes());
                w[2..4].copy_from_slice(&t.cols.to_le_bytes());
                if put(cr3, arg, &w) { 0 } else { err(EFAULT) }
            }
            0x5414 => match get_bytes(cr3, arg, 8) { // TIOCSWINSZ
                Some(w) => { t.rows = u16::from_le_bytes([w[0], w[1]]); t.cols = u16::from_le_bytes([w[2], w[3]]); 0 }
                None => err(EFAULT),
            },
            0x80045430 => if put(cr3, arg, &(i as u32).to_le_bytes()) { 0 } else { err(EFAULT) }, // TIOCGPTN
            0x40045431 => 0, // TIOCSPTLCK
            0x540E => { if !master { t.fg = pgid_of(id); } 0 } // TIOCSCTTY
            0x540F => if put(cr3, arg, &(if t.fg == 0 { pgid_of(id) } else { t.fg }).to_le_bytes()) { 0 } else { err(EFAULT) }, // TIOCGPGRP
            0x5410 => { if let Some(b) = get_bytes(cr3, arg, 4) { t.fg = u32::from_le_bytes([b[0], b[1], b[2], b[3]]); } 0 } // TIOCSPGRP
            0x541B => { // FIONREAD
                let pi = if master { t.s2m } else { t.m2s };
                let n = pipes().get(pi).and_then(|p| p.as_ref()).map_or(0, |p| p.buf.len()) as u32;
                if put(cr3, arg, &n.to_le_bytes()) { 0 } else { err(EFAULT) }
            }
            0x5441 => err(EINVAL), // TIOCGPTPEER: Programme nehmen dann /dev/pts/N
            _ => err(ENOTTY),
        }
    };
    flush_sigq();
    r
}
