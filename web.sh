#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Optional: llm-box-web, a light web page to work with the Pi agent on the local model. One
# Podman container per project; chat, files, a preview of the pages the agent writes, and a
# terminal. Run install.sh first. Debian 13.
#   sudo ./web.sh                          install or update, then start: open http://THIS_BOX
#                                          from the local network, with a name and a password
#   sudo ./web.sh --local-only [--listen ADDRESS]...   only 127.0.0.1 (SSH) and the ADDRESSes
#   sudo ./web.sh app [remove]             the page in a window of its own, on this computer's desktop
#   sudo ./web.sh password                 set the page's name and password (signs everyone out)
#   sudo ./web.sh user [add|password|admin|remove NAME]   the accounts, one for each person
#   sudo ./web.sh https on|off|status     an encrypted connection from the local network (more: llm-box help)
#   sudo ./web.sh key                      the server's own key (for scripts on the box)
#   sudo ./web.sh firewall                 rewrite the firewall table of an installed page (install.sh does)
#   sudo ./web.sh search key [NAME|off]    a paid search service instead of the free engines (see search_key)
#   sudo ./web.sh search on|off|status     online search in the chats: a search engine in a container (off unless turned on)
#   sudo ./web.sh remove                   stop and remove (projects and settings stay)
#
# Installed on one real machine (2026-12-18); the local-network part not yet.
# What it adds: the packages podman, passt (the containers' network), uidmap, nftables and
# cargo (to build the server); a user 'llmbox' without login or sudo who runs the page and the
# containers (rootless Podman); the service llm-box-web on port 9932 of every address, which
# the firewall opens to private addresses only (home network, VPN), never to the Internet; port
# 80 sent to it when nothing else uses port 80; one account (a name and a password), and more when
# you add them (each has their own chats and projects). The connection is not encrypted: fine on your own network, not on one you do not
# trust. The same firewall table keeps the user llmbox, and so every container, off the local
# network: a project with Internet reaches the outside only, and the local addresses it was given
# on the page (an ADDRESS:PORT each, when the permission 'addresses' is on): a helper of root,
# /usr/local/sbin/llm-box-web-addresses, started by systemd when the server's list changes,
# checks them and puts them in a set of the table. Each container is limited in memory,
# cores and processes (sized by the server from the machine), so that a project cannot take what
# the model service needs; a file /etc/llm-box/permissions, which only root can change, says what
# the page's users may do (sudo llm-box permissions); where the system does not let a user's services set such limits, a
# systemd drop-in for user@.service is added (Debian 13 needs none).
# Online search in the chats is not installed with the page: 'search on' pulls the image of
# SearXNG (a search engine that asks public search engines, AGPL-3.0-or-later, from Docker Hub)
# and writes /etc/llm-box/search, which only root can change. The page's server then runs one
# more container from it, as llmbox: the only part of the search that is online, kept off this
# box and the local network like every container, and to the web's two ports only.
set -euo pipefail

HERE=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
USER_NAME=llmbox
STATE=/var/lib/llm-box-web
PROJECTS=/srv/llm-box/projects
PORT=9932
LLAMA_PORT=9931
COMPLETE_PORT=9934  # the small model for code (llm-box complete), when it is on
# The further copies of the model, one a graphics card (bin/copies): a port a line.
COPIES_FILE=/etc/llm-box/copies
IMAGE=llm-box-agent
BIN=/usr/local/bin/llm-box-web
UNIT=/etc/systemd/system/llm-box-web.service
FW_UNIT=/etc/systemd/system/llm-box-web-firewall.service
FW_FILE=/etc/llm-box/web-firewall.nft
# The local addresses the projects may reach: root's helper (web-addresses.sh) fills the set
# 'allowed_local' of the firewall table from the list the server writes; systemd starts it when
# that list or the permissions change (the path unit) and after the table is loaded.
ADDR_BIN=/usr/local/sbin/llm-box-web-addresses
ADDR_UNIT=/etc/systemd/system/llm-box-web-addresses.service
ADDR_PATH_UNIT=/etc/systemd/system/llm-box-web-addresses.path
ADDR_LIST=$STATE/addresses
ADDR_STATUS=/run/llm-box-web-addresses
# The encrypted connection: root's helper (web-certificate.sh) keeps the certificate in HTTPS_DIR,
# a timer runs it every hour; the file 'on' in it says that the page is served with it.
HTTPS_DIR=/etc/llm-box/https
HTTPS_PORT=9933
NAMES_FILE=/etc/llm-box/names
CERT_BIN=/usr/local/sbin/llm-box-web-certificate
CERT_UNIT=/etc/systemd/system/llm-box-web-certificate.service
CERT_TIMER=/etc/systemd/system/llm-box-web-certificate.timer
# What the page's users may do: the server reads it at each request, 'llm-box permissions' writes it.
PERM_FILE=/etc/llm-box/permissions
DELEGATE_FILE=/etc/systemd/system/user@.service.d/llm-box-delegate.conf
# Online search in the chats. The file is root's word that it is on, and names the image the
# server may run (it never pulls one itself). The image is pinned: this tag, with these contents.
SEARCH_FILE=/etc/llm-box/search
# The paid search service and its key, when there is one: root's, and read by the page's server.
SEARCH_KEY_FILE=/etc/llm-box/search-key
SEARCH_REPOSITORY=docker.io/searxng/searxng
SEARCH_IMAGE=$SEARCH_REPOSITORY:2026.12.23-83df62b08@sha256:12a3ae4fb007c08a874606c05d9ba6d1a54e071c7dd1774c7929b3a4e53c8464
SEARCH_CONTAINER=llmbox-_search
# What the installed server was built from, readable by bin/llm-box (same fingerprint there).
BUILT=/usr/local/share/llm-box-web/built-from
# The desktop app (app/): same name as ID in app/src/main.rs, so the desktop knows its window.
APP_ID=io.github.ai_briones_lab.llmbox
APP_BIN=/usr/local/bin/llm-box-app
APP_BUILT=/usr/local/share/llm-box-app/built-from
APP_ENTRY=/usr/local/share/applications/$APP_ID.desktop
APP_ICON=/usr/local/share/icons/hicolor/scalable/apps/$APP_ID.svg
# In the unit of a page kept off the local network (--local-only); bin/llm-box reads it too.
LOCAL_ONLY_MARK='# llm-box: local-only'
PRIVATE='10.0.0.0/8, 127.0.0.0/8, 172.16.0.0/12, 192.168.0.0/16'
LISTEN=()
LOCAL_ONLY=''

say() { printf '\n== %s\n' "$*"; }
fail() { printf 'web.sh failed: %s\n' "$*" >&2; exit 1; }

# next_subid_range FILE -> "START-END": 65536 ids after the last range in /etc/subuid.
next_subid_range() {
  local start
  start=$(awk -F: 'BEGIN { m = 100000 } NF == 3 && $2 + $3 > m { m = $2 + $3 } END { print m }' "$1" 2>/dev/null || echo 100000)
  [ -n "$start" ] || start=100000
  echo "$start-$((start + 65535))"
}

