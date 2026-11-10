#!/usr/bin/env python3
"""Verify local staging tool sources before execution and record their identity."""

from __future__ import annotations

import hashlib
import json
import os
from pathlib import Path
import re
import stat
from typing import Any


SCHEMA = "orion2.local-staging-tool-provenance.v1"
COMPONENT = "staging-tool"
RUN_ID_RE = re.compile(r"^[a-z0-9][a-z0-9-]{0,47}$")
MAX_SOURCE_BYTES = 1 << 20
MAX_RECORD_BYTES = 16 * 1024
SOURCE_MEMBERS = (
    "scripts/deploy/staging-worker-smoke.sh",
    "scripts/deploy/with-staging-tool.sh",
    "scripts/test-infra/local_staging_tool_provenance.py",
)


class StagingToolError(ValueError):
    """Raised when local tool provenance does not match its expected source."""


def _reject(reason: str) -> None:
    raise StagingToolError(reason)


def _canonical_json(value: Any) -> bytes:
    return (
        json.dumps(value, ensure_ascii=False, sort_keys=True, separators=(",", ":"))
        + "\n"
    ).encode("utf-8")


def _canonical_directory(path: Path, reason: str) -> Path:
    if not path.is_absolute():
        _reject(reason)
    try:
        info = path.lstat()
        canonical = path.resolve(strict=True)
    except OSError as error:
        raise StagingToolError(reason) from error
    if canonical != path or stat.S_ISLNK(info.st_mode) or not stat.S_ISDIR(info.st_mode):
        _reject(reason)
    current = path
    while True:
        try:
            ancestor = current.lstat()
        except OSError as error:
            raise StagingToolError(reason) from error
        if stat.S_ISLNK(ancestor.st_mode) or not stat.S_ISDIR(ancestor.st_mode):
            _reject(reason)
        if current == current.parent:
            break
        current = current.parent
    return path


def _read_source(
    root: Path, relative: str, *, staging_retry_source: bool = False
) -> dict[str, str | int | bool]:
    if relative not in SOURCE_MEMBERS and not (
        staging_retry_source
        and relative in (
            "scripts/deploy/local-staging-retry.py",
            "scripts/deploy/local-staging-sse.py",
            "scripts/deploy/local-staging-recovery.py",
            "scripts/deploy/local-staging-lease.py",
            "scripts/deploy/staging-smoke.sh",
            "scripts/test-infra/local_installed_backup.py",
        )
    ):
        _reject("invalid-staging-tool-member")
    path = root
    before: os.stat_result | None = None
    for part in relative.split("/"):
        path = path / part
        try:
            before = path.lstat()
        except OSError as error:
            raise StagingToolError("missing-staging-tool-source") from error
        if stat.S_ISLNK(before.st_mode):
            _reject("symlink-staging-tool-source")
    if before is None or not stat.S_ISREG(before.st_mode):
        _reject("invalid-staging-tool-file")
    try:
        descriptor = os.open(
            path, os.O_RDONLY | os.O_CLOEXEC | os.O_NOFOLLOW | os.O_NONBLOCK
        )
    except OSError as error:
        raise StagingToolError("invalid-staging-tool-file") from error
    try:
        opened = os.fstat(descriptor)
        if (
            not stat.S_ISREG(opened.st_mode)
            or (opened.st_dev, opened.st_ino) != (before.st_dev, before.st_ino)
            or opened.st_size > MAX_SOURCE_BYTES
        ):
            _reject("invalid-staging-tool-file")
        content = bytearray()
        while chunk := os.read(descriptor, 64 * 1024):
            content.extend(chunk)
            if len(content) > MAX_SOURCE_BYTES:
                _reject("staging-tool-source-too-large")
        after = os.fstat(descriptor)
        identity = lambda value: (
            value.st_dev,
            value.st_ino,
            value.st_mode,
            value.st_size,
            value.st_mtime_ns,
            value.st_ctime_ns,
        )
        if identity(opened) != identity(after) or len(content) != opened.st_size:
            _reject("changed-staging-tool-source")
    finally:
        os.close(descriptor)
    return {
        "path": relative,
        "size": len(content),
        "sha256": hashlib.sha256(content).hexdigest(),
        "executable": bool(opened.st_mode & stat.S_IXUSR),
    }


def source_snapshot(root: Path) -> list[dict[str, str | int | bool]]:
    canonical = _canonical_directory(root, "invalid-staging-tool-root")
    members = [_read_source(canonical, relative) for relative in SOURCE_MEMBERS]
    if not all(member["executable"] for member in members):
        _reject("staging-tool-not-executable")
    return members


def _body(run_id: str, members: list[dict[str, str | int | bool]]) -> dict[str, Any]:
    return {
        "component": COMPONENT,
        "members": members,
        "run_id": run_id,
        "schema": SCHEMA,
    }


def expected_envelope(
    run_id: str, members: list[dict[str, str | int | bool]]
) -> dict[str, Any]:
    body = _body(run_id, members)
    return {
        "provenance": body,
        "provenance_sha256": hashlib.sha256(_canonical_json(body)).hexdigest(),
    }


