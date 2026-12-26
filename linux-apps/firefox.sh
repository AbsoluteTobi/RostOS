#!/bin/sh
# Startet Firefox (beim ersten Mal wird es eingerichtet)
FF=/usr/lib/firefox
if [ ! -f "$FF/rostos-version" ]; then
  # immer in einem eigenen Fenster: aus dem Startmenue gestartet gibt es sonst nichts zu sehen
  # (und "test -t" hilft nicht, die Ausgabe sieht auch dort wie ein Terminal aus)
  /bin/weston-terminal --shell=/bin/firefox-installieren
  [ -f "$FF/rostos-version" ] || exit 1
fi
export HOME=/home
PROFIL=$HOME/.firefox
# eigener Ordner fuer Zwischendateien; auf den gemeinsamen /tmp hat Firefox keinen Zugriff
export TMPDIR=/tmp/firefox
mkdir -p "$PROFIL" "$HOME/Downloads" "$HOME/.cache/mozilla" "$HOME/.mozilla" "$HOME/.config/mozilla" "$TMPDIR"
# auch der Laufzeit-Ordner (Mauszeiger, interner Socket) und der Schrift-Zwischenspeicher sind eigene
export XDG_RUNTIME_DIR="$TMPDIR" WAYLAND_DISPLAY=/run/wayland-0 FONTCONFIG_FILE="$PROFIL/fonts.conf"
sed "s|/tmp/fontconfig|$HOME/.cache/mozilla/schriften|" /etc/fonts/fonts.conf > "$FONTCONFIG_FILE"
cp /usr/share/rostos/firefox-user.js "$PROFIL/user.js"
# Bibliotheken und Daten liegen alle im Firefox-Ordner
export LD_LIBRARY_PATH="$FF/libs"
export XDG_DATA_DIRS="$FF/share:/usr/share"
export GSETTINGS_SCHEMA_DIR="$FF/share/glib-2.0/schemas" GSETTINGS_BACKEND=memory
export GDK_PIXBUF_MODULE_FILE="$FF/libs/bilder.cache"
export GTK_EXE_PREFIX="$FF" GTK_DATA_PREFIX="$FF" GIO_MODULE_DIR="$FF/libs/gio"
export XKB_CONFIG_ROOT=/usr/share/X11/xkb XLOCALEDIR=/usr/share/X11/locale
export GDK_BACKEND=wayland MOZ_ENABLE_WAYLAND=1 LIBGL_ALWAYS_SOFTWARE=1
export NO_AT_BRIDGE=1 GTK_A11Y=none DBUS_SESSION_BUS_ADDRESS=disabled:
# RostOS hat noch keinen seccomp-Filter und keine Namensraeume: Die Firefox-Sandbox kann nicht
# arbeiten. Firefox weist oben im Fenster selbst darauf hin. Dafuer sperrt der RostOS-Kernel ganz
# Firefox in einen Kaefig: Es sieht nur sein Profil und Downloads, alle anderen Dateien nicht.
export MOZ_DISABLE_CONTENT_SANDBOX=1 MOZ_DISABLE_GMP_SANDBOX=1 MOZ_DISABLE_RDD_SANDBOX=1
export MOZ_DISABLE_SOCKET_PROCESS_SANDBOX=1 MOZ_DISABLE_UTILITY_SANDBOX=1 MOZ_CRASHREPORTER_DISABLE=1
cd "$HOME/Downloads"
exec /bin/kaefig -r /usr -r /lib -r /lib64 -r /etc -w "$PROFIL" -w "$HOME/Downloads" -w "$HOME/.cache/mozilla" -w "$HOME/.mozilla" -w "$HOME/.config/mozilla" -w "$TMPDIR" -- "$FF/firefox-bin" --profile "$PROFIL" "$@"
