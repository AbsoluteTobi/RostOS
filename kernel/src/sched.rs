//! Praeemptives Multitasking auf mehreren CPU-Kernen, mit Prioritaeten.
//!
//! - Jeder Kern hat einen Timer (1000 Hz) und waehlt selbst seinen naechsten Task.
//! - Es laeuft immer ein bereiter Task mit der hoechsten Prioritaet; gleiche
//!   Prioritaet wechselt sich alle 2 ms ab (Round Robin).
//! - Ein Task laeuft nie auf zwei Kernen gleichzeitig (running_on).
//! - Aging: wer lange wartet, steigt in der Prioritaet (kein Verhungern).
//! - Jeder Kern hat einen eigenen Leerlauf-Task, der die CPU schlafen legt.

extern crate alloc;

use crate::idt::{ticks, Frame, TIMER_HZ};
use crate::sync::{cpu_id, percpu, SpinLock, MAX_CPUS};
use alloc::{boxed::Box, vec::Vec};
use core::ptr::addr_of_mut;
use core::sync::atomic::{AtomicU64, Ordering};

const SLICE_TICKS: u64 = 2;
const AGING_TICKS: u64 = 50;

pub const PRIO_UI: u8 = 0;
pub const PRIO_NORMAL: u8 = 1;
pub const PRIO_BACKGROUND: u8 = 2;
pub const PRIO_IDLE: u8 = 3;

const IDLE_NAMES: [&str; MAX_CPUS] = [
    "kernel (Leerlauf 0)", "leerlauf 1", "leerlauf 2", "leerlauf 3", "leerlauf 4", "leerlauf 5",
    "leerlauf 6", "leerlauf 7", "leerlauf 8", "leerlauf 9", "leerlauf 10", "leerlauf 11",
    "leerlauf 12", "leerlauf 13", "leerlauf 14", "leerlauf 15",
];

#[derive(Clone, Copy, PartialEq)]
pub enum State {
    Ready,
    Sleeping(u64),
    Blocked, // wartet auf einen Systemdienst (z. B. Datei lesen)
    /// ein Signal wird gerade zugestellt (hold): weder wecken noch einplanen
    Held,
    Dead,
}

struct Task {
    id: u32,
    name: &'static str,
    state: State,
    frame: Box<Frame>,
    stack_slot: Option<usize>,
    cpu_ticks: u64,
    killable: bool,
    prio: u8,
    last_run: u64,
    running_on: Option<u8>,
    affinity: Option<u8>,
    last_cpu: u8,
    cr3: u64, // 0 = Kernel-Adressraum, sonst eigener Adressraum eines Programms
    fs_base: u64, // FS-Basis (Thread-Local-Storage von Linux-Programmen)
    gs_base: u64, // GS-Basis (z. B. WebAssembly-Speicher in Firefox)
    /// Aufwecken kam, bevor der Task schlafen ging (futex): naechstes Blockieren entfaellt
    wake_pending: bool,
    /// scharfgeschaltet (arm): ein Wecken vor dem Blockieren wird hier aufgehoben
    armed: Option<Option<u64>>,
}

impl Task {
    fn eff_prio(&self, now: u64) -> u8 {
        if self.prio == PRIO_IDLE { return PRIO_IDLE; }
        let boost = ((now.saturating_sub(self.last_run)) / AGING_TICKS).min(255) as u8;
        self.prio.saturating_sub(boost)
    }
    fn eligible(&self, cpu: u8) -> bool {
        self.state == State::Ready
            && self.running_on.map_or(true, |c| c == cpu)
            && self.affinity.map_or(true, |a| a == cpu)
    }
}

#[derive(Clone, Copy)]
pub struct TaskInfo {
    pub mem_kib: u64,
    pub prio: u8,
    pub id: u32,
    pub name: &'static str,
    pub state: State,
    pub cpu_ticks: u64,
    pub cpu: u8,
    pub running: bool,
}

pub const EMPTY_INFO: TaskInfo = TaskInfo { mem_kib: 0, prio: 0, id: 0, name: "", state: State::Dead, cpu_ticks: 0, cpu: 0, running: false };

struct Sched {
    tasks: Vec<Task>,
    cur: [u32; MAX_CPUS], // Task-ID pro Kern
    next_id: u32,
    running: bool,
}

