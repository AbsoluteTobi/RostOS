//! Updater: neue RostOS-Version aus GitHub laden und auf alle RostOS-Laufwerke schreiben.
//!
//! Quelle: https://raw.githubusercontent.com/<repo>/updates/  (Zweig "updates" im Repo)
//!   update.txt          build=…, name=…, size=…, sha256=…, notes=…
//!   rostos-update.bin   Paket "RUPD" mit BIOS-Loader, UEFI-Loader, Kernel und Linux-Paket
//!
//! Sicherheit: Download nur per HTTPS (Zertifikat wird geprueft), danach Groesse,
//! SHA-256-Pruefsumme und Aufbau kontrollieren. Erst dann wird geschrieben; der
//! Bootsektor zuletzt. Ist beim Bauen ein Schluessel hinterlegt (update-schluessel.pub, siehe
//! tools/schluessel.sh), werden nur Updates mit gueltiger Ed25519-Signatur des Besitzers
//! angenommen; wer nur das GitHub-Konto kapert, kann dann nichts unterschieben. Aeltere Versionen
//! werden nie angenommen. Bootsektor: Die Datenpartition (RostFS) wird nie angefasst.

extern crate alloc;

use crate::blk;
use crate::install::{build_fat32, ESP_SECTORS};
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU32, AtomicU8, Ordering};
use sha2::{Digest, Sha256};

/// Oeffentlicher Schluessel des Besitzers (64 Hex-Zeichen), beim Bauen aus update-schluessel.pub
fn owner_key() -> Option<ed25519_dalek::VerifyingKey> {
    ed25519_dalek::VerifyingKey::from_bytes(&hex::<32>(option_env!("ROSTOS_UPDATE_KEY")?)?).ok()
}
/// Nimmt dieses System nur signierte Updates an?
pub fn signed_only() -> bool { option_env!("ROSTOS_UPDATE_KEY").map_or(false, |k| !k.trim().is_empty()) }

/// Text, der signiert wird: update.txt ohne die Zeile `sig=`
fn signed_text(t: &str) -> String {
    let mut o = String::from("RostOS-Update\n");
    for l in t.lines().filter(|l| !l.starts_with("sig=")) { o.push_str(l.trim_end()); o.push('\n'); }
    o
}

/// Signatur der Beschreibung pruefen (sie enthaelt Build-Nummer, Groesse und SHA-256 des Pakets)
fn check_signature(t: &str) -> Result<(), &'static str> {
    if !signed_only() { return Ok(()); }
    let key = owner_key().ok_or("Hinterlegter Update-Schlüssel ist ungültig")?;
    let sig = t.lines().find_map(|l| l.strip_prefix("sig=")).and_then(hex::<64>).ok_or("Update ist nicht signiert – abgelehnt")?;
    key.verify_strict(signed_text(t).as_bytes(), &ed25519_dalek::Signature::from_bytes(&sig))
        .map_err(|_| "Signatur des Updates ist falsch – abgelehnt")
}

/// Build-Nummer dieser Version (JJJJMMTTHHMM, beim Bauen gesetzt)
pub fn build() -> u64 {
    option_env!("ROSTOS_BUILD").and_then(|s| s.parse().ok()).unwrap_or(0)
}

pub const DEFAULT_REPO: &str = "AbsoluteTobi/RostOS";
const CFG: &str = "/system/update.cfg";

pub fn repo() -> String {
    if let Ok(d) = crate::fs::read(CFG) {
        if let Ok(t) = core::str::from_utf8(&d) {
            for l in t.lines() {
                if let Some(v) = l.strip_prefix("repo=") {
                    let v = v.trim();
                    if (v.contains('/') || v.starts_with("http")) && !v.contains(' ') { return v.to_string(); }
                }
            }
        }
    }
    String::from(DEFAULT_REPO)
}

pub fn set_repo(r: &str) -> Result<(), &'static str> {
    if !crate::fs::exists("/system") { let _ = crate::fs::mkdir("/system"); }
    crate::fs::write(CFG, format!("repo={}\n", r.trim()).as_bytes())
}

#[derive(Clone)]
pub struct Info {
    pub build: u64,
    pub name: String,
    pub size: usize,
    pub sha256: [u8; 32],
    pub notes: String,
}

// Zustand: 0 bereit, 1 suche, 2 aktuell, 3 Update da, 4 lade, 5 schreibe, 6 fertig, 7 Fehler
pub const IDLE: u8 = 0;
pub const CHECKING: u8 = 1;
pub const UP_TO_DATE: u8 = 2;
pub const AVAILABLE: u8 = 3;
pub const DOWNLOADING: u8 = 4;
pub const WRITING: u8 = 5;
pub const DONE: u8 = 6;
pub const FAILED: u8 = 7;

