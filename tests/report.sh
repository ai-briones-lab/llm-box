#!/bin/bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Tests of report.sh with stand-ins for the machine's tools (no root, no card needed).
# LLAMA_BASE_URL=... MODEL_LOADED=name tests/report.sh   also checks --speed against a real router.
set -u
here=$(cd "$(dirname "$0")" && pwd)
t=$(mktemp -d); trap 'rm -rf "$t"' EXIT
mkdir -p "$t/bin" "$t/efi" "$t/llama/current"
stub() { printf '#!/bin/bash\n%s\n' "$2" > "$t/bin/$1"; chmod +x "$t/bin/$1"; }
stub lspci 'echo "01:00.0 VGA compatible controller: NVIDIA Corporation GA102 [GeForce RTX 3080] (rev a1)"'
stub nvidia-smi 'echo "NVIDIA-SMI has failed because it could not communicate with the NVIDIA driver." >&2; exit 9'
stub dkms 'echo "nvidia/550.163.01, 6.12.121-amd64, x86_64: installed"'
stub lsmod 'true'
stub dmesg 'echo "[ 3.1] Lockdown: modprobe: unsigned module loading is restricted; see man kernel_lockdown.7"'
stub ip 'echo "wg0 UNKNOWN 10.9.0.1/24"'
stub wg 'case "$*" in "show wg0 peers") echo SECRETPEERKEYaaaa=; echo SECRETPEERKEYbbbb= ;; "show wg0 latest-handshakes") printf "SECRETPEERKEYaaaa=\t1734500000\nSECRETPEERKEYbbbb=\t0\n" ;; esac'
stub ss 'echo "LISTEN 0 4096 127.0.0.1:9931 0.0.0.0:*"; echo "LISTEN 0 128 0.0.0.0:22 0.0.0.0:*"'
stub systemctl 'case $1 in is-active) echo active ;; is-enabled) echo enabled ;; esac'
printf '#!/bin/bash\ncase $1 in --version) echo "version: 1.2.0-dev (build 13435, commit 0c93da0d7)" ;; --list-devices) printf "Available devices:\\n  CUDA0: NVIDIA GeForce RTX 3080 (10240 MiB, 9800 MiB free)\\n" ;; esac\n' \
  > "$t/llama/current/llama-server"; chmod +x "$t/llama/current/llama-server"; echo cuda > "$t/llama/current/.backend"
