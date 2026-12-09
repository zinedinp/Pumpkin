#!/bin/sh
# Builds the mod host's test module four ways: Wasm and native, each without and with the
# plugin API. The tests in `src/mods/tests.rs` skip any build that is missing.
# Against local checkouts, pass cargo options, e.g.
#   ./build.sh --config 'patch."https://github.com/zinedinp/pumpkin-mod".pumpkin-mod-server.path="../pumpkin-mod/guest/server"'
set -e
cd "$(dirname "$0")"
cargo build --release --target wasm32-wasip3 "$@"
cargo build --release "$@"
cargo build --release --target wasm32-wasip3 --features plugin --target-dir target/plugin "$@"
cargo build --release --features plugin --target-dir target/plugin "$@"
