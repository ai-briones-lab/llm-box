#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Optional: add OpenHands Agent Canvas (https://github.com/OpenHands/OpenHands, MIT), a web
# page where an agent driven by the local model works on your projects inside a container.
# Run install.sh first.
#   sudo ./openhands.sh [--listen ADDRESS]... [--preview] [--projects DIR]
#                                                                install or update, then start
#   sudo ./openhands.sh key                                      the page's access key, also as a QR code
#   sudo ./openhands.sh remove                                   stop and remove (projects stay)
#
# Run once on Debian 13 (2026-12-14): the page answers and the container reaches the model
# service, its models are preset. A working agent session and 'remove' are NOT TESTED yet.
# What it adds: Debian's Docker, one container 'openhands' (web page on 127.0.0.1:8000, plus
# every --listen ADDRESS), a Docker network 'llm-box' and a relay 'llm-box-door' that lets
# that network, and nothing else, reach the model service. The container has Internet access.
# --preview also publishes the ports 3000 to 3009 of the container on the same addresses, so
# that your browser opens a page the agent serves (http://ADDRESS:3000). No key protects them.
set -euo pipefail

# 'latest' on 2026-12-14.
OPENHANDS_TAG=${OPENHANDS_TAG:-1.54.0}
IMAGE=ghcr.io/openhands/agent-canvas
NAME=openhands
WEB_PORT=8000
LLAMA_PORT=9931
NET=llm-box
SUBNET=172.31.93.0/24
GATEWAY=172.31.93.1
PROJECTS=/srv/llm-box/projects
KEY_FILE=/home/openhands/.openhands/agent-canvas/api-key.txt
PREVIEW_PORTS=3000-3009
PREVIEW=''
LISTEN=()

say() { printf '\n== %s\n' "$*"; }
fail() { printf 'openhands.sh failed: %s\n' "$*" >&2; exit 1; }

is_loopback() { [[ $1 =~ ^127\. ]]; }

# run_args ADDRESS... -> the arguments of 'docker run', one per line.
run_args() {
  local a lan=''
  printf '%s\n' -d --name "$NAME" --restart unless-stopped \
    --network "$NET" --add-host "host.docker.internal:$GATEWAY" \
    -e AGENT_CANVAS_DISABLE_TELEMETRY=true \
    -v openhands-data:/home/openhands/.openhands -v "$PROJECTS:/projects"
  for a in 127.0.0.1 "$@"; do
    printf '%s\n' -p "$a:$WEB_PORT:$WEB_PORT"
    [ -z "$PREVIEW" ] || printf '%s\n' -p "$a:$PREVIEW_PORTS:$PREVIEW_PORTS"
    is_loopback "$a" || lan=1
  done
  # Agent Canvas hands its key to every browser when this is set: only safe on loopback.
  [ -n "$lan" ] || printf '%s\n' -e AGENT_CANVAS_ALLOW_LAN_SESSION_KEY=true
  printf '%s\n' "$IMAGE:$OPENHANDS_TAG"
}

# api METHOD PATH [JSON]: call Agent Canvas from inside its container, where its key stays.
api() {
  docker exec -e M="$1" -e P="$2" -e D="${3:-}" "$NAME" sh -c '
    set -- -sf -m 120 -X "$M" -H "X-Session-API-Key: $(cat '"$KEY_FILE"')"
    [ -z "$D" ] || set -- "$@" -H "Content-Type: application/json" -d "$D"
    curl "$@" "http://127.0.0.1:18000$P"'
}

# profile_json MODEL -> the settings of one model of the local service. The input limit
# keeps a conversation inside the 32768 tokens of context that install.sh gives a model.
profile_json() {
  jq -cn --arg m "openai/$1" --arg u "http://host.docker.internal:$LLAMA_PORT/v1" \
    '{llm: {model: $m, base_url: $u, api_key: "local", max_input_tokens: 28000, max_output_tokens: 4096}}'
}

# One profile per model of the local service; 'qwen4' is used unless one was chosen already.
preset_models() {
  local profiles m i
  for i in $(seq 30); do profiles=$(api GET /api/profiles) && break; sleep 2; done
  [ -n "${profiles:-}" ] || { echo 'Agent Canvas does not answer yet: run this script again to preset the models.'; return 0; }
  for m in $(curl -sf -m 10 "http://127.0.0.1:$LLAMA_PORT/v1/models" | jq -r '.data[].id' | grep -E '^[A-Za-z0-9._-]+$'); do
    jq -e --arg m "$m" 'any(.profiles[]; .name == $m)' <<<"$profiles" >/dev/null ||
      api POST "/api/profiles/$m" "$(profile_json "$m")" >/dev/null
  done
  # By default the history is only summarised after 240 events: far too late for 32768 tokens.
  [ "$(api GET /api/settings | jq -r '.agent_settings.condenser.max_tokens // empty')" ] ||
    api PATCH /api/settings '{"agent_settings_diff":{"condenser":{"max_tokens":22000}}}' >/dev/null || true
  [ "$(jq -r '.active_profile // empty' <<<"$profiles")" ] || api POST /api/profiles/qwen4/activate >/dev/null ||
    echo "No model 'qwen4' in the local service: choose one in the page (Settings > LLM)."
}

