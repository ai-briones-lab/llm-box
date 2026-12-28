# SPDX-License-Identifier: GPL-3.0-or-later
#
# The words on scanned pages of a PDF, read with tesseract in the container of the chat that asks
# (chatfiles.rs). $1 is the file, $2 the pages, $3 the letters that are enough, $4 the seconds
# after which no further page is begun.
# Written for each page: its number, how sure tesseract is of its words (0 to 100, or FAILED),
# the text, a form feed. A page that was not begun is not there.
command -v tesseract >/dev/null && command -v pdftoppm >/dev/null || { echo MISSING; exit; }
data=$(tesseract --list-langs 2>/dev/null)
grep -qx Latin <<<"$data" && grep -qx osd <<<"$data" || { echo MISSING; exit; }
# One processor is what a chat has: more threads only take turns on it.
export OMP_THREAD_LIMIT=1
t=$(mktemp -d) || exit 1
trap 'rm -rf "$t"' EXIT
# read_as SECONDS NAME MODE PICTURE: NAME.txt and NAME.tsv; prints the letters of the words tesseract is sure of.
read_as() {
  timeout "$1" tesseract "$4" "$t/$2" -l Latin --psm "$3" --dpi 200 -c preserve_interword_spaces=1 -c page_separator= txt tsv >/dev/null 2>&1 || { echo 0; return 1; }
  awk -F '\t' '$1 == 5 && $11 >= 60 { l += length($12) } END { print l + 0 }' "$t/$2.tsv"
}
# turn DEGREES IN OUT: the picture (a grey PGM) turned to the right.
turn() {
  python3 -I -c '
import sys
_, size, _, dots = open(sys.argv[2], "rb").read().split(b"\n", 3)
w, h = map(int, size.split())
if sys.argv[1] == "180": dots = dots[::-1]
else:
    lines = [dots[x::w][::-1] for x in range(w)] if sys.argv[1] == "90" else [dots[x::w] for x in reversed(range(w))]
    dots, w, h = b"".join(lines), h, w
open(sys.argv[3], "wb").write(b"P5\n%d %d\n255\n" % (w, h) + dots)' "$@"
}
letters=0
for n in $2; do
  rm -f "$t"/*
  begun=$SECONDS
  # The long side is always 2400 points, about 200 a inch on A4: larger was slower and read noisy
  # scans worse, and a page said to be metres wide takes no more memory than any other.
  # --psm 1: also finds out whether the page lies on its side or upside down.
  if pdftoppm -scale-to 2400 -gray -singlefile -f "$n" -l "$n" "$1" "$t/scan" 2>/dev/null \
    && sure1=$(read_as 90 page 1 "$t/scan.pgm") && [ -f "$t/page.txt" ]; then
    # On an invoice it can take the columns of numbers for a picture and leave them out. So a page with
    # few words is read again line by line (--psm 4), turned upright first when it has to be, and the
    # reading with more in it counts. A full page is text, whose columns a reading by lines would mix.
    # Only after a quick first reading: with the second one the page still takes no longer than a slow first one.
    if [ "$sure1" -gt 0 ] && [ "$sure1" -lt 1200 ] && [ $((SECONDS - begun)) -lt 15 ]; then
      sure4=$(read_as 30 lines 4 "$t/scan.pgm")
      if [ $((sure4 * 2)) -lt "$sure1" ]; then
        by=$(timeout 10 tesseract "$t/scan.pgm" - --psm 0 -l osd 2>/dev/null | sed -n 's/^Rotate: //p')
        case $by in 90|180|270) turn "$by" "$t/scan.pgm" "$t/turned.pgm" && sure4=$(read_as 30 lines 4 "$t/turned.pgm") ;; esac
      fi
      if [ $((sure4 * 100)) -gt $((sure1 * 105)) ]; then mv "$t/lines.txt" "$t/page.txt"; mv "$t/lines.tsv" "$t/page.tsv"; fi
    fi
    # Each word (level 5) counts as much as it is long.
    sure=$(awk -F '\t' '$1 == 5 && $11 >= 0 { l = length($12); s += $11 * l; w += l } END { printf "%d", w ? s / w : 0 }' "$t/page.tsv")
    printf '%s %s\n' "$n" "$sure"
    tr -d '\f' < "$t/page.txt"
    letters=$((letters + $(wc -m < "$t/page.txt")))
  else
    printf '%s FAILED\n' "$n"
  fi
  printf '\f'
  [ "$letters" -lt "$3" ] && [ "$SECONDS" -lt "$4" ] || break
done
