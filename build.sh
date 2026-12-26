#!/usr/bin/env bash
# Baut RostOS als Hybrid-Image, das per BIOS UND per UEFI startet:
#
#   Sektor 0          MBR: BIOS-Bootcode + Partitionstabelle
#   Sektor 1-7        BIOS-Stage-2
#   ab Sektor 8       Kernel (fuer den BIOS-Start)
#   ab 8 MiB          EFI-Systempartition (FAT32) mit \EFI\BOOT\BOOTX64.EFI
#                     und \EFI\BOOT\ROSTOS.BIN (Kernel fuer den UEFI-Start)
#
set -euo pipefail
cd "$(dirname "$0")"
ROOT="$PWD"
mkdir -p build
# Build-Nummer (fuer den Updater): JJJJMMTTHHMM
export ROSTOS_BUILD="${ROSTOS_BUILD:-$(date +%Y%m%d%H%M)}"
# Oeffentlicher Schluessel fuer signierte Updates (tools/schluessel.sh); ohne Datei wird nicht geprueft
export ROSTOS_UPDATE_KEY="${ROSTOS_UPDATE_KEY-$(cat update-schluessel.pub 2>/dev/null || true)}"
ROSTOS_NAME="${ROSTOS_NAME:-RostOS 0.9}"
ROSTOS_NOTES="${ROSTOS_NOTES:-Neue Version}"

echo "[1/6] Bootloader-Bausteine assemblieren ..."
nasm -f elf64 boot/isr.asm -o build/isr.o
nasm -f bin boot/ap.asm -o build/ap.bin
# BIOS-Loader mit Platzhalter; die echte Kernelgroesse wird in Schritt 4 eingetragen
nasm -f bin -DKERNEL_SECTORS=0 boot/boot.asm -o build/boot.bin

echo "[2/6] UEFI-Loader kompilieren (Rust) ..."
(
  cd uefi
  RUSTFLAGS="-C no-redzone=yes -C target-cpu=x86-64" \
  cargo build --release --target x86_64-unknown-linux-gnu
)
ld -nostdlib -znocombreloc -shared -Bsymbolic --no-undefined \
  -T /usr/lib/elf_x86_64_efi.lds /usr/lib/crt0-efi-x86_64.o \
  uefi/target/x86_64-unknown-linux-gnu/release/librostos_uefi.a \
  /usr/lib/libgnuefi.a -o build/loader.so
objcopy -j .text -j .sdata -j .data -j .dynamic -j .dynsym -j .rel -j .rela -j '.rel.*' -j '.rela.*' -j .reloc \
  --target efi-app-x86_64 --subsystem=10 build/loader.so build/BOOTX64.EFI

echo "[2b] Programme (.rapp) kompilieren ..."
(
  cd apps
  RUSTFLAGS="-C relocation-model=pic -C no-redzone=yes -C target-cpu=x86-64 \
    -C link-arg=-nostartfiles -C link-arg=-nostdlib -C link-arg=-static -C link-arg=-no-pie \
    -C link-arg=-Wl,--build-id=none -C link-arg=-T$ROOT/apps/user.ld" \
  cargo build --release --target x86_64-unknown-linux-gnu --bins
)
mkdir -p build/apps
for b in hallo plasma absturz; do
  objcopy --strip-all apps/target/x86_64-unknown-linux-gnu/release/$b build/apps/$b.rapp
done

