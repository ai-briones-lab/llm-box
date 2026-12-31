#!/bin/bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Tests of web.sh's pure parts (no root, no Podman). The server has its own: cd web && cargo test.
set -u
PATH=$PATH:/usr/sbin:/sbin  # nft, for a user whose PATH has no sbin
here=$(cd "$(dirname "$0")" && pwd)
. "$here/../web.sh"
passed=0 failed=0
check() { if [ "$2" = "$3" ]; then passed=$((passed + 1)); else echo "FAIL $1: expected '$2', got '$3'"; failed=$((failed + 1)); fi; }
t=$(mktemp -d); trap 'rm -rf "$t"' EXIT

: > "$t/empty"
check 'first subordinate range' '100000-165535' "$(next_subid_range "$t/empty")"
printf 'anna:100000:65536\nother:165536:65536\n' > "$t/subuid"
check 'next range after the last one' '231072-296607' "$(next_subid_range "$t/subuid")"
check 'missing file' '100000-165535' "$(next_subid_range "$t/none")"

rules=$(nft_rules 990)
check 'only the llmbox user is filtered' 1 "$(grep -c 'meta skuid != 990 accept' <<<"$rules")"
check 'answers to the page and VPN pass' 1 "$(grep -c 'ct state established,related accept' <<<"$rules")"
check 'the model service is allowed, and the one for code' 1 "$(grep -c 'ip daddr 127.0.0.1 tcp dport { 9931, 9934 } accept' <<<"$rules")"
for net in 10.0.0.0/8 172.16.0.0/12 192.168.0.0/16 127.0.0.0/8 169.254.0.0/16 fc00::/7 fe80::/10; do
  check "private range $net is dropped" 1 "$(grep 'drop' <<<"$rules" | grep -c "$net")"
done
check 'the model rule comes before the loopback drop' 'yes' \
  "$([ "$(grep -n 'dport { 9931' <<<"$rules" | cut -d: -f1)" -lt "$(grep -n '127.0.0.0/8' <<<"$rules" | cut -d: -f1)" ] && echo yes)"

# A packet without an owner (the kernel's own: WireGuard to an endpoint with a private address)
# matches no 'meta skuid' rule, so every drop must name the user.
check 'the drops are for the llmbox user only' "$(grep -c 'drop$' <<<"$rules")" "$(grep -c '^ *meta skuid 990 ip6\? daddr { .* } drop$' <<<"$rules")"
check 'both address families are dropped' 2 "$(grep -c 'drop$' <<<"$rules")"

# The local addresses the projects were given: a set, empty in the file (root's helper fills
# it), accepted for the user only, before the drops, and never for an address of the box itself.
check 'the set of allowed local addresses is declared empty' 'set allowed_local {|type ipv4_addr . inet_service|}' \
  "$(sed -n '/set allowed_local {/,/}/p' <<<"$rules" | sed 's/^ *//' | paste -sd'|')"
check 'its entries pass for the llmbox user, unless the address is the box itself' 1 \
  "$(grep -c '^ *meta skuid 990 fib daddr type != local ip daddr \. tcp dport @allowed_local accept$' <<<"$rules")"
check 'that rule comes before the drops and is the only one to use the set' 'yes 1' \
  "$([ "$(grep -n '@allowed_local' <<<"$rules" | cut -d: -f1)" -lt "$(grep -n 'drop$' <<<"$rules" | head -1 | cut -d: -f1)" ] && echo yes) $(grep -c '@allowed_local' <<<"$rules")"
check 'it is the one accept more than before' 5 "$(grep -c 'accept$' <<<"$rules")"