static LOCK: SpinLock = SpinLock::new();
static mut SCHED: Sched = Sched { tasks: Vec::new(), cur: [u32::MAX; MAX_CPUS], next_id: 1, running: false };
pub static SWITCHES: AtomicU64 = AtomicU64::new(0);
pub static CRASHES: AtomicU64 = AtomicU64::new(0);
static mut LAST_CRASH: crate::gfx::StrBuf<96> = crate::gfx::StrBuf::new();

/// Nur mit gehaltener Sperre benutzen
fn s() -> &'static mut Sched {
    unsafe { &mut *addr_of_mut!(SCHED) }
}

fn idx(sc: &Sched, id: u32) -> Option<usize> {
    sc.tasks.iter().position(|t| t.id == id)
}

fn idle_task(cpu: usize) -> Task {
    Task {
        id: 0, name: IDLE_NAMES[cpu], state: State::Ready, frame: Box::new(Frame::zeroed()),
        stack_slot: None, cpu_ticks: 0, killable: false, prio: PRIO_IDLE, last_run: 0,
        running_on: Some(cpu as u8), affinity: Some(cpu as u8), last_cpu: cpu as u8, cr3: 0, fs_base: 0, gs_base: 0, wake_pending: false, armed: None,
    }
}

/// Der laufende Kernel-Code auf Kern 0 wird Task 0 (Leerlauf von Kern 0)
pub fn init() {
    let t = idle_task(0);
    let _g = LOCK.lock();
    let sc = s();
    sc.tasks.push(t);
    sc.cur[0] = 0;
    sc.running = true;
}

/// Leerlauf-Task fuer einen weiteren Kern anlegen (der Kern laeuft gerade darin)
pub fn register_idle(cpu: usize) {
    let mut t = idle_task(cpu);
    let _g = LOCK.lock();
    let sc = s();
    t.id = sc.next_id;
    sc.next_id += 1;
    sc.cur[cpu] = t.id;
    sc.tasks.push(t);
}

extern "C" fn task_entry(f: usize) -> ! {
    let f: fn() = unsafe { core::mem::transmute(f) };
    f();
    exit()
}

pub fn spawn(name: &'static str, f: fn()) -> u32 {
    spawn_ex(name, f, true, PRIO_NORMAL)
}

/// Neuen Task starten. 2 MiB Stack, aber nur benutzte Seiten belegen RAM.
pub fn spawn_ex(name: &'static str, f: fn(), killable: bool, prio: u8) -> u32 {
    let Some((slot, top)) = crate::memory::stack_alloc() else { return 0 };
    let mut fr = Box::new(Frame::zeroed());
    fr.init_fpu();
    fr.rip = task_entry as *const () as usize as u64;
    fr.cs = crate::gdt::KERNEL_CS as u64;
    fr.ss = crate::gdt::KERNEL_DS as u64;
    fr.rflags = 0x202;
    fr.rsp = top - 8;
    fr.rdi = f as usize as u64;
    let _g = LOCK.lock();
    let sc = s();
    let id = sc.next_id;
    sc.next_id += 1;
    sc.tasks.push(Task {
        id, name, state: State::Ready, frame: fr, stack_slot: Some(slot), cpu_ticks: 0,
        killable, prio, last_run: ticks(), running_on: None, affinity: None, last_cpu: 0, cr3: 0, fs_base: 0, gs_base: 0, wake_pending: false, armed: None,
    });
    id
}

/// Programm (Ring 3) als Task starten: eigener Adressraum, Einsprung und Stack im Programm
pub fn spawn_user(name: &'static str, cr3: u64, entry: u64, rsp: u64) -> u32 {
    let mut fr = Box::new(Frame::zeroed());
    fr.init_fpu();
    fr.rip = entry;
    fr.cs = crate::gdt::USER_CS as u64;
    fr.ss = crate::gdt::USER_DS as u64;
    fr.rflags = 0x202;
    fr.rsp = rsp;
    let _g = LOCK.lock();
    let sc = s();
    let id = sc.next_id;
    sc.next_id += 1;
    sc.tasks.push(Task {
        id, name, state: State::Ready, frame: fr, stack_slot: None, cpu_ticks: 0,
        killable: true, prio: PRIO_NORMAL, last_run: ticks(), running_on: None, affinity: None, last_cpu: 0, cr3, fs_base: 0, gs_base: 0, wake_pending: false, armed: None,
    });
    id
}