static STATE: AtomicU8 = AtomicU8::new(IDLE);
static PROGRESS: AtomicU32 = AtomicU32::new(0);
static mut INFO: Option<Info> = None;
static mut MSG: String = String::new();

pub fn state() -> u8 { STATE.load(Ordering::Relaxed) }
pub fn progress() -> u32 { PROGRESS.load(Ordering::Relaxed) }
pub fn info() -> Option<Info> { crate::arch::without_interrupts(|| unsafe { (*core::ptr::addr_of!(INFO)).clone() }) }
pub fn message() -> String { crate::arch::without_interrupts(|| unsafe { (*core::ptr::addr_of!(MSG)).clone() }) }

fn set(state: u8, msg: &str, p: u32) {
    if state == FAILED { crate::klog::log(&format!("Update: Fehler: {}", msg)); }
    crate::arch::without_interrupts(|| unsafe { *core::ptr::addr_of_mut!(MSG) = String::from(msg) });
    PROGRESS.store(p, Ordering::Relaxed);
    STATE.store(state, Ordering::Relaxed);
}

/// Download-Adresse: "besitzer/repo" auf GitHub, oder eine volle https-Adresse (zum Testen)
fn base_url() -> String {
    let r = repo();
    if r.starts_with("https://") { if r.ends_with('/') { r } else { r + "/" } }
    else { format!("https://raw.githubusercontent.com/{}/updates/", r) }
}

fn hex<const N: usize>(s: &str) -> Option<[u8; N]> {
    let s = s.trim();
    if s.len() != N * 2 || !s.is_ascii() { return None; }
    let mut o = [0u8; N];
    for i in 0..N { o[i] = u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).ok()?; }
    Some(o)
}

fn parse_info(t: &str) -> Option<Info> {
    let (mut build, mut name, mut size, mut sha, mut notes) = (0u64, String::new(), 0usize, None, String::new());
    for l in t.lines() {
        let Some((k, v)) = l.split_once('=') else { continue };
        match k.trim() {
            "build" => build = v.trim().parse().ok()?,
            "name" => name = v.trim().to_string(),
            "size" => size = v.trim().parse().ok()?,
            "sha256" => sha = hex::<32>(v),
            "notes" => notes = v.trim().to_string(),
            _ => {}
        }
    }
    Some(Info { build, name, size, sha256: sha?, notes })
}

/// Nach Updates suchen (im Hintergrund starten)
pub fn start_check() {
    if matches!(state(), CHECKING | DOWNLOADING | WRITING) { return; }
    set(CHECKING, "Suche nach Updates …", 0);
    crate::sched::spawn_ex("update-suche", check_task, true, crate::sched::PRIO_BACKGROUND);
}

fn forget() { crate::arch::without_interrupts(|| unsafe { *core::ptr::addr_of_mut!(INFO) = None }); }

fn check_task() {
    if !crate::net::has_ip() { set(FAILED, "Keine Internetverbindung (keine IP-Adresse)", 0); return; }
    match crate::http::fetch(&(base_url() + "update.txt")) {
        Err(e) => set(FAILED, &format!("GitHub nicht erreichbar: {}", e), 0),
        Ok(r) if r.status == 404 => set(FAILED, "Noch kein Update veröffentlicht (oder Repo nicht öffentlich)", 0),
        Ok(r) if r.status != 200 => set(FAILED, &format!("GitHub antwortet: {}", r.status_line), 0),
        Ok(r) => match core::str::from_utf8(&r.body).ok().and_then(parse_info) {
            None => set(FAILED, "Update-Beschreibung ist unlesbar", 0),
            Some(i) => {
                if let Err(e) = check_signature(core::str::from_utf8(&r.body).unwrap_or("")) { forget(); set(FAILED, e, 0); return; }
                let newer = i.build > build();
                let name = i.name.clone();
                crate::arch::without_interrupts(|| unsafe { *core::ptr::addr_of_mut!(INFO) = Some(i) });
                if newer { set(AVAILABLE, &format!("{} ist verfügbar", name), 0); }
                else { set(UP_TO_DATE, "RostOS ist auf dem neuesten Stand", 0); }
            }
        },
    }
}

// ------------------------------------------------------------------ Laufwerke

/// Ein Laufwerk mit RostOS-Startbereich (USB-Image oder Installation)
pub struct Target { pub disk: usize, pub label: String, esp_lba: u64, paket: Option<(usize, u64, u64)> }

fn read(disk: usize, lba: u64, n: usize) -> Option<Vec<u8>> {
    let mut b = vec![0u8; n * 512];
    blk::with(disk, |d| d.read(lba, &mut b)).and_then(|r| r.ok())?;
    Some(b)
}

