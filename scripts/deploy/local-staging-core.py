#!/usr/bin/env python3
"""Bind local build/worker identities to the existing staging protocol smoke."""

from __future__ import annotations

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import stat
import subprocess
import sys
import tarfile
import tempfile
import importlib.util

SCRIPT_DIR = Path(__file__).resolve().parent
sys.path.insert(0, str(SCRIPT_DIR))
def load_sibling(name: str, filename: str):
    spec = importlib.util.spec_from_file_location(name, SCRIPT_DIR / filename)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    spec.loader.exec_module(module)
    return module


smoke_driver = load_sibling("local_staging_bundle_driver", "run-local-build-bundle-smoke.py")
bundle_verifier = load_sibling("local_staging_bundle_verifier", "verify-local-build-bundle.py")
extract_verified_binary = smoke_driver.extract_verified_binary
BundleError = bundle_verifier.BundleError
expected_archive_size = bundle_verifier.expected_archive_size
read_manifest = bundle_verifier.read_manifest
validate_member = bundle_verifier.validate_member
validate_ustar_header = bundle_verifier.validate_ustar_header
verify_directory_chain = bundle_verifier.verify_directory_chain

SCHEMA = "orion2.local-staging-core-input.v1"
COMPLETION_SCHEMA = "orion2.local-staging-core-result.v1"
SHA256_RE = re.compile(r"[0-9a-f]{64}")
SHA_RE = re.compile(r"[0-9a-f]{40}")
RUN_ID_RE = re.compile(r"[a-z0-9][a-z0-9-]{0,47}")
VERSION_RE = re.compile(r"[0-9]+\.[0-9]+\.[0-9]+")
SNAPSHOT_KEYS = {
    "schema", "build_id", "binary_sha256", "bundle_sha256", "worker_sha256", "worker_version",
    "candidate_sha", "deployment_sha",
}


class CoreError(ValueError):
    pass


def canonical(value: object) -> bytes:
    return (json.dumps(value, sort_keys=True, separators=(",", ":")) + "\n").encode()


def stream_sha256(path: Path) -> str:
    digest = hashlib.sha256()
    descriptor = os.open(path, os.O_RDONLY | os.O_CLOEXEC | os.O_NOFOLLOW)
    try:
        while chunk := os.read(descriptor, 1024 * 1024):
            digest.update(chunk)
    finally:
        os.close(descriptor)
    return digest.hexdigest()


def read_snapshot(path: Path) -> dict[str, str]:
    if not path.is_absolute() or path.name != "core-input.json":
        raise CoreError("snapshot-path")
    verify_directory_chain(path.parent)
    try:
        before = path.lstat()
        if not stat.S_ISREG(before.st_mode) or stat.S_ISLNK(before.st_mode):
            raise CoreError("snapshot-file")
        if stat.S_IMODE(before.st_mode) != 0o600 or before.st_uid != os.getuid():
            raise CoreError("snapshot-permissions")
        descriptor = os.open(path, os.O_RDONLY | os.O_CLOEXEC | os.O_NOFOLLOW)
        with os.fdopen(descriptor, "rb") as source:
            content = source.read(8193)
    except OSError as error:
        raise CoreError("snapshot-read") from error
    if len(content) > 8192:
        raise CoreError("snapshot-size")
    try:
        document = json.loads(content)
    except (UnicodeDecodeError, json.JSONDecodeError) as error:
        raise CoreError("snapshot-json") from error
    if not isinstance(document, dict) or set(document) != SNAPSHOT_KEYS:
        raise CoreError("snapshot-fields")
    if canonical(document) != content or document["schema"] != SCHEMA:
        raise CoreError("snapshot-encoding")
    for name in ("bundle_sha256", "worker_sha256"):
        if not isinstance(document[name], str) or not SHA256_RE.fullmatch(document[name]):
            raise CoreError("snapshot-digest")
    if document["build_id"] != "sha256-" + document["binary_sha256"]:
        raise CoreError("snapshot-build-id")
    if not SHA_RE.fullmatch(document["candidate_sha"]):
        raise CoreError("snapshot-source")
    if document["deployment_sha"] != document["candidate_sha"]:
        raise CoreError("snapshot-deployment")
    if not VERSION_RE.fullmatch(document["worker_version"]):
        raise CoreError("snapshot-version")
    return document


