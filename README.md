# RostOS – eigenes Betriebssystem in Rust

## Worum es geht

RostOS ist ein **eigenes Betriebssystem mit eigenem Kernel, komplett in Rust** – kein
Linux-Kernel darunter, kein Overlay, kein DOS. Ziel ist ein **schlanker, schneller
Windows-Ersatz** zum **3D-Modellieren (Maya, Blender), für die Spieleentwicklung (Unreal)
und zum Spielen** – mit weniger RAM-, CPU- und GPU-Verbrauch als Windows und ohne Ballast.

- **Futuristischer Desktop** (Milchglas + Futurismus), Widgets, eigene animierte Wallpaper
- **Alltag**: Surfen, Downloads, mehrere Monitore (4K, bis 180 Hz), Netzwerk, Sound
- **RostNodes**: knotenbasierte Programmiersprache im Stil von Unreal Blueprints
- **Große Programme** über eine **Linux-Kompatibilitätsschicht** auf dem eigenen Kernel:
  Linux-Programme laufen unverändert (heute schon bash, curl, Wayland- und X11-Programme).
  Weg dorthin: NVIDIA-Treiber über eine Übersetzungsschicht → Vulkan/OpenGL → Maya/Blender
  nativ, Windows-Spiele über Proton.

**Stand:** in Entwicklung, Version 0.9.x. Viel läuft in der VM; auf echter Hardware fehlen
noch Treiber (WLAN, NVIDIA/Multi-Monitor), richtiges Surfen und zuverlässige Downloads.
Hinweise für KI-Agenten und Mitarbeit: siehe [`CLAUDE.md`](CLAUDE.md).

## Aufbau im Detail

Ein eigenes Betriebssystem ohne Linux und ohne DOS:
- **UEFI-Loader** (`uefi/`, Rust -> `BOOTX64.EFI`, ~9 KB): Grafikmodus per GOP (bevorzugt
  1024x768), Kernel `\EFI\BOOT\ROSTOS.BIN` von der EFI-Partition nach 1 MiB laden (ist der Bereich belegt, wird er per Paging dort
  eingeblendet), UEFI-Speicherkarte uebernehmen, ExitBootServices, Sprung in den Kernel.
- **BIOS-Bootloader** (`boot/boot.asm`, Assembly): BIOS-Start, Speicherkarte (E820), Kernel per
  Unreal Mode nach 1 MiB laden, VBE-Grafikmodus 800x600x32 (Ausweichmodi: 1024x768,
  640x480), 64-Bit Long Mode.
- **Interrupt-Stubs** (`boot/isr.asm`): sichern Register + SSE-Zustand, rufen Rust auf.
- **Kernel** (`kernel/src`, komplett Rust, `no_std` + `alloc`):
  - `gdt.rs` – eigene GDT (Kernel + Ring 3) mit einem TSS (3 Interrupt-Stacks) pro CPU-Kern
  - `nodes.rs` + `desktop/nodes.rs` – RostNodes: visuelle Programmiersprache (Graph, Ausfuehrung, Editor)
  - `proc.rs` – Programme (.rapp): ELF-Lader, eigener Adressraum pro Programm,
    Systemaufrufe (`int 0x80`), Programmfenster, Dateidienst
  - `blk.rs` – alle Laufwerke (SATA + NVMe) hinter einer Schnittstelle, MBR-Partitionen
  - `nvme.rs` – NVMe-Treiber (M.2-SSDs)
  - `install.rs` – Installer: schreibt RostOS samt Bootloadern auf eine Platte
  - `nic.rs`, `rtl8168.rs` – Netzwerk-Schnittstelle, Realtek-Treiber
  - `acpi.rs` – ACPI-Tabellen lesen (RSDP/RSDT/XSDT/MADT): alle CPU-Kerne finden
  - `smp.rs` + `boot/ap.asm` – Mehrkern: Local APIC, Timer pro Kern, weitere Kerne
  - `gfx3d.rs` – eigene 3D-Engine: Matrizen, Tiefenpuffer, perspektivisch korrekte
    Texturen, Licht, Nebel, Clipping; Bild wird zeilenweise auf alle Kerne verteilt
  - `games/demo3d.rs` – 3D-Demo (Startmenue → Spiele → 3D-Demo)
    per INIT-SIPI-SIPI starten (Trampolin: 16-Bit -> 64-Bit)
  - `sync.rs` – Spinlocks (mit Besitzer-Kern) und Per-CPU-Daten ueber das GS-Register
  - `idt.rs` – IDT, Exceptions, PIC, Timer 1000 Hz, Tastatur-IRQ, Absturzbildschirm
  - `memory.rs` – Speicherverwaltung:
    - RAM-Erkennung (E820), eigenes 4-stufiges Paging, gesamter RAM 1:1 abgebildet
    - Buddy-Allocator fuer physische Seiten (4 KiB bis 16 MiB, freie Nachbarn
      werden automatisch zusammengefuegt)
    - Slab-Allocator fuer kleine Kernel-Objekte (16 B bis 1 KiB), groessere direkt
      vom Buddy -> kein fester Heap, RAM wird nur belegt, solange er gebraucht wird
    - Task-Stacks mit Demand Paging: 2 MiB virtuell pro Task, echte Seiten erst bei
      Benutzung, Schutzseite erkennt Stack-Ueberlaeufe (nur der Task wird beendet)
  - `sched.rs` – praeemptives Multitasking auf allen CPU-Kernen: Prioritaeten (UI vor
    Hintergrund), Round Robin mit 2-ms-Zeitscheiben, Aging gegen Verhungern, ein Task
    laeuft nie doppelt, Leerlauf-Task pro Kern, TLB-Abgleich nach Stack-Freigaben;
    ein abstuerzender Task wird beendet, das System laeuft weiter
  - `services.rs` – Hintergrund-Tasks (Idle, Primzahlen, Heap-Stresstest)
  - `pci.rs` – PCI-Bus durchsuchen (alle Geraete)
  - `e1000.rs` – Netzwerktreiber fuer Intel-Gigabit-Karten (82540EM/82545EM/82574L)
  - `net.rs` – eigener TCP/IP-Stack: Ethernet, ARP, IPv4, ICMP (Ping), UDP, DHCP, DNS,
    TCP-Client, HTTP/1.0
  - `sound.rs` – Intel-HDA-Treiber (CORB/RIRB, automatische Pfadsuche zu Lautsprecher/
    Kopfhoerer/Line-Out, 48 kHz Stereo) + Mixer mit 8 Stimmen, Startsound, Effekte
  - `xhci.rs` – USB-3-Treiber (xHCI): Uebernahme von BIOS/UEFI, Geraeteerkennung an
    allen Root-Ports (USB 1/2/3), Einstecken im Betrieb, USB-Tastatur und -Maus
    (HID-Boot-Protokoll, Tastenwiederholung, deutsches Layout wie bei PS/2)
  - `ahci.rs` – SATA-Treiber (AHCI): IDENTIFY, Lesen/Schreiben per DMA, Flush, TRIM
  - `fs.rs` – Dateisystem **RostFS**: Copy-on-Write mit A/B-Superblock (Stromausfall-
    sicher), Extents, kleine Dateien direkt im Katalog, LZ4-Kompression, CRC32-
    Pruefsummen, TRIM, Datei-Cache im freien RAM (wird bei Knappheit geleert)
  - `mouse.rs` – PS/2-Maus (IRQ12), `rtc.rs` – Echtzeituhr (Datum/Uhrzeit)
  - `input.rs` – Tastatur mit deutschem Layout (QWERTZ, Umlaute, AltGr)
  - `gfx.rs` – Transparenz, abgerundete Formen, Linien, geglaettete Schrift (Noto Sans Mono)
  - `desktop/` – der Desktop:
    - `mod.rs` – Fensterverwaltung (verschieben, minimieren, schliessen), Dock,
      Startmenue, Widget-Galerie, Benachrichtigungen, obere Leiste
    - `wallpaper.rs` – animierte Wallpaper-Engine: 4 Ebenen, 11 Effekte
      (Farbverlauf, Plasma, Polarlicht, Sterne, Neon-Gitter, Retro-Sonne, Netzwerk,
      Wellen, Datenregen, Pulsringe, Hexagone), 6 eingebaute Wallpapers
    - `widgets.rs` – Neon-Uhr, Kalender, Systemstatus, Notiz
    - `apps.rs` – Terminal, Wallpaper-Studio, Aufgaben (mit RAM pro Task), Speicher
      (RAM-Aufteilung, Fragmentierung, Slab-Caches, Stresstest, Stack-Test),
      Einstellungen, Info
    - `ui.rs` – Glas-Look, Icons, Buttons, Regler, Mauszeiger
  - `gfx.rs` – Double Buffering, Rechtecke, Kreise, Farbverlaeufe, Bitmap-Schrift
  - `input.rs` – PS/2-Tastatur direkt am Controller
  - `arch.rs` – Ports, Zeitmessung (TSC, kalibriert mit dem PIT), 60-FPS-Takt, Zufall, Neustart
  - `mem.rs` – memcpy/memset fuer den Compiler
  - `games/` – Snake, Pong, Breakout
  - Kernel Panic Screen bei Fehlern

