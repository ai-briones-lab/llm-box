#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# llm-box-web-addresses: the helper of root that lets the projects of the page reach the local
# addresses they were given. web.sh installs it as /usr/local/sbin/llm-box-web-addresses; it is
# not run by hand. systemd starts it when the page's server writes its list anew, when the
# permissions change and after the firewall table is loaded.
#
# The firewall table of web.sh drops what the user llmbox (the page and every container) sends
# to private addresses, except to the ADDRESS . PORT of the set 'allowed_local'. This fills the
# set from the server's list: every project's entries together, one ADDRESS:PORT a line.
#
# The server runs without root and is not trusted here. Every line is checked again:
#   - exactly A.B.C.D:PORT in decimal, nothing before or after, no range, no network;
#   - the address in 10.0.0.0/8, 172.16.0.0/12 or 192.168.0.0/16 (so never loopback, link-local,
#     multicast, 0.0.0.0/8, nor 100.64.0.0/10), and not an address of this box;
#   - at most MAX entries.
# The permission 'addresses' is read here too (/etc/llm-box/permissions, by the rules of
# bin/llm-box and web/src/permissions.rs): off, the set is empty.
# Anything wrong, anywhere: the set is left EMPTY, never as it was and never in part. The set
# changes in one nft transaction. What was done is said in STATUS (first line 'ok N' or
# 'refused REASON'), which the page and llm-box report show; no line of the list is ever
# printed unchecked.
set -uo pipefail

LIST=/var/lib/llm-box-web/addresses
PERMISSIONS=/etc/llm-box/permissions
STATUS=/run/llm-box-web-addresses
LOCK=/run/llm-box-web-addresses.lock
TABLE='inet llm_box_web'
SET=allowed_local
MAX=128
MAX_BYTES=16384
# Every permission there is: a line of the permissions file that names none of them turns all
# of them off (tests/web-addresses.sh compares this list with that of bin/llm-box).
PERMISSION_NAMES='internet limits create rename delete model terminal addresses reset restore search chatcode rewind mail voice complete'

# permitted -> 0 when the box lets projects reach local addresses. No file: yes.
permitted() {
  [ -e "$PERMISSIONS" ] || [ -L "$PERMISSIONS" ] || return 0
  [ -f "$PERMISSIONS" ] && [ -r "$PERMISSIONS" ] || return 1
  iconv -f UTF-8 -t UTF-8 "$PERMISSIONS" >/dev/null 2>&1 || return 1
  awk -v names="$PERMISSION_NAMES" '
    BEGIN { n = split(names, order, " "); for (i = 1; i <= n; i++) known[order[i]] = 1 }
    { sub(/\r$/, ""); gsub(/^[ \t]+|[ \t]+$/, "") }
    /^$/ || /^#/ { next }
    {
      eq = index($0, "="); name = substr($0, 1, eq - 1); value = substr($0, eq + 1)
      gsub(/^[ \t]+|[ \t]+$/, "", name); gsub(/^[ \t]+|[ \t]+$/, "", value)
      if (!eq || !(name in known)) off = 1
      else if (name == "addresses" && value != "on" && value != "admins") off = 1
    }
    END { exit off ? 1 : 0 }' "$PERMISSIONS"
}

# own_addresses -> the IPv4 addresses of this box, one a line; fails when they cannot be read.
own_addresses() {
  local out
  out=$(ip -4 -o addr show 2>/dev/null) || return 1
  [ -n "$out" ] || return 1
  awk '{ for (i = 1; i < NF; i++) if ($i == "inet") { sub(/\/.*/, "", $(i + 1)); print $(i + 1) } }' <<<"$out"
}

# private_address A B C D -> 0 for 10/8, 172.16/12, 192.168/16
private_address() {
  [ "$1" = 10 ] || { [ "$1" = 172 ] && [ "$2" -ge 16 ] && [ "$2" -le 31 ]; } || { [ "$1" = 192 ] && [ "$2" = 168 ]; }
}