# copy_ports -> the ports of the copies, one a line.
copy_ports() { grep -xE '994[1-9]' "$COPIES_FILE" 2>/dev/null || true; }


# nft_rules UID [lan|local] [port80|no-port80] [no-https|https|https443] -> the firewall table. Packets of that user (the
# page and, through pasta, every container) may answer connections, reach the model services and
# DNS, and go to the Internet; never to private, loopback or link-local addresses, except to
# the ADDRESS . PORT of the set allowed_local (empty when the table is loaded; root's helper
# fills it), and even those never when the address is this box's own. With lan, the
# page's port takes connections from private addresses only, and port80 sends port 80 to it. The
# same for the port of the encrypted page with https, and https443 sends port 443 to that one.
# The drops name the user: a packet the kernel makes itself (WireGuard's handshake to an endpoint
# with a private address) has no owner, and 'meta skuid != UID' does not match it either.
nft_rules() {
  local models="$LLAMA_PORT, $COMPLETE_PORT" copies
  copies=$(copy_ports | paste -sd, - | sed 's/,/, /g')
  models="{ $models${copies:+, $copies} }"

  local ports=$PORT
  case ${4:-no-https} in https*) ports="{ $PORT, $HTTPS_PORT }" ;; esac
  echo 'table inet llm_box_web {'
  if [ "${2:-local}" = lan ]; then
    cat <<EOF
  chain input {
    type filter hook input priority filter; policy accept;
    tcp dport $ports ip saddr != { $PRIVATE } drop
    meta nfproto ipv6 tcp dport $ports drop
  }
EOF
    if [ "${3:-}" = port80 ] || [ "${4:-}" = https443 ]; then
      echo '  chain prerouting {'
      echo '    type nat hook prerouting priority dstnat; policy accept;'
      [ "${3:-}" != port80 ] || echo "    fib daddr type local tcp dport 80 redirect to :$PORT"
      [ "${4:-}" != https443 ] || echo "    fib daddr type local tcp dport 443 redirect to :$HTTPS_PORT"
      echo '  }'
    fi
  fi
  cat <<EOF
  set allowed_local {
    type ipv4_addr . inet_service
  }
  chain output {
    type filter hook output priority filter; policy accept;
    meta skuid != $1 accept
    ct state established,related accept
    ip daddr 127.0.0.1 tcp dport $models accept
    meta l4proto { tcp, udp } th dport 53 accept
    meta skuid $1 fib daddr type != local ip daddr . tcp dport @allowed_local accept
    meta skuid $1 ip daddr { 0.0.0.0/8, 10.0.0.0/8, 100.64.0.0/10, 127.0.0.0/8, 169.254.0.0/16, 172.16.0.0/12, 192.168.0.0/16, 224.0.0.0/3 } drop
    meta skuid $1 ip6 daddr { ::/128, ::1/128, fc00::/7, fe80::/10, ff00::/8 } drop
  }
}
EOF
}

# exec_start [--lan | LISTEN...] -> the service's command line. 0.0.0.0 covers the VPN too.
exec_start() {
  local line a model
  if [ "${1:-}" = --lan ]; then
    line="$BIN --listen 0.0.0.0:$PORT"
  else
    line="$BIN --listen 127.0.0.1:$PORT"
    for a in "$@"; do line+=" --listen $a:$PORT"; done
  fi
  if https_is_on; then
    if [ "${1:-}" = --lan ]; then
      line+=" --https 0.0.0.0:$HTTPS_PORT"
      ! grep -q "redirect to :$HTTPS_PORT" "$FW_FILE" 2>/dev/null || line+=' --https-port 443'
    else
      for a in "$@"; do line+=" --https $a:$HTTPS_PORT"; done
    fi
  fi
  line+=" --projects $PROJECTS --state $STATE --router http://127.0.0.1:$LLAMA_PORT --image localhost/$IMAGE"
  for a in $(copy_ports); do line+=" --copy http://127.0.0.1:$a"; done
  # The agent's first model, as install.sh chose it for the terminal agent.
  model=$(sed -n 's/.*"defaultModel": *"\([^"]*\)".*/\1/p' /home/agent/.pi/agent/settings.json 2>/dev/null | head -1)
  [ -z "$model" ] || line+=" --default-model $model"
  echo "$line"
}

# delegate_conf -> the drop-in for user@.service that lets the services of a user (here: Podman's
# containers) limit processes, memory and cores. The line is the one systemd 257 ships itself.
delegate_conf() {
  cat <<EOF
# Written by llm-box (web.sh), removed by 'web.sh remove'. Rootless Podman limits the memory,
# the cores and the processes of each project's container: for that, systemd must hand these
# cgroup controllers to the user's own systemd.
[Service]
Delegate=pids memory cpu
EOF
}

# controllers_missing FILE -> which of memory, cpu and pids a cgroup.controllers file lacks.
controllers_missing() {
  local have c out=''
  have=" $(tr '\n' ' ' 2>/dev/null < "$1" || true) "
  for c in memory cpu pids; do [[ $have == *" $c "* ]] || out+="${out:+ }$c"; done
  echo "$out"
}

# without_limits -> the projects among the lines "CONTAINER [LIMITS]" whose container was
# created before there were limits.
without_limits() {
  awk 'NF == 1 && sub(/^llmbox-/, "", $1) { print $1 }' | paste -sd' ' -
}

as_user() { # as_user COMMAND... : runs as llmbox with its rootless Podman environment
  local uid; uid=$(id -u $USER_NAME)
  (cd "$STATE" && runuser -u $USER_NAME -- env HOME=$STATE XDG_RUNTIME_DIR=/run/user/$uid \
    DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/$uid/bus CARGO_HOME=$STATE/.cargo "$@")
}

install_user() {
  if ! id $USER_NAME >/dev/null 2>&1; then
    useradd --system --user-group --create-home --home-dir $STATE --shell /usr/sbin/nologin $USER_NAME
  fi
  chmod 700 $STATE
  grep -q "^$USER_NAME:" /etc/subuid || usermod --add-subuids "$(next_subid_range /etc/subuid)" $USER_NAME
  grep -q "^$USER_NAME:" /etc/subgid || usermod --add-subgids "$(next_subid_range /etc/subgid)" $USER_NAME
  # Rootless Podman needs the user's runtime folder and systemd instance, also without a login.
  loginctl enable-linger $USER_NAME
  local uid i; uid=$(id -u $USER_NAME)
  for i in $(seq 30); do [ -S /run/user/$uid/bus ] && break; sleep 1; done
  [ -d /run/user/$uid ] || fail "/run/user/$uid did not appear (systemd-logind)"
  install_delegation "$uid"
  if [ ! -d $PROJECTS ]; then
    install -d -m 755 "$(dirname $PROJECTS)"
    install -d -o $USER_NAME -g $USER_NAME -m 750 $PROJECTS
  elif [ "$(stat -c %U $PROJECTS)" != $USER_NAME ]; then
    echo "Note: $PROJECTS exists and belongs to $(stat -c %U $PROJECTS); giving it to $USER_NAME."
    chown -R $USER_NAME:$USER_NAME $PROJECTS
  fi
}

