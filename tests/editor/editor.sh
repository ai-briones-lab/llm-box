#!/bin/bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Code completion as somebody has it: a real Emacs in a terminal, with the lines of "llm-box complete emacs"
# and the package they install, typed into by tmux; the real model, with the options of the service.
# Needs Podman, the Internet (the package) and:
#   LLAMA_BIN=/path/to/llama COMPLETE_MODEL=/path/to/qwen2.5-coder-0.5b-q8_0.gguf tests/editor/editor.sh
set -u
here=$(cd "$(dirname "$0")" && pwd)
: "${LLAMA_BIN:?}" "${COMPLETE_MODEL:?}"
t=$(mktemp -d) || exit 1
image=llm-box-emacs name=llm-box-editor-$$ server=
finish() { podman rm -f "$name" >/dev/null 2>&1; [ -z "$server" ] || kill "$server"; [ -n "${KEEP:-}" ] && echo "kept: $t" || podman unshare rm -rf "${t:?}"; }
trap finish EXIT
passed=0 failed=0
check() { if [ "$2" = "$3" ]; then passed=$((passed + 1)); else echo "FAIL $1: expected '$2', got '$3'"; failed=$((failed + 1)); fi; }

# The service as "llm-box complete on" writes it, without systemd.
mkdir "$t/units" "$t/home"; printf '[Service]\nExecStart=%s serve\n' "$LLAMA_BIN" > "$t/units/llama.service"
line=$(UNITS=$t/units CONF_DIR=$t; export UNITS CONF_DIR; . "$here/../../bin/complete"; write_unit; sed -n 's/^ExecStart=//p' "$UNIT")
line=${line/\/opt\/llm-box-complete\/model.gguf/$COMPLETE_MODEL}
# shellcheck disable=SC2086  # a command line, as systemd splits it
LD_LIBRARY_PATH=$(dirname "$LLAMA_BIN") $line > "$t/server.log" 2>&1 & server=$!
for _ in $(seq 60); do curl -sf http://127.0.0.1:9934/health >/dev/null && break; sleep 0.5; done
kill -0 "$server" 2>/dev/null || { tail -5 "$t/server.log"; server=; exit 1; }

podman image exists $image || podman build -q -t $image "$here" >/dev/null || exit 1
mkdir -p "$t/home/.emacs.d"; bash "$here/../../bin/complete" emacs > "$t/home/.emacs.d/init.el"
cat > "$t/home/temperature.py" <<'P'
def celsius_to_fahrenheit(c):
    return c * 9 / 5 + 32


def fahrenheit_to_celsius(f):

P
cp "$t/home/temperature.py" "$t/before"; cp "$here/../../bin/mail" "$t/home/long.py"; echo 'Dear all,' > "$t/home/letter.txt"
podman run -d --name "$name" --network host -v "$t/home:/root" -w /root $image sleep infinity >/dev/null || exit 1
podman exec "$name" tmux new-session -d -s e -x 100 -y 30 'emacs -nw temperature.py; sleep 60'
keys() { podman exec "$name" tmux send-keys -t e "$@"; }
screen() { podman exec "$name" tmux capture-pane -p -t e; }
until_seen() { for _ in $(seq "${2:-20}"); do screen | grep -qE "$1" && return 0; sleep 0.5; done; return 1; }
# The second function, where the typing happens; the first one has the same words.
second() { screen | sed -n '/^def fahrenheit/,/^-UU/p'; }
suggested() { for _ in $(seq 40); do second | grep -qE "return .*$1" && return 0; sleep 0.25; done; return 1; }
requests() { grep -c 'POST /v1/completions' "$t/server.log"; }

until_seen 'def celsius' 100 || { echo 'FAIL Emacs did not open'; screen; exit 1; }
until_seen 'Python' 40
# To the empty line under the second function, and a few letters.
keys M-'>' ; keys Up; keys -l '    return'
suggested '[0-9]'; second > "$t/shown"
check 'a suggestion shows behind the cursor while one types' 1 "$(grep -cE 'return .*[0-9]' "$t/shown")"
keys C-g; sleep 1; keys C-x C-s; sleep 1
check 'C-g drops it: only what was typed is in the file' 1 "$(grep -cx '    return' "$t/home/temperature.py")"
keys -l ' (f'; suggested '[0-9]'; second >> "$t/shown"; keys Tab; sleep 1; keys C-x C-s; sleep 1
check 'TAB puts it into the file' 1 "$(sed -n '6,$p' "$t/home/temperature.py" | grep -cE '^    return \(f.*[0-9]')"
check 'the rest of the file is as it was' "$(head -5 "$t/before")" "$(head -5 "$t/home/temperature.py")"
n=$(requests); keys C-x C-f; keys C-a C-k; keys -l /root/letter.txt; keys Enter; sleep 1; keys End; keys -l ' I write'; sleep 3
check 'text that is not code is not sent' "$n" "$(requests)"
# In a long file the text for the model begins at the same line while one types, so that it is read once only.
cat > "$t/home/window.el" <<'L'
(load "~/.emacs.d/init.el") (find-file "~/long.py") (goto-char (point-min)) (forward-line 309)
(let* ((before (lambda () (car (split-string (llm-box-code-around-cursor nil) "<|fim_suffix|>")))) (first (funcall before)))
  (insert "for x in") (princ (format "%s %s\n" (string-prefix-p (concat first "for x in") (funcall before)) (length (split-string first "\n")))))
L
check 'in a long file only what is new is read' 't 31' "$(podman exec "$name" emacs --batch -l /root/window.el 2>/dev/null | tail -1)"
[ $failed = 0 ] || { cat "$t/shown"; podman exec "$name" tmux send-keys -t e C-x b '*minuet*' Enter; sleep 1; screen; tail -5 "$t/server.log"; }
sed -n '6p' "$t/home/temperature.py"
echo "editor tests: $passed passed, $failed failed"
[ $failed = 0 ]
