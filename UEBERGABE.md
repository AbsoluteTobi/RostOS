# Übergabe an den lokalen Claude (Stand 26.12.2026)

Diese Datei beschreibt, was zuletzt gemacht wurde, wo RostOS steht, was noch fehlt und
**was du als Nächstes tun sollst: RostOS lokal auf dem PC des Besitzers in VirtualBox testen.**
Lies vorher `CLAUDE.md` (Ziele und feste Regeln).

Die bisherige Arbeit lief in einer Cloud-Umgebung ohne Zugriff auf den PC. Getestet wurde dort
nur in QEMU ohne KVM. **In VirtualBox lief RostOS dabei noch nie.**

- Zweig mit allem Neuen: `claude/jolly-rubin-7spc6u` (nicht in `main` gemerged)
- Version im Code: 0.9.45. Im Zweig `updates` liegt weiterhin 0.9.43; er wurde nicht angefasst.

## 1. Dein Auftrag: Test in VirtualBox

### Abbild besorgen

```sh
git clone https://github.com/AbsoluteTobi/RostOS && cd RostOS
git checkout claude/jolly-rubin-7spc6u
./build.sh            # Linux oder WSL; Pakete stehen in README.md, Abschnitt "Bauen"
```

Ergebnis: `build/rostos.img`. Der Besitzer hat außerdem `RostOS-0.9.45-test.zip` aus dem Chat.
Dieses Abbild ist **älter** als der letzte Commit: Speicherrechte, `rechtetest` und das
verbesserte `ROSTOS.TXT` fehlen darin.

### VM anlegen (Windows, PowerShell)

Die Befehle sind ein Vorschlag und **nicht ausprobiert**. Bei Fehlern `VBoxManage --help` ansehen.

```powershell
$vb = "C:\Program Files\Oracle\VirtualBox\VBoxManage.exe"
$d  = "C:\RostOS"      # hier liegt rostos.img
& $vb convertfromraw "$d\rostos.img" "$d\rostos.vdi" --format VDI
& $vb createmedium disk --filename "$d\daten.vdi" --size 8192
& $vb createvm --name RostOS --ostype Other_64 --register
& $vb modifyvm RostOS --memory 4096 --cpus 2 --ioapic on --firmware efi --vram 64
& $vb modifyvm RostOS --nic1 nat --nictype1 82540EM --mouse ps2 --keyboard ps2
& $vb storagectl RostOS --name SATA --add sata --controller IntelAhci --portcount 2
& $vb storageattach RostOS --storagectl SATA --port 0 --type hdd --medium "$d\rostos.vdi"
& $vb storageattach RostOS --storagectl SATA --port 1 --type hdd --medium "$d\daten.vdi"
& $vb startvm RostOS
& $vb controlvm RostOS screenshotpng "$d\bild.png"
```

- `daten.vdi` ist leer und wird von RostFS beim ersten Start automatisch formatiert.
- Danach auch mit `--firmware bios` testen, dann mit 4 Kernen, USB 3 (`--usbxhci on`) und
  Ton (Intel HDA).
- Sind Hyper-V/WSL2 aktiv, kann VirtualBox deutlich langsamer sein.

**Grenzen:** Keine echten Laufwerke in die VM einbinden, die Windows-SSD nie anfassen, andere VMs
des Besitzers in Ruhe lassen.

### Was zu testen ist

1. Startet es bis zum Desktop (UEFI und BIOS)? Reagieren Maus und Tastatur?
2. Terminal: `protokoll`, `log`, `sicherheit` (soll 6 von 6 melden), `hallo`, `plasma`.
3. Netzwerk: IP per DHCP? RostBrowser öffnen, Seite laden, Datei herunterladen.
4. Alle Apps in der Leiste und im Startmenü öffnen und schließen.
5. `bash`, darin: `ofentest teiltest sigtest fdtest signale unixtest shmtest threads memtest
   grosstest` (je Code 0), `nxtest` (Code 139 ist richtig), `kaefigtest`, `rechtetest`.
6. `chaostest 7 60`, danach mehrere gleichzeitig (siehe Abschnitt 3: friert derzeit ein).
7. Firefox aus dem Startmenü einrichten, starten, surfen, Datei herunterladen.
8. Update-Suche in den Einstellungen (nur suchen, der Download von 0.9.43 ist fehlerhaft, s. u.).
9. Neu starten: Sind Dateien auf dem Datenlaufwerk noch da?
10. Wird `ROSTOS.TXT` geschrieben (Terminal: `log schreiben`)?

Ergebnisse mit Screenshots festhalten, auch alles, was nicht geht.

## 2. Was gemacht wurde

| Bereich | Inhalt |
|---|---|
| Firefox | Läuft über die Linux-Schicht (Wayland): Fenster, Menüs, Zwischenablage, HTTPS, Einrichtung im Startmenü |
| Kernel-Speicherschutz | NX, Code nur lesbar, WP, SMEP/SMAP/UMIP |
| Firewall, Netz | Eingehendes gesperrt, Freigabe über `freigabe`; Paket-Parser mit `tools/fuzz` geprüft |
| Käfig | Firefox sieht nur sein Profil und Downloads (`kaefig.c`, `kaefigtest.c`) |
| Updates | Ed25519-Signaturprüfung vorhanden; `tools/updatetest/test.sh` prüft 11 Angriffe |
| Grenzen | Überzogene Speicher-, Datei-, Prozess- und Pipe-Anforderungen halten den Kernel nicht mehr an; Notvorrat an RAM |
| Zufall | ChaCha20 mit Hardware-Startwert |
| Speicherrechte | `mprotect` wirkt wirklich, Programmcode ist nicht beschreibbar, geteilter Speicher wird sofort frei |
| Kaputte Programme | Verstümmelte ELF-Dateien, falsche Signal-Rahmen und TLS-Adressen halten den Rechner nicht an |
| `ROSTOS.TXT` | Schreibt schon nach 1,5 s, liest zur Kontrolle zurück, meldet Fehler sichtbar |

