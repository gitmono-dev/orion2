#!/usr/bin/env python3
"""Validate a completed local image build record and print its build ID."""

from __future__ import annotations

import json
import os
import re
import stat
import sys
from pathlib import Path


MAX_RECORD_BYTES = 65_536
SHA_PATTERN = re.compile(r"^[0-9a-f]{40}$")
BUILD_ID_PATTERN = re.compile(r"^[A-Za-z0-9][A-Za-z0-9._-]{0,127}$")
EXPECTED_KEYS = {
    "schema",
    "build_id",
    "status",
    "conclusion",
    "candidate_sha",
    "release_head_sha",
}


class Rejected(Exception):
    def __init__(self, reason: str) -> None:
        self.reason = reason


def reject(reason: str) -> None:
    raise Rejected(reason)


def parse_args(argv: list[str]) -> tuple[str, str, str]:
    values: dict[str, str] = {}
    completed_success = False
    position = 0
    while position < len(argv):
        option = argv[position]
        if option == "--completed-success":
            if completed_success:
                reject("usage")
            completed_success = True
            position += 1
            continue
        if option not in {"--candidate", "--release-head", "--record"}:
            reject("usage")
        if option in values or position + 1 >= len(argv):
            reject("usage")
        values[option] = argv[position + 1]
        position += 2

    if not completed_success or set(values) != {
        "--candidate",
        "--release-head",
        "--record",
    }:
        reject("usage")

    candidate = values["--candidate"]
    release_head = values["--release-head"]
    if not SHA_PATTERN.fullmatch(candidate) or not SHA_PATTERN.fullmatch(release_head):
        reject("usage")
    return candidate, release_head, values["--record"]


def reject_duplicate_keys(pairs: list[tuple[str, object]]) -> dict[str, object]:
    result: dict[str, object] = {}
    for key, value in pairs:
        if key in result:
            reject("record")
        result[key] = value
    return result


def reject_constant(_value: str) -> None:
    reject("record")


def verify_directory_chain(directory: Path) -> None:
    if not hasattr(os, "geteuid"):
        reject("platform")
    trusted_owners = {0, os.geteuid()}
    current = directory
    while True:
        try:
            info = current.lstat()
            if (
                not stat.S_ISDIR(info.st_mode)
                or stat.S_ISLNK(info.st_mode)
                or current.resolve(strict=True) != current
                or info.st_uid not in trusted_owners
            ):
                reject("root")
        except OSError:
            reject("root")

        mode = stat.S_IMODE(info.st_mode)
        if mode & 0o022 and not info.st_mode & stat.S_ISVTX:
            reject("root")

        parent = current.parent
        if parent == current:
            break
        current = parent


def verify_entrypoint_paths(invoked: Path, source: Path) -> None:
    try:
        invoked_info = invoked.lstat()
        source_info = source.lstat()
        if (
            not stat.S_ISREG(invoked_info.st_mode)
            or stat.S_ISLNK(invoked_info.st_mode)
            or not stat.S_ISREG(source_info.st_mode)
            or stat.S_ISLNK(source_info.st_mode)
            or invoked.resolve(strict=True) != invoked
            or source.resolve(strict=True) != source
        ):
            reject("resolver")
    except OSError:
        reject("resolver")
    if invoked != source or (invoked_info.st_dev, invoked_info.st_ino) != (
        source_info.st_dev,
        source_info.st_ino,
    ):
        reject("resolver")

    if not hasattr(os, "geteuid"):
        reject("platform")
    if source_info.st_uid not in {0, os.geteuid()} or stat.S_IMODE(source_info.st_mode) & 0o022:
        reject("root")
    verify_directory_chain(source.parent)


def verify_entrypoint() -> None:
    if not sys.argv or not sys.argv[0]:
        reject("resolver")
    invoked = Path(os.path.abspath(sys.argv[0]))
    source = Path(os.path.abspath(__file__))
    verify_entrypoint_paths(invoked, source)


def read_record(path: str) -> dict[str, object]:
    if not hasattr(os, "O_NOFOLLOW"):
        reject("platform")
    flags = os.O_RDONLY | os.O_CLOEXEC | os.O_NOFOLLOW | os.O_NONBLOCK
    try:
        descriptor = os.open(path, flags)
    except OSError:
        reject("record")

    try:
        before = os.fstat(descriptor)
        if not stat.S_ISREG(before.st_mode):
            reject("record")
        if before.st_uid != os.getuid() or stat.S_IMODE(before.st_mode) != 0o400:
            reject("record-permissions")
        if before.st_size <= 0 or before.st_size > MAX_RECORD_BYTES:
            reject("record-size")

        chunks: list[bytes] = []
        remaining = before.st_size + 1
        while remaining > 0:
            chunk = os.read(descriptor, min(remaining, 8192))
            if not chunk:
                break
            chunks.append(chunk)
            remaining -= len(chunk)
        content = b"".join(chunks)
        after = os.fstat(descriptor)
        if (
            len(content) != before.st_size
            or before.st_dev != after.st_dev
            or before.st_ino != after.st_ino
            or before.st_size != after.st_size
            or before.st_mtime_ns != after.st_mtime_ns
            or before.st_ctime_ns != after.st_ctime_ns
        ):
            reject("record-changed")
    except OSError:
        reject("record")
    finally:
        os.close(descriptor)

    try:
        record = json.loads(
            content.decode("utf-8"),
            object_pairs_hook=reject_duplicate_keys,
            parse_constant=reject_constant,
        )
    except (UnicodeDecodeError, json.JSONDecodeError, TypeError, ValueError):
        reject("record")
    if not isinstance(record, dict) or set(record) != EXPECTED_KEYS:
        reject("record")
    return record


def validate_record(record: dict[str, object], candidate: str, release_head: str) -> str:
    if record["schema"] != "orion2.image-run.v1":
        reject("record")

    build_id = record["build_id"]
    if (
        not isinstance(build_id, str)
        or not BUILD_ID_PATTERN.fullmatch(build_id)
        or ".." in build_id
    ):
        reject("build-id")

    if record["status"] != "completed":
        reject("status")
    if record["conclusion"] != "success":
        reject("conclusion")

    record_candidate = record["candidate_sha"]
    record_head = record["release_head_sha"]
    if not isinstance(record_candidate, str) or not SHA_PATTERN.fullmatch(record_candidate):
        reject("record")
    if not isinstance(record_head, str) or not SHA_PATTERN.fullmatch(record_head):
        reject("record")
    if record_candidate != candidate:
        reject("candidate")
    if record_head != release_head:
        reject("release-head")
    return build_id


def main(argv: list[str]) -> int:
    try:
        verify_entrypoint()
        candidate, release_head, path = parse_args(argv)
        record = read_record(path)
        build_id = validate_record(record, candidate, release_head)
    except Rejected as error:
        sys.stderr.write(f"image record resolution rejected: {error.reason}\n")
        return 2
    except KeyboardInterrupt:
        sys.stderr.write("image record resolution rejected: interrupted\n")
        return 2

    sys.stdout.write(f"{build_id}\n")
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