install_door() {
  cat > /etc/systemd/system/llm-box-door.socket <<EOF
[Unit]
Description=llm-box: the model service for the containers of the Docker network $NET

[Socket]
ListenStream=$GATEWAY:$LLAMA_PORT
# The address appears only once Docker has created the network.
FreeBind=true

[Install]
WantedBy=sockets.target
EOF
  cat > /etc/systemd/system/llm-box-door.service <<EOF
[Unit]
Description=llm-box: relay to the model service
Requires=llm-box-door.socket

[Service]
ExecStart=/usr/lib/systemd/systemd-socket-proxyd 127.0.0.1:$LLAMA_PORT
DynamicUser=yes
PrivateTmp=yes
EOF
  systemctl daemon-reload
  systemctl enable --now llm-box-door.socket
}

remove() {
  docker rm -f "$NAME" 2>/dev/null || true
  docker network rm "$NET" 2>/dev/null || true
  systemctl disable --now llm-box-door.socket llm-box-door.service 2>/dev/null || true
  rm -f /etc/systemd/system/llm-box-door.socket /etc/systemd/system/llm-box-door.service
  systemctl daemon-reload
  command -v etckeeper >/dev/null && etckeeper commit 'llm-box: openhands removed' >/dev/null || true
  echo "Removed. Kept: $PROJECTS, the Docker volume 'openhands-data' (settings, conversations:"
  echo "'docker volume rm openhands-data' deletes it) and the package docker.io."
}

main() {
  local cmd=install a cli key
  while [ $# -gt 0 ]; do
    case $1 in
      key|remove) cmd=$1 ;;
      --listen) LISTEN+=("${2:-}"); shift ;;
      --preview) PREVIEW=1 ;;
      --projects) PROJECTS=${2:-}; shift ;;
      -h|--help) sed -n '4,10p' "$0"; exit 0 ;;
      *) fail "unknown option $1" ;;
    esac
    shift
  done
  [ "$(id -u)" = 0 ] || fail 'run as root: sudo ./openhands.sh'
  if [ $cmd = key ]; then
    key=$(docker exec "$NAME" cat "$KEY_FILE")
    # Too long to type on a phone: scan it, then paste.
    ! command -v qrencode >/dev/null || qrencode -t ansiutf8 <<<"$key"
    echo "$key"
    exit 0
  fi
  if [ $cmd = remove ]; then remove; exit 0; fi

  for a in ${LISTEN[@]+"${LISTEN[@]}"}; do
    [[ $a =~ ^[0-9]+\.[0-9]+\.[0-9]+\.[0-9]+$ ]] || fail "--listen takes an IPv4 address of this machine, got '$a'"
    [ "$a" != 0.0.0.0 ] || fail '--listen 0.0.0.0 would open the page on every network: name one address'
    ip -4 -o addr | grep -qF " $a/" || fail "this machine has no address $a"
  done
  [[ $PROJECTS = /* ]] || fail '--projects takes an absolute path'
  systemctl is-enabled --quiet llama 2>/dev/null || fail 'the model service is not installed: run ./install.sh first'

  say 'Docker'
  command -v docker >/dev/null || {
    apt-get update -qq
    # Debian 13 ships the 'docker' command apart from the daemon, Debian 12 inside docker.io.
    cli=$(apt-cache policy docker-cli); [[ $cli == *'Candidate: '[0-9]* ]] && cli=docker-cli || cli=''
    DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends docker.io $cli
  }
  docker network inspect "$NET" >/dev/null 2>&1 || docker network create --subnet "$SUBNET" --gateway "$GATEWAY" "$NET" >/dev/null
  say 'Door to the model service'
  install_door

  say "OpenHands Agent Canvas $OPENHANDS_TAG"
  docker pull "$IMAGE:$OPENHANDS_TAG"
  # The agent writes in /projects as the image's own user, and refuses to start otherwise.
  if [ ! -d "$PROJECTS" ]; then
    install -d "$PROJECTS"
    chown "$(docker run --rm --entrypoint id "$IMAGE:$OPENHANDS_TAG" -u)" "$PROJECTS"
  fi
  docker rm -f "$NAME" >/dev/null 2>&1 || true
  mapfile -t args < <(run_args ${LISTEN[@]+"${LISTEN[@]}"})
  docker run "${args[@]}" >/dev/null
  say 'Models'
  preset_models
  command -v etckeeper >/dev/null && etckeeper commit 'llm-box: openhands' >/dev/null || true

  say 'Done'
  cat <<EOF
Page: http://127.0.0.1:$WEB_PORT/canvas   (from your own computer: ssh -L $WEB_PORT:127.0.0.1:$WEB_PORT <this machine>)
EOF
  for a in ${LISTEN[@]+"${LISTEN[@]}"}; do
    echo "      http://$a:$WEB_PORT/canvas   (not encrypted; asks for the key: sudo ./openhands.sh key)"
  done
  cat <<EOF
EOF
  [ -z "$PREVIEW" ] || echo "A page the agent serves on a port $PREVIEW_PORTS: http://ADDRESS:PORT (same addresses, no key)."
  cat <<EOF
The models of the local service are preset (Settings > LLM): qwen4 unless you chose another.
Run this script again after adding a model to the service.
Projects are the folders of $PROJECTS: choose one with "Open Workspace".
Logs: docker logs $NAME
EOF
}

if [ "${BASH_SOURCE[0]}" = "$0" ]; then main "$@"; fi
