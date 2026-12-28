#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# A throwaway Debian 13 in QEMU, for the tests that install, break and restart a machine (tests/vm/run.sh).
# Run as root on a machine with KVM and the packages qemu-system-x86 and qemu-utils.
#   machine.sh start     a new one, from Debian's own cloud image; returns when it answers
#   machine.sh ssh CMD   a command in it, as root
#   machine.sh put FILE PLACE | machine.sh restart | machine.sh stop
# It reaches the Internet and no private address: systemd drops every such packet of QEMU, this machine's
# own addresses and its network included. From here it is reached on 127.0.0.1 only.
set -euo pipefail
W=${VM_DIR:-/srv/llm-box-vm} NAME=${VM_NAME:-llm-box-vm} PORT=${VM_PORT:-22022} MEMORY=${VM_MEMORY:-8G} CPUS=${VM_CPUS:-10}
IMAGE=debian-13-genericcloud-amd64.qcow2 FROM=https://cloud.debian.org/images/cloud/trixie/latest
fail() { echo "machine.sh: $*" >&2; exit 1; }
[ "$(id -u)" = 0 ] || fail 'run as root'
key=$W/$NAME/key
options=(-i "$key" -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null -o LogLevel=ERROR -o BatchMode=yes -o ConnectTimeout=5 -o ServerAliveInterval=15)
into() { ssh -p "$PORT" "${options[@]}" root@127.0.0.1 "$@"; }
answers() { # answers SECONDS [BOOT_ID]: until it answers, after another boot than BOOT_ID
  local end=$((SECONDS + $1)) now
  while [ $SECONDS -lt $end ]; do
    now=$(into cat /proc/sys/kernel/random/boot_id 2>/dev/null) && [ "$now" != "${2:-}" ] && return
    systemctl is-active -q "$NAME" || fail "it stopped: journalctl -u $NAME"
    sleep 1
  done
  fail "no answer after $1 s: $W/$NAME/console.log"
}

case ${1:-} in
  start)
    [ -r /dev/kvm ] || fail 'no KVM here'
    "$0" stop
    mkdir -p "$W/$NAME/seed"; cd "$W"
    if [ ! -e $IMAGE ]; then
      curl -fsSL -o $IMAGE.new $FROM/$IMAGE
      [ "$(curl -fsSL $FROM/SHA512SUMS | awk -v i=$IMAGE '$2 == i { print $1 }')" = "$(sha512sum < $IMAGE.new | cut -d' ' -f1)" ] || fail 'the image does not match its checksum'
      mv $IMAGE.new $IMAGE
    fi
    qemu-img create -q -f qcow2 -b "$W/$IMAGE" -F qcow2 "$NAME/disk.qcow2" 40G
    ssh-keygen -q -t ed25519 -N '' -f "$key"
    echo "instance-id: $NAME-$(date +%s)" > "$NAME/seed/meta-data"
    # In French, like many of the machines llm-box runs on. Names are asked at a public resolver: the one of
    # this network is a private address.
    cat > "$NAME/seed/user-data" <<EOF
#cloud-config
hostname: llm-box-test
disable_root: false
users:
  - name: root
    ssh_authorized_keys: ["$(cat "$key.pub")"]
bootcmd:
  - mkdir -p /etc/systemd/resolved.conf.d
  - printf '[Resolve]\nDNS=9.9.9.9 1.1.1.1\nDomains=~.\n' > /etc/systemd/resolved.conf.d/test.conf
  - systemctl restart systemd-resolved || true
EOF
    systemd-run -q --collect --unit="$NAME" -p 'IPAddressDeny=10.0.0.0/8 172.16.0.0/12 192.168.0.0/16 169.254.0.0/16 100.64.0.0/10 fc00::/7 fe80::/10' \
      -p IPAddressAllow=localhost -p PrivateTmp=yes -p Nice=5 \
      qemu-system-x86_64 -machine q35,accel=kvm -cpu host -smp "$CPUS" -m "$MEMORY" -display none -serial "file:$W/$NAME/console.log" \
      -drive "file=$W/$NAME/disk.qcow2,if=virtio,cache=unsafe,discard=unmap" \
      -drive "driver=vvfat,dir=$W/$NAME/seed,label=CIDATA,if=virtio,read-only=on" \
      -nic "user,model=virtio-net-pci,ipv6=off,hostfwd=tcp:127.0.0.1:$PORT-:22"
    answers 120
    into cloud-init status --wait >/dev/null || true ;;
  ssh) shift; into "$@" ;;
  put) scp -q -P "$PORT" "${options[@]}" "$2" "root@127.0.0.1:$3" ;;
  restart)
    boot=$(into cat /proc/sys/kernel/random/boot_id)
    into systemctl reboot || true
    answers 180 "$boot" ;;
  stop)
    systemctl stop "$NAME" 2>/dev/null || true
    rm -rf "${W:?}/${NAME:?}" ;;
  *) sed -n '4,11p' "$0"; exit 1 ;;
esac
