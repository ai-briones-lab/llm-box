#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# What every change passes before it is pushed: all the tests side by side, one line each.
#   tests/check.sh            every part but the page (about a minute once the server was built)
#   tests/check.sh page       the page in a real browser (tests/page/page.sh)
#   tests/check.sh all        both
#   tests/check.sh web mail   only these parts
# A part that could not run, or left some of its checks out, has not passed: it counts as failed.
# ALLOW_NOT_RUN='mail ocr' lets parts through that this machine cannot run, and the last line says so.
# LLM_BOX_TEST_IMAGE: the agent's image, for the office and ocr parts and the page.
set -uo pipefail
cd "$(dirname "$0")/.." || exit 1

scripts='card-speed complete copies dev llm-box mail models ocr office report rust uninstall vpn web-addresses web-certificate web'
declare -A run=([own]='TEST_OWN_ONLY=1 bash tests/test.sh'
  [transcribe]='python3 tests/transcribe_test.py' [voice]='python3 tests/voice_test.py' [nextcloud]='python3 -W ignore tests/nextcloud_test.py'
  [shellcheck]='grep -lE "^#!.*(bash|/sh)$" *.sh bin/* web/src/*.sh tests/*.sh tests/*/*.sh | xargs -P 4 -n 4 shellcheck -S error'
  [server]='cd web && cargo clippy -q --locked --all-targets -- -D warnings && cargo test -q --locked'
  [page]='bash tests/page/page.sh')
for s in $scripts; do run[$s]="bash tests/$s.sh"; done
[ -e dev.sh ] || unset 'run[dev]'

# A test file that nobody added here would never run.
for f in tests/*.sh tests/*_test.py; do
  n=$(basename "$f"); n=${n%.sh}; n=${n%_test.py}
  case $n in check | test) continue ;; esac
  [ -n "${run[$n]:-}" ] || { echo "FAIL $f is not a part of tests/check.sh: add it there"; exit 1; }
done

case ${1:-} in
  '') parts=$(printf '%s\n' "${!run[@]}" | grep -vx page | sort) ;;
  all) parts=$(printf '%s\n' "${!run[@]}" | sort) ;;
  *) parts=$(printf '%s\n' "$@") ;;
esac
for p in $parts; do [ -n "${run[$p]:-}" ] || { echo "no part '$p'. Parts: $(printf '%s\n' "${!run[@]}" | sort | paste -sd' ')"; exit 1; }; done

logs=$(mktemp -d "${TMPDIR:-/tmp}/llm-box-check.XXXX")
start=$SECONDS
one() { # one PART: runs it and says how it ended; its output stays in $logs/PART
  local from=$SECONDS state=ok why=''
  bash -c "${run[$1]}" > "$logs/$1" 2>&1 < /dev/null || state=FAIL
  if [ $state = ok ]; then
    # "not run (...)" and "skip ..." are what the tests say, "skipped=" is Python's.
    why=$(grep -hE '^skip |tests: not run|^OK \(.*skipped=' "$logs/$1" | head -1)
    [ "$1" != mail ] || grep -q 'with a mail server' "$logs/mail" || why='no mail server here: MAIL_TEST_BUILD=1 builds one (Podman)'
    [ -z "$why" ] || { state='NOT RUN'; case " ${ALLOW_NOT_RUN:-} " in *" $1 "*) state='left out' ;; esac; }
  fi
  echo "$state" > "$logs/$1.state"
  printf '%-8s %-16s %3ds  %s\n' "$state" "$1" $((SECONDS - from)) "$why"
}
for p in $parts; do one "$p" & done
wait

bad=0 out=''
for p in $parts; do
  case $(cat "$logs/$p.state" 2>/dev/null) in
    ok) ;;
    'left out') out+=" $p" ;;
    'NOT RUN') bad=$((bad + 1)) ;;
    *) bad=$((bad + 1)); echo; echo "== $p"; { grep -E '^ *(FAIL|not ok)|^error|panicked|Error|FAILED' "$logs/$p" || tail -25 "$logs/$p"; } | head -40 ;;
  esac
done
echo
if [ $bad = 0 ]; then echo "check: ok in $((SECONDS - start)) s${out:+, WITHOUT:$out}"; rm -rf "${logs:?}"; exit 0; fi
echo "check: $bad of $(wc -w <<<"$parts") parts did not pass in $((SECONDS - start)) s${out:+, and without:$out}. Everything they said: $logs"
exit 1
