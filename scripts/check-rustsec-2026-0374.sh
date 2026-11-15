#!/usr/bin/env bash
# RUSTSEC-2026-0374 covers every basic-toml release. Keep it out of both
# Cargo workspaces while age still pulls i18n-config through its macro stack.

set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")/.."

metadata_dir=$(mktemp -d)
trap 'rm -rf "$metadata_dir"' EXIT

for manifest in Cargo.toml desktop/Cargo.toml; do
  metadata="$metadata_dir/${manifest//\//-}.json"
  cargo metadata --locked --format-version 1 --manifest-path "$manifest" >"$metadata"

  python3 -I - "$manifest" "$metadata" <<'PY'
import json
import sys

manifest, metadata_path = sys.argv[1:]
with open(metadata_path, encoding="utf-8") as metadata_file:
    packages = json.load(metadata_file)["packages"]

affected = [package for package in packages if package["name"] == "basic-toml"]
if affected:
    for package in affected:
        source = package["source"] or package["manifest_path"]
        print(
            f"error: {manifest} resolves RUSTSEC-2026-0374 package "
            f"basic-toml {package['version']} from {source}",
            file=sys.stderr,
        )
    raise SystemExit(1)

if not any(package["name"] == "i18n-config" for package in packages):
    print(f"error: {manifest} no longer resolves i18n-config; review or remove this check", file=sys.stderr)
    raise SystemExit(1)

print(f"{manifest}: RUSTSEC-2026-0374 dependency absent")
PY
done
