#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# llm-box: turn a fresh Debian 12/13 machine into a local model box.
#   sudo ./install.sh [--nvidia-repo] [--backend cuda|vulkan|cpu] [--no-agent]
# Safe to run again: it updates llama.cpp and keeps your settings and models.
set -euo pipefail

HERE=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
# gpu_vram_gb, shared with the model command.
. "$HERE/bin/model"
LLAMA_ROOT=/opt/llama.cpp
LLM_HOME=/srv/llm
CONF_DIR=/etc/llm-box
BIN_DIR=/usr/local/bin
SBIN_DIR=/usr/local/sbin
LIB_DIR=/usr/local/lib/llm-box
PORT=9931
# A web page open in a browser on this machine (or on one with an SSH tunnel to the port) can send
# requests to 127.0.0.1, and llama.cpp answers any site unless told otherwise. 'localhost' leaves
# its own chat page only, and refuses other host names too (DNS rebinding).
CORS_ORIGINS=localhost
BACKEND=''
NVIDIA_REPO=''
WITH_AGENT=1
ARGS=()
REBOOT_NEEDED=''
KEY_STATE=

say() { printf '\n== %s\n' "$*"; }
warn() { printf 'Warning: %s\n' "$*" >&2; }
fail() { printf 'install.sh failed: %s\n' "$*" >&2; exit 1; }
apt_install() { DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends "$@"; }

detect_backend() {
  local gpus
  gpus=$(lspci -nn | grep -Ei 'vga|3d controller|display' || true)
  # An Intel chip built into the processor, or a server's display chip, is slower than the
  # processor itself for models: those machines get the CPU build.
  if grep -qi 'nvidia' <<<"$gpus"; then echo cuda
  elif grep -Eqi '\b(AMD|ATI)\b|Advanced Micro Devices|Radeon|Intel.*\bArc\b' <<<"$gpus"; then echo vulkan
  else echo cpu; fi
}

secure_boot_on() {
  local f
  f=$(echo "${EFIVARS:-/sys/firmware/efi/efivars}"/SecureBoot-*)
  [ -r "$f" ] && [ "$(od -An -t u1 -j4 -N1 "$f" | tr -d ' ')" = 1 ]
}

# With Secure Boot on, the kernel loads the driver only once DKMS's signing key is enrolled in
# the firmware: mokutil queues it here, and the firmware asks to confirm at the next boot.
enrol_dkms_key() {
  local key=${DKMS_KEY:-/var/lib/dkms/mok.pub}
  secure_boot_on || return 0
  [ -r "$key" ] || { warn "Secure Boot is on but $key is missing: the driver will not load"; KEY_STATE=missing; return 0; }
  command -v mokutil >/dev/null || apt_install mokutil
  if mokutil --test-key "$key" 2>&1 | grep -q 'already'; then
    echo 'The driver signing key is already enrolled (or queued).'; return 0
  fi
  if interactive; then
    echo 'Secure Boot is on: the driver signing key must be enrolled.'
    echo 'Choose a one-time password now; you type it again on the blue screen after the reboot.'
    if mokutil --import "$key"; then KEY_STATE=queued; return 0; fi
    warn 'mokutil did not queue the key'
  fi
  KEY_STATE=manual
}
interactive() { [ -t 0 ]; }

# apt_has PACKAGE: the APT sources offer it. In English: apt-cache speaks the system's language.
apt_has() { LC_ALL=C apt-cache policy "$1" | grep 'Candidate: [0-9]' >/dev/null; }

install_nvidia_debian() {
  if ! apt_has nvidia-kernel-dkms; then
    cat > /etc/apt/sources.list.d/99local_llm-box-nonfree.sources <<EOF
Types: deb
URIs: http://deb.debian.org/debian
Suites: $VERSION_CODENAME
Components: contrib non-free non-free-firmware
Signed-By: /usr/share/keyrings/debian-archive-keyring.gpg
EOF
    apt-get update -qq
  fi
  apt_install "linux-headers-$(dpkg --print-architecture)" nvidia-kernel-dkms libcuda1 nvidia-smi nvidia-modprobe
}

