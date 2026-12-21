#!/usr/bin/env bash
# Rebuild assets/rbloop (the tiny helper the boot menu adds to some initrds).
set -euo pipefail
cd "$(dirname "$0")/../crates/loophelper"
cargo build --release
cp target/x86_64-unknown-linux-gnu/release/rbloop ../../assets/rbloop
ls -l ../../assets/rbloop
