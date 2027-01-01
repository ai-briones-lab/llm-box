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
check 'the install puts the scripts beside the commands and removes the old commands' 'lib/agent-shell lib/card-speed lib/complete lib/complete.el lib/copies lib/mail lib/model lib/nextcloud lib/transcribe lib/voice lib/vpn: bin/other' \
  "$(cd "$mc" && echo "$(echo lib/*): $(echo bin/*)$(ls sbin)")"
cp bin/llm-box "$mc/bin/llm-box"; printf '#!/bin/sh\necho "model $*"\n' > "$mc/lib/model"
check 'llm-box list finds it there' 'model list' "$(LLM_BOX_LIB=$mc/lib LLM_BOX_CONF=$mc/none "$mc/bin/llm-box" list)"
check 'llm-box get --help asks for the help on models' 'model help' "$(LLM_BOX_LIB=$mc/lib LLM_BOX_CONF=$mc/none "$mc/bin/llm-box" get --help)"
check 'llm-box context goes to it too, without sudo when models.ini can be written' 'model context a 64k' \
  "$(LLM_BOX_LIB=$mc/lib LLM_BOX_CONF=$mc/none LLM_BOX_INI=$mc/bin/other "$mc/bin/llm-box" context a 64k)"
printf '#!/bin/sh\necho "sudo $*"\n' > "$mc/sbin/sudo"; chmod +x "$mc/sbin/sudo"
check 'and asks for sudo when it cannot' "sudo $mc/bin/llm-box context a 64k" \
  "$(PATH=$mc/sbin:$PATH LLM_BOX_LIB=$mc/lib LLM_BOX_CONF=$mc/none LLM_BOX_INI=$mc/none "$mc/bin/llm-box" context a 64k)"
check 'llm-box help lists every command' 'agent app ask card-speed complete context copies get help https key list load load-test mail nextcloud password people permissions reload report rm search status transcribe uninstall unload update user voice vpn web' \
  "$(bash bin/llm-box help | sed -n 's/^  llm-box \([a-z][a-z-]*\).*/\1/p' | sort -u | paste -sd' ')"
check 'llm-box search takes on, off, status or key and nothing else' 'llm-box: say on, off, status or key: llm-box search on, llm-box search off, llm-box search status, llm-box search key' \
  "$(LLM_BOX_CONF=$mc/none bash bin/llm-box search maybe 2>&1)"
check 'an unknown command names the help' "llm-box: no command 'frobnicate'. Every command: llm-box help" "$(LLM_BOX_CONF=$mc/none bash bin/llm-box frobnicate 2>&1)"
echo 'someone else' > "$mc/bin/model"; (BIN_DIR=$mc/bin SBIN_DIR=$mc/sbin LIB_DIR=$mc/lib; remove_old_commands)
check 'a model command that is not ours stays' 1 "$(ls "$mc/bin/model" | wc -l)"
rm -rf "$mc"

# follow with a stand-in curl whose stream of events stays open, as the router's does.
fo=$(mktemp -d); printf '#!/bin/bash\necho %s\nexec sleep 20\n' "'data: {\"model\":\"m\",\"event\":\"model_status\",\"data\":{\"status\":\"loaded\"}}'" > "$fo/curl"; chmod +x "$fo/curl"
follow_from=$SECONDS
check 'llm-box get in a pipe ends when the model is loaded, not when the router next says something' 'loaded' \
  "$(PATH=$fo:$PATH URL=http://none; export PATH; timeout 8 bash -c '. bin/model; follow m loaded & wait $!' 2>&1 | tr -d ' \n')$([ "$SECONDS" -lt $((follow_from + 8)) ] || echo ' late')"
rm -rf "${fo:?}"

# llm-box load with a stand-in router: /models/load refuses as often as the file refuse says, with the text of the file why.
lo=$(mktemp -d); cat > "$lo/curl" <<'EOF'
#!/bin/bash
d=${0%/*}
case "$*" in
  */models/sse*)
    until [ -e "$d/up" ]; do sleep 0.1; done
    echo 'data: {"model":"m","event":"model_status","data":{"status":"loaded"}}'; exec sleep 20 ;;
  */models/unload*) echo "unload $*" >> "$d/calls" ;;
  */models/load*)
    n=$(cat "$d/refuse"); [ "$n" = 0 ] && { echo load >> "$d/calls"; [ -e "$d/slow" ] || touch "$d/up"; exit 0; }
    echo $((n - 1)) > "$d/refuse"
    echo 'curl: (22) The requested URL returned error: 500' >&2
    jq -cn --arg m "$(cat "$d/why")" '{error: {code: 500, message: $m}}'; exit 22 ;;
  *) echo '{"data":[{"id":"m","status":{"value":"unloaded"}},{"id":"big","status":{"value":"loading"}}]}' ;;
