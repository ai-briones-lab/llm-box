#!/bin/bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Tests of web-addresses.sh, root's helper that fills the firewall set of the local addresses
# the projects may reach: with stand-ins for nft and ip (no root), then with the kernel's own
# filter where a network namespace can be made.
set -u
PATH=$PATH:/usr/sbin:/sbin  # nft, for a user whose PATH has no sbin
here=$(cd "$(dirname "$0")" && pwd)
. "$here/../web-addresses.sh"
passed=0 failed=0
check() { if [ "$2" = "$3" ]; then passed=$((passed + 1)); else echo "FAIL $1: expected '$2', got '$3'"; failed=$((failed + 1)); fi; }
t=$(mktemp -d); trap 'rm -rf "$t"' EXIT

LIST=$t/addresses PERMISSIONS=$t/permissions STATUS=$t/status LOCK=$t/lock
# The box has 192.168.1.5 and, on the VPN, 10.9.0.1. nft writes what it is fed in $t/nft, each
# transaction after a line "nft ARGS"; it fails when $t/nft-fails exists.
ip() { [ ! -e "$t/ip-fails" ] || return 1; printf '1: lo    inet 127.0.0.1/8 scope host lo\\       valid_lft forever\n2: eth0    inet 192.168.1.5/24 brd 192.168.1.255 scope global eth0\\       valid_lft\n3: wg0    inet 10.9.0.1/24 scope global wg0\n'; }
nft() { { echo "nft $*"; cat; } >> "$t/nft"; [ ! -e "$t/nft-fails" ]; }
# run -> syncs; prints the exit code, then the last transaction on one line.
run() { rm -f "$t/nft" "$STATUS"; sync 2>>"$t/err"; echo "$? $(awk '/^nft /{ out = "" } { out = out (out ? "|" : "") $0 } END { print out }' "$t/nft" 2>/dev/null)"; }
EMPTY='nft -f -|flush set inet llm_box_web allowed_local'
said() { head -1 "$STATUS"; }

check 'no list yet: the set is emptied' "0 $EMPTY" "$(run)"
check 'and that is said' 'ok 0' "$(run >/dev/null; said)"

printf '# llm-box-web: a comment\n192.168.1.40:631\n\n10.1.2.3:22\n192.168.1.40:631\n172.31.0.9:65535\n' > "$LIST"
check 'the entries go in the set in one transaction, each once, after a flush' \
  "0 nft -f -|flush set inet llm_box_web allowed_local|add element inet llm_box_web allowed_local { 10.1.2.3 . 22, 172.31.0.9 . 65535, 192.168.1.40 . 631 }" "$(run)"
run >/dev/null
check 'what was allowed is said, readable by all' 'ok 3|10.1.2.3:22|172.31.0.9:65535|192.168.1.40:631 644' "$(paste -sd'|' "$STATUS") $(stat -c %a "$STATUS")"
check 'no other file is left beside it' 0 "$(find "$t" -name 'status.*' | wc -l)"
printf '10.1.2.3:22' > "$LIST"
check 'a last line without its end counts' "0 nft -f -|flush set inet llm_box_web allowed_local|add element inet llm_box_web allowed_local { 10.1.2.3 . 22 }" "$(run)"

