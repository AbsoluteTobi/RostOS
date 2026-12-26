#!/bin/sh
# X11-Programme in RostOS: startet bei Bedarf Xwayland (ein Fenster = ein X-Bildschirm)
# mit dem Fenstermanager twm und darin das angegebene Programm.
# Beispiele:  x11   |   x11 xclock   |   x11 xeyes      (Groesse: X11_GROESSE=1280x800 x11)
export DISPLAY=:1

laeuft() {
  [ -e /tmp/.X1-lock ] && kill -0 "$(tr -d ' \n' < /tmp/.X1-lock)" 2>/dev/null
}

starten() {
  rm -f /tmp/.X1-lock
  Xwayland :1 -geometry "${X11_GROESSE:-1024x700}" -shm -noreset -ac >/tmp/xwayland.log 2>&1 &
  i=0
  while [ ! -e /tmp/.X1-lock ] && [ $i -lt 150 ]; do sleep 0.2; i=$((i+1)); done
  sleep 1
  laeuft || return 1
  # Fenstermanager: X-Fenster verschieben, Titelleisten
  twm >/tmp/twm.log 2>&1 &
  sleep 2
  laeuft
}

if ! laeuft; then
  n=0
  until starten; do
    n=$((n+1))
    if [ $n -ge 3 ]; then echo "x11: Xwayland startet nicht (siehe /tmp/xwayland.log)" >&2; exit 1; fi
    echo "x11: Xwayland wurde beendet, neuer Versuch ..." >&2
  done
fi
if [ $# -gt 0 ]; then exec "$@"; else exec xterm -e /bin/bash; fi
