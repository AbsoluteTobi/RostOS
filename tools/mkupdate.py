#!/usr/bin/env python3
"""Baut das RostOS-Update: rostos-update.bin (Format RUPD) + update.txt fuer GitHub-Releases."""
import hashlib, struct, sys
out_bin, out_txt, build, name, notes, boot, efi, kern, pak = sys.argv[1:10]
parts = []
for tag, path in ((b"BOOT", boot), (b"EFIL", efi), (b"KERN", kern), (b"PAKT", pak)):
    d = open(path, "rb").read()
    if tag == b"KERN" and len(d) % 512:
        d += b"\0" * (512 - len(d) % 512)
    parts.append((tag, d))
hdr = bytearray(128)
hdr[0:4] = b"RUPD"
struct.pack_into("<IQ", hdr, 4, 1, int(build))
nm = name.encode()[:32]
hdr[16:16 + len(nm)] = nm
off = 128
data = b""
for k, (tag, d) in enumerate(parts):
    struct.pack_into("<4sII", hdr, 48 + k * 12, tag, off, len(d))
    data += d
    off += len(d)
blob = bytes(hdr) + data
open(out_bin, "wb").write(blob)
open(out_txt, "w").write(
    f"build={build}\nname={name}\nsize={len(blob)}\nsha256={hashlib.sha256(blob).hexdigest()}\nnotes={notes}\n")
print(f"Update: {len(blob)//1024} KiB, Build {build}")
