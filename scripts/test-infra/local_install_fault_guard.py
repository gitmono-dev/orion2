#!/usr/bin/env python3
"""Local-only, RUN_ID-scoped gate for installation fault fixtures."""

from __future__ import annotations

from collections.abc import Mapping
import os
from pathlib import Path
import re
import stat
import tempfile


FAULT_ENV = "ORION_TEST_FAULT_INJECTION"
SENTINEL_NAME = "orion-test-fault-ok"
MAX_SENTINEL_BYTES = 128
RUN_ID_RE = re.compile(r"^[a-z0-9][a-z0-9-]{0,47}$")


class FaultGuardError(ValueError):
    """Raised when a local fault fixture is outside its allowed RUN_ID root."""


def _reject(reason: str) -> None:
    raise FaultGuardError(reason)


def _require_run_id(run_id: str) -> None:
    if not isinstance(run_id, str) or RUN_ID_RE.fullmatch(run_id) is None:
        _reject("invalid-run-id")


def _private_scratch_root(path: Path) -> Path:
    if not path.is_absolute():
        _reject("invalid-fault-scratch-root")
    try:
        info = path.lstat()
        canonical = path.resolve(strict=True)
        system_temp = Path(tempfile.gettempdir()).resolve(strict=True)
    except OSError as error:
        raise FaultGuardError("invalid-fault-scratch-root") from error
    if (
        canonical != path
        or stat.S_ISLNK(info.st_mode)
        or not stat.S_ISDIR(info.st_mode)
        or path == system_temp
        or not path.is_relative_to(system_temp)
        or info.st_uid != os.getuid()
        or stat.S_IMODE(info.st_mode) != 0o700
    ):
        _reject("invalid-fault-scratch-root")
    return path


def _run_root(scratch_root: Path, candidate: Path, run_id: str) -> Path:
    _require_run_id(run_id)
    scratch = _private_scratch_root(scratch_root)
    expected = scratch / run_id
    if not candidate.is_absolute() or candidate != expected:
        _reject("fault-target-not-run-root")
    try:
        info = candidate.lstat()
        canonical = candidate.resolve(strict=True)
    except OSError as error:
        raise FaultGuardError("invalid-fault-run-root") from error
    if (
        canonical != expected
        or stat.S_ISLNK(info.st_mode)
        or not stat.S_ISDIR(info.st_mode)
        or info.st_uid != os.getuid()
        or stat.S_IMODE(info.st_mode) != 0o700
    ):
        _reject("invalid-fault-run-root")
    return candidate


def _sentinel_bytes(run_id: str) -> bytes:
    return f"{SENTINEL_NAME}\nrun_id={run_id}\n".encode("ascii")


def create_fault_sentinel(
    scratch_root: Path,
    run_root: Path,
    run_id: str,
    *,
    environ: Mapping[str, str] = os.environ,
) -> Path:
    """Create the marker only under one private temporary RUN_ID directory."""
    _require_run_id(run_id)
    if environ.get(FAULT_ENV) != "1":
        _reject("fault-injection-disabled")
    scratch = _private_scratch_root(Path(scratch_root))
    candidate = Path(run_root)
    if not candidate.is_absolute() or candidate != scratch / run_id:
        _reject("fault-target-not-run-root")
    try:
        candidate.mkdir(mode=0o700)
    except FileExistsError:
        pass
    except OSError as error:
        raise FaultGuardError("invalid-fault-run-root") from error
    root = _run_root(scratch, candidate, run_id)
    sentinel = root / SENTINEL_NAME
    content = _sentinel_bytes(run_id)
    descriptor = os.open(
        sentinel,
        os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_CLOEXEC | os.O_NOFOLLOW,
        0o600,
    )
    try:
        offset = 0
        while offset < len(content):
            offset += os.write(descriptor, content[offset:])
        os.fsync(descriptor)
    except OSError:
        sentinel.unlink(missing_ok=True)
        raise
    finally:
        os.close(descriptor)
    return sentinel


def fault_injection_authorized(
    scratch_root: Path,
    run_root: Path,
    run_id: str,
    *,
    environ: Mapping[str, str] = os.environ,
) -> bool:
    """Return true only for the exact local RUN_ID root and checker marker."""
    _require_run_id(run_id)
    if environ.get(FAULT_ENV) != "1":
        _reject("fault-injection-disabled")
    root = _run_root(Path(scratch_root), Path(run_root), run_id)
    sentinel = root / SENTINEL_NAME
    try:
        info = sentinel.lstat()
    except OSError as error:
        raise FaultGuardError("invalid-fault-sentinel") from error
    if (
        stat.S_ISLNK(info.st_mode)
        or not stat.S_ISREG(info.st_mode)
        or info.st_uid != os.getuid()
        or stat.S_IMODE(info.st_mode) != 0o600
        or info.st_size > MAX_SENTINEL_BYTES
    ):
        _reject("invalid-fault-sentinel")
    try:
        descriptor = os.open(
            sentinel,
            os.O_RDONLY | os.O_CLOEXEC | os.O_NOFOLLOW | os.O_NONBLOCK,
        )
    except OSError as error:
        raise FaultGuardError("invalid-fault-sentinel") from error
    try:
        opened = os.fstat(descriptor)
        if (
            not stat.S_ISREG(opened.st_mode)
            or (opened.st_dev, opened.st_ino) != (info.st_dev, info.st_ino)
            or opened.st_uid != os.getuid()
            or stat.S_IMODE(opened.st_mode) != 0o600
            or opened.st_size > MAX_SENTINEL_BYTES
        ):
            _reject("invalid-fault-sentinel")
        content = bytearray()
        while chunk := os.read(descriptor, MAX_SENTINEL_BYTES + 1 - len(content)):
            content.extend(chunk)
            if len(content) > MAX_SENTINEL_BYTES:
                _reject("invalid-fault-sentinel")
        after = os.fstat(descriptor)
        if (
            (after.st_dev, after.st_ino, after.st_size, after.st_mtime_ns)
            != (opened.st_dev, opened.st_ino, opened.st_size, opened.st_mtime_ns)
            or bytes(content) != _sentinel_bytes(run_id)
        ):
            _reject("invalid-fault-sentinel")
    finally:
        os.close(descriptor)
    return True