## Bauen (Linux oder WSL unter Windows)

Benoetigt: Rust (stable reicht), `nasm`, `binutils`, `gnu-efi`, `mtools`, `dosfstools`,
`fdisk`, zum Testen `qemu-system-x86` und `ovmf`.

```bash
sudo apt install nasm binutils gnu-efi mtools dosfstools fdisk qemu-system-x86 ovmf \
  zstd unzip bzip2 mawk ca-certificates fonts-liberation fonts-dejavu-core
./build.sh       # erzeugt build/rostos.img (startet per BIOS UND UEFI)
./run.sh         # QEMU mit klassischem BIOS
./run-uefi.sh    # QEMU mit UEFI-Firmware
```

`build/rostos.img` ist ein Hybrid-Image: Im MBR steckt der BIOS-Bootcode, ab 8 MiB liegt
eine EFI-Systempartition (FAT32) mit `\EFI\BOOT\BOOTX64.EFI`.

Fertiges Image liegt schon unter `build/rostos.img`. `run.sh` startet QEMU mit 256 MiB RAM
und lokaler Uhrzeit.

## Bedienung

**Sicherheit (0.9.10):**
- **Ausführungsschutz (NX):** Stapel, Heap und Daten von Linux-Programmen sind nicht ausführbar;
  nur Code-Abschnitte und Speicher mit `PROT_EXEC`. `mprotect` setzt/entzieht das Recht.
  Test: `nxtest` (Stapel-Code wird gestoppt).
- **PIN-Sperre:** PBKDF2-HMAC-SHA256 mit zufälligem Salz und 60 000 Durchläufen statt eines
  schnellen Prüfwerts; alte PINs werden beim nächsten Entsperren umgestellt. Ab dem 3. Fehlversuch
  Wartezeit (5 s, 10 s, 20 s … bis 5 Minuten).
- **/system geschützt:** Linux-Programme können Einstellungen, PIN-Prüfwert, Update-Quelle und
  Zertifikate weder lesen noch ändern.
- **ASLR (0.9.11):** Programm, Programmlader, Bibliotheken, Heap und Stapel liegen bei jedem Start
  an zufälligen Adressen (Test: `aslrtest` zweimal starten). Dazu 64 GiB Adressraum pro Programm
  statt 1 GiB (Speicher wird erst bei Bedarf belegt) – wichtig für große Programme und Spiele.
- Abstürze von Linux-Programmen melden sich bei der Shell als `Segmentation fault`.
- `/system` ist auch für eigene `.rapp`-Programme gesperrt (0.9.12).
- **Speicherschutz (0.9.15):** Ein Programm kann den Kernel nicht mehr durch riesige Speicheranfragen
  (`mmap`, `brk`) oder Dateien weit hinter dem Ende (`lseek`, `ftruncate`) aushungern: 32 MiB bleiben
  immer für das System frei, Dateien sind auf 1 GiB begrenzt, Fehler kommen sauber als
  `ENOMEM`/`EFBIG` zurück statt eines Absturzes. `ftruncate` ist neu.
- Noch offen: Benutzerkonten und Dateirechte, verschlüsselte Festplatte, signierte Updates.

