#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# llm-box: turn a fresh Debian 12/13 machine into a local model box.
#   sudo ./install.sh [--nvidia-repo] [--backend cuda|vulkan|cpu] [--no-agent]
# Safe to run again: it updates llama.cpp and keeps your settings and models.
set -euo pipefail

HERE=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
LLAMA_ROOT=/opt/llama.cpp
LLM_HOME=/srv/llm
CONF_DIR=/etc/llm-box
PORT=9931
BACKEND=''
NVIDIA_REPO=''
WITH_AGENT=1
REBOOT_NEEDED=''
KEY_STATE=
PRESETS_GUESSED=''
GUESS_MARK='; llm-box: guessed'

say() { printf '\n== %s\n' "$*"; }
warn() { printf 'Warning: %s\n' "$*" >&2; }
fail() { printf 'install.sh failed: %s\n' "$*" >&2; exit 1; }
apt_install() { DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends "$@"; }

# Resident size (GB, VRAM + RAM, the n-gram table stays on disk) and download size of the
# Unsloth Qwen4-35B-A3B quants, from https://unsloth.ai/docs/models/qwen4 (2026-12-08).
QWEN4_QUANTS='UD-Q4_K_XL 24.7 36.2
UD-IQ4_XS 20.5 32.0
UD-IQ3_XXS 17.2 28.7
UD-IQ2_M 15.1 26.6
UD-IQ2_XXS 11.9 23.4'

# pick_qwen4_quant RAM_GB VRAM_GB -> "QUANT DOWNLOAD_GB", the best quant that fits.
# 4 GB of RAM stay for the system and 1 GB of VRAM for the context.
pick_qwen4_quant() {
  local ram=$1 vram=$2
  awk -v ram="$ram" -v vram="$vram" '
    BEGIN { budget = (ram > 4 ? ram - 4 : 0) + (vram > 1 ? vram - 1 : 0) }
    { last = $1 " " $3 }
    !found && $2 <= budget { print $1, $3; found = 1 }
    END { if (!found) print last }' <<<"$QWEN4_QUANTS"
}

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

install_nvidia_debian() {
  if ! apt-cache policy nvidia-kernel-dkms | grep -q 'Candidate: [0-9]'; then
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
        if apt-cache policy firmware-amd-graphics | grep -q 'Candidate: [0-9]'; then
          apt_install firmware-amd-graphics
        else
          warn "firmware-amd-graphics is not available: add 'non-free-firmware' to the APT sources"
        fi
        [ -n "$(gpu_vram_gb)" ] || REBOOT_NEEDED=1
      fi ;;
  esac
}

