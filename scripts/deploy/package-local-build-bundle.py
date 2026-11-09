#!/usr/bin/env python3
"""Package a verified local orion-server binary as an immutable USTAR bundle."""

from __future__ import annotations

import argparse
import hashlib
import io
import json
import os
import re
import stat
import subprocess
import sys
import tarfile
import tempfile
from pathlib import Path
from typing import BinaryIO


SCRIPT_DIR = Path(__file__).resolve().parent
RESOLVER = SCRIPT_DIR / "resolve-image-record.py"
VERIFIER = SCRIPT_DIR / "verify-local-build-bundle.py"
SHA_PATTERN = re.compile(r"^[0-9a-f]{40}$")
MAX_BINARY_BYTES = 2 * 1024 * 1024 * 1024


class PackageError(Exception):
    def __init__(self, reason: str) -> None:
        self.reason = reason


class HashingReader:
    def __init__(self, source: BinaryIO) -> None:
        self.source = source
        self.digest = hashlib.sha256()
        self.size = 0

    def read(self, size: int = -1) -> bytes:
        chunk = self.source.read(size)
        self.digest.update(chunk)
        self.size += len(chunk)
        return chunk


def parse_args(argv: list[str]) -> argparse.Namespace:
    parser = argparse.ArgumentParser()
    parser.add_argument("--candidate", required=True)
    parser.add_argument("--release-head", required=True)
    parser.add_argument("--binary", required=True)
    parser.add_argument("--record", required=True)
    parser.add_argument("--output-dir", required=True)
    args = parser.parse_args(argv)
    if not SHA_PATTERN.fullmatch(args.candidate) or not SHA_PATTERN.fullmatch(args.release_head):
        parser.error("candidate and release-head must be 40 lowercase hexadecimal characters")
    for name in ("binary", "record", "output_dir"):
        if not Path(getattr(args, name)).is_absolute():
            parser.error(f"{name.replace('_', '-')} must be an absolute path")
    return args


def verify_directory_chain(directory: Path) -> None:
    if not hasattr(os, "geteuid"):
        raise PackageError("platform")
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
                raise PackageError("path")
        except OSError as error:
            raise PackageError("path") from error

        mode = stat.S_IMODE(info.st_mode)
        if mode & 0o022 and not (mode & stat.S_ISVTX):
            raise PackageError("path")
        parent = current.parent
        if parent == current:
            return
        current = parent


def stat_snapshot(info: os.stat_result) -> tuple[int, int, int, int, int, int]:
    return (info.st_dev, info.st_ino, info.st_size, info.st_mtime_ns, info.st_ctime_ns, info.st_mode)


def open_and_hash_binary(path: Path) -> tuple[int, str, int, os.stat_result]:
    verify_directory_chain(path.parent)
    if not hasattr(os, "O_NOFOLLOW"):
        raise PackageError("platform")
    try:
        descriptor = os.open(path, os.O_RDONLY | os.O_CLOEXEC | os.O_NOFOLLOW | os.O_NONBLOCK)
    except OSError as error:
        raise PackageError("binary") from error

    try:
        before = os.fstat(descriptor)
        if (
            not stat.S_ISREG(before.st_mode)
            or before.st_uid != os.getuid()
            or stat.S_IMODE(before.st_mode) & 0o022
            or before.st_size <= 0
            or before.st_size > MAX_BINARY_BYTES
        ):
            raise PackageError("binary")
        digest = hashlib.sha256()
        size = 0
        while chunk := os.read(descriptor, 1024 * 1024):
            size += len(chunk)
            if size > MAX_BINARY_BYTES:
                raise PackageError("binary-size")
            digest.update(chunk)
        after = os.fstat(descriptor)
        if stat_snapshot(before) != stat_snapshot(after) or size != before.st_size:
            raise PackageError("binary-changed")
        os.lseek(descriptor, 0, os.SEEK_SET)
        return descriptor, digest.hexdigest(), size, before
    except BaseException:
        os.close(descriptor)
        raise


def resolve_record(candidate: str, release_head: str, record: Path) -> str:
    result = subprocess.run(
        [
            sys.executable,
            str(RESOLVER),
            "--completed-success",
            "--candidate",
            candidate,
            "--release-head",
            release_head,
            "--record",
            str(record),
        ],
        check=False,
        capture_output=True,
        text=True,
    )
    if result.returncode != 0 or result.stderr:
        raise PackageError("record")
    build_id = result.stdout.removesuffix("\n")
    if result.stdout != build_id + "\n" or not re.fullmatch(r"sha256-[0-9a-f]{64}", build_id):
        raise PackageError("record")
    return build_id


def tar_info(name: str, size: int, mode: int) -> tarfile.TarInfo:
    info = tarfile.TarInfo(name)
    info.size = size
    info.mode = mode
    info.uid = 0
    info.gid = 0
    info.uname = ""
    info.gname = ""
    info.mtime = 0
    info.type = tarfile.REGTYPE
    return info


def fsync_directory(directory: Path) -> None:
    descriptor = os.open(directory, os.O_RDONLY | os.O_DIRECTORY | os.O_CLOEXEC)
    try:
        os.fsync(descriptor)
    finally:
        os.close(descriptor)


