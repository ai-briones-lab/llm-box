#!/bin/bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Tests of uninstall.sh in a folder of its own, with stand-ins for what changes the system.
set -u
here=$(cd "$(dirname "$0")" && pwd)
passed=0 failed=0
check() { if [ "$2" = "$3" ]; then passed=$((passed + 1)); else echo "FAIL $1: expected '$2', got '$3'"; failed=$((failed + 1)); fi; }
base=$(mktemp -d) || exit 1; trap 'rm -rf "${base:?}"' EXIT
n=0 t=''

machine() { # an installed llm-box under $t/m, in a new folder each time
  n=$((n + 1)); t=$base/$n
  local m=$t/m; mkdir -p "$m"/{opt/llama.cpp/b1,opt/voice,opt/complete,units,bin,lib/llm-box,conf,npm/lib/node_modules/@earendil-works/pi-coding-agent,models/huggingface,srv/projects/site,state,agent,here,wg,other}
  ln -s b1 "$m/opt/llama.cpp/current"; ln -s "$m/opt/llama.cpp/current/llama" "$m/bin/llama"
  touch "$m"/units/{llama,llm-box-web}.service "$m/conf/models.ini" "$m/conf/llm-box.conf" "$m/profile.sh" "$m/srv/projects/site/index.html" "$m/other/file"
  cp "$here/../bin/llm-box" "$m/bin/llm-box"
  printf '#!/bin/bash\necho "web.sh $*" >> %q\nmv %q %q\n' "$t/calls" "$m/units/llm-box-web.service" "$t/gone" > "$m/here/web.sh"; chmod +x "$m/here/web.sh"
  printf 'llm\nllmbox\nagent\n' > "$t/users"
}
# shellcheck disable=SC2030,SC2031,SC2034  # the variables of uninstall.sh, in a subshell
run() ( # run ANSWER [OPTION...]
  . "$here/../uninstall.sh"
  m=$t/m HERE=$t/m/here LLAMA_ROOT=$t/m/opt/llama.cpp LLAMA_UNIT=$t/m/units/llama.service LLAMA_LINK=$t/m/bin/llama LIB_DIR=$t/m/lib/llm-box
  COMMAND=$m/bin/llm-box PROFILE=$m/profile.sh CONF_DIR=$m/conf NPM_PREFIX=$m/npm MODELS=$m/models PROJECTS=$m/srv/projects
  VOICE_DIR=$m/opt/voice COMPLETE_DIR=$m/opt/complete WEB_STATE=$m/state WEB_UNIT=$m/units/llm-box-web.service AGENT_HOME=$m/agent VPN_CONF=$m/wg/wg0.conf CLOUDROOM=$m/none
  id() { case $1 in -u) echo "${AS:-0}" ;; *) grep -qx "$1" "$t/users" ;; esac; }
  systemctl() { echo "systemctl $*" >> "$t/calls"; }
  loginctl() { :; }; pgrep() { return 1; }; pkill() { :; }; etckeeper() { :; }
  userdel() { sed -i "/^$1\$/d" "$t/users"; }
  npm() { rmdir "$m/npm/lib/node_modules/@earendil-works/pi-coding-agent"; }
  main "${@:2}" <<<"$1"
)
all() { (cd "$t/m" && find . | sort); }

machine; before=$(all)
out=$(run no); code=$?
check 'without the word nothing changes' "1 $before" "$code $(all)"
check 'and it says so' 1 "$(grep -c 'Stopped: nothing was changed' <<<"$out")"
out=$(run uninstall --all); check 'the word of the small one does not delete the data' "$before" "$(all)"
out=$(run ''); check 'an empty answer changes nothing' "$before" "$(all)"
out=$(AS=1000 run uninstall 2>&1); check 'not root: refused' 'uninstall.sh failed: run as root: sudo ./uninstall.sh' "$out"
out=$(run uninstall --al 2>&1); check 'an unknown option is refused' 'uninstall.sh failed: unknown option --al (only --all)' "$out"
check 'nothing ran until now' '' "$(cat "$t/calls" 2>/dev/null)"

out=$(run uninstall); code=$?
check 'it ends well' 0 $code
check 'the services, llama.cpp, Pi and the commands are gone' '' \
  "$(cd "$t/m" && ls -d opt/llama.cpp opt/voice opt/complete units/* bin/* lib/llm-box npm/lib/node_modules/@earendil-works/pi-coding-agent profile.sh conf/llm-box.conf 2>/dev/null)"
check 'models, projects, conversations, settings and the agent'\''s home stay' 5 \
  "$(cd "$t/m" && ls -d agent conf/models.ini models/huggingface srv/projects/site/index.html state | wc -l)"
check 'the page is removed by web.sh, then the model service stops' 'web.sh remove|systemctl disable --now llama.service|systemctl daemon-reload' "$(paste -sd'|' "$t/calls")"
check 'no user goes' 'llm llmbox agent' "$(paste -sd' ' "$t/users")"
check 'it says what stays' 1 "$(grep -c '^Kept:' <<<"$out")"

machine; touch "$t/m/wg/wg0.conf"
out=$(run 'delete everything' --all); check 'with --all it ends well' 0 $?
check 'with --all only what is not of llm-box stays' './bin ./here ./here/web.sh ./lib ./npm ./npm/lib ./npm/lib/node_modules ./npm/lib/node_modules/@earendil-works ./opt ./other ./other/file ./units ./wg ./wg/wg0.conf' \
  "$(all | tail -n +2 | paste -sd' ')"
check 'the users go' '' "$(cat "$t/users")"
check 'the VPN stays, and how to stop it is said' 1 "$(grep -c 'disable --now wg-quick@wg0' <<<"$out")"

machine; mkdir "$t/m/units/llama.service.d"; touch "$t/m/units/llama-copy@.service" "$t/m/units/llama.service.d/copies.conf"
printf '# ports\n9941\n9942\n' > "$t/m/conf/copies"
out=$(run uninstall)
check 'the copies of the model on further cards stop and go' '2 ' \
  "$(grep -c '^systemctl disable --now llama-copy@[12].service$' "$t/calls") $(ls "$t/m/units" "$t/m/conf" | grep -E 'llama|copies')"

machine; touch "$t/m/units/llm-box-complete.service"; out=$(run uninstall)
check 'code completion stops and goes' '1 ' "$(grep -c '^systemctl disable --now llm-box-complete.service$' "$t/calls") $(ls "$t/m/units" "$t/m/opt" | grep complete)"

machine; touch "$t/m/units/llm-box-card-speed.service"; out=$(run uninstall)
check 'the service for the clock of the card stops and goes' '1 ' "$(grep -c '^systemctl disable --now llm-box-card-speed.service$' "$t/calls") $(ls "$t/m/units" | grep speed)"

machine; mv "$t/m/models" "$t/elsewhere"; ln -s "$t/elsewhere" "$t/m/models"
out=$(run 'delete everything' --all)
check 'models moved to another disk behind a link: the link goes, the files stay and are named' 'yes 1' \
  "$([ -d "$t/elsewhere/huggingface" ] && [ ! -L "$t/m/models" ] && echo yes) $(grep -c "$t/elsewhere (.* was a link to it)" <<<"$out")"

machine; echo mine > "$t/m/bin/llm-box"; ln -sfn /usr/bin/true "$t/m/bin/llama"
out=$(run uninstall)
check 'a llama or llm-box command that is not ours stays' 'llama llm-box' "$(ls "$t/m/bin" | paste -sd' ')"

echo "uninstall tests: $passed passed, $failed failed"
[ $failed = 0 ]