def verified_bundle(path: Path, candidate: str) -> str:
    verify_directory_chain(path.parent)
    descriptor = os.open(path, os.O_RDONLY | os.O_CLOEXEC | os.O_NOFOLLOW)
    try:
        before = os.fstat(descriptor)
        if not stat.S_ISREG(before.st_mode) or stat.S_IMODE(before.st_mode) != 0o400:
            raise CoreError("bundle-permissions")
        with os.fdopen(os.dup(descriptor), "rb") as stream:
            with tarfile.open(fileobj=stream, mode="r:") as archive:
                manifest_member = archive.next()
                binary_member = archive.next()
                if manifest_member is None or binary_member is None or archive.next() is not None:
                    raise CoreError("bundle-members")
                validate_ustar_header(descriptor, manifest_member)
                validate_ustar_header(descriptor, binary_member)
                validate_member(manifest_member, "manifest.json", 0o400, 65536)
                validate_member(binary_member, "orion-server", 0o500, 2 * 1024**3)
                manifest_source = archive.extractfile(manifest_member)
                binary_source = archive.extractfile(binary_member)
                if manifest_source is None or binary_source is None:
                    raise CoreError("bundle-member")
                with manifest_source:
                    manifest_bytes = manifest_source.read(65537)
                manifest = read_manifest(manifest_bytes, candidate, candidate, path.name)
                digest = hashlib.sha256()
                size = 0
                with binary_source:
                    while chunk := binary_source.read(1024 * 1024):
                        digest.update(chunk)
                        size += len(chunk)
                if size != manifest["binary_size"] or digest.hexdigest() != manifest["binary_sha256"]:
                    raise CoreError("bundle-digest")
                if before.st_size != expected_archive_size(len(manifest_bytes), size):
                    raise CoreError("bundle-size")
        return str(manifest["build_id"])
    except (OSError, tarfile.TarError, BundleError) as error:
        raise CoreError("bundle") from error
    finally:
        os.close(descriptor)


def worker_identity(path: Path) -> tuple[str, str]:
    verify_directory_chain(path.parent)
    descriptor = os.open(path, os.O_RDONLY | os.O_CLOEXEC | os.O_NOFOLLOW)
    try:
        before = os.fstat(descriptor)
        if not stat.S_ISREG(before.st_mode) or not before.st_mode & stat.S_IXUSR:
            raise CoreError("worker-file")
        digest = hashlib.sha256()
        while chunk := os.read(descriptor, 1024 * 1024):
            digest.update(chunk)
        after = os.fstat(descriptor)
        if (before.st_dev, before.st_ino, before.st_size, before.st_mtime_ns) != (
            after.st_dev, after.st_ino, after.st_size, after.st_mtime_ns
        ):
            raise CoreError("worker-changed")
    finally:
        os.close(descriptor)
    result = subprocess.run(
        [str(path), "--version"], check=False, capture_output=True, text=True, timeout=10
    )
    lines = result.stdout.splitlines()
    if result.returncode != 0 or result.stderr or len(lines) != 1:
        raise CoreError("worker-version")
    match = re.fullmatch(r"staging-worker ([0-9]+\.[0-9]+\.[0-9]+)", lines[0])
    if match is None:
        raise CoreError("worker-version")
    return digest.hexdigest(), match.group(1)


