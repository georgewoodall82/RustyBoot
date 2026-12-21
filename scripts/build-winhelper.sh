#!/usr/bin/env bash
# Rebuild assets/rbmount.exe (the helper that attaches the ISO inside Windows Setup).
# Needs: rustup target add x86_64-pc-windows-msvc, and lld-link (lld) on PATH.
set -euo pipefail
cd "$(dirname "$0")/../crates/winhelper"
cargo build --release
cp target/x86_64-pc-windows-msvc/release/rbmount.exe ../../assets/rbmount.exe
ls -l ../../assets/rbmount.exe
