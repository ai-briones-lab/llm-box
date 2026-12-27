#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# llm-box-web-certificate: root's helper that keeps the certificate of the page, once 'llm-box
# https on' was said. web.sh installs it as /usr/local/sbin/llm-box-web-certificate, and systemd
# runs it every hour: it writes something only when there is something to do.
#
# With the box's own authority (the usual case, no domain needed): it makes that authority once,
# then a certificate for the names and the private addresses this box has now, anew when these
# change and 60 days before it ends. Devices trust the authority, so a renewal asks nothing of them.
# The authority is held to this box: it can only speak for the box's own names, those of
# /etc/llm-box/names, and private addresses. Even with its key nobody could pose as another site
# to the devices that trust it. A name added later is outside of it, which this says:
#   llm-box-web-certificate new-authority    makes another one (every device installs it again)
# With a certificate from elsewhere (DIR/own names its two files): it copies them when they change.
set -euo pipefail

DIR=${LLM_BOX_HTTPS_DIR:-/etc/llm-box/https}
NAMES=${LLM_BOX_NAMES:-/etc/llm-box/names}
GROUP=${LLM_BOX_HTTPS_GROUP:-llmbox}
ENDINGS='local lan home home.arpa internal localdomain'
CA_DAYS=3650
DAYS=365
EARLY=$((60 * 86400))

fail() { echo "llm-box-web-certificate: $*" >&2; exit 1; }

own_hostname() { tr 'A-Z' 'a-z' < /proc/sys/kernel/hostname; }

# names -> the DNS names of this box, one a line: the machine's own, as the page's server knows
# it (web/src/hosts.rs), and those of the names file.
names() {
  local own end
  own=$(own_hostname)
  if [[ $own =~ ^[a-z0-9]([a-z0-9-]*[a-z0-9])?$ ]]; then
    echo "$own"
    for end in $ENDINGS; do echo "$own.$end"; done
  fi
  [ ! -r "$NAMES" ] || sed 's/#.*//; s/[[:space:]]//g; s/\.$//' "$NAMES" | tr 'A-Z' 'a-z' |
    grep -E '^[a-z0-9]([a-z0-9-]*[a-z0-9])?(\.[a-z0-9]([a-z0-9-]*[a-z0-9])?)*$' | grep -vE '^[0-9.]+$' || true
}

# addresses -> this box's private IPv4 addresses, one a line.
addresses() {
  ip -4 -o addr show scope global 2>/dev/null | awk '{ for (i = 1; i < NF; i++) if ($i == "inet") { sub(/\/.*/, "", $(i + 1)); print $(i + 1) } }' |
    grep -E '^(10\.|192\.168\.|172\.(1[6-9]|2[0-9]|3[01])\.)' | sort -u || true
}

# put FILE MODE: writes what it reads, in one step.
put() {
  local tmp; tmp=$(mktemp "$DIR/.new.XXXXXX")
  cat > "$tmp"; chmod "$2" "$tmp"
  [ "$2" != 640 ] || chgrp "$GROUP" "$tmp"
  mv "$tmp" "$DIR/$1"
}

make_authority() {
  local list=$1 work name n=0
  work=$(mktemp -d); chmod 700 "$work"
  {
    printf '[req]\ndistinguished_name=dn\nprompt=no\nx509_extensions=ca\n[dn]\nCN=llm-box %s, made %s\n' "$(own_hostname | cut -c1-30)" "$(date +%F)"
    printf '[ca]\nbasicConstraints=critical,CA:TRUE,pathlen:0\nkeyUsage=critical,keyCertSign,cRLSign\n'
    printf 'extendedKeyUsage=serverAuth\nsubjectKeyIdentifier=hash\nnameConstraints=critical,@only\n[only]\n'
    while read -r name; do [ -z "$name" ] || { n=$((n + 1)); echo "permitted;DNS.$n=$name"; }; done <<<"$list"
    printf 'permitted;IP.1=10.0.0.0/255.0.0.0\npermitted;IP.2=172.16.0.0/255.240.0.0\npermitted;IP.3=192.168.0.0/255.255.0.0\n'
  } > "$work/ca.conf"
  openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -noenc -sha256 -days $CA_DAYS \
    -config "$work/ca.conf" -keyout "$work/ca.key" -out "$work/ca.crt" 2>"$work/said" ||
    { cat "$work/said" >&2; rm -rf "$work"; fail 'the authority was not made'; }
  put ca.key 600 < "$work/ca.key"
  put ca.crt 644 < "$work/ca.crt"
  put ca.names 644 <<<"$list"
  rm -rf "$work"
  echo 'Made the authority of this box. Every device has to install it once.'
}

