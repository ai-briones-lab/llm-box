#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# report.sh: a short state of the box, to send to whoever helps you (fits one screen, so a
# photo of it works too). It prints no key, password or token.
#   sudo ./report.sh            state, and what to do about each problem found
#   sudo ./report.sh --speed    also measures the loaded model (writes 200 tokens, reads 1000; about a
#                               minute) and checks it keeps the conversation in memory between messages
set -uo pipefail

HERE=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
URL=${LLAMA_BASE_URL:-http://127.0.0.1:9931}
INI=${LLM_BOX_INI:-/etc/llm-box/models.ini}
LLAMA_ROOT=${LLAMA_ROOT:-/opt/llama.cpp}
EFIVARS=${EFIVARS:-/sys/firmware/efi/efivars}
WEB_UNIT=${WEB_UNIT:-/etc/systemd/system/llm-box-web.service}
WEB_ACCOUNT=${WEB_ACCOUNT:-/var/lib/llm-box-web/account}
WEB_FW=${WEB_FW:-/etc/llm-box/web-firewall.nft}
# What root's helper last did with the local addresses the projects may reach (web-addresses.sh).
WEB_ADDRESSES=${WEB_ADDRESSES:-/run/llm-box-web-addresses}
# There when online search in the chats was turned on (sudo llm-box search on).
WEB_SEARCH=${WEB_SEARCH:-/etc/llm-box/search}
SPEED=''
PROBLEMS=()

line() { printf '%-9s %s\n' "$1" "$2"; }
problem() { PROBLEMS+=("$1"); }
api() { curl -fsS --max-time "${TIMEOUT:-10}" "$@" 2>/dev/null; }

system_part() {
  local os cpu threads ram srv sb=off f
  os=$(. /etc/os-release 2>/dev/null && echo "${PRETTY_NAME:-?}")
  cpu=$(awk -F': ' '/^model name/ {print $2; exit}' /proc/cpuinfo | tr -s ' ')
  threads=$(nproc)
  ram=$(awk '/MemTotal/ {printf "%d", $2 / 1048576 + 0.5}' /proc/meminfo)
  srv=$(df -h --output=avail /srv 2>/dev/null | awk 'NR == 2 {print $1}')
  f=$(echo "$EFIVARS"/SecureBoot-*)
  [ -r "$f" ] && [ "$(od -An -t u1 -j4 -N1 "$f" | tr -d ' ')" = 1 ] && sb=on
  line system "$os, kernel $(uname -r), Secure Boot $sb"
  line cpu "$cpu, $threads threads, RAM $ram GB, /srv ${srv:-?} free"
  [ -n "${HERE:-}" ] && line llm-box "$(git -C "$HERE" log -1 --format='%h %cs' 2>/dev/null || echo 'not a git checkout')"
  SECURE_BOOT=$sb
}

card_part() {
  local gpus smi
  gpus=$(lspci 2>/dev/null | grep -Ei 'vga|3d controller|display' | sed 's/^[0-9a-f:.]* //; s/ controller//')
  while IFS= read -r g; do [ -n "$g" ] && line card "$g"; done <<<"$gpus"
  [ -n "$gpus" ] || line card 'none found (lspci)'
  grep -qi nvidia <<<"$gpus" || return 0
  if smi=$(nvidia-smi --query-gpu=name,driver_version,memory.used,memory.total,temperature.gpu \
             --format=csv,noheader 2>&1); then
    line nvidia "$smi"
  else
    line nvidia "nvidia-smi fails: $(head -1 <<<"$smi")"
    line dkms "$(dkms status 2>/dev/null | grep -i nvidia | head -2 | tr '\n' ' ' || true)"
    line module "$(lsmod 2>/dev/null | grep -c '^nvidia') nvidia modules loaded"
    dmesg 2>/dev/null | grep -iE 'nvidia|nvrm|lockdown' | grep -iE 'error|fail|lockdown|key|reject|restricted' | tail -3 |
      while IFS= read -r l; do line kernel "${l:0:110}"; done
    if [ "${SECURE_BOOT:-off}" = on ]; then
      problem 'Secure Boot is on: sudo mokutil --import /var/lib/dkms/mok.pub, reboot, confirm on the blue screen'
    else
      problem 'NVIDIA driver not working: reboot if not done since install.sh, else: sudo ./install.sh --nvidia-repo'
    fi
  fi
}

llama_part() {
  local bin=$LLAMA_ROOT/current/llama-server ver devs
  if [ ! -x "$bin" ]; then
    line llama 'not installed'; problem 'llama.cpp missing: sudo ./install.sh'; return
  fi
  ver=$("$bin" --version 2>&1 | grep -m1 -o 'build [0-9]*' || true)
  line llama "${ver:-build ?}, $(cat "$LLAMA_ROOT/current/.backend" 2>/dev/null || echo '?') version"
  devs=$("$bin" --list-devices 2>/dev/null | sed -n 's/^ *\([A-Za-z]*[0-9]*: .*\)/\1/p' | head -3)
  [ -n "$devs" ] || { devs='none (runs on the processor only)'
    [ "$(cat "$LLAMA_ROOT/current/.backend" 2>/dev/null)" = cpu ] || problem 'llama.cpp sees no graphics card'; }
  while IFS= read -r d; do line device "$d"; done <<<"$devs"
}

service_part() {
  local state
  state=$(systemctl is-active llama.service 2>/dev/null); state=${state:-unknown}
  line service "llama $state, $(systemctl is-enabled llama.service 2>/dev/null || echo 'not enabled') at boot"
  if [ "$state" != active ]; then
    journalctl -u llama.service -n 4 --no-pager -o cat 2>/dev/null | while IFS= read -r l; do line log "${l:0:110}"; done
    problem 'model service down: journalctl -u llama -n 50'
  fi
  local models
  if models=$(api "$URL/models"); then
    LOADED=$(jq -r '[.data[] | select(.status.value == "loaded") | .id][0] // empty' <<<"$models")
    line models "$(jq -r '[.data[] | "\(.id) (\(.status.value))"] | join(", ")' <<<"$models" | cut -c1-150)"
    # The router loads a model at the first question: none loaded is fine once one is set up.
    [ -n "$LOADED" ] || grep -qE '^\[[^]*]+\]' "$INI" 2>/dev/null ||
      problem 'no model yet: llm-box get qwen4 (llm-box says which one suits this machine)'
    # A service installed before --cors-origins answers any web page open in a browser here.
    [ "$(curl -s -o /dev/null --max-time 10 -w '%{http_code}' -H 'Origin: https://example.com' "$URL/models")" != 200 ] ||
      problem 'any website open in a browser on this machine can use the model: sudo ./install.sh closes that'
  else
    line models "the router does not answer on $URL"
  fi
  [ -r "$INI" ] && line presets "$(grep -oE '^\[[^]*]+\]|^hf-repo *= *.*' "$INI" | sed 's/^hf-repo *= *//' | paste -sd' ' | cut -c1-150)"
  local contexts; contexts=$(contexts_line)
  [ -z "$contexts" ] || line context "$contexts"
}

# The context of each model of models.ini (llm-box context), "light" with the lighter context memory.
contexts_line() {
  awk '/^\[/ { name = $0; sub(/[ \t\r]+$/, "", name); gsub(/^\[|\]$/, "", name); if (name != "*") order[++n] = name; next }
       name != "" && /^[ \t]*(c|ctx-size)[ \t]*=/ { sub(/^[^=]*=[ \t]*/, ""); sub(/[ \t\r]+$/, ""); c[name] = $0; next }
       name != "" && /^[ \t]*(ctk|ctv|cache-type-[kv])[ \t]*=/ { light[name] = 1 }
       END { for (i = 1; i <= n; i++) printf "%s%s %s%s", (i > 1 ? ", " : ""), order[i],
               (order[i] in c ? c[order[i]] : "not set"), (order[i] in light ? " light" : "") }' "$INI" 2>/dev/null | cut -c1-150
}

agent_part() {
  local pi
  if pi=$(command -v pi); then
    line agent "Pi $("$pi" --version 2>/dev/null | head -1), user agent $(id agent >/dev/null 2>&1 && echo exists || echo MISSING)"
  else
    line agent 'Pi not installed'
  fi
}

web_part() {
  local web fw on by
  [ -e "$WEB_UNIT" ] || { line web 'llm-box-web not installed (sudo ./web.sh)'; return; }
  web=$(systemctl is-active llm-box-web.service 2>/dev/null); web=${web:-unknown}
  fw=$(systemctl is-active llm-box-web-firewall.service 2>/dev/null); fw=${fw:-unknown}
  on=$(ss -tlnH 2>/dev/null | awk '$4 ~ /:9932$/ {print $4}' | sort -u | paste -sd' ')
  line web "llm-box-web $web, its firewall $fw, page on ${on:-nothing}"
  if [ "$web" != active ]; then
    journalctl -u llm-box-web.service -n 3 --no-pager -o cat 2>/dev/null | while IFS= read -r l; do line log "${l:0:110}"; done
    problem 'web page down: journalctl -u llm-box-web -n 50'
  fi
  [ "$fw" = active ] || problem 'the agents'\'' firewall is off: journalctl -u llm-box-web-firewall -n 20'
  if grep -q -- "--listen 0\.0\.0\.0:" "$WEB_UNIT" 2>/dev/null; then
    if grep -q "redirect to :9932" "$WEB_FW" 2>/dev/null; then on="local network, port 80 and 9932"
    else
      by=$(ss -Htlnp 'sport = :80' 2>/dev/null | sed -n 's/.*users:(("\([^"]*\)".*/\1/p' | head -1)
      on="local network, port 9932 (port 80 ${by:+used by $by, }not sent to the page)"
    fi
    line access "$on, private addresses only"
  fi
  local_addresses_part
  search_part
  if [ -s "$WEB_ACCOUNT" ]; then line account "$(cut -f1 "$WEB_ACCOUNT")"
  else line account "none"; problem "nobody can sign in to the web page: llm-box password"; fi
}

# Online search in the chats: whether root turned it on, and whether its container runs.
search_part() {
  local image state service=''
  # Which paid service is asked, never its key (the file is root's: another user sees nothing here).
  case $(sed -n 's/^service *= *//p' "${WEB_SEARCH%/*}/search-key" 2>/dev/null | head -1) in
    brave) service=', with a key of Brave' ;;
    exa) service=', with a key of Exa' ;;
  esac
  if ! grep -q '^image *= *[^ ]' "$WEB_SEARCH" 2>/dev/null; then
    line search 'online search in the chats: off (sudo llm-box search on)'; return
  fi
  image=$(sed -n 's/^image *= *//p' "$WEB_SEARCH" | head -1)
  image=${image%%@*}
  if [ "$(id -u)" != 0 ]; then
    line search "online search in the chats: on, ${image##*/} (its container: run the report as root)"; return
  fi
  state=$(cd / && runuser -u llmbox -- env HOME=/var/lib/llm-box-web XDG_RUNTIME_DIR="/run/user/$(id -u llmbox 2>/dev/null)" \
    podman ps -a --filter name=llmbox-_search --format '{{.Status}}' 2>/dev/null | head -1)
  line search "online search in the chats: on, ${image##*/}, container ${state:-not made yet}$service"
  case $state in Up*|'') ;; *) problem 'the search container of the chats is stopped: sudo llm-box search status' ;; esac
}