# NVIDIA's own repository: needed for cards newer than Debian's driver (RTX 50 series).
install_nvidia_vendor() {
  [ "$VERSION_ID" = 13 ] || fail '--nvidia-repo is only set up for Debian 13'
  local deb
  deb=$(mktemp --suffix=.deb)
  curl -fsSL --proto '=https' -o "$deb" \
    https://developer.download.nvidia.com/compute/cuda/repos/debian13/x86_64/cuda-keyring_1.1-1_all.deb
  dpkg -i "$deb" && rm -f "$deb"
  apt-get update -qq
  apt_install "linux-headers-$(dpkg --print-architecture)" nvidia-driver-cuda nvidia-kernel-open-dkms
}

install_gpu_driver() {
  case $BACKEND in
    cuda)
      if nvidia-smi >/dev/null 2>&1; then echo 'NVIDIA driver already works.'; return; fi
      if [ -n "$NVIDIA_REPO" ]; then install_nvidia_vendor; else install_nvidia_debian; fi
      nvidia-smi >/dev/null 2>&1 || { REBOOT_NEEDED=1; enrol_dkms_key; } ;;
    vulkan)
      apt_install mesa-vulkan-drivers libvulkan1
      if lspci | grep -Ei 'vga|3d controller|display' | grep -Eqi 'amd|ati|radeon'; then
        # Without its firmware a Radeon stays in a basic mode that Vulkan cannot use.
        if apt_has firmware-amd-graphics; then
          apt_install firmware-amd-graphics
        else
          warn "firmware-amd-graphics is not available: add 'non-free-firmware' to the APT sources"
        fi
        [ -n "$(gpu_vram_gb)" ] || REBOOT_NEEDED=1
      fi ;;
  esac
}

# Reads the output of 'llama-server --list-devices'. When a real card sits next to an
# integrated Intel chip, prints the card's name: otherwise llama.cpp spreads the model over
# both and the slow chip sets the pace. The chip reports shared RAM, so size cannot decide.
pick_vulkan_device() {
  awk '/^ +Vulkan[0-9]+:/ {
         n++
         if ($0 ~ /Intel|llvmpipe/) next
         name = $1; sub(":", "", name)
         mem = 0; if (match($0, /\([0-9]+ MiB/)) mem = substr($0, RSTART + 1, RLENGTH - 5) + 0
         if (pick == "" || mem > best) { best = mem; pick = name }
       }
       END { if (n > 1 && pick != "") print pick }'
}

# llama.cpp publishes several builds a day (850 MB each for an NVIDIA card): llm-box update sets
# LLAMA_KEEP_DAYS to leave a build installed less than that many days ago.
keep_llama() {
  local now=$LLAMA_ROOT/current
  [ -n "${LLAMA_KEEP_DAYS:-}" ] && [ -z "${LLAMA_TAG:-}" ] && [ -x "$now/llama" ] || return 1
  [ "$(cat "$now/.backend" 2>/dev/null)" = "$BACKEND" ] || return 1
  # .backend is written by the install, the other files carry the date of the build.
  [ -n "$(find "$now/.backend" -mtime "-$LLAMA_KEEP_DAYS")" ] || return 1
  echo "llama.cpp $(readlink "$now") ($BACKEND) was installed less than $LLAMA_KEEP_DAYS days ago: kept (the newest: llm-box update --llama)."
}

