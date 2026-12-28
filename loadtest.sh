#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# How the loaded model holds up when several people use it at the same moment.
#   llm-box load-test             with 1, 3, 5, then 10 people; a few minutes on a graphics card
#   llm-box load-test 2 8         with these numbers
# Each person sends a page and a half of text (their own) with a question, waits for the answer,
# then asks something more. All start together, which is the worst moment: people who read, type
# and think in between make far fewer requests than this. Run it when nobody works on the box:
# they would wait too. It asks the model service directly; nothing is kept.
set -uo pipefail
# Bash writes the time with the comma of the system's language, which awk does not read.
unset LC_ALL; export LC_NUMERIC=C

URL=${LLAMA_BASE_URL:-http://127.0.0.1:9931}
WORDS=${LOADTEST_WORDS:-900}      # of text in the first message, about 1200 tokens
ANSWER=${LOADTEST_ANSWER:-120}    # tokens of each answer
LONGEST=${LOADTEST_LONGEST:-900}  # seconds one request may take
GOOD=10                           # seconds until the first word that still feel like an answer

fail() { printf 'llm-box load-test: %s\n' "$*" >&2; exit 1; }
api() { curl -fsS --max-time 15 "$@" 2>/dev/null; }

# words SEED -> WORDS words nobody else sends: nothing of it is in the model's memory yet.
words() {
  awk -v seed="$1" -v n="$WORDS" 'BEGIN {
    srand(seed)
    m = split("the office sends a letter about new prices for every customer who asked last month whether delivery on Friday was still possible and our team answered with two dates one offer some terms", w, " ")
    for (i = 1; i <= n; i++) printf "%s%s", w[int(rand() * m) + 1], (i % 14 == 0 ? ".\n" : " ") }'
}

