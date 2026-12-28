#!/bin/bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Tests of bin/llm-box (the steps after install.sh) with stand-ins for the machine's tools.
set -u
here=$(cd "$(dirname "$0")" && pwd)
t=$(mktemp -d); trap 'rm -rf "$t"' EXIT
mkdir -p "$t/bin" "$t/efi" "$t/llama/current" "$t/checkout"
stub() { printf '#!/bin/bash\n%s\n' "$2" > "$t/bin/$1"; chmod +x "$t/bin/$1"; }
stub ip 'case "$*" in "-4 route get 1.1.1.1") echo "1.1.1.1 via 192.168.20.1 dev eno1 src 192.168.20.150 uid 1000" ;; *wg0*) cat '"$t"'/wg0 2>/dev/null ;; esac'
stub curl 'exit 7'
# sudo runs the command as "root": an id that answers 0.
mkdir -p "$t/root"; printf '#!/bin/bash\necho 0\n' > "$t/root/id"; chmod +x "$t/root/id"
stub sudo 'PATH='"$t"'/root:$PATH "$@"'
llama() { # llama DEVICE_LINE: the llama-server stand-in lists that device
  printf '#!/bin/bash\ncase $1 in --version) echo "version: 1.2.0 (build 13435)" ;; --list-devices) printf "Available devices:\\n%s\\n" ;; esac\n' "$1" \
    > "$t/llama/current/llama-server"
  chmod +x "$t/llama/current/llama-server"
}
llama ''; echo cuda > "$t/llama/current/.backend"
printf 'CHECKOUT=%q\nFIRST_MODEL=qwen4\n' "$t/checkout" > "$t/conf"
echo VERSION_ID=13 > "$t/debian13"; echo VERSION_ID=12 > "$t/debian12"
printf 'version = 1\n[*]\nparallel = 1\n' > "$t/models.ini"
printf '#!/bin/bash\necho "report $*"\n' > "$t/checkout/report.sh"; chmod +x "$t/checkout/report.sh"
export PATH="$t/bin:$PATH" EFIVARS="$t/efi" LLAMA_ROOT="$t/llama" LLM_BOX_CONF="$t/conf" \
  LLM_BOX_INI="$t/models.ini" WEB_UNIT="$t/none" WEB_KEY="$t/key" OS_RELEASE="$t/debian13" SUDO_USER=anna
B="$here/../bin/llm-box"
before=$(( $(stat -c %Y "$t/conf") - 60 )); after=$(( $(stat -c %Y "$t/conf") + 60 ))
pass=0; fail=0
ok() { if eval "$2"; then pass=$((pass+1)); else fail=$((fail+1)); echo "FAIL: $1"; echo "$out" | sed 's/^/    /'; fi; }

printf '\x07\x00\x00\x00\x01' > "$t/efi/SecureBoot-8be4df61-93ca-11d2-aa0d-00e098032b8c"
out=$(BOOT_TIME=$before "$B")
ok 'right after the install it says to restart' 'grep -q "2. Graphics card: TO DO, restart" <<<"$out" && grep -q "sudo reboot" <<<"$out"'
ok 'with Secure Boot it explains the blue screen' 'grep -q "Enroll MOK, Continue" <<<"$out"'
ok 'the model waits for the card' 'grep -q "llm-box get qwen4 .*23 to 36 GB" <<<"$out" && grep -q "after step 2" <<<"$out"'
ok 'the install is done, with its build' 'grep -q "1. Install: done (build 13435, cuda version" <<<"$out"'
ok 'the next commands are the short ones' 'grep -q "llm-box vpn " <<<"$out" && grep -q "llm-box web " <<<"$out" && ! grep -q "wireguard.sh\|web.sh" <<<"$out"'
ok 'the SSH lines use the person and the address of the box' 'grep -q "ssh anna@192.168.20.150$" <<<"$out" && grep -q "ssh -L 9931:127.0.0.1:9931 anna@192.168.20.150" <<<"$out"'
ok 'without the web page there is no agent page line' '! grep -q "agent page:" <<<"$out"'
ok 'it says how to use another port on the computer' 'grep -q "ssh -L 19932:127.0.0.1:9932" <<<"$out"'
ok 'it fits on one screen' '[ "$(wc -l <<<"$out")" -le 45 ]'
rm "$t/efi/"*
out=$(BOOT_TIME=$before "$B")
ok 'without Secure Boot no blue screen is mentioned' '! grep -q "Enroll MOK" <<<"$out" && grep -q "sudo reboot" <<<"$out"'
out=$(BOOT_TIME=$after "$B")
ok 'a driver failing after the restart points to the report' 'grep -q "TO DO, the driver does not work" <<<"$out" && grep -q "llm-box report " <<<"$out" && ! grep -q "sudo reboot" <<<"$out"'

llama '  CUDA0: NVIDIA GeForce RTX 3080 (10240 MiB, 9800 MiB free)'
out=$(BOOT_TIME=$after "$B")
ok 'a working card is done' 'grep -q "2. Graphics card: done (NVIDIA GeForce RTX 3080" <<<"$out"'
ok 'then the model is the next thing, without waiting' 'grep -q "3. Model: to do" <<<"$out" && ! grep -q "after step 2" <<<"$out"'
printf '[qwen4]\nhf-repo = unsloth/Qwen4-35B-A3B-GGUF:UD-Q4_K_XL\n' >> "$t/models.ini"
out=$("$B")
ok 'a model in models.ini is done' 'grep -q "3. Model: done (qwen4)" <<<"$out" && grep -q "llm-box ask qwen4" <<<"$out"'

