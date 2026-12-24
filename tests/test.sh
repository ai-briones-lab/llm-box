#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# tests/test.sh            choices of install.sh and bin/model, report.sh, llm-box, vpn, web.sh and its helper; the web server with cargo (no root)
# LLAMA_BIN=/path/to/llama tests/test.sh
#                          also drives llm-box get, load, ask... against a real router with a 0.5 GB model
set -euo pipefail
cd "$(dirname "$0")/.."
. ./install.sh

failed=0
check() { # check DESCRIPTION EXPECTED ACTUAL
  if [ "$2" = "$3" ]; then echo "ok   $1"; else echo "FAIL $1: expected '$2', got '$3'"; failed=1; fi
}

check '32 GB RAM + 8 GB card takes the 4-bit quant' 'UD-Q4_K_XL 36.2' "$(pick_qwen4_quant 32 8)"
check '24 GB RAM + 8 GB card still takes it'        'UD-Q4_K_XL 36.2' "$(pick_qwen4_quant 24 8)"
check '16 GB RAM + 8 GB card takes the 3-bit quant' 'UD-IQ3_XXS 28.7' "$(pick_qwen4_quant 16 8)"
check '16 GB RAM without a card'                    'UD-IQ2_XXS 23.4' "$(pick_qwen4_quant 16 0)"
check 'too little memory: no size fits' '' "$(pick_qwen4_quant 8 8)"
check '64 GB RAM does not go above the 4-bit quant' 'UD-Q4_K_XL 36.2' "$(pick_qwen4_quant 64 8)"

check '31 GB RAM + 16 GB card takes the 4-bit quant' 'UD-Q4_K_XL 36.2' "$(pick_qwen4_quant 31 16)"

# refresh_web_firewall with a stand-in web.sh: only an installed page has a table to bring up to date.
ft=$(mktemp -d); printf '#!/bin/bash\necho "web.sh $*" >> %s/calls\n' "$ft" > "$ft/web.sh"; chmod +x "$ft/web.sh"
check 'without the page, the install leaves the firewall alone' '' "$(HERE=$ft CONF_DIR=$ft; refresh_web_firewall; cat "$ft/calls" 2>/dev/null)"
touch "$ft/web-firewall.nft"
check 'with the page, the install (so llm-box update) brings its firewall table up to date' 'web.sh firewall' "$(HERE=$ft CONF_DIR=$ft; refresh_web_firewall; cat "$ft/calls")"
rm -rf "$ft"

