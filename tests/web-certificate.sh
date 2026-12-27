#!/bin/bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Tests of web-certificate.sh, with real certificates in a folder of the test (no root).
set -u
here=$(cd "$(dirname "$0")" && pwd)
t=$(mktemp -d); trap 'rm -rf "$t"' EXIT
export LLM_BOX_HTTPS_DIR="$t/https" LLM_BOX_NAMES="$t/names" LLM_BOX_HTTPS_GROUP; LLM_BOX_HTTPS_GROUP=$(id -gn)
passed=0 failed=0
check() { if [ "$2" = "$3" ]; then passed=$((passed + 1)); else echo "FAIL $1: expected '$2', got '$3'"; failed=$((failed + 1)); fi; }
. "$here/../web-certificate.sh"; set +e
own_hostname() { echo mybox; }
addresses() { printf '192.168.1.20\n10.9.0.1\n'; }
run() { out=$( (main "$@") 2>&1); code=$?; }
sum() { sha256sum "$t/https/$1" 2>/dev/null | cut -c1-16; }

printf '# mine\nbox.example.ch\n1.2.3.4\nnot a name!\n' > "$t/names"
run; check 'a certificate is made' 0 "$code"
check 'for the names and private addresses' 'box.example.ch 1' "$(grep -o 'box.example.ch' <<<"$out" | head -1) $(openssl x509 -in "$t/https/cert.pem" -noout -ext subjectAltName | grep -c 'DNS:mybox.lan.*IP Address:192.168.1.20')"
check 'not for what is no name' 0 "$(openssl x509 -in "$t/https/cert.pem" -noout -text | grep -c '1\.2\.3\.4\|notaname')"
check 'the keys are not for everybody' '600 640' "$(stat -c %a "$t/https/ca.key" "$t/https/key.pem" | paste -sd' ' -)"
ca=$(sum ca.crt) cert=$(sum cert.pem)
run; check 'again: nothing to do' " $ca $cert" "$out $(sum ca.crt) $(sum cert.pem)"
addresses() { echo 192.168.1.77; }
run; check 'a new address: a new certificate, the same authority' "$ca yes" "$(sum ca.crt) $([ "$(sum cert.pem)" != "$cert" ] && openssl x509 -in "$t/https/cert.pem" -noout -ext subjectAltName | grep -q 192.168.1.77 && echo yes)"
echo new.example.ch >> "$t/names"
run; check 'a name the authority may not speak for is said, and left out' '0 1 0' "$code $(grep -c 'Not in the certificate.*new.example.ch' <<<"$out") $(openssl x509 -in "$t/https/cert.pem" -noout -text | grep -c new.example.ch)"

# With its key, the authority can still not speak for another site.
work=$t/evil; mkdir "$work"
printf '[req]\ndistinguished_name=dn\nprompt=no\n[dn]\nCN=x\n[s]\nsubjectAltName=DNS:www.example.com\nextendedKeyUsage=serverAuth\n' > "$work/c"
openssl req -new -newkey ec -pkeyopt ec_paramgen_curve:P-256 -noenc -config "$work/c" -keyout "$work/k" -out "$work/r" 2>/dev/null
openssl x509 -req -in "$work/r" -CA "$t/https/ca.crt" -CAkey "$t/https/ca.key" -set_serial 7 -days 9 -extfile "$work/c" -extensions s -out "$work/o" 2>/dev/null
check 'a certificate for another site is refused' 1 "$(openssl verify -CAfile "$t/https/ca.crt" "$work/o" 2>&1 | grep -c 'permitted subtree violation')"

run new-authority; check 'a new authority takes the name in' "1 $([ "$(sum ca.crt)" != "$ca" ] && echo new)" "$(openssl x509 -in "$t/https/cert.pem" -noout -text | grep -c new.example.ch) new"
EARLY=$((400 * 86400)); cert=$(sum cert.pem) ca=$(sum ca.crt)
run; check 'one that ends soon is renewed, the authority stays' "yes $ca" "$([ "$(sum cert.pem)" != "$cert" ] && echo yes) $(sum ca.crt)"
# shellcheck disable=SC2034  # read by the helper
EARLY=$((60 * 86400))

# A certificate from elsewhere.
cp "$t/https/cert.pem" "$t/mine.pem"; cp "$t/https/key.pem" "$t/mine.key"; cp "$work/k" "$t/other.key"
printf 'certificate = %s\nkey = %s\n' "$t/mine.pem" "$t/other.key" > "$t/https/own"; cert=$(sum cert.pem)
openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -noenc -days 90 -subj /CN=a -addext subjectAltName=DNS:box.firm.example -keyout "$t/mine.key" -out "$t/mine.pem" 2>/dev/null
run; check 'a key of another certificate is refused, the one served stays' "1 $cert 1" "$code $(sum cert.pem) $(grep -c 'is not the key of' <<<"$out")"
sed -i "s#$t/other.key#$t/mine.key#" "$t/https/own"
run; check 'the right two are taken' "0 $(sha256sum "$t/mine.pem" | cut -c1-16) 640" "$code $(sum cert.pem) $(stat -c %a "$t/https/key.pem")"
check "and the box's authority is put away" no "$([ -e "$t/https/ca.crt" ] || echo no)"
run; check 'again: nothing to do' '' "$out"

echo "web-certificate tests: $passed passed, $failed failed"
[ $failed = 0 ]
