#!/usr/bin/env bash
# RUSTSEC-2024-0436 covers every paste release. Keep paste out of both Cargo
# workspaces after netwatch's Linux/Android netlink stack moved to 0.9.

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

affected = [package for package in packages if package["name"] == "paste"]
if affected:
    for package in affected:
        source = package["source"] or package["manifest_path"]
        print(
            f"error: {manifest} resolves RUSTSEC-2024-0436 package "
            f"paste {package['version']} from {source}",
            file=sys.stderr,
        )
    raise SystemExit(1)

netwatch = [package for package in packages if package["name"] == "netwatch"]
if len(netwatch) != 1:
    print(
        f"error: {manifest} resolved {len(netwatch)} netwatch packages; "
        "review or remove this check",
        file=sys.stderr,
    )
    raise SystemExit(1)

print(f"{manifest}: RUSTSEC-2024-0436 dependency absent")
PY
done
