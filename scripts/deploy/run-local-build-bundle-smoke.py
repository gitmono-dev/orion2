#!/usr/bin/env python3
"""Run the local integration suite against a verified build bundle binary."""

from __future__ import annotations

import argparse
import hashlib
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
ROOT = SCRIPT_DIR.parents[1]
VERIFIER = SCRIPT_DIR / "verify-local-build-bundle.py"
INTEGRATION_RUNNER = ROOT / "scripts/ci/run-integration.sh"
CLEANUP_CHECK = ROOT / "scripts/test-infra/assert-cleaned.sh"
SHA_PATTERN = re.compile(r"^[0-9a-f]{40}$")
DIGEST_PATTERN = re.compile(r"^[0-9a-f]{64}$")
RUN_ID_PATTERN = re.compile(r"^[a-z0-9][a-z0-9-]{0,48}$")
MAX_MANIFEST_BYTES = 65_536
MAX_BINARY_BYTES = 2 * 1024 * 1024 * 1024
MAX_ARCHIVE_BYTES = MAX_BINARY_BYTES + MAX_MANIFEST_BYTES + 32_768
MANIFEST_KEYS = {
    "schema",
    "build_id",
    "binary_sha256",
    "binary_size",
    "candidate_sha",
    "source_sha",
}


class SmokeError(Exception):
    def __init__(self, reason: str) -> None:
        self.reason = reason


def reject(reason: str) -> None:
    raise SmokeError(reason)


def parse_args(argv: list[str]) -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bundle", required=True)
    parser.add_argument("--candidate", required=True)
    parser.add_argument("--source-sha", required=True)
    parser.add_argument("--run-id", required=True)
    args = parser.parse_args(argv)
    if not SHA_PATTERN.fullmatch(args.candidate) or not SHA_PATTERN.fullmatch(args.source_sha):
        parser.error("candidate and source-sha must be 40 lowercase hexadecimal characters")
    if not RUN_ID_PATTERN.fullmatch(args.run_id):
        parser.error("run-id must match [a-z0-9][a-z0-9-]{0,48}")
    bundle = Path(args.bundle)
    if not bundle.is_absolute():
        parser.error("bundle must be an absolute path")
    args.bundle = bundle
    return args


def verify_with_prd12(bundle: Path, candidate: str, source_sha: str) -> str:
    try:
        result = subprocess.run(
            [
                sys.executable,
                str(VERIFIER),
                "--bundle",
                str(bundle),
                "--candidate",
                candidate,
                "--source-sha",
                source_sha,
            ],
            check=False,
            capture_output=True,
            text=True,
        )
    except OSError as error:
        raise SmokeError("verifier") from error
    if result.returncode != 0 or result.stderr:
        reject("bundle-verification")
    build_id = result.stdout.removesuffix("\n")
    if result.stdout != build_id + "\n" or not re.fullmatch(r"sha256-[0-9a-f]{64}", build_id):
        reject("bundle-verification")
    return build_id


def reject_duplicate_keys(pairs: list[tuple[str, object]]) -> dict[str, object]:
    result: dict[str, object] = {}
    for key, value in pairs:
        if key in result:
            reject("manifest")
        result[key] = value
    return result


def stat_snapshot(info: os.stat_result) -> tuple[int, int, int, int, int, int]:
    return (info.st_dev, info.st_ino, info.st_size, info.st_mtime_ns, info.st_ctime_ns, info.st_mode)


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
        or member.size <= 0
        or member.size > max_size
    ):
        reject("archive-member")


def validate_ustar_header(descriptor: int, member: tarfile.TarInfo) -> None:
    try:
        actual = os.pread(descriptor, 512, member.offset)
        expected = member.tobuf(format=tarfile.USTAR_FORMAT)
    except (OSError, tarfile.TarError, ValueError) as error:
        raise SmokeError("archive-format") from error
    if len(actual) != 512 or actual != expected[:512]:
        reject("archive-format")


def parse_manifest(content: bytes, candidate: str, source_sha: str, build_id: str) -> dict[str, object]:
    if not content or len(content) > MAX_MANIFEST_BYTES or not content.endswith(b"\n"):
        reject("manifest-size")
    try:
        manifest = json.loads(content, object_pairs_hook=reject_duplicate_keys)
    except (UnicodeDecodeError, json.JSONDecodeError, TypeError, ValueError) as error:
        raise SmokeError("manifest") from error
    if not isinstance(manifest, dict) or set(manifest) != MANIFEST_KEYS:
        reject("manifest")
    digest = manifest["binary_sha256"]
    size = manifest["binary_size"]
    if (
        manifest["schema"] != "orion2.build-bundle.v1"
        or not isinstance(digest, str)
        or not DIGEST_PATTERN.fullmatch(digest)
        or manifest["build_id"] != f"sha256-{digest}"
        or manifest["build_id"] != build_id
        or not isinstance(size, int)
        or isinstance(size, bool)
        or not 0 < size <= MAX_BINARY_BYTES
        or manifest["candidate_sha"] != candidate
        or manifest["source_sha"] != source_sha
    ):
        reject("manifest-identity")
    canonical = (json.dumps(manifest, separators=(",", ":"), sort_keys=True) + "\n").encode("utf-8")
    if canonical != content:
        reject("manifest-encoding")
    return manifest