fn write(disk: usize, lba: u64, data: &[u8]) -> Result<(), &'static str> {
    blk::with(disk, |d| d.write(lba, data)).unwrap_or(Err("Laufwerk verschwunden"))
}

pub fn targets() -> Vec<Target> {
    let mut v = Vec::new();
    for (i, d) in blk::all().iter().enumerate() {
        let Some(h) = read(i, 0, 8) else { continue };
        if h[510] != 0x55 || h[511] != 0xAA || &h[4088..4092] != b"RKSC" { continue; }
        let mut esp = None;
        let mut paket = None;
        for k in 0..4 {
            let e = &h[446 + k * 16..462 + k * 16];
            let start = u32::from_le_bytes(e[8..12].try_into().unwrap()) as u64;
            let n = u32::from_le_bytes(e[12..16].try_into().unwrap()) as u64;
            match e[4] {
                0xEF => esp = Some(start),
                0xDA => paket = Some((k, start, n)),
                _ => {}
            }
        }
        let Some(esp_lba) = esp else { continue };
        let kind = if h[446 + 16 + 4] == blk::PART_ROSTFS { "Installation" } else { "Startmedium" };
        v.push(Target { disk: i, label: format!("{} {} – {}", d.kind, d.model.trim(), kind), esp_lba, paket });
    }
    v
}

// ------------------------------------------------------------------ Installieren

struct Pkg<'a> { boot: &'a [u8], efi: &'a [u8], kernel: &'a [u8], paket: &'a [u8] }

fn parse_pkg(b: &[u8]) -> Result<Pkg<'_>, &'static str> {
    if b.len() < 128 || &b[0..4] != b"RUPD" { return Err("Update-Datei hat ein falsches Format"); }
    let mut parts: [&[u8]; 4] = [&[]; 4];
    for k in 0..4 {
        let o = 48 + k * 12;
        let tag = &b[o..o + 4];
        let off = u32::from_le_bytes(b[o + 4..o + 8].try_into().unwrap()) as usize;
        let len = u32::from_le_bytes(b[o + 8..o + 12].try_into().unwrap()) as usize;
        let data = b.get(off..off + len).ok_or("Update-Datei ist unvollständig")?;
        let idx = match tag { b"BOOT" => 0, b"EFIL" => 1, b"KERN" => 2, b"PAKT" => 3, _ => return Err("Unbekannter Teil in der Update-Datei") };
        parts[idx] = data;
    }
    let p = Pkg { boot: parts[0], efi: parts[1], kernel: parts[2], paket: parts[3] };
    if p.boot.len() != 4096 || &p.boot[4088..4092] != b"RKSC" { return Err("BIOS-Loader im Update fehlt"); }
    if p.kernel.len() < 64 * 1024 || p.kernel.len() % 512 != 0 { return Err("Kernel im Update fehlt"); }
    if p.kernel.len() / 512 > (crate::install::ESP_START as usize - 8) { return Err("Kernel im Update ist zu groß"); }
    if p.efi.len() < 1024 { return Err("UEFI-Loader im Update fehlt"); }
    Ok(p)
}

fn apply(t: &Target, p: &Pkg, from: u32, to: u32) -> Result<(), &'static str> {
    let span = to - from;
    let head = read(t.disk, 0, 8).ok_or("Bootsektor nicht lesbar")?;
    let sectors = blk::info(t.disk).map_or(0, |i| i.sectors);
    // 1. Kernel fuer den BIOS-Start
    set(WRITING, &format!("Schreibe Kernel auf {} …", t.label), from);
    write(t.disk, 8, p.kernel)?;
    // 2. EFI-Partition neu aufbauen
    set(WRITING, &format!("Schreibe EFI-Partition auf {} …", t.label), from + span / 3);
    let logf = crate::klog::placeholder();
    let esp = if p.paket.is_empty() { build_fat32(&[("BOOTX64 EFI", p.efi), ("ROSTOS  BIN", p.kernel), ("/ROSTOS  TXT", &logf)]) }
        else { build_fat32(&[("BOOTX64 EFI", p.efi), ("ROSTOS  BIN", p.kernel), ("PAKET   BIN", p.paket), ("/ROSTOS  TXT", &logf)]) };
    if esp.len() as u64 > ESP_SECTORS * 512 { return Err("Update passt nicht in die EFI-Partition"); }
    for (i, c) in esp.chunks(256 * 1024).enumerate() {
        write(t.disk, t.esp_lba + (i * 512) as u64, c)?;
    }
    // 3. Paket-Partition (Startmedium, BIOS-Start) – darf wachsen, wenn dahinter Platz ist
    let mut new_head = vec![0u8; 4096];
    new_head[..440].copy_from_slice(&p.boot[..440]);
    new_head[440..512].copy_from_slice(&head[440..512]);
    if let Some((k, start, n)) = t.paket {
        if !p.paket.is_empty() {
            let need = (p.paket.len() as u64).div_ceil(512);
            if need > n && start + need > sectors { return Err("Paket-Partition zu klein"); }
            set(WRITING, &format!("Schreibe Linux-Paket auf {} …", t.label), from + span * 2 / 3);
            let mut pk = p.paket.to_vec();
            pk.resize((need * 512) as usize, 0);
            write(t.disk, start, &pk)?;
            if need > n {
                let e = 446 + k * 16;
                new_head[e + 12..e + 16].copy_from_slice(&(need as u32).to_le_bytes());
            }
        }
    }
    // 4. Bootsektor + Stage 2 zuletzt (mit neuer Kernelgroesse)
    new_head[512..].copy_from_slice(&p.boot[512..]);
    new_head[4092..4096].copy_from_slice(&((p.kernel.len() / 512) as u32).to_le_bytes());
    write(t.disk, 0, &new_head)?;
    blk::with(t.disk, |d| d.flush()).unwrap_or(Ok(()))?;
    Ok(())
}

