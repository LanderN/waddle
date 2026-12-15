#!/usr/bin/env bash
# Builds the wasm32 web client (`waddle-web`) into `web-dist/`, which `waddle serve` hosts.
# Usage: scripts/build-web.sh [--release]
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd)
cd "$root"

profile=debug
cargo_flags=()
if [[ ${1:-} == --release ]]; then
  profile=release
  cargo_flags=(--release)
fi

cargo build -p waddle-web --target wasm32-unknown-unknown "${cargo_flags[@]}"

out="$root/web-dist"
mkdir -p "$out"
wasm-bindgen \
  --target web \
  --out-dir "$out" \
  --out-name waddle_web \
  "$root/target/wasm32-unknown-unknown/$profile/waddle_web.wasm"

if [[ $profile == release ]] && command -v wasm-opt >/dev/null; then
  wasm-opt -O3 --enable-bulk-memory --enable-nontrapping-float-to-int --enable-sign-ext --enable-multivalue --enable-reference-types \
    "$out/waddle_web_bg.wasm" -o "$out/waddle_web_bg.wasm"
fi

cp "$root/crates/waddle-web/web/"* "$out/"
cp "$root/assets/waddle.svg" "$out/icon.svg"
echo "Built web UI into $out" >&2