/// Programm-Task als Kopie eines Registerzustands starten (fork)
pub fn spawn_user_frame(name: &'static str, cr3: u64, frame: &Frame, fs_base: u64) -> u32 {
    let gs = current_gs_base(); // fork und neue Threads erben sie
    let fr = Box::new(*frame);
    let _g = LOCK.lock();
    let sc = s();
    let id = sc.next_id;
    sc.next_id += 1;
    sc.tasks.push(Task {
        id, name, state: State::Ready, frame: fr, stack_slot: None, cpu_ticks: 0,
        killable: true, prio: PRIO_NORMAL, last_run: ticks(), running_on: None, affinity: None, last_cpu: 0, cr3, fs_base, gs_base: gs, wake_pending: false, armed: None,
    });
    id
}

/// So viele Tasks (Programme und ihre Threads) darf es insgesamt geben
const MAX_TASKS: usize = 2000;
pub fn room_for_task() -> bool { let _g = LOCK.lock(); s().tasks.len() < MAX_TASKS }

/// FS-Basis des laufenden Tasks lesen
pub fn current_fs_base() -> u64 {
    let _g = LOCK.lock();
    let sc = s();
    idx(sc, sc.cur[cpu_id()]).map_or(0, |i| sc.tasks[i].fs_base)
}

/// Blockierten Programm-Task mit einem neuen Programmabbild weiterlaufen lassen (execve)
pub fn exec_replace(id: u32, cr3: u64, entry: u64, rsp: u64) -> bool {
    let _g = LOCK.lock();
    let sc = s();
    let Some(i) = idx(sc, id) else { return false };
    let t = &mut sc.tasks[i];
    if t.state != State::Blocked { return false; }
    let mut fr = Frame::zeroed();
    fr.init_fpu();
    fr.rip = entry;
    fr.cs = crate::gdt::USER_CS as u64;
    fr.ss = crate::gdt::USER_DS as u64;
    fr.rflags = 0x202;
    fr.rsp = rsp;
    *t.frame = fr;
    t.cr3 = cr3;
    t.fs_base = 0;
    t.gs_base = 0;
    t.state = State::Ready;
    true
}

/// Aus einem Interrupt: laufenden Task schlafen legen bzw. blockieren und wechseln
pub fn block_current(f: &mut Frame, state: State) {
    let cpu = cpu_id();
    let _g = LOCK.lock();
    let sc = s();
    if let Some(i) = idx(sc, sc.cur[cpu]) { sc.tasks[i].state = state; }
    pick(sc, f, cpu, true, true);
}

/// Wie block_current, fuehrt aber `then` aus, nachdem der Task als wartend markiert ist (noch unter
/// der Sperre). So kann ein anderer Kern ihn nicht "wecken", bevor er wirklich wartet –
/// sonst ginge das Wecken verloren und das Programm hinge fuer immer.
pub fn block_current_then(f: &mut Frame, state: State, then: impl FnOnce()) {
    let cpu = cpu_id();
    let _g = LOCK.lock();
    let sc = s();
    if let Some(i) = idx(sc, sc.cur[cpu]) { sc.tasks[i].state = state; }
    then();
    pick(sc, f, cpu, true, true);
}

/// Aus einem Interrupt: laufenden Task beenden und wechseln
pub fn exit_current(f: &mut Frame) {
    let cpu = cpu_id();
    let _g = LOCK.lock();
    let sc = s();
    if let Some(i) = idx(sc, sc.cur[cpu]) { sc.tasks[i].state = State::Dead; }
    pick(sc, f, cpu, false, true);
}

/// Blockierten Task wecken und ihm ein Ergebnis (rax) mitgeben
pub fn wake(id: u32, rax: u64) {
    let _g = LOCK.lock();
    if let Some(i) = idx(s(), id) {
        let t = &mut s().tasks[i];
        if t.state == State::Blocked {
            t.frame.rax = rax;
            t.state = State::Ready;
        } else if let Some(None) = t.armed {
            t.armed = Some(Some(rax));
        }
    }
}

/// Vor dem Anmelden als Wartender aufrufen: ein Wecken, das kommt, bevor der Task blockiert,
/// geht dann nicht verloren (block_armed liefert es sofort)
pub fn arm() {
    let cpu = cpu_id();
    let _g = LOCK.lock();
    let sc = s();
    if let Some(i) = idx(sc, sc.cur[cpu]) { sc.tasks[i].armed = Some(None); }
}