# Memory of the largest card in GB: NVIDIA through its tool, AMD through the kernel driver.
gpu_vram_gb() {
  local mib
  mib=$({
    nvidia-smi --query-gpu=memory.total --format=csv,noheader,nounits 2>/dev/null | grep -E '^[0-9]+$' || true
    cat "${SYS_DRM:-/sys/class/drm}"/card*/device/mem_info_vram_total 2>/dev/null | awk '{printf "%d\n", $1 / 1048576}' || true
  } | sort -n | tail -1)
  [ -z "$mib" ] || awk -v m="$mib" 'BEGIN {printf "%d", m / 1024 + 0.5}'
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

install_llama() {
  local tag=${LLAMA_TAG:-} release pattern asset stage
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

write_presets() {
  install -d "$CONF_DIR"
  local ram vram quant size device='' guessed=''
  vram=$(gpu_vram_gb)
  if [ -e "$CONF_DIR/models.ini" ]; then
    # A first run before the driver worked had to guess the card's memory: size again now.
    if grep -q "^$GUESS_MARK" "$CONF_DIR/models.ini" && { [ "${vram:-0}" != 0 ] || [ -n "${VRAM_GB:-}" ]; }; then
      cp "$CONF_DIR/models.ini" "$CONF_DIR/models.ini.guessed"
      echo "The card's memory can be read now: model settings written again ($CONF_DIR/models.ini.guessed keeps the old ones)."
    else
      echo "Keeping $CONF_DIR/models.ini."; return
    fi
  fi
  ram=${RAM_GB:-$(awk '/MemTotal/ {printf "%d", $2 / 1048576 + 0.5}' /proc/meminfo)}
  if [ "$BACKEND" = vulkan ]; then
    device=$("$LLAMA_ROOT/current/llama-server" --list-devices 2>/dev/null | pick_vulkan_device) || true
    [ -z "$device" ] || echo "Several graphics devices: models go on $device only."
  fi
  if [ -z "$vram" ] || [ "$vram" = 0 ]; then
    if [ "$BACKEND" = cpu ]; then vram=0
    elif [ -n "${VRAM_GB:-}" ]; then vram=$VRAM_GB
    else
      vram=8; guessed=1; PRESETS_GUESSED=1
      echo "Could not read the card's memory yet: assuming $vram GB (install.sh corrects it when run again once the driver works, or set VRAM_GB)."
    fi
  fi
  read -r quant size <<<"$(pick_qwen4_quant "$ram" "$vram")"
  echo "RAM $ram GB, VRAM $vram GB -> Qwen4-35B-A3B $quant (download $size GB)."
  # Same budget as pick_qwen4_quant; 12 = the smallest quant.
  if [ $(( (ram > 4 ? ram - 4 : 0) + (vram > 1 ? vram - 1 : 0) )) -lt 12 ]; then
    warn "even the smallest Qwen 4 needs about 16 GB of RAM (less with a graphics card): it will not load here. Use a smaller model, e.g. model get ggml-org/gemma-4-E4B-it-GGUF:Q4_K_M"
  fi
  cat > "$CONF_DIR/models.ini" <<EOF
version = 1

; One section per model. Keys are llama.cpp options without the leading dashes
; (see: llama serve --help). After editing: model reload
[*]
dedup-cache-models = true
parallel = 1
${device:+device = $device}

; Qwen4-35B-A3B, settings from https://unsloth.ai/docs/models/qwen4
; The quant was chosen by install.sh for $ram GB of RAM and $vram GB of VRAM.
${guessed:+$GUESS_MARK (card memory unknown at install: run install.sh again once the driver works)
}; llama.cpp decides by itself how much goes on the card (--fit). Do not add an "ot" (override
; tensor) line: it switches that off, and the whole model then overflows the card (measured on a
; 16 GB Radeon: 8 tokens/s instead of 20). To tune by hand: n-cpu-moe = N (expert weights of the
; first N layers stay in RAM).
[qwen4]
hf-repo = unsloth/Qwen4-35B-A3B-GGUF:$quant
load-mode = mmap
lazy-mode = on
; no image input: the projector would take 0.9 GB of the card
no-mmproj = true
c = 32768
temp = 1.0
top-p = 0.95
top-k = 20
min-p = 0.0
; faster, no thinking: reasoning = off, temp = 0.7, top-p = 0.8, presence-penalty = 1.5
EOF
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
ExecStart=$LLAMA_ROOT/current/llama serve --models-preset $CONF_DIR/models.ini --models-max 1 --host 127.0.0.1 --port $PORT --no-slots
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
  install -m 755 "$HERE/bin/model" /usr/local/bin/model
  systemctl daemon-reload
  systemctl enable llama.service
  if [ -z "$REBOOT_NEEDED" ]; then systemctl restart llama.service; fi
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
install_agent() {
  install_node
  npm install --global --prefix /usr/local --ignore-scripts --no-fund --no-audit @earendil-works/pi-coding-agent
  id agent >/dev/null 2>&1 || useradd --create-home --user-group --shell /bin/bash agent
  echo "export LLAMA_BASE_URL=http://127.0.0.1:$PORT" > /etc/profile.d/llm-box.sh
  install -m 755 "$HERE/bin/agent-shell" /usr/local/bin/agent-shell
  # Without a default model Pi answers "No API key found for the selected model".
  local settings=/home/agent/.pi/agent/settings.json
  if [ ! -e $settings ]; then
    install -d -o agent -g agent /home/agent/.pi /home/agent/.pi/agent
    printf '{\n  "defaultProvider": "llama.cpp",\n  "defaultModel": "qwen4"\n}\n' > $settings
    chown agent:agent $settings
  fi
}

main() {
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
  apt_install ca-certificates curl jq pciutils tmux git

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
  command -v etckeeper >/dev/null && etckeeper commit 'llm-box install' >/dev/null || true

  say 'Done'
  if [ -n "$REBOOT_NEEDED" ]; then
    echo 'The graphics driver was installed: REBOOT NOW (sudo reboot). The service starts by itself afterwards.'
    if [ -n "$PRESETS_GUESSED" ]; then
      echo "After the reboot, run 'sudo ./install.sh' once more: it reads the card's memory and"
      echo 'chooses the size of Qwen 4 for it. Do that before "model get qwen4".'
    fi
    case $KEY_STATE in
      queued)
        echo 'Secure Boot: at the reboot a blue screen (MOK management) appears. Choose: Enroll MOK,'
        echo 'Continue, Yes, type the password you just chose, Reboot. Without it the driver will not load.' ;;
      manual)
        echo 'Secure Boot is on: enrol the driver key first, or the driver will not load:'
        echo '  sudo mokutil --import /var/lib/dkms/mok.pub   (choose a password, reboot, confirm on the blue screen)' ;;
      missing)
        echo 'Secure Boot is on and DKMS made no signing key: the driver will not load. Send: sudo ./report.sh' ;;
    esac
    if [ "$BACKEND" = cuda ]; then
      echo "If 'nvidia-smi' still fails after the reboot, the card is newer than Debian's driver:"
      echo '  sudo ./install.sh --nvidia-repo   (adds the NVIDIA package repository), then reboot again.'
    fi
    echo 'Then:'
  fi
  cat <<EOF
  model get qwen4      download and load Qwen 4 (large: see the size above)
  model status         service, card memory, disk
  agent-shell          a terminal as user 'agent' inside tmux; start the agent with: pi
                       (the first time, type /model in Pi and press Enter on qwen4)
From your own computer:  ssh -L $PORT:127.0.0.1:$PORT <this machine>  then open http://127.0.0.1:$PORT
EOF
}

if [ "${BASH_SOURCE[0]}" = "$0" ]; then main "$@"; fi
