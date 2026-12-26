# RostOS – Hinweise für Claude Code und andere KI-Agenten

Lies diese Datei zuerst. Sie erklärt, **warum** es RostOS gibt, was **nicht verhandelbar** ist
und wie man daran arbeitet, ohne etwas kaputt zu machen.

**Danach `UEBERGABE.md` lesen:** aktueller Stand, offene Fehler und der nächste Auftrag
(RostOS lokal in VirtualBox testen).

## Worum es geht (Intention)

RostOS ist ein **eigenes Betriebssystem, komplett in Rust, mit eigenem Kernel** –
kein Linux-Kernel darunter, kein Overlay auf Linux, kein DOS.

Das Ziel ist ein **schlanker, schneller Windows-Ersatz** für den PC des Besitzers:

- **3D-Modellierung und Spieleentwicklung**: Maya, Blender, Unreal Engine.
- **Aktuelle Spiele** (z. B. Resident Evil Requiem) – über Proton/Steam.
- **Effizienter als Windows**: wenig RAM, wenig CPU-Last, kein unnötiger Ballast, schneller Start.
- **Futuristischer Desktop**: Mischung aus Milchglas und Futurismus (nicht „XP-Look“),
  Widgets, animierte Wallpaper, die man selbst erstellen kann.
- **Alltag**: richtig surfen (YouTube, Google), Dateien herunterladen, mehrere Monitore
  (mind. 4K, bis 180 Hz), Netzwerk, Sound.
- **RostNodes**: eine eigene, knotenbasierte Programmiersprache im Stil von Unreal Blueprints.

### Der geplante Weg zu Maya, Spielen und NVIDIA

Der eigene Kernel bleibt. Damit trotzdem große Programme laufen, bekommt er eine
**Linux-Kompatibilitätsschicht** (`kernel/src/linux.rs`): Linux-Programme (glibc, dynamisch
gelinkt) laufen unverändert auf dem RostOS-Kernel. Darauf aufbauend:

1. Linux-Programme mit Fenstern: Wayland-Compositor im Kernel (`wayland.rs`), X11 über Xwayland. ✅
2. NVIDIA: offenes NVIDIA-Kernelmodul über eine Übersetzungsschicht, dann Vulkan/OpenGL. ⏳
3. Proton/Wine für Windows-Spiele, Maya/Blender nativ als Linux-Programme. ⏳

## Nicht verhandelbar

- **Eigener Kernel bleibt.** Schlage nicht vor, auf Linux umzusteigen, außer der Besitzer fragt danach.
- **Datenträger mit Daten werden nie automatisch formatiert.** RostFS formatiert nur
  komplett leere Platten von selbst. Der Installer braucht Häkchen + Bestätigung.
  Leere USB-Sticks werden nie automatisch formatiert. Die Windows-SSD darf nie angefasst werden.
- **Keine Tokens/Passwörter im Code oder im OS-Image.** Das Repo ist öffentlich.
- **Updates**: Der Update-Button in RostOS lädt aus dem Zweig `updates`
  (`update.txt` + `rostos-update.bin`). Diesen Zweig nur über `tools/publish.sh` ändern.
- **Sprache**: Oberfläche und Meldungen auf **Deutsch**. Kommentare im Code auf Deutsch
  (ASCII-Umschrift wie `ue`/`ae` ist im Code üblich).

## Zielhardware (der echte PC des Besitzers)

- Mainboard **MSI Z790 Gaming Pro WiFi** (Intel 12.–14. Gen.)
- LAN: **Realtek RTL8125BG (2,5G)** und **RTL8111H (1G)** – Treiber `rtl8168.rs`
- WLAN: **Intel Wi-Fi 6E (AX211/AX210)** – nur erkannt, noch kein Treiber
- Sound: **Realtek ALC897** über Intel HDA – `sound.rs`
- Grafik: **NVIDIA GeForce** (Modell noch unbekannt) – derzeit nur UEFI-GOP-Framebuffer

## Ehrlicher Stand (Version 0.9.43)

Läuft (in QEMU getestet): Mehrkern-Scheduler, Speicherverwaltung mit Seiten bei Bedarf,
RostFS, SATA/NVMe/USB, TCP/IP + TLS, Desktop mit Glas-Design, eigener Mini-Browser,
RostNodes, Linux-Programme (bash, coreutils, curl, Threads, Signale, Sockets),
Wayland-Fenster (weston-terminal …), X11 über Xwayland + twm.

