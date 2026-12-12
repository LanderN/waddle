#!/usr/bin/env bash
# Builds the wasm32 web client (`paddock-web`) into `web-dist/`, which `paddock serve` hosts.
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

cargo build -p paddock-web --target wasm32-unknown-unknown "${cargo_flags[@]}"

out="$root/web-dist"
mkdir -p "$out"
wasm-bindgen \
  --target web \
  --out-dir "$out" \
  --out-name paddock_web \
  "$root/target/wasm32-unknown-unknown/$profile/paddock_web.wasm"

if [[ $profile == release ]] && command -v wasm-opt >/dev/null; then
  wasm-opt -O3 --enable-bulk-memory --enable-nontrapping-float-to-int --enable-sign-ext --enable-multivalue --enable-reference-types \
    "$out/paddock_web_bg.wasm" -o "$out/paddock_web_bg.wasm"
fi

cp "$root/crates/paddock-web/web/"* "$out/"
cp "$root/assets/paddock.svg" "$out/icon.svg"
echo "Built web UI into $out" >&2
