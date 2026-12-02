#!/usr/bin/env bash
# One-command developer setup: checks tools and runs the test suite.
set -euo pipefail
cd "$(dirname "$0")/.."
command -v cargo >/dev/null || { echo "Install Rust from https://rustup.rs first." >&2; exit 1; }
rustup show active-toolchain >/dev/null 2>&1 || rustup toolchain install   # pinned by rust-toolchain.toml
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
python3 scripts/check-openapi.py
if [ "$(uname)" = Darwin ] && command -v swift >/dev/null; then
  (cd apps/macos && swift test)
  echo "Build the app with: scripts/build-macos.sh"
fi
echo "All checks passed."