esac
EOF
chmod +x "$lo/curl"
load_with() { rm -f "$lo/up" "$lo/calls"; echo "$1" > "$lo/refuse"; echo "$2" > "$lo/why"; PATH=$lo:$PATH URL=http://none timeout 15 bash -c '. bin/model; load m' 2>&1; }
check 'a refused load gives the reason of the router' 'llm-box: the router refused to load m: no such thing (journalctl -u llama -n 50)' "$(load_with 1 'no such thing')"
check 'a load waits for the model that is busy, and names it' '1 load' \
  "$(load_with 1 'model limit reached, try again later' | grep -c '^big is still answering') $(cat "$lo/calls")"
check 'and gives up after a while' 1 "$(LOAD_WAIT=0 load_with 9 'model limit reached, try again later' | grep -c 'In memory and busy: big. To stop it: llm-box unload big')"
touch "$lo/slow"; rm -f "$lo/up" "$lo/calls"; echo 0 > "$lo/refuse"
# Ctrl+C reaches the whole process group; a shell in the background would ignore it, so Python sends it.
check 'Ctrl+C during a load stops the router too' '130 unload' "$(PATH=$lo:$PATH URL=http://none python3 - "$lo/calls" <<'EOF'
import os, signal, subprocess, sys, time
p = subprocess.Popen(['bash', '-c', '. bin/model; load m'], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, start_new_session=True,
                     preexec_fn=lambda: signal.signal(signal.SIGINT, signal.default_int_handler))
for _ in range(100):
    if os.path.exists(sys.argv[1]): break
    time.sleep(0.1)
time.sleep(0.5)
os.killpg(p.pid, signal.SIGINT)
print(p.wait(15), end=' ')
EOF
grep -o '^unload' "$lo/calls")"
rm -rf "${lo:?}"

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

# apt-cache speaks the system's language unless it is asked for English.
apt_offers() { (
  eval "apt-cache() { if [ \"\${LC_ALL:-}\" = C ]; then echo '  Candidate: $1'; else echo '  Candidat : $1'; fi; }"
  LC_ALL='' LANG=fr_CH.UTF-8; if apt_has firmware-amd-graphics; then echo yes; else echo no; fi); }
