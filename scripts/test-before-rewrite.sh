#!/usr/bin/env bash
# Reproduce the historical renderer checks against the exact pre-rewrite
# revision in a clean tree. Its ignored live tests must never run.
set -euo pipefail
cd "$(dirname "$0")/.."
before=4e59c11a79a61dc7f2439f33128fdbfe42fd1a05
workspace=$(mktemp -d)
trap 'rm -rf -- "$workspace"' EXIT
git archive "$before" | tar -x -C "$workspace"
export CARGO_TARGET_DIR="$PWD/target/before-rewrite"
export PIXIV_MANAGER_CONFIG_DIR="$workspace/disposable"
mkdir -p "$PIXIV_MANAGER_CONFIG_DIR"
cd "$workspace"
cargo test --locked --workspace --offline