echo cpu > "$t/llama/current/.backend"; llama ''
out=$("$B")
ok 'without a card the processor is used, nothing to do' 'grep -q "2. Graphics card: none used" <<<"$out"'
echo cuda > "$t/llama/current/.backend"

ok 'the agent is ready when Pi is there' 'stub pi "true"; out=$("$B"); grep -q "Agent in a terminal: ready" <<<"$out" && grep -q "Enter on" <<<"$out"'

echo 'wg0 UNKNOWN 10.9.0.1/24' > "$t/wg0"
out=$("$B")
ok 'a VPN in place shows how to add a device' 'grep -q "WireGuard): done" <<<"$out" && grep -q "llm-box vpn add NAME" <<<"$out"'
ok 'with the VPN the web page is offered' 'grep -q "llm-box web .*says its address on this network" <<<"$out"'
out=$(OS_RELEASE=$t/debian12 "$B")
ok 'on Debian 12 the web page is said to need Debian 13' 'grep -q "web page: optional, needs Debian 13" <<<"$out"'
export WEB_ACCOUNT="$t/account" WEB_FW="$t/fw"
unit() { # unit [local-only] LISTEN...: a web page unit serving on those addresses
  local mark='' a line=/usr/local/bin/llm-box-web
  [ "$1" != local-only ] || { mark='# llm-box: local-only'; shift; }
  for a in "$@"; do line+=" --listen $a:9932"; done
  printf '%s\n[Service]\nExecStart=%s --projects /srv\n' "$mark" "$line" > "$t/web.service"
}
unit 127.0.0.1
out=$(WEB_UNIT=$t/web.service "$B")
ok 'a page from before (SSH only) is offered on the local network' 'grep -q "Agent in a web page: done, only through SSH" <<<"$out" && grep -q "llm-box web .*opens it to the local network" <<<"$out"'
ok 'and the agent page goes through SSH meanwhile' 'grep -q "agent page: ssh -L 9932:127.0.0.1:9932 anna@" <<<"$out"'
unit local-only 127.0.0.1
out=$(WEB_UNIT=$t/web.service "$B")
ok 'a page kept local on purpose, without the VPN, is offered on it' 'grep -q "llm-box web .*also serves it on the VPN" <<<"$out"'
unit 0.0.0.0
out=$(WEB_UNIT=$t/web.service "$B")
ok 'a page on the network without an account says to choose one' 'grep -q "Agent in a web page: TO DO, nobody can sign in" <<<"$out" && grep -q "llm-box password" <<<"$out"'
printf 'team\tpbkdf2-sha256\t1\t00\t00\n' > "$t/account"
out=$(WEB_UNIT=$t/web.service "$B")
ok 'with an account it gives the address with the port when 80 is not sent' 'grep -q "Agent in a web page: done: http://192.168.20.150:9932 from this network" <<<"$out"'
ok 'and the agent page needs no SSH' 'grep -q "agent page: http://192.168.20.150:9932 " <<<"$out" && ! grep -q "ssh -L 9932" <<<"$out"'
echo '    fib daddr type local tcp dport 80 redirect to :9932' > "$t/fw"
out=$(WEB_UNIT=$t/web.service "$B")
ok 'with port 80 sent to the page the address is the bare IP' 'grep -q "done: http://192.168.20.150 from this network" <<<"$out"'
out=$(WEB_UNIT=$t/web.service WEB_ACCOUNT=$t/noread/account "$B")
ok 'someone who cannot see the page folder is not told there is no account' '! grep -q "nobody can sign in" <<<"$out"'

# llm-box web and vpn: the scripts of the folder are stand-ins that log how they were called.
for s in web.sh wireguard.sh; do
  printf '#!/bin/bash\necho "%s $*" >> %s/calls\n[ ! -e %s/%s.fails ]\n' "$s" "$t" "$t" "$s" > "$t/checkout/$s"; chmod +x "$t/checkout/$s"