# The local addresses the firewall lets the projects reach: what the helper said, and (as root)
# what the set of the table really holds.
local_addresses_part() {
  local first list said set
  [ -r "$WEB_ADDRESSES" ] || return 0
  first=$(head -1 "$WEB_ADDRESSES")
  list=$(tail -n +2 "$WEB_ADDRESSES" | grep -x '[0-9.]*:[0-9]*' | head -4 | paste -sd' ')
  case $first in
    'ok 0'*) line local "the projects reach no local address${first#ok 0}" ;;
    'ok '*) said=${first#ok }; line local "the projects reach $said local address(es): $list$([ "${said%% *}" -le 4 ] 2>/dev/null || echo ' ...')" ;;
    *) line local "the projects reach no local address: ${first:0:90}"
       problem 'the local addresses given to projects are refused (line local): correct them in the page, in the options of the projects' ;;
  esac
  if set=$(nft list set inet llm_box_web allowed_local 2>/dev/null); then
    set=$(tr -d '\n' <<<"$set" | grep -o '[0-9.]\+ \. [0-9]\+' | wc -l)
    case $first in 'ok '*) said=${first#ok }; said=${said%% *} ;; *) said=0 ;; esac
    [ "$set" = "$said" ] || problem "the firewall set holds $set local address(es), not $said: sudo systemctl restart llm-box-web-firewall"
  fi
}

