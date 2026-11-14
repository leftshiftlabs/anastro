#!/usr/bin/env python3
"""Validate and stage an unsigned release without following caller links."""

from __future__ import annotations

import hashlib
import os
import re
import stat
import sys
import unicodedata
from collections.abc import Callable, Iterable
from dataclasses import dataclass

MARKER = "UNSIGNED-SIGNING-INPUT"
CHECKSUMS = "SHA256SUMS"
UKI_LIMIT = 512 << 20
VERITY_LIMIT = 64 << 20
CHECKSUMS_LIMIT = 64 << 10
COPY_BLOCK = 1 << 20


class ReleaseInputError(Exception):
    pass


@dataclass(frozen=True)
class FileSpec:
    name: str
    size: int | None
    maximum: int
    minimum: int = 0
    multiple: int = 1


def _parse_decimal(value: str) -> int:
    if not re.fullmatch(r"0|[1-9][0-9]*", value):
        raise ReleaseInputError
    return int(value)


def _parse_size_limit(value: str) -> int:
    match = re.fullmatch(r"([0-9]+)(?:\.([0-9]+))?([KMGTPE]?)(?:i?B)?", value)
    if match is None:
        raise ReleaseInputError
    fraction = match.group(2) or ""
    denominator = 10 ** len(fraction)
    numerator = int(match.group(1)) * denominator + int(fraction or "0")
    exponent = "KMGTPE".find(match.group(3)) + 1 if match.group(3) else 0
    scaled = numerator * (1024**exponent)
    result = (scaled + denominator - 1) // denominator
    if not 0 < result <= (1 << 63) - 1:
        raise ReleaseInputError
    return result


def release_specs(
    uki_name: str,
    uki_size: int,
    store_name: str,
    store_limit: int,
    verity_name: str,
) -> tuple[FileSpec, ...]:
    names = (MARKER, uki_name, store_name, verity_name, CHECKSUMS)
    if any(
        not name.isascii()
        or not name
        or name in {".", ".."}
        or "/" in name
        or "\0" in name
        for name in names
    ):
        raise ReleaseInputError
    folded = [unicodedata.normalize("NFKC", name).casefold() for name in names]
    if len(set(names)) != len(names) or len(set(folded)) != len(folded):
        raise ReleaseInputError
    uki_match = re.fullmatch(
        r"anastro_([A-Za-z0-9][A-Za-z0-9.+-]{0,127})\.efi", uki_name
    )
    uuid = r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}"
    if uki_match is None:
        raise ReleaseInputError
    version = re.escape(uki_match.group(1))
    if re.fullmatch(rf"anastro_{version}_{uuid}\.store\.raw", store_name) is None:
        raise ReleaseInputError
    if re.fullmatch(rf"anastro_{version}_{uuid}\.verity\.raw", verity_name) is None:
        raise ReleaseInputError
    if not 0 < uki_size <= UKI_LIMIT:
        raise ReleaseInputError
    if store_limit <= 0:
        raise ReleaseInputError
    return (
        FileSpec(MARKER, 0, 0),
        FileSpec(uki_name, uki_size, UKI_LIMIT),
        FileSpec(store_name, None, store_limit, minimum=1),
        FileSpec(verity_name, None, VERITY_LIMIT, minimum=4096, multiple=4096),
        FileSpec(CHECKSUMS, None, CHECKSUMS_LIMIT, minimum=1),
    )


def _same_file(before: os.stat_result, after: os.stat_result) -> bool:
    fields = (
        "st_dev",
        "st_ino",
        "st_mode",
        "st_nlink",
        "st_uid",
        "st_gid",
        "st_size",
        "st_mtime_ns",
        "st_ctime_ns",
    )
    return all(getattr(before, field) == getattr(after, field) for field in fields)


def _write_all(fd: int, data: bytes) -> None:
    view = memoryview(data)
    while view:
        written = os.write(fd, view)
        if written <= 0:
            raise ReleaseInputError
        view = view[written:]


def _copy_fd(
    source_fd: int, destination_fd: int, size: int, capture: bool
) -> tuple[str, bytes | None]:
    digest = hashlib.sha256()
    captured = bytearray() if capture else None
    remaining = size
    zero_block = bytes(COPY_BLOCK)
    while remaining:
        block = os.read(source_fd, min(COPY_BLOCK, remaining))
        if not block:
            raise ReleaseInputError
        digest.update(block)
        if captured is not None:
            captured.extend(block)
        if block == zero_block[: len(block)]:
            os.lseek(destination_fd, len(block), os.SEEK_CUR)
        else:
            _write_all(destination_fd, block)
        remaining -= len(block)
    if os.read(source_fd, 1):
        raise ReleaseInputError
    os.ftruncate(destination_fd, size)
    return digest.hexdigest(), bytes(captured) if captured is not None else None


def _validate_checksums(
    data: bytes, digests: dict[str, str], expected_names: set[str]
) -> None:
    if not data or not data.endswith(b"\n") or b"\0" in data or b"\r" in data:
        raise ReleaseInputError
    found: list[str] = []
    for line in data.splitlines():
        if len(line) < 67 or line[64:66] != b"  ":
            raise ReleaseInputError
        encoded_digest = line[:64]
        if re.fullmatch(rb"[0-9a-f]{64}", encoded_digest) is None:
            raise ReleaseInputError
        try:
            name = line[66:].decode("ascii")
        except UnicodeDecodeError as error:
            raise ReleaseInputError from error
        if name not in expected_names or digests.get(name) != encoded_digest.decode(
            "ascii"
        ):
            raise ReleaseInputError
        found.append(name)
    if found != sorted(expected_names):
        raise ReleaseInputError


