#!/usr/bin/env bash
# rust-toolchain.toml の nightly を更新したら実行する。
# -Z build-std 用に、toolchain 同梱の std の Cargo.lock を nix/std-Cargo.lock にコピーする。
set -euo pipefail
cd "$(dirname "$0")/.."
src="$(nix develop -c rustc --print sysroot)/lib/rustlib/src/rust/library/Cargo.lock"
install -m 644 "$src" nix/std-Cargo.lock
echo "updated nix/std-Cargo.lock"
