#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# What the real model makes of it, on a machine where llm-box runs and a model is loaded (llm-box load NAME).
#   sudo tests/model/model.sh [PART...]     parts: agent scan mail speed; about 20 minutes with qwen4
# What people use the chats for, only when named (about two hours together): translate data search pdf office,
#   and files nextcloud: questions to a library of 45 files (library.py), with the file and the page each answer stands on.
#   ONLY=WORDS: only the questions whose name holds them (files, nextcloud).
#   search asks the public search engines, with questions that are written in uses.mjs. ANSWERS=FOLDER keeps every answer.
# A model does not answer the same way twice: each question is asked three times (ROUNDS), and each part has a
# pass mark, made for qwen4 on a graphics card. Ends with "model tests: ok".
# The page tested is a copy of its own, with its own port, projects and containers: nothing of the installed one is
# touched, but both ask the same model, so people wait longer meanwhile. PAGE_BIN: another llm-box-web than the installed one,
# IMAGE_FILE: another agent's image (podman save localhost/llm-box-agent > FILE).
# THINKING=off, low, medium or high: the agent tasks with that thinking, instead of what the model starts with.
# Marks: at least SPEED=18 tokens a second, first word after FIRST=8 seconds alone and FIRST3=30 with three people.
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd)
repo=$(cd "$here/../.." && pwd)
user=llmbox home=/var/lib/llm-box-web image=localhost/llm-box-agent router=${LLAMA_BASE_URL:-http://127.0.0.1:9931}
ROUNDS=${ROUNDS:-3} SPEED=${SPEED:-18} FIRST=${FIRST:-8} FIRST3=${FIRST3:-30}
parts=("$@"); [ $# -gt 0 ] || parts=(agent scan mail speed)
stop() { echo "model tests: failed ($1)"; exit 1; }
[ "$(id -u)" = 0 ] || stop 'as root, please'
uid=$(id -u "$user" 2>/dev/null) || stop 'the page is not installed here: llm-box web'
LLM_BOX_MAIL_MODEL=$(curl -fs "$router/models" | jq -r '[.data[] | select(.status.value == "loaded") | .id][0] // empty')
[ -n "$LLM_BOX_MAIL_MODEL" ] || stop 'no model is loaded: llm-box load NAME'
export LLM_BOX_MAIL_MODEL LLAMA_BASE_URL=$router
echo "model: $LLM_BOX_MAIL_MODEL"

unit=llm-box-model-tests
D=$(mktemp -d /srv/lbm.XXXX)
as() { (cd "$D" && runuser -u "$user" -- env HOME="$home" XDG_RUNTIME_DIR="/run/user/$uid" "DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/$uid/bus" "$@"); }
clean() {
  systemctl stop "$unit" 2>/dev/null
  as "$D/podman" rm -f -a -t 0 >/dev/null 2>&1
  as podman unshare rm -rf "$D/store" "$D/projects" "$D/state" 2>/dev/null
  rm -rf "${D:?}" "/run/user/$uid/lbm"
}
trap clean EXIT
trap 'exit 1' INT TERM

page() { # the copy of the page, once
  [ -z "${PAGE:-}" ] || return 0
  local port
  printf '#!/bin/sh\nexec podman --root %s/store --runroot /run/user/%s/lbm --storage-driver overlay "$@"\n' "$D" "$uid" > "$D/podman"
  chmod 755 "$D" "$D/podman"
  mkdir "$D/projects" "$D/state" "$D/tests"
  cp "$here"/{agent,tasks,uses}.mjs "$here"/{papers,library}.py "$repo/tests/ocr_scan.py" "$D/tests"
  cp "${PAGE_BIN:-/usr/local/bin/llm-box-web}" "$D/llm-box-web"
  cat > "$D/tests/page.txt" <<'TEXT'
Atelier Dupont Sàrl                      Lausanne, 15 juillet 2026


Association Les Tilleuls
Chemin des Vignes 12
1095 Lutry

Facture 2026-207

Article                       Quantité       Montant CHF
--------------------------------------------------------
Tables pliantes                      6            148.50
Nappes blanches                     12             96.80
Tentes de jardin                     2            312.00
Rallonges électriques                5             57.35
Chaises de bois                     45            204.75
Lampes de table                      9             88.20
Transport aller et retour            1            265.60
Nettoyage                            1            111.40
--------------------------------------------------------
Total CHF                                       1'284.60

Payable jusqu'au 14 août 2026.
TEXT
  chown -R "$user:" "$D"
  if [ -n "${IMAGE_FILE:-}" ]; then as ./podman load -q < "$IMAGE_FILE"; else as sh -c "podman save $image 2>/dev/null | ./podman load -q"; fi >/dev/null || return 1
  case " ${parts[*]} " in *' search '*)
    local engine; engine=$(bash -c 'eval "$(grep -E "^SEARCH_(REPOSITORY|IMAGE)=" "$1")"; echo "$SEARCH_IMAGE"' _ "$repo/web.sh")
    as "$D/podman" pull -q "$engine" >/dev/null || return 1
    echo "image = $engine" > "$D/search"; chmod 644 "$D/search" ;;
  esac
  port=$(node -e 'const s = require("net").createServer().listen(0, "127.0.0.1", () => { console.log(s.address().port); s.close(); })')
  systemd-run -q --collect --unit="$unit" --uid="$user" --gid="$user" -p WorkingDirectory="$D" \
    --setenv=HOME="$home" --setenv=XDG_RUNTIME_DIR="/run/user/$uid" --setenv=DBUS_SESSION_BUS_ADDRESS="unix:path=/run/user/$uid/bus" \
    "$D/llm-box-web" --podman "$D/podman" --image "$image" --listen "127.0.0.1:$port" --projects "$D/projects" --state "$D/state" \
    --router "$router" --default-model "$LLM_BOX_MAIL_MODEL" --permissions "$D/permissions" --search-file "$D/search" --addresses-status "$D/addresses" || return 1
  PAGE=http://127.0.0.1:$port
  for _ in $(seq 100); do curl -fs -o /dev/null "$PAGE/login" && return 0; sleep 0.2; done
  journalctl -u "$unit" -n 20 --no-pager -o cat; return 1
}

# As root: the firewall lets the page's user reach nothing on this machine but the model.
agent() { page && PAGE=$PAGE DIR=$D node "$D/tests/tasks.mjs" agent "$ROUNDS"; }

scan() {
  page || return 1
  # shellcheck disable=SC2016 # for the shell in the container
  as "$D/podman" run --rm --network none -v "$D/tests:/t" -e HOME=/tmp "$image" sh -c 'cd /t && soffice --headless --convert-to pdf page.txt >/dev/null 2>&1 &&
    pdftoppm -r 150 -gray -singlefile page.pdf page && python3 ocr_scan.py scan.pdf page.pgm 1' || { echo 'FAIL the scan could not be made'; return 1; }
  PAGE=$PAGE DIR=$D SCAN=$D/tests/scan.pdf node "$D/tests/tasks.mjs" scan "$ROUNDS"
}

# Made-up papers, and a program that says what stands in a document the model made.
use() {
  page || return 1
  if [ ! -d "$D/tests/papers" ]; then
    install -d -o "$user" -g "$user" "$D/tests/papers" "$D/look.d"
    as "$D/podman" run --rm --network none -v "$D/tests:/t" -e HOME=/tmp "$image" python3 /t/papers.py make /t/papers || { echo 'FAIL the papers could not be made'; return 1; }
    cat > "$D/look" <<LOOK
#!/bin/sh
f=\$(basename "\$1"); cat "\$1" > "$D/look.d/\$f"; chmod 644 "$D/look.d/\$f"
cd "$D" && exec runuser -u $user -- env HOME=$home XDG_RUNTIME_DIR=/run/user/$uid DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/$uid/bus \\
  "$D/podman" run --rm --network none -v "$D/tests:/t:ro" -v "$D/look.d:/look:ro" -e HOME=/tmp "$image" python3 /t/papers.py look "/look/\$f"
LOOK
    chmod 700 "$D/look"
  fi
  [ "$1" != files ] || library || return 1
  local good=0
  PAGE=$PAGE DIR=$D node "$D/tests/uses.mjs" "$1" "$ROUNDS" || good=1
  [ -z "${ANSWERS:-}" ] || { mkdir -p "$ANSWERS"; cp "$D"/answers/"$1"-* "$ANSWERS/"; }
  return $good
}

library() { # the made-up files, once
  [ ! -d "$D/tests/library" ] || return 0
  page && install -d -o "$user" -g "$user" "$D/tests/library" &&
    as "$D/podman" run --rm --network none -v "$D/tests:/t" -e HOME=/tmp "$image" python3 /t/library.py make /t/library || { echo 'FAIL the library could not be made'; return 1; }
}

# The program itself, with a stand-in for the Nextcloud.
nextcloud() {
  library || return 1
  if ! command -v pdftotext >/dev/null; then # install.sh brings it; an older box takes the one of the agent's image
    mkdir "$D/bin"
    cat > "$D/bin/pdftotext" <<PDF
#!/bin/sh
# pdftotext -q -layout -enc UTF-8 FILE -
exec < "\$5"
cd "$D" && exec runuser -u $user -- env HOME=$home XDG_RUNTIME_DIR=/run/user/$uid DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/$uid/bus \\
  "$D/podman" run --rm -i --network none "$image" pdftotext -q -layout -enc UTF-8 - -
PDF
    chmod 755 "$D/bin/pdftotext"
  fi
  PATH=$PATH:$D/bin python3 "$here/nextcloud.py" "$D/tests/library" "$ROUNDS" ${ONLY:+"$ONLY"}
}

mail() { python3 "$here/mails.py" "$ROUNDS"; }

# The table of "llm-box load-test 1 3": the slowest first word of a line, and its writing speed.
speed() {
  local n said bad=0
  for n in $(seq "$ROUNDS"); do
    said=$("$repo/loadtest.sh" 1 3) || { printf '%s\nFAIL speed: the load test broke off\n' "$said"; return 1; }
    awk -v n="$n" -v speed="$SPEED" -v first="$FIRST" -v first3="$FIRST3" '
      /tokens\/s/ { gsub(/[\/s]/, " "); people = $1; slowest = $3; rate = $6
        good = slowest <= (people == 1 ? first : first3) && (people > 1 || rate >= speed)
        if (!good) bad = 1
        printf "%s speed, round %d, %d at once: first word %s s, %s tokens a second each\n", good ? "ok  " : "FAIL", n, people, slowest, rate; seen++ }
      END { exit bad || seen != 2 }' <<<"$said" || { bad=1; printf '%s\n' "$said"; }
  done
  return $bad
}

bad=0
for p in "${parts[@]}"; do
  case $p in agent|scan|mail|speed|translate|data|search|pdf|office|files|nextcloud) ;; *) stop "there is no part $p" ;; esac
  case $p in agent|scan|mail|speed|nextcloud) "$p" ;; *) use "$p" ;; esac || bad=1
done
if [ $bad = 0 ]; then echo 'model tests: ok'; else echo 'model tests: failed'; exit 1; fi
