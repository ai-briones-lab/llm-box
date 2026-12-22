#!/bin/bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Tests of web.sh's pure parts (no root, no Podman). The server has its own: cd web && cargo test.
set -u
here=$(cd "$(dirname "$0")" && pwd)
. "$here/../web.sh"
passed=0 failed=0
check() { if [ "$2" = "$3" ]; then passed=$((passed + 1)); else echo "FAIL $1: expected '$2', got '$3'"; failed=$((failed + 1)); fi; }
t=$(mktemp -d); trap 'rm -rf "$t"' EXIT

: > "$t/empty"
check 'first subordinate range' '100000-165535' "$(next_subid_range "$t/empty")"
printf 'andres:100000:65536\nother:165536:65536\n' > "$t/subuid"
check 'next range after the last one' '231072-296607' "$(next_subid_range "$t/subuid")"
check 'missing file' '100000-165535' "$(next_subid_range "$t/none")"

rules=$(nft_rules 990)
check 'only the llmbox user is filtered' 1 "$(grep -c 'meta skuid != 990 accept' <<<"$rules")"
check 'answers to the page and VPN pass' 1 "$(grep -c 'ct state established,related accept' <<<"$rules")"
check 'the model service is allowed' 1 "$(grep -c 'ip daddr 127.0.0.1 tcp dport 9931 accept' <<<"$rules")"
for net in 10.0.0.0/8 172.16.0.0/12 192.168.0.0/16 127.0.0.0/8 169.254.0.0/16 fc00::/7 fe80::/10; do
  check "private range $net is dropped" 1 "$(grep 'drop' <<<"$rules" | grep -c "$net")"
done
check 'the model rule comes before the loopback drop' 'yes' \
  "$([ "$(grep -n 'dport 9931' <<<"$rules" | cut -d: -f1)" -lt "$(grep -n '127.0.0.0/8' <<<"$rules" | cut -d: -f1)" ] && echo yes)"

# A packet without an owner (the kernel's own: WireGuard to an endpoint with a private address)
# matches no 'meta skuid' rule, so every drop must name the user.
check 'the drops are for the llmbox user only' "$(grep -c 'drop$' <<<"$rules")" "$(grep -c '^ *meta skuid 990 ip6\? daddr { .* } drop$' <<<"$rules")"
check 'both address families are dropped' 2 "$(grep -c 'drop$' <<<"$rules")"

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
if [ "$(ns_run ns_sent 990)" = 'kernel=yes user=yes loopback=yes dns=yes' ]; then
  check 'kernel: packets without an owner pass, the user is kept off private addresses, DNS stays' 'kernel=yes user=no loopback=no dns=yes' "$(ns_run ns_sent 0)"
else
  echo 'skip kernel firewall checks: no network namespace or nft here'
fi

printf 'table\n  chain output {\n' > "$t/fw-local"
check 'an installed table kept local is rewritten local' 'local no-port80' "$(fw_mode "$t/fw-local")"
nft_rules 990 lan no-port80 > "$t/fw-lan"
check 'one on the network stays on the network' 'lan no-port80' "$(fw_mode "$t/fw-lan")"
nft_rules 990 lan port80 > "$t/fw-80"
check 'and keeps port 80' 'lan port80' "$(fw_mode "$t/fw-80")"
# shellcheck disable=SC2046
check 'rewriting changes only what the version changes' "$(cat "$t/fw-80")" "$(nft_rules 990 $(fw_mode "$t/fw-80"))"

# cmd_firewall with stand-ins for the system: an installed file from before the fix.
(
  FW_FILE=$t/fw-old; sed 's/meta skuid 990 ip/ip/' "$t/fw-lan" > "$FW_FILE"
  id() { [ "$1" != -u ] || echo 990; }; etckeeper() { :; }
  systemctl() { echo "systemctl $*" >> "$t/fwcalls"; }
  nft() { { echo "nft $*"; [ "${*: -1}" != - ] || cat; } >> "$t/fwcalls"; }
  cmd_firewall >/dev/null; cmp -s "$FW_FILE" "$t/fw-lan" && echo same > "$t/fw-result"
  cp "$t/fwcalls" "$t/fwcalls1"; cmd_firewall > "$t/fw-again"; cmp -s "$t/fwcalls" "$t/fwcalls1" && echo quiet >> "$t/fw-result"
)
check 'an installed table from before gets the corrected rules, and a second run changes nothing' 'same quiet' "$(paste -sd' ' "$t/fw-result")"
check 'it is checked, then replaced in one step while the service runs' \
  'nft -c -f|systemctl is-active --quiet llm-box-web-firewall.service|nft -f -|table inet llm_box_web|delete table inet llm_box_web|table inet llm_box_web {' \
  "$(head -6 "$t/fwcalls" | sed 's/ \/.*//' | paste -sd'|')"
check 'nothing to do says nothing' '' "$(cat "$t/fw-again")"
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

entry=$(app_entry)
check 'the app in the menu starts the program installed' "Exec=$APP_BIN" "$(grep '^Exec=' <<<"$entry")"
check 'the desktop knows the app by the name the program gives itself' 1 "$(grep -c "^const ID: &str = \"$APP_ID\";" "$here/../app/src/main.rs")"

echo "web tests: $passed passed, $failed failed"
[ $failed = 0 ]