install_llama() {
  local tag=${LLAMA_TAG:-} release pattern asset stage
  if keep_llama; then return; fi
  stage=$(mktemp -d)
  # Newest build by default: Qwen4 support landed on 2026-12-03 and is still being fixed.
  if [ -n "$tag" ]; then
    release=$(curl -fsSL "https://api.github.com/repos/ggml-org/llama.cpp/releases/tags/$tag")
  else
    release=$(curl -fsSL 'https://api.github.com/repos/ggml-org/llama.cpp/releases?per_page=20' |
      jq '[.[] | select(.tag_name | test("^b[0-9]+$"))][0]')
  fi
  tag=$(jq -r '.tag_name' <<<"$release")
  [[ $tag =~ ^b[0-9]+$ ]] || fail 'could not find a llama.cpp build on GitHub'

  if [ -x "$LLAMA_ROOT/$tag/llama" ] && [ "$(cat "$LLAMA_ROOT/$tag/.backend" 2>/dev/null)" = "$BACKEND" ]; then
    echo "llama.cpp $tag ($BACKEND) is already installed."
  else
    case $BACKEND in
      cuda)   pattern='^(cudart-)?llama-.*-bin-ubuntu-cuda-12\.[0-9]+-x64\.tar\.gz$' ;;
      vulkan) pattern='^llama-.*-bin-ubuntu-vulkan-x64\.tar\.gz$' ;;
      cpu)    pattern='^llama-.*-bin-ubuntu-x64\.tar\.gz$' ;;
    esac
    install -d "$stage/out"
    while read -r asset; do
      local name url sum
      name=$(jq -r '.name' <<<"$asset"); url=$(jq -r '.browser_download_url' <<<"$asset")
      sum=$(jq -r '.digest' <<<"$asset"); sum=${sum#sha256:}
      echo "Downloading $name ..."
      curl -fL --proto '=https' --retry 3 --progress-bar -o "$stage/$name" "$url"
      echo "$sum  $stage/$name" | sha256sum --check --status || fail "$name does not match its checksum"
      tar -xzf "$stage/$name" -C "$stage/out" --strip-components=1 --no-same-owner
    done < <(jq -c --arg p "$pattern" '.assets[] | select(.name | test($p))' <<<"$release")
    [ -x "$stage/out/llama" ] || fail "no $BACKEND build of llama.cpp $tag for this machine"
    echo "$BACKEND" > "$stage/out/.backend"
    rm -rf "${LLAMA_ROOT:?}/$tag"
    install -d "$LLAMA_ROOT"
    mv "$stage/out" "$LLAMA_ROOT/$tag"
    chmod 755 "$LLAMA_ROOT/$tag"
  fi
  rm -rf "$stage"
  ln -sfn "$tag" "$LLAMA_ROOT/current"
  ln -sf "$LLAMA_ROOT/current/llama" /usr/local/bin/llama
  # Keep the build in use and the one before it.
  find "$LLAMA_ROOT" -mindepth 1 -maxdepth 1 -type d -name 'b*' ! -name "$tag" | sort -V | head -n -1 | xargs -r rm -rf
}

# A models.ini from before: loading a model asked Hugging Face each time, and downloaded a new
# version of it (25 GB, once) while people waited. One that says "offline" already is left alone.
keep_versions() {
  local INI=$CONF_DIR/models.ini
  [ -z "$(ini_get '*' offline)" ] && grep -q '^\[\*\]' "$INI" || return 0
  write_edit '*' offline 'offline = true'
  echo 'Models stay at the version that is here until you ask for the newest: llm-box get NAME'
}

# A [qwen4] section from before gets the larger reading blocks too, once: a value written there by hand stays.
faster_reading() {
  local INI=$CONF_DIR/models.ini lines
  [ -n "$(ini_quant)" ] && [ -z "$(setting qwen4 'ub|ubatch-size')" ] || return 0
  lines=$(reading_blocks); [ -n "$lines" ] || return 0
  write_edit qwen4 ubatch-size "$lines"
  echo 'qwen4 reads long questions in larger blocks now, which is faster (ubatch-size in models.ini)'
}

write_presets() {
  install -d "$CONF_DIR"
  if [ -e "$CONF_DIR/models.ini" ]; then echo "Keeping $CONF_DIR/models.ini."; keep_versions; faster_reading; return; fi
  local device=''
  if [ "$BACKEND" = vulkan ]; then
    device=$("$LLAMA_ROOT/current/llama-server" --list-devices 2>/dev/null | pick_vulkan_device) || true
    [ -z "$device" ] || echo "Several graphics devices: models go on $device only."
  fi
  cat > "$CONF_DIR/models.ini" <<EOF
version = 1

; One section per model. Keys are llama.cpp options without the leading dashes
; (see: llama serve --help). After editing: llm-box reload
; Qwen 4 is added by "llm-box get qwen4", which chooses its size for this machine (llm-box list).
[*]
; A model changes only when you ask for its newest version: llm-box get NAME
offline = true
dedup-cache-models = true
parallel = 1
${device:+device = $device}
EOF
}

