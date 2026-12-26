#!/usr/bin/env bash
# Prueft den Update-Weg mit einem Wegwerf-Schluessel (liegt nur in einem Temp-Ordner).
set -euo pipefail
cd "$(dirname "$0")"
T=$(mktemp -d); trap 'rm -rf "$T"' EXIT
S=../signieren.py
schluessel() { openssl genpkey -algorithm ed25519 -out "$T/$1.pem" 2>/dev/null; openssl pkey -in "$T/$1.pem" -pubout -outform DER | tail -c 32 | od -An -tx1 | tr -d ' \n' > "$T/$1.pub"; }
schluessel echt; schluessel fremd
python3 - "$T" <<'P'
import hashlib, os, struct, sys
T = sys.argv[1]
def paket(ordner, build, fuell):
    os.makedirs(f"{T}/{ordner}", exist_ok=True)
    boot = bytearray(4096); boot[510:512] = b"\x55\xaa"; boot[4088:4092] = b"RKSC"
    teile = [(b"BOOT", bytes(boot)), (b"EFIL", fuell * 4096), (b"KERN", fuell * 131072)]
    teile.append((b"PAKT", b""))
    kopf = bytearray(128); kopf[0:4] = b"RUPD"; kopf[8:16] = struct.pack("<Q", build); off = 128; daten = b""
    for k, (t, d) in enumerate(teile):
        kopf[48 + k * 12:60 + k * 12] = t + struct.pack("<II", off, len(d)); daten += d; off += len(d)
    p = bytes(kopf) + daten
    open(f"{T}/{ordner}/rostos-update.bin", "wb").write(p)
    open(f"{T}/{ordner}/update.txt", "w").write(f"build={build}\nname=RostOS Test\nsize={len(p)}\nsha256={hashlib.sha256(p).hexdigest()}\nnotes=Prüfung mit Umlauten äöü\n")
for o in ["gut", "unsigniert", "falscher-schluessel", "text-geaendert", "build-hochgesetzt", "paket-geaendert", "sig-kaputt", "sig-doppelt"]: paket(o, 202612270000, b"N")
paket("aelter", 202601010000, b"A"); paket("paket-alt-text-neu", 202612270000, b"N"); os.makedirs(f"{T}/leer"); os.makedirs(f"{T}/muell")
open(f"{T}/muell/update.txt", "wb").write(os.urandom(5000))
P
for o in gut text-geaendert build-hochgesetzt paket-geaendert aelter paket-alt-text-neu sig-kaputt sig-doppelt; do python3 $S signieren "$T/$o/update.txt" "$T/echt.pem" >/dev/null; done
python3 $S signieren "$T/falscher-schluessel/update.txt" "$T/fremd.pem" >/dev/null
sed -i 's/^name=.*/name=Boeses Update/' "$T/text-geaendert/update.txt"
sed -i 's/^build=.*/build=209901010000/' "$T/build-hochgesetzt/update.txt"
printf 'X' | dd of="$T/paket-geaendert/rostos-update.bin" bs=1 seek=9000 conv=notrunc 2>/dev/null
cp "$T/aelter/rostos-update.bin" "$T/paket-alt-text-neu/"
sed -i 's/^sig=..../sig=0000/' "$T/sig-kaputt/update.txt"
# falsche Unterschrift vor die echte setzen und das Paket dazu austauschen
sed -i "1i sig=$(printf '0%.0s' $(seq 128))" "$T/sig-doppelt/update.txt"
ROSTOS_UPDATE_KEY=$(cat "$T/echt.pub") ROSTOS_BUILD=202612260000 cargo run -q --release -- "$T"