# install_delegation UID. The containers' limits need the cgroup controllers memory, cpu and pids
# in the user's own systemd. Debian 13 (systemd 257) hands them over by itself: then nothing is
# written. Where one is missing, the drop-in is written and the user's systemd started again (its
# containers stop; the page starts them when needed). Still missing after that: said here, and
# the server leaves that limit out.
install_delegation() {
  local uid=$1 cg missing
  cg=${CGROUP_ROOT:-/sys/fs/cgroup}/user.slice/user-$uid.slice/user@$uid.service/cgroup.controllers
  missing=$(controllers_missing "$cg")
  [ -n "$missing" ] || return 0
  if ! delegate_conf | cmp -s - "$DELEGATE_FILE"; then
    install -d -m 755 "$(dirname "$DELEGATE_FILE")"
    delegate_conf > "$DELEGATE_FILE"
    systemctl daemon-reload
    systemctl restart "user@$uid.service"
    for _ in $(seq 30); do [ -S "/run/user/$uid/bus" ] && break; sleep 1; done
    missing=$(controllers_missing "$cg")
  fi
  [ -z "$missing" ] ||
    echo "Note: this system does not let $USER_NAME limit: $missing. The projects' containers run without that limit."
}

# The sources of the page or of the app, so llm-box can tell when the folder holds a newer version.
web_fingerprint() {
  (cd "$1" && find . -type f ! -path './target/*' -print0 | LC_ALL=C sort -z | xargs -0 sha256sum | sha256sum | cut -d' ' -f1)
}

build_server() {
  install -d -o $USER_NAME -g $USER_NAME $STATE/src
  cp -r "$HERE/web/." $STATE/src/
  rm -rf $STATE/src/target
  chown -R $USER_NAME:$USER_NAME $STATE/src
  as_user cargo build --release --locked --manifest-path $STATE/src/Cargo.toml --target-dir $STATE/build
  install -m 755 $STATE/build/release/llm-box-web $BIN
  install -d -m 755 "$(dirname $BUILT)"
  web_fingerprint "$HERE/web" > $BUILT
}

build_image() {
  as_user podman build --pull=newer -t $IMAGE -f $STATE/src/Containerfile $STATE/src
}

# port80_user [PORT] -> what listens on port 80, or on PORT (empty when it is free).
port80_user() {
  local p=${1:-80}
  ss -Htlnp "sport = :$p" 2>/dev/null | sed -n 's/.*users:(("\([^"]*\)".*/\1/p' | sort -u | paste -sd, - |
    grep . || { ss -Htln "sport = :$p" 2>/dev/null | grep -q . && echo 'another program'; } || true
}

# lan_address -> this box's address on the local network.
lan_address() {
  ip -4 route get 1.1.1.1 2>/dev/null | sed -n 's/.* src \([0-9.]*\).*/\1/p'
}

# fw_unit -> the service that loads the table. PartOf: reloading nftables.conf (which often
# starts with 'flush ruleset') reloads this too. A table just loaded has an empty set: the
# helper fills it again ('-': the table stays when the helper fails, with the set empty).
fw_unit() {
  cat <<EOF
[Unit]
Description=llm-box-web: the page's port for private addresses only, the containers off the local network
After=nftables.service
PartOf=nftables.service

[Service]
Type=oneshot
RemainAfterExit=yes
ExecStartPre=-/usr/sbin/nft delete table inet llm_box_web
ExecStart=/usr/sbin/nft -f $FW_FILE
ExecStartPost=-$ADDR_BIN
ExecStop=/usr/sbin/nft delete table inet llm_box_web

[Install]
WantedBy=multi-user.target
EOF
}

# addr_unit, addr_path_unit -> the helper as a service, and what starts it: a change of the
# server's list or of the permissions (both are replaced by a new file each time).
addr_unit() {
  cat <<EOF
[Unit]
Description=llm-box-web: the local addresses the projects may reach, into the firewall
After=llm-box-web-firewall.service

[Service]
Type=oneshot
ExecStart=$ADDR_BIN
EOF
}
addr_path_unit() {
  cat <<EOF
[Unit]
Description=llm-box-web: watches the local addresses the projects may reach

[Path]
PathChanged=$ADDR_LIST
PathChanged=$PERM_FILE
Unit=llm-box-web-addresses.service

[Install]
WantedBy=multi-user.target
EOF
}

# put_file MODE FILE: writes what it reads to FILE (root's, MODE) when FILE does not hold it
# already. 0 when it wrote.
put_file() {
  local tmp; tmp=$(mktemp)
  cat > "$tmp"
  if cmp -s "$tmp" "$2"; then rm -f "$tmp"; return 1; fi
  install -d -m 755 "$(dirname "$2")"
  install -o root -g root -m "$1" "$tmp" "$2" || { rm -f "$tmp"; fail "$2 cannot be written"; }
  rm -f "$tmp"
}

# install_addresses -> the helper and its units, as this version has them. 0 when one changed.
install_addresses() {
  local changed=1
  ! put_file 755 $ADDR_BIN < "$HERE/web-addresses.sh" || changed=0
  ! addr_unit | put_file 644 $ADDR_UNIT || changed=0
  ! addr_path_unit | put_file 644 $ADDR_PATH_UNIT || changed=0
  ! fw_unit | put_file 644 $FW_UNIT || changed=0
  return $changed
}

# Fills the set of the loaded table now. The helper says itself what it refused.
run_addresses() { $ADDR_BIN || true; }

install_firewall() {
  local mode=lan port80=no-port80 https=no-https
  install -d -m 755 /etc/llm-box
  if [ -n "$LOCAL_ONLY" ]; then mode=local
  elif [ -z "$(port80_user)" ]; then port80=port80
  fi
  if https_is_on; then
    https=https
    [ -n "$(port80_user 443)" ] || https=https443
  fi
  nft_rules "$(id -u $USER_NAME)" $mode $port80 $https > $FW_FILE
  nft -c -f $FW_FILE || fail "the firewall rules do not load (see above)"
  install_addresses || true
}

# What the people who use the page may do. A first install allows everything; a file that is
# there is the person's own choice and is never rewritten, only kept root's: the page's server
# (user llmbox) and the containers must not be able to change it.
install_permissions() {
  install -d -m 755 "$(dirname "$PERM_FILE")"
  [ -e "$PERM_FILE" ] || cat > "$PERM_FILE" <<'EOF'
# llm-box: what the people who use the page may do. One "NAME = on" or "NAME = off" a line;
# a name that is not here is on. Change it with: sudo llm-box permissions NAME on|off
# The list of names and what each one means: llm-box permissions
EOF
  chown root:root "$PERM_FILE"
  chmod 644 "$PERM_FILE"
}