/// Scharfschaltung ohne Blockieren aufheben (Ergebnis kam gleich)
pub fn disarm() {
    let cpu = cpu_id();
    let _g = LOCK.lock();
    let sc = s();
    if let Some(i) = idx(sc, sc.cur[cpu]) { sc.tasks[i].armed = None; }
}

/// Blockieren nach arm(): wurde inzwischen schon geweckt, gleich mit dem Ergebnis weiter
pub fn block_armed(f: &mut Frame, state: State) {
    let cpu = cpu_id();
    let _g = LOCK.lock();
    let sc = s();
    if let Some(i) = idx(sc, sc.cur[cpu]) {
        if let Some(Some(r)) = sc.tasks[i].armed.take() { f.rax = r; return; }
        sc.tasks[i].state = state;
    }
    pick(sc, f, cpu, true, true);
}

/// Verbrauchte Rechenzeit (ms) dieser Tasks
pub fn cpu_ms(ids: &[u32]) -> u64 {
    let _g = LOCK.lock();
    s().tasks.iter().filter(|t| ids.contains(&t.id)).map(|t| t.cpu_ticks).sum::<u64>() * 1000 / crate::idt::TIMER_HZ
}

/// Wartet ein Programm (normale Prioritaet) auf Rechenzeit?
pub fn normal_waiting() -> bool {
    let _g = LOCK.lock();
    s().tasks.iter().any(|t| t.state == State::Ready && t.running_on.is_none() && t.prio == PRIO_NORMAL)
}

/// Wie wake, sagt aber, ob der Task wirklich wartete (false = noch nicht blockiert oder weg)
pub fn try_wake(id: u32, rax: u64) -> Option<bool> {
    let _g = LOCK.lock();
    let i = idx(s(), id)?;
    let t = &mut s().tasks[i];
    if t.state == State::Dead { return None; }
    if t.state == State::Blocked {
        t.frame.rax = rax;
        t.state = State::Ready;
        return Some(true);
    }
    Some(false)
}

/// Wecken, auch wenn der Task mit Zeitlimit schlaeft (futex)
pub fn wake_any(id: u32, rax: u64) {
    let _g = LOCK.lock();
    if let Some(i) = idx(s(), id) {
        let t = &mut s().tasks[i];
        if t.state == State::Blocked || matches!(t.state, State::Sleeping(_)) {
            t.frame.rax = rax;
            t.state = State::Ready;
        } else if t.state != State::Dead {
            t.wake_pending = true;
        }
    }
}

/// Wie block_current, aber ein schon eingetroffenes Wecken (wake_any) zaehlt
pub fn block_current_futex(f: &mut Frame, state: State) {
    let cpu = cpu_id();
    let _g = LOCK.lock();
    let sc = s();
    if let Some(i) = idx(sc, sc.cur[cpu]) {
        if sc.tasks[i].wake_pending { sc.tasks[i].wake_pending = false; f.rax = 0; return; }
        sc.tasks[i].state = state;
    }
    pick(sc, f, cpu, true, true);
}

/// Wartenden Task fuer die Signal-Zustellung festhalten: bis release_held weckt ihn niemand
pub fn hold(id: u32) -> Option<Frame> {
    let _g = LOCK.lock();
    let i = idx(s(), id)?;
    let t = &mut s().tasks[i];
    if t.running_on.is_some() { return None; }
    if t.state != State::Blocked && !matches!(t.state, State::Sleeping(_)) { return None; }
    t.state = State::Held;
    Some(*t.frame)
}

/// Festgehaltenen Task mit neuem Registerzustand weiterlaufen lassen
pub fn release_held(id: u32, fr: &Frame) {
    let _g = LOCK.lock();
    let Some(i) = idx(s(), id) else { return };
    let t = &mut s().tasks[i];
    if t.state == State::Held {
        *t.frame = *fr;
        t.state = State::Ready;
    }
}

pub fn is_alive(id: u32) -> bool {
    let _g = LOCK.lock();
    idx(s(), id).map_or(false, |i| s().tasks[i].state != State::Dead)
}

