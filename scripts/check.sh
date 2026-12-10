#!/usr/bin/env bash
# Full local verification gate: formatting, lints, Rust tests, Python verifier.
set -euo pipefail
cd "$(dirname "$0")/.."

# rustup from Homebrew may not put cargo on PATH; fall back to the toolchain dir.
if ! command -v cargo >/dev/null 2>&1; then
  for tc in "$HOME"/.rustup/toolchains/stable-*/bin; do
    [ -x "$tc/cargo" ] && export PATH="$tc:$PATH" && break
  done
fi

echo "==> cargo fmt --check";  cargo fmt --all -- --check
echo "==> cargo clippy";       cargo clippy --workspace --all-targets -- -D warnings
echo "==> cargo test";         cargo test --workspace
echo "==> cargo build";        cargo build
echo "==> python verifier";    python3 -m unittest discover -s verification -v
echo "ALL CHECKS PASSED"