# fw_mode FILE -> "lan|local port80|no-port80 no-https|https|https443": what an installed firewall file was written with.
fw_mode() {
  local mode=local port80=no-port80 https=no-https
  ! grep -q 'hook input' "$1" || mode=lan
  ! grep -q "redirect to :$PORT" "$1" || port80=port80
  ! grep -q "dport { $PORT, $HTTPS_PORT }" "$1" || https=https
  ! grep -q "redirect to :$HTTPS_PORT" "$1" || https=https443
  echo "$mode $port80 $https"
}

# Rewrites the firewall file of an installed page with the rules of this version, same choices
# (local network, port 80; port 80 is taken when it has become free), and loads it in one step: the page and its containers keep running,
# and are at no moment without the rules. install.sh runs it, so llm-box update brings a
# corrected table without rebuilding the page. The helper for the projects' local addresses and
# its units come with it; a table loaded anew has an empty set, which the helper fills again.
cmd_firewall() {
  [ -e $FW_FILE ] && id $USER_NAME >/dev/null 2>&1 || { echo 'The page is not installed: no firewall table to refresh.'; return 0; }
  local new mode table='' helper='' active='' freed=''
  new=$(mktemp)
  mode=$(fw_mode $FW_FILE)
  # What had port 80 at the install is gone: the page takes it, as a new install would.
  if [[ $mode = 'lan no-port80 '* ]] && [ -z "$(port80_user)" ]; then mode=${mode/no-port80/port80} freed=1; fi
  # shellcheck disable=SC2086  # three words: the mode, port 80, https
  nft_rules "$(id -u $USER_NAME)" $mode > "$new"
  if cmp -s "$new" $FW_FILE; then rm -f "$new"
  else
    nft -c -f "$new" || { rm -f "$new"; fail "the new firewall rules do not load (see above); $FW_FILE is unchanged"; }
    install -m 644 "$new" $FW_FILE; rm -f "$new"
    table=1
  fi
  ! systemctl is-active --quiet llm-box-web-firewall.service || active=1
  if [ -n "$table" ] && [ -n "$active" ]; then
    { printf 'table inet llm_box_web\ndelete table inet llm_box_web\n'; cat $FW_FILE; } | nft -f - ||
      fail "the new firewall rules were written but not loaded: systemctl restart llm-box-web-firewall"
  fi
  if install_addresses; then
    helper=1
    systemctl daemon-reload
    systemctl enable --now llm-box-web-addresses.path ||
      echo 'Warning: llm-box-web-addresses.path did not start: the local addresses of the projects are not let through.'
  fi
  [ -n "$table$helper" ] || return 0
  [ -z "$active" ] || run_addresses
  command -v etckeeper >/dev/null && etckeeper commit 'llm-box: web firewall' >/dev/null || true
  echo "The page's firewall table was brought up to date ($FW_FILE)."
  [ -z "$freed" ] || echo "Port 80 is free now: the page opens without :$PORT in its address."
}

# The copies of the model changed (bin/copies): the server and the firewall learn it.
cmd_copies() {
  [ -e $UNIT ] || return 0
  local more='' a
  for a in $(copy_ports); do more+=" --copy http://127.0.0.1:$a"; done
  sed -i -E "/^ExecStart=/ { s# --copy [^ ]+##g; s#\$#$more# }" $UNIT
  cmd_firewall
  systemctl daemon-reload
  systemctl try-restart llm-box-web.service
}

install_service() {
  local uid after='' mark='' start; uid=$(id -u $USER_NAME)
  if [ -n "$LOCAL_ONLY" ]; then
    mark=$LOCAL_ONLY_MARK
    start=$(exec_start "${LISTEN[@]}")
    for a in "${LISTEN[@]}"; do [[ $a =~ ^10\.9\.0\. ]] && after=' wg-quick@wg0.service'; done
  else
    start=$(exec_start --lan)
  fi
  # Requires the firewall: without it, a project with Internet would reach the local network,
  # and the page would be open to any address.
  cat > $UNIT <<EOF
$mark
[Unit]
Description=llm-box-web: the agent's web page (port $PORT)
After=network-online.target llama.service llm-box-web-firewall.service$after
Wants=network-online.target
Requires=llm-box-web-firewall.service

[Service]
User=$USER_NAME
Group=$USER_NAME
Environment=HOME=$STATE XDG_RUNTIME_DIR=/run/user/$uid DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/$uid/bus
WorkingDirectory=$STATE
ExecStart=$start
Restart=on-failure
RestartSec=5

[Install]
WantedBy=multi-user.target
EOF
  systemctl daemon-reload
  # Restart, not start: the rules may have changed (local network, port 80).
  systemctl enable llm-box-web-firewall.service
  systemctl restart llm-box-web-firewall.service
  # Restart: its unit may have changed. It watches for the server's list from now on.
  systemctl enable llm-box-web-addresses.path
  systemctl restart llm-box-web-addresses.path ||
    echo 'Warning: llm-box-web-addresses.path did not start: the local addresses of the projects are not let through.'
  systemctl enable llm-box-web.service
  systemctl restart llm-box-web.service
}

