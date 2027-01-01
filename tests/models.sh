#!/bin/bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Tests of the versions of the models (bin/model get, get --check) with stand-ins for Hugging Face,
# the router and llama.cpp's download, and of what install.sh and the page's box keep of it.
set -u
here=$(cd "$(dirname "$0")" && pwd)
t=$(mktemp -d) || exit 1; trap 'rm -rf "${t:?}"' EXIT
passed=0 failed=0
check() { if [ "$2" = "$3" ]; then passed=$((passed + 1)); else echo "FAIL $1: expected '$2', got '$3'"; failed=$((failed + 1)); fi; }
repo=$t/hf/hub/models--org--Big-GGUF
mkdir -p "$t/bin" "$t/root/current" "$repo"/{blobs,refs} "$t/hub"
version() { # version NAME SHA1 SHA2: the files of that version in the cache, as llama.cpp keeps them
  local d=$repo/snapshots/$1/Q4_X i=1 s; mkdir -p "$d"
  for s in "$2" "$3"; do echo "$s" > "$repo/blobs/$s"; ln -sf "../../../blobs/$s" "$d/Big-Q4_X-0000$i-of-00002.gguf"; i=$((i + 1)); done
  printf %s "$1" > "$repo/refs/main"
}
published() { # published SHA1 SHA2: what Hugging Face has now
  printf '[{"type":"directory","path":"Q4_X/x","size":0},{"path":"Q4_X/Big-Q4_X-00001-of-00002.gguf","size":25000000000,"lfs":{"oid":"%s"}},{"path":"Q4_X/Big-Q4_X-00002-of-00002.gguf","size":11000000000,"lfs":{"oid":"%s"}}]' "$1" "$2" > "$t/hub/tree"
}
cat > "$t/bin/curl" <<EOF
#!/bin/bash
echo "\$*" >> "$t/calls"
case "\$*" in
  *hub.test/api/models/org/Big-GGUF/tree/main/Q4_X*) [ ! -e "$t/offline" ] || exit 6; cat "$t/hub/tree" ;;
  *hub.test*) exit 22 ;;
  */models/sse*) until [ -e "$t/up" ]; do sleep 0.05; done; printf 'data: {"model":"%s","event":"model_status","data":{"status":"loaded"}}\n' big absent; exec sleep 9 ;;
  */models/unload*) echo unloaded > "$t/state" ;;
  */models/load*) echo loaded > "$t/state"; touch "$t/up" ;;
  */models*) printf '{"data":[{"id":"big","status":{"value":"%s"}},{"id":"file","status":{"value":"unloaded"}},{"id":"absent","status":{"value":"unloaded"}}]}' "\$(cat "$t/state")" ;;
esac
EOF
printf '#!/bin/bash\necho "$*" > %q/download\nexec bash %q/publisher\n' "$t" "$t" > "$t/root/current/llama"
chmod +x "$t/bin/curl" "$t/root/current/llama"
printf '[*]\noffline = true\nno-mmproj = true\n[big]\nhf-repo = org/Big-GGUF:Q4_X\n[file]\nmodel = /x.gguf\n[absent]\nhf-repo = org/Absent-GGUF:Q4_X\n' > "$t/models.ini"
export PATH=$t/bin:$PATH HF_CACHE=$t/hf HF_URL=http://hub.test LLAMA_BASE_URL=http://router.test LLM_BOX_INI=$t/models.ini \
  LLM_BOX_NEWER=$t/newer.json LLAMA_ROOT=$t/root
M=$here/../bin/model
fresh() { rm -f "$t/calls" "$t/up" "$t/download"; }

version v1 aaa ccc; echo loaded > "$t/state"
published aaa ccc; out=$("$M" get --check); check 'the newest version is said to be the newest' 'Every model here is the newest version.' "$out"
check 'and that is written, with when, and what was never downloaded' '{} number ["absent"]' "$(jq -r '"\(.newer) \(.checked | type) \(.absent)"' "$t/newer.json")"
published bbb ccc; fresh; out=$("$M" get --check)
check 'a newer file is told, with what there is to download' 'A newer version of big is available (25 GB): llm-box get big' "$out"
check 'the check downloads nothing' 'no' "$([ -e "$t/download" ] && echo yes || echo no)"
check 'llm-box status tells it too' 1 "$("$M" status 2>/dev/null | grep -c '^A newer version of big')"
check 'and llm-box list' 1 "$("$M" list 2>/dev/null | grep -c '^A newer version of big')"
check 'which also tells what was never downloaded' '1 1' "$("$M" list 2>/dev/null | grep -cE '^  not downloaded +absent$') $("$M" list 2>/dev/null | grep -cE '^  unloaded +file$')"
touch "$t/offline"; out=$("$M" get --check 2>&1); check 'without the Internet it says so' '1 1' "$? $(grep -c 'does not answer: not known' <<<"$out")"
check 'and what was known stays' 25000000000 "$(jq .newer.big "$t/newer.json")"; rm "$t/offline"
printf '[]' > "$t/hub/tree"; "$M" get --check >/dev/null; check 'files that are not published any more are no newer version' '{}' "$(jq -c .newer "$t/newer.json")"
published bbb ccc; "$M" get --check >/dev/null

