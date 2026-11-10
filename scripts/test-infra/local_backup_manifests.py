"""Local-only backup fixture manifest integrity checks."""

from __future__ import annotations

import hashlib
import json
import os
from pathlib import Path
import re
import stat
import tempfile
from typing import Any


SCHEMA = "orion2.backup-fixture-manifest.v1"
RUN_ID_RE = re.compile(r"^[a-z0-9][a-z0-9-]{0,47}$")
SHA256_RE = re.compile(r"^[0-9a-f]{64}$")
BACKUP_MEMBERS = (
    "scripts/test-infra/local_backup_freeze.py",
    "scripts/test-infra/local_backup_maintenance.py",
    "scripts/test-infra/local_backup_repository.py",
    "scripts/test-infra/local_backup_schedule.py",
    "scripts/test-infra/local_encrypted_backup.py",
    "scripts/test-infra/test_local_backup_freeze.py",
    "scripts/test-infra/test_local_backup_maintenance.py",
    "scripts/test-infra/test_local_backup_repository.py",
    "scripts/test-infra/test_local_backup_schedule.py",
    "scripts/test-infra/test_local_encrypted_backup.py",
)
EXCLUDED_MEMBERS = (
    "scripts/deploy/backup.sh",
    "scripts/deploy/bootstrap-backup.sh",
    "scripts/deploy/bootstrap-restore-db.sh",
    "scripts/deploy/bootstrap-storage.sh",
    "scripts/deploy/freeze-writes.sh",
    "scripts/deploy/prune-backups.sh",
    "scripts/deploy/restore.sh",
    "scripts/deploy/unfreeze-writes.sh",
)
MAX_MANIFEST_BYTES = 64 * 1024


class BackupManifestError(ValueError):
    """Raised when a local backup manifest fixture is invalid."""


def _reject(reason: str) -> None:
    raise BackupManifestError(reason)


def _canonical_json(value: Any) -> bytes:
    try:
        return (
            json.dumps(
                value,
                ensure_ascii=False,
                allow_nan=False,
                sort_keys=True,
                separators=(",", ":"),
            )
            + "\n"
        ).encode("utf-8")
    except (TypeError, ValueError, UnicodeEncodeError) as error:
        raise BackupManifestError("invalid-manifest-value") from error


def _canonical_directory(path: Path, reason: str) -> Path:
    if not path.is_absolute():
        _reject(reason)
    try:
        metadata = path.lstat()
        canonical = path.resolve(strict=True)
    except OSError as error:
        raise BackupManifestError(reason) from error
    if (
        canonical != path
        or stat.S_ISLNK(metadata.st_mode)
        or not stat.S_ISDIR(metadata.st_mode)
    ):
        _reject(reason)

    current = path
    while True:
        try:
            ancestor = current.lstat()
        except OSError as error:
            raise BackupManifestError(reason) from error
        if stat.S_ISLNK(ancestor.st_mode) or not stat.S_ISDIR(ancestor.st_mode):
            _reject(reason)
        if current == current.parent:
            break
        current = current.parent
    return path


def _canonical_source_root(path: Path) -> Path:
    return _canonical_directory(path, "invalid-source-root")


def _read_member(root: Path, relative: str) -> dict[str, str | int]:
    parts = relative.split("/")
    if not parts or any(part in ("", ".", "..") for part in parts):
        _reject("invalid-backup-member-path")

    path = root
    expected_info: os.stat_result | None = None
    for index, part in enumerate(parts):
        path = path / part
        try:
            info = path.lstat()
        except OSError as error:
            raise BackupManifestError("missing-backup-member") from error
        if stat.S_ISLNK(info.st_mode):
            _reject("symlink-backup-member")
        is_last = index == len(parts) - 1
        if (is_last and not stat.S_ISREG(info.st_mode)) or (
            not is_last and not stat.S_ISDIR(info.st_mode)
        ):
            _reject("invalid-backup-member-type")
        expected_info = info

    if expected_info is None:
        _reject("invalid-backup-member-path")
    try:
        if path.resolve(strict=True) != path or path.relative_to(root) is None:
            _reject("noncanonical-backup-member")
        descriptor = os.open(path, os.O_RDONLY | os.O_CLOEXEC | os.O_NOFOLLOW)
    except BackupManifestError:
        raise
    except (OSError, ValueError) as error:
        raise BackupManifestError("invalid-backup-member") from error

    digest = hashlib.sha256()
    total = 0
    try:
        opened = os.fstat(descriptor)
        if (
            not stat.S_ISREG(opened.st_mode)
            or (opened.st_dev, opened.st_ino) != (expected_info.st_dev, expected_info.st_ino)
        ):
            _reject("changed-backup-member")
        while chunk := os.read(descriptor, 1024 * 1024):
            total += len(chunk)
            digest.update(chunk)
        after = os.fstat(descriptor)
        if (
            (after.st_dev, after.st_ino, after.st_size, after.st_mtime_ns)
            != (opened.st_dev, opened.st_ino, opened.st_size, opened.st_mtime_ns)
            or total != after.st_size
        ):
            _reject("changed-backup-member")
    finally:
        os.close(descriptor)

    return {"path": relative, "size": total, "sha256": digest.hexdigest()}


