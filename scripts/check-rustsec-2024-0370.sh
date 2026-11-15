#!/usr/bin/env bash
# RUSTSEC-2024-0370 covers every proc-macro-error release. Keep it out of
# both Cargo workspaces while Tauri 2 still resolves the GTK 0.18 macro stack.

set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")/.."

metadata_dir=$(mktemp -d)
trap 'rm -rf "$metadata_dir"' EXIT

for manifest in Cargo.toml desktop/Cargo.toml; do
  metadata="$metadata_dir/${manifest//\//-}.json"
  cargo metadata --locked --format-version 1 --manifest-path "$manifest" >"$metadata"

  python3 -I - "$manifest" "$metadata" <<'PY'
import json
from pathlib import Path
import sys

manifest, metadata_path = sys.argv[1:]
with open(metadata_path, encoding="utf-8") as metadata_file:
    packages = json.load(metadata_file)["packages"]

affected = [package for package in packages if package["name"] == "proc-macro-error"]
if affected:
    for package in affected:
        source = package["source"] or package["manifest_path"]
        print(
            f"error: {manifest} resolves RUSTSEC-2024-0370 package "
            f"proc-macro-error {package['version']} from {source}",
            file=sys.stderr,
        )
    raise SystemExit(1)

if manifest == "desktop/Cargo.toml":
    expected = {
        "glib-macros": Path("third_party/gtk3-macros/glib-macros-0.18.5/Cargo.toml"),
        "gtk3-macros": Path("third_party/gtk3-macros/gtk3-macros-0.18.2/Cargo.toml"),
    }
    for name, expected_manifest in expected.items():
        patched = [package for package in packages if package["name"] == name]
        if len(patched) != 1 or Path(patched[0]["manifest_path"]).resolve() != expected_manifest.resolve():
            print(
                f"error: {manifest} no longer resolves the reviewed {name} patch; "
                "review or remove this check",
                file=sys.stderr,
            )
            raise SystemExit(1)

print(f"{manifest}: RUSTSEC-2024-0370 dependency absent")
PY
done
