#!/bin/sh
# Cross-build for Raspberry Pi (aarch64, glibc 2.36 = Debian Trixie baseline).
set -eu
cd "$(dirname "$0")"
export CARGO_TARGET_DIR="$PWD/target"  # override any global target dir
cargo zigbuild --release --target aarch64-unknown-linux-gnu.2.36
file target/aarch64-unknown-linux-gnu/release/ambilight
