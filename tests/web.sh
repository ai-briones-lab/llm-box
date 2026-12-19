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
