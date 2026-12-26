#!/usr/bin/env python3
"""RostOS-Paket bauen. Aufruf: mkpaket.py AUSGABE QUELLE=ZIELPFAD ...
Format: "RPAK", u32 Version, u32 Anzahl, je Datei: u16 Pfadlaenge, Pfad,
u32 Originalgroesse, u32 gepackte Groesse, LZ4-Block (ohne vorangestellte Groesse)."""
import struct, sys
import lz4.block
out = sys.argv[1]
items = [a.split('=', 1) for a in sys.argv[2:]]
blob = bytearray(b'RPAK' + struct.pack('<II', 1, len(items)))
for src, dst in items:
    data = open(src, 'rb').read()
    packed = lz4.block.compress(data, mode='high_compression', compression=12, store_size=False)
    p = dst.encode()
    blob += struct.pack('<H', len(p)) + p + struct.pack('<II', len(data), len(packed)) + packed
# auf ganze Sektoren auffuellen (BIOS laedt sektorweise)
blob += b'\0' * ((-len(blob)) % 512)
open(out, 'wb').write(blob)
print(f"Paket: {len(items)} Dateien, {len(blob)//1024} KiB")