**Maximieren (0.9.16):** Terminal, RostBrowser und RostNodes lassen sich maximieren – über den
neuen Knopf in der Titelleiste oder per Doppelklick auf die Titelleiste (nochmal = zurück).
Schnelle Doppelklicks gehen nicht mehr verloren, auch wenn ein Bild länger zum Zeichnen braucht.

**Startmenü-Suche und Animationen (0.9.14):** Im geöffneten Startmenü einfach tippen – die Liste
wird gefiltert, Enter startet den ersten Treffer. Fenster wachsen beim Öffnen sanft auf und
schrumpfen beim Schließen.

**System-Monitor (0.9.13):** Die App „Aufgaben“ zeigt Kacheln für Prozessor, Arbeitsspeicher und
Programme, darunter alle laufenden Programme (Linux und RostOS) mit Threads, CPU-Anteil und RAM
und einem „Beenden“-Knopf, darunter die System-Tasks des Kernels.

**Sound (0.9.12):** Onboard-Sound (Intel/AMD) hat Vorrang vor dem HDMI-Ton der Grafikkarte
(vorher konnte bei NVIDIA-Karten der falsche Controller gewählt werden). Alle angeschlossenen
Ausgänge spielen gleichzeitig (Rückseite Line-Out + Front-Kopfhörer, z. B. Realtek ALC897).
Neuere Intel-Chipsätze mit aktivem DSP (Klasse 04/01) werden ebenfalls erkannt.
WLAN-Karten werden beim Start erkannt und angezeigt (Treiber folgt).

**Netzwerk (0.9.9):** Treiber für Realtek **RTL8125** (2,5 Gbit/s, z. B. MSI Z790 Gaming Pro WiFi),
Killer E3000 und RTL8126. Mainboards mit zwei Netzwerkchips (2,5G + 1G) werden beide erkannt;
RostOS nimmt automatisch den, an dem das Kabel steckt, und wechselt beim Umstecken. Beim
RTL8111/8168 wird außerdem die Empfangssperre (RXDV-Gate) gelöst, die manche BIOS aktiv lassen.

**Neues Design (0.9.8):** Milchglas-Fenster und -Leisten (der Hintergrund scheint verschwommen
durch), weiche Schatten, kantengeglättete Rundungen, Schrift Inter statt Monospace (das Terminal
bleibt Monospace), farbige App-Symbole mit Verlauf, schwebendes Dock mit wachsenden Symbolen,
schlanke Titelleisten und eine Akzent-Leuchtkante am aktiven Fenster.

- **Dock** unten: R-Logo = Startmenue, dann Terminal, Wallpaper-Studio, Aufgaben,
  Einstellungen, ganz rechts **Widgets hinzufuegen**.
- **Fenster**: an der Titelleiste ziehen, Knoepfe rechts = minimieren / schliessen.
- **Widgets**: ziehen zum Verschieben, beim Ueberfahren erscheint das X zum Entfernen.
  Notiz anklicken und lostippen.
- **Eigene Wallpapers**: Wallpaper-Studio oeffnen, pro Ebene Effekt, zwei Farben,
  Tempo und Dichte waehlen (Vorschau live auf dem Desktop), Namen eingeben, Speichern.
  Danach in den Einstellungen auswaehlbar. (Noch ohne Dateisystem: bleibt bis zum
  Neustart erhalten, dauerhaft speichern kommt mit Phase 3.)
- **Terminal**: `hilfe` zeigt alle Befehle (info, speicher, tasks, zeit, farbe, wallpaper ...).
  Dateien: `ls`, `cd`, `cat`, `schreib DATEI TEXT`, `mkdir`, `rm`, `df`. Hardware: `pci`,
  `laufwerk`, `usb`, `disktest` (Tempo + Kompression). Netzwerk: `netz`, `ping ZIEL`,
  `dns NAME`, `http URL`, `laden URL [DATEI]`. Sound: `sound`, `ton HZ MS`, `lautstaerke 0-10`.
- **Lautstaerke + Soundeffekte** in den Einstellungen; Spiele haben Soundeffekte.
- **Spiele** (Startmenue) laufen im Vollbild: Snake (Pfeile/WASD), Pong (W/S),
  Breakout (Pfeile, Leertaste). Esc = zurueck zum Desktop.

### Dauerhaft speichern

Der Desktop prueft alle 2 Sekunden, ob sich etwas geaendert hat, und schreibt
dann `/system/desktop.cfg` (Klartext, ansehen mit `cat /system/desktop.cfg`).
Gespeichert werden Akzentfarbe, Animation, Lautstaerke, Soundeffekte, das
aktive Wallpaper, eigene Wallpapers aus dem Studio sowie Position und Text aller
Widgets. Vor einem Neustart wird sofort gespeichert. Wer die Datei loescht,
bekommt beim naechsten Start wieder die Grundeinstellungen.
Widgets ruecken mit, wenn die Aufloesung wechselt (z. B. BIOS 800x600 → UEFI 1024x768).

### Dateimanager

Im Dock (Ordner-Symbol) oder im Startmenue. Doppelklick oder Enter oeffnet,
Backspace geht einen Ordner hoch. Neuer Ordner, neue Datei, umbenennen, loeschen
(mit Rueckfrage; volle Ordner werden nicht geloescht). Textdateien bis 32 KiB
lassen sich direkt bearbeiten und speichern, andere Dateien zeigt er als Hex an.
Im Terminal gibt es dafuer zusaetzlich `mv ALT NEU`.

### 3D-Demo

Pfeile/WASD drehen die Kamera, +/- zoomt, Leertaste pausiert, Esc beendet.
`K` schaltet zwischen einem Kern und allen Kernen um, `H` zwischen voller und
halber Aufloesung. Oben links stehen die Millisekunden pro Bild.

Messung in QEMU (ohne Hardware-Beschleunigung, 4 virtuelle Kerne auf 2 echten):
800x600 mit 1 Kern 232 ms, mit 4 Kernen 131 ms pro Bild. Auf echter Hardware
ist alles um ein Vielfaches schneller.

### Systemprotokoll ROSTOS.TXT (neu in 0.9)

