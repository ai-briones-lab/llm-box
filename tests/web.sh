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

line=$(exec_start 10.9.0.1)
check 'serves on the loopback and the VPN' 2 "$(grep -o -- '--listen [0-9.:]*' <<<"$line" | grep -c ':9932')"
check 'uses the container image' 1 "$(grep -c -- '--image localhost/llm-box-agent' <<<"$line")"
check 'no default model without the agent settings' 0 "$(grep -c -- '--default-model' <<<"$line")"

echo "web tests: $passed passed, $failed failed"
[ $failed = 0 ]