def run_verifier(path: Path, candidate: str, release_head: str, build_id: str) -> None:
    result = subprocess.run(
        [
            sys.executable,
            str(VERIFIER),
            "--bundle",
            str(path),
            "--candidate",
            candidate,
            "--source-sha",
            release_head,
        ],
        check=False,
        capture_output=True,
        text=True,
    )
    if result.returncode != 0 or result.stderr or result.stdout != build_id + "\n":
        raise PackageError("verify")


def create_bundle(args: argparse.Namespace) -> str:
    binary_path = Path(os.path.abspath(args.binary))
    record_path = Path(os.path.abspath(args.record))
    output_dir = Path(os.path.abspath(args.output_dir))
    verify_directory_chain(output_dir)

    binary_fd, binary_sha256, binary_size, binary_before = open_and_hash_binary(binary_path)
    try:
        expected_build_id = f"sha256-{binary_sha256}"
        bundle_name = f"orion-server-{expected_build_id}.tar"
        destination = output_dir / bundle_name
        try:
            destination.lstat()
        except FileNotFoundError:
            pass
        except OSError as error:
            raise PackageError("output") from error
        else:
            raise PackageError("bundle-exists")

        build_id = resolve_record(args.candidate, args.release_head, record_path)
        if build_id != expected_build_id:
            raise PackageError("binary-record-mismatch")

        manifest = {
            "schema": "orion2.build-bundle.v1",
            "build_id": build_id,
            "binary_sha256": binary_sha256,
            "binary_size": binary_size,
            "candidate_sha": args.candidate,
            "source_sha": args.release_head,
        }
        manifest_bytes = (json.dumps(manifest, separators=(",", ":"), sort_keys=True) + "\n").encode("utf-8")
        staging_dir = Path(tempfile.mkdtemp(prefix=".build-bundle-", dir=output_dir))
        staged_bundle = staging_dir / bundle_name
        published_identity: tuple[int, int] | None = None
        committed = False
        try:
            descriptor = os.open(
                staged_bundle,
                os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_CLOEXEC | os.O_NOFOLLOW,
                0o600,
            )
            try:
                with os.fdopen(descriptor, "wb") as output:
                    with tarfile.open(fileobj=output, mode="w", format=tarfile.USTAR_FORMAT) as archive:
                        archive.addfile(tar_info("manifest.json", len(manifest_bytes), 0o400), io.BytesIO(manifest_bytes))
                        binary_reader = HashingReader(os.fdopen(os.dup(binary_fd), "rb"))
                        with binary_reader.source:
                            archive.addfile(tar_info("orion-server", binary_size, 0o500), binary_reader)
                    output.flush()
                    os.fsync(output.fileno())
                    os.fchmod(output.fileno(), 0o400)
            except OSError as error:
                raise PackageError("archive-write") from error

            binary_after = os.fstat(binary_fd)
            if stat_snapshot(binary_before) != stat_snapshot(binary_after):
                raise PackageError("binary-changed")
            if binary_reader.size != binary_size or binary_reader.digest.hexdigest() != binary_sha256:
                raise PackageError("binary-changed")

            run_verifier(staged_bundle, args.candidate, args.release_head, build_id)
            os.link(staged_bundle, destination, follow_symlinks=False)
            destination_info = destination.lstat()
            published_identity = (destination_info.st_dev, destination_info.st_ino)
            fsync_directory(output_dir)
            committed = True
        except FileExistsError as error:
            raise PackageError("bundle-exists") from error
        except OSError as error:
            raise PackageError("publish") from error
        finally:
            try:
                staged_bundle.unlink(missing_ok=True)
                staging_dir.rmdir()
            except OSError:
                if not committed and published_identity is not None:
                    try:
                        current = destination.lstat()
                        if (current.st_dev, current.st_ino) == published_identity:
                            destination.unlink()
                    except OSError:
                        pass
                raise PackageError("cleanup")

        return build_id
    finally:
        os.close(binary_fd)


def verify_entrypoint() -> None:
    if not sys.argv or not sys.argv[0]:
        raise PackageError("entrypoint")
    invoked = Path(os.path.abspath(sys.argv[0]))
    source = Path(os.path.abspath(__file__))
    try:
        if (
            not stat.S_ISREG(invoked.lstat().st_mode)
            or not stat.S_ISREG(source.lstat().st_mode)
            or invoked.resolve(strict=True) != invoked
            or source.resolve(strict=True) != source
            or invoked != source
        ):
            raise PackageError("entrypoint")
    except OSError as error:
        raise PackageError("entrypoint") from error


def main(argv: list[str]) -> int:
    try:
        verify_entrypoint()
        args = parse_args(argv)
        build_id = create_bundle(args)
    except PackageError as error:
        sys.stderr.write(f"local build bundle rejected: {error.reason}\n")
        return 2
    except OSError:
        sys.stderr.write("local build bundle rejected: io\n")
        return 2
    sys.stdout.write(build_id + "\n")
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