RostOS schreibt sein Protokoll (Startmeldungen, Netzwerk/DHCP Schritt für Schritt, Updates,
Abstürze, Netzwerkkarte, PCI-Geräte) alle 20 Sekunden als `ROSTOS.TXT` in die EFI-Partition
des Sticks bzw. der installierten Platte. Am PC (Windows) oder Handy einfach öffnen.
Sofort schreiben: Einstellungen → Netzwerk → „Protokoll auf den Stick“ oder im Terminal
`log schreiben`; anzeigen: `log`. Die Datei ist ein fester 1-MiB-Platzhalter, RostOS
überschreibt nur ihren Inhalt.

### Update-Button (neu in 0.9)

Einstellungen → **Update**: „Nach Updates suchen“, dann „Jetzt aktualisieren“, danach neu starten.
RostOS sieht nach jedem Start auch selbst nach und meldet neue Versionen.

- Quelle: Zweig `updates` im öffentlichen Repo `AbsoluteTobi/RostOS` (`update.txt` +
  `rostos-update.bin`, geladen über raw.githubusercontent.com; der Zweig enthält immer nur
  die neueste Version).
  Andere Quelle: `/system/update.cfg` mit `repo=besitzer/repo` (oder volle https-Adresse).
- Download per HTTPS mit Zertifikatsprüfung, danach Größe + SHA-256 prüfen, erst dann schreiben.
- Aktualisiert alle RostOS-Laufwerke: USB-Stick (Startmedium) und installierte SATA/NVMe-Platte.
  Geschrieben wird der Startbereich (BIOS-Loader, Kernel, EFI-Partition, Linux-Paket), der
  Bootsektor zuletzt. Die Datenpartition (RostFS) bleibt unberührt.
- Release bauen: `ROSTOS_NAME="RostOS 0.9" ROSTOS_NOTES="…" ./build.sh`, dann
  `build/update.txt` und `build/rostos-update.bin` in den Zweig `updates` legen.

### USB-Speicher (neu in 0.9)

USB-Sticks und USB-Festplatten (Bulk-Only-Transport, SCSI) über xHCI: lesen und schreiben,
erscheinen unter Einstellungen → Laufwerke. Leere USB-Laufwerke werden nie automatisch formatiert.

### Signale (neu in 0.9)

Linux-Programme können Signal-Handler setzen (`sigaction`), `kill`/`raise` stellen sie zu
(auch wenn das Programm gerade wartet). **Strg+C** im Terminal unterbricht das laufende
Programm (die Bash bleibt offen). Test: `signale`.

### Mausrad (neu in 0.8)

PS/2-Mäuse mit Rad (IntelliMouse-Erkennung beim Start, steht im Startprotokoll) und
USB-Mäuse. Scrollt das Fenster unter dem Mauszeiger: Browser, Dateimanager und Dateiansicht,
Terminal (Verlauf nach oben), RostNodes (Fläche verschieben bzw. Node-Liste).
Einstellungen → Maus & Tastatur zeigt, wie viele Rad-Bewegungen erkannt wurden.

### Einstellungen (neu in 0.8)

Dock → Zahnrad. Elf Bereiche: Darstellung (Akzentfarbe, Wallpaper, Fenster-Deckkraft),
Desktop & Dock (Dockgröße, automatisch ausblenden, Uhr mit Sekunden/Datum), Bildschirm
(Skalierung, **Nachtlicht** an/aus/automatisch 20–7 Uhr mit Stärke), Maus & Tastatur
(Mausgeschwindigkeit, Tastenkürzel), Ton, Netzwerk, Laufwerke, **Sperre & Energie**
(Bildschirmschoner nach 1–60 Minuten, PIN-Sperre, Strg+Alt+L sperrt), Datum & Uhrzeit
(Zeitverschiebung), Linux-Schicht (Paket, Programme in /bin) und Über RostOS (Lizenzen).
Alles wird automatisch in `/system/desktop.cfg` gespeichert (die PIN nur als Prüfwert).

### Linux-Schicht (Linux-Programme auf dem RostOS-Kernel)

RostOS führt unveränderte Linux-Programme (x86-64) aus – ohne Linux-Kernel. Der
RostOS-Kernel beantwortet ihre Systemaufrufe so, wie Linux es tun würde (ähnlich WSL 1).

- Im Terminal einfach den Namen tippen: `linux-hallo`, `bash`, `willkommen` …
- `bash` startet eine echte GNU Bash; darin laufen `ls`, `cat`, `grep`, `wc`, `find`,
  `du`, `df`, Pipes (`ls /bin | wc -l`), Skripte und Befehlsersetzung `$( … )`.
- **Esc** im Terminal beendet das laufende Programm samt Kindprozessen.
- Mitgeliefert im **Paket** (`PAKET.BIN` auf der EFI-Partition bzw. Partition vom Typ 0xDA
  für den BIOS-Start): glibc (LGPL), GNU Bash und Coreutils (GPL), aus Ubuntu 24.04 übernommen.
  Beim Start landen sie in `/bin` und `/lib`.
- Funktioniert: statische und dynamisch gelinkte PIE-Programme (ld-linux + glibc),
  Dateien lesen/schreiben (RostFS), Ordner, `fork`, `execve`, `wait4`, Pipes, `dup2`,
  Zeit, Zufall, Speicher (`brk`, `mmap`).
- **Neu in 0.8:** echte Threads (pthread: `clone` mit gemeinsamem Speicher, `futex` mit
  Zeitlimit, `pthread_join`) – Test: `threads` zählt mit 4 Threads Primzahlen auf allen Kernen.
  Dazu `statx`, `*at`-Aufrufe relativ zu Ordnern, `statfs`, virtuelle Dateien (`/proc/cpuinfo`,
  `/proc/meminfo`, `/proc/mounts`, `/etc/os-release` …) und viele weitere Werkzeuge:
  `tar`, `gzip`, `sed`, `awk`, `sort`, `xargs`, `sha256sum`, `factor` …
- **Neu in 0.9.5: Internet für Linux-Programme.** TCP- und UDP-Sockets laufen über den
  RostOS-Netzwerkstapel (`socket`, `connect`, `send`/`recv`, `sendmmsg`, `poll`, `select`,
  nicht blockierend). Namen werden über `/etc/resolv.conf` aufgelöst (DNS-Server kommt vom
  DHCP). Dabei sind `curl` und `wget`, HTTPS geht über OpenSSL mit den Zertifikaten aus
  `/etc/ssl/certs`. Beispiel: `curl https://example.com` oder `wget -O datei.zip <Adresse>`.
  Größere Empfangsringe in den Netzwerktreibern (Intel und Realtek): Downloads in QEMU
  etwa 7 MB/s statt 160 KB/s.