done
stub systemctl 'case $1 in is-active) cat '"$t"'/web-state ;; restart) echo "restart $2" >> '"$t"'/calls ;; esac'
echo active > "$t/web-state"
calls() { cat "$t/calls" 2>/dev/null | paste -sd'|' -; rm -f "$t/calls"; }
rm "$t/wg0"
out=$("$B" web); c=$(calls)
ok 'web installs the page when it is missing, on the local network' '[ "$c" = "web.sh " ]'
unit 0.0.0.0
out=$(WEB_UNIT=$t/web.service "$B" web); c=$(calls)
ok 'a page on the network and running is left alone' '[ -z "$c" ]'
echo 'table without port 80' > "$t/fw-9932"
out=$(WEB_UNIT=$t/web.service WEB_FW=$t/fw-9932 "$B" web); c=$(calls)
ok 'without port 80 web asks web.sh to take it, if it is free now' '[ "$c" = "web.sh firewall" ] && grep -q "http://192.168.20.150:9932$" <<<"$out"'
out=$(WEB_UNIT=$t/web.service "$B" web); c=$(calls)
ok 'web gives the address on this network' 'grep -q "from any computer or phone on this network: http://192.168.20.150$" <<<"$out"'
ok 'and where the name and password come from, without SSH' 'grep -q "llm-box password" <<<"$out" && ! grep -q "ssh -L" <<<"$out" && ! grep -q "llm-box key" <<<"$out"'
ok 'and that it is not encrypted' 'grep -q "not encrypted" <<<"$out"'
echo 'wg0 UNKNOWN 10.9.0.1/24' > "$t/wg0"
out=$(WEB_UNIT=$t/web.service "$B" web); c=$(calls)
ok 'the VPN needs nothing more, its address is given' '[ -z "$c" ] && grep -q "through the VPN: *http://10.9.0.1$" <<<"$out"'
rm "$t/account"
out=$(WEB_UNIT=$t/web.service "$B" web); c=$(calls)
ok 'without an account web says nobody can sign in yet' 'grep -q "nobody can sign in yet: llm-box password" <<<"$out"'
printf 'team\tpbkdf2-sha256\t1\t00\t00\n' > "$t/account"
echo failed > "$t/web-state"
out=$(WEB_UNIT=$t/web.service "$B" web); c=$(calls)
ok 'a page that stopped is started again' '[ "$c" = "restart llm-box-web.service" ]'
echo active > "$t/web-state"
unit 127.0.0.1 10.9.0.1
out=$(WEB_UNIT=$t/web.service "$B" web); c=$(calls)
ok 'a page from before (SSH and VPN) is put on the local network' '[ "$c" = "web.sh " ] && grep -q "now opens from the local network" <<<"$out"'
unit local-only 127.0.0.1
out=$(WEB_UNIT=$t/web.service "$B" web); c=$(calls)
ok 'a page kept local on purpose stays so, and goes on the VPN' '[ "$c" = "web.sh --local-only --listen 10.9.0.1" ]'
ok 'and is opened through SSH' 'grep -q "ssh -L 9932:127.0.0.1:9932 anna@192.168.20.150" <<<"$out" && grep -q "ssh -L 19932:127.0.0.1:9932" <<<"$out"'
out=$(WEB_UNIT=$t/web.service "$B" web --local-only --listen 192.168.20.150); c=$(calls)
ok 'web passes its options to web.sh' '[ "$c" = "web.sh --local-only --listen 192.168.20.150" ]'
mkdir -p "$t/checkout/web/static"; echo 'v2' > "$t/checkout/web/static/app.js"
unit local-only 127.0.0.1 192.168.20.150 10.9.0.1
out=$(WEB_UNIT=$t/web.service WEB_BUILT=$t/built "$B" web); c=$(calls)
ok 'a local page older than the folder is rebuilt, on the same addresses' '[ "$c" = "web.sh --local-only --listen 192.168.20.150 --listen 10.9.0.1" ] && grep -q "newer version" <<<"$out"'
unit 0.0.0.0
out=$(WEB_UNIT=$t/web.service WEB_BUILT=$t/built "$B" web); c=$(calls)
ok 'a network page older than the folder is rebuilt' '[ "$c" = "web.sh " ] && grep -q "newer version" <<<"$out"'
out=$(WEB_UNIT=$t/web.service WEB_BUILT=$t/built "$B")
ok 'the step list says the page can be updated' 'grep -q "Agent in a web page: done, the folder has a newer version" <<<"$out" && grep -q "llm-box web .*updates it" <<<"$out"'
(. "$here/../web.sh"; web_fingerprint "$t/checkout/web") > "$t/built"
out=$(WEB_UNIT=$t/web.service WEB_BUILT=$t/built "$B" web); c=$(calls)
ok 'once built (web.sh fingerprint) it is left alone' '[ -z "$c" ]'
echo 'v3' > "$t/checkout/web/static/app.js"
out=$(WEB_UNIT=$t/web.service WEB_BUILT=$t/built "$B" web); c=$(calls)
ok 'a changed file makes it older again' '[ -n "$c" ]'
rm -r "$t/checkout/web"
mkdir "$t/checkout/app"; echo v1 > "$t/checkout/app/main.rs"
unit local-only 127.0.0.1
app() { out=$(WEB_UNIT=${UNIT:-$t/web.service} APP_BUILT=$t/app-built "$B" app "$@" 2>&1); code=$?; c=$(calls); }
app
ok 'app installs the app and nothing else' '[ "$c" = "web.sh app" ] && grep -q "applications menu" <<<"$out"'
(. "$here/../web.sh"; web_fingerprint "$t/checkout/app") > "$t/app-built"; app
ok 'once installed it is left alone' '[ -z "$c" ] && [ $code = 0 ] && grep -q "applications menu" <<<"$out"'
echo v2 > "$t/checkout/app/main.rs"; app
ok 'an older app is rebuilt' '[ "$c" = "web.sh app" ]'
app remove
ok 'app remove is for web.sh' '[ "$c" = "web.sh app remove" ]'
UNIT=$t/none app
ok 'app without the page says to install it, for this computer only' '[ $code != 0 ] && [ -z "$c" ] && grep -q "llm-box web --local-only" <<<"$out"'
rm -r "$t/checkout/app" "$t/app-built"
out=$(WEB_UNIT=$t/web.service "$B" password); c=$(calls)
ok 'password asks web.sh for it' '[ "$c" = "web.sh password" ]'
out=$("$B" password 2>&1); c=$(calls)
ok 'password without the page says to install it' '[ -z "$c" ] && grep -q "not installed: llm-box web" <<<"$out"'
touch "$t/web.sh.fails"
out=$("$B" web 2>&1); code=$?; c=$(calls)
ok 'a failed install stops there' '[ $code != 0 ] && ! grep -q "ssh -L 9932" <<<"$out"'
rm "$t/web.sh.fails"

