#!/bin/bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Tests of bin/card-speed with stand-ins for the cards and systemd (no root).
set -u
here=$(cd "$(dirname "$0")" && pwd)
t=$(mktemp -d) || exit 1; trap 'rm -rf "${t:?}"' EXIT
export CONF_DIR=$t/etc LLAMA_ROOT=$t/llama SYS_DRM=$t/drm LLM_BOX_CARDS_HELD=$t/held UNITS=$t/units LLM_BOX_CGROUPS=$t/cg LLM_BOX_CARD_REST=1 PATH=$t/bin:$PATH
mkdir -p "$t"/{etc,llama/current,drm,bin,units,cg/llama.service,drivers/amdgpu,drivers/i915}
trap '[ -z "${w:-}" ] || kill "$w" 2>/dev/null; rm -rf "${t:?}"' EXIT
printf '#!/bin/sh\necho "$*" >> %s/calls\n' "$t" > "$t/bin/systemctl"; chmod +x "$t/bin/systemctl"
echo vulkan > "$t/llama/current/.backend"
passed=0 failed=0
check() { if [ "$2" = "$3" ]; then passed=$((passed + 1)); else echo "FAIL $1: expected '$2', got '$3'"; failed=$((failed + 1)); fi; }
run() { out=$("$here/../bin/card-speed" "$@" 2>&1); code=$?; }
card() { # card N DRIVER BYTES [LEVEL]
  mkdir -p "$t/drm/card$1/device"; ln -sfn "$t/drivers/$2" "$t/drm/card$1/device/driver"
  echo "$3" > "$t/drm/card$1/device/mem_info_vram_total"
  [ -z "${4:-}" ] || echo "$4" > "$t/drm/card$1/device/power_dpm_force_performance_level"
}
level() { cat "$t/drm/card$1/device/power_dpm_force_performance_level"; }

unit=$t/units/llm-box-card-speed.service
used=0; work() { used=$((used + $1)); printf 'usage_usec %s\nuser_usec 1\n' "$used" > "$t/cg/llama.service/cpu.stat"; }
becomes() { local i; for i in $(seq 40); do : "$i"; [ "$(level 1)" != "$1" ] || return 0; sleep 0.1; done; return 1; }
start() { "$here/../bin/card-speed" watch > "$t/said" 2>&1 & w=$!; sleep 0.5; }
stop() { kill -KILL "$w"; wait "$w" 2>/dev/null; w=''; run release; } # as systemd does, also when it was killed
work 0

run watch; check 'no card at all: it ends, without an error' '0 No card here that this is for.' "$code $out"
run; check 'and the state says so' '0 1' "$code $(grep -c 'nothing is changed' <<<"$out")"

card 0 i915 17163091968 auto; card 1 amdgpu 17163091968 auto; card 2 amdgpu 536870912 auto; card 3 amdgpu 17163091968
start; sleep 0.7; check 'while the model rests the card chooses its clock' auto "$(level 1)"
work 9000; sleep 0.7; check 'a question about the state is no work' auto "$(level 1)"
work 9000000; becomes high; check 'an AMD card goes to full clock when the model works; Intel, the chip of a processor and a card without the setting are left alone' 'auto high auto no' \
  "$(level 0) $(level 1) $(level 2) $([ -e "$t/drm/card3/device/power_dpm_force_performance_level" ] || echo no)"
run; check 'the state says it' '1 1 1' "$(grep -c '^On: .*card-speed off' <<<"$out") $(grep -c 'card1: full clock$' <<<"$out") $(grep -c '^  card' <<<"$out")"
becomes auto; check 'some time after the answer the card chooses again' auto "$(level 1)"
work 9000000; becomes high; check 'the next answer has full clock again' high "$(level 1)"
stop; check 'killed while the model works: given back' '0 auto no' "$code $(level 1) $([ -e "$t/held" ] || echo no)"
run release; check 'once more does nothing' '0 ' "$code $out"

card 1 amdgpu 17163091968 manual; start; work 9000000; sleep 0.8; run; check 'a setting made by hand stays' 'manual 1' "$(level 1) $(grep -c 'set by hand to "manual"' <<<"$out")"; stop
card 1 amdgpu 17163091968 high; start; work 9000000; sleep 0.8; stop; check 'also full clock that somebody else set' high "$(level 1)"
card 1 amdgpu 17163091968 auto; start; work 9000000; becomes high; card 1 amdgpu 17163091968 low; stop; check 'and one made by hand meanwhile' low "$(level 1)"
card 1 amdgpu 17163091968 auto
if [ "$(id -u)" != 0 ]; then
  chmod 444 "$t/drm/card1/device/power_dpm_force_performance_level"; start; work 9000000; sleep 0.8
  check 'a card that refuses: said once, and it goes on' '1 auto yes' "$(grep -c 'left as it is' "$t/said") $(level 1) $(kill -0 "$w" && echo yes)"
  stop; chmod 644 "$t/drm/card1/device/power_dpm_force_performance_level"
fi

# Its service, as install.sh (refresh) and the person (on, off) set it.
run on; check 'not without llm-box' '1 1' "$code $(grep -c 'run install.sh first' <<<"$out")"
touch "$t/units/llama.service"; : > "$t/calls"; run refresh
check 'an install turns it on' '0 daemon-reload|enable llm-box-card-speed.service|is-active --quiet llama.service|restart llm-box-card-speed.service' "$code $(paste -sd'|' "$t/calls")"
check 'it stops with the model service, and gives the card back in any case' '1 1 1' \
  "$(grep -c '^PartOf=llama.service$' "$unit") $(grep -c '^ExecStopPost=/usr/local/lib/llm-box/card-speed release$' "$unit") $(grep -c '^Restart=on-failure$' "$unit")"
: > "$t/calls"; run off; check 'off: its service goes' '0 no 1 1' "$code $([ -e "$unit" ] || echo no) $(grep -c '^disable --now llm-box-card-speed.service$' "$t/calls") $(grep -c '^Off: .*card-speed on' <<<"$out")"
run refresh; check 'and an update leaves it off' no "$([ -e "$unit" ] || echo no)"
run on; check 'on: it is back' '0 yes' "$code $([ -e "$unit" ] && echo yes)"
for b in cuda cpu; do echo $b > "$t/llama/current/.backend"; run refresh; check "llama.cpp for $b: no service" '0 no' "$code $([ -e "$unit" ] || echo no)"; done
run fast; check 'another word is refused' 1 "$code"
echo "card-speed tests: $passed passed, $failed failed"
[ $failed = 0 ]
