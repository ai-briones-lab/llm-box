#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Only in the dev version: what the way back to the normal version needs, and the way in again.
# "llm-box update" runs it.
#   dev.sh leave    before llm-box update --stable: says what changes, asks, and prepares it
#   dev.sh arrive   after an update to, or of, the dev version: takes back what "leave" put aside
# The normal version knows one account and no encryption. A list of several accounts it cannot
# read, and a permission it does not know turns every permission off: "leave" takes care of both.
set -euo pipefail
. "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/web.sh"

ASIDE=$STATE/accounts-of-dev  # the accounts but the first, while the normal version is installed
NEW_PERMISSIONS='mail|voice|complete'  # what only the dev version knows

VOICE_DIR=${LLM_BOX_VOICE_DIR:-/opt/llm-box-voice}
COMPLETE_DIR=${LLM_BOX_COMPLETE_DIR:-/opt/llm-box-complete}

# write_as_page FILE: stdin into a file of the page's user that nobody else can read.
write_as_page() { as_user bash -c 'umask 077; cat > "$1.new" && mv "$1.new" "$1"' _ "$1"; }

# first_account, other_accounts: lines of the account file. The first has no id, or "-".
first_account() { awk -F'\t' -v OFS='\t' 'NF == 5 || $6 == "-" { print $1, $2, $3, $4, $5; exit }' "$STATE/account" 2>/dev/null; }
other_accounts() { awk -F'\t' 'NF == 7 && $6 != "-"' "$STATE/account" 2>/dev/null; }

asks() { [ -t 0 ]; }

# The normal version makes copies of the model with NVIDIA cards only.
other_copies() { grep -q '^# Vulkan cards: ' "$COPIES_FILE" 2>/dev/null; }

# The normal version downloads a model when it loads it, which "offline" would prevent; it does not
# look for newer versions either.
model_check_off() {
  [ ! -e "$MODELS_INI" ] || sed -i '/^; A model changes only when you ask for its newest version: /d; /^offline = true$/d' "$MODELS_INI"
  [ -e "$UNITS/llm-box-models.timer" ] || return 0
  systemctl disable --now llm-box-models.timer || true
  rm -f "$UNITS/llm-box-models.timer" "$UNITS/llm-box-models.service"
}

completion_off() { [ ! -x "$LIB/complete" ] || "$LIB/complete" off >/dev/null || true; rm -f "$LIB/complete" "$LIB/complete.el"; }

# The normal version has no command to turn it off. That it was turned off is remembered.
card_speed_off() {
  if [ -e "$UNITS/llm-box-card-speed.service" ]; then
    systemctl disable --now llm-box-card-speed.service || true
    rm -f "$UNITS/llm-box-card-speed.service"
  fi
  rm -f "$LIB/card-speed"
}

leave() {
  [ -x "$BIN" ] || other_copies || { model_check_off; completion_off; card_speed_off; return 0; }
  local others n answer='' line
  others=$(other_accounts); n=$(grep -c . <<<"$others" || true)
  echo 'Back to the normal version. Projects, chats, models and settings stay on the box. What changes:'
  if [ "$n" -gt 0 ]; then
    echo "  - only the first account ($(first_account | cut -f1)) can sign in, and it sees ALL projects, also those the"
    echo "    others kept to themselves. The other accounts ($(cut -f1 <<<"$others" | paste -sd, - | sed 's/,/, /g')) and their chats are put"
    echo '    aside: a later llm-box update --dev brings them back. A project whose options you change'
    echo '    in between belongs to the first account then.'
  fi
  ! https_is_on || echo '  - the encrypted connection goes off: the page is at its http address again'
  [ ! -d "$STATE/mail" ] || echo '  - mail is gone from the page; the connected mailboxes come back with the dev version'
  ! other_copies || echo '  - the copies of the model go off: one card answers. In the dev version again: llm-box copies on'
  [ ! -e "$VOICE_DIR" ] || echo '  - voice input goes, with its model; in the dev version again: llm-box voice on'
  [ ! -e "$COMPLETE_DIR" ] || echo '  - code completion goes, with its model; in the dev version again: llm-box complete on'
  [ ! -e "$UNITS/llm-box-card-speed.service" ] || echo '  - the graphics card chooses its clock by itself again: slower answers'
  echo '  - the commands of the dev version go (user, https, mail, nextcloud, voice, complete, card-speed); what they saved stays'
  asks || { echo 'Run it in a terminal: it asks before it goes on.' >&2; return 1; }
  read -rp 'Go on? Type yes: ' answer
  [ "$answer" = yes ] || return 1
  ! https_is_on || cmd_https off
  ! other_copies || "$LIB/copies" off
  model_check_off
  if [ "$n" -gt 0 ] || awk -F'\t' 'NF == 7 { f = 1 } END { exit !f }' "$STATE/account" 2>/dev/null; then
    line=$(first_account)
    [ -n "$line" ] || { echo 'The first account was not found: nothing is changed. Set it with: sudo llm-box password' >&2; return 1; }
    [ "$n" = 0 ] || printf '%s\n' "$others" | write_as_page "$ASIDE"
    printf '%s\n' "$line" | write_as_page "$STATE/account"
  fi
  if [ -e "$PERM_FILE" ]; then
    # The one account left looks after the box: what was for admins is for it.
    sed -i -E "/^[[:blank:]]*($NEW_PERMISSIONS)[[:blank:]]*=/d; s/=[[:blank:]]*admins[[:blank:]]*\$/= on/" "$PERM_FILE"
  fi
  [ ! -x "$LIB/voice" ] || "$LIB/voice" off >/dev/null || true
  completion_off
  card_speed_off
  rm -f "$LIB/mail" "$LIB/nextcloud" "$LIB/voice"
}

arrive() {
  [ -x "$BIN" ] && [ -e "$ASIDE" ] || return 0
  { cat "$STATE/account"
    awk -F'\t' 'NR == FNR { seen[tolower($1)] = seen[$6] = 1; next } !(tolower($1) in seen) && !($6 in seen)' "$STATE/account" "$ASIDE"
  } | write_as_page "$STATE/account"
  rm -f "$ASIDE"
  echo "The accounts of the dev version are back: llm-box user. Encryption is $(https_is_on && echo on || echo 'off until you turn it on: llm-box https on')."
}

LIB=${LIB_DIR:-/usr/local/lib/llm-box}
COPIES_FILE=${CONF_DIR:-/etc/llm-box}/copies
MODELS_INI=${CONF_DIR:-/etc/llm-box}/models.ini
UNITS=/etc/systemd/system
if [ "${BASH_SOURCE[0]}" = "$0" ]; then
  [ "$(id -u)" = 0 ] || { echo 'run as root: llm-box update runs this' >&2; exit 1; }
  case ${1:-} in leave) leave ;; arrive) arrive ;; *) echo 'dev.sh leave or dev.sh arrive' >&2; exit 1 ;; esac
fi