out=$("$B" vpn); c=$(calls)
ok 'vpn leaves a VPN in place alone and says how to add a device' '[ -z "$c" ] && grep -q "llm-box vpn add NAME" <<<"$out"'
out=$("$B" vpn --endpoint example.org:51820); c=$(calls)
ok 'vpn passes its options to wireguard.sh' '[ "$c" = "wireguard.sh --endpoint example.org:51820" ]'
rm "$t/wg0"
out=$("$B" vpn); c=$(calls)
ok 'vpn installs it when it is missing' '[ "$c" = "wireguard.sh " ]'

echo secret-key > "$t/key"
out=$("$B" key)
ok 'key prints the key' '[ "$out" = secret-key ]'
rm "$t/key"; out=$("$B" key 2>&1)
ok 'key without the page says to install it' 'grep -q "web page is not installed" <<<"$out"'
out=$("$B" report --speed)
ok 'report runs report.sh from the folder, with its option' '[ "$out" = "report --speed" ]'
# llm-box update: a folder cloned from a stand-in GitHub, whose install.sh and web.sh log their options.
export GIT_CONFIG_GLOBAL=/dev/null GIT_AUTHOR_NAME=t GIT_AUTHOR_EMAIL=t@t GIT_COMMITTER_NAME=t GIT_COMMITTER_EMAIL=t@t
stub runuser 'echo "runuser $2" >> '"$t"'/owner; while [ "$1" != -- ]; do shift; done; shift; "$@"'
git init -q -b main "$t/github"
for s in install.sh web.sh; do printf '#!/bin/bash\necho "%s $*${LLAMA_TAG:+ tag=$LLAMA_TAG}" >> %s/calls\n[ $0 = %s ] || echo "keep=$LLAMA_KEEP_DAYS" > %s/keep\n[ ! -e %s/%s.fails ]\n' "$s" "$t" "$t/clone/web.sh" "$t" "$t" "$s" > "$t/github/$s"; chmod +x "$t/github/$s"; done
mkdir "$t/github/web"; echo v1 > "$t/github/web/page"
publish() { git -C "$t/github" add -A; git -C "$t/github" commit -q -m "$1"; }
publish 'First version'; git clone -q "$t/github" "$t/clone"
fingerprint() { (. "$here/../web.sh"; web_fingerprint "$t/clone/web") > "$t/built"; }
fingerprint
update() { # update CONF_LINE [UNIT]
  printf 'CHECKOUT=%q\nFIRST_MODEL=x\n%s\n' "$t/clone" "$1" > "$t/conf2"
  out=$(LLM_BOX_CONF=$t/conf2 WEB_BUILT=$t/built APP_BUILT=$t/app-built WEB_UNIT=${2:-$t/none} "$B" update ${3:-} 2>&1); code=$?; c=$(calls)
  keep=$(cat "$t/keep" 2>/dev/null); rm -f "$t/keep"
}
echo a > "$t/github/new"; publish 'Second version'
update "INSTALL_ARGS=('--backend' 'cpu' '--no-agent')"
ok 'update takes the new version and installs it with the same options' '[ $code = 0 ] && [ "$c" = "install.sh --backend cpu --no-agent" ] && [ -e "$t/clone/new" ] && grep -q "^  Second version$" <<<"$out"'
ok 'the folder is changed as its owner, not as root' 'grep -qx "runuser $(stat -c %U "$t/clone")" "$t/owner"'
ok 'and leaves a recent llama.cpp' '[ "$keep" = keep=14 ]'
echo b > "$t/github/new"; publish 'Paged version'
LLM_BOX_CONF=$t/conf2 WEB_BUILT=$t/built APP_BUILT=$t/app-built WEB_UNIT=$t/none GIT_PAGER="touch $t/paged" script -qec "$B update" /dev/null > "$t/typed" < /dev/null; calls > /dev/null
ok 'in a terminal the list of changes does not wait in a pager' 'grep -q "Paged version" "$t/typed" && [ ! -e "$t/paged" ]'
update 'INSTALL_ARGS=()' "$t/none" --llama
ok 'update --llama takes the newest llama.cpp' '[ "$c" = "install.sh " ] && [ "$keep" = keep= ]'
update $'INSTALL_ARGS=(--no-agent)\nLLAMA_TAG=b13171' "$t/none" --llama
ok 'but not when the install pinned one: it says how to change that' '[ $code != 0 ] && [ -z "$c" ] && grep -q "keeps llama.cpp at b13171.*install.sh --no-agent$" <<<"$out"'
update 'INSTALL_ARGS=()'
ok 'an install without options is updated without' '[ "$c" = "install.sh " ] && grep -q "is the newest already" <<<"$out"'
update $'INSTALL_ARGS=()\nLLAMA_TAG=b13171'
ok 'a pinned llama.cpp stays pinned' '[ "$c" = "install.sh  tag=b13171" ]'
echo cpu > "$t/llama/current/.backend"; rm -f "$t/bin/pi"
# Also on a machine that has Pi: bash reads this file first, and "command" does not find it.
echo 'command() { [ "$*" != "-v pi" ] || return 1; builtin command "$@"; }' > "$t/no-pi"
export BASH_ENV="$t/no-pi"; update ''; unset BASH_ENV
ok 'options not kept by an older install are read from the machine' '[ "$c" = "install.sh --backend cpu --no-agent" ]'
echo cuda > "$t/llama/current/.backend"; stub pi true
update ''
ok 'also with a card and the agent' '[ "$c" = "install.sh " ]'
unit local-only 127.0.0.1 10.9.0.1; update 'INSTALL_ARGS=()' "$t/web.service"
ok 'a page that did not change is left alone' '[ "$c" = "install.sh " ]'
echo v2 > "$t/github/web/page"; publish 'New page'
update 'INSTALL_ARGS=()' "$t/web.service"
ok 'a local page is updated and stays local, on its addresses' '[ "$c" = "install.sh |web.sh --local-only --listen 10.9.0.1" ]'
unit local-only 127.0.0.1; update 'INSTALL_ARGS=()' "$t/web.service"
ok 'also with no other address' '[ "$c" = "install.sh |web.sh --local-only" ]'
unit 0.0.0.0; update 'INSTALL_ARGS=()' "$t/web.service"
ok 'a page on the network stays there' '[ "$c" = "install.sh |web.sh " ]'
unit 127.0.0.1; update 'INSTALL_ARGS=()' "$t/web.service"
ok 'a page from before, only through SSH, is not opened by an update' '[ "$c" = "install.sh " ] && grep -q "opens it to the local network: llm-box web" <<<"$out"'
mkdir "$t/github/app"; echo v1 > "$t/github/app/main.rs"; publish 'New app'; update 'INSTALL_ARGS=()'
ok 'an app that is not installed is not added by an update' '[ "$c" = "install.sh " ]'
echo old > "$t/app-built"; update 'INSTALL_ARGS=()'
ok 'an installed app is updated' '[ "$c" = "install.sh |web.sh app" ]'
rm "$t/app-built"
touch "$t/install.sh.fails"; unit 0.0.0.0; update 'INSTALL_ARGS=()' "$t/web.service"
ok 'a failed install stops there' '[ $code != 0 ] && [ "$c" = "install.sh " ] && ! grep -q "^Updated" <<<"$out"'
rm "$t/install.sh.fails"
echo mine > "$t/clone/new"; echo theirs > "$t/github/new"; publish 'Third version'; update 'INSTALL_ARGS=()'
ok 'a file changed by hand is kept: nothing is installed' '[ $code != 0 ] && [ -z "$c" ] && [ "$(cat "$t/clone/new")" = mine ] && grep -q "nothing changed" <<<"$out"'
out=$(LLM_BOX_CONF=$t/conf2 "$B" update --backend cpu 2>&1); c=$(calls)
ok 'update takes no other option' '[ -z "$c" ] && grep -q "takes no option but --llama, --dev and --stable" <<<"$out"'
# The dev version: a branch of the stand-in GitHub, with a dev.sh that logs.
git -C "$t/clone" checkout -q -- . ; git -C "$t/clone" fetch -q; rm -f "$t/built"; unit none
update 'INSTALL_ARGS=()' "$t/none" --dev
ok 'without a dev version nothing changes' '[ $code != 0 ] && [ -z "$c" ] && [ "$(git -C "$t/clone" symbolic-ref --short HEAD)" = main ] && grep -q "no dev version" <<<"$out"'
git -C "$t/github" checkout -q -b dev
printf '#!/bin/bash\necho "dev.sh $*" >> %s/calls\n[ ! -e %s/stay ]\n' "$t" "$t" > "$t/github/dev.sh"; chmod +x "$t/github/dev.sh"; publish 'Dev one'
git -C "$t/clone" config remote.origin.fetch +refs/heads/main:refs/remotes/origin/main # as cloned with one branch
update 'INSTALL_ARGS=()'
ok 'a box that never chose dev stays on main' '[ $code = 0 ] && [ ! -e "$t/clone/dev.sh" ] && ! grep -q "dev version" <<<"$out"'
echo mine > "$t/clone/new"; update 'INSTALL_ARGS=()' "$t/none" --dev
ok 'a file changed by hand is kept, and it stays on main' '[ $code != 0 ] && [ -z "$c" ] && [ "$(cat "$t/clone/new")" = mine ]'
git -C "$t/clone" checkout -q -- .; update 'INSTALL_ARGS=(--no-agent)' "$t/none" --dev
ok 'update --dev installs the dev version with the same options, and says so' '[ $code = 0 ] && [ "$c" = "install.sh --no-agent|dev.sh arrive" ] && grep -q "This is the dev version" <<<"$out"'
echo b > "$t/github/two"; publish 'Dev two'; update 'INSTALL_ARGS=()'
ok 'later updates stay on it' '[ $code = 0 ] && [ -e "$t/clone/two" ] && grep -q "This is the dev version" <<<"$out"'
update 'INSTALL_ARGS=()' "$t/none" --dev
ok 'and --dev again is an update' '[ $code = 0 ] && [ "$c" = "install.sh |dev.sh arrive" ]'
touch "$t/stay"; update 'INSTALL_ARGS=()' "$t/none" --stable; rm "$t/stay"
ok 'the dev version can say no to leaving' '[ $code != 0 ] && [ "$c" = "dev.sh leave" ] && [ -e "$t/clone/two" ]'
update 'INSTALL_ARGS=()' "$t/none" --stable
ok 'update --stable goes back to main' '[ $code = 0 ] && [ "$c" = "dev.sh leave|install.sh " ] && [ ! -e "$t/clone/two" ] && ! grep -q "This is the dev" <<<"$out"'
git -C "$t/github" checkout -q main; echo z > "$t/github/later"; publish 'Fourth version'; update 'INSTALL_ARGS=()'
ok 'and later updates follow main again' '[ $code = 0 ] && [ -e "$t/clone/later" ]'
git -C "$t/clone" checkout -q dev; echo own > "$t/clone/own"; git -C "$t/clone" add own; git -C "$t/clone" commit -q -m own; git -C "$t/clone" checkout -q main
update 'INSTALL_ARGS=()' "$t/none" --dev
ok 'commits of one'"'"'s own on that branch are kept' '[ $code != 0 ] && [ -z "$c" ] && git -C "$t/clone" log --format=%s dev | grep -qx own'
ok 'the steps name the command' '"$B" | grep -q "^Update: llm-box update"'