/// Adressraum des laufenden (Kernel-)Tasks umstellen, z. B. damit ein
/// Systemdienst auf den Speicher eines Programms zugreifen kann. 0 = zurueck.
pub fn set_current_cr3(cr3: u64) {
    let _g = LOCK.lock();
    let sc = s();
    if let Some(i) = idx(sc, sc.cur[cpu_id()]) { sc.tasks[i].cr3 = cr3; }
    let target = if cr3 == 0 { crate::memory::kernel_pml4() } else { cr3 };
    unsafe { core::arch::asm!("mov cr3, {}", in(reg) target, options(nostack)) };
}

pub fn yield_now() {
    // Im Systemaufruf oder Interrupt (Interrupts aus) darf der Task nicht wechseln: Sein Kernel-Teil
    // liegt auf dem Ausnahme-Stapel dieses Kerns und wuerde dort ueberschrieben.
    let flags: u64;
    unsafe { core::arch::asm!("pushfq", "pop {}", out(reg) flags) };
    if flags & 0x200 == 0 {
        static SEEN: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
        if !SEEN.swap(true, Ordering::Relaxed) { crate::klog::log("Fehler: Taskwechsel in einem Systemaufruf verlangt (abgelehnt)"); }
        core::hint::spin_loop();
        return;
    }
    unsafe { core::arch::asm!("int 0x81") }
}

pub fn sleep_ms(ms: u64) {
    {
        let _g = LOCK.lock();
        let sc = s();
        let cpu = cpu_id();
        if let Some(i) = idx(sc, sc.cur[cpu]) {
            sc.tasks[i].state = State::Sleeping(ticks() + ms * TIMER_HZ / 1000);
        }
    }
    yield_now();
}

pub fn exit() -> ! {
    {
        let _g = LOCK.lock();
        let sc = s();
        if let Some(i) = idx(sc, sc.cur[cpu_id()]) {
            sc.tasks[i].state = State::Dead;
        }
    }
    loop {
        yield_now();
    }
}

unsafe fn wrmsr_fs(v: u64) {
    let v = if v < 1 << 47 { v } else { 0 }; // ungueltige Adresse (z. B. aus clone) wuerde den Kernel anhalten
    core::arch::asm!("wrmsr", in("ecx") 0xC000_0100u32, in("eax") v as u32, in("edx") (v >> 32) as u32, options(nostack));
}

/// GS-Basis der Programme: im Kernel steht sie im Tausch-Register (swapgs)
unsafe fn wrmsr_user_gs(v: u64) {
    let v = if v < 1 << 47 { v } else { 0 };
    core::arch::asm!("wrmsr", in("ecx") 0xC000_0102u32, in("eax") v as u32, in("edx") (v >> 32) as u32, options(nostack));
}

pub fn current_gs_base() -> u64 {
    let _g = LOCK.lock();
    let sc = s();
    idx(sc, sc.cur[cpu_id()]).map_or(0, |i| sc.tasks[i].gs_base)
}

pub fn set_gs_base(v: u64) {
    let _g = LOCK.lock();
    let sc = s();
    if let Some(i) = idx(sc, sc.cur[cpu_id()]) { sc.tasks[i].gs_base = v; }
    unsafe { wrmsr_user_gs(v); }
}

/// FS-Basis des laufenden Tasks setzen (arch_prctl von Linux-Programmen)
pub fn set_fs_base(v: u64) {
    let _g = LOCK.lock();
    let sc = s();
    if let Some(i) = idx(sc, sc.cur[cpu_id()]) { sc.tasks[i].fs_base = v; }
    unsafe { wrmsr_fs(v); }
}

pub fn current_id() -> u32 {
    let _g = LOCK.lock();
    s().cur[cpu_id()]
}

pub fn kill(id: u32) -> bool {
    let _g = LOCK.lock();
    for t in s().tasks.iter_mut() {
        if t.id == id && t.killable && t.state != State::Dead {
            t.state = State::Dead;
            return true;
        }
    }
    false
}

/// Beendete Tasks aufraeumen (Stack freigeben)
pub fn reap() {
    crate::memory::refill_reserve();
    crate::memory::quarantine_sweep();
    crate::memory::vault_fill();
    let mut slots: Vec<usize> = Vec::new();
    let mut procs: Vec<u32> = Vec::new();
    {
        let _g = LOCK.lock();
        let sc = s();
        sc.tasks.retain(|t| {
            let gone = t.state == State::Dead && t.running_on.is_none();
            if gone {
                if let Some(sl) = t.stack_slot { slots.push(sl); }
                if t.cr3 != 0 && t.stack_slot.is_none() { procs.push(t.id); }
            }
            !gone
        });
    }
    for sl in slots {
        crate::memory::stack_free(sl);
    }
    // Speicher beendeter Programme freigeben
    for id in procs { crate::proc::release(id); }
}

