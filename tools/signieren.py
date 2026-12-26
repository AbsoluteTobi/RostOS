#!/usr/bin/env python3
"""Update unterschreiben bzw. Unterschrift pruefen (Ed25519, nur openssl noetig).

  signieren.py signieren build/update.txt ~/.rostos/update-geheim.pem
  signieren.py pruefen   build/update.txt update-schluessel.pub [build/rostos-update.bin]
"""
import hashlib, os, subprocess, sys, tempfile

def text(path):
    zeilen = [z.rstrip() for z in open(path, encoding="utf-8").read().split("\n")]
    if zeilen and not zeilen[-1]:
        zeilen.pop()
    return [z for z in zeilen if not z.startswith("sig=")], [z[4:] for z in zeilen if z.startswith("sig=")]

def openssl(args, daten, extra=None):
    with tempfile.TemporaryDirectory() as d:
        ein = os.path.join(d, "ein"); aus = os.path.join(d, "aus")
        open(ein, "wb").write(daten)
        a = ["openssl", "pkeyutl", "-rawin", "-in", ein] + args
        if extra is None:
            subprocess.run(a + ["-out", aus], check=True)
            return open(aus, "rb").read()
        for name, inhalt in extra.items():
            open(os.path.join(d, name), "wb").write(inhalt)
        a = [os.path.join(d, x[1:]) if x.startswith("@") else x for x in a]
        return subprocess.run(a, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL).returncode == 0

was, txt, key = sys.argv[1:4]
zeilen, sig = text(txt)
daten = ("RostOS-Update\n" + "".join(z + "\n" for z in zeilen)).encode()
if was == "signieren":
    s = openssl(["-sign", "-inkey", key], daten)
    open(txt, "w", encoding="utf-8").write("".join(z + "\n" for z in zeilen) + "sig=" + s.hex() + "\n")
    print("unterschrieben:", txt)
elif was == "pruefen":
    if len(sig) != 1:
        sys.exit("FEHLER: update.txt ist nicht unterschrieben (tools/signieren.py signieren ...)")
    der = bytes.fromhex("302a300506032b6570032100") + bytes.fromhex(open(key).read().strip())
    if not openssl(["-verify", "-pubin", "-keyform", "DER", "-inkey", "@pub", "-sigfile", "@sig"], daten, {"pub": der, "sig": bytes.fromhex(sig[0])}):
        sys.exit("FEHLER: Unterschrift ist falsch")
    if len(sys.argv) > 4:
        h = hashlib.sha256(open(sys.argv[4], "rb").read()).hexdigest()
        if "sha256=" + h not in zeilen:
            sys.exit("FEHLER: update.txt gehoert nicht zu diesem Paket")
    print("Unterschrift in Ordnung")
else:
    sys.exit(__doc__)