network_part() {
  local wg peers
  if wg=$(ip -brief address show wg0 2>/dev/null) && [ -n "$wg" ]; then
    peers=$(wg show wg0 peers 2>/dev/null | wc -l)
    line vpn "$(awk '{print $3}' <<<"$wg"), $peers device(s), $(wg show wg0 latest-handshakes 2>/dev/null | awk '$2 > 0' | wc -l) seen"
  else
    line vpn 'no WireGuard (wireguard.sh not run)'
  fi
  local open
  open=$(ss -tlnH 2>/dev/null | awk '{print $4}' | grep -vE '^(127\.|\[::1\]|::1)' | sort -u | paste -sd' ')
  line listens "${open:-nothing outside this machine}"
}

speed_part() {
  [ -n "${LOADED:-}" ] || { line speed 'no model loaded, nothing to measure'; return; }
  local r
  r=$(TIMEOUT=600 api -H 'Content-Type: application/json' -d "$(jq -cn --arg m "$LOADED" \
        '{model: $m, max_tokens: 200, messages: [{role: "user", content: "Écris un paragraphe sur les ordinateurs."}]}')" \
        "$URL/v1/chat/completions") || { line speed 'the request failed'; return; }
  line speed "$LOADED: writes $(jq -r '.timings.predicted_per_second | round' <<<"$r") tokens/s"
  nvidia-smi --query-gpu=memory.used,memory.total --format=csv,noheader 2>/dev/null | sed 's/^/          card memory: /'
}

