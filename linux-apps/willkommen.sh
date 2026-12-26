#!/bin/bash
# Kleines Begruessungsskript: zeigt, dass Bash-Skripte unter RostOS laufen
echo "Willkommen in der Linux-Schicht von RostOS!"
echo "Kernel: $(uname -sr) - echtes Bash $BASH_VERSION"
echo "Programme in /bin: $(ls /bin | wc -l)"
for i in 1 2 3; do echo "  Zeile $i aus einer Bash-Schleife"; done
echo "Fertig."