echo "[2c] Paket mit Linux-Bibliotheken und -Programmen bauen ..."
mkdir -p build/linux
gcc -O2 -s -o build/linux/linux-hallo linux-apps/hallo.c 2>/dev/null
gcc -O2 -s -pthread -o build/linux/threads linux-apps/threads.c
gcc -O2 -s -o build/linux/signale linux-apps/signale.c
gcc -O2 -s -o build/linux/nxtest linux-apps/nxtest.c
gcc -O2 -s -o build/linux/aslrtest linux-apps/aslrtest.c
gcc -O2 -s -o build/linux/unixtest linux-apps/unixtest.c
gcc -O2 -s -w -o build/linux/shmtest linux-apps/shmtest.c
gcc -O2 -s -w -o build/linux/srvtest linux-apps/srvtest.c
gcc -O2 -s -w -pthread -o build/linux/memtest linux-apps/memtest.c
gcc -O2 -s -w -o build/linux/grosstest linux-apps/grosstest.c
gcc -O2 -s -w -o build/linux/sigtest linux-apps/sigtest.c
gcc -O2 -s -w -o build/linux/fdtest linux-apps/fdtest.c
gcc -O2 -s -w -o build/linux/ofentest linux-apps/ofentest.c
gcc -O2 -s -o build/linux/kaefig linux-apps/kaefig.c
gcc -O2 -s -w -o build/linux/chaostest linux-apps/chaostest.c
gcc -O1 -s -w -o build/linux/rechtetest linux-apps/rechtetest.c
gcc -O2 -s -w -o build/linux/kaefigtest linux-apps/kaefigtest.c
L=/lib/x86_64-linux-gnu
# Linux-Werkzeuge aus dem Build-System (Ubuntu): Bash + GNU Coreutils (GPL) und ihre Bibliotheken
TOOLS="bash ls cat mkdir rm cp mv uname date wc head tail grep env touch seq sleep whoami id basename dirname tr cut uniq du df stat find sort tee printf expr sha256sum md5sum base64 nproc factor xargs yes true false rev echo pwd chmod ln nl od fold paste realpath readlink sha1sum sha512sum shuf tac truncate cksum sed gzip tar curl wget weston-simple-shm weston-terminal weston-image weston-flower weston-smoke weston-clickdot weston-editor nc Xwayland xeyes xclock xterm xkbcomp twm zstd unzip bzip2 sync"
ARGS=""
# awk: mawk statt gawk, weil gawk eine feste Adresse verlangt (kein PIE), die RostOS nicht vergeben kann
for t in $TOOLS; do [ -f /usr/bin/$t ] && ARGS="$ARGS /usr/bin/$t=/bin/$t"; done
# Bibliotheken automatisch aus den Abhaengigkeiten der Werkzeuge ermitteln
LIBS=$(for t in $TOOLS; do [ -f /usr/bin/$t ] && ldd /usr/bin/$t 2>/dev/null | awk '/=>/ {print $1}'; done | sort -u)
# glibc vollstaendig: fremde Programme verlangen auch die alten Einzelteile
LIBS=$(printf '%s\n' $LIBS libpthread.so.0 libdl.so.2 librt.so.1 libutil.so.1 libm.so.6 libresolv.so.2 libnss_dns.so.2 libnss_files.so.2 libanl.so.1 | sort -u)
for l in $LIBS; do
  [ -f $L/$l ] && ARGS="$ARGS $(readlink -f $L/$l)=$L/$l"
