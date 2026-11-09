#!/usr/bin/env python3
"""Build orion-server offline and write a sealed local image-run record."""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import stat
import subprocess
import sys
import tempfile
from pathlib import Path


ROOT = Path(__file__).resolve().parents[2]
OUTPUT_BINARY = ROOT / "target" / "release" / "orion-server"
SHA_PATTERN = re.compile(r"^[0-9a-f]{40}$")
MAX_RECORD_BYTES = 65_536


class BuildRecordError(Exception):
    pass


def parse_args(argv: list[str]) -> argparse.Namespace:
    parser = argparse.ArgumentParser()
    parser.add_argument("--candidate", required=True)
    parser.add_argument("--release-head", required=True)
    parser.add_argument("--record", required=True)
    args = parser.parse_args(argv)
    if not SHA_PATTERN.fullmatch(args.candidate) or not SHA_PATTERN.fullmatch(args.release_head):
        parser.error("candidate and release-head must be 40 lowercase hexadecimal characters")
    return args


def verify_directory_chain(directory: Path) -> None:
    if not hasattr(os, "geteuid"):
        raise BuildRecordError("platform")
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
                raise BuildRecordError("record-root")
        except OSError as error:
            raise BuildRecordError("record-root") from error

        if stat.S_IMODE(info.st_mode) & 0o022 and not info.st_mode & stat.S_ISVTX:
            raise BuildRecordError("record-root")

        parent = current.parent
        if parent == current:
            return
        current = parent


def hash_binary(path: Path) -> str:
    if not hasattr(os, "O_NOFOLLOW"):
        raise BuildRecordError("platform")
    flags = os.O_RDONLY | os.O_CLOEXEC | os.O_NOFOLLOW | os.O_NONBLOCK
    try:
        descriptor = os.open(path, flags)
    except OSError as error:
        raise BuildRecordError("binary") from error

    try:
        before = os.fstat(descriptor)
        if not stat.S_ISREG(before.st_mode):
            raise BuildRecordError("binary")
        if before.st_size <= 0:
            raise BuildRecordError("binary")

        digest = hashlib.sha256()
        while chunk := os.read(descriptor, 1024 * 1024):
            digest.update(chunk)
        after = os.fstat(descriptor)
        if (
            before.st_dev != after.st_dev
            or before.st_ino != after.st_ino
            or before.st_size != after.st_size
            or before.st_mtime_ns != after.st_mtime_ns
            or before.st_ctime_ns != after.st_ctime_ns
        ):
            raise BuildRecordError("binary-changed")
        return digest.hexdigest()
    except OSError as error:
        raise BuildRecordError("binary") from error
    finally:
        os.close(descriptor)


def publish_record(path: Path, payload: bytes) -> None:
    if len(payload) > MAX_RECORD_BYTES:
        raise BuildRecordError("record-size")
    if not hasattr(os, "O_NOFOLLOW"):
        raise BuildRecordError("platform")
    verify_directory_chain(path.parent)

    temporary_path: Path | None = None
    linked_identity: tuple[int, int] | None = None
    try:
        descriptor, temporary_name = tempfile.mkstemp(prefix=".image-run-", dir=path.parent)
        temporary_path = Path(temporary_name)
        with os.fdopen(descriptor, "wb") as output:
            output.write(payload)
            output.flush()
            os.fsync(output.fileno())
            os.fchmod(output.fileno(), 0o400)

        os.link(temporary_path, path, follow_symlinks=False)
        record_info = path.lstat()
        linked_identity = (record_info.st_dev, record_info.st_ino)
        temporary_path.unlink()
        temporary_path = None
        directory_fd = os.open(path.parent, os.O_RDONLY | os.O_DIRECTORY | os.O_CLOEXEC)
        try:
            os.fsync(directory_fd)
        finally:
            os.close(directory_fd)
        linked_identity = None
    except FileExistsError as error:
        raise BuildRecordError("record-exists") from error
    except OSError as error:
        raise BuildRecordError("record-write") from error
    finally:
        if temporary_path is not None:
            try:
                temporary_path.unlink()
            except FileNotFoundError:
                pass
        if linked_identity is not None:
            try:
                record_info = path.lstat()
                if (record_info.st_dev, record_info.st_ino) == linked_identity:
                    path.unlink()
            except FileNotFoundError:
                pass


def verify_record_destination(path: Path) -> None:
    verify_directory_chain(path.parent)
    try:
        path.lstat()
    except FileNotFoundError:
        return
    except OSError as error:
        raise BuildRecordError("record-root") from error
    raise BuildRecordError("record-exists")


def run_build() -> None:
    command = ["cargo", "build", "--offline", "--locked", "--release", "-p", "orion-server"]
    result = subprocess.run(command, cwd=ROOT, check=False)
    if result.returncode != 0:
        raise BuildRecordError(f"build-exit-{result.returncode}")


def main(argv: list[str]) -> int:
    try:
        args = parse_args(argv)
        record_path = Path(os.path.abspath(args.record))
        verify_record_destination(record_path)
        run_build()
        binary_sha256 = hash_binary(OUTPUT_BINARY)
        record = {
            "schema": "orion2.image-run.v1",
            "build_id": f"sha256-{binary_sha256}",
            "status": "completed",
            "conclusion": "success",
            "candidate_sha": args.candidate,
            "release_head_sha": args.release_head,
        }
        payload = (json.dumps(record, separators=(",", ":"), sort_keys=True) + "\n").encode("utf-8")
        publish_record(record_path, payload)
    except SystemExit as error:
        return error.code if isinstance(error.code, int) else 2
    except BuildRecordError as error:
        sys.stderr.write(f"local image build record rejected: {error}\n")
        return 2
    except OSError as error:
        sys.stderr.write(f"local image build record rejected: {error.__class__.__name__}\n")
        return 2
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
