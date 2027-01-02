#!/usr/bin/env bash
# Builds ../engine.wasm, the JavaScript engine of mods, from QuickJS as crates.io has it. Needs the Rust
# of rust-toolchain.toml with its wasm32-unknown-unknown target, and a clang for wasm32 (Apple's has none:
# set CC_wasm32_unknown_unknown). Run it after a change here, and commit what it writes.
set -euo pipefail
cd "$(dirname "$0")"

target=$(mktemp -d)
trap 'rm -rf -- "$target"' EXIT
# Without the paths of the machine that builds it.
home=${CARGO_HOME:-$HOME/.cargo}
export RUSTFLAGS="--remap-path-prefix=$PWD=guest --remap-path-prefix=$home=cargo --remap-path-prefix=$(rustc --print sysroot)=rust"
export CFLAGS_wasm32_unknown_unknown="-ffile-prefix-map=$home=cargo -ffile-prefix-map=$target=target"
CARGO_TARGET_DIR=$target cargo build --locked --release --target wasm32-unknown-unknown -j 2
install -m 644 "$target/wasm32-unknown-unknown/release/easl_mods_engine.wasm" ../engine.wasm