# ask MESSAGES_FILE OUT -> one streamed request. OUT gets: seconds to the first word, seconds in
# all, tokens written a second; the answer goes to OUT.text. Nothing in OUT when it failed.
ask() {
  local line first='' start=$EPOCHREALTIME end
  jq -c --arg m "$MODEL" --argjson n "$ANSWER" \
    '{model: $m, messages: ., max_tokens: $n, ignore_eos: true, stream: true, chat_template_kwargs: {enable_thinking: false}}' "$1" > "$2.body"
  : > "$2.stream"
  while IFS= read -r line; do
    if [ -z "$first" ] && [[ $line =~ \"(content|reasoning_content)\":\"[^\"] ]]; then first=$EPOCHREALTIME; fi
    printf '%s\n' "$line" >> "$2.stream"
  done < <(curl -fsSN --max-time "$LONGEST" -H 'Content-Type: application/json' -d @"$2.body" "$URL/v1/chat/completions" 2>"$2.error")
  end=$EPOCHREALTIME
  [ -n "$first" ] || return 1
  sed -n 's/^data: \({.*\)/\1/p' "$2.stream" | jq -rj '.choices[0].delta.content // empty' > "$2.text" 2>/dev/null
  LC_ALL=C awk -v s="$start" -v f="$first" -v e="$end" -v r="$(sed -n 's/^data: \({.*\)/\1/p' "$2.stream" | jq -r '.timings.predicted_per_second // empty' 2>/dev/null | tail -1)" \
    'BEGIN { printf "%.2f %.2f %.1f\n", f - s, e - s, r }' > "$2"
}

# person ROUND NUMBER: two messages of one conversation.
person() {
  local at=$DIR/$1-$2
  jq -n --arg t "$(words "$((RUN + $1 * 1000 + $2))")" '[
    {role: "system", content: "You are a helpful assistant. Answer clearly and to the point."},
    {role: "user", content: ($t + "\n\nSummarise this text.")}]' > "$at.first"
  ask "$at.first" "$at.a" || return
  jq --rawfile said "$at.a.text" '. + [{role: "assistant", content: $said}, {role: "user", content: "Write a short, friendly reply to it."}]' "$at.first" > "$at.next"
  ask "$at.next" "$at.b"
}

# column N FILE... -> "MIDDLE SLOWEST" of that column.
column() {
  local n=$1; shift
  cat "$@" 2>/dev/null | cut -d' ' -f"$n" | LC_ALL=C sort -n | awk '{ v[NR] = $1 } END { if (NR) print v[int((NR + 1) / 2)], v[NR] }'
}
secs() { LC_ALL=C awk -v s="$1" 'BEGIN { if (s < 10) printf "%.1f s", s; else printf "%.0f s", s }'; }

round() { # round PEOPLE -> its line; sets SLOWEST (of the first words), and LOST when requests failed
  local people=$1 i start=$SECONDS a b w lost
  for i in $(seq "$people"); do person "$people" "$i" & done
  wait
  lost=$((people * 2 - $(cat "$DIR/$people"-*.a "$DIR/$people"-*.b 2>/dev/null | wc -l)))
  a=$(column 1 "$DIR/$people"-*.a); b=$(column 1 "$DIR/$people"-*.b); w=$(column 3 "$DIR/$people"-*.a "$DIR/$people"-*.b)
  SLOWEST=''
  if [ -z "$a" ] || [ -z "$b" ]; then printf '%6s   no answer: %s\n' "$people" "$(cat "$DIR/$people"-*.error 2>/dev/null | head -1)"; LOST=1; return; fi
  SLOWEST=$(LC_ALL=C awk -v a="${a#* }" -v b="${b#* }" 'BEGIN { print (a > b ? a : b) }')
  printf '%6s   %7s /%7s   %7s /%7s   %5s tokens/s   %6s\n' "$people" "$(secs "${a% *}")" "$(secs "${a#* }")" \
    "$(secs "${b% *}")" "$(secs "${b#* }")" "${w% *}" "$(secs $((SECONDS - start)))"
  [ "$lost" = 0 ] || { printf '         %s of %s requests failed: %s\n' "$lost" $((people * 2)) "$(cat "$DIR/$people"-*.error 2>/dev/null | head -1)"; LOST=1; }
}

main() {
  local people=() n good='' slots context
  case ${1:-} in -h|--help) sed -n '4,11p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;; esac
  for n in "$@"; do
    [[ $n =~ ^[1-9][0-9]?$ ]] || fail "give numbers of people from 1 to 99, such as: llm-box load-test 1 3 5 10"
    people+=("$n")
  done
  [ ${#people[@]} -gt 0 ] || people=(1 3 5 10)
  command -v jq >/dev/null || fail 'jq is missing (install.sh installs it)'
  local models; models=$(api "$URL/models") || fail "the model service does not answer on $URL (llm-box status)"
  MODEL=$(jq -r '[.data[] | select(.status.value == "loaded") | .id][0] // empty' <<<"$models")
  [ -n "$MODEL" ] || fail 'no model is loaded: llm-box load NAME (llm-box list shows the names)'
  # What the service was started with: the numbers mean something only beside it.
  slots=$(jq -r --arg m "$MODEL" '.data[] | select(.id == $m) | .status.args // [] | (index("--parallel") // index("-np")) as $i | if $i then .[$i + 1] else empty end' <<<"$models")
  context=$(jq -r --arg m "$MODEL" '.data[] | select(.id == $m) | .meta.n_ctx // empty' <<<"$models")
  DIR=$(mktemp -d) || exit 1
  trap 'rm -rf "${DIR:?}"' EXIT
  trap 'kill $(jobs -p) 2>/dev/null; exit 130' INT TERM
  RUN=$((RANDOM * 100000)); LOST=''

  echo "llm-box load-test, $(date '+%F %H:%M')"
  echo "model: $MODEL${context:+, context $context}${slots:+, $slots answered at a time}"
  nvidia-smi --query-gpu=name,memory.used,memory.total --format=csv,noheader 2>/dev/null | sed 's/^/card:  /'
  echo
  echo 'People   first word of an answer    the same, next message   writing, each    all done'
  echo '         middle  / slowest          middle  / slowest'
  for n in "${people[@]}"; do
    round "$n"
    [ -z "$SLOWEST" ] || ! LC_ALL=C awk -v s="$SLOWEST" -v g=$GOOD 'BEGIN { exit !(s <= g) }' || { [ -n "$good" ] && [ "$good" -gt "$n" ]; } || good=$n
    if [ -n "$SLOWEST" ] && LC_ALL=C awk -v s="$SLOWEST" 'BEGIN { exit !(s > 180) }'; then
      echo '         somebody waited more than 3 minutes: larger groups are left out'; break
    fi
  done
  echo
  if [ -n "$good" ]; then echo "Up to $good asking at the same moment, everybody saw the first word within $GOOD seconds."
  else echo "Even the smallest group waited more than $GOOD seconds for a first word."; fi
  echo 'They all asked at once here. In an office, few people do: count how many really work at the same time.'
  [ -z "$LOST" ]
}

if [ "${BASH_SOURCE[0]}" = "$0" ]; then main "$@"; fi
