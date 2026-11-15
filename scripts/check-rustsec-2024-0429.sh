#!/usr/bin/env bash
# Tauri's GTK 0.18 graph cannot select glib 0.20. Require the reviewed
# RUSTSEC-2024-0429 backport until that dependency graph changes.

set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")/.."

metadata=$(mktemp)
trap 'rm -f "$metadata"' EXIT

cargo metadata --locked --format-version 1 --manifest-path desktop/Cargo.toml >"$metadata"

python3 - "$metadata" <<'PY'
import hashlib
import json
from pathlib import Path
import sys

metadata_path = sys.argv[1]
repo = Path.cwd().resolve()
vendor = repo / "third_party/glib-0.18.5"
expected_manifest = (vendor / "Cargo.toml").resolve()
expected_tree_sha256 = "0e478064827503efad99177c62ded6c541fe9c58dbaffc1bd528e4141442cd46"

with open(metadata_path, encoding="utf-8") as metadata_file:
    metadata = json.load(metadata_file)

packages = metadata["packages"]
glib = [package for package in packages if package["name"] == "glib"]
if len(glib) != 1:
    print(
        f"error: desktop/Cargo.toml resolves {len(glib)} glib packages; "
        "review or remove the RUSTSEC-2024-0429 backport",
        file=sys.stderr,
    )
    raise SystemExit(1)

glib = glib[0]
actual_manifest = Path(glib["manifest_path"]).resolve()
if glib["version"] != "0.18.5" or actual_manifest != expected_manifest:
    print(
        "error: desktop/Cargo.toml no longer resolves the reviewed glib "
        f"0.18.5 path patch: {glib['version']} at {actual_manifest}",
        file=sys.stderr,
    )
    raise SystemExit(1)

nodes = {node["id"]: node for node in metadata["resolve"]["nodes"]}
desktop = next(package for package in packages if package["name"] == "anastro-desktop")
pending = [desktop["id"]]
visited = set()
while pending:
    package_id = pending.pop()
    if package_id in visited:
        continue
    visited.add(package_id)
    for dependency in nodes[package_id]["deps"]:
        if any(kind["kind"] != "dev" for kind in dependency["dep_kinds"]):
            pending.append(dependency["pkg"])

if glib["id"] not in visited:
    print(
        "error: the desktop non-test graph no longer reaches glib 0.18.5; "
        "remove or re-review the RUSTSEC-2024-0429 backport",
        file=sys.stderr,
    )
    raise SystemExit(1)

tree = hashlib.sha256()
for path in sorted(path for path in vendor.rglob("*") if path.is_file()):
    relative = path.relative_to(vendor).as_posix().encode()
    tree.update(relative)
    tree.update(b"\0")
    tree.update(path.read_bytes())
    tree.update(b"\0")

actual_tree_sha256 = tree.hexdigest()
if actual_tree_sha256 != expected_tree_sha256:
    print(
        "error: third_party/glib-0.18.5 differs from the reviewed "
        f"RUSTSEC-2024-0429 backport: {actual_tree_sha256}",
        file=sys.stderr,
    )
    raise SystemExit(1)

print("desktop/Cargo.toml: reviewed RUSTSEC-2024-0429 backport active")
PY