# An agent's conversation grows at each message; llama.cpp must keep what it already read. Some
# chat templates write the earlier turns differently once a new message comes (Qwen3.5 drops their
# <think> block), and then the whole last turn, tool output included, is read again each time.
# Two requests like Pi's: a tool call and its output, then the answer and a new message.
cache_part() {
  local tools msgs r1 r2 n1 reused again
  tools='[{"type":"function","function":{"name":"bash","description":"Run a shell command","parameters":{"type":"object","properties":{"command":{"type":"string"}},"required":["command"]}}}]'
  msgs=$(jq -cn --arg run "$(date +%s%N)" --arg files "$(seq -f 'file_%g.txt' 120)" '[
    {role: "system", content: "Run \($run). You are a coding agent. Answer briefly."},
    {role: "user", content: "List the files here."},
    {role: "assistant", content: "", tool_calls: [{id: "c1", type: "function",
      function: {name: "bash", arguments: "{\"command\":\"ls\"}"}}]},
    {role: "tool", tool_call_id: "c1", content: $files}]')
  ask_tools() { TIMEOUT=600 api -H 'Content-Type: application/json' -d "$(jq -cn --arg m "$LOADED" \
             --argjson t "$tools" --argjson msgs "$1" --argjson n "$2" \
             '{model: $m, max_tokens: $n, tools: $t, messages: $msgs}')" "$URL/v1/chat/completions"; }
  r1=$(ask_tools "$msgs" 60) || { line cache 'the request failed'; return; }
  # The answer goes back as Pi sends it: text, and the model's reasoning when there is some.
  msgs=$(jq -c --argjson m "$(jq -c '.choices[0].message | {role: "assistant", content: (.content // "")}
            + (if .reasoning_content then {reasoning_content} else {} end)' <<<"$r1")" \
            '. + [$m, {role: "user", content: "How many files are there?"}]' <<<"$msgs")
  r2=$(ask_tools "$msgs" 1) || { line cache 'the request failed'; return; }
  # The first request reads about a thousand tokens: a fair measure of reading, which an agent
  # does a lot (its instructions, files, command output). A short question says little.
  line read "$(jq -r '"\(.timings.prompt_per_second | round) tokens/s (on a text of \(.timings.prompt_n) tokens)"' <<<"$r1")"
  n1=$(jq '.timings.prompt_n + (.timings.cache_n // 0)' <<<"$r1")
  reused=$(jq '.timings.cache_n // 0' <<<"$r2"); again=$(jq '.timings.prompt_n' <<<"$r2")
  line cache "next message: $reused tokens taken from memory, $again read"
  [ "$reused" -ge $((n1 * 9 / 10)) ] ||
    problem "$LOADED reads the whole conversation again at each message (cache lost after $reused of $n1 tokens): its chat template may need a fix"
}


main() {
  case ${1:-} in
    --speed) SPEED=1 ;;
    '') ;;
    *) sed -n '4,8p' "$0"; exit 1 ;;
  esac
  [ "$(id -u)" = 0 ] || echo '(not root: some details missing; sudo ./report.sh shows all)'
  echo "llm-box report, $(date '+%F %H:%M')"
  system_part; card_part; llama_part; service_part; agent_part; web_part; network_part
  [ -z "$SPEED" ] || { speed_part; [ -z "${LOADED:-}" ] || cache_part; }
  if [ ${#PROBLEMS[@]} -eq 0 ]; then
    echo 'No problem found.'
  else
    printf 'To do:\n'; printf '  - %s\n' "${PROBLEMS[@]}"
  fi
}

if [ "${BASH_SOURCE[0]}" = "$0" ]; then main "$@"; fi
