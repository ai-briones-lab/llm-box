#!/bin/bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Tests of vpn with stand-ins for wg, qrencode and ip (no root, no WireGuard needed).
set -u
here=$(cd "$(dirname "$0")" && pwd)
t=$(mktemp -d); trap 'rm -rf "$t"' EXIT
mkdir "$t/bin" "$t/wg"
cat > "$t/bin/wg" <<'S'
#!/bin/bash
case $1 in
  genkey) echo "priv-$RANDOM$RANDOM" ;;
  pubkey) read -r k; echo "pub-of-$k" ;;
  set) echo "$*" >> "$WGLOG" ;;
  show) : ;;
esac
S
printf '#!/bin/bash\ncat >/dev/null; echo QR\n' > "$t/bin/qrencode"
printf '#!/bin/bash\nexit 0\n' > "$t/bin/ip"
chmod +x "$t/bin/"*
export PATH="$t/bin:$PATH" VPN_DIR="$t/wg" WGLOG="$t/wg.log"
printf '[Interface]\nAddress = 10.9.0.1/24\nListenPort = 51820\n' > "$t/wg/wg0.conf"
echo server-pub > "$t/wg/server.pub"
L="$here/../bin/vpn"
pass=0; fail=0
ok() { if eval "$2"; then pass=$((pass+1)); else fail=$((fail+1)); echo "FAIL: $1"; fi; }

ok "add refuses without endpoint" '! $L add phone 2>/dev/null'
echo "198.51.100.9:51820" > "$t/wg/endpoint"
ok "add phone" '$L add phone | grep -q QR'
ok "add laptop" '$L add laptop >/dev/null'
ok "phone gets .2, laptop .3" 'grep -q "^phone 10.9.0.2 " $t/wg/clients/devices.txt && grep -q "^laptop 10.9.0.3 " $t/wg/clients/devices.txt'
ok "client config: split tunnel to the server only" 'grep -q "^AllowedIPs = 10.9.0.1/32$" $t/wg/clients/phone.conf && grep -q "^Endpoint = 198.51.100.9:51820$" $t/wg/clients/phone.conf && grep -q "^PublicKey = server-pub$" $t/wg/clients/phone.conf'
ok "client config is private" '[ "$(stat -c %a $t/wg/clients/phone.conf)" = 600 ]'
ok "server conf has two peers, no private key" '[ "$(grep -c "^\[Peer\]" $t/wg/wg0.conf)" = 2 ] && ! grep -q "PrivateKey" $t/wg/wg0.conf'
ok "peer applied live" 'grep -q "set wg0 peer pub-of-priv-.* allowed-ips 10.9.0.2/32" $WGLOG'
ok "duplicate name refused" '! $L add phone 2>/dev/null'
ok "bad name refused" '! $L add "a b" 2>/dev/null && ! $L add ../x 2>/dev/null'
ok "list shows both" '[ "$($L list | wc -l)" = 2 ]'
ok "remove phone" '$L remove phone >/dev/null'
ok "phone gone, laptop kept" '! grep -q phone $t/wg/wg0.conf && grep -q "# vpn: laptop" $t/wg/wg0.conf && [ "$(grep -c "^\[Peer\]" $t/wg/wg0.conf)" = 1 ] && grep -q "AllowedIPs = 10.9.0.3/32" $t/wg/wg0.conf && [ ! -e $t/wg/clients/phone.conf ]'
ok "peer removed live" 'grep -q "peer pub-of-priv-.* remove" $WGLOG'
ok "freed address is reused" '$L add tablet >/dev/null && grep -q "^tablet 10.9.0.2 " $t/wg/clients/devices.txt'
ok "interface section intact" 'head -3 $t/wg/wg0.conf | grep -q "ListenPort = 51820"'
echo "vpn tests: $pass passed, $fail failed"
[ "$fail" = 0 ]