- **Neu in 0.9.6:** gerechtere Verteilung der Rechenzeit. Ist der Rechner zu langsam für die
  Bildrate (z. B. nur ein Kern), bekommen rechnende Programme trotzdem mindestens ein Drittel
  der Zeit. Mit einem Kern startet `ls` jetzt in 0,9 s statt 6,4 s, `curl` in 3 s statt 13 s.
- **Neu in 0.9.7:** Farben im Terminal (ANSI/256 Farben): `ls` zeigt Ordner blau, `grep`
  markiert Treffer, die Eingabeaufforderung ist farbig. Fortschrittsbalken (`\r`) werden
  richtig überschrieben. `/bin/sh` (dash) für Shell-Skripte, `time` zeigt echte Rechenzeit
  (`getrusage`, `times`, auch für Threads).
- **Neu in 0.9.19: Unix-Sockets** – lokale Verbindungen zwischen Programmen (`socketpair`, `bind`,
  `listen`, `accept`, `connect`, auch abstrakte Namen), `poll` darauf und Weitergeben von Dateien
  (`SCM_RIGHTS`) – die Grundlage für Wayland, D-Bus und Co. Test: `unixtest`.
  Dabei behoben: `poll` auf Pipes mit Zeitlimit wartete ewig, wenn kein Netzwerk-Socket offen war.
- **Neu in 0.9.20: geteilter Speicher** – `memfd_create`, `ftruncate`/`fallocate`, `mmap(MAP_SHARED)`
  blendet dieselben physischen Seiten in mehrere Programme ein (bleibt auch nach `fork` geteilt).
  Zusammen mit den Unix-Sockets können Programme so Bildpuffer austauschen wie unter Wayland.
  Test: `shmtest`.
- **Neu in 0.9.21: Wayland-Fenstermanager.** Linux-Programme mit Fenstern verbinden sich über
  `/run/wayland-0` (`WAYLAND_DISPLAY=wayland-0`, `XDG_RUNTIME_DIR=/run`). Unterstützt:
  `wl_compositor`, `wl_shm` (ARGB/XRGB8888 im geteilten Speicher), `xdg_wm_base`/`xdg_toplevel`
  (Titel, Schließen, Maximieren per configure), `wl_seat` mit Zeiger (Bewegen, Klicken, Rad) und
  einfacher Tastatur, `wl_output`, Bildtakt über `frame`-Callbacks. Die Fenster sind normale
  RostOS-Fenster (Milchglas-Rahmen, verschieben, schließen). Test: `weston-simple-shm`.
- **Neu in 0.9.22/0.9.23: echtes Terminal-Fenster.** `weston-terminal` läuft mit Bash.
  Dafür neu: Pseudo-Terminals (`/dev/ptmx`, `/dev/pts/N`), `epoll`, `timerfd`, `eventfd`,
  deutsche XKB-Tastaturbelegung (per memfd), Schriften + fontconfig, `wl_subcompositor`,
  `wl_data_device_manager`, `zxdg_decoration_manager_v1`, `set_window_geometry` (Schattenrand
  wird abgeschnitten). 0.9.23 behebt außerdem ein verlorenes Aufwecken auf Mehrkern-PCs,
  durch das Linux-Programme selten für immer hängen blieben.
- **Neu in 0.9.24: Server-Sockets.** `bind`/`listen`/`accept`/`accept4` für TCP, auch mit
  `poll`/`epoll`. Programme können Verbindungen annehmen (z. B. `nc -l -p 9000`, Test: `srvtest`).
  Außerdem meldet `poll` die Tastatur nur noch als lesbar, wenn wirklich Eingabe wartet, und
  AltGr-Zeichen (`| { } [ ] \ @ ~ €`) kommen in Linux-Fenstern an.
- **Neu in 0.9.25:** TCP über `127.0.0.1`/`localhost` (Dienste auf demselben Rechner),
  halbseitiges Schließen (`shutdown`), `alarm`/`setitimer`. Wichtige Korrektur: Was ein
  Programm in eine Datei schreibt, wird beim Beenden jetzt immer gespeichert – vorher ging es
  verloren, wenn das Programm die Datei nicht selbst schloss.
- **Neu in 0.9.26:** Die eigene Titelleiste von Linux-Programmen funktioniert (Ziehen,
  Maximieren/Wiederherstellen, Minimieren). Laufende Programmfenster bekommen ein Symbol hinten
  im Dock – damit lassen sich minimierte Programme wieder hervorholen.
- **Neu in 0.9.27:** Strg+D (Eingabeende) im Terminal; Strg+C und Strg+Buchstabe in
  Linux-Fenstern; echte Prozessgruppen (`setpgid`, `getpgid`, `setsid`) – Strg+C bricht damit
  ganze Pipelines im Wayland-Terminal ab.
- **Neu in 0.9.28:** Fenstergröße per Ziehen am rechten/unteren Rand oder an der Ecke ändern
  (Terminal, Browser, RostNodes, Linux-Fenster).
- **Neu in 0.9.29:** weitere Wayland-Programme im Paket: `weston-image` (Bildbetrachter,
  PNG/JPEG), `weston-editor` (Textfelder), `weston-flower`, `weston-smoke`, `weston-clickdot`.
  Dafür neu: `zwp_text_input_manager_v1` (Platzhalter).
- **Neu in 0.9.30: Speicher bei Bedarf.** `mmap` reserviert nur noch; echte Seiten werden
  erst beim ersten Zugriff angelegt (Seitenfehler oder Kernel-Zugriff). Linux-Programme
  reservieren oft viel mehr als sie brauchen (Thread-Stacks, malloc-Arenen, Platzhalter beim
  Laden von Bibliotheken). Beispiel `weston-editor` in QEMU mit 512 MB: RAM 79 % → 18 %.
