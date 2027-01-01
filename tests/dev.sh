#!/bin/bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Tests of dev.sh (the way from the dev version to the normal one and back) in a folder of its own.
set -u
here=$(cd "$(dirname "$0")" && pwd)
t=$(mktemp -d) || exit 1; trap 'rm -rf "${t:?}"' EXIT
passed=0 failed=0
check() { if [ "$2" = "$3" ]; then passed=$((passed + 1)); else echo "FAIL $1: expected '$2', got '$3'"; failed=$((failed + 1)); fi; }
mkdir -p "$t"/{state,https,lib}; touch "$t/bin"; chmod +x "$t/bin"
# shellcheck disable=SC2030,SC2031,SC2034,SC2329  # the variables and functions of web.sh and dev.sh, in a subshell
run() ( # run ANSWER WHAT
  . "$here/../dev.sh"; set +e
  STATE=$t/state BIN=$t/bin PERM_FILE=$t/permissions HTTPS_DIR=$t/https LIB=$t/lib COPIES_FILE=$t/copies MODELS_INI=$t/models.ini UNITS=$t/units ASIDE=$t/state/accounts-of-dev VOICE_DIR=$t/voice COMPLETE_DIR=$t/complete
  as_user() { "$@"; }
  asks() { true; }
  systemctl() { :; }
  cmd_https() { echo "https $1" >> "$t/calls"; rm -f "$HTTPS_DIR/on"; }
  "$2" <<<"$1"
)
one=$'ann\tpbkdf2-sha256\t1000\taa\tbb'
ben=$'ben\tpbkdf2-sha256\t1000\tcc\tdd\t01234567\tmember'
cleo=$'cleo\tpbkdf2-sha256\t1000\tee\tff\t89abcdef\tadmin'

printf '%s\n' "$one" "$ben" "$cleo" > "$t/state/account"; cp "$t/state/account" "$t/before"
printf '# words\ndelete = admins\nmail = on\nvoice = admins\nterminal = off\n' > "$t/permissions"
printf "[*]\n; A model changes only when you ask for its newest version: llm-box get NAME\noffline = true\nparallel = 1\n" > "$t/models.ini"; mkdir "$t/units"; touch "$t/units/llm-box-card-speed.service" "$t/lib/card-speed" "$t/units/llm-box-models.timer" "$t/units/llm-box-models.service"
touch "$t/https/on" "$t/lib/mail" "$t/lib/nextcloud" "$t/lib/model"; printf "#!/bin/sh\nrm -r $t/voice\n" > "$t/lib/voice"; chmod +x "$t/lib/voice"; mkdir "$t/voice"
printf "#!/bin/sh\nrm -r $t/complete\n" > "$t/lib/complete"; chmod +x "$t/lib/complete"; mkdir "$t/complete"; touch "$t/lib/complete.el"
out=$(run no leave); code=$?
check 'without a yes nothing changes' "1 $(cat "$t/before")" "$code $(cat "$t/state/account")"
check 'nor the encryption' yes "$([ -e "$t/https/on" ] && [ ! -e "$t/calls" ] && echo yes)"
check 'it names who can no longer sign in, and that the first sees all projects' '1 1' "$(grep -c 'ben, cleo' <<<"$out") $(grep -c 'sees ALL projects' <<<"$out")"
out=$(run yes leave); check 'with a yes it goes on' 0 $?
check 'the account file is one the normal version reads' "$one" "$(cat "$t/state/account")"
check 'and nobody else can read it, nor the others put aside' '600 600' "$(stat -c %a "$t/state/account" "$t/state/accounts-of-dev" | paste -sd' ')"
check 'the encryption goes off' 'https off' "$(cat "$t/calls")"
check 'no permission stays that the normal version does not know' '# words|delete = on|terminal = off' "$(paste -sd'|' "$t/permissions")"
check 'the commands of the dev version go' model "$(ls "$t/lib")"
check 'and voice input with its model' 'no 1' "$([ -e "$t/voice" ] || echo no) $(grep -c 'voice input goes' <<<"$out")"
check 'and the card chooses its clock again' 'no 1' "$([ -e "$t/units/llm-box-card-speed.service" ] || echo no) $(grep -c 'chooses its clock by itself again' <<<"$out")"
check 'and code completion with its model' 'no 1' "$([ -e "$t/complete" ] || echo no) $(grep -c 'code completion goes' <<<"$out")"

check 'the normal version may download a model when it loads it, and has no daily check' '[*]|parallel = 1 0' "$(paste -sd'|' "$t/models.ini") $(ls "$t/units" | wc -l)"

new=$'ann\tpbkdf2-sha256\t1000\t11\t22'; printf '%s\n' "$new" > "$t/state/account" # a new password meanwhile
out=$(run '' arrive); check 'the way in ends well' 0 $?
check 'the others are back, the first as it is now' "$new|$ben|$cleo" "$(paste -sd'|' "$t/state/account")"
check 'nothing is left aside' '' "$(ls "$t/state" | grep aside; ls "$t/state" | grep of-dev)"
run '' arrive; check 'once more changes nothing' "$new|$ben|$cleo" "$(paste -sd'|' "$t/state/account")"

run yes leave >/dev/null; printf '%s\n' $'Ben\tpbkdf2-sha256\t1000\t11\t22' > "$t/state/account"; run '' arrive >/dev/null
check 'a name is not there twice' 'Ben cleo' "$(cut -f1 "$t/state/account" | paste -sd' ')"
printf '%s\n' "$one"$'\t-\tmember' "$cleo" > "$t/state/account"; run yes leave >/dev/null
check 'a first account that was no admin is written plainly' "$one" "$(cat "$t/state/account")"
rm "$t/state/account" "$t/state/accounts-of-dev"; run yes leave >/dev/null; check 'a box without an account leaves too' 0 $?
printf '9941\n' > "$t/copies"; printf '#!/bin/sh\necho "copies $1" >> "%s/calls"\n' "$t" > "$t/lib/copies"; chmod +x "$t/lib/copies"; : > "$t/calls"
run yes leave >/dev/null; check 'copies on NVIDIA cards stay' '' "$(cat "$t/calls")"
printf '# Vulkan cards: Vulkan0 Vulkan1\n9941\n' > "$t/copies"; rm "$t/bin"
run yes leave >/dev/null; check 'copies on other cards go off, also without the page' 'copies off' "$(cat "$t/calls")"
echo "dev tests: $passed passed, $failed failed"
[ $failed = 0 ]