def create_expected_record(
    root: Path, run_id: str, output_root: Path
) -> tuple[Path, list[dict[str, str | int | bool]]]:
    if RUN_ID_RE.fullmatch(run_id) is None:
        _reject("invalid-run-id")
    members = source_snapshot(root)
    _canonical_directory(output_root, "invalid-staging-record-root")
    directory = output_root / run_id
    directory.mkdir(mode=0o700)
    path = directory / "expected-provenance.json"
    descriptor = os.open(
        path,
        os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_CLOEXEC | os.O_NOFOLLOW,
        0o600,
    )
    try:
        content = _canonical_json(expected_envelope(run_id, members))
        offset = 0
        while offset < len(content):
            offset += os.write(descriptor, content[offset:])
        os.fsync(descriptor)
    except OSError:
        path.unlink(missing_ok=True)
        raise
    finally:
        os.close(descriptor)
    return path, members


def _read_private_record(path: Path) -> bytes:
    _canonical_directory(path.parent, "invalid-staging-record-root")
    try:
        before = path.lstat()
        if (
            not stat.S_ISREG(before.st_mode)
            or stat.S_ISLNK(before.st_mode)
            or stat.S_IMODE(before.st_mode) != 0o600
            or before.st_uid != os.getuid()
            or before.st_size > MAX_RECORD_BYTES
        ):
            _reject("invalid-staging-record")
        descriptor = os.open(path, os.O_RDONLY | os.O_CLOEXEC | os.O_NOFOLLOW)
    except StagingToolError:
        raise
    except OSError as error:
        raise StagingToolError("invalid-staging-record") from error
    try:
        opened = os.fstat(descriptor)
        if (
            not stat.S_ISREG(opened.st_mode)
            or (opened.st_dev, opened.st_ino) != (before.st_dev, before.st_ino)
            or stat.S_IMODE(opened.st_mode) != 0o600
            or opened.st_uid != os.getuid()
        ):
            _reject("invalid-staging-record")
        content = bytearray()
        while chunk := os.read(descriptor, 4096):
            content.extend(chunk)
            if len(content) > MAX_RECORD_BYTES:
                _reject("staging-record-too-large")
    finally:
        os.close(descriptor)
    return bytes(content)


def _read_json(path: Path) -> Any:
    def reject_duplicates(pairs: list[tuple[str, Any]]) -> dict[str, Any]:
        result: dict[str, Any] = {}
        for key, value in pairs:
            if key in result:
                _reject("duplicate-staging-record-key")
            result[key] = value
        return result

    try:
        return json.loads(
            _read_private_record(path).decode("utf-8"),
            object_pairs_hook=reject_duplicates,
        )
    except StagingToolError:
        raise
    except (UnicodeDecodeError, json.JSONDecodeError) as error:
        raise StagingToolError("invalid-staging-record-json") from error


def verify_expected_record(
    root: Path, run_id: str, record_path: Path
) -> list[dict[str, str | int | bool]]:
    if RUN_ID_RE.fullmatch(run_id) is None:
        _reject("invalid-run-id")
    members = source_snapshot(root)
    if _read_json(record_path) != expected_envelope(run_id, members):
        _reject("staging-tool-provenance-mismatch")
    return members


def write_actual_record(
    root: Path,
    run_id: str,
    output_root: Path,
    expected_path: Path,
    args: list[str],
) -> Path:
    members = verify_expected_record(root, run_id, expected_path)
    _canonical_directory(output_root, "invalid-staging-record-root")
    directory = output_root / run_id
    _canonical_directory(directory, "invalid-staging-record-root")
    if directory.stat().st_mode & 0o077 or not directory.is_dir():
        _reject("invalid-staging-record-root")
    path = directory / "provenance.json"
    body = _body(run_id, members)
    body.update(
        {
            "invocation_path": str(root / SOURCE_MEMBERS[1]),
            "smoke_path": str(
                root
                / (
                    "scripts/deploy/staging-smoke.sh"
                    if args == ["installed-ops"]
                    else SOURCE_MEMBERS[0]
                )
            ),
            "smoke_arguments": args,
        }
    )
    envelope = {
        "provenance": body,
        "provenance_sha256": hashlib.sha256(_canonical_json(body)).hexdigest(),
    }
    try:
        descriptor = os.open(
            path,
            os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_CLOEXEC | os.O_NOFOLLOW,
            0o600,
        )
    except OSError as error:
        raise StagingToolError("staging-record-create") from error
    try:
        content = _canonical_json(envelope)
        offset = 0
        while offset < len(content):
            offset += os.write(descriptor, content[offset:])
        os.fsync(descriptor)
    except OSError:
        path.unlink(missing_ok=True)
        raise
    finally:
        os.close(descriptor)
    if _read_json(path) != envelope:
        _reject("staging-record-readback-mismatch")
    return path


def main() -> int:
    import argparse

    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--create-expected", action="store_true", required=True)
    parser.add_argument("--root", required=True, type=Path)
    parser.add_argument("--record-root", required=True, type=Path)
    args = parser.parse_args()
    try:
        record, _ = create_expected_record(
            args.root, os.environ["RUN_ID"], args.record_root
        )
    except (OSError, StagingToolError) as error:
        print(f"local staging provenance rejected: {error}", file=os.sys.stderr)
        return 2
    print(record)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
