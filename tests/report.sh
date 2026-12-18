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
printf '#!/bin/bash\ncase $1 in --version) echo "version: 13435 (abc)" ;; --list-devices) printf "Available devices:\\n  CUDA0: NVIDIA GeForce RTX 3080 (10240 MiB, 9800 MiB free)\\n" ;; esac\n' \
  > "$t/llama/current/llama-server"; chmod +x "$t/llama/current/llama-server"; echo cuda > "$t/llama/current/.backend"
export PATH="$t/bin:$PATH" EFIVARS="$t/efi" LLAMA_ROOT="$t/llama" LLM_BOX_INI="$t/none"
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
ok 'it fits on one screen' '[ "$(wc -l <<<"$out")" -le 30 ]'

printf '\x07\x00\x00\x00\x01' > "$t/efi/SecureBoot-8be4df61-93ca-11d2-aa0d-00e098032b8c"
out=$("$R" 2>&1)
ok 'with Secure Boot on it says to enrol the key' 'grep -q "mokutil --import" <<<"$out"'
rm "$t/efi/"*

printf "[qwen4]\n; llm-box: guessed (card memory unknown)\nhf-repo = x:UD-IQ3_XXS\n" > "$t/models.ini"
out=$(LLM_BOX_INI=$t/models.ini "$R" 2>&1)
ok 'settings chosen on a guess say to run install.sh again' 'grep -q "install.sh once more" <<<"$out"'

stub nvidia-smi 'echo "NVIDIA GeForce RTX 3080, 550.163.01, 812 MiB, 10240 MiB, 41"'
out=$("$R" 2>&1)
ok 'a working driver shows the card'\''s memory' 'grep -q "nvidia *NVIDIA GeForce RTX 3080, 550.163.01, 812 MiB, 10240 MiB" <<<"$out"'
ok 'and no driver problem is listed' '! grep -q -- "--nvidia-repo\|mokutil" <<<"$out"'

if [ -n "${MODEL_LOADED:-}" ]; then
  out=$("$R" --speed 2>&1)
  ok 'the loaded model is named' "grep -q 'models .*$MODEL_LOADED (loaded)' <<<\"\$out\""
  ok '--speed measures it' "grep -q 'speed *$MODEL_LOADED: writes [0-9]* tokens/s, reads [0-9]* tokens/s' <<<\"\$out\""
elif command -v node >/dev/null; then
  # A stand-in router: one model loaded, fixed timings.
  node -e '
    const s = require("http").createServer((q, r) => {
      r.setHeader("Content-Type", "application/json");
      if (q.url === "/models") r.end(JSON.stringify({data: [{id: "fake", status: {value: "loaded"}}, {id: "other", status: {value: "unloaded"}}]}));
      else if (q.url === "/v1/chat/completions") r.end(JSON.stringify({timings: {predicted_per_second: 41.7, prompt_per_second: 812.2}}));
      else { r.statusCode = 404; r.end("{}"); }
    });
    s.listen(0, "127.0.0.1", () => console.log(s.address().port));' > "$t/port" &
  fake=$!
  for _ in $(seq 50); do [ -s "$t/port" ] && break; sleep 0.1; done
  out=$(LLAMA_BASE_URL=http://127.0.0.1:$(cat "$t/port") "$R" --speed 2>&1)
  kill $fake
  ok 'the loaded model is named' 'grep -q "models *fake (loaded), other (unloaded)" <<<"$out"'
  ok '--speed reports the router'\''s timings' 'grep -q "speed *fake: writes 42 tokens/s, reads 812 tokens/s" <<<"$out"'
  ok 'a loaded model is not listed as a problem' '! grep -q "no model loaded" <<<"$out"'
else
  out=$("$R" --speed 2>&1)
  ok 'without a router --speed says there is nothing to measure' 'grep -q "nothing to measure" <<<"$out"'
fi
echo "report tests: $pass passed, $fail failed"
[ $fail = 0 ]
