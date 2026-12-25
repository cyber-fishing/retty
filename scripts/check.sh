#!/usr/bin/env bash
# Unified local and daily CI verification gate for Retty.
set -euo pipefail
cd "$(dirname "$0")/.."

cargo fmt --all -- --check
python3 -I -m unittest discover -s scripts -p 'test_*.py' -v
python3 -I scripts/file-lines-ratchet.py --baseline .ci/file-lines-baseline.json --root .
python3 -I scripts/check_skill_version.py
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo check -p retty-daemon -p retty-net-helper --locked --target x86_64-unknown-linux-musl
cargo test --workspace --locked -- --test-threads=1
python3 -I scripts/check_skill_version.py --cargo-check-cli