out=$("$B" list 2>&1)
ok 'list shows the models that fit, also without the service' 'grep -q "does not answer" <<<"$out" && grep -q "smollm3-3b " <<<"$out"'
# A stand-in model service: $t/models.json is its list, the questions go to $t/asked.
stub curl 'case "$*" in */health*) ;; */models/unload*) echo "unload $*" >> '"$t"'/asked; sed -i "s/\"loaded\"/\"unloaded\"/" '"$t"'/models.json ;; */models*) cat '"$t"'/models.json ;;
  */chat/completions*) echo "$*" >> '"$t"'/asked; echo "{\"choices\":[{\"message\":{\"content\":\"yes\"}}],\"timings\":{\"predicted_per_second\":9}}" ;; esac'
service() { # service NAME=STATE...
  local a l=''; for a in "$@"; do l+="${l:+,}{\"id\":\"${a%=*}\",\"status\":{\"value\":\"${a#*=}\"}}"; done
  echo "{\"data\":[$l]}" > "$t/models.json"; rm -f "$t/asked"
}
run() { out=$("$B" "$@" 2>&1); code=$?; asked=$(grep -oE '"model": ?"[^"]*"' "$t/asked" 2>/dev/null | cut -d'"' -f4); }
service a=loaded b=unloaded; run ask 'Hello ?'
ok 'ask without a name goes to the loaded model' '[ "$asked" = a ] && grep -q "^yes$" <<<"$out" && ! grep -q Loading <<<"$out"'
service a=loaded b=unloaded; run ask b 'Hello ?'
ok 'ask with another name goes to that one and says it is loaded' '[ "$asked" = b ] && grep -q "^Loading b (loaded now: a)" <<<"$out"'
service a=loaded o/r:Q4=unloaded; run ask o/r 'Hello ?'
ok 'a repository is found without its size' '[ "$asked" = o/r:Q4 ]'
service a=loaded b=loaded c=unloaded; run ask 'Hello ?'
ok 'with two models loaded ask wants a name' '[ $code != 0 ] && [ -z "$asked" ] && grep -q "several models are loaded (a, b): say which one, llm-box ask NAME" <<<"$out"'
run ask b 'Hello ?'
ok 'and with the name it goes there, without loading' '[ "$asked" = b ] && ! grep -q Loading <<<"$out"'
service a=loaded b=loaded; run unload
ok 'with two models loaded unload wants a name' '[ $code != 0 ] && [ ! -e "$t/asked" ] && grep -q "several models are loaded (a, b): say which one, llm-box unload NAME" <<<"$out"'
service a=unloaded b=unloaded; run ask 'Hello ?'
ok 'with nothing loaded and a choice ask wants a name' '[ $code != 0 ] && [ -z "$asked" ] && grep -q "no model is loaded: llm-box ask NAME" <<<"$out"'
service a=unloaded; run ask 'Hello ?'
ok 'with one model on the machine ask loads it' '[ "$asked" = a ] && grep -q "^Loading a, " <<<"$out"'
service a=loaded; run ask a
ok 'a name alone is not taken for a question' '[ $code != 0 ] && [ -z "$asked" ] && grep -q "and the question" <<<"$out"'
service a=loaded; run ask what is this
ok 'a question without quotes is explained' '[ $code != 0 ] && [ -z "$asked" ] && grep -q "in quotes" <<<"$out"'
run ask hello there
ok 'also when it has two words' '[ $code != 0 ] && [ -z "$asked" ] && grep -q "no model .hello. here.*in quotes" <<<"$out"'
service a=unloaded b=loaded; run unload
ok 'unload without a name frees the loaded model' '[ "$asked" = b ] && [ "$out" = "b: unloaded" ]'
run unload
ok 'unload with nothing loaded says so' '[ $code = 0 ] && grep -q "No model is loaded" <<<"$out"'
stub curl 'exit 7'
for w in load rm; do
  out=$("$B" $w 2>&1); code=$?
  ok "$w without a name asks which model" '[ $code != 0 ] && grep -q "^llm-box: which model" <<<"$out"'