cmd_install() {
  while [ $# -gt 0 ]; do
    case $1 in
      --listen) [[ ${2:-} =~ ^[0-9.]+$ ]] || fail "--listen takes an IPv4 address, got '${2:-}'"; LISTEN+=("$2"); shift ;;
      --local-only) LOCAL_ONLY=1 ;;
      *) fail "unknown option $1" ;;
    esac
    shift
  done
  [ ${#LISTEN[@]} = 0 ] || [ -n "$LOCAL_ONLY" ] ||
    fail '--listen goes with --local-only: without it the page is on every address of this box'
  . /etc/os-release
  [ "${ID:-}" = debian ] && [ "${VERSION_ID:-}" = 13 ] || fail "made for Debian 13 (rootless Podman with pasta), this is ${PRETTY_NAME:-unknown}"
  systemctl cat llama.service >/dev/null 2>&1 || echo 'Warning: the model service (llama) is not installed: run install.sh first.'

  say 'Packages'
  apt-get update -qq
  DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
    podman passt uidmap dbus-user-session nftables cargo ca-certificates git
  say "User $USER_NAME"
  install_user
  say 'Building the server (a few minutes the first time)'
  build_server
  say "Building the agent's container image"
  build_image
  if search_is_on; then
    # The choice stays through an update; the image is the one of this version.
    say 'The search engine of the chats (online search is on)'
    search_install || echo 'Warning: the image of the search engine could not be pulled: online search may not work (sudo llm-box search on).'
  fi
  say 'Firewall and service'
  if https_is_on; then install_certificate || fail 'the certificate of the encrypted page is not right (see above)'; fi
  install_firewall
  install_permissions
  # Asked before the service starts: the server then removes the containers without limits.
  local old
  old=$(as_user podman ps -a --filter label=llm-box=agent --format '{{.Names}} {{index .Labels "llm-box.limits"}}' 2>/dev/null | without_limits) || true
  install_service
  command -v etckeeper >/dev/null && etckeeper commit 'llm-box: web page' >/dev/null || true
  if [ ! -s $STATE/account ]; then
    if [ -t 0 ]; then
      say 'The name and password everyone will type to open the page'
      cmd_password || echo 'Not set. Later: sudo llm-box password'
    fi
  fi

  local a taken
  echo
  echo 'The page runs.'
  if [ -n "$LOCAL_ONLY" ]; then
    echo "  on this machine or through SSH (ssh -L $PORT:127.0.0.1:$PORT <box>): http://127.0.0.1:$PORT"
    for a in "${LISTEN[@]}"; do echo "  on http://$a:$PORT"; done
  else
    taken=$(port80_user)
    if [ -z "$taken" ]; then
      echo "  From any computer or phone on this network, open:  http://$(lan_address)"
    else
      echo "  From any computer or phone on this network, open:  http://$(lan_address):$PORT"
      echo "  (port 80 is used by $taken; without it the address would need no :$PORT)"
    fi
  fi
  if [ -s $STATE/account ]; then
    echo '  It asks for the name and password you chose. To change them: sudo llm-box password'
  else
    echo '  No name and password yet, nobody can sign in: sudo llm-box password'
  fi
  [ -z "$old" ] || cat <<EOF
  New: each project's container is limited in memory, cores and processes. The containers made
  before were removed and are made anew at their project's next start: $old.
  What was installed in them is kept, and so are files and conversations.
EOF
  if https_is_on; then echo; https_status
  else echo '  Not encrypted: fine on your own network, not on one you do not trust (llm-box https on).'
  fi
  echo 'What comes next: llm-box'
}

https_is_on() { [ -e "$HTTPS_DIR/on" ]; }

cert_unit() {
  cat <<EOF
[Unit]
Description=llm-box-web: keeps the certificate of the encrypted page
After=network-online.target

[Service]
Type=oneshot
ExecStart=$CERT_BIN
EOF
}
cert_timer() {
  cat <<EOF
[Unit]
Description=llm-box-web: looks after the certificate every hour (new address, renewal)

[Timer]
OnBootSec=1min
OnUnitActiveSec=1h

[Install]
WantedBy=timers.target
EOF
}

# The helper, as this version has it, a certificate made or taken now, and the timer.
install_certificate() {
  command -v openssl >/dev/null || DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends openssl
  put_file 755 $CERT_BIN < "$HERE/web-certificate.sh" || true
  cert_unit | put_file 644 $CERT_UNIT || true
  cert_timer | put_file 644 $CERT_TIMER || true
  $CERT_BIN "$@" || return 1
  systemctl daemon-reload
  systemctl enable --now llm-box-web-certificate.timer
}

# Puts the page back as it was installed (local network or not, the same addresses), now with or
# without the encrypted port.
serve_again() {
  LOCAL_ONLY='' LISTEN=()
  if grep -qx "$LOCAL_ONLY_MARK" $UNIT; then
    LOCAL_ONLY=1
    mapfile -t LISTEN < <(sed -n '/^ExecStart=/p' $UNIT | grep -oE -- '--listen [0-9.]+' | cut -d' ' -f2 | grep -vx '127.0.0.1')
  fi
  install_firewall
  install_service
}

# https_url -> the encrypted page's address from the network, by the box's address.
https_url() {
  local port=":$HTTPS_PORT" a
  ! grep -q "redirect to :$HTTPS_PORT" "$FW_FILE" 2>/dev/null || port=''
  a=$(lan_address)
  # With a certificate from elsewhere, by its name.
  [ ! -e "$HTTPS_DIR/own" ] || a=$(cert_names | head -1)
  echo "https://${a:-THIS_BOX}$port"
}

# cert_names -> the names the certificate served is for, without those with a star.
cert_names() {
  openssl x509 -in "$HTTPS_DIR/cert.pem" -noout -ext subjectAltName 2>/dev/null | grep -oE 'DNS:[^, ]+' | cut -d: -f2 | grep -v '[*]'
}

https_status() {
  if ! https_is_on; then
    echo 'Encrypted connection: off. Who listens on your network could read what goes to the page and back.'
    echo 'To turn it on: sudo llm-box https on'
    return 0
  fi
  echo "Encrypted connection: on, at $(https_url)"
  echo "  the certificate is good until $(openssl x509 -in $HTTPS_DIR/cert.pem -noout -enddate | cut -d= -f2), and for: $(openssl x509 -in $HTTPS_DIR/cert.pem -noout -ext subjectAltName | grep -oE '(DNS|IP Address):[^, ]+' | sed 's/^[^:]*://' | paste -sd' ' -)"
  if [ -e $HTTPS_DIR/own ]; then
    echo "  it is yours ($(sed -n 's/^certificate *= *//p' $HTTPS_DIR/own)): a new one put there is taken within the hour"
    return 0
  fi
  cat <<EOF
  it is made and renewed by this box, so each device has to be told once to trust it: open
  http://$(lan_address)$(grep -q "redirect to :$PORT" $FW_FILE || echo ":$PORT") on the device, which says how. The device then shows this fingerprint (SHA-256):
  $(openssl x509 -in $HTTPS_DIR/ca.crt -noout -fingerprint -sha256 | cut -d= -f2)
EOF
}

# The encrypted connection to the page: on, off, how it stands, or a certificate from elsewhere.
cmd_https() {
  local what=${1:-status} name
  [ -x $BIN ] && [ -e $UNIT ] || fail 'the page is not installed: sudo ./web.sh'
  case $what in
    status) https_status ;;
    on|new-authority|own)
      if grep -qx "$LOCAL_ONLY_MARK" $UNIT && ! grep -qE -- '--listen [1-9][0-9]*\.[0-9.]+:[0-9]+ .*--listen ' $UNIT; then
        fail 'the page is kept on this machine (--local-only): there is no network to protect it on'
      fi
      install -d -m 755 $HTTPS_DIR
      case $what in
        own)
          [ $# = 3 ] && [ -r "$2" ] && [ -r "$3" ] || fail 'say which files: llm-box https own CERTIFICATE KEY (the certificate with those above it, both as PEM)'
          printf '# The certificate of the page, copied from these files when they change.\ncertificate = %s\nkey = %s\n' "$(realpath -s "$2")" "$(realpath -s "$3")" > $HTTPS_DIR/own ;;
        on) [ $# = 1 ] || fail 'https on takes nothing more' ;;
        new-authority) [ ! -e $HTTPS_DIR/own ] || fail 'the page has a certificate of your own (llm-box https off, then on, goes back to the box'"'"'s)' ;;
      esac
      if [ "$what" = new-authority ]; then install_certificate new-authority; else install_certificate; fi || {
        [ "$what" != own ] || rm -f $HTTPS_DIR/own
        fail 'nothing is changed: the certificate is not right (see above)'; }
      if [ "$what" = own ]; then
        # The page answers to names it knows only (see web/src/hosts.rs).
        for name in $(cert_names); do
          grep -qixF -- "$name" $NAMES_FILE 2>/dev/null || { echo "$name" >> $NAMES_FILE; chmod 644 $NAMES_FILE; echo "The page answers to $name now ($NAMES_FILE)."; }
        done
      fi
      touch $HTTPS_DIR/on
      serve_again
      echo; https_status
      echo '  Everyone signs in once more, at the new address. On this machine, and through SSH, the page stays'
      echo "  at http://127.0.0.1:$PORT." ;;
    off)
      https_is_on || { echo 'The encrypted connection is off already.'; return 0; }
      systemctl disable --now llm-box-web-certificate.timer 2>/dev/null || true
      rm -f $HTTPS_DIR/on $HTTPS_DIR/own
      serve_again
      echo 'Off: the page is at the address it had before, without encryption. The box keeps its own certificate, so'
      echo 'devices that trust it need nothing if you turn this on again.' ;;
    *) fail "https takes on, off, status, own or new-authority, got '$what'" ;;
  esac
}

