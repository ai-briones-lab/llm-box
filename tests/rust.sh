#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# The page's server builds on the box with Debian 13's own Rust (1.85), which may be older than the
# one on this machine and refuses newer ways of writing. This asks that compiler, in a container.
# Ends with "rust tests: ok", or "rust tests: not run (...)" where there is no image with it.
#   podman build -t llm-box-rust - <<< $'FROM docker.io/library/debian:trixie-slim\nRUN apt-get update && apt-get install -y --no-install-recommends cargo ca-certificates'
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd)
image=${LLM_BOX_RUST_IMAGE:-localhost/llm-box-rust}
cache=${XDG_CACHE_HOME:-$HOME/.cache}/llm-box-rust
if ! command -v podman >/dev/null || ! podman image exists "$image" 2>/dev/null; then
  echo "rust tests: not run (no image $image: see the top of tests/rust.sh)"; exit 0
fi
mkdir -p "$cache"
out=$(podman run --rm -v "$here/..:/src:ro" -v "$cache:/cache" -e CARGO_HOME=/cache/home "$image" \
  cargo check --locked --manifest-path /src/web/Cargo.toml --target-dir /cache/target 2>&1) ||
  { printf '%s\nrust tests: failed\n' "$(grep -A8 '^error' <<<"$out")"; exit 1; }
echo 'rust tests: ok'
