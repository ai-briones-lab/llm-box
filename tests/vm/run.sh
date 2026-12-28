#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# The life of an llm-box on a real Debian 13 that is thrown away afterwards: installed from the main people have,
# updated to the version under test, used, restarted, taken back and removed (tests/vm/inside.py says what is looked at).
#   git bundle create /tmp/llm-box.bundle main dev     where dev is what is tested
#   sudo tests/vm/run.sh /tmp/llm-box.bundle [PART...]
# As root on a machine with KVM (see machine.sh); about ten minutes. Ends with "vm tests: ok".
# KEEP=1 leaves the machine running, for a look: tests/vm/machine.sh ssh. Parts on such a machine: AGAIN=1.
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd)
bundle=${1:?the bundle: see the top of this file}; shift
parts=("$@"); [ $# -gt 0 ] || parts=(install update use restarted vpn search back uninstall)
vm() { "$here/machine.sh" "$@"; }
if [ -z "${AGAIN:-}" ]; then
  vm start || { echo 'vm tests: failed (no machine)'; exit 1; }
  { vm put "$bundle" /root/llm-box.bundle && vm ssh 'export DEBIAN_FRONTEND=noninteractive; apt-get update -qq && apt-get install -y -qq git >/dev/null 2>&1 && git clone -q --mirror /root/llm-box.bundle /srv/origin.git'; } ||
    { echo 'vm tests: failed (the bundle)'; exit 1; }
fi
[ -n "${KEEP:-}" ] || trap 'vm stop' EXIT
vm put "$here/inside.py" /root/inside.py
bad=0
for p in "${parts[@]}"; do
  [ "$p" != restarted ] || vm restart || { bad=1; break; }
  vm ssh "python3 /root/inside.py $p" || bad=1
  # Without an install there is nothing to look at.
  [ "$p$bad" != install1 ] || break
done
if [ $bad = 0 ]; then echo 'vm tests: ok'; else echo 'vm tests: failed'; exit 1; fi