# Once a day: is there a newer version of the models that are here? It downloads nothing.
install_model_check() {
  local first=''; [ -e /etc/systemd/system/llm-box-models.timer ] || first=1
  cat > /etc/systemd/system/llm-box-models.service <<EOF
[Unit]
Description=llm-box: whether the models here have a newer version on Hugging Face
After=network-online.target llama.service
Wants=network-online.target

[Service]
Type=oneshot
User=llm
Group=llm
StateDirectory=llm-box-models
ExecStart=$LIB_DIR/model check
NoNewPrivileges=yes
ProtectSystem=strict
ProtectHome=yes
PrivateTmp=yes
EOF
  cat > /etc/systemd/system/llm-box-models.timer <<EOF
[Unit]
Description=llm-box: look once a day for newer versions of the models

[Timer]
OnCalendar=daily
RandomizedDelaySec=6h
Persistent=true

[Install]
WantedBy=timers.target
EOF
  # Made here too: "llm-box get --check" may come before the first run.
  install -d -m 755 -o llm -g llm /var/lib/llm-box-models
  systemctl daemon-reload
  # Switched off by the person: an update leaves it so.
  [ -z "$first" ] || systemctl enable llm-box-models.timer
  ! systemctl is-enabled --quiet llm-box-models.timer || systemctl restart llm-box-models.timer
}

install_service() {
  id llm >/dev/null 2>&1 ||
    useradd --system --user-group --home-dir "$LLM_HOME" --shell /usr/sbin/nologin llm
  install -d -m 750 -o llm -g llm "$LLM_HOME" "$LLM_HOME/huggingface"
  local groups='' g pre=''
  for g in video render; do getent group "$g" >/dev/null && groups+="$g "; done
  # NoNewPrivileges stops the driver's setuid helper, so create /dev/nvidia-uvm as root first.
  [ "$BACKEND" = cuda ] && pre="ExecStartPre=+-/bin/sh -c 'nvidia-modprobe -u -c=0 || nvidia-smi >/dev/null'"
  cat > /etc/systemd/system/llama.service <<EOF
[Unit]
Description=llama.cpp router (local models, 127.0.0.1:$PORT only)
After=network-online.target
Wants=network-online.target

[Service]
User=llm
Group=llm
${groups:+SupplementaryGroups=$groups}
Environment=HF_HOME=$LLM_HOME/huggingface
WorkingDirectory=$LLM_HOME
$pre
ExecStart=$LLAMA_ROOT/current/llama serve --models-preset $CONF_DIR/models.ini --models-max 1 --host 127.0.0.1 --port $PORT --no-slots --cors-origins $CORS_ORIGINS
Restart=on-failure
RestartSec=10
NoNewPrivileges=yes
ProtectSystem=strict
ReadWritePaths=$LLM_HOME
ProtectHome=yes
PrivateTmp=yes

[Install]
WantedBy=multi-user.target
EOF
  install_model_script
  install_model_check
  systemctl daemon-reload
  systemctl enable llama.service
  if [ -z "$REBOOT_NEEDED" ]; then systemctl restart llama.service; fi
  ! systemctl is-enabled --quiet llm-box-models.timer || systemctl start --no-block llm-box-models.service
  # The copies on further cards (llm-box copies), when there are any: the same program and options.
  CONF_DIR=$CONF_DIR "$HERE/bin/copies" refresh restart
  # An AMD card at its full clock while the model is working, unless it was turned off (llm-box card-speed).
  CONF_DIR=$CONF_DIR LIB_DIR=$LIB_DIR "$HERE/bin/card-speed" refresh
  # Code completion (llm-box complete), when it is on: the llama.cpp that is there now.
  CONF_DIR=$CONF_DIR "$HERE/bin/complete" refresh
}

