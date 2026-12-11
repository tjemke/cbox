#!/usr/bin/env bash
# Type-check vz-launch for macOS on Apple silicon, from Linux. Nothing links
# or runs: linking needs Apple's SDK, and running needs a Mac and a binary
# signed with com.apple.security.virtualization.
#
# nixpkgs' rustc has no std for aarch64-apple-darwin, so this fetches a
# rustup toolchain that has one into $WORK (default ~/vz-launch-check,
# about 750 MB).
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
WORK=${WORK:-$HOME/vz-launch-check}
export RUSTUP_HOME=$WORK/rustup CARGO_HOME=$WORK/cargo
# rustup's proxies first, or cargo runs whichever rustc is on PATH.
PATH=$(nix build --no-link --print-out-paths nixpkgs#rustup)/bin:$PATH
rustup toolchain install stable --profile minimal --target aarch64-apple-darwin
cargo +stable check --manifest-path "$here/Cargo.toml" --locked \
  --target aarch64-apple-darwin --target-dir "$WORK/target"