done
out=$("$B" nonsense 2>&1); code=$?
ok 'an unknown word fails and names the help' '[ $code = 1 ] && [ "$out" = "llm-box: no command '"'nonsense'"'. Every command: llm-box help" ]'
out=$("$B" help 2>&1)
ok 'the help shows the model, agent and VPN commands' 'grep -q "llm-box get NAME" <<<"$out" && grep -q "llm-box agent " <<<"$out" && grep -q "llm-box vpn add NAME" <<<"$out" && grep -q "llm-box report" <<<"$out"'
ok '--help is the same help' '[ "$("$B" --help)" = "$out" ]'
rm -f "$t/asked"; out=$("$B" get --help 2>&1)
ok 'get --help explains the model names and downloads nothing' 'grep -q "qwen4:SIZE" <<<"$out" && [ ! -e "$t/asked" ]'
out=$(VPN_DIR=$t/novpn "$B" vpn list 2>&1)
ok 'vpn list goes to the device manager' 'grep -q "^llm-box vpn: .*not installed (llm-box vpn)" <<<"$out"'
# What the page's users may do: the file of the box, and the server's own list of names.
export LLM_BOX_PERMISSIONS="$t/etc/llm-box/permissions"
perms() { out=$("$B" permissions "$@" 2>&1); code=$?; }
state() { "$B" permissions 2>/dev/null | awk -v n="$1" '$1 == n { print $2 }'; }
names=$("$B" permissions | awk '$2 == "on" || $2 == "off" { print $1 }' | paste -sd' ' -)
server=$(sed -n '/^permissions! {$/,/^}$/ s/^    [A-Za-z]* "\([a-z]*\)" ".*",$/\1/p' "$here/../web/src/permissions.rs" | paste -sd' ' -)
ok "the command and the server know the same permissions ($names / $server)" '[ -n "$names" ] && [ "$names" = "$server" ]'
perms
ok 'without a file everything is on, and each line says what it means' '[ $code = 0 ] && [ "$(grep -c "^  [a-z]*  *on  *[a-z]" <<<"$out")" = "$(wc -w <<<"$names")" ] && ! grep -q "^  [a-z]*  *off " <<<"$out"'
ok 'the list says how to change one' 'grep -q "llm-box permissions NAME on|off" <<<"$out"'
ok 'looking writes nothing' '[ ! -e "$LLM_BOX_PERMISSIONS" ]'
perms delete off
ok 'one is switched off, in plain words' '[ $code = 0 ] && [ "$out" = "delete is off: the people who use the page cannot delete projects." ]'
ok 'the file says how it is changed, and holds the line' 'grep -q "^# .*sudo llm-box permissions NAME on|off" "$LLM_BOX_PERMISSIONS" && grep -qx "delete = off" "$LLM_BOX_PERMISSIONS"'
ok 'the server can read it, others cannot write it' '[ "$(stat -c %a "$LLM_BOX_PERMISSIONS")" = 644 ]'
ok 'the list shows it off, the others on' '[ "$(state delete)" = off ] && [ "$(state create)" = on ] && [ "$(state terminal)" = on ]'
printf '\n# no shell for the children\nterminal=off\n' >> "$LLM_BOX_PERMISSIONS"
perms delete on; perms terminal on; perms model off
ok 'a line is changed where it stands; comments and other lines stay' \
  '[ "$(grep -v "^# llm-box\|^# a name" "$LLM_BOX_PERMISSIONS" | paste -sd"|")" = "delete = on||# no shell for the children|terminal = on|model = off" ]'
