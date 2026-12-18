#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Optional: a WireGuard server on this machine, so that your own devices reach its pages
# (web.sh --listen) through an encrypted tunnel.
#   sudo ./wireguard.sh [--endpoint HOST:PORT]
#
# NOT TESTED on a real machine yet.
# What it adds: the packages wireguard-tools and qrencode, the interface wg0 (10.9.0.1/24,
# udp 51820) and the command 'vpn' to add your devices. A device reaches this machine only:
# nothing is forwarded to the rest of your network. --endpoint is the address devices call;
# by default this machine's address on the local network, which works at home only (from
# outside, forward udp 51820 on your router and give your public address).
set -euo pipefail
umask 077

HERE=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
DIR=/etc/wireguard
ADDRESS=10.9.0.1
PORT=51820
ENDPOINT=''

fail() { printf 'wireguard.sh failed: %s\n' "$*" >&2; exit 1; }

# server_conf -> wg0.conf. The private key stays in its own file, so that 'vpn' can rewrite
# this one freely.
server_conf() {
  cat <<EOF
[Interface]
Address = $ADDRESS/24
ListenPort = $PORT
PostUp = wg set %i private-key $DIR/server.key
# peers are appended below by vpn
EOF
}

main() {
  while [ $# -gt 0 ]; do
    case $1 in
      --endpoint) ENDPOINT=${2:-}; shift ;;
      -h|--help) sed -n '4,6p' "$0"; exit 0 ;;
      *) fail "unknown option $1" ;;
    esac
    shift
  done
  [ "$(id -u)" = 0 ] || fail 'run as root: sudo ./wireguard.sh'
  [ -z "$ENDPOINT" ] || [[ $ENDPOINT =~ ^[A-Za-z0-9.-]+:[0-9]+$ ]] || fail "--endpoint takes HOST:PORT, got '$ENDPOINT'"

  command -v wg >/dev/null && command -v qrencode >/dev/null || {
    apt-get update -qq
    DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends wireguard-tools qrencode
  }
  install -d -m 700 $DIR
  if [ ! -e $DIR/server.key ]; then
    wg genkey > $DIR/server.key
    wg pubkey < $DIR/server.key > $DIR/server.pub
  fi
  [ -e $DIR/wg0.conf ] || server_conf > $DIR/wg0.conf
  if [ -n "$ENDPOINT" ]; then
    echo "$ENDPOINT" > $DIR/endpoint
  elif [ ! -s $DIR/endpoint ]; then
    lan=$(ip -4 route get 1.1.1.1 | sed -n 's/.* src \([0-9.]*\).*/\1/p')
    [ -n "$lan" ] || fail 'no network address found: give --endpoint HOST:PORT'
    echo "$lan:$PORT" > $DIR/endpoint
  fi
  install -m 755 "$HERE/bin/vpn" /usr/local/sbin/vpn
  # Docker publishes pages on the tunnel's address: it must exist before Docker starts.
  install -d -m 755 /etc/systemd/system/docker.service.d
  printf '[Unit]\nAfter=wg-quick@wg0.service\n' > /etc/systemd/system/docker.service.d/99local_after-wireguard.conf
  chmod 644 /etc/systemd/system/docker.service.d/99local_after-wireguard.conf
  systemctl daemon-reload
  systemctl enable --now wg-quick@wg0
  command -v etckeeper >/dev/null && etckeeper commit 'llm-box: wireguard' >/dev/null || true

  cat <<EOF

WireGuard runs: this machine is $ADDRESS for your devices, which call $(cat $DIR/endpoint).
Add a device, in your own terminal (the QR code holds its private key):
  sudo vpn add telephone        then scan the code in the WireGuard app
  sudo vpn list
The agent's web page on the tunnel:  sudo ./web.sh --listen $ADDRESS
What comes next: llm-box
EOF
}

if [ "${BASH_SOURCE[0]}" = "$0" ]; then main "$@"; fi
