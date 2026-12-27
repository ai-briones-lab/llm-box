#!/bin/bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Tests of bin/copies with stand-ins for systemd, the cards and the page (no root).
set -u
here=$(cd "$(dirname "$0")" && pwd)
t=$(mktemp -d); trap 'rm -rf "$t"' EXIT
export CONF_DIR=$t/etc UNITS=$t/units LLAMA_ROOT=$t/llama LLM_BOX_CONF=$t/conf PATH=$t/bin:$PATH
mkdir -p "$t/etc" "$t/units" "$t/llama/current" "$t/bin" "$t/checkout"
passed=0 failed=0
check() { if [ "$2" = "$3" ]; then passed=$((passed + 1)); else echo "FAIL $1: expected '$2', got '$3'"; failed=$((failed + 1)); fi; }
printf '#!/bin/sh\necho "$*" >> %s/calls\n' "$t" > "$t/bin/systemctl"
printf '#!/bin/sh\ncat %s/cards\n' "$t" > "$t/bin/nvidia-smi"
printf '#!/bin/sh\necho "page $*" >> %s/calls\n' "$t" > "$t/checkout/web.sh"
printf '#!/bin/sh\nexit 7\n' > "$t/bin/curl"
chmod +x "$t"/bin/* "$t/checkout/web.sh"; echo "CHECKOUT=$t/checkout" > "$t/conf"; touch "$t/units/llm-box-web.service"
run() { out=$("$here/../bin/copies" "$@" 2>&1); code=$?; }
cat > "$t/units/llama.service" <<'E'
[Unit]
Description=llama.cpp router (local models, 127.0.0.1:9931 only)

[Service]
User=llm
ExecStart=/opt/llama.cpp/current/llama serve --models-max 1 --host 127.0.0.1 --port 9931 --no-slots
E
echo cuda > "$t/llama/current/.backend"
echo 'NVIDIA GeForce RTX 2080 Ti, 11264 MiB' > "$t/cards"
run; check 'one card: said, nothing done' '0 1' "$code $(grep -c 'this box has 1 NVIDIA card' <<<"$out")"
run on; check 'one card: refused' '1 1 no' "$code $(grep -c 'a copy needs a card of its own' <<<"$out") $([ -e "$t/etc/copies" ] || echo no)"
echo 'NVIDIA GeForce RTX 2080 Ti, 11264 MiB' >> "$t/cards"; echo 'NVIDIA GeForce RTX 3060, 12288 MiB' >> "$t/cards"
run; check 'several: it says what copies would bring' 1 "$(grep -c 'answers 3 conversations at once.*llm-box copies on' <<<"$out")"
echo cpu > "$t/llama/current/.backend"; run on; check 'not without CUDA' 1 "$code"; echo cuda > "$t/llama/current/.backend"
: > "$t/calls"; run on
check 'on: a port for each further card' '0 9941,9942' "$code $(grep -v '^#' "$t/etc/copies" | paste -sd,)"
check 'each copy has its own card and port, the rest as the main one' \
  'Environment=CUDA_DEVICE_ORDER=PCI_BUS_ID CUDA_VISIBLE_DEVICES=%i|User=llm|ExecStart=/opt/llama.cpp/current/llama serve --models-max 1 --host 127.0.0.1 --port 994%i --no-slots' \
  "$(sed -n '/^\[Service\]/,$p' "$t/units/llama-copy@.service" | tail -n +2 | paste -sd'|')"
check 'the main one keeps the first card' 1 "$(grep -c 'CUDA_VISIBLE_DEVICES=0$' "$t/units/llama.service.d/copies.conf")"
check 'they run, then the page is told' 'restart llama.service|enable llama-copy@1.service|restart llama-copy@1.service|enable llama-copy@2.service|restart llama-copy@2.service|page copies' \
  "$(grep -v daemon-reload "$t/calls" | paste -sd'|')"
run; check 'the state names each card' 1 "$(grep -c 'card 2  NVIDIA GeForce RTX 3060, 12288 MiB .*does not answer' <<<"$out")"
sed -i 's/--no-slots/--no-slots --new-option/' "$t/units/llama.service"; run refresh
check 'an update of the main one reaches the copies' 1 "$(grep -c -- '--port 994%i --no-slots --new-option' "$t/units/llama-copy@.service")"
: > "$t/calls"; run refresh; check 'nothing changed: nothing restarts' '' "$(cat "$t/calls")"
: > "$t/calls"; run off
check 'off: all of it goes' "llama.service llm-box-web.service|disable --now llama-copy@1.service|disable --now llama-copy@2.service|restart llama.service|page copies" \
  "$(find "$t/units" -type f -printf '%f\n' | sort | paste -sd' ')|$(grep -v daemon-reload "$t/calls" | paste -sd'|')"
check 'and the list too' '' "$(ls "$t/etc")"
: > "$t/calls"; run refresh restart; check 'without copies an update does nothing' '' "$(cat "$t/calls")"
# Vulkan: two Radeon cards, with the processor's chip between them. The lines are as llama.cpp b13731
# writes them; the stand-in answers only when it is asked as bin/copies asks.
echo vulkan > "$t/llama/current/.backend"
# shellcheck disable=SC2016
printf '#!/bin/sh\n[ "$*" = "-lv 5 --list-devices" ] && cat %s/vulkan\n' "$t" > "$t/llama/current/llama-server"
chmod +x "$t/llama/current/llama-server"
listed() { # NUMBER UMA NAME MIB
  echo "0.00.051.443 D ggml_vulkan: $1 = $3 (radv) | uma: $2 | rebar: 1 | fp16: 1 | matrix cores: none" >> "$t/vulkan"
  echo "  Vulkan$1: $3 ($4 MiB, $4 MiB free)" >> "$t/vulkan"
}
wx='AMD Radeon Pro WX 9100 (RADV VEGA10)'
echo 'Available devices:' > "$t/vulkan"; listed 0 0 "$wx" 16368; listed 1 1 'AMD Radeon Graphics (RADV RAPHAEL_MENDOCINO)' 24000
run on; check 'Vulkan: the chip of the processor is no card for a copy' '1 1 no' "$code $(grep -c 'this box has 1 graphics card for Vulkan' <<<"$out") $([ -e "$t/etc/copies" ] || echo no)"
listed 2 0 "$wx" 16368
printf '[*]\nparallel = 1\ndevice = Vulkan0\n' > "$t/etc/models.ini"
run; check 'Vulkan: without copies it says that one card is used' 1 "$(grep -c 'of the 2 cards one model uses Vulkan0 only' <<<"$out")"
: > "$t/calls"; run on
check 'Vulkan on: ports and cards' '0 9941 Vulkan0 Vulkan2' "$code $(grep -v '^#' "$t/etc/copies" | paste -sd,) $(sed -n 's/^# Vulkan cards: //p' "$t/etc/copies")"
check 'Vulkan: the copy has the second real card, and nothing of CUDA' \
  'User=llm|ExecStart=/opt/llama.cpp/current/llama serve --models-max 1 --host 127.0.0.1 --port 994%i --no-slots --new-option --device Vulkan2' \
  "$(sed -n '/^\[Service\]/,$p' "$t/units/llama-copy@1.service" | tail -n +2 | paste -sd'|')"
check 'Vulkan: the main one is started as before, on the first card' \
  '[Service]|ExecStart=|ExecStart=/opt/llama.cpp/current/llama serve --models-max 1 --host 127.0.0.1 --port 9931 --no-slots --new-option --device Vulkan0' \
  "$(grep -v '^#' "$t/units/llama.service.d/copies.conf" | paste -sd'|')"
check 'Vulkan: they run, then the page is told' 'restart llama.service|enable llama-copy@1.service|restart llama-copy@1.service|page copies' \
  "$(grep -v daemon-reload "$t/calls" | paste -sd'|')"
run; check 'Vulkan: the state names the card' 1 "$(grep -c 'card 1  AMD Radeon Pro WX 9100 (RADV VEGA10), 16368 MiB .*does not answer' <<<"$out")"
: > "$t/calls"; run refresh; check 'Vulkan: nothing changed, nothing restarts' '' "$(cat "$t/calls")"
sed -i 's/--new-option/--newer/' "$t/units/llama.service"; run refresh
check 'Vulkan: an update reaches the main one and the copy' '1 1 restart llama.service|restart llama-copy@1.service' \
  "$(grep -c -- '--newer --device Vulkan0' "$t/units/llama.service.d/copies.conf") $(grep -c -- '--newer --device Vulkan2' "$t/units/llama-copy@1.service") $(grep -v daemon-reload "$t/calls" | paste -sd'|')"
echo cuda > "$t/llama/current/.backend"; run refresh restart
check 'llama.cpp for other cards: the copies go, and it says so' '1 llama.service llm-box-web.service models.ini' \
  "$(grep -c 'are turned off' <<<"$out") $(find "$t/units" -type f -printf '%f\n' | sort | paste -sd' ') $(ls "$t/etc")"
run maybe; check 'another word is refused' 1 "$code"
echo "copies tests: $passed passed, $failed failed"
[ $failed = 0 ]
