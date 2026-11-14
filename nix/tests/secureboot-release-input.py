#!/usr/bin/env python3

from __future__ import annotations

import hashlib
import importlib.util
import os
import stat
import subprocess
import sys
import tempfile
from pathlib import Path

HELPER = (
    Path(sys.argv[1])
    if len(sys.argv) == 2
    else Path(__file__).parents[1] / "secureboot-release-input.py"
)
module_spec = importlib.util.spec_from_file_location("secureboot_release_input", HELPER)
assert module_spec is not None and module_spec.loader is not None
release_input = importlib.util.module_from_spec(module_spec)
sys.modules[module_spec.name] = release_input
module_spec.loader.exec_module(release_input)

UKI = "anastro_1.efi"
STORE = "anastro_1_11111111-2222-3333-4444-555555555555.store.raw"
VERITY = "anastro_1_aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee.verity.raw"
SAFE_STORE = b"ordinary-store-artifact\n" * 8
SAFE_VERITY = (b"ordinary-verity-artifact\n" * 171)[:4096].ljust(4096, b"\0")
STORE_SENTINEL = b"PRIVATE-DB-KEY-SENTINEL\n".ljust(len(SAFE_STORE), b"!")
VERITY_SENTINEL = b"PRIVATE-PCR-KEY-SENTINEL\n".ljust(len(SAFE_VERITY), b"!")
PAYLOADS = {
    "UNSIGNED-SIGNING-INPUT": b"",
    UKI: b"MZ harmless unsigned UKI fixture\n",
    STORE: SAFE_STORE,
    VERITY: SAFE_VERITY,
}


def write_checksums(directory: Path) -> None:
    lines = []
    for name in sorted(PAYLOADS):
        digest = hashlib.sha256((directory / name).read_bytes()).hexdigest()
        lines.append(f"{digest}  {name}\n")
    (directory / "SHA256SUMS").write_text("".join(lines), encoding="ascii")


def make_release(directory: Path) -> None:
    directory.mkdir()
    for name, data in PAYLOADS.items():
        (directory / name).write_bytes(data)
    write_checksums(directory)


def command(source: Path, output: Path, store_limit: str = "3G") -> list[str]:
    return [
        sys.executable,
        str(HELPER),
        str(source),
        str(output),
        UKI,
        str(len(PAYLOADS[UKI])),
        STORE,
        store_limit,
        VERITY,
    ]


def assert_no_sentinel(path: Path) -> None:
    if not path.exists():
        return
    for entry in path.iterdir():
        if entry.is_file() and not entry.is_symlink():
            data = entry.read_bytes()
            assert STORE_SENTINEL not in data
            assert VERITY_SENTINEL not in data


def expect_failure(source: Path, output: Path, store_limit: str = "3G") -> None:
    result = subprocess.run(
        command(source, output, store_limit), check=False, capture_output=True
    )
    assert result.returncode == 1, result
    combined = result.stdout + result.stderr
    assert STORE_SENTINEL not in combined
    assert VERITY_SENTINEL not in combined
    assert b"db.key" not in combined
    assert b"tpm2-pcr-private-key.pem" not in combined
    assert not output.exists()
    assert_no_sentinel(output)


def test_valid_release(root: Path) -> None:
    source = root / "valid"
    output = root / "valid-output"
    make_release(source)
    subprocess.run(command(source, output), check=True, capture_output=True)
    assert {entry.name for entry in output.iterdir()} == set(PAYLOADS) | {"SHA256SUMS"}
    for entry in output.iterdir():
        metadata = entry.lstat()
        assert stat.S_ISREG(metadata.st_mode)
        assert metadata.st_nlink == 1
        assert entry.read_bytes() == (source / entry.name).read_bytes()


def test_link_attacks(root: Path) -> None:
    for kind, name, sentinel in (
        ("symlink", STORE, STORE_SENTINEL),
        ("symlink", VERITY, VERITY_SENTINEL),
        ("hardlink", STORE, STORE_SENTINEL),
        ("hardlink", VERITY, VERITY_SENTINEL),
    ):
        source = root / f"{kind}-{name.rsplit('.', 2)[-2]}"
        output = root / f"{source.name}-output"
        make_release(source)
        key_name = "db.key" if name == STORE else "tpm2-pcr-private-key.pem"
        target = root / f"{source.name}-{key_name}"
        target.write_bytes(sentinel)
        (source / name).unlink()
        if kind == "symlink":
            (source / name).symlink_to(target)
        else:
            os.link(target, source / name)
        write_checksums(source)
        expect_failure(source, output)


def test_layout_and_size_rejections(root: Path) -> None:
    nested = root / "nested"
    make_release(nested)
    (nested / "archive").mkdir()
    (nested / "archive" / "db.key").write_bytes(STORE_SENTINEL)
    expect_failure(nested, root / "nested-output")

    case_variant = root / "case-variant"
    make_release(case_variant)
    (case_variant / STORE).rename(case_variant / STORE.upper())
    expect_failure(case_variant, root / "case-variant-output")

    oversized = root / "oversized"
    make_release(oversized)
    expect_failure(oversized, root / "oversized-output", str(len(SAFE_STORE) - 1))

    fifo = root / "fifo"
    make_release(fifo)
    (fifo / VERITY).unlink()
    os.mkfifo(fifo / VERITY)
    expect_failure(fifo, root / "fifo-output")


def test_pathname_swap(root: Path) -> None:
    source = root / "swap"
    output = root / "swap-output"
    make_release(source)
    target = root / "swap-tpm2-pcr-private-key.pem"
    target.write_bytes(STORE_SENTINEL)

    specs = release_input.release_specs(
        UKI,
        len(PAYLOADS[UKI]),
        STORE,
        3 << 30,
        VERITY,
    )

    def swap() -> None:
        (source / STORE).rename(source / f"{STORE}.displaced")
        (source / STORE).symlink_to(target)

    try:
        release_input.copy_release(source, output, specs, after_open=swap)
    except release_input.ReleaseInputError:
        pass
    else:
        raise AssertionError("pathname swap was accepted")
    assert not output.exists()
    assert_no_sentinel(output)

    source = root / "root-swap"
    displaced = root / "root-swap-displaced"
    replacement = root / "root-swap-replacement"
    output = root / "root-swap-output"
    make_release(source)
    make_release(replacement)
    (replacement / STORE).unlink()
    (replacement / STORE).symlink_to(target)
    write_checksums(replacement)

    def swap_root() -> None:
        source.rename(displaced)
        replacement.rename(source)

    try:
        release_input.copy_release(source, output, specs, after_open=swap_root)
    except release_input.ReleaseInputError:
        pass
    else:
        raise AssertionError("release directory swap was accepted")
    assert not output.exists()
    assert_no_sentinel(output)


def main() -> None:
    with tempfile.TemporaryDirectory(prefix="anastro-release-input-") as temporary:
        root = Path(temporary)
        test_valid_release(root)
        test_link_attacks(root)
        test_layout_and_size_rejections(root)
        test_pathname_swap(root)
    print("secure boot release input validation tests passed")


if __name__ == "__main__":
    main()