# Every line that is not a private address and a port: the whole set is left empty.
refuse() { # refuse NAME LINE REASON
  printf '10.1.2.3:22\n%s\n192.168.1.40:631\n' "$2" > "$LIST"
  check "$1: nothing is allowed" "1 $EMPTY" "$(run)"
  run >/dev/null
  check "$1: the reason is said, without the line" "refused $3" "$(said)"
}
refuse 'no port' '192.168.1.41' 'line 2 of the list is not ADDRESS:PORT'
refuse 'port 0' '192.168.1.41:0' 'line 2 of the list is not ADDRESS:PORT'
refuse 'port too high' '192.168.1.41:65536' 'line 2 of the list has no port from 1 to 65535'
refuse 'port with six digits' '192.168.1.41:100000' 'line 2 of the list is not ADDRESS:PORT'
refuse 'a range of ports' '192.168.1.41:22-25' 'line 2 of the list is not ADDRESS:PORT'
refuse 'a network' '192.168.1.0/24:22' 'line 2 of the list is not ADDRESS:PORT'
refuse 'a network after the port' '192.168.1.41:22/24' 'line 2 of the list is not ADDRESS:PORT'
refuse 'a name' 'printer.local:631' 'line 2 of the list is not ADDRESS:PORT'
refuse 'IPv6' '[fd00::1]:22' 'line 2 of the list is not ADDRESS:PORT'
refuse 'an octet too high' '192.168.1.256:22' 'line 2 of the list is not an address'
refuse 'a leading zero' '192.168.01.41:22' 'line 2 of the list is not ADDRESS:PORT'
refuse 'a leading zero in the port' '192.168.1.41:022' 'line 2 of the list is not ADDRESS:PORT'
refuse 'a space after' '192.168.1.41:22 ' 'line 2 of the list is not ADDRESS:PORT'
refuse 'a space before' ' 192.168.1.41:22' 'line 2 of the list is not ADDRESS:PORT'
refuse 'a carriage return' $'192.168.1.41:22\r' 'line 2 of the list is not ADDRESS:PORT'
refuse 'two on a line' '192.168.1.41:22, 192.168.1.42:22' 'line 2 of the list is not ADDRESS:PORT'
refuse 'nft syntax' '192.168.1.41:22 }; flush ruleset; #' 'line 2 of the list is not ADDRESS:PORT'
refuse 'a command' '$(reboot)' 'line 2 of the list is not ADDRESS:PORT'
refuse 'the nft form' '192.168.1.41 . 22' 'line 2 of the list is not ADDRESS:PORT'
refuse 'the Internet' '8.8.8.8:53' 'line 2 of the list is not an address of a local network'
refuse 'the loopback' '127.0.0.1:9931' 'line 2 of the list is not an address of a local network'
refuse 'link-local (the box as pasta shows it)' '169.254.1.2:9931' 'line 2 of the list is not an address of a local network'
refuse 'the shared range 100.64.0.0/10' '100.64.0.1:22' 'line 2 of the list is not an address of a local network'
refuse 'multicast' '224.0.0.251:5353' 'line 2 of the list is not an address of a local network'
refuse 'broadcast' '255.255.255.255:67' 'line 2 of the list is not an address of a local network'
refuse '0.0.0.0/8' '0.0.0.0:22' 'line 2 of the list is not an address of a local network'
refuse 'just under 172.16' '172.15.255.255:22' 'line 2 of the list is not an address of a local network'
refuse 'just over 172.31' '172.32.0.1:22' 'line 2 of the list is not an address of a local network'
refuse 'beside 192.168' '192.169.0.1:22' 'line 2 of the list is not an address of a local network'
refuse 'the box itself' '192.168.1.5:22' '192.168.1.5 is an address of this box'
refuse 'the box itself, the model service' '192.168.1.5:9931' '192.168.1.5 is an address of this box'
refuse 'the box on the VPN' '10.9.0.1:9932' '10.9.0.1 is an address of this box'
check 'what is refused is not repeated in the log either' 0 "$(cat "$t/err" "$STATUS" | grep -c 'reboot\|flush ruleset')"
printf '10.1.2.3:22\n\0\n' > "$LIST"
check 'a file that is not text: nothing is allowed' "1 $EMPTY" "$(run 2>/dev/null)"
head -c 3000 /dev/urandom > "$LIST"
check 'garbage: nothing is allowed' "1 $EMPTY" "$(run 2>/dev/null)"

for n in $(seq 1 128); do echo "10.1.$((n / 200)).$((n % 200 + 1)):22"; done > "$LIST"
check 'as many entries as the set takes' 128 "$(run | grep -o ' \. 22' | wc -l)"
echo '10.2.0.1:22' >> "$LIST"
check 'one more: nothing is allowed' "1 $EMPTY|refused more than 128 addresses" "$(run)|$(said)"
for n in $(seq 1 2000); do echo "10.1.2.3:22"; done > "$LIST"
check 'a list too long to read: nothing is allowed' "1 $EMPTY|refused the list of the server is too long" "$(run)|$(said)"

echo '10.1.2.3:22' > "$t/real"; rm -f "$LIST"; ln -s "$t/real" "$LIST"
check 'a link in place of the list is not followed' "1 $EMPTY|refused the list of the server is not a plain file" "$(run)|$(said)"
rm -f "$LIST"; mkdir "$LIST"
check 'nor a folder read' "1 $EMPTY" "$(run)"
rmdir "$LIST"; echo '10.1.2.3:22' > "$LIST"

touch "$t/ip-fails"
check 'the addresses of the box cannot be read: nothing is allowed' "1 $EMPTY|refused the addresses of this box cannot be read (ip)" "$(run)|$(said)"
rm "$t/ip-fails"