done
# X11: Tastaturdaten fuer Xwayland/xkbcomp (komplett)
XKB=$(find /usr/share/X11/xkb -type f ! -path '*/compiled/*' | while read f; do printf ' %s=%s' "$f" "$f"; done)
# Locale-Daten: Xlib (C, en_US.UTF-8) und glibc (C.utf8) - sonst keine Fenstertitel/Eingabemethoden
XKB="$XKB $(for f in /usr/share/X11/locale/locale.alias /usr/share/X11/locale/locale.dir /usr/share/X11/locale/compose.dir $(find /usr/share/X11/locale/C /usr/share/X11/locale/en_US.UTF-8 /usr/lib/locale/C.utf8 -type f); do printf ' %s=%s' "$f" "$f"; done)"
# Liberation (OFL): gleiche Masse wie Arial/Times/Courier - ohne sie sehen Webseiten verschoben aus
SCHRIFT=$(for f in /usr/share/fonts/truetype/liberation/Liberation{Sans,Serif,Mono}-*.ttf /usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf; do printf ' %s=/usr/share/fonts/%s' "$f" "$(basename $f)"; done)
# Nur die Stammzertifikate von Mozilla. NICHT /etc/ssl/certs/ca-certificates.crt vom Baurechner:
# darin stecken auch lokal installierte (Firmen-Proxy, Build-Umgebung), die Verbindungen mitlesen koennten
for c in /usr/share/ca-certificates/mozilla/*.crt; do cat "$c"; echo; done > build/ca-certificates.crt
[ "$(grep -c BEGIN build/ca-certificates.crt)" -gt 80 ] || { echo "Stammzertifikate fehlen (Paket ca-certificates)"; exit 1; }
python3 tools/mkpaket.py build/paket.bin \
  build/linux/linux-hallo=/bin/linux-hallo \
  build/linux/threads=/bin/threads \
  build/linux/signale=/bin/signale \
  build/linux/nxtest=/bin/nxtest \
  build/linux/aslrtest=/bin/aslrtest \
  build/linux/unixtest=/bin/unixtest \
  build/linux/shmtest=/bin/shmtest \
  build/linux/srvtest=/bin/srvtest \
  build/linux/memtest=/bin/memtest \
  build/linux/grosstest=/bin/grosstest \
  build/linux/sigtest=/bin/sigtest \
  build/linux/fdtest=/bin/fdtest \
  build/linux/ofentest=/bin/ofentest \
  build/linux/kaefig=/bin/kaefig \
  build/linux/chaostest=/bin/chaostest \
  build/linux/rechtetest=/bin/rechtetest \
  build/linux/kaefigtest=/bin/kaefigtest \
  linux-apps/willkommen.sh=/bin/willkommen \
  linux-apps/x11.sh=/bin/x11 \
  linux-apps/teiltest.sh=/bin/teiltest \
  linux-apps/firefox.sh=/bin/firefox \
  linux-apps/firefox-installieren.sh=/bin/firefox-installieren \
  linux-apps/data/firefox.liste=/usr/share/rostos/firefox.liste \
  linux-apps/data/firefox-user.js=/usr/share/rostos/firefox-user.js \
  linux-apps/data/twmrc=/etc/X11/twm/system.twmrc \
  /usr/bin/dash=/bin/sh \
  /usr/bin/mawk=/bin/awk \
  $L/ld-linux-x86-64.so.2=/lib64/ld-linux-x86-64.so.2 \
  build/ca-certificates.crt=/etc/ssl/certs/ca-certificates.crt \
  linux-apps/data/fonts.conf=/etc/fonts/fonts.conf \
  linux-apps/data/keymap-de.xkb=/usr/share/rostos/keymap-de.xkb \
  /usr/bin/xkbcomp=/usr/bin/xkbcomp \
  /usr/share/weston/icon_window.png=/usr/share/weston/icon_window.png \
  /usr/share/weston/sign_close.png=/usr/share/weston/sign_close.png \
  /usr/share/weston/sign_maximize.png=/usr/share/weston/sign_maximize.png \
  /usr/share/weston/sign_minimize.png=/usr/share/weston/sign_minimize.png \
  /usr/share/weston/icon_terminal.png=/usr/share/weston/icon_terminal.png \
  /usr/share/weston/terminal.png=/usr/share/weston/terminal.png \
  /usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf=/usr/share/fonts/DejaVuSansMono.ttf \
  /usr/share/fonts/truetype/dejavu/DejaVuSans.ttf=/usr/share/fonts/DejaVuSans.ttf \
  $ARGS $XKB $SCHRIFT

echo "[3/6] Rust-Kernel kompilieren (enthaelt beide Loader fuer den Installer) ..."
(
  cd kernel
  RUSTFLAGS="-C relocation-model=static -C no-redzone=yes -C target-cpu=x86-64 \
    -C link-arg=-nostartfiles -C link-arg=-nostdlib -C link-arg=-static -C link-arg=-no-pie \
    -C link-arg=-Wl,--build-id=none -C link-arg=-T$ROOT/kernel/linker.ld -C link-arg=$ROOT/build/isr.o" \
  cargo build --release --target x86_64-unknown-linux-gnu
)
objcopy -O binary kernel/target/x86_64-unknown-linux-gnu/release/rostos-kernel build/kernel.bin
SIZE=$(stat -c%s build/kernel.bin)
SECTORS=$(( (SIZE + 511) / 512 ))
if [ "$SECTORS" -gt 14000 ]; then
  echo "Kernel zu gross ($SIZE Bytes, max. 7 MiB)"; exit 1
fi
truncate -s $((SECTORS * 512)) build/kernel.bin

echo "[4/6] Kernelgroesse ($SECTORS Sektoren) in den BIOS-Loader eintragen ..."
cp build/boot.bin build/boot-final.bin
printf "$(printf '\\x%02x\\x%02x\\x%02x\\x%02x' $((SECTORS & 255)) $(((SECTORS >> 8) & 255)) $(((SECTORS >> 16) & 255)) $(((SECTORS >> 24) & 255)))" \
  | dd of=build/boot-final.bin bs=1 seek=4092 conv=notrunc status=none

echo "[5/6] EFI-Systempartition (FAT32) erstellen ..."
ESP_MB=48
rm -f build/esp.img
truncate -s ${ESP_MB}M build/esp.img
mkfs.fat -F 32 -n ROSTOS build/esp.img >/dev/null
mmd -i build/esp.img ::/EFI ::/EFI/BOOT
mcopy -i build/esp.img build/BOOTX64.EFI ::/EFI/BOOT/BOOTX64.EFI
mcopy -i build/esp.img build/kernel.bin ::/EFI/BOOT/ROSTOS.BIN
mcopy -i build/esp.img build/paket.bin ::/EFI/BOOT/PAKET.BIN
# Platzhalter fuer das Systemprotokoll (RostOS ueberschreibt ihn, lesbar unter Windows)
python3 -c "
t='RostOS-Protokoll\r\nWird beim nächsten Start von RostOS geschrieben.\r\n'.encode()
open('build/rostos-log.txt','wb').write(t + b' '*(1048576-2-len(t)) + b'\r\n')"
mcopy -i build/esp.img build/rostos-log.txt ::/ROSTOS.TXT

echo "[6/6] Hybrid-Image zusammensetzen ..."
ESP_START=16384   # Sektor = 8 MiB
rm -f build/rostos.img
PAK_START=$(( ESP_START + ESP_MB * 2048 ))
PAK_SECT=$(( $(stat -c%s build/paket.bin) / 512 ))
truncate -s $(( (PAK_START + PAK_SECT) * 512 + 1048576 )) build/rostos.img
dd if=build/boot-final.bin of=build/rostos.img conv=notrunc status=none
dd if=build/kernel.bin of=build/rostos.img bs=512 seek=8 conv=notrunc status=none
printf "start=$ESP_START, size=$(( ESP_MB * 2048 )), type=ef, bootable\nstart=$PAK_START, size=$PAK_SECT, type=da\n" | sfdisk --no-reread --no-tell-kernel --wipe never -q build/rostos.img
dd if=build/esp.img of=build/rostos.img bs=512 seek=$ESP_START conv=notrunc status=none
# Paket zusaetzlich als eigene Partition (Typ 0xDA) fuer den BIOS-Start
dd if=build/paket.bin of=build/rostos.img bs=512 seek=$PAK_START conv=notrunc status=none

# Datenlaufwerk fuer QEMU (leer -> wird beim ersten Start mit RostFS formatiert)
[ -f build/data.img ] || truncate -s 64M build/data.img
# Update-Paket fuer den Update-Button (GitHub-Release)
python3 tools/mkupdate.py build/rostos-update.bin build/update.txt "$ROSTOS_BUILD" "$ROSTOS_NAME" "$ROSTOS_NOTES" \
  build/boot.bin build/BOOTX64.EFI build/kernel.bin build/paket.bin
echo "Fertig: build/rostos.img  (Kernel: $SIZE Bytes, UEFI-Loader: $(stat -c%s build/BOOTX64.EFI) Bytes)"