# load: never a word to Hugging Face, nor a download.
echo unloaded > "$t/state"; fresh; "$M" load big >/dev/null 2>&1
check 'load does not ask Hugging Face' 'loaded 0 no' "$(cat "$t/state") $(grep -c hub.test "$t/calls") $([ -e "$t/download" ] && echo yes || echo no)"

# get: the download that puts the new version there; the model in memory is changed for it.
{ declare -f version; printf 'repo=%q\nversion v2 bbb ccc\n' "$repo"; } > "$t/publisher"
fresh; out=$("$M" get big 2>&1)
check 'get downloads as models.ini says' 'download -hf org/Big-GGUF:Q4_X --no-mmproj' "$(cat "$t/download")"
check 'then the model in memory starts again with the new file' 'unload load' "$(grep -oE 'models/(un)?load' "$t/calls" | sed 's#models/##' | paste -sd' ')"
check 'it says so' 1 "$(grep -c '^big has a newer version now' <<<"$out")"
check 'and nothing newer is announced any more' '{}' "$(jq -c .newer "$t/newer.json")"
fresh; out=$("$M" get big 2>&1)
check 'get once more leaves the model in memory' '0 1' "$(grep -c 'models/unload' "$t/calls") $(grep -c '^big is the newest version' <<<"$out")"
echo 'exit 1' > "$t/publisher"; fresh; out=$("$M" get big 2>&1)
check 'without the Internet get uses the version that is here' '0 1' "$? $(grep -c 'the one that is here stays' <<<"$out")"
{ declare -f version; printf 'repo=%q; mkdir -p "$repo"/{blobs,refs}\nversion v1 ddd eee\n' "$t/hf/hub/models--org--Absent-GGUF"; } > "$t/publisher"
fresh; "$M" get --check >/dev/null; "$M" get absent >/dev/null 2>&1; echo 'exit 1' > "$t/publisher"
check 'once downloaded it is no longer called absent' '[]' "$(jq -c .absent "$t/newer.json")"
rm -r "$t/hf/hub/models--org--Absent-GGUF"
fresh; "$M" get absent >/dev/null 2>&1; check 'a model that was never here is not loaded then' '1 0' "$? $(grep -c 'models/load' "$t/calls")"

# install.sh: a models.ini from before gets the line, once; a choice made by hand stays.
# shellcheck disable=SC2030,SC2031
keeps() ( . "$here/../install.sh"; CONF_DIR=$t/conf; mkdir -p "$CONF_DIR"; cat > "$CONF_DIR/models.ini"; write_presets >/dev/null; write_presets >/dev/null; paste -sd'|' "$CONF_DIR/models.ini" )
check 'a models.ini from before keeps its models at their version' '[*]|parallel = 1|offline = true||[a]|c = 1' "$(printf '[*]\nparallel = 1\n\n[a]\nc = 1\n' | keeps)"
check 'offline = false stays' '[*]|offline = false|[a]' "$(printf '[*]\noffline = false\n[a]\n' | keeps)"

# The reading blocks of Qwen 4: on a card of 15 GB or more, in a new section and in one from before.
export VRAM_GB=16
q='[*]\noffline = true\n[qwen4]\nhf-repo = a/b:UD-Q4_K_XL\nc = 32768\n'
comment='; long questions are read in larger blocks, which is faster (512: as llama.cpp does by itself)'
check 'a Qwen 4 from before reads in larger blocks after an update, once' "[*]|offline = true|[qwen4]|hf-repo = a/b:UD-Q4_K_XL|c = 32768|$comment|ubatch-size = 2048||[a]|c = 1" \
  "$(printf "$q\n[a]\nc = 1\n" | keeps)"
check 'a value written by hand stays' '[*]|offline = true|[qwen4]|hf-repo = a/b:UD-Q4_K_XL|c = 32768|ub = 512' "$(printf "${q}ub = 512\n" | keeps)"
check 'also one for every model' '[*]|ubatch-size = 1024|offline = true|[qwen4]|hf-repo = a/b:Q' "$(printf '[*]\nubatch-size = 1024\noffline = true\n[qwen4]\nhf-repo = a/b:Q\n' | keeps)"
check 'without Qwen 4 nothing changes' '[*]|offline = true|[a]|c = 1' "$(printf '[*]\noffline = true\n[a]\nc = 1\n' | keeps)"
check 'a smaller card keeps the blocks it had' '[*]|offline = true|[qwen4]|hf-repo = a/b:UD-Q4_K_XL|c = 32768' "$(printf "$q" | VRAM_GB=11 keeps)"
section() { (. "$here/../bin/model"; VRAM_GB=$1; qwen4_section UD-Q4_K_XL | grep -c '^ubatch-size = 2048$'); }
check 'a new section has them on a large card only' '1 0 0' "$(section 16) $(section 11) $(section 0)"
unset VRAM_GB
rm -rf "$t/conf"
check 'a new one has it' 1 "$( (. "$here/../install.sh"; CONF_DIR=$t/conf BACKEND=cpu; write_presets; grep -c '^offline = true$' "$CONF_DIR/models.ini") )"

echo "models tests: $passed passed, $failed failed"
[ "$failed" = 0 ]