# The same with the kernel's filter, where a network of its own can be made (no root needed):
# the rules are for the user of this test, who stands for llmbox.
ns_run() { export -f ns_sent; unshare -Urn bash -c '. "$1"; set +e; shift; "$@"' _ "$here/../web.sh" "$@" 2>/dev/null; }
ns_sent() { # ns_sent UID -> what gets out under the rules for UID: the kernel's packets, the user's to a private address, to this machine, to DNS
  ip link set lo up; nft_rules "$1" | nft -f - || return 1
  ip link add v0 type veth peer name v1; ip addr add 10.77.0.1/24 dev v0; ip link set v1 up; ip link set v0 up
  local kernel=no user=no loopback=no dns=no
  # IPv6 on an interface that comes up: the kernel announces itself to ff02::..., with no owner.
  for _ in $(seq 50); do [ "$(ip -s link show v0 | awk '/TX:/ { getline; print $2 }')" = 0 ] || { kernel=yes; break; }; sleep 0.1; done
  ! (echo x > /dev/udp/10.77.0.2/9) 2>/dev/null || user=yes
  ! (echo x > /dev/udp/127.0.0.1/9) 2>/dev/null || loopback=yes
  ! (echo x > /dev/udp/127.0.0.1/53) 2>/dev/null || dns=yes
  echo "kernel=$kernel user=$user loopback=$loopback dns=$dns"
}
ns_allowed() { # ns_allowed -> which TCP connections get out once 10.77.0.2:631 and the box's own 10.77.0.1:9932 are in the set, then with the set emptied
  ip link set lo up; nft_rules 0 | nft -f - || return 1
  ip link add v0 type veth peer name v1; ip addr add 10.77.0.1/24 dev v0; ip link set v1 up; ip link set v0 up
  # Out: the machine asks who has the address (a neighbour entry). To itself: refused at once
  # when the packet passes (nothing listens), no answer when it is dropped.
  out() { ip neigh flush dev v0; timeout 0.5 bash -c "echo > /dev/tcp/$1/$2" 2>/dev/null; ip neigh show "$1" | grep -q . && echo -n "$3=yes " || echo -n "$3=no "; }
  out 10.77.0.2 631 before
  nft add element inet llm_box_web allowed_local '{ 10.77.0.2 . 631, 10.77.0.1 . 9932 }' || return 1
  out 10.77.0.2 631 entry; out 10.77.0.2 632 next-port; out 10.77.0.3 631 other-address
  timeout 0.5 bash -c 'echo > /dev/tcp/10.77.0.1/9932' 2>/dev/null; [ $? = 124 ] && echo -n 'itself=no ' || echo -n 'itself=yes '
  nft flush set inet llm_box_web allowed_local; out 10.77.0.2 631 emptied; echo
}
if [ "$(ns_run ns_sent 990)" = 'kernel=yes user=yes loopback=yes dns=yes' ]; then
  check 'kernel: packets without an owner pass, the user is kept off private addresses, DNS stays' 'kernel=yes user=no loopback=no dns=yes' "$(ns_run ns_sent 0)"
  export -f ns_allowed
  check 'kernel: an entry of the set passes, not its next port, another address, the box itself, nor anything once emptied' \
    'before=no entry=yes next-port=no other-address=no itself=no emptied=no ' "$(ns_run ns_allowed)"
else
  echo 'skip kernel firewall checks: no network namespace or nft here'
fi

printf 'table\n  chain output {\n' > "$t/fw-local"
check 'an installed table kept local is rewritten local' 'local no-port80 no-https' "$(fw_mode "$t/fw-local")"
nft_rules 990 lan no-port80 > "$t/fw-lan"
check 'one on the network stays on the network' 'lan no-port80 no-https' "$(fw_mode "$t/fw-lan")"
nft_rules 990 lan port80 > "$t/fw-80"
check 'and keeps port 80' 'lan port80 no-https' "$(fw_mode "$t/fw-80")"
# shellcheck disable=SC2046
check 'rewriting changes only what the version changes' "$(cat "$t/fw-80")" "$(nft_rules 990 $(fw_mode "$t/fw-80"))"