install_node() {
  if command -v node >/dev/null && [ "$(node -p 'process.versions.node.split(".")[0]')" -ge 22 ]; then return; fi
  local arch dist line stage
  case $(uname -m) in x86_64) arch=x64 ;; aarch64) arch=arm64 ;; *) fail "no Node.js build for $(uname -m)" ;; esac
  dist=https://nodejs.org/dist/latest-v24.x
  stage=$(mktemp -d)
  line=$(curl -fsSL --proto '=https' "$dist/SHASUMS256.txt" | grep -E " node-v24\.[0-9.]+-linux-$arch\.tar\.gz$") ||
    fail 'Node.js 24 was not found on nodejs.org'
  curl -fsSL --proto '=https' --retry 3 -o "$stage/node.tar.gz" "$dist/${line##* }"
  echo "${line%% *}  $stage/node.tar.gz" | sha256sum --check --status || fail 'Node.js does not match its checksum'
  tar -xzf "$stage/node.tar.gz" -C /usr/local --strip-components=1 --no-same-owner \
    --wildcards '*/bin/*' '*/include/*' '*/lib/*' '*/share/*'
  rm -rf "$stage"
}

# Pi is the coding agent with built-in support for the llama.cpp router (/llama, /model).
# It asks no permission before running commands, hence the separate user without sudo.
# With a graphics card, Qwen 4. Without: LFM2.5-24B-A2B (faster), else Qwen 4,
# else Qwen3.5 4B (8 GB), else SmolLM3, which can only chat.
default_model() {
  if [ "$BACKEND" != cpu ]; then echo qwen4
  elif [ "$(runs_on 14.5 "$(ram_gb)" 0)" != 'too big' ]; then echo lfm2.5-24b-a2b
  elif [ -n "$(pick_qwen4_quant "$(ram_gb)" 0)" ]; then echo qwen4
  elif [ "$(runs_on 4.0 "$(ram_gb)" 0)" != 'too big' ]; then echo qwen3.5-4b
  else echo smollm3-3b; fi
}

install_agent() {
  install_node
  npm install --global --prefix /usr/local --ignore-scripts --no-fund --no-audit @earendil-works/pi-coding-agent
  id agent >/dev/null 2>&1 || useradd --create-home --user-group --shell /bin/bash agent
  echo "export LLAMA_BASE_URL=http://127.0.0.1:$PORT" > /etc/profile.d/llm-box.sh
  # Without a default model Pi answers "No API key found for the selected model".
  local settings=/home/agent/.pi/agent/settings.json
  if [ ! -e $settings ]; then
    install -d -o agent -g agent /home/agent/.pi /home/agent/.pi/agent
    printf '{\n  "defaultProvider": "llama.cpp",\n  "defaultModel": "%s"\n}\n' "$(default_model)" > $settings
    chown agent:agent $settings
  fi
}

# The command llm-box: what is done and what comes next. It needs this folder (report.sh,
# web.sh), the agent's first model, and the options of this install for llm-box update. The
# file's date also tells it whether the machine restarted since this install.
install_guide() {
  install -m 755 "$HERE/bin/llm-box" "$BIN_DIR/llm-box"
  remove_old_commands
  {
    printf 'CHECKOUT=%q\nFIRST_MODEL=%q\n' "$HERE" "$(default_model)"
    echo "INSTALL_ARGS=(${ARGS[*]@Q})"
    [ -z "${LLAMA_TAG:-}" ] || printf 'LLAMA_TAG=%q\n' "$LLAMA_TAG"
  } > "$CONF_DIR/llm-box.conf"
}

