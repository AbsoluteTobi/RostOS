#!/usr/bin/env bash
# Einmalig vom BESITZER auf seinem eigenen Rechner auszufuehren: erzeugt den Schluessel, mit dem
# Updates unterschrieben werden. Der geheime Teil bleibt ausserhalb des Repos und ist mit einem
# Passwort geschuetzt; nur der oeffentliche Teil (update-schluessel.pub) kommt ins Repo.
# Geheimen Schluessel sichern (z. B. USB-Stick): ohne ihn gibt es keine Updates per Knopf mehr.
set -euo pipefail
cd "$(dirname "$0")/.."
GEHEIM="${1:-$HOME/.rostos/update-geheim.pem}"
case "$(realpath -m "$GEHEIM")" in "$(pwd)"/*) echo "Der geheime Schlüssel darf nicht im Repo liegen."; exit 1;; esac
if [ -e "$GEHEIM" ]; then echo "$GEHEIM gibt es schon – nichts geändert."; exit 1; fi
if [ -e update-schluessel.pub ]; then echo "update-schluessel.pub gibt es schon – nichts geändert."; exit 1; fi
umask 077
mkdir -p "$(dirname "$GEHEIM")"
openssl genpkey -algorithm ed25519 -aes-256-cbc -out "$GEHEIM"
openssl pkey -in "$GEHEIM" -pubout -outform DER | tail -c 32 | od -An -tx1 | tr -d ' \n' > update-schluessel.pub
chmod 644 update-schluessel.pub
echo "Geheim (sichern, nie weitergeben): $GEHEIM"
echo "Öffentlich (ins Repo):             update-schluessel.pub"
echo "Unterschreiben nach jedem Bauen:   python3 tools/signieren.py signieren build/update.txt $GEHEIM"
