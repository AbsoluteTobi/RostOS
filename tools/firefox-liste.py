#!/usr/bin/env python3
"""Erzeugt linux-apps/data/firefox.liste fuer den Firefox-Installer in RostOS.

Eingabe: eine fertige conda-Umgebung (nur lesend), z. B. mit micromamba erstellt:
  micromamba create -p UMGEBUNG -c conda-forge firefox=153.9.0 gtk3 alsa-lib dbus glib-tools \
      adwaita-icon-theme xorg-libxt
  python3 -I tools/firefox-liste.py UMGEBUNG > linux-apps/data/firefox.liste

Zeilen:  P <sha256> <Bytes> <URL>      ein Paket
         F <Pfad im Paket> <Ziel>      Datei oder Ordner daraus, Ziel relativ zu /usr/lib/firefox
RostFS kennt keine Verknuepfungen: Bibliotheken werden gleich unter dem Namen abgelegt, unter dem
Programme sie suchen (SONAME)."""
import glob, json, os, subprocess, sys

E = os.path.realpath(sys.argv[1])
own, pk = {}, {}
for f in sorted(glob.glob(E + '/conda-meta/*.json')):
    d = json.load(open(f))
    pk[d['name']] = d
    for x in d['files']: own[x] = d['name']

F = E + '/bin/FirefoxApp'
start = [F + '/firefox-bin'] + sorted(glob.glob(F + '/*.so')) + sorted(glob.glob(E + '/lib/gdk-pixbuf-2.0/*/loaders/*.so'))
start += [E + '/bin/glib-compile-schemas', E + '/bin/gdk-pixbuf-query-loaders']
out = subprocess.run(['ldd'] + start, capture_output=True, text=True, env={'LD_LIBRARY_PATH': E + '/lib:' + F}).stdout
todo = {}
for l in out.split('\n'):
    if '=>' not in l or '/' not in l: continue
    name, path = l.split('=>')[0].strip(), l.split('=>')[1].split()[0]
    if path.startswith(E) and not path.startswith(F): todo[name] = os.path.relpath(os.path.realpath(path), E)

files = {'bin/FirefoxApp': '.'}
for name, rel in todo.items(): files[rel] = 'libs/' + name
for p in sorted(glob.glob(E + '/lib/gdk-pixbuf-2.0/*/loaders/*.so')): files[os.path.relpath(p, E)] = 'libs/bilder/' + os.path.basename(p)
for t in ('glib-compile-schemas', 'gdk-pixbuf-query-loaders'): files[os.path.relpath(os.path.realpath(E + '/bin/' + t), E)] = 'werkzeug/' + t
for x in own:
    if x.startswith('share/glib-2.0/schemas/') and x.endswith(('.xml', '.dtd', '.override')): files[x] = x
for x in ('share/icons/Adwaita/index.theme', 'share/icons/hicolor/index.theme'):
    if x in own: files[x] = x
for x in own:
    # Symbole fuer Dialoge
    if x.startswith('share/icons/Adwaita/symbolic/'):
        if not os.path.islink(E + '/' + x): files[x] = x

groups = {}
for src, dst in files.items():
    n = own.get(src) or next(own[x] for x in own if x.startswith(src + '/'))
    groups.setdefault(n, []).append((src, dst))
print('# Firefox fuer RostOS - erzeugt von tools/firefox-liste.py, nicht von Hand aendern')
print('V ' + pk['firefox']['version'])
for n in sorted(groups, key=lambda n: (-pk[n]['size'])):
    print('P', pk[n]['sha256'], pk[n]['size'], pk[n]['url'])
    for s, d in sorted(groups[n]):
        # Leerzeichen trennen die Felder in der Liste
        assert ' ' not in s + d, s
        print('F', s, d)