pub fn snapshot(out: &mut [TaskInfo]) -> usize {
    let _g = LOCK.lock();
    let mut n = 0;
    for t in s().tasks.iter() {
        if n >= out.len() { break; }
        out[n] = TaskInfo {
            mem_kib: t.stack_slot.map(crate::memory::stack_kib).unwrap_or(0),
            prio: t.prio, id: t.id, name: t.name, state: t.state, cpu_ticks: t.cpu_ticks,
            cpu: t.running_on.unwrap_or(t.last_cpu), running: t.running_on.is_some(),
        };
        n += 1;
    }
    n
}

pub fn last_crash() -> Option<&'static str> {
    if CRASHES.load(Ordering::Relaxed) == 0 { return None; }
    unsafe { Some((*core::ptr::addr_of!(LAST_CRASH)).as_str()) }
}

// ---------------------------------------------------------- aus Interrupts

pub fn on_timer(f: &mut Frame) {
    let pc = percpu();
    pc.ticks += 1;
    let rotate = pc.ticks % SLICE_TICKS == 0;
    let cpu = cpu_id();
    let _g = LOCK.lock();
    let sc = s();
    if !sc.running { return; }
    if let Some(i) = idx(sc, sc.cur[cpu]) {
        sc.tasks[i].cpu_ticks += 1;
        sc.tasks[i].last_run = ticks();
    }
    pick(sc, f, cpu, true, rotate);
}

/// Freiwilliger Wechsel (yield / sleep)
pub fn schedule(f: &mut Frame, save: bool) {
    let cpu = cpu_id();
    let _g = LOCK.lock();
    let sc = s();
    if !sc.running { return; }
    pick(sc, f, cpu, save, true);
}

/// Naechsten Task fuer diesen Kern waehlen und umschalten (Sperre gehalten)
fn pick(sc: &mut Sched, f: &mut Frame, cpu: usize, save: bool, rotate: bool) {
    let now = ticks();
    // Seiten wurden freigegeben (munmap, Stacks): TLB dieses Kerns leeren – bei jedem Tick,
    // auch wenn der Kern beim selben Task bleibt
    {
        let gen = crate::memory::TLB_GEN.load(Ordering::Acquire);
        let pc = percpu();
        if pc.tlb_gen != gen {
            pc.tlb_gen = gen;
            unsafe { core::arch::asm!("mov {0}, cr3", "mov cr3, {0}", out(reg) _, options(nostack)) };
        }
    }
    let c = cpu as u8;
    let mut best = u8::MAX;
    for t in sc.tasks.iter_mut() {
        if let State::Sleeping(w) = t.state {
            if w <= now { t.state = State::Ready; }
        }
        if t.eligible(c) {
            best = best.min(t.eff_prio(now));
        }
    }
    if best == u8::MAX { return; }
    let cur = idx(sc, sc.cur[cpu]);
    if let Some(ci) = cur {
        let t = &sc.tasks[ci];
        if save && !rotate && t.state == State::Ready && t.eff_prio(now) == best { return; }
    }
    let n = sc.tasks.len();
    let start = cur.map(|i| i + 1).unwrap_or(0);
    let mut next = None;
    for k in 0..n {
        let j = (start + k) % n;
        let t = &sc.tasks[j];
        if t.eligible(c) && t.eff_prio(now) == best {
            next = Some(j);
            break;
        }
    }
    let Some(next) = next else { return };
    if Some(next) == cur && save { return; }
    if let Some(ci) = cur {
        if save { *sc.tasks[ci].frame = *f; }
        sc.tasks[ci].running_on = None;
    }
    let t = &mut sc.tasks[next];
    *f = *t.frame;
    t.running_on = Some(c);
    t.last_cpu = c;
    t.last_run = now;
    sc.cur[cpu] = t.id;
    let want = if t.cr3 != 0 { t.cr3 } else { crate::memory::kernel_pml4() };
    if t.cr3 != 0 { unsafe { wrmsr_fs(t.fs_base); wrmsr_user_gs(t.gs_base); } }
    SWITCHES.fetch_add(1, Ordering::Relaxed);
    // Adressraum wechseln; ein CR3-Wechsel leert auch den TLB.
    // Sonst: wurden inzwischen Stacks freigegeben? Dann TLB dieses Kerns leeren.
    let gen = crate::memory::TLB_GEN.load(Ordering::Acquire);
    let pc = percpu();
    let cur_cr3: u64;
    unsafe { core::arch::asm!("mov {}, cr3", out(reg) cur_cr3, options(nostack)) };
    if want != 0 && (cur_cr3 & !0xFFF) != want {
        pc.tlb_gen = gen;
        unsafe { core::arch::asm!("mov cr3, {}", in(reg) want, options(nostack)) };
    } else if pc.tlb_gen != gen {
        pc.tlb_gen = gen;
        unsafe { core::arch::asm!("mov {0}, cr3", "mov cr3, {0}", out(reg) _, options(nostack)) };
    }
}