# cmd_firewall with stand-ins for the system: an installed file from before the fix, and
# nothing yet of the helper for the projects' local addresses.
fw_env() { # the stand-ins, for the subshells below
  FW_FILE=$t/fw-old FW_UNIT=$t/sys/llm-box-web-firewall.service
  ADDR_BIN=$t/sys/sbin/llm-box-web-addresses ADDR_UNIT=$t/sys/llm-box-web-addresses.service
  ADDR_PATH_UNIT=$t/sys/llm-box-web-addresses.path ADDR_STATUS=$t/sys/status
  id() { [ "$1" != -u ] || echo 990; }; etckeeper() { :; }
  systemctl() { echo "systemctl $*" >> "$t/fwcalls"; }
  nft() { { echo "nft $*"; [ "${*: -1}" != - ] || cat; } >> "$t/fwcalls"; }
  install() { local a=(); while [ $# -gt 0 ]; do case $1 in -o|-g) shift ;; *) a+=("$1") ;; esac; shift; done; command install "${a[@]}"; }
  run_addresses() { echo "helper $ADDR_BIN" >> "$t/fwcalls"; }
  port80_user() { echo apache2; }
}
(
  fw_env; sed 's/meta skuid 990 ip/ip/' "$t/fw-lan" > "$FW_FILE"
  cmd_firewall >/dev/null; cmp -s "$FW_FILE" "$t/fw-lan" && echo same > "$t/fw-result"
  cp "$t/fwcalls" "$t/fwcalls1"; cmd_firewall > "$t/fw-again"; grep -v is-active "$t/fwcalls" | cmp -s - <(grep -v is-active "$t/fwcalls1") && echo quiet >> "$t/fw-result"
)
check 'an installed table from before gets the corrected rules, and a second run changes nothing' 'same quiet' "$(paste -sd' ' "$t/fw-result")"
check 'it is checked, then replaced in one step while the service runs' \
  'nft -c -f|systemctl is-active --quiet llm-box-web-firewall.service|nft -f -|table inet llm_box_web|delete table inet llm_box_web|table inet llm_box_web {' \
  "$(head -6 "$t/fwcalls1" | sed 's/ \/.*//' | paste -sd'|')"
check 'nothing to do says nothing' '' "$(cat "$t/fw-again")"
check 'then the helper for the local addresses is installed, watched for, and fills the set of the new table' \
  "systemctl daemon-reload|systemctl enable --now llm-box-web-addresses.path|helper $t/sys/sbin/llm-box-web-addresses" \
  "$(sed -n '/^}$/,$p' "$t/fwcalls1" | tail -n +2 | paste -sd'|')"
check 'the helper installed is the one of this version, to run' "yes" "$(cmp -s "$t/sys/sbin/llm-box-web-addresses" "$here/../web-addresses.sh" && [ -x "$t/sys/sbin/llm-box-web-addresses" ] && echo yes)"
check 'its service runs it after the firewall' "After=llm-box-web-firewall.service|Type=oneshot|ExecStart=$t/sys/sbin/llm-box-web-addresses" \
  "$(grep '^After=\|^Type=\|^ExecStart=' "$t/sys/llm-box-web-addresses.service" | paste -sd'|')"
check 'systemd starts it when the list of the server or the permissions change' \
  'PathChanged=/var/lib/llm-box-web/addresses|PathChanged=/etc/llm-box/permissions|Unit=llm-box-web-addresses.service' \
  "$(grep '^PathChanged=\|^Unit=' "$t/sys/llm-box-web-addresses.path" | paste -sd'|')"
check 'and after each load of the table, whose set is empty then; a helper that fails leaves the table' \
  "ExecStart=/usr/sbin/nft -f $t/fw-old|ExecStartPost=-$t/sys/sbin/llm-box-web-addresses" \
  "$(grep -A1 '^ExecStart=' "$t/sys/llm-box-web-firewall.service" | paste -sd'|')"
# A table that is right already, and a helper from another version: only the helper is brought.
(
  fw_env; echo old > "$ADDR_BIN"; : > "$t/fwcalls"
  cmd_firewall >/dev/null
)
check 'a helper of another version is replaced without touching the table' \
  "systemctl is-active --quiet llm-box-web-firewall.service|systemctl daemon-reload|systemctl enable --now llm-box-web-addresses.path|helper $t/sys/sbin/llm-box-web-addresses" \
  "$(paste -sd'|' "$t/fwcalls")"
check 'and is this version again' yes "$(cmp -s "$t/sys/sbin/llm-box-web-addresses" "$here/../web-addresses.sh" && echo yes)"
# The firewall service is not running (stopped by hand): nothing is loaded, the helper not run.
(
  fw_env; echo old > "$ADDR_BIN"; : > "$t/fwcalls"
  systemctl() { echo "systemctl $*" >> "$t/fwcalls"; [ "$1" != is-active ]; }
  cmd_firewall >/dev/null
)
check 'with the firewall service stopped nothing is loaded' 0 "$(grep -c '^nft\|^helper' "$t/fwcalls")"
# What held port 80 at the install is gone; a page kept off the network never takes it.
(
  fw_env; port80_user() { :; }
  cp "$t/fw-lan" "$FW_FILE"; cmd_firewall > "$t/fw-freed"; cmp -s "$FW_FILE" "$t/fw-80" && echo taken > "$t/fw-result80"
  cmd_firewall > "$t/fw-freed2"
  nft_rules 990 local no-port80 > "$FW_FILE"; cmd_firewall >/dev/null; { grep -c 'dport 80' "$FW_FILE" || true; } >> "$t/fw-result80"
)
check 'port 80 is taken once it is free, never by a page kept local' 'taken 0' "$(paste -sd' ' "$t/fw-result80")"
check 'and it is said, once' '1 0' "$(grep -c '^Port 80 is free now' "$t/fw-freed") $(wc -l < "$t/fw-freed2")"
check 'the install brings the helper with the table' 1 "$(declare -f install_firewall | grep -c '^ *install_addresses')"
check 'and starts watching' 1 "$(declare -f install_service | grep -c 'systemctl restart llm-box-web-addresses.path')"
check 'remove takes the helper, its units and what it said away' 'yes yes' \
  "$(declare -f cmd_remove | grep -q 'rm -f \$ADDR_BIN \$ADDR_UNIT \$ADDR_PATH_UNIT \$ADDR_STATUS' && echo yes) $(declare -f cmd_remove | grep -q 'disable --now llm-box-web-addresses.path' && echo yes)"
check 'without a page there is no table to refresh' 1 "$(FW_FILE=$t/none; cmd_firewall | grep -c 'not installed')"

check 'local only: no input or port 80 rule' 0 "$(grep -c 'hook input\|hook prerouting' <<<"$rules")"

lan=$(nft_rules 990 lan port80)
check 'on the network the page port is closed to other than private addresses' 1 \
  "$(grep -c "tcp dport 9932 ip saddr != { 10.0.0.0/8, 127.0.0.0/8, 172.16.0.0/12, 192.168.0.0/16 } drop" <<<"$lan")"
check 'and to IPv6' 1 "$(grep -c 'meta nfproto ipv6 tcp dport 9932 drop' <<<"$lan")"
check 'port 80 to this box goes to the page' 1 "$(grep -c 'fib daddr type local tcp dport 80 redirect to :9932' <<<"$lan")"
check 'the containers are still kept off the network' 1 "$(grep -c 'meta skuid != 990 accept' <<<"$lan")"
check 'port 80 taken: left alone' 0 "$(nft_rules 990 lan no-port80 | grep -c 'dport 80')"
check 'one table' 1 "$(grep -c '^table inet llm_box_web {$' <<<"$lan")"
check 'braces balance' "$(grep -o '{' <<<"$lan" | wc -l)" "$(grep -o '}' <<<"$lan" | wc -l)"

line=$(exec_start --lan)
check 'on the network it serves on every address, once' '--listen 0.0.0.0:9932' "$(grep -o -- '--listen [0-9.:]*' <<<"$line" | paste -sd' ')"

line=$(exec_start 10.9.0.1)
check 'serves on the loopback and the VPN' 2 "$(grep -o -- '--listen [0-9.:]*' <<<"$line" | grep -c ':9932')"
check 'uses the container image' 1 "$(grep -c -- '--image localhost/llm-box-agent' <<<"$line")"
check 'no default model without the agent settings' 0 "$(grep -c -- '--default-model' <<<"$line")"

# The limits of the containers: what the system must hand to the user's own systemd.
check 'the drop-in hands over processes, memory and cores' '[Service]|Delegate=pids memory cpu' "$(delegate_conf | grep -v '^#' | paste -sd'|')"
check 'it is a drop-in of every user manager' '/etc/systemd/system/user@.service.d/llm-box-delegate.conf' "$DELEGATE_FILE"
echo 'cpuset cpu io memory pids' > "$t/cg-all"; echo 'memory pids' > "$t/cg-no-cpu"; echo 'cpuset io' > "$t/cg-none"
check 'Debian 13 hands them over by itself' '' "$(controllers_missing "$t/cg-all")"
check 'cpu missing' 'cpu' "$(controllers_missing "$t/cg-no-cpu")"
check 'all missing (cpuset is not cpu)' 'memory cpu pids' "$(controllers_missing "$t/cg-none")"
check 'no user manager: all missing' 'memory cpu pids' "$(controllers_missing "$t/none")"

# install_delegation with stand-ins for the system: the user manager has BEFORE, and AFTER once
# it is started again.
deleg() ( # deleg BEFORE AFTER -> installs twice; prints what the person is told
  CGROUP_ROOT=$t/cg DELEGATE_FILE=$t/etc/user@.service.d/llm-box-delegate.conf after=$2
  cgdir=$CGROUP_ROOT/user.slice/user-990.slice/user@990.service
  rm -rf "${t:?}/etc"; mkdir -p "$cgdir"; echo "$1" > "$cgdir/cgroup.controllers"; : > "$t/dcalls"
  systemctl() { echo "systemctl $*" >> "$t/dcalls"; [ "$1" != restart ] || echo "$after" > "$cgdir/cgroup.controllers"; }
  seq() { echo 1; }; sleep() { :; }
  install_delegation 990; install_delegation 990
)
check 'where the system hands the controllers over, nothing is said' '' "$(deleg 'cpu memory pids' 'cpu memory pids')"
check 'and nothing written or started again' '' "$(ls "$t/etc" 2>/dev/null; cat "$t/dcalls")"
check 'cpu missing: the user manager gets it, nothing to say' '' "$(deleg 'memory pids' 'cpuset cpu io memory pids')"
check 'the drop-in was written and the user manager started again, once for two installs' \
  'systemctl daemon-reload|systemctl restart user@990.service' "$(paste -sd'|' "$t/dcalls")"
check 'the file written is the drop-in' "$(delegate_conf)" "$(cat "$t/etc/user@.service.d/llm-box-delegate.conf")"
check 'still missing after that: said at each install, which goes on' 2 "$(deleg 'memory pids' 'memory pids' | grep -c 'does not let llmbox limit: cpu\.')"
check 'but the user manager is started again only once' 1 "$(grep -c restart "$t/dcalls")"
check 'remove takes the drop-in away' 1 "$(declare -f cmd_remove | grep -c 'rm -f .*\$DELEGATE_FILE')"

check 'containers from before the limits are named for the person' 'site my-app' \
  "$(printf 'llmbox-site \nllmbox-new memory=4096m,cpus=8,pids=512\nllmbox-my-app\nother\n' | without_limits)"
check 'none: nothing to say' '' "$(printf 'llmbox-new memory=4096m\n' | without_limits)"

# What the page's users may do: written at the first install, the person's own after that.
# shellcheck disable=SC2034,SC2317  # stand-ins, used by install_permissions
perm() ( # perm -> installs with stand-ins for root's tools; prints what they were asked
  PERM_FILE=$t/etc2/llm-box/permissions
  chown() { echo "chown $1"; }; chmod() { echo "chmod $1"; }
  install_permissions | paste -sd' ' -
)
check 'a first install writes the permissions file, root'"'"'s and readable by the server' 'chown root:root chmod 644' "$(perm)"
check 'it allows everything: it holds no name' 0 "$(grep -vc '^#' "$t/etc2/llm-box/permissions")"
check 'and says how to change it' 1 "$(grep -c 'sudo llm-box permissions NAME on|off' "$t/etc2/llm-box/permissions")"
printf '# ours\ndelete = off\n' > "$t/etc2/llm-box/permissions"
check 'an update gives it back to root' 'chown root:root chmod 644' "$(perm)"
check 'and leaves what the person chose' '# ours|delete = off' "$(paste -sd'|' "$t/etc2/llm-box/permissions")"
check 'the install does it' 1 "$(declare -f cmd_install | grep -c '^ *install_permissions;\?$')"
check 'remove keeps the choice, and says where it is' '0 2' \
  "$(declare -f cmd_remove | grep -c 'rm -f .*PERM_FILE') $(declare -f cmd_remove | grep -c 'PERM_FILE')"

entry=$(app_entry)
check 'the app in the menu starts the program installed' "Exec=$APP_BIN" "$(grep '^Exec=' <<<"$entry")"
check 'the desktop knows the app by the name the program gives itself' 1 "$(grep -c "^const ID: &str = \"$APP_ID\";" "$here/../app/src/main.rs")"

# Online search in the chats: off unless root turns it on, with stand-ins for Podman and the page.
search_env() {
  SEARCH_FILE=$t/etc/search SEARCH_KEY_FILE=$t/etc/search-key STATE=$t/search-state BIN=/bin/true; mkdir -p "$STATE"; echo k > "$STATE/key"
  id() { [ "$1" != -u ] || echo 990; }; etckeeper() { :; }
  install() { local a=(); while [ $# -gt 0 ]; do case $1 in -o|-g) shift ;; *) a+=("$1") ;; esac; shift; done; command install "${a[@]}"; }
  as_user() { echo "$*" >> "$t/search-calls"; [ "$2" != pull ] || [ ! -e "$t/no-pull" ]; }
  ask_server() { echo "ask $1 $2" >> "$t/search-calls"; echo 'The search container runs and its search engine answers.'; }
}
check 'online search is off until root turns it on' 'Online search: off (not installed). To turn it on: sudo llm-box search on' "$(search_env; cmd_search status)"
check 'the image of the search engine is pinned by tag and digest, from one registry' 1 \
  "$(grep -c '^docker\.io/searxng/searxng:[0-9a-z.-]*@sha256:[0-9a-f]\{64\}$' <<<"$SEARCH_IMAGE")"
(search_env; cmd_search on > "$t/search-on")
check 'turning it on says what leaves the box before anything is done' 'yes' \
  "$(head -8 "$t/search-on" | grep -q 'from your home address' && grep -q 'public search engines' "$t/search-on" && grep -q 'sudo llm-box search off' "$t/search-on" && echo yes)"
check 'it pulls the pinned image as llmbox, then asks the page to start it' "podman pull $SEARCH_IMAGE|ask POST /api/chat/search/start" \
  "$(grep 'pull\|^ask' "$t/search-calls" | paste -sd'|')"
check 'and writes the file the server reads, with that image' "image = $SEARCH_IMAGE" "$(grep -v '^#' "$t/etc/search")"
check 'status then says it is on' "Online search: on ($t/etc/search)" "$(search_env; cmd_search status | head -1)"
check 'an update with the same image does nothing' '' "$(search_env; cmd_search refresh)"
: > "$t/search-calls"; sed -i 's/^image = .*/image = docker.io\/searxng\/searxng:old/' "$t/etc/search"
(search_env; cmd_search refresh >/dev/null)
check 'an update with another image pulls the new one and keeps the search on' "podman pull $SEARCH_IMAGE|image = $SEARCH_IMAGE" \
  "$({ grep pull "$t/search-calls"; grep -v '^#' "$t/etc/search"; } | paste -sd'|')"
: > "$t/search-calls"; (search_env; cmd_search off > "$t/search-off")
check 'turning it off removes the file, the container and the image' "no|podman rm -f -t 2 $SEARCH_CONTAINER|1" \
  "$([ -e "$t/etc/search" ] || echo no)|$(grep ' rm -f' "$t/search-calls")|$(grep -c 'podman rmi' "$t/search-calls")"
check 'and says so' 1 "$(grep -c 'nothing of a chat leaves this box' "$t/search-off")"

# A paid search service instead: the key is asked for, kept for root and the page's server, and never printed.
key_env() { search_env; chown() { echo "chown $*" >> "$t/search-calls"; }; }
(key_env; cmd_search on >/dev/null); : > "$t/search-calls"
(key_env; cmd_search key brave <<<'BSA-made_up.key1') > "$t/key-out" 2>&1
check 'a key is kept with its service' 'service = brave|key = BSA-made_up.key1' "$(grep -v '^#' "$t/etc/search-key" | paste -sd'|')"
check 'for root and the page, nobody else' '640 1' "$(stat -c %a "$t/etc/search-key") $(grep -c "^chown root:$USER_NAME " "$t/search-calls")"
check 'the search container is made anew with it' "podman rm -f -t 2 $SEARCH_CONTAINER|ask POST /api/chat/search/start" "$(grep -v '^chown' "$t/search-calls" | paste -sd'|')"
check 'where the words go is said before' yes "$(grep -q 'go to Brave alone' "$t/key-out" && grep -q 'counts each search' "$t/key-out" && echo yes)"
check 'the key is not printed, there or by status' 0 "$( (cat "$t/key-out"; key_env; cmd_search status; cmd_search key) | grep -c 'made_up')"
check 'status names the service' 1 "$( (key_env; cmd_search status) | grep -c 'Search service: Brave')"
for bad in short 'with space 123' 'quote"12345' "$(printf 'x%.0s' {1..201})"; do
  check "refused as a key: ${bad:0:16}" 'yes BSA-made_up.key1' \
    "$(grep -q 'not a key' <<<"$( (key_env; cmd_search key exa <<<"$bad") 2>&1)" && echo yes) $(sed -n 's/^key = //p' "$t/etc/search-key")"
done
check 'an empty line changes nothing' 'Nothing changed.|service = brave' "$( (key_env; cmd_search key exa <<<'') | tail -1)|$(grep '^service' "$t/etc/search-key")"
check 'an unknown service is refused' "web.sh failed: no such search service: 'other' (brave or exa)" "$( (key_env; cmd_search key other) 2>&1)"
check 'a key the service refuses is said, and how to go back' 'yes 1' \
  "$( (key_env; ask_server() { echo 'Brave did not answer a search with this key (access denied)'; }; cmd_search key brave <<<'BSA-made_up.key1') > "$t/key-out" 2>&1; s=$?; grep -q 'access denied' "$t/key-out" && grep -q 'search key off' "$t/key-out" && echo "yes $s")"
check 'the report names the service and not the key' 'yes 0' \
  "$( (eval "$(sed -n '/^search_part() {/,/^}/p' "$here/../report.sh")"; line() { echo "$*"; }; problem() { :; }; runuser() { echo Up; }; id() { echo 0; }; WEB_SEARCH=$t/etc/search; search_part) > "$t/key-out" 2>/dev/null; grep -q 'key of Brave' "$t/key-out" && echo "yes $(grep -c made_up "$t/key-out")")"
(key_env; cmd_search key off) > "$t/key-out" 2>&1
check 'key off removes it, the search stays on' 'gone on' "$([ -e "$t/etc/search-key" ] || echo gone) $([ -e "$t/etc/search" ] && echo on)"
(key_env; cmd_search key exa <<<'exa-key-1234'; cmd_search off) > "$t/key-out" 2>&1
check 'search off removes a key too' gone "$([ -e "$t/etc/search-key" ] || echo gone)"
touch "$t/no-pull"
check 'an image that cannot be pulled leaves the search off' 'no' "$( (search_env; cmd_search on >/dev/null 2>&1); [ -e "$t/etc/search" ] || echo no)"
check 'another word is refused' "web.sh failed: search takes on, off, status or key, got 'maybe'" "$( (search_env; cmd_search maybe) 2>&1)"
check 'no text of the search has a long dash' 0 "$( (search_words; search_file) | grep -c '—')"

# Copies of the model on further cards (bin/copies): the server and the firewall know their ports.
printf '# ports\n9941\n9942\n22\n9941 x\n' > "$t/copies"
check 'the user of the page may reach the copies, and no other port' 1 "$(COPIES_FILE=$t/copies; nft_rules 990 | grep -c '^    ip daddr 127.0.0.1 tcp dport { 9931, 9934, 9941, 9942 } accept$')"
check 'without copies the rule is the one it was' 1 "$(COPIES_FILE=$t/none; nft_rules 990 | grep -c '^    ip daddr 127.0.0.1 tcp dport { 9931, 9934 } accept$')"
check 'the server is told of each' '--copy http://127.0.0.1:9941 --copy http://127.0.0.1:9942' "$(COPIES_FILE=$t/copies; exec_start --lan | grep -oE -- '--copy [^ ]+' | paste -sd' ' -)"
(COPIES_FILE=$t/copies UNIT=$t/page.service; systemctl() { :; }; cmd_firewall() { :; }
  printf '[Service]\nExecStart=/x --router http://127.0.0.1:9931 --copy http://127.0.0.1:9947 --image i\nRestart=no\n' > "$UNIT"; cmd_copies; cmd_copies)
check 'an installed page is told again, once each' 'ExecStart=/x --router http://127.0.0.1:9931 --image i --copy http://127.0.0.1:9941 --copy http://127.0.0.1:9942' "$(grep ExecStart "$t/page.service")"

# The accounts, with a stand-in for the server's commands.
user_env() {
  BIN=/bin/true STATE=$t/user-state
  as_user() { shift 3; echo "$*" >> "$t/user-calls"; case $1 in accounts) printf 'anna\tadmin\t-\nMaría\tmember\t1f2e\n' ;; remove-account) [ "$2" != anna ] ;; esac; }
}
check 'the accounts are listed in plain words' 'Who may sign in to the page:|  anna admin (looks after the box)|  María member' \
  "$( (user_env; cmd_user) | sed 's/\([^ ]\)  */\1 /g' | head -3 | paste -sd'|')"
: > "$t/user-calls"; (user_env; cmd_user admin María on; cmd_user admin María off; cmd_user remove María) > "$t/user-out"
check 'a role and a removal go to the server' 'account-role María admin|account-role María member|remove-account María' "$(paste -sd'|' "$t/user-calls")"
check 'removing says that nothing is deleted' 1 "$(grep -c 'Nothing of theirs is deleted' "$t/user-out")"
check 'what the server refuses is a failure' 'web.sh failed: nothing is changed (see above)' "$( (user_env; cmd_user remove anna) 2>&1)"
for bad in 'add' 'add --admin' 'add a b' 'admin María' 'admin María yes' 'remove' 'password' 'password nobody' 'list all' 'delete María'; do
  : > "$t/user-calls"
  # shellcheck disable=SC2086  # the words of the command
  check "'user $bad' is refused and changes nothing" 'failed 0' \
    "$(said=$( (user_env; cmd_user $bad) 2>&1 </dev/null); [[ $said = 'web.sh failed: '* ]] && echo -n 'failed '; grep -vc '^accounts' "$t/user-calls")"
done

# The encrypted page: the same table when it is off, both ports kept to private addresses when on.
nft_rules 990 lan port80 https443 > "$t/fw-https"
check 'its port is for private addresses only, as the other one' 2 "$(grep -c 'dport { 9932, 9933 }.* drop$' "$t/fw-https")"
check 'ports 80 and 443 each go to their own' 2 "$(grep -c 'dport 80 redirect to :9932$\|dport 443 redirect to :9933$' "$t/fw-https")"
check 'an update keeps it' 'lan port80 https443' "$(fw_mode "$t/fw-https")"
check 'also where another program has port 443' 'lan no-port80 https' "$(nft_rules 990 lan no-port80 https > "$t/fw-h2"; fw_mode "$t/fw-h2")"
mkdir -p "$t/https"
https_start() { (HTTPS_DIR=$t/https FW_FILE=$t/fw-https; exec_start "$@") | grep -oE -- '--(https|listen)[a-z-]* [^ ]*' | paste -sd' ' -; }
check 'off, the server is not told to encrypt' '--listen 0.0.0.0:9932' "$(https_start --lan)"
touch "$t/https/on"
check 'on, it is, with the port devices see' '--listen 0.0.0.0:9932 --https 0.0.0.0:9933 --https-port 443' "$(https_start --lan)"
check 'kept to one address, so is the encryption' '--listen 127.0.0.1:9932 --listen 10.9.0.1:9932 --https 10.9.0.1:9933' "$(https_start 10.9.0.1)"
check 'the status says it is off' 'Encrypted connection: off. Who listens on your network could read what goes to the page and back.' "$(HTTPS_DIR=$t/none https_status | head -1)"

echo "web tests: $passed passed, $failed failed"
[ $failed = 0 ]