def copy_binary_member(
    source: BinaryIO,
    destination: Path,
    expected_digest: str,
    expected_size: int,
) -> None:
    if not hasattr(os, "O_NOFOLLOW"):
        reject("platform")
    try:
        descriptor = os.open(
            destination,
            os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_CLOEXEC | os.O_NOFOLLOW,
            0o500,
        )
    except OSError as error:
        raise SmokeError("extract") from error

    digest = hashlib.sha256()
    size = 0
    try:
        with os.fdopen(descriptor, "wb") as output:
            while chunk := source.read(1024 * 1024):
                size += len(chunk)
                if size > expected_size or size > MAX_BINARY_BYTES:
                    reject("binary-size")
                digest.update(chunk)
                output.write(chunk)
            if size != expected_size or digest.hexdigest() != expected_digest:
                reject("binary-digest")
            output.flush()
            os.fsync(output.fileno())
            os.fchmod(output.fileno(), 0o500)
    except BaseException:
        try:
            destination.unlink()
        except OSError:
            pass
        raise


def extract_verified_binary(
    bundle: Path,
    candidate: str,
    source_sha: str,
    destination: Path,
) -> str:
    build_id = verify_with_prd12(bundle, candidate, source_sha)
    if not hasattr(os, "O_NOFOLLOW") or not hasattr(os, "pread"):
        reject("platform")
    try:
        descriptor = os.open(bundle, os.O_RDONLY | os.O_CLOEXEC | os.O_NOFOLLOW | os.O_NONBLOCK)
    except OSError as error:
        raise SmokeError("bundle") from error
    extracted = False
    try:
        before = os.fstat(descriptor)
        if (
            not stat.S_ISREG(before.st_mode)
            or before.st_uid != os.getuid()
            or stat.S_IMODE(before.st_mode) != 0o400
            or before.st_size <= 0
            or before.st_size > MAX_ARCHIVE_BYTES
            or bundle.name != f"orion-server-{build_id}.tar"
        ):
            reject("bundle-permissions")

        try:
            with os.fdopen(os.dup(descriptor), "rb") as stream:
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
                    if archive.next() is not None:
                        reject("archive-members")

                    manifest_stream = archive.extractfile(manifest_member)
                    binary_stream = archive.extractfile(binary_member)
                    if manifest_stream is None or binary_stream is None:
                        reject("archive-member")
                    with manifest_stream:
                        manifest_bytes = manifest_stream.read(MAX_MANIFEST_BYTES + 1)
                    manifest = parse_manifest(manifest_bytes, candidate, source_sha, build_id)
                    if binary_member.size != manifest["binary_size"]:
                        reject("binary-size")
                    with binary_stream:
                        copy_binary_member(
                            binary_stream,
                            destination,
                            str(manifest["binary_sha256"]),
                            int(manifest["binary_size"]),
                        )
                    extracted = True
        except (tarfile.TarError, EOFError, OSError) as error:
            raise SmokeError("archive") from error

        after = os.fstat(descriptor)
        if stat_snapshot(before) != stat_snapshot(after):
            reject("bundle-changed")
        info = destination.lstat()
        if (
            not stat.S_ISREG(info.st_mode)
            or stat.S_ISLNK(info.st_mode)
            or info.st_uid != os.getuid()
            or stat.S_IMODE(info.st_mode) != 0o500
            or info.st_size != manifest["binary_size"]
        ):
            reject("extract")
    except BaseException:
        if extracted:
            try:
                destination.unlink()
            except OSError:
                pass
        raise
    finally:
        os.close(descriptor)
    return build_id


def execute(command: list[str], cwd: Path, env: dict[str, str]) -> int:
    try:
        return subprocess.run(command, cwd=cwd, env=env, check=False).returncode
    except OSError:
        return 127


def run_smoke(bundle: Path, candidate: str, source_sha: str, run_id: str) -> int:
    if not bundle.is_absolute() or not SHA_PATTERN.fullmatch(candidate) or not SHA_PATTERN.fullmatch(source_sha):
        reject("arguments")
    if not RUN_ID_PATTERN.fullmatch(run_id):
        reject("run-id")
    if not INTEGRATION_RUNNER.is_file() or not CLEANUP_CHECK.is_file():
        reject("runner")

    env = os.environ.copy()
    env["RUN_ID"] = run_id
    preflight = execute([str(CLEANUP_CHECK)], ROOT, env)
    if preflight != 0:
        reject("run-id-in-use")

    target = ROOT / "target"
    try:
        target_info = target.lstat()
    except OSError as error:
        raise SmokeError("temporary-root") from error
    if (
        not stat.S_ISDIR(target_info.st_mode)
        or stat.S_ISLNK(target_info.st_mode)
        or target_info.st_uid != os.getuid()
        or stat.S_IMODE(target_info.st_mode) & 0o022
    ):
        reject("temporary-root")

    runner_status = 1
    cleanup_status = 1
    with tempfile.TemporaryDirectory(prefix=".local-build-bundle-smoke-", dir=target) as temporary:
        binary_path = Path(temporary) / "orion-server"
        build_id = extract_verified_binary(bundle, candidate, source_sha, binary_path)
        env["ORION_SERVER_BIN"] = str(binary_path)
        print(f"running verified local build bundle {build_id} with RUN_ID={run_id}")
        runner_status = execute([str(INTEGRATION_RUNNER)], ROOT, env)
    cleanup_status = execute([str(CLEANUP_CHECK)], ROOT, env)
    if cleanup_status != 0:
        print("test infrastructure cleanup verification failed", file=sys.stderr)
        return 1
    if runner_status != 0:
        return runner_status
    print("local build bundle runtime smoke passed")
    return 0


def main(argv: list[str] | None = None) -> int:
    try:
        args = parse_args(sys.argv[1:] if argv is None else argv)
        return run_smoke(args.bundle, args.candidate, args.source_sha, args.run_id)
    except SmokeError as error:
        print(f"local build bundle smoke failed: {error.reason}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
