#!/usr/bin/env bash
# Check the canonical RPC declarations and deliberately invalid contracts.
# No running daemon, Atomic CLI binary, Python, or system protoc is needed.
# This is a descriptor gate, not a live endpoint/authorization smoke test.
set -euo pipefail

HARNESS_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$HARNESS_DIR/../.." && pwd)"

# Resolve the repository's pinned Rust toolchain even when called elsewhere.
cd "$REPO_ROOT"
exec cargo test --locked -p libatomic --test contract_test -- --nocapture
