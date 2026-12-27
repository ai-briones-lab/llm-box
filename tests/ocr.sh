#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# web/ocr.sh reads the words on scanned pages: in the agent's image, or where its programs are
# installed on this machine. Ends with "scan tests: ok", or "scan tests: not run (...)".
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd)
image=${LLM_BOX_TEST_IMAGE:-localhost/llm-box-agent}
need='command -v tesseract pdftoppm soffice python3 && tesseract --list-langs | grep -qx Latin'
all='t=$(mktemp -d); cp "$1/tests/ocr_scan.py" "$1/web/ocr.sh" "$t"; cd "$t" || exit 1
printf "Rechnung für Frau Müller\n\nLe bénéficiaire a reçu la pièce à Genève.\n\nTotale 1245,50 euro, più di lunedì.\n" > page.txt
soffice "-env:UserInstallation=file://$t/profile" --headless --convert-to pdf page.txt >/dev/null 2>&1
pdftoppm -r 150 -gray -singlefile page.pdf page
python3 ocr_scan.py scan.pdf page.pgm
said() { [ "$2" = "$3" ] || printf "%s: expected [%s], got [%s]\n" "$1" "$2" "$3"; }
out=$(bash ocr.sh scan.pdf "1 2 3 4" 9999 75 | tr "\f" "@")
said "upright, on its side and upside down" 3 "$(grep -c "bénéficiaire a reçu la pièce à Genève" <<<"$out")"
said "umlauts and amounts" 3 "$(grep -c "Totale 1245,50 euro, più di lunedì" <<<"$out")"
said "an empty page has no words" "@4 0" "$(grep "4 0$" <<<"$out")"
said "each page has its end" 4 "$(tr -cd "@" <<<"$out" | wc -c)"
said "enough letters end it" 1 "$(bash ocr.sh scan.pdf "1 2 3" 10 75 | tr -cd "\f" | wc -c)"
said "so does the clock, after a page" 1 "$(bash ocr.sh scan.pdf "1 2 3" 9999 0 | tr -cd "\f" | wc -c)"
said "a page that is not there" "9 FAILED" "$(bash ocr.sh scan.pdf 9 9999 75 | tr -d "\f")"
said "nothing is left behind" 0 "$(find "${TMPDIR:-/tmp}" -maxdepth 2 -name page.tsv 2>/dev/null | wc -l)"
cd /; rm -rf "${t:?}"'
if bash -c "$need" >/dev/null 2>&1; then
  out=$(bash -c "$all" tests "$here/.." 2>&1)
elif command -v podman >/dev/null && podman run --rm --network none "$image" bash -c "$need" >/dev/null 2>&1; then
  out=$(podman run --rm --network none -v "$here/..:/src:ro" -e HOME=/tmp "$image" bash -c "$all" tests /src 2>&1) || out+=' the container failed'
else
  echo "scan tests: not run (no image $image with tesseract here)"; exit 0
fi
[ -z "$out" ] || { printf '%s\nscan tests: failed\n' "$out"; exit 1; }
echo 'scan tests: ok'