# "model" is not a command any more: it is installed beside the commands, and an old one is removed.
mc=$(mktemp -d); mkdir "$mc/bin"; cp bin/model "$mc/bin/model"; echo '#!/bin/sh' > "$mc/bin/other"
mkdir "$mc/sbin"; cp bin/vpn "$mc/sbin/vpn"; cp bin/agent-shell "$mc/bin/agent-shell"
(BIN_DIR=$mc/bin SBIN_DIR=$mc/sbin LIB_DIR=$mc/lib; install_model_script; remove_old_commands)
check 'the install puts the scripts beside the commands and removes the old commands' 'lib/agent-shell lib/model lib/vpn: bin/other' \
  "$(cd "$mc" && echo "$(echo lib/*): $(echo bin/*)$(ls sbin)")"
cp bin/llm-box "$mc/bin/llm-box"; printf '#!/bin/sh\necho "model $*"\n' > "$mc/lib/model"
check 'llm-box list finds it there' 'model list' "$(LLM_BOX_LIB=$mc/lib LLM_BOX_CONF=$mc/none "$mc/bin/llm-box" list)"
check 'llm-box get --help asks for the help on models' 'model help' "$(LLM_BOX_LIB=$mc/lib LLM_BOX_CONF=$mc/none "$mc/bin/llm-box" get --help)"
check 'llm-box help lists every command' 'agent app ask get help key list load password permissions reload report rm search status unload update vpn web' \
  "$(bash bin/llm-box help | sed -n 's/^  llm-box \([a-z][a-z]*\).*/\1/p' | sort -u | paste -sd' ')"
check 'llm-box search takes on, off or status and nothing else' 'llm-box: say on, off or status: llm-box search on, llm-box search off, llm-box search status' \
  "$(LLM_BOX_CONF=$mc/none bash bin/llm-box search maybe 2>&1)"
check 'an unknown command names the help' "llm-box: no command 'frobnicate'. Every command: llm-box help" "$(LLM_BOX_CONF=$mc/none bash bin/llm-box frobnicate 2>&1)"
echo 'someone else' > "$mc/bin/model"; (BIN_DIR=$mc/bin SBIN_DIR=$mc/sbin LIB_DIR=$mc/lib; remove_old_commands)
check 'a model command that is not ours stays' 1 "$(ls "$mc/bin/model" | wc -l)"
rm -rf "$mc"

drm=$(mktemp -d); mkdir -p "$drm/card0/device" "$drm/card1/device"
echo 17163091968 > "$drm/card1/device/mem_info_vram_total"
check 'the memory of an AMD card is read from the kernel driver' 16 "$(PATH=/nonexistent:$PATH SYS_DRM=$drm gpu_vram_gb)"
check 'no readable card gives nothing' '' "$(SYS_DRM=$drm/none gpu_vram_gb)"
rm -rf "$drm"

# enrol_dkms_key with a stand-in mokutil that logs its calls.
kt=$(mktemp -d); mkdir "$kt/bin" "$kt/efi"; echo key > "$kt/mok.pub"
printf '#!/bin/bash\necho "$*" >> %s/calls\n[ "$1" = --test-key ] && cat %s/enrolled 2>/dev/null\nexit 0\n' "$kt" "$kt" > "$kt/bin/mokutil"; chmod +x "$kt/bin/mokutil"
enrol() { (PATH=$kt/bin:$PATH EFIVARS=$kt/efi DKMS_KEY=$kt/mok.pub; tty=$1; interactive() { [ "$tty" = yes ]; }
  apt_install() { :; }; enrol_dkms_key >/dev/null 2>&1; echo "${KEY_STATE:-none}"); }
check 'without Secure Boot no key is enrolled' 'none' "$(enrol yes; cat "$kt/calls" 2>/dev/null)"
printf '\x07\x00\x00\x00\x01' > "$kt/efi/SecureBoot-8be4df61-93ca-11d2-aa0d-00e098032b8c"
check 'with Secure Boot the key is queued for the next boot' "queued|--import $kt/mok.pub" "$(enrol yes)|$(grep import "$kt/calls")"
rm -f "$kt/calls"
check 'without a terminal it says to run mokutil by hand' 'manual|' "$(enrol no)|$(grep import "$kt/calls" || true)"
echo "$kt/mok.pub is already enrolled" > "$kt/enrolled"; rm -f "$kt/calls"
check 'a key already enrolled is left alone' 'none|' "$(enrol yes)|$(grep import "$kt/calls" || true)"
rm "$kt/mok.pub" "$kt/enrolled"
check 'a missing key is reported' 'missing' "$(enrol yes)"
rm -rf "$kt"

# Which build of llama.cpp a machine gets, from what lspci shows.
backend_for() { (lines=$1; lspci() { printf "%b\n" "$lines"; }; detect_backend); }
check 'an NVIDIA card gets CUDA, even next to an Intel chip' cuda "$(backend_for '00:02.0 VGA compatible controller: Intel Corporation CometLake-S GT2 [UHD Graphics 630]\n01:00.0 VGA compatible controller: NVIDIA Corporation GA102 [GeForce RTX 3080]')"
check 'a Radeon gets Vulkan' vulkan "$(backend_for '03:00.0 VGA compatible controller: Advanced Micro Devices, Inc. [AMD/ATI] Vega 10 XTX [Radeon Pro WX 9100]')"
check 'an Intel Arc card gets Vulkan' vulkan "$(backend_for '03:00.0 VGA compatible controller: Intel Corporation DG2 [Arc A770]')"
check 'the Intel chip of the processor alone gets the CPU build' cpu "$(backend_for '00:02.0 VGA compatible controller: Intel Corporation Alder Lake-P GT2 [Iris Xe Graphics]')"
check 'a server display chip gets the CPU build' cpu "$(backend_for '02:00.0 VGA compatible controller: ASPEED Technology, Inc. ASPEED Graphics Family')"
check 'no display at all gets the CPU build' cpu "$(backend_for '')"

# llm-box get qwen4 chooses the size; llm-box list says what fits. Stand-ins for the machine.
mt=$(mktemp -d); mkdir -p "$mt/llama/current"
printf 'version = 1\n[*]\nparallel = 1\n' > "$mt/models.ini"
in_model() { # in_model BACKEND RAM CARD_READ COMMAND...: runs a function of bin/model on $mt
  local backend=$1 ram=$2 read_card=$3; shift 3
  echo "$backend" > "$mt/llama/current/.backend"
  (LLAMA_ROOT=$mt/llama INI=$mt/models.ini RAM_GB=$ram VRAM_GB=''
   gpu_vram_gb() { echo "$read_card"; }; api() { :; }; "$@") 2>&1
}
hf_repo() { grep '^hf-repo' "$mt/models.ini" | paste -sd' '; }
check 'a 10 GB card cannot hold even the smallest Qwen 4 alone' 'card + RAM' "$(runs_on 11.9 32 10)"
check 'a 24 GB card holds the 4-bit-XS one alone' 'card' "$(runs_on 20.5 32 24)"
check 'without a card it runs on the processor' 'processor + RAM' "$(runs_on 11.9 32 0)"
check 'too big is said' 'too big' "$(runs_on 24.7 16 0)"
in_model cuda 32 10 choose_qwen4 qwen4 >/dev/null
check 'get qwen4 writes the largest size that fits' "hf-repo = $QWEN4_REPO:UD-Q4_K_XL" "$(hf_repo)"
check 'and keeps the settings that were there' 1 "$(grep -c '^parallel = 1' "$mt/models.ini")"
before=$(md5sum < "$mt/models.ini")
in_model cuda 8 10 choose_qwen4 qwen4 >/dev/null
check 'a size already chosen is kept' "$before" "$(md5sum < "$mt/models.ini")"
in_model cuda 32 10 choose_qwen4 qwen4:UD-IQ2_XXS >/dev/null
check 'get qwen4:SIZE changes the size in the same section' "hf-repo = $QWEN4_REPO:UD-IQ2_XXS|1|1" \
  "$(hf_repo)|$(grep -c '^\[qwen4\]' "$mt/models.ini")|$(grep -c '^c = 32768' "$mt/models.ini")"
check 'an unknown size is refused' 1 "$(in_model cuda 32 10 choose_qwen4 qwen4:Q9 | grep -c 'has no size Q9')"
check 'the table marks the size in use and the largest that fits' 'card + RAM largest Qwen 4 that fits|card + RAM in use' \
  "$(in_model cuda 32 10 catalogue_table | awk '/qwen4:UD-Q4_K_XL|qwen4:UD-IQ2_XXS/ {$1 = $2 = $3 = $4 = $5 = ""; sub(/^ +/, ""); print}' | paste -sd'|')"
check 'the CPU build counts no card' 1 "$(in_model cpu 32 10 catalogue_table | grep -c 'no graphics card in use')"
printf 'version = 1\n[*]\n' > "$mt/models.ini"
check 'an unreadable card stops the automatic choice' 1 "$(in_model cuda 32 '' choose_qwen4 qwen4 | grep -c 'driver not working')"
in_model cuda 32 '' choose_qwen4 qwen4:UD-IQ3_XXS >/dev/null
check 'but a size can still be given' "hf-repo = $QWEN4_REPO:UD-IQ3_XXS" "$(hf_repo)"
printf 'version = 1\n[*]\n' > "$mt/models.ini"
check 'a machine too small for Qwen 4 is told so' 1 "$(in_model cpu 8 '' choose_qwen4 qwen4 | grep -c 'no size of Qwen 4 fits')"
check 'and nothing is written' '' "$(hf_repo)"
printf 'version = 1\n[*]\n' > "$mt/models.ini"
check 'LFM is refused where it does not fit' '1|0' \
  "$(in_model cpu 16 '' add_other lfm2.5-24b-a2b | grep -c 'does not fit')|$(grep -c '^\[lfm' "$mt/models.ini")"
in_model cpu 32 '' add_other lfm2.5-24b-a2b >/dev/null; in_model cpu 32 '' add_other lfm2.5-24b-a2b >/dev/null
check 'get lfm2.5-24b-a2b adds its section once, with thinking cut' '1|1|hf-repo = LiquidAI/LFM2.5-24B-A2B-GGUF:Q4_K_M' \
  "$(grep -c '^\[lfm2.5-24b-a2b\]' "$mt/models.ini")|$(grep -c '^reasoning-budget = 0' "$mt/models.ini")|$(hf_repo)"
check 'the table shows LFM on the processor, added' 1 "$(in_model cpu 32 '' catalogue_table | grep -c '^  lfm2.5-24b-a2b .*processor + RAM *added; fast without a card')"
check 'a name outside the catalogue is left to the router' '' "$(in_model cpu 32 '' add_other other/repo:Q4)"
check 'without a card the agent starts on LFM' lfm2.5-24b-a2b "$(BACKEND=cpu RAM_GB=32; default_model)"
check 'unless LFM does not fit' qwen4 "$(BACKEND=cpu RAM_GB=16; default_model)"
check 'with a card the agent starts on Qwen 4' qwen4 "$(BACKEND=cuda RAM_GB=64; default_model)"
check 'a machine of 8 GB without a card starts on Qwen3.5 4B' qwen3.5-4b "$(BACKEND=cpu RAM_GB=8; default_model)"
check 'a smaller one on SmolLM3' smollm3-3b "$(BACKEND=cpu RAM_GB=7; default_model)"
check 'between them, Qwen 4 on the processor' qwen4 "$(BACKEND=cpu RAM_GB=17; default_model)"
same=yes
while read -r name repo _; do
  [ "$(other_section "$name" | sed -n 's/^hf-repo = //p')" = "$repo" ] || { same="no: $name"; break; }
done <<<"$OTHER_MODELS"
check 'every model of the list has its settings, with the same file' yes "$same"
check 'the page marks the chat only models of the list' "$(awk '/chat only/ {print $1}' <<<"$OTHER_MODELS" | sort | paste -sd' ')" \
  "$(sed -n '/^const CHAT_ONLY/,/;$/p' web/src/llama.rs | grep -oE '"[^"]+"' | tr -d '"' | grep -Fxf <(awk '{print $1}' <<<"$OTHER_MODELS") | sort | paste -sd' ')"
printf 'version = 1\n[*]\n' > "$mt/models.ini"
check 'Qwen3.5 4B, SmolLM3 and Apertus fit a machine of 8 GB, OLMo does not' 'processor + RAM|processor + RAM|processor + RAM|too big' \
  "$(in_model cpu 8 '' catalogue_table | awk '$1 ~ /^(qwen3.5-4b|smollm3-3b|apertus-4b|olmo3-7b)$/ {print $6, $7, $8}' | sed 's/ *$//; s/^too big.*/too big/' | paste -sd'|')"
rm -rf "$mt"

# llm-box get qwen4-abliterated: a stand-in Hugging Face (file://) and a stand-in cache.
at=$(mktemp -d); shard=Qwen4-35B-A3B-GSQ-RCO-IQ3_S-abliterated-00001-of-00002.gguf
mkdir -p "$at/hf/$ABLIT_REPO/resolve/main" "$at/hf/$QWEN4_REPO/resolve/main/UD-IQ4_XS" "$at/models" "$at/cache"
for q in IQ3_S IQ2_S; do echo "shard $q" > "$at/hf/$ABLIT_REPO/resolve/main/Qwen4-35B-A3B-GSQ-RCO-$q-abliterated-00001-of-00002.gguf"; done
echo table > "$at/hf/$QWEN4_REPO/resolve/main/$QWEN4_TABLE"
printf 'version = 1\n[*]\nparallel = 1\n' > "$at/models.ini"
in_ablit() { # in_ablit RAM CARD COMMAND...
  local ram=$1 card=$2; shift 2
  (INI=${AINI:-$at/models.ini} RAM_GB=$ram VRAM_GB=$card MODELS_DIR=$at/models HF_CACHE=$at/cache HF=file://$at/hf
   as_llm() { "$@"; }; api() { :; }
   lfs_sha() { if [ -n "${BAD_SUM:-}" ]; then echo 0000; else sha256sum < "$at/hf/$1/resolve/main/$2" | cut -d' ' -f1; fi; }
   "$@") 2>&1
}
out=$(BAD_SUM=1 in_ablit 16 11 get_abliterated qwen4-abliterated) || true
check 'a file that does not match its checksum is refused and deleted' '1|0|0' \
  "$(grep -c 'does not match its checksum' <<<"$out")|$(ls "$at/models" | wc -l)|$(grep -c abliterated "$at/models.ini")"
out=$(in_ablit 16 11 get_abliterated qwen4-abliterated)
check 'get qwen4-abliterated takes the largest size that fits 16 GB + an 11 GB card' "IQ3_S|model = $at/models/$shard" \
  "$(in_ablit 16 11 ablit_quant)|$(grep '^model = ' "$at/models.ini")"
check 'without Qwen 4 here the n-gram table is downloaded beside it' 'table' "$(cat "$at/models/${shard/00001-of/00002-of}")"
check 'its section has the settings of Qwen 4' '1|1' "$(grep -c '^\[qwen4-abliterated\]' "$at/models.ini")|$(grep -c '^lazy-mode = on' "$at/models.ini")"
mkdir -p "$at/cache/hub/m/blobs" "$at/cache/hub/m/snapshots/1/UD-IQ4_XS"
echo 'table of qwen4' > "$at/cache/hub/m/blobs/abc"
ln -s ../../../blobs/abc "$at/cache/hub/m/snapshots/1/UD-IQ4_XS/Qwen4-35B-A3B-UD-IQ4_XS-00002-of-00002.gguf"
rm "$at/hf/$QWEN4_REPO/resolve/main/$QWEN4_TABLE"
out=$(in_ablit 16 11 get_abliterated qwen4-abliterated:IQ2_S)
check 'another size reuses the table of the Qwen 4 already here, as a hard link' 'table of qwen4|2' \
  "$(cat "$at/models/Qwen4-35B-A3B-GSQ-RCO-IQ2_S-abliterated-00002-of-00002.gguf")|$(stat -c %h "$at/cache/hub/m/blobs/abc")"
check 'and changes only the model line of the section' 'IQ2_S|1' "$(in_ablit 16 11 ablit_quant)|$(grep -c '^\[qwen4-abliterated\]' "$at/models.ini")"
in_ablit 16 11 get_abliterated qwen4-abliterated >/dev/null
check 'get without a size keeps the size chosen' IQ2_S "$(in_ablit 16 11 ablit_quant)"
check 'an unknown size is refused' 1 "$(in_ablit 16 11 get_abliterated qwen4-abliterated:Q9 | grep -c 'has no size Q9')"
check 'a machine too small is told so' 1 "$(AINI=$at/none in_ablit 8 0 get_abliterated qwen4-abliterated | grep -c 'no size of qwen4-abliterated fits')"
check 'the table lists its sizes, the one in use marked' '3|1' \
  "$(in_ablit 16 11 catalogue_table | grep -c '^  qwen4-abliterated:')|$(in_ablit 16 11 catalogue_table | grep -c '^  qwen4-abliterated:IQ2_S .*in use; fewer refusals (SC117)')"
rm -rf "$at"

two='Available devices:
  Vulkan0: Intel(R) UHD Graphics 630 (CML GT2) (31935 MiB, 31000 MiB free)
  Vulkan1: AMD Radeon Pro WX 9100 (RADV VEGA10) (16368 MiB, 16100 MiB free)'
check 'the card is preferred to the integrated chip' 'Vulkan1' "$(pick_vulkan_device <<<"$two")"
check 'a single device needs no choice' '' "$(pick_vulkan_device <<<"$(sed 2d <<<"$two")")"

check 'the model service is started closed to websites' 1 "$(grep -c '^ExecStart=.* --cors-origins \$CORS_ORIGINS$' install.sh)"

check 'the WireGuard server file holds no private key' '' "$( (. ./wireguard.sh; server_conf) | grep '^PrivateKey' || true)"
check 'the device manager works on the server file' 'vpn tests: 16 passed, 0 failed' "$(bash tests/vpn.sh 2>&1 | tail -1)"
check 'the report reads the machine without leaking keys' '0 failed' "$(bash tests/report.sh 2>&1 | tail -1 | grep -o '[0-9]* failed')"
check 'web.sh builds its firewall and service' 'web tests: 91 passed, 0 failed' "$(bash tests/web.sh 2>&1 | tail -1)"
check 'the helper for the projects'"'"' local addresses refuses what it should' 'web-addresses tests: 95 passed, 0 failed' "$(bash tests/web-addresses.sh 2>&1 | tail -1)"
check 'llm-box shows the steps after the install' '0 failed' "$(bash tests/llm-box.sh 2>&1 | tail -1 | grep -o '[0-9]* failed')"
gt=$(mktemp -d)
check 'install.sh tells llm-box its folder and first model' "$PWD qwen4" "$( (CONF_DIR=$gt; BACKEND=cuda; install() { :; }; install_guide; . "$gt/llm-box.conf"; echo "$CHECKOUT $FIRST_MODEL") )"
check 'and keeps the options of the install for llm-box update' '3 --backend|cpu|--no-agent| b13171' \
  "$( (CONF_DIR=$gt; BACKEND=cpu; LLAMA_TAG=b13171; ARGS=(--backend cpu --no-agent); install() { :; }; install_guide; unset LLAMA_TAG; . "$gt/llm-box.conf"; echo "${#INSTALL_ARGS[@]} $(printf '%s|' "${INSTALL_ARGS[@]}") $LLAMA_TAG") )"
mkdir "$gt/b1"; printf '#!/bin/sh\n' > "$gt/b1/llama"; chmod +x "$gt/b1/llama"; echo cpu > "$gt/b1/.backend"; ln -s b1 "$gt/current"
keeps() { (LLAMA_ROOT=$gt; BACKEND=$1; LLAMA_KEEP_DAYS=$2; LLAMA_TAG=$3; if keep_llama >/dev/null; then echo kept; else echo newest; fi); }
check 'update keeps a llama.cpp installed lately' kept "$(keeps cpu 14 '')"
check 'install.sh by itself takes the newest' newest "$(keeps cpu '' '')"
check 'a build for another card is replaced' newest "$(keeps cuda 14 '')"
check 'a pinned build is taken as asked' newest "$(keeps cpu 14 b2)"
touch -d '15 days ago' "$gt/b1/.backend"
check 'an older one is replaced' newest "$(keeps cpu 14 '')"
check 'none is kept as none' 0 "$( (CONF_DIR=$gt; BACKEND=cpu; ARGS=(); install() { :; }; install_guide; . "$gt/llm-box.conf"; echo "${#INSTALL_ARGS[@]}") )"
rm -rf "$gt"
if command -v cargo >/dev/null; then
  if (cd web && cargo test -q >/dev/null 2>&1); then check 'the web server passes its tests' ok ok; else check 'the web server passes its tests (cd web && cargo test)' ok fail; fi
fi

if [ -n "${LLAMA_BIN:-}" ]; then
  work=$(mktemp -d)
  port=19931
  trap 'kill $router 2>/dev/null; rm -rf "$work"' EXIT
  cat > "$work/models.ini" <<'EOF'
version = 1
[*]
dedup-cache-models = true
[tiny]
hf-repo = ggml-org/Qwen3.5-0.8B-GGUF:Q4_0
no-mmproj = true
c = 4096
[tiny2]
hf-repo = ggml-org/Qwen3.5-0.8B-GGUF:Q4_0
no-mmproj = true
c = 2048
[broken]
model = /nonexistent.gguf
EOF
  HF_HOME=$work/hf "$LLAMA_BIN" serve --models-preset "$work/models.ini" --models-max 1 \
    --host 127.0.0.1 --port $port --cors-origins "$CORS_ORIGINS" > "$work/router.log" 2>&1 &
  router=$!
  export LLAMA_BASE_URL=http://127.0.0.1:$port LLM_BOX_INI=$work/models.ini
  for _ in $(seq 20); do curl -fs "$LLAMA_BASE_URL/health" >/dev/null && break; sleep 0.5; done

  check 'list shows the preset as unloaded' 'unloaded' "$(bin/llm-box list | awk '$2 == "tiny" {print $1}')"
  bin/llm-box get tiny
  check 'get downloads and loads a preset' 'loaded' "$(bin/llm-box list | awk '$2 == "tiny" {print $1}')"
  # A website open in a browser of this machine: its requests carry its own Origin or, when its name
  # is made to point here (DNS rebinding), its own Host. The router, then the model's own process.
  status() { curl -s -o /dev/null -w '%{http_code}' "$@"; }
  child=$(curl -fs "$LLAMA_BASE_URL/models" | jq -r '.data[] | select(.id == "tiny") | .status.args | .[index("--port") + 1]')
  for p in $port "$child"; do
    u=http://127.0.0.1:$p/v1/models
    check "port $p answers the tools of this machine" 200 "$(status "$u")"
    check "port $p refuses another website" 403 "$(status -H 'Origin: https://example.com' "$u")"
    check "port $p refuses a website's question sent without reading the answer" 403 \
      "$(status -H 'Origin: https://example.com' -H 'Content-Type: text/plain' -d '{"model":"tiny","messages":[]}' "${u%models}chat/completions")"
    check "port $p refuses a page the agent wrote" 403 "$(status -H 'Origin: null' "$u")"
    check "port $p refuses a website's name pointing here" 403 "$(status -H 'Host: example.com' "$u")"
  done
  check 'ask returns an answer' 1 "$(bin/llm-box ask tiny 'Reply with the word yes.' | grep -c 'tokens/s')"
  check 'the report measures the loaded model' '0 failed' "$(MODEL_LOADED=tiny bash tests/report.sh 2>&1 | tail -1 | grep -o '[0-9]* failed')"
  check 'ask without a name uses the loaded model' 1 "$(bin/llm-box ask 'Reply with the word yes.' 2>&1 | grep -vc 'Loading' | awk '{print ($1 > 0)}')"
  check 'and leaves it loaded' 'tiny' "$(bin/llm-box list | awk '$1 == "loaded" {print $2}')"
  check 'ask says when it changes the model' 'Loading tiny2 (loaded now: tiny), this can take a while...' \
    "$(bin/llm-box ask tiny2 'Reply with the word yes.' 2>&1 >/dev/null)"
  check 'and that model is now the loaded one' 'tiny2' "$(bin/llm-box list | awk '$1 == "loaded" {print $2}')"
  check 'unload needs no name' 'tiny2: unloaded' "$(bin/llm-box unload)"
  check 'nothing loaded: unload says so' 'No model is loaded.' "$(bin/llm-box unload)"
  bin/llm-box load tiny; bin/llm-box unload tiny
  check 'unload frees it' 'unloaded' "$(bin/llm-box list | awk '$2 == "tiny" {print $1}')"
  if bin/llm-box load broken; then check 'a model that cannot load is reported' fail ok; else check 'a model that cannot load is reported' ok ok; fi
  repo=ggml-org/embeddinggemma-300M-GGUF
  bin/llm-box get "$repo"
  check 'get downloads a Hugging Face repository' 1 "$(bin/llm-box list | grep -c "$repo")"
  bin/llm-box rm "$repo:Q8_0"
  check 'rm deletes it' 0 "$(bin/llm-box list | grep -c "$repo" || true)"
fi
exit $failed
