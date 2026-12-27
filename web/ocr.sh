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
letters=0
for n in $2; do
  rm -f "$t"/*
  # The long side is always 2400 points, about 200 a inch on A4: larger was slower and read noisy
  # scans worse, and a page said to be metres wide takes no more memory than any other.
  # --psm 1: also finds out whether the page lies on its side or upside down.
  if pdftoppm -scale-to 2400 -gray -f "$n" -l "$n" "$1" 2>/dev/null \
    | timeout 90 tesseract - "$t/page" -l Latin --psm 1 --dpi 200 \
      -c preserve_interword_spaces=1 -c page_separator= txt tsv >/dev/null 2>&1 \
    && [ -f "$t/page.txt" ]; then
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