# search_file -> root's file that turns the online search on, with the image of this version.
search_file() {
  cat <<EOF
# llm-box: online search in the chats of the page is ON. Written by 'sudo llm-box search on',
# removed by 'sudo llm-box search off'. The page's server runs the search container from this
# image and from no other.
image = $SEARCH_IMAGE
EOF
}

# search_is_on -> 0 when root turned the online search on.
search_is_on() { grep -q '^image *= *[^ ]' "$SEARCH_FILE" 2>/dev/null; }

# ask_server METHOD PATH [SECONDS] -> the page's own answer, asked on this machine with its key.
ask_server() {
  curl -sS --max-time "${3:-20}" -X "$1" -H "Authorization: Bearer $(cat $STATE/key)" "http://127.0.0.1:$PORT$2"
}

# The image of this version, pulled by llmbox, and root's file naming it. A search container
# made from an earlier image goes: the server makes it anew from the file. Earlier images go too.
search_install() {
  local keep old
  as_user podman pull "$SEARCH_IMAGE" || return 1
  as_user podman rm -f -t 2 $SEARCH_CONTAINER >/dev/null 2>&1 || true
  search_file | put_file 644 $SEARCH_FILE || true
  keep=$(as_user podman image inspect -f '{{.Id}}' "$SEARCH_IMAGE" 2>/dev/null) || return 0
  for old in $(as_user podman images -q --no-trunc "$SEARCH_REPOSITORY" 2>/dev/null | sort -u); do
    [ "${old#sha256:}" = "${keep#sha256:}" ] || as_user podman rmi "$old" >/dev/null 2>&1 || true
  done
}

# search_service [NAME] -> what people read about a paid service: its name, then where its key is made.
# The same words as SERVICES in web/src/searchbox.rs.
search_service() {
  case ${1:-} in
    brave) echo Brave https://api-dashboard.search.brave.com ;;
    exa) echo Exa https://dashboard.exa.ai/api-keys ;;
    *) return 1 ;;
  esac
}
search_key_name() { sed -n 's/^service *= *//p' "$SEARCH_KEY_FILE" 2>/dev/null | head -1; }

search_key_line() {
  local name
  if name=$(search_service "$(search_key_name)"); then echo "Search service: ${name%% *}, with a key ($SEARCH_KEY_FILE)"
  elif [ -e "$SEARCH_KEY_FILE" ]; then echo "Search service: $SEARCH_KEY_FILE cannot be used (sudo llm-box search key NAME)"
  else echo 'Search service: none, the free engines DuckDuckGo and Mojeek are asked'; fi
}

search_key_words() {
  local name url; read -r name url <<<"$(search_service "$1")"
  cat <<EOF
Online search with $name, a paid service, instead of the free engines.

  - You need an account of your own at $name, and a key from it: $url
    $name counts each search. Look at its prices, and set a limit there if it offers one.
  - The words of each search go to $name alone, from your home address and under your account.
    DuckDuckGo and Mojeek are not asked any more, not even when $name does not answer.
EOF
  case $1 in
    brave) echo '  - Its terms (read on 2026-12-30) forbid keeping search results longer than needed. llm-box keeps
    them in the conversations until those are deleted: ask Brave whether that is allowed for you.' ;;
    exa) echo '  - Its terms, as others report them (2026-12), let it keep the words and use them to improve its
    service, unless you pay for a plan without that.' ;;
  esac
  echo "  - The key stays on this box, in $SEARCH_KEY_FILE. Back to the free engines: sudo llm-box search key off"
}

# The container is made anew with the settings as they are now, and the key is tried with one search.
search_again() {
  local said
  if ! search_is_on; then echo 'Online search itself is off. To turn it on: sudo llm-box search on'; return 0; fi
  as_user podman rm -f -t 2 $SEARCH_CONTAINER >/dev/null 2>&1 || true
  said=$(ask_server POST /api/chat/search/start 180 2>&1) || true
  echo "${said:-The page does not answer: llm-box web}"
  [[ $said == 'The search container runs'* ]]
}

# search_key [NAME|off]: the key is asked for, never taken as a word of the command (others could read it there).
search_key() {
  local name key
  case ${1:-} in
    '')
      search_key_line
      echo 'To use a paid one: sudo llm-box search key brave, or: sudo llm-box search key exa'
      return 0 ;;
    off)
      [ -e "$SEARCH_KEY_FILE" ] || { echo 'There is no key: the free engines are asked.'; return 0; }
      rm -f "$SEARCH_KEY_FILE"
      echo 'The key is removed from this box (it stays valid until you delete it in your account there).'
      search_again; return ;;
  esac
  name=$(search_service "$1") || fail "no such search service: '$1' (brave or exa)"
  id $USER_NAME >/dev/null 2>&1 || fail 'online search belongs to the page, which is not installed: sudo ./web.sh'
  search_key_words "$1"; echo
  read -rsp "The key of ${name%% *} (not shown, empty: nothing changes): " key || true; echo
  [ -n "$key" ] || { echo 'Nothing changed.'; return 0; }
  [[ $key =~ ^[A-Za-z0-9._-]{8,200}$ ]] || fail 'that is not a key: 8 to 200 letters, digits, dots, dashes or underscores'
  # For root alone from its first moment, then for the page's server too.
  if ! { (umask 077; printf '# llm-box: the paid search service of the chats. sudo llm-box search key\nservice = %s\nkey = %s\n' "$1" "$key" > "$SEARCH_KEY_FILE.new") &&
    chown "root:$USER_NAME" "$SEARCH_KEY_FILE.new" && chmod 640 "$SEARCH_KEY_FILE.new" && mv "$SEARCH_KEY_FILE.new" "$SEARCH_KEY_FILE"; }; then
    rm -f "$SEARCH_KEY_FILE.new"; fail "$SEARCH_KEY_FILE cannot be written"
  fi
  search_again || { echo 'The key is kept. Another one: the same command again. Without: sudo llm-box search key off'; return 1; }
}

