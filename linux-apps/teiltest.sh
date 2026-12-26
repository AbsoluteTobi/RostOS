#!/bin/sh
# Test: Prozesse teilen sich die Position einer offenen Datei; mehrere Leser an einer Pipe
F=/tmp/teiltest.txt
fehler=0
pruefe() { if [ "$2" = "$3" ]; then echo "[OK]     $1"; else echo "[FEHLER] $1: '$2' statt '$3'"; fehler=1; fi; }

{ echo eins; /bin/echo zwei; (echo drei); /bin/echo vier; } > $F
pruefe "Ausgabe mehrerer Programme in eine Datei" "$(tr '\n' ' ' < $F)" "eins zwei drei vier "

echo fuenf >> $F
pruefe "Anhaengen" "$(wc -l < $F)" "5"

{ read a; read b; /bin/cat > $F.rest; } < $F
pruefe "Lesen geht im naechsten Programm weiter" "$a $b $(head -n 1 $F.rest)" "eins zwei drei"

seq 1 2000 | { exec 3<&0; cat <&3 > $F.a & cat <&3 > $F.b & cat <&3 > $F.c & wait; }
pruefe "drei Leser an einer Pipe" "$(cat $F.a $F.b $F.c | wc -c)" "8893"
rm -f $F $F.rest $F.a $F.b $F.c
if [ $fehler = 0 ]; then echo "Alles in Ordnung"; else echo "FEHLER gefunden"; exit 1; fi