def _cleanup_destination(
    destination: os.PathLike[str] | str,
    destination_fd: int | None,
    names: Iterable[str],
) -> None:
    clean = True
    if destination_fd is not None:
        for name in names:
            try:
                os.unlink(name, dir_fd=destination_fd)
            except FileNotFoundError:
                pass
            except OSError:
                clean = False
        os.close(destination_fd)
    if clean:
        try:
            os.rmdir(destination)
        except OSError:
            pass


def copy_release(
    source: os.PathLike[str] | str,
    destination: os.PathLike[str] | str,
    specs: tuple[FileSpec, ...],
    after_open: Callable[[], None] | None = None,
) -> None:
    """Copy a fixed release layout from pinned descriptors.

    after_open exists only for the pathname-swap regression test. The command
    line entry point never supplies it.
    """

    source_fd: int | None = None
    destination_fd: int | None = None
    opened: dict[str, int] = {}
    created_names: list[str] = []
    destination_created = False
    try:
        directory_flags = os.O_RDONLY | os.O_DIRECTORY | os.O_CLOEXEC | os.O_NOFOLLOW
        source_fd = os.open(source, directory_flags)
        directory_before = os.fstat(source_fd)
        if not stat.S_ISDIR(directory_before.st_mode):
            raise ReleaseInputError

        entries = os.listdir(source_fd)
        expected_names = {spec.name for spec in specs}
        folded = [unicodedata.normalize("NFKC", name).casefold() for name in entries]
        if (
            set(entries) != expected_names
            or len(entries) != len(expected_names)
            or len(set(folded)) != len(folded)
        ):
            raise ReleaseInputError

        file_stats: dict[str, os.stat_result] = {}
        file_flags = os.O_RDONLY | os.O_CLOEXEC | os.O_NOFOLLOW | os.O_NONBLOCK
        for spec in specs:
            fd = os.open(spec.name, file_flags, dir_fd=source_fd)
            opened[spec.name] = fd
            metadata = os.fstat(fd)
            if not stat.S_ISREG(metadata.st_mode) or metadata.st_nlink != 1:
                raise ReleaseInputError
            if (
                metadata.st_size < spec.minimum
                or metadata.st_size > spec.maximum
                or metadata.st_size % spec.multiple
                or (spec.size is not None and metadata.st_size != spec.size)
            ):
                raise ReleaseInputError
            file_stats[spec.name] = metadata

        if after_open is not None:
            after_open()

        os.mkdir(destination, 0o700)
        destination_created = True
        destination_fd = os.open(destination, directory_flags)
        digests: dict[str, str] = {}
        checksums_data: bytes | None = None
        for spec in specs:
            destination_file = os.open(
                spec.name,
                os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_CLOEXEC | os.O_NOFOLLOW,
                0o600,
                dir_fd=destination_fd,
            )
            created_names.append(spec.name)
            try:
                digest, captured = _copy_fd(
                    opened[spec.name],
                    destination_file,
                    file_stats[spec.name].st_size,
                    spec.name == CHECKSUMS,
                )
                os.fsync(destination_file)
            finally:
                os.close(destination_file)
            digests[spec.name] = digest
            if captured is not None:
                checksums_data = captured

        _validate_checksums(
            checksums_data or b"", digests, expected_names - {CHECKSUMS}
        )

        if (
            not _same_file(directory_before, os.fstat(source_fd))
            or set(os.listdir(source_fd)) != expected_names
        ):
            raise ReleaseInputError
        check_source_fd = os.open(source, directory_flags)
        try:
            if not _same_file(directory_before, os.fstat(check_source_fd)):
                raise ReleaseInputError
        finally:
            os.close(check_source_fd)
        for spec in specs:
            if not _same_file(file_stats[spec.name], os.fstat(opened[spec.name])):
                raise ReleaseInputError
            check_fd = os.open(spec.name, file_flags, dir_fd=source_fd)
            try:
                if not _same_file(file_stats[spec.name], os.fstat(check_fd)):
                    raise ReleaseInputError
            finally:
                os.close(check_fd)
        os.fsync(destination_fd)
    except (OSError, ReleaseInputError, UnicodeError, ValueError) as error:
        if destination_created:
            _cleanup_destination(destination, destination_fd, created_names)
            destination_fd = None
        raise ReleaseInputError from error
    finally:
        if destination_fd is not None:
            os.close(destination_fd)
        for fd in opened.values():
            os.close(fd)
        if source_fd is not None:
            os.close(source_fd)


def main(argv: list[str]) -> int:
    if len(argv) != 8:
        print(
            "usage: secureboot-release-input SOURCE DEST UKI UKI_SIZE STORE STORE_LIMIT VERITY",
            file=sys.stderr,
        )
        return 2
    try:
        (
            _,
            source,
            destination,
            uki_name,
            uki_size,
            store_name,
            store_limit,
            verity_name,
        ) = argv
        specs = release_specs(
            uki_name,
            _parse_decimal(uki_size),
            store_name,
            _parse_size_limit(store_limit),
            verity_name,
        )
        copy_release(source, destination, specs)
    except ReleaseInputError:
        print("unsigned release failed structural validation", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