check 'a package is found on a system in French' yes "$(apt_offers 20250410-2)"
check 'and one without a candidate is not' no "$(apt_offers '(none)')"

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
# llm-box context: the line "c = N" of a model's section, and the lighter context memory. A
# stand-in file of a model (the header only), and a stand-in for llama.cpp's memory calculator:
# 4000 MiB of model, 1 MiB of context for 64 tokens, half of it with the lighter memory.
le() { local i n=$2 out=''; for ((i = 0; i < $1; i++)); do out+=$(printf '\\x%02x' $((n & 255))); n=$((n >> 8)); done; printf '%b' "$out"; }
gstr() { le 8 ${#1}; printf '%s' "$1"; }
fake_gguf() { # fake_gguf CONTEXT: text, a list of texts, a number that only looks like it, a list of numbers, then the number
  printf 'GGUF'; le 4 3; le 8 0; le 8 5
  gstr general.architecture; le 4 8; gstr test
  gstr general.tags; le 4 9; le 4 8; le 8 2; gstr chat; gstr text
  gstr test.rope.scaling.original_context_length; le 4 4; le 4 4096
  gstr test.sizes; le 4 9; le 4 5; le 8 3; le 4 1; le 4 2; le 4 3
  gstr test.context_length; le 4 4; le 4 "$1"
}
fake_gguf 131072 > "$mt/a.gguf"
check 'the largest context of a model is read from its file' 131072 "$(gguf_context "$mt/a.gguf")"
check 'a file that is not a model gives nothing' '' "$(gguf_context "$mt/models.ini")"
cat > "$mt/llama/current/llama-fit-params" <<'EOF'
#!/bin/bash
c=0; div=64
while [ $# -gt 0 ]; do case $1 in --ctx-size) c=$2; shift ;; --cache-type-k) div=128 ;; --model) [ -r "$2" ] || exit 1; shift ;; esac; shift; done
echo "0.00.9 I common_memory_breakdown_print: |   - Host               |                 9999 =  4000 + $((c / div)) +     499                |" >&2
echo "-c $c -ngl -1"
EOF
chmod +x "$mt/llama/current/llama-fit-params"
context_ini() {
  cat > "$mt/models.ini" <<EOF
version = 1
; one section per model
[*]
parallel = 1

; about a
[a]
model = $mt/a.gguf
; its context
c = 16384
temp = 0.7

; about b
[b]
model = $mt/a.gguf
temp = 1.0

; about nofile
[nofile]
hf-repo = some/repo:Q4_K_M
c = 8192
EOF
}
ctx() { in_model cuda 16 11 context_cmd "$@"; }
# What changed in models.ini since the copy: the lines taken away (<) and added (>).
changed() { diff "$mt/before.ini" "$mt/models.ini" | grep '^[<>]' | paste -sd'|' || true; }
context_ini; cp "$mt/models.ini" "$mt/before.ini"
out=$(ctx)
check 'context lists each model with its context, the largest it allows and the lighter memory' 'a 16384 131072 off|b not set 131072 off|nofile 8192 ? off' \
  "$(awk '$1 ~ /^(a|b|nofile)$/ {$1 = $1; print}' <<<"$out" | paste -sd'|')"
check 'and leaves models.ini alone' '' "$(changed)"
out=$(ctx a 32768)
check 'context NAME SIZE changes the line where it stands, and nothing else' '< c = 16384|> c = 32768' "$(changed)"
check 'it says what the context costs, before and after' 1 "$(grep -c 'about 0.2 GB now, 0.5 GB then' <<<"$out")"
check 'that it should fit the card, and the way back' '1|1' \
  "$(grep -c 'about 4.4 GB: it should fit the 11 GB card' <<<"$out")|$(grep -cx 'The way back: llm-box context a 16384' <<<"$out")"
check 'a model that is not in memory takes it at its next load' 1 "$(grep -c 'next time a is loaded' <<<"$out")"
ctx a 64k >/dev/null
check 'a size is also given as 64k' '< c = 16384|> c = 65536' "$(changed)"
before=$(md5sum < "$mt/models.ini")
check 'an unknown model is refused' 1 "$(ctx nope 32768 | grep -c "no model 'nope' in ")"
check 'a size above what the model was made for is refused' 1 "$(ctx a 256k | grep -c 'a was made for 131072 tokens at most: 262144 is too much')"
check 'a size too small for the agent is refused' 1 "$(ctx a 4096 | grep -c '4096 tokens is too small: below 8192')"
for bad in abc 12.5k 64kb 0x4000; do
  check "'$bad' is not a size" 1 "$(ctx a "$bad" --light off | grep -c "'$bad' is not a size")"
done
check 'an unknown option is refused' 1 "$(ctx a 32768 --lite | grep -c 'context has no option --lite')"
check '--light takes on or off' 1 "$(ctx a --light perhaps | grep -c 'say on or off after --light')"
check 'nothing was written by what was refused' "$before" "$(md5sum < "$mt/models.ini")"
check 'the same size again changes nothing' "1|$before" "$(ctx a 65536 | grep -c 'nothing changed')|$(md5sum < "$mt/models.ini")"
out=$(ctx a --light on)
check 'the lighter memory adds its two lines after the settings of the model' '< c = 16384|> c = 65536|> cache-type-k = q8_0|> cache-type-v = q8_0' "$(changed)"
check 'before the comment of the next model' 'temp = 0.7|cache-type-k = q8_0|cache-type-v = q8_0||; about b' "$(grep -A4 '^temp = 0.7' "$mt/models.ini" | paste -sd'|')"
check 'it says what it trades, the memory it saves, and the way back' '1|1|1' \
  "$(grep -c 'Lighter memory: the context takes about half the memory; answers can be a little less exact' <<<"$out")|$(grep -c 'about 1.0 GB now, 0.5 GB then' <<<"$out")|$(grep -cx 'The way back: llm-box context a 65536 --light off' <<<"$out")"
check 'the list shows it' 'a 65536 131072 on' "$(ctx | awk '$1 == "a" {$1 = $1; print}')"
ctx a --light off >/dev/null
check 'light off takes the two lines away again' "$before" "$(md5sum < "$mt/models.ini")"
out=$(ctx a 128k --light)
check 'a size and --light in one go' '< c = 16384|> c = 131072|> cache-type-k = q8_0|> cache-type-v = q8_0|1' \
  "$(changed)|$(grep -c 'about 4.9 GB: it should fit the 11 GB card' <<<"$out")"
context_ini
out=$(in_model cuda 16 6 context_cmd a 128k)
check 'a context that pushes the model off the card is said and not refused, with what llama.cpp then does' '1|> c = 131072' \
  "$(grep -c 'about 5.9 GB: too much for the 6 GB card, of which llama.cpp keeps 1 GB free. It then keeps part of the model in RAM, which works but is much slower' <<<"$out")|$(changed | cut -d'|' -f2)"
context_ini
out=$(in_model cuda 16 3 context_cmd a 48k)
check 'a model already shared with the RAM gets slower' 1 "$(grep -c 'already shared between the 3 GB card and the RAM (about 4.7 GB in all). The 0.5 GB more' <<<"$out")"
context_ini
check 'without a card it is counted against the RAM' 1 "$(in_model cpu 16 '' context_cmd a 64k | grep -c 'No graphics card is used: model and context take about 4.9 GB of the 16 GB of RAM')"
context_ini
out=$(ctx b 16k)
check 'a model without a context line gets one after its settings' '> c = 16384|temp = 1.0|c = 16384||; about nofile' \
  "$(changed)|$(grep -A3 '^temp = 1.0' "$mt/models.ini" | paste -sd'|')"
check 'and the way back says the line was not there' 1 "$(grep -c "The way back: .*take the line 'c = 16384' out of \[b\]" <<<"$out")"
context_ini
out=$(ctx nofile 32k --light on)
check 'a model not downloaded yet is changed without figures' '< c = 8192|> c = 32768|> cache-type-k = q8_0|> cache-type-v = q8_0|1' \
  "$(changed)|$(grep -c 'could not be worked out (the file of the model is not here yet)' <<<"$out")"
check 'the settings for every model ([*]) are untouched' "$(sed -n '1,/^$/p' "$mt/before.ini")" "$(sed -n '1,/^$/p' "$mt/models.ini")"
context_ini; sed -i 's/^parallel = 1$/parallel = 1\nflash-attn = off/' "$mt/models.ini"
check 'the lighter memory is refused where flash attention is switched off' 1 "$(ctx a --light on | grep -c 'needs flash attention')"
context_ini; printf 'ctk = q4_0\n' >> "$mt/models.ini"
check 'a memory type written by hand is shown as such' 'nofile 8192 ? by hand (q4_0/f16)' "$(ctx | awk '$1 == "nofile" {$1 = $1; print}')"
ctx nofile --light off >/dev/null
check 'and light off takes it away' 0 "$(grep -c '^ctk' "$mt/models.ini")"
out=$(ctx a)
check 'context NAME shows what other sizes cost, normal and lighter' '16384 0.2 GB 0.1 GB now|32768 0.5 GB 0.2 GB|65536 1.0 GB 0.5 GB' \
  "$(awk '$1 ~ /^[0-9]+$/ {$1 = $1; print}' <<<"$out" | paste -sd'|')"
# A model in memory: the router stops it when its settings changed, and it is loaded again.
context_ini; echo loaded > "$mt/state"
out=$(in_model cuda 16 11 eval 'state() { cat "$mt/state"; }
  api() { case "$*" in *reload=1*) echo unloaded > "$mt/state" ;; esac; }
  load() { echo "load $1"; echo loaded > "$mt/state"; }
  context_cmd a 32k')
check 'a model in memory starts again with the new context, and the cut answer is said' '1|1' \
  "$(grep -cx 'load a' <<<"$out")|$(grep -c 'An answer being written is cut' <<<"$out")"
out=$(in_model cuda 16 11 eval 'state() { cat "$mt/state"; }
  api() { case "$*" in *reload=1*) echo unloaded > "$mt/state" ;; esac; }
  load() { fail "a did not load"; }
  context_cmd a 64k') || true
check 'one that does not start again says the way back' 1 "$(grep -c 'a does not start with these settings. The way back: llm-box context a 32768' <<<"$out")"
check 'with the model service down the change is written all the same' '1|c = 16384' \
  "$(in_model cuda 16 11 eval 'api() { return 7; }; context_cmd a 16k' | grep -c 'does not answer.*the change is written')|$(grep '^c = 1' "$mt/models.ini")"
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
# tests/check.sh runs these beside this one, and says so with TEST_OWN_ONLY=1.
if [ -z "${TEST_OWN_ONLY:-}" ]; then
check 'the device manager works on the server file' 'vpn tests: 16 passed, 0 failed' "$(bash tests/vpn.sh 2>&1 | tail -1)"
check 'the report reads the machine without leaking keys' '0 failed' "$(bash tests/report.sh 2>&1 | tail -1 | grep -o '[0-9]* failed')"
check 'web.sh builds its firewall and service' 'web tests: 119 passed, 0 failed' "$(bash tests/web.sh 2>&1 | tail -1)"
check 'copies of the model go on further cards, and away again' 'copies tests: 25 passed, 0 failed' "$(bash tests/copies.sh 2>&1 | tail -1)"
check 'a recording becomes a text' OK "$(python3 tests/transcribe_test.py 2>&1 | tail -1)"
check 'answers from a Nextcloud, each person from their own files only' OK "$(python3 -W ignore tests/nextcloud_test.py 2>&1 | tail -1)"
check 'the server builds with the Rust of Debian 13' 1 "$(bash tests/rust.sh 2>&1 | tail -1 | grep -cE '^rust tests: (ok|not run)')"
check 'the helper for the projects'"'"' local addresses refuses what it should' 'web-addresses tests: 96 passed, 0 failed' "$(bash tests/web-addresses.sh 2>&1 | tail -1)"
check 'a mail is read and answered in a draft, and nothing can be sent' 1 "$(bash tests/mail.sh 2>&1 | tail -1 | grep -c '^mail tests: ok')"
check 'uninstall.sh removes what it says and nothing else' '0 failed' "$(bash tests/uninstall.sh 2>&1 | tail -1 | grep -o '[0-9]* failed')"
check 'the certificate of the encrypted page is made, renewed and held to the box' 'web-certificate tests: 14 passed, 0 failed' "$(bash tests/web-certificate.sh 2>&1 | tail -1)"
check 'the way from the dev version to the normal one, and back' 'dev tests: 21 passed, 0 failed' "$(bash tests/dev.sh 2>&1 | tail -1)"
check 'a model changes only when somebody asks, and a newer version is told' 'models tests: 22 passed, 0 failed' "$(bash tests/models.sh 2>&1 | tail -1)"
check 'llm-box shows the steps after the install' '0 failed' "$(bash tests/llm-box.sh 2>&1 | tail -1 | grep -o '[0-9]* failed')"
check 'Word, Excel and LibreOffice files are read, made and changed (or there is no image here to try it in)' 1 \
  "$(bash tests/office.sh 2>&1 | tail -1 | grep -cE '^office tests: (ok|not run)')"
check 'the words on scanned pages are read (or there is no image here to try it in)' 1 \
  "$(bash tests/ocr.sh 2>&1 | tail -1 | grep -cE '^scan tests: (ok|not run)')"
fi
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
if [ -z "${TEST_OWN_ONLY:-}" ] && command -v cargo >/dev/null; then
  if (cd web && cargo test -q >/dev/null 2>&1); then check 'the web server passes its tests' ok ok; else check 'the web server passes its tests (cd web && cargo test)' ok fail; fi
fi

if [ -n "${LLAMA_BIN:-}" ]; then
  work=$(mktemp -d)
  port=19931
  trap 'kill $router 2>/dev/null; rm -rf "$work"' EXIT
  cat > "$work/models.ini" <<'EOF'
version = 1
[*]
offline = true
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
  export LLAMA_BASE_URL=http://127.0.0.1:$port LLM_BOX_INI=$work/models.ini LLM_BOX_NEWER=$work/newer.json
  mkdir -p "$work/root" "$work/hf"; ln -s "$(dirname "$(readlink -f "$LLAMA_BIN")")" "$work/root/current"
  export HF_CACHE=$work/hf LLAMA_ROOT=$work/root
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
  # llm-box context: the file the router downloaded, llama.cpp's memory calculator beside LLAMA_BIN.
  tiny() { curl -fs "$LLAMA_BASE_URL/models" | jq -r ".data[] | select(.id == \"tiny\") | $1"; }
  check 'context reads the largest context from the downloaded file' '4096 262144 off' "$(bin/llm-box context | awk '$1 == "tiny" {print $2, $3, $4}')"
  check 'and refuses more' 1 "$(bin/llm-box context tiny 512k 2>&1 | grep -c 'was made for 262144 tokens at most')"
  bin/llm-box load tiny
  out=$(bin/llm-box context tiny 8k --light on)
  check 'context changes a model in memory, which starts again with it' 'loaded 8192' "$(tiny '"\(.status.value) \(.meta.n_ctx)"')"
  check 'with the lighter memory' 2 "$(tiny '[.status.args[] | select(. == "q8_0")] | length')"
  check 'llama.cpp works out the memory for it' 1 "$(grep -c 'Memory for the context: about [0-9.]* GB now, [0-9.]* GB then' <<<"$out")"
  check 'the model answers with it' 1 "$(curl -fs --max-time 600 -H 'Content-Type: application/json' "$LLAMA_BASE_URL/v1/chat/completions" \
    -d '{"model": "tiny", "max_tokens": 8, "messages": [{"role": "user", "content": "Reply with the word yes."}]}' | jq '.choices | length')"
  check 'the other model kept its settings' 2048 "$(grep -A3 '^\[tiny2\]' "$work/models.ini" | sed -n 's/^c = //p')"
  bin/llm-box unload tiny
  repo=ggml-org/embeddinggemma-300M-GGUF
  bin/llm-box get "$repo"
  check 'get downloads a Hugging Face repository' 1 "$(bin/llm-box list | grep -c "$repo")"
  bin/llm-box rm "$repo:Q8_0"
  check 'rm deletes it' 0 "$(bin/llm-box list | grep -c "$repo" || true)"
fi
exit $failed