make_certificate() {
  local list=$1 work item kind n=0
  work=$(mktemp -d); chmod 700 "$work"
  {
    printf '[req]\ndistinguished_name=dn\nprompt=no\n[dn]\nCN=llm-box\n[server]\nbasicConstraints=critical,CA:FALSE\n'
    printf 'keyUsage=critical,digitalSignature\nextendedKeyUsage=serverAuth\nauthorityKeyIdentifier=keyid\nsubjectAltName=@for\n[for]\n'
    while read -r kind item; do n=$((n + 1)); echo "$kind.$n=$item"; done <<<"$list"
  } > "$work/server.conf"
  if ! { openssl req -new -newkey ec -pkeyopt ec_paramgen_curve:P-256 -noenc -sha256 -config "$work/server.conf" \
      -keyout "$work/key.pem" -out "$work/server.csr" &&
    openssl x509 -req -in "$work/server.csr" -CA "$DIR/ca.crt" -CAkey "$DIR/ca.key" -set_serial "0x$(openssl rand -hex 16)" \
      -sha256 -days $DAYS -extfile "$work/server.conf" -extensions server -out "$work/cert.pem" &&
    openssl verify -CAfile "$DIR/ca.crt" "$work/cert.pem"; } >"$work/said" 2>&1; then
    cat "$work/said" >&2; rm -rf "$work"; fail 'the certificate was not made'
  fi
  put key.pem 640 < "$work/key.pem"
  put cert.pem 644 < "$work/cert.pem"
  put cert.names 644 <<<"$list"
  rm -rf "$work"
  echo "Made a certificate for: $(cut -d' ' -f2 <<<"$list" | paste -sd' ' -)"
}

# Is it still good for a while? good FILE
good() { [ -s "$DIR/$1" ] && openssl x509 -in "$DIR/$1" -noout -checkend $EARLY >/dev/null 2>&1; }

from_the_box() {
  local all permitted outside list
  all=$(names | sort -u)
  if [ "${1:-}" = new-authority ] || [ ! -s "$DIR/ca.key" ] || ! good ca.crt; then
    make_authority "$all"
    rm -f "$DIR/cert.names"
  fi
  permitted=$(sort -u "$DIR/ca.names")
  outside=$(comm -23 <(echo "$all") <(echo "$permitted"))
  [ -z "$outside" ] || echo "Not in the certificate, because the box's authority was made before: $(paste -sd' ' - <<<"$outside")" \
    "(sudo llm-box https new-authority makes another one, which every device installs again)"
  list=$({ comm -12 <(echo "$all") <(echo "$permitted") | sed '/^$/d; s/^/DNS /'; addresses | sed 's/^/IP /'; })
  [ -n "$list" ] || fail 'this box has no name and no private address to make a certificate for'
  if ! good cert.pem || [ ! -s "$DIR/key.pem" ] || [ "$(cat "$DIR/cert.names" 2>/dev/null)" != "$list" ]; then
    make_certificate "$list"
  fi
}

from_elsewhere() {
  local cert key a b
  cert=$(sed -n 's/^certificate *= *//p' "$DIR/own" | head -1)
  key=$(sed -n 's/^key *= *//p' "$DIR/own" | head -1)
  [ -r "$cert" ] && [ -r "$key" ] || fail "$DIR/own names a file that cannot be read: '$cert', '$key'"
  if cmp -s "$cert" "$DIR/cert.pem" && cmp -s "$key" "$DIR/key.pem"; then
    :
  else
    a=$(openssl x509 -in "$cert" -noout -pubkey 2>/dev/null) || fail "$cert is not a certificate"
    b=$(openssl pkey -in "$key" -pubout -passin pass: 2>/dev/null) || fail "$key is not a key, or it has a password"
    [ "$a" = "$b" ] || fail "$key is not the key of $cert"
    put key.pem 640 < "$key"
    put cert.pem 644 < "$cert"
    echo "Took the certificate of $cert"
  fi
  # The box's own authority is not what the devices need here.
  rm -f "$DIR/ca.crt" "$DIR/ca.key" "$DIR/ca.names" "$DIR/cert.names"
  openssl x509 -in "$DIR/cert.pem" -noout -checkend $((14 * 86400)) >/dev/null ||
    echo "It ends soon: $(openssl x509 -in "$DIR/cert.pem" -noout -enddate | cut -d= -f2). Renew the files it comes from; they are taken within the hour." >&2
}

main() {
  umask 077
  [ -d "$DIR" ] || install -d -m 755 "$DIR"
  exec 9>"$DIR/.lock"; flock 9
  if [ -e "$DIR/own" ]; then from_elsewhere; else from_the_box "${1:-}"; fi
}

if [ "${BASH_SOURCE[0]}" = "$0" ]; then main "$@"; fi