# search_words -> what turning the search on means, said before anything is done.
search_words() {
  cat <<EOF
Online search for the chats of the page.

What it does: in a chat, with "Search online" switched on, the model may search the web and
read web pages to answer. Without it, nothing of a chat ever leaves this box.

What leaves this box, from your home address:
  - the words of each search, to two public search engines (DuckDuckGo and Mojeek),
    through SearXNG, a search engine that runs here in a container of its own;
  - a request for each page the model reads, to the site of that page.
Nothing else of the conversation is sent. The model writes the searches itself, so they hold
what it thinks is needed to answer.

What it cannot do: the search container reaches the web only (ports 80 and 443 of public
addresses). This box, your local network and the other containers are closed to it, by its own
network rules and by the firewall table of the page. It publishes no port. The chat's own
container stays without any network.

To turn it off again: sudo llm-box search off
To keep it installed but out of the page: sudo llm-box permissions search off
EOF
}

search_on() {
  [ -x $BIN ] && id $USER_NAME >/dev/null 2>&1 || fail 'online search belongs to the page, which is not installed: sudo ./web.sh'
  search_words
  [ -z "$(search_key_name)" ] || { printf '\nInstead of these two engines, as you chose. '; search_key_line; }
  say 'Getting the search engine (SearXNG, AGPL-3.0-or-later, from Docker Hub, about 100 MB)'
  search_install || fail 'the image of the search engine could not be pulled (see above): online search stays as it was'
  command -v etckeeper >/dev/null && etckeeper commit 'llm-box: online search on' >/dev/null || true
  say 'Starting it'
  local said
  if said=$(ask_server POST /api/chat/search/start 180 2>&1) && [[ $said == 'The search container runs'* ]]; then
    echo "$said"
    echo 'Online search is on: the switch "Search online" shows in the chats (reload the page).'
  else
    echo "It is turned on, but did not start: ${said:-the page does not answer}"
    echo 'Look at: llm-box search status, and journalctl -u llm-box-web -n 30'
    return 1
  fi
}

search_off() {
  rm -f $SEARCH_FILE $SEARCH_KEY_FILE
  if id $USER_NAME >/dev/null 2>&1; then
    as_user podman rm -f -t 2 $SEARCH_CONTAINER >/dev/null 2>&1 || true
    as_user sh -c "podman images -q $SEARCH_REPOSITORY | sort -u | xargs -r podman rmi -f" >/dev/null 2>&1 || true
  fi
  rm -rf $STATE/search
  command -v etckeeper >/dev/null && etckeeper commit 'llm-box: online search off' >/dev/null || true
  echo 'Online search is off: its container, its image, its settings and a key are removed, the switch is'
  echo 'gone from the chats, and nothing of a chat leaves this box. To turn it on again: sudo llm-box search on'
}

search_status() {
  if ! search_is_on; then
    echo 'Online search: off (not installed). To turn it on: sudo llm-box search on'
    return 0
  fi
  echo "Online search: on ($SEARCH_FILE)"
  echo "  image: $(sed -n 's/^image *= *//p' $SEARCH_FILE | head -1)"
  echo "  $(search_key_line)"
  local state said
  state=$(as_user podman ps -a --filter name=$SEARCH_CONTAINER --format '{{.Status}}' 2>/dev/null | head -1)
  echo "  container: ${state:-not made yet (the page makes it when it starts, or at the first search)}"
  if said=$(ask_server GET /api/chat/search 2>/dev/null); then
    case $said in
      *'"permitted":false'*) echo '  the page: not offered, the permission is off (sudo llm-box permissions search on)' ;;
      *'"offered":true'*) echo '  the page: the switch "Search online" shows in the chats' ;;
      *) echo '  the page: does not offer it (journalctl -u llm-box-web -n 30)' ;;
    esac
  else
    echo '  the page does not answer (llm-box web)'
  fi
}

# Online search in the chats: on, off, or how it stands.
cmd_search() {
  case ${1:-status} in
    on) search_on ;;
    off) search_off ;;
    status) search_status ;;
    key) search_key "${2:-}" ;;
    # After an update: the image this version names, when the search is on with another one.
    refresh)
      search_is_on && [ "$(sed -n 's/^image *= *//p' $SEARCH_FILE | head -1)" != "$SEARCH_IMAGE" ] || return 0
      say 'The search engine of the chats has a newer version'
      search_install || { echo 'Warning: its image could not be pulled: online search may not work (sudo llm-box search on).'; return 1; }
      ask_server POST /api/chat/search/start 180 || true; echo ;;
    *) fail "search takes on, off, status or key, got '$1'" ;;
  esac
}

# ask_password -> the password typed twice, in pw (of the caller).
ask_password() {
  local pw2
  while :; do
    read -rsp 'Password (8 characters or more): ' pw; echo
    [ ${#pw} -ge 8 ] || { echo 'Too short.'; continue; }
    read -rsp 'The same again: ' pw2; echo
    [ "$pw" = "$pw2" ] && break
    echo 'Not the same, again.'
  done
}

# Asks for a name and a password (twice), and has the server save them as user llmbox.
cmd_password() {
  [ -x $BIN ] || fail 'the page is not installed: sudo ./web.sh'
  [ -t 0 ] || fail 'run it in a terminal: it asks for the password'
  local old name pw
  old=$(cut -f1 $STATE/account 2>/dev/null || true)
  read -rp "Name${old:+ [$old]}: " name
  name=${name:-$old}
  [ -n "$name" ] || fail 'a name is needed'
  ask_password
  printf '%s\n%s\n' "$name" "$pw" | as_user $BIN --state $STATE set-account ||
    fail 'the password was not saved (see above)'
  echo "Saved. To open the page, type: $name and this password. Who was signed in with this account must sign in again."
}

# accounts -> "NAME<tab>admin|member<tab>ID" for each account.
accounts() { as_user $BIN --state $STATE accounts; }

# The accounts of the page, one for each person. The server's own commands write them.
cmd_user() {
  local what=${1:-list} name=${2:-} pw n role
  [ -x $BIN ] || fail 'the page is not installed: sudo ./web.sh'
  case $what in
    list)
      [ $# -le 1 ] || fail 'user list takes nothing more'
      n=$(accounts) || fail 'the accounts cannot be read (see above)'
      [ -n "$n" ] || { echo 'No account yet: sudo llm-box password'; return 0; }
      echo 'Who may sign in to the page:'
      while IFS=$'\t' read -r name role _; do
        printf '  %-20s %s\n' "$name" "$([ "$role" = admin ] && echo 'admin (looks after the box)' || echo member)"
      done <<<"$n"
      echo 'One more: sudo llm-box user add NAME' ;;
    add)
      case $#:${3:-} in 2:|3:--admin) ;; *) fail 'say: llm-box user add NAME, or llm-box user add NAME --admin' ;; esac
      [ -n "$name" ] && [ "${name#-}" = "$name" ] || fail "'$name' is not a name"
      [ -n "$(accounts)" ] || fail 'set the first account before: sudo llm-box password'
      [ -t 0 ] || fail 'run it in a terminal: it asks for the password'
      ask_password
      printf '%s\n%s\n' "$name" "$pw" | as_user $BIN --state $STATE add-account ${3:+--admin} || fail 'the account was not made (see above)'
      echo "Saved: $name can sign in, and may change this password on the page (the name, at the foot of the list)." ;;
    password)
      [ $# = 2 ] || fail 'say whose: llm-box user password NAME'
      accounts | cut -f1 | grep -qixF -- "$name" || fail "there is no account '$name': llm-box user"
      [ -t 0 ] || fail 'run it in a terminal: it asks for the password'
      ask_password
      printf '%s\n%s\n' "$name" "$pw" | as_user $BIN --state $STATE account-password || fail 'the password was not saved (see above)'
      echo "Saved. Where $name was signed in, it is signed out." ;;
    admin)
      case $#:${3:-} in 3:on) role="admin" ;; 3:off) role=member ;; *) fail 'say: llm-box user admin NAME on, or llm-box user admin NAME off' ;; esac
      as_user $BIN --state $STATE account-role "$name" $role || fail 'nothing is changed (see above)'
      echo "$name is $([ $role = admin ] && echo 'an admin: may do what is kept for admins (llm-box permissions)' || echo 'no admin any more')." ;;
    remove)
      [ $# = 2 ] || fail 'say who: llm-box user remove NAME'
      as_user $BIN --state $STATE remove-account "$name" || fail 'nothing is changed (see above)'
      echo "$name can no longer sign in, and is signed out. Nothing of theirs is deleted: the chats stay in"
      echo "$PROJECTS, and an admin sees the projects on the page, to share or delete them." ;;
    *) fail "user takes list, add, password, admin or remove, got '$what'" ;;
  esac
}