# bin/model does the work of llm-box list, get, load...: it goes beside the commands, not among
# them. Earlier versions installed it as the command "model": that one is taken away.
install_model_script() {
  install -D -m 755 "$HERE/bin/model" "$LIB_DIR/model"
  # Its service runs it.
  install -D -m 755 "$HERE/bin/card-speed" "$LIB_DIR/card-speed"
}
# The same for "llm-box vpn add"... and "llm-box agent". Then the commands of earlier versions
# (model, agent-shell, vpn) are taken away, when they are ours. After the new llm-box is in
# place: the old one looks for "model" next to itself.
remove_old_commands() {
  local f
  install -D -m 755 "$HERE/bin/vpn" "$LIB_DIR/vpn"
  install -D -m 755 "$HERE/bin/agent-shell" "$LIB_DIR/agent-shell"
  install -D -m 755 "$HERE/bin/copies" "$LIB_DIR/copies"
  install -D -m 755 "$HERE/bin/transcribe" "$LIB_DIR/transcribe"
  install -D -m 755 "$HERE/bin/nextcloud" "$LIB_DIR/nextcloud"
  install -D -m 755 "$HERE/bin/mail" "$LIB_DIR/mail"
  install -D -m 755 "$HERE/bin/voice" "$LIB_DIR/voice"
  install -D -m 755 "$HERE/bin/complete" "$LIB_DIR/complete"
  install -m 644 "$HERE/web/static/complete.el" "$LIB_DIR/complete.el"
  for f in "$BIN_DIR/model" "$BIN_DIR/agent-shell" "$SBIN_DIR/vpn"; do
    if grep -qs '^# SPDX-License-Identifier: GPL-3.0-or-later' "$f"; then rm -f "$f"; fi
  done
}

# An installed page (web.sh) gets the firewall table of this version: llm-box update runs this
# script, and rebuilds the page only when web/ changed.
refresh_web_firewall() {
  [ -e "$CONF_DIR/web-firewall.nft" ] && [ -x "$HERE/web.sh" ] || return 0
  "$HERE/web.sh" firewall || echo "Warning: the page's firewall table was not brought up to date (see above): sudo $HERE/web.sh firewall"
}

main() {
  ARGS=("$@")
  while [ $# -gt 0 ]; do
    case $1 in
      --nvidia-repo) NVIDIA_REPO=1 ;;
      --backend) BACKEND=${2:-}; shift ;;
      --no-agent) WITH_AGENT='' ;;
      -h|--help) sed -n '3,6p' "$0"; exit 0 ;;
      *) fail "unknown option $1" ;;
    esac
    shift
  done
  [ "$(id -u)" = 0 ] || fail 'run as root: sudo ./install.sh'
  . /etc/os-release
  [ "${ID:-}" = debian ] && [[ ${VERSION_ID:-} =~ ^1[23]$ ]] || fail "made for Debian 12 or 13, this is ${PRETTY_NAME:-unknown}"
  [ "$(uname -m)" = x86_64 ] || fail 'made for x86_64'
  command -v systemctl >/dev/null || fail 'systemd is required'

  say 'Base packages'
  apt-get update -qq
  # libgomp1: llama.cpp's builds need it, and a minimal Debian lacks it. poppler-utils: llm-box nextcloud reads PDFs.
  apt_install ca-certificates curl jq pciutils tmux git libgomp1 poppler-utils python3

  [ -n "$BACKEND" ] || BACKEND=$(detect_backend)
  [[ $BACKEND =~ ^(cuda|vulkan|cpu)$ ]] || fail '--backend must be cuda, vulkan or cpu'
  say "Graphics card: backend $BACKEND"
  lspci | grep -Ei 'vga|3d controller|display' || true
  install_gpu_driver

  say 'llama.cpp'
  install_llama
  say 'Model settings'
  write_presets
  say 'Service'
  install_service
  if [ -n "$WITH_AGENT" ]; then say 'Coding agent (Pi)'; install_agent; fi
  install_guide
  refresh_web_firewall
  command -v etckeeper >/dev/null && etckeeper commit 'llm-box install' >/dev/null || true

  say 'Done'
  [ -z "$REBOOT_NEEDED" ] || echo 'The graphics driver was installed: restart now (step 2 below).'
  case $KEY_STATE in
    manual)
      echo 'Secure Boot is on: enrol the driver key before restarting, or the driver will not load:'
      echo '  sudo mokutil --import /var/lib/dkms/mok.pub   (choose a one-time password)' ;;
    missing)
      echo 'Secure Boot is on and DKMS made no signing key: the driver will not load. Send: llm-box report' ;;
  esac
  /usr/local/bin/llm-box
}

if [ "${BASH_SOURCE[0]}" = "$0" ]; then main "$@"; fi
