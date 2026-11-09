"""Validate a local operations fixture source root and read back its SHA record."""

from __future__ import annotations

import hashlib
import os
import re
import stat
from collections.abc import Callable
from dataclasses import dataclass
from pathlib import Path
from typing import TypeVar


MAX_SOURCE_FILES = 32
MAX_SOURCE_FILE_BYTES = 1 << 20
MAX_RECORD_BYTES = 72
_SHA256_RECORD = re.compile(rb"sha256:([0-9a-f]{64})\n\Z")
_SOURCE_PREFIXES = ("local_operations_", "test_local_operations_")
_T = TypeVar("_T")


class FixedRootError(ValueError):
    """A local source root or identity record did not match its contract."""


@dataclass(frozen=True)
class VerifiedRoot:
    root: Path
    source_sha256: str


def _canonical_directory(path: Path, reason: str) -> Path:
    if not path.is_absolute():
        raise FixedRootError(reason)
    try:
        canonical = path.resolve(strict=True)
    except OSError as error:
        raise FixedRootError(reason) from error
    if canonical != path:
        raise FixedRootError(reason)

    current = path
    while True:
        try:
            metadata = current.lstat()
        except OSError as error:
            raise FixedRootError(reason) from error
        if stat.S_ISLNK(metadata.st_mode) or not stat.S_ISDIR(metadata.st_mode):
            raise FixedRootError(reason)
        if current == current.parent:
            break
        current = current.parent
    return canonical


def _read_regular_file(path: Path) -> bytes:
    flags = os.O_RDONLY | os.O_CLOEXEC | os.O_NOFOLLOW | os.O_NONBLOCK
    try:
        descriptor = os.open(path, flags)
    except OSError as error:
        raise FixedRootError("source-file") from error
    try:
        before = os.fstat(descriptor)
        if not stat.S_ISREG(before.st_mode) or before.st_size > MAX_SOURCE_FILE_BYTES:
            raise FixedRootError("source-file")

        chunks: list[bytes] = []
        length = 0
        while length <= MAX_SOURCE_FILE_BYTES:
            chunk = os.read(descriptor, min(65536, MAX_SOURCE_FILE_BYTES + 1 - length))
            if not chunk:
                break
            chunks.append(chunk)
            length += len(chunk)
        content = b"".join(chunks)
        after = os.fstat(descriptor)
        identity_before = (
            before.st_dev,
            before.st_ino,
            before.st_mode,
            before.st_size,
            before.st_mtime_ns,
            before.st_ctime_ns,
        )
        identity_after = (
            after.st_dev,
            after.st_ino,
            after.st_mode,
            after.st_size,
            after.st_mtime_ns,
            after.st_ctime_ns,
        )
        if (
            not stat.S_ISREG(after.st_mode)
            or len(content) != before.st_size
            or len(content) > MAX_SOURCE_FILE_BYTES
            or identity_before != identity_after
        ):
            raise FixedRootError("source-changed")
        return content
    finally:
        os.close(descriptor)


def source_bundle_sha256(root: Path) -> str:
    canonical = _canonical_directory(root, "root")
    try:
        files = sorted(
            path
            for path in canonical.iterdir()
            if path.name.endswith(".py")
            and path.name.startswith(_SOURCE_PREFIXES)
        )
    except OSError as error:
        raise FixedRootError("source-list") from error
    if not files or len(files) > MAX_SOURCE_FILES:
        raise FixedRootError("source-list")

    digest = hashlib.sha256()
    for path in files:
        name = path.name.encode("utf-8")
        content = _read_regular_file(path)
        digest.update(len(name).to_bytes(2, "big"))
        digest.update(name)
        digest.update(len(content).to_bytes(8, "big"))
        digest.update(content)
    return digest.hexdigest()


def _canonical_record_parent(path: Path) -> tuple[Path, Path]:
    if not path.is_absolute() or path.name in ("", ".", ".."):
        raise FixedRootError("record-path")
    parent = _canonical_directory(path.parent, "record-path")
    return parent, parent / path.name


def write_local_source_record(path: Path, source_sha256: str) -> None:
    if re.fullmatch(r"[0-9a-f]{64}", source_sha256) is None:
        raise FixedRootError("record-value")
    _, canonical_path = _canonical_record_parent(path)
    flags = os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_CLOEXEC | os.O_NOFOLLOW
    try:
        descriptor = os.open(canonical_path, flags, 0o600)
    except OSError as error:
        raise FixedRootError("record-create") from error
    try:
        os.fchmod(descriptor, 0o600)
        body = f"sha256:{source_sha256}\n".encode("ascii")
        offset = 0
        while offset < len(body):
            offset += os.write(descriptor, body[offset:])
        os.fsync(descriptor)
    except OSError as error:
        os.close(descriptor)
        try:
            canonical_path.unlink()
        except FileNotFoundError:
            pass
        raise FixedRootError("record-write") from error
    else:
        os.close(descriptor)


def read_local_source_record(path: Path) -> str:
    _, canonical_path = _canonical_record_parent(path)
    try:
        metadata = canonical_path.lstat()
    except OSError as error:
        raise FixedRootError("record-read") from error
    if not stat.S_ISREG(metadata.st_mode) or stat.S_IMODE(metadata.st_mode) != 0o600:
        raise FixedRootError("record-file")

    flags = os.O_RDONLY | os.O_CLOEXEC | os.O_NOFOLLOW | os.O_NONBLOCK
    try:
        descriptor = os.open(canonical_path, flags)
    except OSError as error:
        raise FixedRootError("record-read") from error
    try:
        before = os.fstat(descriptor)
        if not stat.S_ISREG(before.st_mode) or before.st_size > MAX_RECORD_BYTES:
            raise FixedRootError("record-file")
        body = os.read(descriptor, MAX_RECORD_BYTES + 1)
        after = os.fstat(descriptor)
        if (
            before.st_dev != after.st_dev
            or before.st_ino != after.st_ino
            or before.st_size != after.st_size
            or before.st_mtime_ns != after.st_mtime_ns
            or before.st_ctime_ns != after.st_ctime_ns
            or len(body) != before.st_size
        ):
            raise FixedRootError("record-changed")
    finally:
        os.close(descriptor)

    match = _SHA256_RECORD.fullmatch(body)
    if match is None:
        raise FixedRootError("record-value")
    return match.group(1).decode("ascii")


def verify_fixed_root(root: Path, record_path: Path) -> VerifiedRoot:
    canonical = _canonical_directory(root, "root")
    actual = source_bundle_sha256(canonical)
    expected = read_local_source_record(record_path)
    if actual != expected:
        raise FixedRootError("source-mismatch")
    return VerifiedRoot(root=canonical, source_sha256=actual)


def run_from_verified_root(
    root: Path,
    record_path: Path,
    runner: Callable[[VerifiedRoot], _T],
) -> _T:
    verified = verify_fixed_root(root, record_path)
    return runner(verified)