# app_entry -> the app's line in the applications menu.
app_entry() {
  cat <<EOF
[Desktop Entry]
Type=Application
Name=llm-box
Comment=Work with the agent on the local model
Exec=$APP_BIN
Icon=$APP_ID
Terminal=false
Categories=Development;
EOF
}

# The page in a window of its own, drawn by the system's WebKitGTK. It only shows the page: how
# the page is served does not change.
cmd_app() {
  case ${1:-} in
    '') ;;
    remove) remove_app; echo "Removed the app; the page stays. Its sign-in, per person: ~/.local/share/llm-box-app"; return ;;
    *) fail "app takes no option but remove, got '$1'" ;;
  esac
  [ -x $BIN ] && id $USER_NAME >/dev/null 2>&1 || fail 'the app shows the page, which is not installed: sudo ./web.sh --local-only'
  say 'Packages'
  apt-get update -qq
  DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends cargo pkg-config libwebkitgtk-6.0-dev
  say 'Building the app (a few minutes the first time)'
  rm -rf $STATE/app-src
  install -d -o $USER_NAME -g $USER_NAME $STATE/app-src
  cp -r "$HERE/app/." $STATE/app-src/
  rm -rf $STATE/app-src/target
  chown -R $USER_NAME:$USER_NAME $STATE/app-src
  as_user cargo build --release --locked --manifest-path $STATE/app-src/Cargo.toml --target-dir $STATE/app-build
  install -m 755 $STATE/app-build/release/llm-box-app $APP_BIN
  install -d -m 755 "$(dirname $APP_BUILT)" "$(dirname $APP_ENTRY)" "$(dirname $APP_ICON)"
  install -m 644 "$HERE/app/icon.svg" $APP_ICON
  app_entry > $APP_ENTRY
  web_fingerprint "$HERE/app" > $APP_BUILT
  echo
  echo 'The app is installed: llm-box in the applications menu, or type llm-box-app (not as root).'
}

remove_app() {
  rm -f $APP_BIN $APP_BUILT $APP_ENTRY $APP_ICON
  rm -rf $STATE/app-src $STATE/app-build
}

cmd_key() {
  cat $STATE/key
}

cmd_remove() {
  systemctl disable --now llm-box-web-addresses.path llm-box-web.service llm-box-web-firewall.service 2>/dev/null || true
  systemctl stop llm-box-web-addresses.service 2>/dev/null || true
  if id $USER_NAME >/dev/null 2>&1; then
    as_user podman rm -a -f >/dev/null 2>&1 || true
    # The projects' own images: what was installed in their containers.
    as_user sh -c 'podman images -q localhost/llm-box-project | sort -u | xargs -r podman rmi -f' >/dev/null 2>&1 || true
    as_user sh -c "podman images -q $SEARCH_REPOSITORY | sort -u | xargs -r podman rmi -f" >/dev/null 2>&1 || true
  fi
  rm -f $UNIT $FW_UNIT $FW_FILE $BIN $BUILT $DELEGATE_FILE
  systemctl disable --now llm-box-web-certificate.timer 2>/dev/null || true
  rm -f $CERT_BIN $CERT_UNIT $CERT_TIMER
  rm -f $ADDR_BIN $ADDR_UNIT $ADDR_PATH_UNIT $ADDR_STATUS $ADDR_STATUS.lock
  rmdir "$(dirname $DELEGATE_FILE)" 2>/dev/null || true
  remove_app
  systemctl daemon-reload
  command -v etckeeper >/dev/null && etckeeper commit 'llm-box: web page removed' >/dev/null || true
  cat <<EOF
Removed the service, the desktop app, the firewall table and the containers, with what was
installed in them. Kept: the projects ($PROJECTS),
the key, settings and conversations ($STATE), what the page's users may do ($PERM_FILE), whether
the chats search online ($SEARCH_FILE, if it was turned on), the box's certificate ($HTTPS_DIR, if
there is one) and the user $USER_NAME. To delete them too:
  sudo loginctl disable-linger $USER_NAME && sudo userdel -r $USER_NAME && sudo rm -rf $PROJECTS $PERM_FILE $SEARCH_FILE $SEARCH_KEY_FILE $HTTPS_DIR
EOF
}

main() {
  [ "$(id -u)" = 0 ] || fail 'run as root: sudo ./web.sh'
  case ${1:-} in
    key) cmd_key ;;
    https) shift; cmd_https "$@" ;;
    app) shift; cmd_app "$@" ;;
    password) cmd_password ;;
    user) shift; cmd_user "$@" ;;
    firewall) cmd_firewall ;;
    copies) cmd_copies ;;
    search) shift; cmd_search "$@" ;;
    remove) cmd_remove ;;
    -h|--help) sed -n '4,15p' "$0" ;;
    *) cmd_install "$@" ;;
  esac
}

if [ "${BASH_SOURCE[0]}" = "$0" ]; then main "$@"; fi
