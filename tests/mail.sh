#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# tests/mail_test.py; with Podman also against a real mail server (tests/mailbox: Dovecot with
# made-up mails). With MAIL_TEST_BUILD=1 its image is built when it is missing.
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd)
image=localhost/llm-box-fake-mailbox name=llm-box-mail-test-$$ port=$((20000 + $$ % 20000)) box=''
if command -v podman >/dev/null; then
  podman image exists $image 2>/dev/null || { [ -n "${MAIL_TEST_BUILD:-}" ] && podman build -q -t $image "$here/mailbox" >/dev/null; }
  if podman image exists $image 2>/dev/null &&
    podman run -d --rm --name "$name" --tmpfs /mail:mode=1777 -p "127.0.0.1:$port:143" $image >/dev/null 2>&1; then
    trap 'podman rm -f -t 1 "$name" >/dev/null 2>&1' EXIT
    for _ in $(seq 20); do python3 "$here/mailbox/mails.py" 127.0.0.1 "$port" >/dev/null 2>&1 && { box=127.0.0.1:$port; break; }; sleep 0.5; done
  fi
fi
out=$(MAILBOX=$box PYTHONDONTWRITEBYTECODE=1 python3 -W ignore "$here/mail_test.py" 2>&1) || { printf '%s\nmail tests: failed\n' "$out"; exit 1; }
echo "mail tests: ok${box:+, with a mail server}"
