#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Optional: add Cloudroom core (https://github.com/davidondrej/cloudroom) and point its Pi
# harness at the local llama.cpp router. Run install.sh first.
#   sudo ./cloudroom.sh [--accept-new-installer]
#
# NOT TESTED on a real machine yet. Cloudroom is only tested by its authors on Ubuntu 24.04.
# What it adds: a service 'cloudroom' on 127.0.0.1:9840 (token in /etc/cloudroom/core.env),
# the users 'cloudroom' and 'cloudroom-agent', the folder /code. Agents run without asking.
set -euo pipefail

# sha256 of https://cloudroom.dev/install.sh as read on 2026-12-14.
REVIEWED=0772fa0b6776097e449dcba65339edf6083485b9c7a429db1644cc3faed32966
ENV=/etc/cloudroom/core.env

fail() { printf 'cloudroom.sh failed: %s\n' "$*" >&2; exit 1; }

[ "$(id -u)" = 0 ] || fail 'run as root: sudo ./cloudroom.sh'
command -v pi >/dev/null || fail "Pi is not installed: run ./install.sh first (without --no-agent)"

if [ ! -e $ENV ]; then
  installer=/root/cloudroom-install.sh
  curl -fsSL --proto '=https' -o "$installer" https://cloudroom.dev/install.sh
  if [ "$(sha256sum "$installer" | cut -d' ' -f1)" != $REVIEWED ] && [ "${1:-}" != --accept-new-installer ]; then
    fail "Cloudroom's installer changed since it was read. Read $installer, then run: sudo ./cloudroom.sh --accept-new-installer"
  fi
  bash "$installer"
fi

agent_home=$(getent passwd cloudroom-agent | cut -d: -f6)
install -d -m 700 -o cloudroom-agent -g cloudroom-agent "$agent_home/.pi" "$agent_home/.pi/agent"
if ! grep -q '^CLOUDROOM_PI_BINARY=' $ENV; then
  # The provider name 'llama.cpp' is the one Pi shows for '/login llama.cpp'; whether Cloudroom
  # hands LLAMA_BASE_URL on to Pi is not documented. If the first task fails, look here first.
  cat >> $ENV <<EOF
CLOUDROOM_PI_BINARY=$(command -v pi)
CLOUDROOM_PI_HOME=$agent_home/.pi/agent
CLOUDROOM_PI_PROVIDER=llama.cpp
CLOUDROOM_PI_MODEL=qwen4
LLAMA_BASE_URL=http://127.0.0.1:9931
EOF
fi
systemctl restart cloudroom
command -v etckeeper >/dev/null && etckeeper commit 'cloudroom' >/dev/null || true

cat <<'EOF'

Cloudroom core runs on 127.0.0.1:9840 (nothing is opened to the network).
From your own computer:  ssh -L 9840:127.0.0.1:9840 <this machine>
then, in the Cloudroom desktop app, connect to http://127.0.0.1:9840 with the token:
  sudo grep CLOUDROOM_TOKEN /etc/cloudroom/core.env
Start a session with the harness "pi". Logs: journalctl -u cloudroom -n 50
EOF
