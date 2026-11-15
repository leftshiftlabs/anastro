#!/usr/bin/env python3
"""Verify the reviewed RUSTSEC-2024-0429 glib backport."""

import hashlib
import json
from pathlib import Path
import sys


EXPECTED_VERSION = "0.18.5"
EXPECTED_TREE_SHA256 = "0e478064827503efad99177c62ded6c541fe9c58dbaffc1bd528e4141442cd46"


class GateError(Exception):
    """The reviewed backport is absent, inactive, or changed."""


def _package_index(packages):
    by_id = {}
    for package in packages:
        package_id = package.get("id")
        if not package_id or package_id in by_id:
            raise GateError("cargo metadata contains a missing or duplicate package id")
        by_id[package_id] = package
    return by_id


def _node_index(nodes):
    by_id = {}
    for node in nodes:
        package_id = node.get("id")
        if not package_id or package_id in by_id:
            raise GateError("cargo metadata contains a missing or duplicate resolve node id")
        by_id[package_id] = node
    return by_id


def _resolved_non_test_packages(resolve_root, nodes):
    pending = [resolve_root]
    visited = set()
    while pending:
        package_id = pending.pop()
        if package_id in visited:
            continue
        node = nodes.get(package_id)
        if node is None:
            raise GateError(f"cargo metadata has no resolve node for {package_id}")
        visited.add(package_id)
        for dependency in node.get("deps", []):
            dep_kinds = dependency.get("dep_kinds")
            if not isinstance(dep_kinds, list) or not dep_kinds:
                raise GateError(
                    f"cargo metadata has no dependency kinds for {package_id} -> "
                    f"{dependency.get('pkg')}"
                )
            if any(dep_kind.get("kind") != "dev" for dep_kind in dep_kinds):
                dependency_id = dependency.get("pkg")
                if not dependency_id:
                    raise GateError(f"cargo metadata has a dependency without an id for {package_id}")
                pending.append(dependency_id)
    return visited


def _verify_official_patch(source_path):
    try:
        source = source_path.read_bytes()
    except OSError as error:
        raise GateError(f"cannot read reviewed glib source {source_path}: {error}") from error

    patched_lines = (
        b"            let mut p: *mut libc::c_char = std::ptr::null_mut();\n",
        b"                &mut p,\n",
    )
    vulnerable_lines = (
        b"            let p: *mut libc::c_char = std::ptr::null_mut();\n",
        b"                &p,\n",
    )
    if any(source.count(line) != 1 for line in patched_lines) or any(
        line in source for line in vulnerable_lines
    ):
        raise GateError(
            "third_party/glib-0.18.5 does not contain the exact two-line "
            "RUSTSEC-2024-0429 upstream patch"
        )


def _tree_sha256(vendor):
    tree = hashlib.sha256()
    for path in sorted(path for path in vendor.rglob("*") if path.is_file()):
        relative = path.relative_to(vendor).as_posix().encode()
        tree.update(relative)
        tree.update(b"\0")
        tree.update(path.read_bytes())
        tree.update(b"\0")
    return tree.hexdigest()


def check_gate(metadata, repo):
    repo = Path(repo).resolve()
    vendor = repo / "third_party/glib-0.18.5"
    expected_manifest = (vendor / "Cargo.toml").resolve()
    expected_root_manifest = (repo / "desktop/Cargo.toml").resolve()

    packages = metadata.get("packages")
    resolve = metadata.get("resolve")
    if not isinstance(packages, list) or not isinstance(resolve, dict):
        raise GateError("cargo metadata is missing packages or the resolve graph")

    packages_by_id = _package_index(packages)
    resolve_root = resolve.get("root")
    if not resolve_root or resolve_root not in packages_by_id:
        raise GateError("cargo metadata resolve.root is missing or unknown")

    root = packages_by_id[resolve_root]
    try:
        root_manifest = Path(root["manifest_path"]).resolve()
    except (KeyError, TypeError) as error:
        raise GateError("cargo metadata resolve.root has no manifest path") from error
    if root.get("name") != "anastro-desktop" or root_manifest != expected_root_manifest:
        raise GateError(
            "cargo metadata resolve.root is not desktop/Cargo.toml: "
            f"{root.get('name')} at {root_manifest}"
        )

    glib_packages = [package for package in packages if package.get("name") == "glib"]
    if len(glib_packages) != 1:
        raise GateError(
            f"desktop/Cargo.toml resolves {len(glib_packages)} glib packages; "
            "review or remove the RUSTSEC-2024-0429 backport"
        )

    glib = glib_packages[0]
    try:
        actual_manifest = Path(glib["manifest_path"]).resolve()
    except (KeyError, TypeError) as error:
        raise GateError("resolved glib package has no manifest path") from error
    if (
        glib.get("version") != EXPECTED_VERSION
        or glib.get("source") is not None
        or actual_manifest != expected_manifest
    ):
        source = glib.get("source") or actual_manifest
        raise GateError(
            "desktop/Cargo.toml no longer resolves the reviewed source-less glib "
            f"{EXPECTED_VERSION} path patch: {glib.get('version')} from {source}"
        )

    nodes = resolve.get("nodes")
    if not isinstance(nodes, list):
        raise GateError("cargo metadata resolve graph has no nodes")
    visited = _resolved_non_test_packages(resolve_root, _node_index(nodes))
    if glib.get("id") not in visited:
        raise GateError(
            "the Linux desktop non-test graph does not reach the reviewed glib "
            "0.18.5 path patch; remove or re-review the RUSTSEC-2024-0429 backport"
        )

    _verify_official_patch(vendor / "src/variant_iter.rs")

    actual_tree_sha256 = _tree_sha256(vendor)
    if actual_tree_sha256 != EXPECTED_TREE_SHA256:
        raise GateError(
            "third_party/glib-0.18.5 differs from the reviewed "
            f"RUSTSEC-2024-0429 backport: {actual_tree_sha256}"
        )


def main(argv):
    if len(argv) != 3:
        print(f"usage: {argv[0]} METADATA_JSON REPOSITORY", file=sys.stderr)
        return 2

    try:
        with open(argv[1], encoding="utf-8") as metadata_file:
            metadata = json.load(metadata_file)
        check_gate(metadata, argv[2])
    except (GateError, OSError, ValueError) as error:
        print(f"error: {error}", file=sys.stderr)
        return 1

    print(
        "desktop/Cargo.toml: RUSTSEC-2024-0429 mitigated by the reviewed "
        "glib 0.18.5 backport"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
