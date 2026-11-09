#!/usr/bin/env python3
"""Verify an immutable local orion-server build bundle without extracting it."""

from __future__ import annotations

import hashlib
import json
import os
import re
import stat
import sys
import tarfile
from pathlib import Path
from typing import BinaryIO


MAX_MANIFEST_BYTES = 65_536
MAX_BINARY_BYTES = 2 * 1024 * 1024 * 1024
MAX_ARCHIVE_BYTES = MAX_BINARY_BYTES + MAX_MANIFEST_BYTES + 32_768
SHA_PATTERN = re.compile(r"^[0-9a-f]{40}$")
DIGEST_PATTERN = re.compile(r"^[0-9a-f]{64}$")
EXPECTED_KEYS = {
    "schema",
    "build_id",
    "binary_sha256",
    "binary_size",
    "candidate_sha",
    "source_sha",
}


class BundleError(Exception):
    def __init__(self, reason: str) -> None:
        self.reason = reason


def reject(reason: str) -> None:
    raise BundleError(reason)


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
                reject("path")
        except OSError:
            reject("path")

        mode = stat.S_IMODE(info.st_mode)
        if mode & 0o022 and not (mode & stat.S_ISVTX):
            reject("path")
        parent = current.parent
        if parent == current:
            return
        current = parent


def reject_duplicate_keys(pairs: list[tuple[str, object]]) -> dict[str, object]:
    result: dict[str, object] = {}
    for key, value in pairs:
        if key in result:
            reject("manifest")
        result[key] = value
    return result


def reject_constant(_value: str) -> None:
    reject("manifest")


def read_manifest(content: bytes, candidate: str, source_sha: str, bundle_name: str) -> dict[str, object]:
    if not content or len(content) > MAX_MANIFEST_BYTES or not content.endswith(b"\n"):
        reject("manifest-size")
    try:
        manifest = json.loads(
            content,
            object_pairs_hook=reject_duplicate_keys,
            parse_constant=reject_constant,
        )
    except (UnicodeDecodeError, json.JSONDecodeError, TypeError, ValueError):
        reject("manifest")
    if not isinstance(manifest, dict) or set(manifest) != EXPECTED_KEYS:
        reject("manifest")

    digest = manifest["binary_sha256"]
    build_id = manifest["build_id"]
    size = manifest["binary_size"]
    if (
        manifest["schema"] != "orion2.build-bundle.v1"
        or not isinstance(digest, str)
        or not DIGEST_PATTERN.fullmatch(digest)
        or build_id != f"sha256-{digest}"
        or not isinstance(build_id, str)
        or not isinstance(size, int)
        or isinstance(size, bool)
        or not 0 < size <= MAX_BINARY_BYTES
        or manifest["candidate_sha"] != candidate
        or manifest["source_sha"] != source_sha
        or not SHA_PATTERN.fullmatch(str(manifest["candidate_sha"]))
        or not SHA_PATTERN.fullmatch(str(manifest["source_sha"]))
        or bundle_name != f"orion-server-{build_id}.tar"
    ):
        reject("manifest-identity")

    canonical = (json.dumps(manifest, separators=(",", ":"), sort_keys=True) + "\n").encode("utf-8")
    if canonical != content:
        reject("manifest-encoding")
    return manifest


def validate_member(member: tarfile.TarInfo, name: str, mode: int, max_size: int) -> None:
    if (
        member.name != name
        or member.type != tarfile.REGTYPE
        or member.mode != mode
        or member.uid != 0
        or member.gid != 0
        or member.uname != ""
        or member.gname != ""
        or member.mtime != 0
        or member.linkname
        or member.pax_headers
        or member.size < 0
        or member.size > max_size
    ):
        reject("archive-member")


def hash_member(archive: tarfile.TarFile, member: tarfile.TarInfo) -> tuple[str, int]:
    source = archive.extractfile(member)
    if source is None:
        reject("archive-member")
    digest = hashlib.sha256()
    size = 0
    with source:
        while chunk := source.read(1024 * 1024):
            size += len(chunk)
            if size > member.size or size > MAX_BINARY_BYTES:
                reject("binary-size")
            digest.update(chunk)
    if size != member.size:
        reject("binary-size")
    return digest.hexdigest(), size


def archive_snapshot(info: os.stat_result) -> tuple[int, int, int, int, int, int]:
    return (info.st_dev, info.st_ino, info.st_size, info.st_mtime_ns, info.st_ctime_ns, info.st_mode)