### Testergebnisse (nur QEMU)

- **Letzter Commit** (`2c00856`): Testreihe mit 11 Programmen unter BIOS wie erwartet;
  `rechtetest` unter BIOS vollständig bestanden; unter UEFI startet der Desktop, auch vom
  virtuellen USB-Stick, und `ROSTOS.TXT` wird geschrieben. **`chaostest` unter UEFI: eingefroren.**
- **Mit dem letzten Commit nicht wiederholt:** Firefox, `kaefigtest`, `sicherheit`,
  `chaostest bombe`, `rechtetest` und die Testreihe unter UEFI. Firefox ist wichtig, weil
  Speicherrechte jetzt streng durchgesetzt werden.
- **0.9.45 (Abbild im Chat):** `sicherheit` 6/6 und Testreihe unter UEFI und BIOS bestanden;
  auch als VDI an einem SATA-Controller in QEMU bis zum Desktop mit Netzwerk gestartet.

### Echte Hardware

Der Besitzer hat 0.9.45 auf seinem PC gestartet. `ROSTOS.TXT` auf dem Stick war danach
**unverändert leer**. Wie weit der Start kam und wie lange er lief, ist nicht bekannt.
Es gibt also noch keine Aussage über Netzwerk, Ton oder USB auf dem echten PC.

## 3. Bekannter schwerer Fehler: RostOS friert ein

**Auslöser:** `for s in 7 700 7000; do chaostest $s 60 & done; wait` (UEFI, 2 Kerne).
Uhr und Bild bleiben stehen.

**Ursache:** Beide Kerne drehten sich in `set_alarm` (`kernel/src/linux.rs`) am `ALARM_LOCK`.
Der Task `wecker` hält das Schloss mit eingeschalteten Interrupts und kann dabei unterbrochen
werden. Systemaufrufe warten mit gesperrten Interrupts darauf, also kommt er nie wieder dran.
`PC_LOCK`, `GEN_LOCK` und `NQ_LOCK` haben dasselbe Muster.

**Korrektur (noch nicht im Code, ungetestet):** Diese vier Schlösser nur mit gesperrten
Interrupts halten:

```rust
fn locked<R>(l: &core::sync::atomic::AtomicBool, f: impl FnOnce() -> R) -> R {
    crate::arch::without_interrupts(|| {
        while l.compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed).is_err() { core::hint::spin_loop(); }
        let r = f();
        l.store(false, Ordering::Release);
        r
    })
}
// alarms(), pcache(), gens(), nq(): Rumpf wird zu  locked(&ALARM_LOCK, || f(...))  usw.
```

Dazu in `set_alarm`/`alarm_task` `now + ms` und `now + e.2` durch `saturating_add` ersetzen.
Danach `VERSION` erhöhen und den Chaostest unter UEFI und BIOS wiederholen.

## 4. Was noch gemacht gehört

1. VirtualBox-Test (Abschnitt 1) und die gefundenen Fehler beheben.
2. Einfrieren beheben (Abschnitt 3), danach die offenen Tests aus Abschnitt 2 nachholen.
3. Leeres `ROSTOS.TXT` auf dem echten PC klären. Beim Lesen von `kernel/src/xhci.rs` aufgefallen,
   aber nicht als Ursache bewiesen: Es wird nur der **erste** xHCI-Controller benutzt, und
   Geräte hinter **USB-Hubs** werden nicht unterstützt.
4. Update-Weg: 0.9.43 kann das 31-MB-Paket nicht laden (HTTP-Grenze 16 MB) und enthält
   3 fremde Stammzertifikate. Der Umstieg braucht einmalig eine Neuinstallation per Stick.
5. Update-Schlüssel: Der Besitzer muss entscheiden, ob er einen anlegt (`tools/schluessel.sh`).
   Ohne `update-schluessel.pub` werden Signaturen **nicht** geprüft. Den privaten Schlüssel
   nie einchecken. In den Einstellungen fehlt noch die Anzeige „signiert / nicht signiert“.
6. Firefox: Seine eigene Sandbox ist aus, der Käfig ersetzt sie nur teilweise. Hochladen geht
   nur aus dem Ordner Downloads.
7. `.rapp`-Programme: schwacher Zufall (Aufruf 10) und keine Grenze für die Fensterzahl.
8. README um einen Abschnitt „Sicherheit“ ergänzen.
9. Große Ziele aus `CLAUDE.md`: NVIDIA-Treiber, Proton/Wine, WLAN, mehrere Monitore,
   blockweises RostFS (Formatänderung nur mit Zustimmung des Besitzers).

Den Zweig `updates` nur ändern, wenn der Besitzer es ausdrücklich sagt.