def _member_snapshot(root: Path) -> list[dict[str, str | int]]:
    actual = [_read_member(root, relative) for relative in BACKUP_MEMBERS]
    if [entry["path"] for entry in actual] != sorted(BACKUP_MEMBERS):
        _reject("invalid-backup-member-order")
    return actual


def _body(run_id: str, members: list[dict[str, str | int]]) -> dict[str, Any]:
    return {
        "component": "backup-fixtures",
        "members": members,
        "run_id": run_id,
        "schema": SCHEMA,
    }


def _envelope(body: dict[str, Any]) -> dict[str, Any]:
    return {
        "manifest": body,
        "manifest_sha256": hashlib.sha256(_canonical_json(body)).hexdigest(),
    }


def _duplicate_rejecting_object(pairs: list[tuple[str, Any]]) -> dict[str, Any]:
    result: dict[str, Any] = {}
    for key, value in pairs:
        if key in result:
            _reject("duplicate-manifest-key")
        result[key] = value
    return result


def _read_manifest_bytes(path: Path, run_id: str) -> bytes:
    if path.name != "backup-fixture.manifest.json" or path.parent.name != run_id:
        _reject("run-id-manifest-scope-mismatch")
    _canonical_directory(path.parent, "invalid-manifest-directory")
    try:
        metadata = path.lstat()
        if stat.S_ISLNK(metadata.st_mode) or not stat.S_ISREG(metadata.st_mode):
            _reject("invalid-manifest-file")
        if (
            metadata.st_uid != os.getuid()
            or stat.S_IMODE(metadata.st_mode) != 0o600
            or metadata.st_size > MAX_MANIFEST_BYTES
        ):
            _reject("invalid-manifest-file")
        descriptor = os.open(path, os.O_RDONLY | os.O_CLOEXEC | os.O_NOFOLLOW)
    except BackupManifestError:
        raise
    except OSError as error:
        raise BackupManifestError("invalid-manifest-file") from error
    try:
        opened = os.fstat(descriptor)
        if (
            not stat.S_ISREG(opened.st_mode)
            or opened.st_uid != os.getuid()
            or stat.S_IMODE(opened.st_mode) != 0o600
            or (opened.st_dev, opened.st_ino) != (metadata.st_dev, metadata.st_ino)
        ):
            _reject("invalid-manifest-file")
        content = bytearray()
        while chunk := os.read(descriptor, 4096):
            content.extend(chunk)
            if len(content) > MAX_MANIFEST_BYTES:
                _reject("manifest-too-large")
    finally:
        os.close(descriptor)
    return bytes(content)


