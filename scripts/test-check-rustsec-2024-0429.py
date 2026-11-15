#!/usr/bin/env python3
"""Negative regression tests for the RUSTSEC-2024-0429 gate."""

import importlib.util
import json
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest


REPO = Path(__file__).resolve().parent.parent
CHECKER_PATH = REPO / "scripts/rustsec_2024_0429.py"
SPEC = importlib.util.spec_from_file_location("rustsec_2024_0429", CHECKER_PATH)
CHECKER = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(CHECKER)


def package(package_id, name, version, manifest_path, source=None):
    return {
        "id": package_id,
        "name": name,
        "version": version,
        "source": source,
        "manifest_path": str(manifest_path),
    }


def dependency(package_id):
    return {
        "name": "glib",
        "pkg": package_id,
        "dep_kinds": [{"kind": None, "target": None}],
    }


def metadata_for(repo, root_deps, extra_packages=None, extra_nodes=None):
    root_id = "desktop-root"
    glib_id = "reviewed-glib"
    packages = [
        package(root_id, "anastro-desktop", "0.1.0", repo / "desktop/Cargo.toml"),
        package(
            glib_id,
            "glib",
            "0.18.5",
            repo / "third_party/glib-0.18.5/Cargo.toml",
        ),
    ]
    nodes = [
        {"id": root_id, "deps": root_deps},
        {"id": glib_id, "deps": []},
    ]
    packages.extend(extra_packages or [])
    nodes.extend(extra_nodes or [])
    return {"packages": packages, "resolve": {"root": root_id, "nodes": nodes}}


class Rustsec20240429GateTest(unittest.TestCase):
    def assert_gate_error(self, metadata, repo, message):
        with self.assertRaisesRegex(CHECKER.GateError, message):
            CHECKER.check_gate(metadata, repo)

    def test_resolve_root_wins_over_anastro_desktop_name_collision(self):
        dummy_id = "dummy-name-collision"
        glib_id = "reviewed-glib"
        dummy = package(
            dummy_id,
            "anastro-desktop",
            "999.0.0",
            REPO / "dummy/Cargo.toml",
        )
        metadata = metadata_for(
            REPO,
            [],
            extra_packages=[dummy],
            extra_nodes=[{"id": dummy_id, "deps": [dependency(glib_id)]}],
        )
        metadata["packages"].insert(0, metadata["packages"].pop())

        self.assert_gate_error(metadata, REPO, "Linux desktop non-test graph does not reach")

    def test_linux_metadata_rejects_inactive_target_only_glib(self):
        with tempfile.TemporaryDirectory(prefix="rustsec-2024-0429-target-") as temp:
            repo = Path(temp)
            (repo / "desktop/src").mkdir(parents=True)
            (repo / "third_party/glib-0.18.5/src").mkdir(parents=True)
            (repo / "desktop/src/lib.rs").write_text("", encoding="utf-8")
            (repo / "desktop/Cargo.toml").write_text(
                """[package]
name = "anastro-desktop"
version = "0.1.0"
edition = "2021"

[workspace]

[target.'cfg(windows)'.dependencies]
glib = { path = "../third_party/glib-0.18.5" }
""",
                encoding="utf-8",
            )
            (repo / "third_party/glib-0.18.5/Cargo.toml").write_text(
                """[package]
name = "glib"
version = "0.18.5"
edition = "2021"

[lib]
path = "src/lib.rs"
""",
                encoding="utf-8",
            )
            (repo / "third_party/glib-0.18.5/src/lib.rs").write_text("", encoding="utf-8")

            result = subprocess.run(
                [
                    "cargo",
                    "metadata",
                    "--format-version",
                    "1",
                    "--filter-platform",
                    "x86_64-unknown-linux-gnu",
                    "--manifest-path",
                    str(repo / "desktop/Cargo.toml"),
                ],
                check=False,
                capture_output=True,
                text=True,
            )
            self.assertEqual(result.returncode, 0, result.stderr)
            metadata = json.loads(result.stdout)
            self.assertNotIn("glib", [item["name"] for item in metadata["packages"]])

            self.assert_gate_error(metadata, repo, "resolves 0 glib packages")

    def test_rejects_untouched_vulnerable_archive_or_path_source(self):
        archive_metadata = metadata_for(REPO, [dependency("reviewed-glib")])
        archive_glib = next(
            item for item in archive_metadata["packages"] if item["name"] == "glib"
        )
        archive_glib["source"] = "registry+https://github.com/rust-lang/crates.io-index"
        archive_glib["manifest_path"] = "/cargo/registry/src/glib-0.18.5/Cargo.toml"
        self.assert_gate_error(archive_metadata, REPO, "reviewed source-less glib")

        with tempfile.TemporaryDirectory(prefix="rustsec-2024-0429-vulnerable-") as temp:
            repo = Path(temp)
            (repo / "desktop").mkdir()
            (repo / "desktop/Cargo.toml").write_text("", encoding="utf-8")
            vendor = repo / "third_party/glib-0.18.5"
            shutil.copytree(REPO / "third_party/glib-0.18.5", vendor)
            source_path = vendor / "src/variant_iter.rs"
            source = source_path.read_text(encoding="utf-8")
            source = source.replace(
                "let mut p: *mut libc::c_char = std::ptr::null_mut();",
                "let p: *mut libc::c_char = std::ptr::null_mut();",
                1,
            ).replace("                &mut p,", "                &p,", 1)
            source_path.write_text(source, encoding="utf-8")

            path_metadata = metadata_for(repo, [dependency("reviewed-glib")])
            self.assert_gate_error(path_metadata, repo, "exact two-line RUSTSEC-2024-0429")


if __name__ == "__main__":
    unittest.main()