/// CPU-Fehler: Ist ein normaler Task schuld, wird nur er beendet.
pub fn on_exception(f: &mut Frame) {
    let mut reason = crate::idt::EXCEPTION_NAMES[(f.vector & 31) as usize];
    // Fehler in einem Programm (Ring 3): nur dieses Programm beenden
    if f.cs & 3 == 3 {
        // Linux-Programme: der Befehl `syscall` landet hier als "ungueltiger Befehl"
        if f.vector == 6 && crate::linux::try_syscall(f) { return; }
        // Seite war nur reserviert: jetzt anlegen und weitermachen
        if f.vector == 14 && f.error & 1 == 0 {
            let a = crate::idt::read_cr2();
            let cr3: u64;
            unsafe { core::arch::asm!("mov {}, cr3", out(reg) cr3, options(nostack)) };
            if crate::memory::materialize(cr3 & 0x000F_FFFF_FFFF_F000, a & !0xFFF).is_some() { return; }
        }
        // Zugriff, der inzwischen erlaubt ist (veralteter TLB-Eintrag nach mprotect): einfach nochmal
        if f.vector == 14 && f.error & 1 != 0 {
            let a = crate::idt::read_cr2();
            let cr3: u64;
            unsafe { core::arch::asm!("mov {}, cr3", out(reg) cr3, options(nostack)) };
            if crate::memory::user_access_ok(cr3 & 0x000F_FFFF_FFFF_F000, a, f.error) {
                unsafe { core::arch::asm!("invlpg [{}]", in(reg) a, options(nostack)); }
                return;
            }
        }
        let cpu = cpu_id();
        let id = { let _g = LOCK.lock(); s().cur[cpu] };
        let addr = if f.vector == 14 { crate::idt::read_cr2() } else { f.rip };
        if f.vector == 14 && f.error & 0x10 != 0 { reason = "Ausführungsschutz (Daten sollten als Code laufen)"; }
        crate::klog::log(&alloc::format!("Absturz: Prozess {} RIP {:#x} Adresse {:#x}", id, f.rip, addr));
        crate::proc::crashed(id, reason, addr);
        exit_current(f);
        return;
    }
    if f.vector == 14 {
        match crate::memory::handle_page_fault(crate::idt::read_cr2(), f.error) {
            Ok(()) => return,
            Err(r) => reason = r,
        }
    }
    let cpu = cpu_id();
    let g = LOCK.lock();
    let sc = s();
    let cur = idx(sc, sc.cur[cpu]);
    let killable = sc.running && cur.map_or(false, |i| sc.tasks[i].killable);
    if f.vector == 8 || !killable {
        drop(g);
        crate::idt::fatal(f);
    }
    let i = cur.unwrap();
    let t = &mut sc.tasks[i];
    t.state = State::Dead;
    let mut msg = crate::gfx::StrBuf::<96>::new();
    let _ = core::fmt::Write::write_fmt(
        &mut msg,
        format_args!("Task {} '{}' beendet: {} (Adresse {:#x})", t.id, t.name, reason, crate::idt::read_cr2()),
    );
    unsafe { *addr_of_mut!(LAST_CRASH) = msg; }
    CRASHES.fetch_add(1, Ordering::Relaxed);
    pick(sc, f, cpu, false, true);
}