- **Neu in 0.9.31: geteilte Bibliotheken.** Schreibgeschützte Einblendungen von Dateien unter
  `/lib`, `/usr/lib` und `/usr/share/fonts` kommen aus einem gemeinsamen Seiten-Cache – alle
  Programme nutzen dieselben Seiten. Will ein Programm hineinschreiben (`mprotect`), bekommt es
  vorher eine eigene Kopie. Ändert sich eine solche Datei, wird ihr Cache verworfen.
- **Neu in 0.9.32: `munmap` gibt Speicher frei.** Vorher wuchsen Programme, die große Blöcke
  wiederholt anfordern und freigeben, bis zum Ende. Freigegebene Seiten warten kurz, bis alle
  Kerne ihren TLB geleert haben (jeder Kern prüft das jetzt bei jedem Timer-Tick). Test: `memtest`.
- **Neu in 0.9.33:** Startmenü-Bereich „LINUX“ (Linux-Terminal, Wayland-Demo) – ohne Umweg
  über das RostOS-Terminal. Der Dateimanager öffnet PNG/JPEG-Bilder mit dem Bildbetrachter.
- **Neu in 0.9.34: X11-Programme (Xwayland).** `x11` startet Xwayland als ein Fenster
  (ein X-Bildschirm, 1024×700, Größe über `X11_GROESSE`) und darin ein Programm, ohne Angabe
  ein xterm: `x11`, `x11 xclock`, `x11 xeyes`. Ab 0.9.35 mit dem Fenstermanager `twm`
  (X-Fenster verschieben, neue Fenster automatisch platziert; Protokolle in `/tmp/xwayland.log`).
  0.9.36: Locale-Daten für Xlib/glibc (richtige Fenstertitel, keine Locale-Warnungen); `x11`
  erkennt einen abgestürzten Xwayland-Start und versucht es bis zu dreimal.
- **0.9.37: wichtige Korrektur.** Wurde ein wartender Aufruf (`epoll_wait`, `poll`, `recv` …)
  durch ein Signal abgebrochen, lief der zugehörige Auftrag im Hintergrund weiter und schrieb
  später in längst anders genutzten Speicher. Das ließ z. B. Xwayland zufällig abstürzen.
  Jetzt werden solche Aufträge verworfen. Außerdem: `log SUCHWORT` im Terminal filtert das
  Kernel-Protokoll; Abstürze werden mit Befehlsadresse protokolliert. Startmenü: „X11-Terminal (xterm)“. `DISPLAY=:1`
  ist voreingestellt. Dafür neu: `link`/`linkat` (als Kopie), `setres*id`/`setgroups`,
  `/etc/shells`, `/tmp` wird beim Start geleert.
- **Neu in 0.9.38:** Wayland-Fenster mit Alphakanal (ARGB) werden echt mit dem
  Fensterhintergrund gemischt statt auf eine feste Farbe.
- **0.9.39:** Auch der Heap (`brk`) wird nur noch bei Bedarf belegt.
- **0.9.41:** Mit `munmap` freigegebene Adressbereiche werden (nach 50 ms Wartezeit für die
  TLBs aller Kerne) für neue `mmap` wiederverwendet – lange laufende Programme gehen nicht
  mehr der Adressraum aus.
- **0.9.42:** `stat`/`access` sehen auch die virtuellen Dateien (`/etc/passwd`, `/etc/shells`,
  `/proc/cpuinfo` …).
- **Neu in 0.9.44: Firefox.** Startmenü → LINUX → **Firefox**. Beim ersten Start lädt RostOS
  Firefox ESR und seine Bibliotheken von conda-forge (rund 160 MB), prüft jede Datei gegen eine
  SHA-256-Summe aus dem Image und richtet alles in `/usr/lib/firefox` ein (rund 410 MB).
  Nötig: Internet per Kabel, 900 MB frei auf der RostFS-Platte, 4 GB RAM oder mehr. Ohne Platte
  (nur USB-Stick) geht es ab 8 GB RAM im Arbeitsspeicher – nach dem Ausschalten ist es weg.
  Bricht das Laden ab, einfach noch einmal starten. Profil: `/home/.firefox`, Downloads:
  `/home/Downloads`. Paketliste neu erzeugen: `tools/firefox-liste.py`.
  Grenzen: Software-Darstellung (kein Grafiktreiber), kein Ton, Oberfläche englisch,
  **Firefox-Sandbox aus** (RostOS hat noch keinen seccomp-Filter) – Firefox weist selbst darauf hin.
  Dafür neu im Fenstermanager: Unterflächen, Menüs (`xdg_popup`), Zwischenablage zwischen
  Wayland-Programmen, rechte/mittlere Maustaste, nur geänderte Bereiche werden neu gezeichnet.
- **0.9.44:** Das RAM-Dateisystem darf bis zur Hälfte des freien Speichers wachsen und belegt nur,
  was wirklich gespeichert ist (vorher starr 32–256 MiB). Neu: Dateisperren (`fcntl`, `flock`),
  `waitid`, `/dev/urandom`, `/dev/zero`.
- **0.9.44, Korrekturen:** `rename` ersetzt eine vorhandene Datei in einem Schritt (so speichern
  die meisten Programme) und beachtet Ordner-Handles (`mv datei ordner/` legte Dateien im
  falschen Ordner ab); `statfs` konnte das System abstürzen lassen; die Zusatzkerne liefen mit
  abgeschaltetem CPU-Cache; `awk` startete nicht. Test: `ofentest`.
- Noch nicht: IPv6, GPU-Beschleunigung,
  Programme an fester niedriger Adresse (kein PIE).
- Ohne freie Festplatte legt RostOS ein **RAM-Dateisystem** an (alles läuft, ist aber nach
  dem Ausschalten weg). Platten mit fremden Daten (Windows) werden nie angefasst.

### Bildschirm: 4K und Skalierung

- RostOS fragt den Bildschirm nach seiner nativen Auflösung (EDID) und nimmt sie, bis 3840×2400.
- Ab 4K automatisch 200 % (alles doppelt so groß, gestochen scharf). Einstellbar unter
  Einstellungen → Bildschirm (100 % / 200 % / Automatisch, wirkt nach Neustart).
- Es werden nur geänderte Bildbereiche zur Grafikkarte übertragen; im Leerlauf sinkt die
  Bildrate (Energiesparen, abschaltbar).
