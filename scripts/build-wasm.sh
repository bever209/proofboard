#!/usr/bin/env bash
# Compile the CRDT core to WebAssembly and generate JS bindings into web/src/wasm.
set -euo pipefail
cd "$(dirname "$0")/.."
cargo build -p proofboard-wasm --release --target wasm32-unknown-unknown
wasm-bindgen --target web --out-dir web/src/wasm --omit-default-module-path \
  target/wasm32-unknown-unknown/release/proofboard_wasm.wasm
ls -l web/src/wasm/*.wasm