export PATH="$t/bin:$PATH" EFIVARS="$t/efi" LLAMA_ROOT="$t/llama" LLM_BOX_INI="$t/none" WEB_UNIT="$t/none"
export WEB_ADDRESSES="$t/none" WEB_FW="$t/none" WEB_ACCOUNT="$t/none" WEB_SEARCH="$t/none"
export LLAMA_BASE_URL=${LLAMA_BASE_URL:-http://127.0.0.1:1}
R="$here/../report.sh"
pass=0; fail=0
ok() { if eval "$2"; then pass=$((pass+1)); else fail=$((fail+1)); echo "FAIL: $1"; fi; }

out=$("$R" 2>&1); code=$?
ok 'it finishes without error even with problems' '[ $code = 0 ]'
ok 'a driver that does not answer is reported' 'grep -q "nvidia-smi fails" <<<"$out"'
ok 'without Secure Boot it says to reboot or use NVIDIA'\''s repository' 'grep -q -- "--nvidia-repo" <<<"$out"'
ok 'the kernel'\''s reason is shown' 'grep -q "Lockdown" <<<"$out"'
ok 'no WireGuard key is printed' '! grep -q SECRET <<<"$out"'
ok 'the devices are counted, and the ones seen' 'grep -q "10.9.0.1/24, 2 device(s), 1 seen" <<<"$out"'
ok 'what listens outside the machine is shown' 'grep -q "listens *0.0.0.0:22$" <<<"$out"'
ok 'the card seen by llama.cpp is shown' 'grep -q "device *CUDA0: NVIDIA GeForce RTX 3080" <<<"$out"'
ok 'the llama.cpp build is shown' 'grep -q "llama *build 13435, cuda version" <<<"$out"'
ok 'it fits on one screen' '[ "$(wc -l <<<"$out")" -le 30 ]'

printf 'version = 1\n[*]\nparallel = 1\nc = 4096\n[qwen4]\nhf-repo = unsloth/Qwen4-35B-A3B-GGUF:UD-IQ4_XS\nc = 65536\ncache-type-k = q8_0\ncache-type-v = q8_0\n[other]\nmodel = /x.gguf\n[small]\nctx-size=8192\n' > "$t/models.ini"
out=$(LLM_BOX_INI="$t/models.ini" "$R" 2>&1)
ok 'the context of each model is shown, and the lighter memory' 'grep -qx "context   qwen4 65536 light, other not set, small 8192" <<<"$out"'
out=$("$R" 2>&1)
ok 'without the web page it says how to install it' 'grep -q "web *llm-box-web not installed (sudo ./web.sh)" <<<"$out"'
touch "$t/web.service"; export WEB_UNIT="$t/web.service"
stub ss 'echo "LISTEN 0 4096 127.0.0.1:9932 0.0.0.0:*"; echo "LISTEN 0 4096 10.9.0.1:9932 0.0.0.0:*"'
out=$("$R" 2>&1)
ok 'the web page, its firewall and its addresses are shown' 'grep -q "web *llm-box-web active, its firewall active, page on 10.9.0.1:9932 127.0.0.1:9932" <<<"$out"'
ok 'a running web page is not a problem' '! grep -q "web page down\|firewall is off" <<<"$out"'
ok 'without the helper'"'"'s word, nothing is said of local addresses' '! grep -q "^local " <<<"$out"'
export WEB_ADDRESSES="$t/addresses-status"
printf 'ok 2\n10.1.2.3:22\n192.168.1.40:631\n' > "$WEB_ADDRESSES"; out=$("$R" 2>&1)
ok 'the local addresses the projects reach are shown' 'grep -q "^local  *the projects reach 2 local address(es): 10.1.2.3:22 192.168.1.40:631$" <<<"$out" && ! grep -q "are refused\|firewall set holds" <<<"$out"'
printf 'table inet llm_box_web {\n\tset allowed_local {\n\t\ttype ipv4_addr . inet_service\n\t\telements = { 10.1.2.3 . 22,\n\t\t\t     192.168.1.40 . 631 }\n\t}\n}\n' > "$t/set"
stub nft "cat $t/set"
out=$("$R" 2>&1)
ok 'as root, a set that holds the same is no problem' '! grep -q "firewall set holds" <<<"$out"'
printf 'ok 1\n10.1.2.3:22\n' > "$WEB_ADDRESSES"; out=$("$R" 2>&1)
ok 'a set that holds something else is a problem' 'grep -q "the firewall set holds 2 local address(es), not 1: sudo systemctl restart llm-box-web-firewall" <<<"$out"'
rm "$t/bin/nft"
printf 'ok 0 (the permission addresses is off)\n' > "$WEB_ADDRESSES"; out=$("$R" 2>&1)
ok 'none allowed, and why' 'grep -q "^local  *the projects reach no local address (the permission addresses is off)$" <<<"$out"'
printf 'refused 192.168.1.5 is an address of this box\n' > "$WEB_ADDRESSES"; out=$("$R" 2>&1)
ok 'what the helper refused is shown, and is a problem' 'grep -q "^local  *the projects reach no local address: refused 192.168.1.5 is an address of this box$" <<<"$out" && grep -q "local addresses given to projects are refused" <<<"$out"'
rm "$WEB_ADDRESSES"
export WEB_ACCOUNT="$t/account" WEB_FW="$t/fw" WEB_SEARCH="$t/search"
printf '[Service]\nExecStart=/usr/local/bin/llm-box-web --listen 0.0.0.0:9932 --projects /srv\n' > "$t/web.service"
stub ss 'case "$*" in *":80"*) echo "LISTEN 0 511 0.0.0.0:80 0.0.0.0:* users:((\"apache2\",pid=812,fd=4))" ;; *) echo "LISTEN 0 4096 0.0.0.0:9932 0.0.0.0:*" ;; esac'
out=$("$R" 2>&1)
ok 'on the network without an account: a problem' 'grep -q "account *none" <<<"$out" && grep -q "nobody can sign in to the web page: llm-box password" <<<"$out"'
ok 'port 80 used by another program is named' 'grep -q "access *local network, port 9932 (port 80 used by apache2, not sent to the page), private addresses only" <<<"$out"'
printf 'team\tpbkdf2-sha256\t200000\tSALTSECRET\tHASHSECRET\n' > "$t/account"
echo '    fib daddr type local tcp dport 80 redirect to :9932' > "$t/fw"
out=$("$R" 2>&1)
ok 'the account name is shown, never its hash' 'grep -q "account *team$" <<<"$out" && ! grep -q "SECRET" <<<"$out" && ! grep -q "nobody can sign in" <<<"$out"'
ok 'port 80 sent to the page is said' 'grep -q "access *local network, port 80 and 9932, private addresses only" <<<"$out"'
ok 'online search is off unless root turned it on' 'grep -q "^search  *online search in the chats: off (sudo llm-box search on)$" <<<"$out"'
printf '# on\nimage = docker.io/searxng/searxng:2026.1.2-abc@sha256:0123\n' > "$t/search"
out=$("$R" 2>&1)
ok 'turned on, it is said with the version of the search engine' 'grep -q "^search  *online search in the chats: on, searxng:2026.1.2-abc" <<<"$out"'
rm "$t/account" "$t/fw" "$t/search"
printf '[Service]\nExecStart=/usr/local/bin/llm-box-web --listen 127.0.0.1:9932\n' > "$t/web.service"
stub systemctl 'case $1 in is-active) case $2 in llm-box-web*) echo failed ;; *) echo active ;; esac ;; is-enabled) echo enabled ;; esac'
stub journalctl 'echo "llm-box-web: cannot bind 10.9.0.1:9932"'
out=$("$R" 2>&1)
ok 'a web page down is listed with its log' 'grep -q "web page down" <<<"$out" && grep -q "log *llm-box-web: cannot bind" <<<"$out"'
ok 'and so is its firewall' 'grep -q "firewall is off" <<<"$out"'
stub systemctl 'case $1 in is-active) echo active ;; is-enabled) echo enabled ;; esac'
stub ss 'echo "LISTEN 0 4096 127.0.0.1:9931 0.0.0.0:*"; echo "LISTEN 0 128 0.0.0.0:22 0.0.0.0:*"'
export WEB_UNIT="$t/none"

printf '\x07\x00\x00\x00\x01' > "$t/efi/SecureBoot-8be4df61-93ca-11d2-aa0d-00e098032b8c"
out=$("$R" 2>&1)
ok 'with Secure Boot on it says to enrol the key' 'grep -q "mokutil --import" <<<"$out"'
rm "$t/efi/"*

stub nvidia-smi 'echo "NVIDIA GeForce RTX 3080, 550.163.01, 812 MiB, 10240 MiB, 41"'
out=$("$R" 2>&1)
ok 'a working driver shows the card'\''s memory' 'grep -q "nvidia *NVIDIA GeForce RTX 3080, 550.163.01, 812 MiB, 10240 MiB" <<<"$out"'
ok 'and no driver problem is listed' '! grep -q -- "--nvidia-repo\|mokutil" <<<"$out"'

if [ -n "${MODEL_LOADED:-}" ]; then
  out=$("$R" --speed 2>&1)
  ok 'the loaded model is named' "grep -q 'models .*$MODEL_LOADED (loaded)' <<<\"\$out\""
  ok '--speed measures it' "grep -q 'speed *$MODEL_LOADED: writes [0-9]* tokens/s' <<<\"\$out\""
  ok '--speed checks the cache between messages' "grep -q 'cache *next message: [0-9]* tokens taken from memory' <<<\"\$out\""
  echo "$out" | grep -E '^(speed|cache) |reads the whole'
elif command -v node >/dev/null; then
  # A stand-in router: one model loaded, fixed timings. With tools, the first request (ending on
  # the tool's output) reads 900 tokens; the next one finds $1 of them in memory. Like the installed
  # service it refuses other sites, unless OPEN is set.
  fake_router() {
    node -e '
      const cached = Number(process.argv[1]);
      const s = require("http").createServer((q, r) => {
        let body = "";
        q.on("data", d => body += d).on("end", () => {
          r.setHeader("Content-Type", "application/json");
          if (q.headers.origin && !process.env.OPEN) { r.statusCode = 403; return r.end("{}"); }
          if (q.url === "/models") return r.end(JSON.stringify({data: [{id: "fake", status: {value: process.argv[2]}}, {id: "other", status: {value: "unloaded"}}]}));
          if (q.url !== "/v1/chat/completions") { r.statusCode = 404; return r.end("{}"); }
          const req = JSON.parse(body), last = req.messages[req.messages.length - 1];
          if (!req.tools) return r.end(JSON.stringify({timings: {predicted_per_second: 41.7, prompt_per_second: 812.2}}));
          if (last.role === "tool") return r.end(JSON.stringify({choices: [{message: {content: "120 files.", reasoning_content: "Count them."}}], timings: {prompt_n: 900, cache_n: 0, prompt_per_second: 512.4}}));
          const answer = req.messages[req.messages.length - 2];
          r.end(JSON.stringify({choices: [{message: {content: "120"}}],
            timings: answer.reasoning_content === "Count them." ? {prompt_n: 920 - cached, cache_n: cached} : {prompt_n: 0, cache_n: -1}}));
        });
      });
      s.listen(0, "127.0.0.1", () => console.log(s.address().port));' "$1" "${2:-loaded}" > "$t/port" &
    fake=$!
    for _ in $(seq 50); do [ -s "$t/port" ] && break; sleep 0.1; done
    out=$(LLAMA_BASE_URL=http://127.0.0.1:$(cat "$t/port") "$R" --speed 2>&1)
    kill $fake; rm -f "$t/port"
  }
  fake_router 899
  ok 'the loaded model is named' 'grep -q "models *fake (loaded), other (unloaded)" <<<"$out"'
  ok '--speed reports the router'\''s timings' 'grep -q "speed *fake: writes 42 tokens/s$" <<<"$out" && grep -q "read *512 tokens/s (on a text of 900 tokens)" <<<"$out"'
  ok 'a loaded model is not listed as a problem' '! grep -q "no model yet" <<<"$out"'
  ok 'the answer goes back with its reasoning, and the cache is reported' 'grep -q "cache *next message: 899 tokens taken from memory, 21 read" <<<"$out"'
  ok 'a cache that holds is not a problem' '! grep -q "reads the whole conversation" <<<"$out"'
  ok 'a service that refuses other websites is not a problem' '! grep -q "any website" <<<"$out"'
  OPEN=1 fake_router 899
  ok 'a service that answers any website is a problem' 'grep -q "any website open in a browser on this machine can use the model" <<<"$out"'
  fake_router 12
  ok 'a cache lost between messages is listed as a problem' 'grep -q "fake reads the whole conversation again at each message (cache lost after 12 of 900 tokens)" <<<"$out"'
  fake_router 899 unloaded
  ok 'nothing loaded and nothing set up is a problem' 'grep -q "no model yet: llm-box get qwen4" <<<"$out"'
  printf '[qwen4]\nhf-repo = x/y:Q4\n' > "$t/ini"
  LLM_BOX_INI=$t/ini fake_router 899 unloaded
  ok 'nothing loaded is fine once a model is set up: it loads at the first question' '! grep -q "no model yet" <<<"$out"'
else
  out=$("$R" --speed 2>&1)
  ok 'without a router --speed says there is nothing to measure' 'grep -q "nothing to measure" <<<"$out"'
fi
echo "report tests: $pass passed, $fail failed"
[ $fail = 0 ]