pub fn start_install() {
    if state() != AVAILABLE && state() != FAILED && state() != UP_TO_DATE { return; }
    set(DOWNLOADING, "Lade Update herunter …", 10);
    crate::sched::spawn_ex("update", install_task, true, crate::sched::PRIO_BACKGROUND);
}

fn install_task() {
    let Some(info) = info() else { set(FAILED, "Erst nach Updates suchen", 0); return };
    // Nie zurueck auf eine aeltere Version: so liessen sich laengst geschlossene Luecken wieder oeffnen
    if info.build < build() { set(FAILED, "Dieses Update ist älter als das laufende System – abgelehnt", 0); return; }
    let mb = info.size / (1024 * 1024);
    set(DOWNLOADING, &format!("Lade {} herunter ({} MB) …", info.name, mb.max(1)), 50);
    let body = match crate::http::fetch(&(base_url() + "rostos-update.bin")) {
        Ok(r) if r.status == 200 => r.body,
        Ok(r) => { set(FAILED, &format!("Download fehlgeschlagen: {}", r.status_line), 0); return; }
        Err(e) => { set(FAILED, &format!("Download fehlgeschlagen: {}", e), 0); return; }
    };
    set(DOWNLOADING, "Prüfe Update …", 400);
    if body.len() != info.size { set(FAILED, "Update unvollständig heruntergeladen", 0); return; }
    let hash: [u8; 32] = Sha256::digest(&body).into();
    if hash != info.sha256 { set(FAILED, "Prüfsumme stimmt nicht – Update verworfen", 0); return; }
    let pkg = match parse_pkg(&body) { Ok(p) => p, Err(e) => { set(FAILED, e, 0); return; } };
    if u64::from_le_bytes(body[8..16].try_into().unwrap()) != info.build { set(FAILED, "Build-Nummer im Paket passt nicht – Update verworfen", 0); return; }
    let ts = targets();
    if ts.is_empty() {
        set(FAILED, "Kein RostOS-Laufwerk gefunden (Stick eingesteckt?)", 0);
        return;
    }
    let n = ts.len() as u32;
    for (i, t) in ts.iter().enumerate() {
        let from = 450 + 520 * i as u32 / n;
        let to = 450 + 520 * (i as u32 + 1) / n;
        if let Err(e) = apply(t, &pkg, from, to) {
            set(FAILED, &format!("{}: {}", t.label, e), 0);
            return;
        }
    }
    crate::klog::log(&format!("Update: {} (Build {}) auf {} Laufwerk(en) geschrieben", info.name, info.build, n));
    set(DONE, &format!("{} installiert auf {} Laufwerk(en) – jetzt neu starten", info.name, n), 1000);
}

/// Nach dem Start einmal im Hintergrund nachsehen (sobald das Netz da ist)
pub fn auto_check_task() {
    for _ in 0..120 {
        if crate::net::has_ip() { break; }
        crate::sched::sleep_ms(1000);
    }
    if !crate::net::has_ip() { return; }
    crate::sched::sleep_ms(3000);
    check_task();
    if state() == AVAILABLE {
        if let Some(i) = info() { crate::desktop::notify(format!("Update verfügbar: {} – Einstellungen → Update", i.name)); }
    } else if state() != UP_TO_DATE {
        set(IDLE, "", 0); // Fehler beim stillen Suchen nicht anzeigen
    }
}