ok 'no other file is left beside it' '[ "$(ls "$t/etc/llm-box")" = permissions ]'
perms internt off
ok 'an unknown name is refused, with the names' '[ $code = 1 ] && grep -q "no permission is called .internt.. The names: internet " <<<"$out" && ! grep -q internt "$LLM_BOX_PERMISSIONS"'
for bad in 'delete' 'delete maybe' 'delete on off'; do
  # shellcheck disable=SC2086  # the words of the command
  perms $bad
  ok "'permissions $bad' is refused" '[ $code = 1 ] && grep -q "say on or off" <<<"$out" && grep -qx "delete = on" "$LLM_BOX_PERMISSIONS"'
done
perms delete admins
ok 'one can be for admins only' '[ $code = 0 ] && [ "$out" = "delete is for admins: only they can delete projects." ] && grep -qx "delete = admins" "$LLM_BOX_PERMISSIONS" && [ "$(state delete)" = admins ]'
perms search admins
ok 'what belongs to the box cannot' '[ $code = 1 ] && grep -q "for everybody or for nobody" <<<"$out" && ! grep -q search "$LLM_BOX_PERMISSIONS"'
printf 'chatcode = admins\nmodel = admins\nmodel = off\n' > "$LLM_BOX_PERMISSIONS"; perms
ok 'written by hand, that is off, and so is one given both ways' '[ $code = 1 ] && [ "$(state chatcode) $(state model)" = "off off" ]'
# A file changed by hand, read as the server reads it.
printf 'internet = no\nrename = on\nrename = off\n' > "$LLM_BOX_PERMISSIONS"; perms
ok 'a value that is neither on nor off turns that name off, and is shown' '[ $code = 1 ] && [ "$(state internet)" = off ] && grep -q "line 1: .internet = no.: neither on nor off: internet is off" <<<"$out"'
ok 'a name given both ways is off' '[ "$(state rename)" = off ] && grep -q "rename is given more than once: it is off" <<<"$out" && [ "$(state delete)" = on ]'
perms internet on; perms rename off
ok 'setting them again repairs the file' '[ "$(paste -sd"|" "$LLM_BOX_PERMISSIONS")" = "internet = on|rename = off" ] && perms'
printf 'internt = off\n' >> "$LLM_BOX_PERMISSIONS"; perms
ok 'a line that names no permission turns everything off, and is shown' '[ $code = 1 ] && ! grep -q "^  [a-z]*  *on " <<<"$out" && grep -q "line 3: .internt = off.: no permission is called .internt.: everything is off" <<<"$out"'
perms create on
ok 'changing another name says it is still there' '[ $code = 1 ] && grep -q "^create is on" <<<"$out" && grep -q "Still not understood" <<<"$out"'
printf 'create = on\nnot a line\n' > "$LLM_BOX_PERMISSIONS"; perms
ok 'so does a line without =' '[ "$(state create)" = off ] && grep -q "line 2: .not a line.: it is not NAME = on or NAME = off" <<<"$out"'
printf 'delete = off\n\xff\xfe\n' > "$LLM_BOX_PERMISSIONS"; perms
ok 'a file that is not text turns everything off' '[ $code = 1 ] && [ "$(state create)" = off ] && grep -q "cannot be read as text" <<<"$out"'
printf '  # spaces and Windows line ends\r\n\r\n  model =  off  \r\ncreate=on\r\n' > "$LLM_BOX_PERMISSIONS"; perms
ok 'spaces and Windows line ends are understood' '[ $code = 0 ] && [ "$(state model)" = off ] && [ "$(state create)" = on ]'
ok 'the help shows the command' '"$B" help | grep -q "llm-box permissions NAME on|off"'
# The local addresses: the firewall is told at once, by root's helper of the page.
printf '#!/bin/bash\necho run >> %s/helper-calls\n[ ! -e %s/helper.fails ]\n' "$t" "$t" > "$t/helper"; chmod +x "$t/helper"
export LLM_BOX_ADDRESSES_HELPER="$t/helper"
rm -f "$LLM_BOX_PERMISSIONS"; perms delete off
ok 'another permission does not concern the firewall' '[ $code = 0 ] && [ ! -e "$t/helper-calls" ]'
perms addresses off
ok 'addresses off empties the firewall set at once' '[ $code = 0 ] && [ "$(cat "$t/helper-calls")" = run ] && grep -q "^addresses is off: the people who use the page cannot change the local addresses" <<<"$out"'
touch "$t/helper.fails"; perms addresses on
ok 'a helper that fails is said, the permission is written all the same' '[ "$(state addresses)" = on ] && grep -q "the firewall lets no local address through" <<<"$out"'
export LLM_BOX_ADDRESSES_HELPER="$t/none"; perms addresses off
ok 'without the page installed there is no helper to run' '[ $code = 0 ] && [ "$(state addresses)" = off ]'
# For how many people the chats are made.
export LLM_BOX_PEOPLE="$t/etc/llm-box/people"
out=$("$B" people)
ok 'without a file the chats are made for 2 people' 'grep -q "made for 2 people" <<<"$out"'
out=$("$B" people 8); code=$?
ok 'people N writes the file the server reads' '[ $code = 0 ] && [ "$(cat "$LLM_BOX_PEOPLE")" = 8 ] && [ "$(stat -c %a "$LLM_BOX_PEOPLE")" = 644 ] && "$B" people | grep -q "for 8 people"'
bad=''; for n in 0 51 08 x -1 ''; do "$B" people "$n" >/dev/null 2>&1 && bad+=" $n"; done; "$B" people 3 4 >/dev/null 2>&1 && bad+=" 3 4"
ok 'a number that makes no sense changes nothing' '[ -z "$bad" ] && [ "$(cat "$LLM_BOX_PEOPLE")" = 8 ]'

