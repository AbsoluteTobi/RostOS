#!/usr/bin/env bash
# Veroeffentlicht build/update.txt + build/rostos-update.bin im Zweig "updates" (immer nur ein Commit).
set -euo pipefail
SRC="$(cd "$(dirname "$0")/.." && pwd)"
REPO="${1:-/home/claude/rostos-gh}"
# Mit hinterlegtem Schluessel nimmt RostOS nur signierte Updates an: unsigniert gar nicht erst veroeffentlichen
if [ -s "$SRC/update-schluessel.pub" ]; then
  python3 "$SRC/tools/signieren.py" pruefen "$SRC/build/update.txt" "$SRC/update-schluessel.pub" "$SRC/build/rostos-update.bin"
fi
cd "$REPO"
git fetch --depth 1 origin updates 2>/dev/null || true
git checkout -q --orphan updates-neu
git rm -rq --cached . 2>/dev/null || true
find . -mindepth 1 -maxdepth 1 ! -name .git -exec rm -rf {} +
cp "$SRC/build/update.txt" "$SRC/build/rostos-update.bin" .
printf '# RostOS-Updates\n\nDieser Zweig enthält nur die neueste Version für den Update-Button in RostOS.\n\n```\n%s\n```\n' "$(cat update.txt)" > README.md
git add update.txt rostos-update.bin README.md
git -c user.name="Claude" -c user.email="noreply@anthropic.com" commit -qm "RostOS $(grep ^name= update.txt | cut -d= -f2-) (Build $(grep ^build= update.txt | cut -d= -f2))"
git push -q -f origin updates-neu:updates
git checkout -q main 2>/dev/null || git checkout -q -f main
git branch -D updates-neu -q
echo "veröffentlicht: $(grep ^build= "$SRC/build/update.txt")"