def verify_backup_manifest(source_root: Path, run_id: str, manifest_path: Path) -> str:
    if not isinstance(run_id, str) or RUN_ID_RE.fullmatch(run_id) is None:
        _reject("invalid-run-id")
    root = _canonical_source_root(Path(source_root))
    path = Path(manifest_path)
    if not path.is_absolute():
        _reject("invalid-manifest-path")
    encoded = _read_manifest_bytes(path, run_id)
    try:
        envelope = json.loads(
            encoded.decode("utf-8"), object_pairs_hook=_duplicate_rejecting_object
        )
    except BackupManifestError:
        raise
    except (UnicodeDecodeError, json.JSONDecodeError) as error:
        raise BackupManifestError("invalid-manifest-json") from error
    if not isinstance(envelope, dict) or set(envelope) != {"manifest", "manifest_sha256"}:
        _reject("invalid-manifest-envelope")
    body = envelope["manifest"]
    if not isinstance(body, dict) or set(body) != {"component", "members", "run_id", "schema"}:
        _reject("invalid-manifest-body")
    if body["schema"] != SCHEMA or body["component"] != "backup-fixtures" or body["run_id"] != run_id:
        _reject("manifest-identity-mismatch")
    manifest_sha = envelope["manifest_sha256"]
    expected_sha = hashlib.sha256(_canonical_json(body)).hexdigest()
    if not isinstance(manifest_sha, str) or SHA256_RE.fullmatch(manifest_sha) is None:
        _reject("invalid-manifest-digest")
    if manifest_sha != expected_sha:
        _reject("manifest-digest-mismatch")
    if _canonical_json(envelope) != encoded:
        _reject("noncanonical-manifest-encoding")

    members = body["members"]
    if not isinstance(members, list) or len(members) != len(BACKUP_MEMBERS):
        _reject("backup-member-set-mismatch")
    for member in members:
        if not isinstance(member, dict) or set(member) != {"path", "sha256", "size"}:
            _reject("invalid-backup-member-record")
        if (
            not isinstance(member["path"], str)
            or not isinstance(member["size"], int)
            or isinstance(member["size"], bool)
            or member["size"] < 0
            or not isinstance(member["sha256"], str)
            or SHA256_RE.fullmatch(member["sha256"]) is None
        ):
            _reject("invalid-backup-member-record")
    expected = _member_snapshot(root)
    if members != expected:
        _reject("backup-member-integrity-mismatch")
    return manifest_sha


def create_backup_manifest(source_root: Path, run_id: str, temporary_root: Path) -> Path:
    if not isinstance(run_id, str) or RUN_ID_RE.fullmatch(run_id) is None:
        _reject("invalid-run-id")
    root = _canonical_source_root(Path(source_root))
    temp_root = _canonical_directory(Path(temporary_root), "invalid-temporary-root")
    system_temp = Path(tempfile.gettempdir()).resolve(strict=True)
    temp_info = temp_root.stat()
    if (
        temp_root == system_temp
        or not temp_root.is_relative_to(system_temp)
        or temp_root.is_relative_to(root)
        or temp_info.st_uid != os.getuid()
        or stat.S_IMODE(temp_info.st_mode) & 0o077
    ):
        _reject("invalid-temporary-root")

    run_dir = temp_root / run_id
    try:
        run_dir.mkdir(mode=0o700)
    except FileExistsError:
        pass
    except OSError as error:
        raise BackupManifestError("invalid-run-id-directory") from error
    _canonical_directory(run_dir, "invalid-run-id-directory")
    run_info = run_dir.stat()
    if run_info.st_uid != os.getuid() or stat.S_IMODE(run_info.st_mode) != 0o700:
        _reject("invalid-run-id-directory")

    path = run_dir / "backup-fixture.manifest.json"
    body = _body(run_id, _member_snapshot(root))
    encoded = _canonical_json(_envelope(body))
    if len(encoded) > MAX_MANIFEST_BYTES:
        _reject("manifest-too-large")
    try:
        descriptor, temporary_name = tempfile.mkstemp(
            prefix=".backup-fixture.manifest.", suffix=".tmp", dir=run_dir
        )
    except OSError as error:
        raise BackupManifestError("manifest-create-failed") from error
    temporary = Path(temporary_name)
    try:
        os.fchmod(descriptor, 0o600)
        with os.fdopen(descriptor, "wb") as output:
            output.write(encoded)
            output.flush()
            os.fsync(output.fileno())
        try:
            os.link(temporary, path, follow_symlinks=False)
        except FileExistsError:
            existing = _read_manifest_bytes(path, run_id)
            if existing != encoded:
                _reject("manifest-exists-conflict")
        except OSError as error:
            raise BackupManifestError("manifest-publish-failed") from error
        directory_fd = os.open(run_dir, os.O_RDONLY | os.O_DIRECTORY | os.O_CLOEXEC)
        try:
            os.fsync(directory_fd)
        finally:
            os.close(directory_fd)
    except OSError as error:
        try:
            os.close(descriptor)
        except OSError:
            pass
        raise BackupManifestError("manifest-write-failed") from error
    finally:
        temporary.unlink(missing_ok=True)

    verify_backup_manifest(root, run_id, path)
    return path