# wanted -> ENTRIES holds the checked entries as nft elements ("A.B.C.D . PORT", one a line,
# each once). Fails with the reason in REASON, and ENTRIES empty, when anything at all is wrong.
REASON='' ENTRIES=''
wanted() {
  local text line n=0 own a b c d port o entries='' count
  REASON='' ENTRIES=''
  [ -e "$LIST" ] || [ -L "$LIST" ] || return 0
  if [ -L "$LIST" ] || [ ! -f "$LIST" ]; then REASON='the list of the server is not a plain file'; return 1; fi
  if [ "$(stat -c %s "$LIST" 2>/dev/null || echo 999999999)" -gt $MAX_BYTES ]; then REASON='the list of the server is too long'; return 1; fi
  text=$(LC_ALL=C head -c $MAX_BYTES "$LIST" | LC_ALL=C tr '\0' '?'; echo x) || { REASON='the list of the server cannot be read'; return 1; }
  text=${text%x}
  own=$(own_addresses) || { REASON='the addresses of this box cannot be read (ip)'; return 1; }
  local LC_ALL=C
  while IFS= read -r line || [ -n "$line" ]; do
    n=$((n + 1))
    [ -n "$line" ] || continue
    [[ $line != '#'* ]] || continue
    if ! [[ $line =~ ^(0|[1-9][0-9]{0,2})\.(0|[1-9][0-9]{0,2})\.(0|[1-9][0-9]{0,2})\.(0|[1-9][0-9]{0,2}):([1-9][0-9]{0,4})$ ]]; then
      REASON="line $n of the list is not ADDRESS:PORT"; return 1
    fi
    a=${BASH_REMATCH[1]} b=${BASH_REMATCH[2]} c=${BASH_REMATCH[3]} d=${BASH_REMATCH[4]} port=${BASH_REMATCH[5]}
    for o in "$a" "$b" "$c" "$d"; do
      [ "$o" -le 255 ] || { REASON="line $n of the list is not an address"; return 1; }
    done
    [ "$port" -le 65535 ] || { REASON="line $n of the list has no port from 1 to 65535"; return 1; }
    private_address "$a" "$b" || { REASON="line $n of the list is not an address of a local network"; return 1; }
    if grep -qxF "$a.$b.$c.$d" <<<"$own"; then REASON="$a.$b.$c.$d is an address of this box"; return 1; fi
    entries+="$a.$b.$c.$d . $port"$'\n'
  done <<<"$text"
  entries=$(printf '%s' "$entries" | sort -u)
  count=$(grep -c . <<<"$entries" || true)
  [ "$count" -le $MAX ] || { REASON="more than $MAX addresses"; return 1; }
  ENTRIES=$entries
}

# apply ELEMENTS -> the set holds exactly these (lines "A.B.C.D . PORT"), in one transaction.
apply() {
  local elements
  elements=$(paste -sd, - <<<"$1" | sed 's/,/, /g')
  {
    echo "flush set $TABLE $SET"
    [ -z "$elements" ] || echo "add element $TABLE $SET { $elements }"
  } | nft -f -
}

# status FIRST_LINE [ELEMENTS]
status() {
  local tmp
  tmp=$(mktemp "$STATUS.XXXXXX" 2>/dev/null) || return 0
  local list=${2:-}
  { echo "$1"; [ -z "$list" ] || echo "${list// . /:}"; } > "$tmp"
  if ! { chmod 644 "$tmp" && mv -f "$tmp" "$STATUS"; }; then rm -f "$tmp"; fi
}

# sync -> fills the set from the list. 0: the set holds what the server asked for (or the box
# does not permit any, and it is empty); 1: something was wrong and the set is empty, or could
# not even be emptied (then nothing is said to be allowed).
sync() {
  if ! permitted; then
    if apply ''; then status 'ok 0 (the permission addresses is off)'; return 0; fi
    status 'refused the firewall set could not be emptied (is the table loaded?)'; return 1
  fi
  if wanted && apply "$ENTRIES"; then
    status "ok $(grep -c . <<<"$ENTRIES" || true)" "$ENTRIES"; return 0
  fi
  [ -n "$REASON" ] || REASON='the firewall did not take the addresses (is the table loaded?)'
  if apply ''; then status "refused $REASON"
  else status "refused $REASON; and the firewall set could not be emptied (is the table loaded?)"; fi
  echo "llm-box-web-addresses: $REASON: no local address is allowed" >&2
  return 1
}

main() {
  [ "$(id -u)" = 0 ] || { echo 'llm-box-web-addresses: run by root (systemd does)' >&2; exit 1; }
  local before after rc=0
  # One at a time: systemd and web.sh may both start it.
  exec 9> "$LOCK" && flock 9
  # Again when the list changed meanwhile: systemd does not watch it while this runs.
  for _ in 1 2 3; do
    before=$(cksum "$LIST" "$PERMISSIONS" 2>&1)
    rc=0; sync || rc=1
    after=$(cksum "$LIST" "$PERMISSIONS" 2>&1)
    [ "$before" != "$after" ] || break
  done
  exit $rc
}

if [ "${BASH_SOURCE[0]}" = "$0" ]; then main "$@"; fi
