#!/usr/bin/env bash
# Tauri's GTK 0.18 graph cannot select glib 0.20. Require the reviewed
# RUSTSEC-2024-0429 backport until that dependency graph changes.

set -euo pipefail

if (( $# != 0 )); then
  echo "error: check-rustsec-2024-0429.sh takes no arguments" >&2
  exit 2
fi

cd "$(dirname "${BASH_SOURCE[0]}")/.."

metadata=$(mktemp)
trap 'rm -f "$metadata"' EXIT

# cargo-deny 0.20.2 does not advisory-match source-less path patches. This
# Linux-targeted provenance and digest check is the authoritative compensating
# control for RUSTSEC-2024-0429.
cargo metadata \
  --locked \
  --format-version 1 \
  --filter-platform x86_64-unknown-linux-gnu \
  --manifest-path desktop/Cargo.toml \
  >"$metadata"

python3 -I scripts/rustsec_2024_0429.py "$metadata" .
