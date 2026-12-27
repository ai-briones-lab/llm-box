#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# tests/office_test.py in the agent's image, or where its programs are installed on this machine.
# Ends with "office tests: ok", or "office tests: not run (...)" where neither is there.
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd)
need='import docx, openpyxl, uno'
image=${LLM_BOX_TEST_IMAGE:-localhost/llm-box-agent}
# Each test for itself, with a LibreOffice of its own.
all='out=$(mktemp -d)
for t in $(sed -n "s/^    def \(test_[a-z_]*\).*/\1/p" "$1/tests/office_test.py"); do
  { LLM_BOX_OFFICE_PROFILE=$out/$t.profile python3 "$1/tests/office_test.py" "$1/web/office.py" "Office.$t" > "$out/$t" 2>&1 || cat "$out/$t"; } &
done
wait
rm -rf "${out:?}"'
if python3 -c "$need" 2>/dev/null && command -v soffice >/dev/null; then
  out=$(bash -c "$all" tests "$here/..")
elif command -v podman >/dev/null && podman run --rm --network none "$image" python3 -c "$need" >/dev/null 2>&1; then
  out=$(podman run --rm --network none -v "$here/..:/src:ro" -e PYTHONDONTWRITEBYTECODE=1 -e HOME=/tmp "$image" bash -c "$all" tests /src 2>&1) || out+=' the container failed'
else
  echo "office tests: not run (no image $image with LibreOffice here)"; exit 0
fi
[ -z "$out" ] || { printf '%s\noffice tests: failed\n' "$out"; exit 1; }
echo 'office tests: ok'
