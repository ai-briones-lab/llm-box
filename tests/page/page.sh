#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# The page in a real browser (Chromium), with the real server, containers and Pi, and a stand-in model that
# does what the message says (tests/page/model.mjs). What it does and looks at: tests/page/page.mjs.
#   tests/page/page.sh [GROUP...]    groups: signin project history backup chat people voice mail looks
# Ends with "page tests: ok", or "page tests: not run (...)" where something it needs is missing: Chromium,
# Node 22, Podman and the agent's image (LLM_BOX_TEST_IMAGE, or localhost/llm-box-agent, made from web/Containerfile).
# KEEP=1 leaves its folder, with the pictures and logs. The containers live in a store of their own: nothing of an
# llm-box installed here is seen or touched. PAGE_BIN: a built llm-box-web, instead of building one.
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd)
repo=$(cd "$here/../.." && pwd)
image=${LLM_BOX_TEST_IMAGE:-localhost/llm-box-agent} mailbox=localhost/llm-box-fake-mailbox
not_run() { echo "page tests: not run ($1)"; exit 0; }
command -v "${CHROMIUM:=chromium}" >/dev/null || not_run 'no Chromium here'
export CHROMIUM
node -e 'process.exit(typeof WebSocket === "function" ? 0 : 1)' 2>/dev/null || not_run 'no Node 22 here'
podman image exists "$image" 2>/dev/null || not_run "no image $image here: podman build -t llm-box-agent web"

bin=${PAGE_BIN:-$repo/web/target/page/llm-box-web}
if [ -z "${PAGE_BIN:-}" ]; then
  # Optimised (a debug build takes seconds for a password), but quick to build again.
  (cd "$repo/web" && cargo build -q --locked --profile page --config 'profile.page.inherits="release"' --config 'profile.page.lto=false' \
    --config 'profile.page.opt-level=1' --config 'profile.page.incremental=true' --config 'profile.page.codegen-units=16') || { echo 'page tests: failed (the server does not build)'; exit 1; }
fi

# The store stays between runs, so that the images are copied into it once (a minute); one run at a time has it.
S=${XDG_CACHE_HOME:-$HOME/.cache}/llm-box-page
mkdir -p "$S"
exec 9> "$S/lock"
flock -n 9 || { echo 'waiting for another run of these tests on this machine'; flock -w 600 9; } || { echo 'page tests: failed (another run holds the store for 10 minutes)'; exit 1; }
# Short: the path of a Unix socket in it may have 107 characters.
D=$(mktemp -d /tmp/lbp.XXXX) pids=()
driver='--storage-driver overlay'  # whatever the machine's own store uses: with vfs each container is a copy of the image
printf '#!/bin/sh\nexec podman --root %s/store --runroot /tmp/llm-box-page-%s %s "$@" 9>&-\n' "$S" "$(id -u)" "$driver" > "$D/podman"
chmod +x "$D/podman"
bring() { # bring IMAGE: into the store, unless this very one is there
  local want
  want=$(podman image inspect -f '{{.Id}}' "$1")
  [ "$("$D/podman" image inspect -f '{{.Id}}' "$1" 2>/dev/null)" = "$want" ] && return
  echo "copying $1 into the store of the tests (once)"
  podman save "$1" 2>/dev/null | "$D/podman" load -q >/dev/null && "$D/podman" image prune -f >/dev/null
}
clean() {
  [ ${#pids[@]} = 0 ] || kill "${pids[@]}" 2>/dev/null
  wait 2>/dev/null
  "$D/podman" rm -f -a -t 0 >/dev/null 2>&1
  if [ -n "${KEEP:-}" ]; then echo "kept: $D"; else podman unshare rm -rf "${D:?}"; fi
}
trap clean EXIT
trap 'exit 1' INT TERM
"$D/podman" rm -f -a -t 0 >/dev/null 2>&1  # left by a run that was cut off
bring "$image" || { echo 'page tests: failed (the image could not be copied)'; exit 1; }
port() { node -e 'const s = require("net").createServer().listen(0, "127.0.0.1", () => { console.log(s.address().port); s.close(); })'; }

model=$(port) web=$(port)
node "$here/model.mjs" "$model" 9>&- > "$D/model.log" 2>&1 & pids+=($!)
mkdir "$D/projects" "$D/state" "$D/shots" "$D/voice" "$D/complete"
touch "$D/voice/ready" "$D/complete/model.gguf"
echo box.test > "$D/names"
# What the browser's microphone hears: a tone of 1000 Hz, half a second on and a quarter off.
python3 -c 'import array, math, sys, wave
w = wave.open(sys.argv[1], "wb"); w.setnchannels(1); w.setsampwidth(2); w.setframerate(48000)
w.writeframes(array.array("h", (int(12000 * math.sin(i * math.tau / 48)) if i % 36000 < 24000 else 0 for i in range(144000))).tobytes())' "$D/tone.wav"
printf 'demo\ndemopass1\n' | "$bin" --state "$D/state" set-account >/dev/null || exit 1
printf 'berta\nbertapass1\n' | "$bin" --state "$D/state" add-account >/dev/null || exit 1
# Every file of the machine's own is replaced by one of the test, or by one that is not there.
LLM_BOX_MAIL_PLAIN=1 "$bin" --runtime podman --podman "$D/podman" --image "$image" --listen "127.0.0.1:$web" --projects "$D/projects" --state "$D/state" \
  --router "http://127.0.0.1:$model" --default-model stand-in --permissions "$D/permissions" --people "$D/people" --names "$D/names" \
  --search-file "$D/search" --addresses-status "$D/addresses" --https-dir "$D/https" --mail-program "$repo/bin/mail" --voice-program "$here/voice.py" --voice-dir "$D/voice" \
  --complete-dir "$D/complete" --complete-url "http://127.0.0.1:$model" > "$D/web.log" 2>&1 9>&- & pids+=($!)

mail=''
if podman image exists $mailbox; then
  bring $mailbox
  mail=$(port)
  "$D/podman" run -d --rm --name mailbox --tmpfs /mail:mode=1777 -p "127.0.0.1:$mail:143" $mailbox >/dev/null 2>&1
  for _ in $(seq 40); do python3 "$repo/tests/mailbox/mails.py" 127.0.0.1 "$mail" >/dev/null 2>&1 && break; sleep 0.5; done
fi
for _ in $(seq 50); do curl -fs -o /dev/null "http://127.0.0.1:$web/login" && break; sleep 0.2; done

if PAGE="http://127.0.0.1:$web" MAIL_PORT=$mail DIR=$D node "$here/page.mjs" "$@"; then
  # Not a word of it is a failure, but it does not pass either.
  [ -n "$mail" ] || echo 'skip the mail group: no mailbox here (MAIL_TEST_BUILD=1 tests/mail.sh builds one)'
  echo 'page tests: ok'
else
  echo '-- the last lines of the server:'; tail -15 "$D/web.log"
  mkdir -p "$repo/web/target/page-shots" && cp "$D"/shots/failed-* "$repo/web/target/page-shots/" 2>/dev/null && echo "pictures: $repo/web/target/page-shots"
  echo 'page tests: failed'; exit 1
fi
