#!/usr/bin/env bash
# RUSTSEC-2026-0215 covers every smallstr release. Keep it out of both
# Cargo workspaces while yrs uses the reviewed local replacement.

set -euo pipefail

repo_root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
cd "$repo_root"

metadata_dir=$(mktemp -d)
trap 'rm -rf "$metadata_dir"' EXIT

for manifest in Cargo.toml desktop/Cargo.toml; do
  metadata="$metadata_dir/${manifest//\//-}.json"
  cargo metadata --locked --format-version 1 --manifest-path "$manifest" >"$metadata"

  python3 -I - "$repo_root" "$manifest" "$metadata" <<'PY'
import json
from pathlib import Path
import sys

repo_root, manifest, metadata_path = sys.argv[1:]
with open(metadata_path, encoding="utf-8") as metadata_file:
    packages = json.load(metadata_file)["packages"]

affected = [package for package in packages if package["name"] == "smallstr"]
if affected:
    for package in affected:
        source = package["source"] or package["manifest_path"]
        print(
            f"error: {manifest} resolves RUSTSEC-2026-0215 package "
            f"smallstr {package['version']} from {source}",
            file=sys.stderr,
        )
    raise SystemExit(1)

yrs = [package for package in packages if package["name"] == "yrs"]
expected = (Path(repo_root) / "third_party/yrs/Cargo.toml").resolve()
if len(yrs) != 1 or Path(yrs[0]["manifest_path"]).resolve() != expected:
    sources = [package["source"] or package["manifest_path"] for package in yrs]
    print(
        f"error: {manifest} must resolve exactly the reviewed local yrs patch at "
        f"{expected}; found {sources}",
        file=sys.stderr,
    )
    raise SystemExit(1)

print(f"{manifest}: RUSTSEC-2026-0215 dependency absent; yrs uses {expected}")
PY
done
