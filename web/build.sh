#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")"
python3 prepare.py
export RUSTFLAGS="--cfg getrandom_backend=\"custom\" --remap-path-prefix=$HOME=build --remap-path-prefix=$PWD=playground"
cargo build --locked --release --target wasm32-unknown-unknown
python3 pack.py
