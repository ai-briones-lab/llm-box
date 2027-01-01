#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Takes llm-box off this machine: the services, llama.cpp, the commands, the agent and its page.
#   sudo ./uninstall.sh          keeps your models, projects, conversations and settings:
#                                install.sh (and llm-box web) find them again
#   sudo ./uninstall.sh --all    deletes those too, with the users made for them; no way back
# It lists what goes and asks first. It never touches Debian packages, the graphics driver,
# Node.js or the VPN: it says at the end how to stop the VPN.
set -uo pipefail

HERE=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
LLAMA_ROOT=/opt/llama.cpp
LLAMA_UNIT=/etc/systemd/system/llama.service
LLAMA_LINK=/usr/local/bin/llama
LIB_DIR=/usr/local/lib/llm-box
VOICE_DIR=/opt/llm-box-voice
COMPLETE_DIR=/opt/llm-box-complete
COMMAND=/usr/local/bin/llm-box
PROFILE=/etc/profile.d/llm-box.sh
CONF_DIR=/etc/llm-box
NPM_PREFIX=/usr/local
PI_PACKAGE=@earendil-works/pi-coding-agent
MODELS=/srv/llm
MODELS_STATE=/var/lib/llm-box-models
PROJECTS=/srv/llm-box/projects
WEB_STATE=/var/lib/llm-box-web
WEB_UNIT=/etc/systemd/system/llm-box-web.service
AGENT_HOME=/home/agent
VPN_CONF=/etc/wireguard/wg0.conf
CLOUDROOM=/etc/cloudroom/core.env
ALL=''
LEFT=()

say() { printf '\n== %s\n' "$*"; }
fail() { printf 'uninstall.sh failed: %s\n' "$*" >&2; exit 1; }
has_user() { id "$1" >/dev/null 2>&1; }
pi_there() { [ -d "$NPM_PREFIX/lib/node_modules/$PI_PACKAGE" ]; }

# line PATH WORDS -> "  PATH (SIZE): WORDS" when PATH is there.
line() {
  [ -e "$1" ] || [ -L "$1" ] || return 0
  printf '  %-26s %7s  %s\n' "$1" "$(du -sh "$1" 2>/dev/null | cut -f1)" "$2"
}

data_lines() {
  line "$MODELS" 'the models'
  line "$PROJECTS" 'the projects of the page, with their files'
  line "$WEB_STATE" 'conversations, histories, the page'\''s password, container storage'
  line "$CONF_DIR" 'settings: models.ini, permissions'
  ! has_user agent || line "$AGENT_HOME" 'the home of the terminal agent: its work and conversations'
}

plan() {
  echo 'This takes llm-box off this machine:'
  line "$LLAMA_ROOT" 'llama.cpp, with its service'
  [ ! -e "$WEB_UNIT" ] || echo "  the agent's page: service, firewall table, app, and the containers with what was installed in them"
  ! pi_there || echo '  the coding agent Pi'
  echo '  the command llm-box'
  echo
  if [ -n "$ALL" ]; then
    echo 'and DELETES your data. There is no way back:'
    data_lines
    echo '  the users llm, llmbox and agent'
  else
    echo 'Kept, and found again by a new install (--all deletes them too):'
    data_lines
  fi
}

confirm() {
  local word=uninstall answer=''
  [ -z "$ALL" ] || word='delete everything'
  printf '\nType "%s" to go on, anything else to stop: ' "$word"
  read -r answer || true
  [ "$answer" = "$word" ] || { echo; echo 'Stopped: nothing was changed.'; exit 1; }
}

# delete_folder PATH. A link (models moved to another disk) goes; what it leads to stays, and is said.
delete_folder() {
  if [ -L "${1:?}" ]; then
    LEFT+=("$(readlink -f "$1") ($1 was a link to it)"); rm -f "${1:?}"
  elif [ -e "$1" ]; then
    rm -rf --one-file-system "${1:?}" || LEFT+=("$1")
  fi
}

remove_page() {
  [ -e "$WEB_UNIT" ] || has_user llmbox || return 0
  say "The agent's page"
  # Its own closing words say how to delete the data by hand: not needed here.
  "$HERE/web.sh" remove >/dev/null || LEFT+=("the page (sudo $HERE/web.sh remove)")
}