# The permission, read by the same rules as the server and llm-box permissions.
ALLOWED="0 nft -f -|flush set inet llm_box_web allowed_local|add element inet llm_box_web allowed_local { 10.1.2.3 . 22 }"
perm() { printf '%b' "$1" > "$PERMISSIONS"; run; }
check 'no permissions file: allowed' "$ALLOWED" "$(rm -f "$PERMISSIONS"; run)"
check 'other permissions off: allowed' "$ALLOWED" "$(perm '# ours\n\ninternet = off\n  delete=off  \r\naddresses = on\n')"
check 'addresses off: the set is emptied, and that is no error' "0 $EMPTY" "$(perm 'addresses = off\n')"
check 'and it is said' 'ok 0 (the permission addresses is off)' "$(said)"
check 'for admins: what they allowed stays allowed' "$ALLOWED" "$(perm 'addresses = admins\n')"
check 'neither on nor off: off' "0 $EMPTY" "$(perm 'addresses = yes\n')"
check 'on and off: off' "0 $EMPTY" "$(perm 'addresses = on\naddresses = off\n')"
check 'a line that names no permission turns everything off' "0 $EMPTY" "$(perm 'addresses = on\ninternt = off\n')"
check 'a line without =: everything off' "0 $EMPTY" "$(perm 'addresses on\n')"
check 'a file that is not text: everything off' "0 $EMPTY" "$(perm 'addresses = on\n\0377\0376\n')"
rm -f "$PERMISSIONS"; mkdir "$PERMISSIONS"
check 'a folder in its place: everything off' "0 $EMPTY" "$(run)"
rmdir "$PERMISSIONS"
check 'the helper knows the same permissions as llm-box' "$("$here/../bin/llm-box" permissions | awk '$2 == "on" || $2 == "off" { print $1 }' | paste -sd' ' -)" "$PERMISSION_NAMES"

# The firewall does not take the transaction: the set is emptied in a second one, and it fails.
touch "$t/nft-fails"
check 'nft fails: it tries to empty the set and says so' "1 $EMPTY|refused the firewall did not take the addresses (is the table loaded?); and the firewall set could not be emptied (is the table loaded?)" "$(run)|$(said)"
check 'with the permission off too' "1 $EMPTY" "$(perm 'addresses = off\n')"
rm "$t/nft-fails" "$PERMISSIONS"
# It takes the flush but not the entries.
nft() { local in; in=$(cat); { echo "nft $*"; echo "$in"; } >> "$t/nft"; [[ $in != *'add element'* ]]; }
check 'nft refuses the entries: the set is emptied' "1 $EMPTY|refused the firewall did not take the addresses (is the table loaded?)" "$(run)|$(said)"

check 'only root runs it' 1 "$(bash "$here/../web-addresses.sh" 2>&1 | grep -c 'run by root')"

# The same with the kernel: the table of web.sh in a network namespace of its own, the real nft.
ns() { unshare -Urn bash -c '. "$1"; . "$2"; set +eu; shift 2; "$@"' _ "$here/../web.sh" "$here/../web-addresses.sh" "$@" 2>/dev/null; }
ns_fill() { # ns_fill DIR -> the elements of the set after each step
  LIST=$1/addresses PERMISSIONS=$1/permissions STATUS=$1/status
  ip link set lo up; ip link add v0 type veth peer name v1; ip addr add 10.77.0.1/24 dev v0; ip link set v0 up
  nft_rules 0 | nft -f - || return 1
  elements() { nft list set inet llm_box_web allowed_local | tr -d '\n\t' | sed -n 's/.*elements = { \(.*\) }.*/\1/p' | tr -s ' '; }
  printf '192.168.1.40:631\n10.1.2.3:22\n' > "$LIST"; sync; echo "filled: $(elements)"
  printf '10.1.2.3:22\n' > "$LIST"; sync; echo "changed: $(elements)"
  printf '10.1.2.3:22\n10.77.0.1:9932\n' > "$LIST"; sync; echo "the box itself: $(elements)"
  printf '10.1.2.3:22\n' > "$LIST"; sync; echo "again: $(elements)"
  echo 'addresses = off' > "$PERMISSIONS"; sync; echo "off: $(elements)"
  rm "$PERMISSIONS"; sync; nft delete table inet llm_box_web; sync; echo "no table: $? $(head -1 "$STATUS")"
}
export -f ns_fill
if ns true && [ -n "$(ns nft_rules 0)" ] && ns nft list ruleset >/dev/null; then
  mkdir "$t/ns"
  check 'kernel: the set holds what is asked, and nothing as soon as something is wrong' \
    'filled: 10.1.2.3 . 22, 192.168.1.40 . 631|changed: 10.1.2.3 . 22|the box itself: |again: 10.1.2.3 . 22|off: |no table: 1 refused the firewall did not take the addresses (is the table loaded?); and the firewall set could not be emptied (is the table loaded?)' \
    "$(ns ns_fill "$t/ns" | paste -sd'|')"
else
  echo 'skip kernel checks of the helper: no network namespace or nft here'
fi

echo "web-addresses tests: $passed passed, $failed failed"
[ $failed = 0 ]
