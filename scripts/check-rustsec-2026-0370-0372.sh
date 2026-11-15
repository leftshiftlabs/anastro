#!/usr/bin/env bash
# RUSTSEC-2026-0370 through -0372 cover every standalone zvariant,
# zbus_names and zvariant_derive release. zbus 6 provides all three APIs.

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

advisories = {
    "zvariant": "RUSTSEC-2026-0370",
    "zbus_names": "RUSTSEC-2026-0371",
    "zvariant_derive": "RUSTSEC-2026-0372",
}
affected = [package for package in packages if package["name"] in advisories]
if affected:
    for package in affected:
        source = package["source"] or package["manifest_path"]
        print(
            f"error: {manifest} resolves {advisories[package['name']]} package "
            f"{package['name']} {package['version']} from {source}",
            file=sys.stderr,
        )
    raise SystemExit(1)

if manifest == "desktop/Cargo.toml":
    zbus_versions = [package["version"] for package in packages if package["name"] == "zbus"]
    if not zbus_versions or any(int(version.split(".", 1)[0]) < 6 for version in zbus_versions):
        print(
            f"error: {manifest} must resolve only zbus 6 or newer; found {zbus_versions or 'none'}",
            file=sys.stderr,
        )
        raise SystemExit(1)

print(f"{manifest}: RUSTSEC-2026-0370 through -0372 dependencies absent")
PY
done