remove_service() {
  say 'The model service and llama.cpp'
  local units p; units=$(dirname "$LLAMA_UNIT")
  # The copies on further cards (llm-box copies): a new install starts without them.
  for p in $(grep -xE '994[1-9]' "$CONF_DIR/copies" 2>/dev/null); do systemctl disable --now "llama-copy@${p#994}.service" 2>/dev/null || true; done
  rm -f "$units"/llama-copy@*.service "$LLAMA_UNIT.d/copies.conf" "$CONF_DIR/copies"
  rmdir "$LLAMA_UNIT.d" 2>/dev/null || true
  if [ -e "$units/llm-box-models.timer" ]; then
    systemctl disable --now llm-box-models.timer 2>/dev/null || true
    rm -f "$units/llm-box-models.timer" "$units/llm-box-models.service"
    delete_folder "$MODELS_STATE"
  fi
  if [ -e "$units/llm-box-complete.service" ]; then
    systemctl disable --now llm-box-complete.service 2>/dev/null || true
    rm -f "$units/llm-box-complete.service"
  fi
  if [ -e "$units/llm-box-card-speed.service" ]; then
    systemctl disable --now llm-box-card-speed.service 2>/dev/null || true
    rm -f "$units/llm-box-card-speed.service"
  fi
  systemctl disable --now llama.service 2>/dev/null || true
  rm -f "$LLAMA_UNIT"
  systemctl daemon-reload || true
  if [ -L "$LLAMA_LINK" ] && [[ $(readlink "$LLAMA_LINK") == "$LLAMA_ROOT"/* ]]; then rm -f "$LLAMA_LINK"; fi
  delete_folder "$LLAMA_ROOT"
}

remove_agent() {
  rm -f "$PROFILE"
  pi_there || return 0
  say 'The coding agent (Pi)'
  npm uninstall --global --prefix "$NPM_PREFIX" --no-fund --no-audit "$PI_PACKAGE" || true
  ! pi_there || LEFT+=("Pi (sudo npm uninstall --global --prefix $NPM_PREFIX $PI_PACKAGE)")
}

remove_commands() {
  if grep -qs '^# SPDX-License-Identifier: GPL-3.0-or-later' "$COMMAND"; then rm -f "$COMMAND"; fi
  delete_folder "$LIB_DIR"
  delete_folder "$VOICE_DIR"
  delete_folder "$COMPLETE_DIR"
  rm -f "$CONF_DIR/llm-box.conf"
}

# delete_user NAME HOME: what still runs as NAME is ended first, or userdel refuses.
delete_user() {
  has_user "$1" || return 0
  loginctl disable-linger "$1" 2>/dev/null || true
  loginctl terminate-user "$1" 2>/dev/null || true
  local uid i; uid=$(id -u "$1")
  for i in $(seq 20); do
    pgrep -u "$uid" >/dev/null || break
    [ "$i" -lt 10 ] || pkill -KILL -u "$uid" || true
    sleep 0.5
  done
  userdel "$1" || LEFT+=("the user $1 (sudo userdel $1)")
  delete_folder "$2"
}

delete_data() {
  say 'Your data and the users'
  delete_user llmbox "$WEB_STATE"
  delete_user llm "$MODELS"
  delete_user agent "$AGENT_HOME"
  delete_folder "$WEB_STATE"
  delete_folder "$MODELS"
  delete_folder "$PROJECTS"
  rmdir "$(dirname "$PROJECTS")" 2>/dev/null || true
  delete_folder "$CONF_DIR"
}

closing() {
  local l
  echo
  if [ ${#LEFT[@]} -gt 0 ]; then
    echo 'llm-box is removed, except (see above):'
    for l in "${LEFT[@]}"; do echo "  $l"; done
  else
    echo 'llm-box is removed.'
  fi
  if [ -z "$ALL" ]; then
    echo; echo 'Kept:'; data_lines
    echo "To delete that too: sudo $HERE/uninstall.sh --all"
  fi
  echo
  echo 'Not touched, because other programs may use them: the Debian packages, the graphics driver'
  echo "and Node.js. The folder $HERE is yours to delete."
  if [ -e "$VPN_CONF" ]; then
    echo 'The VPN goes on working (WireGuard). To stop it: sudo systemctl disable --now wg-quick@wg0'
    echo "  its keys and devices are in $(dirname "$VPN_CONF"); the devices: sudo $HERE/bin/vpn list"
  fi
  [ ! -e "$CLOUDROOM" ] || echo 'Cloudroom is still installed, but has no model or Pi to work with any more.'
}

main() {
  while [ $# -gt 0 ]; do
    case $1 in
      --all) ALL=1 ;;
      -h|--help) sed -n '4,10p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
      *) fail "unknown option $1 (only --all)" ;;
    esac
    shift
  done
  [ "$(id -u)" = 0 ] || fail 'run as root: sudo ./uninstall.sh'
  plan
  confirm
  remove_page
  remove_service
  remove_agent
  remove_commands
  [ -z "$ALL" ] || delete_data
  command -v etckeeper >/dev/null && etckeeper commit 'llm-box removed' >/dev/null || true
  closing
  [ ${#LEFT[@]} = 0 ]
}

if [ "${BASH_SOURCE[0]}" = "$0" ]; then main "$@"; fi