# The load test, with a model service that answers at once.
mkdir -p "$t/load"
cat > "$t/load/curl" <<'EOF'
#!/bin/bash
case "$*" in
  *chat/completions*)
    [ ! -e "$LOAD_FAILS" ] || { echo 'curl: (22) no room' >&2; exit 22; }
    printf 'data: {"choices":[{"delta":{"content":"Hello"}}]}\n\ndata: {"choices":[{"delta":{}}],"timings":{"predicted_per_second":21.5}}\n\ndata: [DONE]\n' ;;
  *) echo '{"data":[{"id":"small","status":{"value":"loaded","args":["--parallel","4"]},"meta":{"n_ctx":8192}}]}' ;;
esac
EOF
chmod +x "$t/load/curl"; export LOAD_FAILS="$t/load/fails"
load() { out=$(PATH="$t/load:$PATH" bash "$here/../loadtest.sh" "$@" 2>&1); code=$?; }
load 1 3
ok 'the load test measures each group' '[ $code = 0 ] && grep -q "model: small, context 8192, 4 answered at a time" <<<"$out" && [ "$(grep -c "21.5 tokens/s" <<<"$out")" = 2 ] && grep -q "Up to 3 asking" <<<"$out"'
touch "$LOAD_FAILS"; load 1
ok 'requests that fail are said' '[ $code != 0 ] && grep -q "no answer: curl: (22) no room" <<<"$out"'
load many
ok 'the load test takes numbers only' '[ $code != 0 ] && grep -q "give numbers of people" <<<"$out"'
echo "llm-box tests: $pass passed, $fail failed"
[ $fail = 0 ]
