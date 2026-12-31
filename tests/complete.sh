#!/bin/bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Tests of bin/complete with stand-ins for systemd and the model (no root). In a real editor: tests/editor/editor.sh
set -u
here=$(cd "$(dirname "$0")" && pwd)
t=$(mktemp -d) || exit 1; trap 'rm -rf "${t:?}"' EXIT
export CONF_DIR=$t/etc UNITS=$t/units LLM_BOX_COMPLETE_DIR=$t/opt/complete TRIES=1 PATH=$t/bin:$PATH
export LLM_BOX_COMPLETE_MODEL=file://$t/model LLM_BOX_COMPLETE_URL=file://$t
mkdir -p "$t"/{etc,units,bin,opt}; echo weights > "$t/model"
LLM_BOX_COMPLETE_SUM=$(sha256sum "$t/model" | cut -d' ' -f1); export LLM_BOX_COMPLETE_SUM
printf '#!/bin/sh\necho "$*" >> %s/calls\n' "$t" > "$t/bin/systemctl"; chmod +x "$t/bin/systemctl"
passed=0 failed=0
check() { if [ "$2" = "$3" ]; then passed=$((passed + 1)); else echo "FAIL $1: expected '$2', got '$3'"; failed=$((failed + 1)); fi; }
run() { out=$("$here/../bin/complete" "$@" 2>&1); code=$?; }
unit=$t/units/llm-box-complete.service

run; check 'off at first' '0 1' "$code $(grep -c 'is off.*llm-box complete on' <<<"$out")"
run on; check 'not without llm-box' '1 1' "$code $(grep -c 'run install.sh first' <<<"$out")"
cat > "$t/units/llama.service" <<'U'
[Service]
User=llm
SupplementaryGroups=video render 
ExecStartPre=+-/bin/sh -c 'nvidia-modprobe -u -c=0'
ExecStart=/opt/llama.cpp/current/llama serve --models-preset /etc/llm-box/models.ini --port 9931
U
printf '[*]\ndevice = Vulkan1\n[qwen4]\ndevice = Vulkan7\n' > "$t/etc/models.ini"
LLM_BOX_COMPLETE_SUM=other run on
check 'another file than the expected one is refused, and nothing stays' '1 1 ' "$code $(grep -c 'nothing is installed' <<<"$out") $(ls "$t/opt" "$t/units" | grep complete)"
: > "$t/infill"; : > "$t/calls"; run on
check 'on: the model is there and the service runs' '0 weights daemon-reload|enable llm-box-complete.service|restart llm-box-complete.service' \
  "$code $(cat "$t/opt/complete/model.gguf") $(paste -sd'|' "$t/calls")"
check 'it says so, and what comes next' '1 1' "$(grep -c 'completion is on' <<<"$out") $(grep -c 'llm-box complete emacs' <<<"$out")"
check 'only this machine reaches it' '--host 127.0.0.1 --port 9934' "$(grep -o -- '--host [^ ]* --port [0-9]*' "$unit")"
check 'web pages cannot ask it' 1 "$(grep -c -- '--cors-origins localhost' "$unit")"
check 'it reaches the card as the main model does' '1 1 1' \
  "$(grep -c '^SupplementaryGroups=video render' "$unit") $(grep -c '^ExecStartPre=.*nvidia-modprobe' "$unit") $(grep -c -- ' --device Vulkan1 ' "$unit")"
rm "$t/infill"; run; check 'on, but silent: said' '1 1' "$code $(grep -c 'does not answer' <<<"$out")"
sed -i 's|/opt/llama.cpp/current|/opt/new|' "$t/units/llama.service"; : > "$t/calls"; run refresh
check 'an update reaches it' '1 1' "$(grep -c '^ExecStart=/opt/new/llama-server -m' "$unit") $(grep -c '^restart' "$t/calls")"
run off; check 'off: all of it goes' '0 ' "$code $(ls "$t/opt" "$t/units" | grep complete)"
: > "$t/calls"; run refresh; check 'off, an update does nothing' '0 ' "$code $(cat "$t/calls")"
run frobnicate; check 'anything else is refused' 1 "$code"
echo "complete tests: $passed passed, $failed failed"
[ $failed = 0 ]