- Bildwiederholrate (z. B. 180 Hz) und mehrere Bildschirme brauchen einen echten
  Grafiktreiber – geplant über NVIDIAs offenen Kernel-Treiber und eine Übersetzungsschicht.

### RostNodes (visuell programmieren)

Programme aus Nodes zusammenstecken, aehnlich wie Blueprints in Unreal. Start ueber das
Dock (Icon mit zwei verbundenen Kaesten) oder das Startmenue. Beim ersten Oeffnen ist die
**Ball-Demo** geladen: auf **Starten** druecken.

- **Weisse Pins** (Dreiecke) = Ablauf: legt fest, was nacheinander passiert.
- **Farbige Pins** = Daten: Blau Zahl, Rosa Text, Rot Wahr/Falsch, Gelb Farbe, Lila beliebig.
- Pin auf Pin ziehen = verbinden. Verbundenen Daten-Eingang anfassen = Leitung loesen/umstecken.
- **+ Node** oder **Doppelklick** auf freie Flaeche: Liste mit Suche (tippen, Enter nimmt den ersten).
- Wert in einem Kaestchen anklicken und tippen (Zahlen, Text, Farben als `#RRGGBB`).
- Freie Flaeche ziehen = verschieben, Entf = markierten Node loeschen, F5 = neu starten.
- Rechts: **Vorschau** (480x300, Klicks und Tasten gehen ans Programm), **Ausgabe**, **Variablen**.
- Beim Laufen leuchten die benutzten Ablauf-Leitungen auf (wie Blueprint-Debugging).
- **Speichern** legt `/projekte/<name>.rnode` an; Dateimanager oeffnet `.rnode` direkt im Editor.
- Schutz: Endlosschleifen und Kreise werden erkannt und mit Fehlermeldung angehalten.
- **Als App** (neu in 0.9.4): speichert das Projekt in `/programme` und startet es als eigenes
  Fenster ohne Editor (doppelt so groß, wenn der Bildschirm reicht). Im Dateimanager startet ein
  Doppelklick auf eine `.rnode`-Datei in `/programme` die App, anderswo öffnet er den Editor.

Nodes: Ereignisse (Beim Start, Jedes Bild, Taste, Mausklick), Ablauf (Wenn, Zaehlschleife,
Nacheinander, Warten), Variablen, Mathe (Plus … Zufall, Sinus, Zeit), Logik, Text,
Zeichnen (Fuellen, Rechteck, Kreis, Text, Farbe aus RGB), Ausgabe, Ton.

### RostBrowser

Im Dock (Weltkugel) oder im Startmenue. Eigene Engine, komplett in Rust:
- **HTTPS** mit TLS 1.2/1.3 (rustls) und Zertifikatspruefung gegen die Mozilla-
  Stammzertifikate (wie Firefox). Eigene Stammzertifikate: DER-Dateien nach
  `/system/zertifikate` legen. Zufallszahlen fuer die Schluessel: RDSEED/RDRAND.
- HTTP/1.1 mit Weiterleitungen, Chunked, gzip/deflate, Cookies, GET- und POST-Formulare
- HTML-Parser (fehlertolerant), CSS mit Selektoren, Kaskade, `!important`,
  CSS-Variablen, `@media`, externen Stylesheets
- Layout: Bloecke, Fliesstext, Listen, Tabellen, Flex-Zeilen, Bilder (PNG, JPEG)
- Schrift: Inter (SIL Open Font License, siehe `fonts/LIZENZ-Inter.txt`) mit Kantenglaettung
- Tabs, Verlauf (Zurueck/Vor), Lesezeichenleiste (gespeichert in `/system/lesezeichen.txt`),
  Zoom, Sprungmarken, Downloads nach `/downloads`
- Tasten: Pfeile/Bild auf/ab/Pos1/Ende scrollen, F5 neu laden, Ruecktaste zurueck

**Noch nicht:** JavaScript. Seiten wie YouTube, Google, claude.ai brauchen es und
funktionieren deshalb noch nicht. Gut gehen Seiten ohne JavaScript-Zwang
(Wikipedia, DuckDuckGo-HTML, Hacker News, viele Blogs und Doku-Seiten).
Ausserdem fehlen noch WebP-/GIF-Bilder, Video und Ton im Browser.

### Bildschirm

Die Loader waehlen den groessten Grafikmodus bis 1920x1080 (meist die native
Aufloesung, also ein scharfes Bild). Mehrere Monitore brauchen echte
Grafikkarten-Treiber (Phase 5c) und gehen noch nicht. Zusaetzlich gibt es
4 virtuelle Desktops (Felder 1-4 oben, Strg+Alt+Pfeil).

### Flasher fuer Windows

`flasher/RostOS-Flasher.bat` doppelklicken (rostos.img oder RostOS-Image.zip in
denselben Ordner legen). Zeigt nur USB-Laufwerke, fragt nach, schreibt und prueft.
Ungetestet (kein Windows beim Entwickeln) – Rufus geht immer.

### RostOS installieren (ohne USB-Stick starten)

Startmenue → **Installieren**. Das Fenster zeigt alle SATA- und NVMe-Platten mit Inhalt
(leer / RostOS / enthaelt Daten). Bei einer Platte mit Daten erscheint eine rote Warnung,
erst nach Haekchen **und** einer zweiten Bestaetigung geht es los. Die Einstellungen
werden mitgenommen. Aufbau der Platte:

| Bereich | Inhalt |
|---|---|
| Sektor 0 | MBR: BIOS-Bootcode + Partitionstabelle |
| Sektor 1-7 | BIOS-Stage-2 (Kernelgroesse wird eingetragen) |
| ab Sektor 8 | Kernel fuer den BIOS-Start |
| 8-56 MiB | Partition 1: EFI-Partition (FAT32) mit `BOOTX64.EFI` + `ROSTOS.BIN` |
| ab 56 MiB | Partition 2 (Typ 0x7F): RostFS bis zum Plattenende |

Der Kernel schreibt sich dabei selbst: `.text`/`.rodata` aendern sich nie, und den
Anfangszustand von `.data` sichert `_start` sofort beim Start. Die installierte Kopie ist
Byte fuer Byte identisch mit `build/kernel.bin`. Getestet: Installation auf SATA und NVMe,
Start von der installierten Platte per BIOS und UEFI.