def expected_archive_size(manifest_size: int, binary_size: int) -> int:
    round_block = lambda size: ((size + 511) // 512) * 512
    content_size = 512 + round_block(manifest_size) + 512 + round_block(binary_size) + 1024
    return ((content_size + tarfile.RECORDSIZE - 1) // tarfile.RECORDSIZE) * tarfile.RECORDSIZE


def validate_ustar_header(descriptor: int, member: tarfile.TarInfo) -> None:
    if not hasattr(os, "pread"):
        reject("platform")
    try:
        actual = os.pread(descriptor, 512, member.offset)
        expected = member.tobuf(format=tarfile.USTAR_FORMAT)
    except (OSError, tarfile.TarError, ValueError):
        reject("archive-format")
    if len(actual) != 512 or actual != expected[:512]:
        reject("archive-format")


def verify_bundle(bundle_path: Path, candidate: str, source_sha: str) -> str:
    if not SHA_PATTERN.fullmatch(candidate) or not SHA_PATTERN.fullmatch(source_sha):
        reject("usage")
    if not bundle_path.is_absolute():
        reject("path")
    verify_directory_chain(bundle_path.parent)
    if not hasattr(os, "O_NOFOLLOW"):
        reject("platform")

    try:
        descriptor = os.open(
            bundle_path,
            os.O_RDONLY | os.O_CLOEXEC | os.O_NOFOLLOW | os.O_NONBLOCK,
        )
    except OSError:
        reject("bundle")

    try:
        before = os.fstat(descriptor)
        if (
            not stat.S_ISREG(before.st_mode)
            or before.st_uid != os.getuid()
            or stat.S_IMODE(before.st_mode) != 0o400
            or before.st_size <= 0
            or before.st_size > MAX_ARCHIVE_BYTES
        ):
            reject("bundle-permissions")

        with os.fdopen(os.dup(descriptor), "rb") as stream:
            try:
                with tarfile.open(fileobj=stream, mode="r:") as archive:
                    manifest_member = archive.next()
                    if manifest_member is None:
                        reject("archive")
                    validate_ustar_header(descriptor, manifest_member)
                    validate_member(manifest_member, "manifest.json", 0o400, MAX_MANIFEST_BYTES)
                    if manifest_member.size == 0:
                        reject("manifest-size")

                    binary_member = archive.next()
                    if binary_member is None:
                        reject("archive")
                    validate_ustar_header(descriptor, binary_member)
                    validate_member(binary_member, "orion-server", 0o500, MAX_BINARY_BYTES)

                    extra_member = archive.next()
                    if extra_member is not None:
                        reject("archive-members")

                    manifest_stream = archive.extractfile(manifest_member)
                    if manifest_stream is None:
                        reject("manifest")
                    with manifest_stream:
                        manifest_bytes = manifest_stream.read(MAX_MANIFEST_BYTES + 1)
                    manifest = read_manifest(
                        manifest_bytes,
                        candidate,
                        source_sha,
                        bundle_path.name,
                    )
                    if binary_member.size != manifest["binary_size"]:
                        reject("binary-size")
                    digest, size = hash_member(archive, binary_member)
                    if digest != manifest["binary_sha256"] or size != manifest["binary_size"]:
                        reject("binary-digest")
                    build_id = str(manifest["build_id"])
            except (tarfile.TarError, EOFError, OSError):
                reject("archive")

        after = os.fstat(descriptor)
        if archive_snapshot(before) != archive_snapshot(after):
            reject("bundle-changed")
        binary_end = binary_member.offset_data + ((size + 511) // 512) * 512
        expected_second_offset = 512 + ((len(manifest_bytes) + 511) // 512) * 512
        if (
            manifest_member.offset != 0
            or manifest_member.offset_data != 512
            or binary_member.offset != expected_second_offset
            or binary_member.offset_data != binary_member.offset + 512
            or before.st_size != expected_archive_size(len(manifest_bytes), size)
        ):
            reject("archive-size")
        manifest_padding_start = manifest_member.offset_data + manifest_member.size
        manifest_padding = os.pread(
            descriptor,
            binary_member.offset - manifest_padding_start,
            manifest_padding_start,
        )
        if len(manifest_padding) != binary_member.offset - manifest_padding_start or any(manifest_padding):
            reject("archive-padding")
        tail = os.pread(descriptor, before.st_size - binary_end, binary_end)
        if len(tail) != before.st_size - binary_end or any(tail):
            reject("archive-padding")
        return build_id
    finally:
        os.close(descriptor)


def parse_args(argv: list[str]) -> tuple[Path, str, str]:
    values: dict[str, str] = {}
    position = 0
    while position < len(argv):
        option = argv[position]
        if option not in {"--bundle", "--candidate", "--source-sha"}:
            reject("usage")
        if option in values or position + 1 >= len(argv):
            reject("usage")
        values[option] = argv[position + 1]
        position += 2
    if set(values) != {"--bundle", "--candidate", "--source-sha"}:
        reject("usage")
    if not Path(values["--bundle"]).is_absolute():
        reject("usage")
    if not SHA_PATTERN.fullmatch(values["--candidate"]) or not SHA_PATTERN.fullmatch(values["--source-sha"]):
        reject("usage")
    return Path(values["--bundle"]), values["--candidate"], values["--source-sha"]


def verify_entrypoint() -> None:
    if not sys.argv or not sys.argv[0]:
        reject("entrypoint")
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
            reject("entrypoint")
    except OSError:
        reject("entrypoint")


def main(argv: list[str]) -> int:
    try:
        verify_entrypoint()
        bundle, candidate, source_sha = parse_args(argv)
        build_id = verify_bundle(bundle, candidate, source_sha)
    except BundleError as error:
        sys.stderr.write(f"local build bundle rejected: {error.reason}\n")
        return 2
    except OSError:
        sys.stderr.write("local build bundle rejected: io\n")
        return 2
    sys.stdout.write(build_id + "\n")
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