**Probleme, die der Besitzer zu Recht bemängelt:**
- Fast alles ist nur in **QEMU** getestet, kaum auf echter Hardware. Treiber für die
  Zielhardware sind unsicher. → **Nichts als „fertig“ melden, was nicht auf echter Hardware lief.**
- **Surfen** geht mit dem eigenen Mini-Browser nicht richtig. Realistischer Weg: Firefox
  über die Linux-Schicht (Wayland, Software-Rendering).
- **Downloads** sind unzuverlässig.
- **Multi-Monitor** fehlt (braucht einen echten GPU-Treiber, GOP liefert nur einen Bildschirm).
- **RostFS liest Dateien immer komplett** in den Speicher (max. 1 GB). Für große Dateien
  braucht es ein neues, blockweises Format – das ist eine Formatänderung an echten Daten
  und nur mit Zustimmung des Besitzers zu machen.

**Arbeitsweise, die gewünscht ist:** lieber wenige Dinge **richtig fertig** als viele halb.
Tiefe vor Breite.

## Aufbau

| Ordner | Inhalt |
|---|---|
| `uefi/` | UEFI-Loader (Rust → `BOOTX64.EFI`) |
| `boot/` | BIOS-Bootloader, Interrupt-Stubs, AP-Trampolin (Assembly) |
| `kernel/src/` | Kernel, `no_std` + `alloc` |
| `kernel/src/linux.rs` | Linux-Kompatibilitätsschicht (Systemaufrufe, Sockets, epoll, PTY, mmap …) |
| `kernel/src/wayland.rs` | Wayland-Compositor im Kernel |
| `kernel/src/desktop/` | Desktop, Fenster, Apps (Terminal, Dateien, Browser, Einstellungen, RostNodes) |
| `kernel/src/memory.rs` | Paging, Buddy/Slab, Seiten bei Bedarf, geteilter Bibliotheks-Cache |
| `kernel/src/sched.rs` | Scheduler, Ausnahmen/Seitenfehler von Programmen |
| `kernel/src/net.rs` | TCP/IP-Stack (inkl. Server-Sockets, localhost) |
| `apps/` | Beispielprogramme im eigenen Format (.rapp) |
| `linux-apps/` | Testprogramme und Daten für die Linux-Schicht |
| `tools/` | Paket-, Update- und Veröffentlichungs-Skripte |
| `flasher/` | Windows-Flasher (PowerShell) zum Schreiben auf USB-Sticks |

## Bauen, testen, veröffentlichen

```sh
# Bauen (Linux oder WSL): erzeugt build/rostos.img + Update-Paket
ROSTOS_NAME="RostOS 0.9.x" ROSTOS_NOTES="Was ist neu" ./build.sh

# In QEMU starten
./run-uefi.sh     # UEFI (wie der echte PC)
./run.sh          # BIOS
```

- Vor jeder neuen Version `VERSION` in `kernel/src/desktop/prefs.rs` erhöhen.
- `NTRACE` in `kernel/src/linux.rs` (Systemaufruf-Protokoll) vor dem Veröffentlichen auf `false`.
- Veröffentlichen für den Update-Button: `tools/publish.sh` (schreibt nur den Zweig `updates`).
- Im RostOS-Terminal zeigt `log Suchwort` passende Kernel-Meldungen, z. B. `log Absturz`
  (Abstürze werden mit Befehlsadresse protokolliert).
- Testprogramme in RostOS: `threads`, `memtest`, `nxtest`, `aslrtest`, `shmtest`,
  `unixtest`, `srvtest`.
- Das Linux-Paket (`build/paket.bin`) wird in `build.sh` aus Programmen des Build-Rechners
  zusammengestellt (Liste `TOOLS`, Bibliotheken per `ldd`).

## Bevor du etwas änderst

1. README.md (Abschnitt „Fahrplan“ und die Linux-Schicht-Abschnitte) lesen.
2. Kleine, testbare Schritte. Nach jeder Änderung bauen und in QEMU testen (BIOS **und** UEFI).
3. Bei Mehrkern-Code an Wettrennen denken (verlorenes Aufwecken, TLB anderer Kerne,
   Aufträge nach Signal-Abbruch) – genau solche Fehler gab es schon.
4. Ehrlich berichten, was getestet ist und was nicht.