### Programme (.rapp)

Programme laufen in **Ring 3 mit eigenem Adressraum** (ab `0x1000_0000_0000`, 1 GiB).
Sie koennen weder den Kernel noch andere Programme sehen oder beschaedigen; stuerzt eines
ab, wird nur es beendet und RostOS meldet es. Im Terminal: `programme` listet sie,
Name eintippen startet sie (z. B. `hallo`, `plasma`, `absturz`); im Dateimanager per
Doppelklick auf eine `.rapp`-Datei.

Ein `.rapp` ist eine statische ELF64-Datei. Programme schreibt man in Rust mit der
Bibliothek `apps/src/lib.rs` (`rapp`), Beispiele in `apps/src/bin/`.

| Nr. | Systemaufruf (`int 0x80`, rax = Nr., Argumente rdi, rsi, rdx, r10) |
|---|---|
| 0 | `exit(code)` |
| 1 | `ausgabe(text, len)` – erscheint im Terminal |
| 2 | `schlafen(ms)` |
| 3 | `zeit_ms()` |
| 4 | `speicher_mehr(bytes)` – Heap vergroessern |
| 5 / 6 | `datei_lesen` / `datei_schreiben(pfad, plen, puffer, len)` |
| 7 / 8 / 9 | `fenster_oeffnen(w, h, titel, tlen)` / `fenster_zeigen(id, pixel)` / `fenster_ereignis(id, *e)` |
| 10 / 11 | `zufall()` / `abgeben()` |

Jeder Zeiger eines Programms wird vor dem Zugriff geprueft.

## Datenlaufwerk

`run.sh` haengt `build/data.img` (64 MiB) als SATA-Laufwerk an. Ist es leer, formatiert
RostOS es beim Start mit RostFS. **Sicherheit:** Ein Laufwerk mit vorhandenen Daten (z. B.
eine Windows-SSD) wird nie automatisch angefasst. Formatieren geht dann nur bewusst mit
`formatieren JA` im Terminal.

## Auf echter Hardware

`build/rostos.img` mit Rufus (Modus „DD-Image“) oder `dd` auf einen USB-Stick schreiben.
Achtung: `dd` ueberschreibt den ganzen Stick.

- Startet auf **UEFI-PCs** und auf aelteren PCs mit **BIOS/CSM**.
- **Secure Boot ausschalten** (der Loader ist nicht signiert).
- USB-Tastatur und -Maus laufen mit eigenem Treiber (xHCI, also USB-3-Controller,
  wie in allen PCs der letzten ~10 Jahre). PS/2 geht weiterhin.
  Noch nicht: Geraete hinter USB-Hubs (z. B. am Monitor oder an Docking-Stationen),
  Gamepads, USB-Sticks.
- Laufwerke: SATA (AHCI, auch Intel-Controller im RST-Modus mit einzelnen Platten)
  und **NVMe**-SSDs (512-Byte-Sektoren, der Normalfall).
- Netzwerk: Intel e1000 und **Realtek RTL8111/8168/8169/810x** (ungetestet, QEMU kann
  diesen Chip nicht nachbilden). Noch nicht: Intel I219, WLAN, HTTPS.
- **Bildaufbau:** Der Grafikspeicher wird write-combined beschrieben (PAT), dadurch baut
  sich das Bild auf echter Hardware um ein Vielfaches schneller auf.
- **Zeitgeber:** Viele neuere PCs schalten den alten PIT ab. RostOS misst den Takt dann
  per CPUID oder ACPI-PM-Timer und zaehlt die Zeit ueber den APIC-Timer jedes Kerns
  (getestet in QEMU mit abgeschaltetem PIT).
- Terminal-Befehl `protokoll` zeigt die Meldungen vom Hochfahren (gut zum Abfotografieren,
  wenn auf einem PC etwas nicht geht).
- Sound: Intel HDA (fast alle PCs/Laptops); der Weg im Audio-Chip wird automatisch gesucht.

Mindestens 64 MiB RAM (empfohlen 256 MiB).

## Fahrplan

- [x] Phase 0: Bootloader, Grafik, Tastatur, Spiele
- [x] Phase 1: Interrupts, Speicherverwaltung, Paging, Heap, Multitasking
- [x] Phase 2: Desktop – Maus, Fenster, Dock, Widgets, animierte Wallpapers + Studio
- [x] Phase 3a: Buddy- + Slab-Allocator, Demand Paging fuer Stacks, Speicher-App
- [x] Phase 3b: SATA-Treiber (AHCI) + Dateisystem RostFS
- [x] Phase 3c: Dauerhaft speichern (Wallpapers, Widgets, Notizen), Dateimanager
- [x] Phase 3d: Programme im User-Mode, Systemaufrufe, .rapp-Loader
- [x] Phase 3e: Installer (SATA + NVMe), NVMe-Treiber, mehrere Platten + Partitionen
- [x] Phase 4a: UEFI-Boot (Hybrid-Image BIOS + UEFI)
- [x] Phase 4b: USB-Treiber (xHCI) fuer Tastatur und Maus
- [x] Phase 4c: Netzwerk (e1000 + TCP/IP) und Sound (Intel HDA)
- [~] Phase 4d: Realtek-Treiber, USB-Speicher, Update-Button da; offen: USB-Hubs, Gamepads, Intel I219
- [x] Linux-Schicht 1-3: statisch, dynamisch (glibc), fork/exec/Pipes, Bash + Coreutils
- [~] Linux-Schicht 4: Threads, futex, Signale, Sockets (curl/wget) fertig; offen: Fenster (Wayland/X11)
- [ ] NVIDIA: offener Kernel-Treiber über Übersetzungsschicht (Bild, Monitore, dann Vulkan)
- [~] Phase 3f: RostNodes – visuelle Programmiersprache (Editor + Ausfuehrung fertig; offen: Export als .rapp, eigene Funktionen)
- [x] Phase 5a: Mehrkern (SMP) – alle CPU-Kerne nutzen
- [x] Phase 5b: 3D-Engine (Software-Renderer, auf mehrere Kerne verteilt)
- [ ] Phase 5c: Grafikkarten-Treiber
- [ ] Phase 6: Kompatibilitaetsschicht fuer bestehende Programme