def create_snapshot(bundle: Path, worker: Path, candidate: str, output: Path) -> None:
    if not bundle.is_absolute() or not worker.is_absolute() or not SHA_RE.fullmatch(candidate):
        raise CoreError("arguments")
    if not output.is_absolute() or output.name != "core-input.json":
        raise CoreError("snapshot-path")
    verify_directory_chain(output.parent)
    build_id = verified_bundle(bundle, candidate)
    worker_sha256, worker_version = worker_identity(worker)
    snapshot = {
        "schema": SCHEMA,
        "build_id": build_id,
        "binary_sha256": build_id.removeprefix("sha256-"),
        "bundle_sha256": stream_sha256(bundle),
        "worker_sha256": worker_sha256,
        "worker_version": worker_version,
        "candidate_sha": candidate,
        "deployment_sha": candidate,
    }
    descriptor = os.open(output, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_CLOEXEC | os.O_NOFOLLOW, 0o600)
    with os.fdopen(descriptor, "wb") as destination:
        destination.write(canonical(snapshot))
        destination.flush()
        os.fsync(destination.fileno())
    if read_snapshot(output) != snapshot:
        raise CoreError("snapshot-readback")


def run_protocol(root: Path, bundle: Path, snapshot_path: Path, worker: Path) -> None:
    snapshot = read_snapshot(snapshot_path)
    run_id = os.environ.get("RUN_ID", "")
    if not RUN_ID_RE.fullmatch(run_id):
        raise CoreError("run-id")
    if verified_bundle(bundle, snapshot["candidate_sha"]) != snapshot["build_id"]:
        raise CoreError("snapshot-bundle")
    if stream_sha256(bundle) != snapshot["bundle_sha256"]:
        raise CoreError("snapshot-bundle-digest")
    if worker_identity(worker)[0] != snapshot["worker_sha256"]:
        raise CoreError("snapshot-worker")
    with tempfile.TemporaryDirectory(prefix=".core-server-", dir=snapshot_path.parent) as temporary:
        server = Path(temporary) / "orion-server"
        if extract_verified_binary(bundle, snapshot["candidate_sha"], snapshot["candidate_sha"], server) != snapshot["build_id"]:
            raise CoreError("server-digest")
        environment = os.environ.copy()
        environment.update(ORION_SERVER_BIN=str(server), ORION_STAGING_WORKER_BIN=str(worker))
        result = subprocess.run(
            [str(root / "scripts/deploy/staging-worker-smoke.sh"), "protocol"],
            cwd=root, env=environment, check=False,
        )
    if result.returncode != 0:
        raise CoreError(f"protocol-exit-{result.returncode}")
    result_record = {
        "schema": COMPLETION_SCHEMA,
        "run_id": run_id,
        "snapshot_sha256": hashlib.sha256(snapshot_path.read_bytes()).hexdigest(),
        "proxy_health": "ok", "ready": "ok", "ws_register": "ok", "ws_ack": "ok",
        "output": "ok", "target_status": "ok", "complete": "ok",
    }
    path = snapshot_path.parent / "core-result.json"
    descriptor = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_CLOEXEC | os.O_NOFOLLOW, 0o600)
    with os.fdopen(descriptor, "wb") as destination:
        destination.write(canonical(result_record))
        destination.flush()
        os.fsync(destination.fileno())
    if json.loads(path.read_bytes()) != result_record:
        raise CoreError("result-readback")
    print("local staging core: proxy_health=ok ready=ok ws_register=ok ws_ack=ok output=ok target_status=ok complete=ok")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("command", choices=("create-snapshot", "check-snapshot", "run"))
    parser.add_argument("--root", type=Path, default=SCRIPT_DIR.parents[1])
    parser.add_argument("--bundle", required=True, type=Path)
    parser.add_argument("--worker", required=True, type=Path)
    parser.add_argument("--candidate")
    parser.add_argument("--snapshot", required=True, type=Path)
    args = parser.parse_args()
    try:
        if args.command == "create-snapshot":
            if args.candidate is None:
                raise CoreError("candidate-required")
            create_snapshot(args.bundle, args.worker, args.candidate, args.snapshot)
            print(args.snapshot)
        elif args.command == "check-snapshot":
            print(read_snapshot(args.snapshot)["build_id"])
        else:
            run_protocol(args.root, args.bundle, args.snapshot, args.worker)
        return 0
    except (CoreError, BundleError, OSError, subprocess.SubprocessError) as error:
        print(f"local staging core rejected: {error}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    raise SystemExit(main())
