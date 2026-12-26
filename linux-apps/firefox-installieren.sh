#!/bin/sh
# Laedt Firefox und seine Bibliotheken von conda-forge, prueft jede Datei und richtet alles in
# /usr/lib/firefox ein. Abgebrochen? Einfach neu starten: Fertig Geladenes wird weiterverwendet.
# Zum Testen: QUELLE=http://... laedt von einem anderen Server (die Pruefsummen gelten trotzdem).
LISTE=${LISTE:-/usr/share/rostos/firefox.liste}
ZIEL=/usr/lib/firefox
NEU=/usr/lib/firefox.neu
LAGER=/var/lib/rostos/firefox-download

ende() { echo; echo "Abgebrochen: $1"; echo "Zum Wiederholen Firefox noch einmal starten."; sleep 15; exit 1; }

VERSION=$(sed -n 's/^V //p' "$LISTE")
[ -n "$VERSION" ] || ende "Paketliste fehlt ($LISTE)"
echo "Firefox $VERSION einrichten"
echo "Download: rund $(awk '/^P/ {s+=$3} END {printf "%d", s/1000000}' "$LISTE") MB von conda-forge, danach 410 MB auf der Platte"
echo
FREI=$(df -m / | awk 'NR==2 {print $4}')
[ "${FREI:-0}" -ge 900 ] || ende "Zu wenig Platz: 900 MB noetig, ${FREI:-0} MB frei"
rm -rf "$NEU"
mkdir -p "$LAGER" "$NEU/libs/bilder" "$NEU/werkzeug" "$NEU/share" || ende "Ordner lassen sich nicht anlegen"

gut() { [ -f "$1" ] && [ "$(sha256sum < "$1" | cut -d' ' -f1)" = "$2" ]; }

N=$(grep -c '^P' "$LISTE")
I=0
grep '^P' "$LISTE" > "$LAGER/pakete" || ende "Paketliste ist leer"
while read -r _ SUMME GROSS URL; do
  I=$((I + 1))
  DATEI="$LAGER/${URL##*/}"
  [ -n "$QUELLE" ] && URL="$QUELLE/${URL##*/}"
  echo "[$I/$N] ${DATEI##*/} ($((GROSS / 1000)) KB)"
  VERSUCH=1
  until gut "$DATEI" "$SUMME"; do
    [ $VERSUCH -le 4 ] || ende "${DATEI##*/} liess sich nicht fehlerfrei laden. Internetverbindung pruefen."
    [ $VERSUCH -gt 1 ] && { echo "      noch einmal (Versuch $VERSUCH) ..."; sleep 2; }
    rm -f "$DATEI"
    curl -fsSL --connect-timeout 20 --speed-limit 1000 --speed-time 60 -o "$DATEI" "$URL" < /dev/null
    VERSUCH=$((VERSUCH + 1))
  done
done < "$LAGER/pakete" || exit 1

echo
# Fuer jedes Paket: Liste der Dateien und die Umbenennung (Pfad im Paket -> Ziel) fuer tar
awk -v o="$LAGER" '
  $1=="P" { n++; next }
  $1=="F" { print $2 > (o "/dateien." n)
            if ($3 == ".") print "s#^" $2 "/##" > (o "/namen." n)
            else if ($2 != $3) print "s#^" $2 "$#" $3 "#" > (o "/namen." n) }' "$LISTE" || ende "Paketliste ist kaputt"
I=0
while read -r _ SUMME GROSS URL; do
  I=$((I + 1))
  DATEI="$LAGER/${URL##*/}"
  echo "[$I/$N] ${DATEI##*/} auspacken"
  NAMEN=
  [ -f "$LAGER/namen.$I" ] && while read -r X; do NAMEN="$NAMEN;$X"; done < "$LAGER/namen.$I"
  aus() { tar -xf - --no-same-owner -C "$NEU" -T "$LAGER/dateien.$I" ${NAMEN:+--transform "${NAMEN#;}"}; }
  case "$DATEI" in
    *.conda) unzip -p "$DATEI" 'pkg-*.tar.zst' | zstd -dcq | aus ;;
    *) bzip2 -dc "$DATEI" | aus ;;
  esac || ende "${DATEI##*/} laesst sich nicht auspacken"
done < "$LAGER/pakete" || exit 1
[ -f "$NEU/libxul.so" ] || ende "Firefox ist nicht im Paket"

echo "Einrichten ..."
export LD_LIBRARY_PATH="$NEU/libs"
"$NEU/werkzeug/glib-compile-schemas" "$NEU/share/glib-2.0/schemas" || ende "Einstellungs-Schemas"
"$NEU/werkzeug/gdk-pixbuf-query-loaders" "$NEU"/libs/bilder/*.so | sed "s#$NEU#$ZIEL#g; s#^\"libs/#\"$ZIEL/libs/#" > "$NEU/libs/bilder.cache" || ende "Bildformate"
unset LD_LIBRARY_PATH
# nicht gebraucht: Absturzmelder und eigener Updater (Updates kommen ueber diesen Installer)
rm -f "$NEU/crashreporter" "$NEU/crashhelper" "$NEU/updater"
echo "$VERSION" > "$NEU/rostos-version"
rm -rf "$ZIEL"
mv "$NEU" "$ZIEL" || ende "Umbenennen"
rm -rf "$LAGER"
sync
echo
echo "Fertig. Firefox $VERSION ist eingerichtet."
