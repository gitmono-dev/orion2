#!/usr/bin/env python3
"""Local-only backup repository protocol for synthetic test members."""

from __future__ import annotations

import hashlib
import json
import os
import re
import shutil
import stat
import tempfile
from datetime import datetime, timezone
from pathlib import Path
from typing import Any


SCHEMA = "orion2.backup-fixture.v1"
RESERVE_BYTES = 2 * 1024**3
DAILY_RETENTION = 7
WEEKLY_RETENTION = 4
MAX_MEMBERS = 64
MAX_MANIFEST_BYTES = 1024 * 1024
RUN_ID_RE = re.compile(r"^[a-z0-9][a-z0-9-]{0,48}$")
IDENTIFIER_RE = re.compile(r"^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$")
MEMBER_RE = re.compile(r"^[A-Za-z0-9][A-Za-z0-9._-]{0,127}$")
TIMESTAMP_RE = re.compile(r"^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}Z$")
MANIFEST_FIELDS = {
    "schema",
    "run_id",
    "backup_id",
    "cadence",
    "created_at",
    "source_watermark",
    "schema_version",
    "key_id",
    "members",
}


class BackupRepositoryError(ValueError):
    """Raised when a local fixture repository is invalid or incomplete."""


def _require_run_id(run_id: str) -> None:
    if not isinstance(run_id, str) or not RUN_ID_RE.fullmatch(run_id):
        raise BackupRepositoryError("invalid-run-id")


def _canonical_directory(path: Path, reason: str) -> Path:
    if not path.is_absolute():
        raise BackupRepositoryError(reason)
    try:
        info = path.lstat()
        canonical = path.resolve(strict=True)
    except OSError as error:
        raise BackupRepositoryError(reason) from error
    if not stat.S_ISDIR(info.st_mode) or path.is_symlink() or canonical != path:
        raise BackupRepositoryError(reason)
    return path


def create_repository(base_root: Path, run_id: str) -> Path:
    """Create a fresh repository below a canonical temporary test root."""

    _require_run_id(run_id)
    base = _canonical_directory(Path(base_root), "invalid-test-root")
    run_root = base / run_id
    repository = run_root / "backup-repository"
    try:
        run_root.mkdir(mode=0o700)
        repository.mkdir(mode=0o700)
        os.chmod(run_root, 0o700)
        os.chmod(repository, 0o700)
    except OSError as error:
        raise BackupRepositoryError("repository-exists-or-unavailable") from error
    return _canonical_directory(repository, "invalid-repository-root")


def _repository_root(repository: Path, run_id: str) -> Path:
    _require_run_id(run_id)
    root = _canonical_directory(Path(repository), "invalid-repository-root")
    if root.name != "backup-repository" or root.parent.name != run_id:
        raise BackupRepositoryError("repository-run-id-mismatch")
    _canonical_directory(root.parent, "invalid-run-root")
    return root


def _require_identifier(value: str, error: str) -> None:
    if not isinstance(value, str) or not IDENTIFIER_RE.fullmatch(value):
        raise BackupRepositoryError(error)


def _validate_timestamp(value: str) -> None:
    if not isinstance(value, str) or not TIMESTAMP_RE.fullmatch(value):
        raise BackupRepositoryError("invalid-created-at")
    try:
        parsed = datetime.strptime(value, "%Y-%m-%dT%H:%M:%SZ").replace(tzinfo=timezone.utc)
    except ValueError as error:
        raise BackupRepositoryError("invalid-created-at") from error
    if parsed.tzinfo is None:
        raise BackupRepositoryError("invalid-created-at")


def _validate_members(members: dict[str, bytes]) -> list[dict[str, Any]]:
    if not isinstance(members, dict) or not members or len(members) > MAX_MEMBERS:
        raise BackupRepositoryError("invalid-members")
    entries: list[dict[str, Any]] = []
    for name, content in sorted(members.items()):
        if (
            not isinstance(name, str)
            or not MEMBER_RE.fullmatch(name)
            or name in {"manifest.json", ".complete", ".complete.tmp", ".staging"}
        ):
            raise BackupRepositoryError("invalid-member-name")
        if not isinstance(content, bytes) or not content:
            raise BackupRepositoryError("invalid-member-content")
        entries.append(
            {
                "name": name,
                "size_bytes": len(content),
                "sha256": hashlib.sha256(content).hexdigest(),
            }
        )
    return entries


def require_capacity(member_bytes: int, available_bytes: int) -> None:
    if (
        not isinstance(member_bytes, int)
        or isinstance(member_bytes, bool)
        or member_bytes < 0
        or not isinstance(available_bytes, int)
        or isinstance(available_bytes, bool)
        or available_bytes < 0
    ):
        raise BackupRepositoryError("invalid-capacity")
    if available_bytes < member_bytes + RESERVE_BYTES:
        raise BackupRepositoryError("insufficient-capacity")


def _write_private(path: Path, content: bytes) -> None:
    flags = os.O_WRONLY | os.O_CREAT | os.O_EXCL
    descriptor = os.open(path, flags, 0o600)
    try:
        with os.fdopen(descriptor, "wb", closefd=False) as output:
            output.write(content)
            output.flush()
            os.fsync(output.fileno())
        os.fchmod(descriptor, 0o400)
    finally:
        os.close(descriptor)


def _sha256_file(path: Path) -> tuple[int, str]:
    digest = hashlib.sha256()
    size = 0
    with path.open("rb") as source:
        while chunk := source.read(1024 * 1024):
            digest.update(chunk)
            size += len(chunk)
    return size, digest.hexdigest()


def _manifest_bytes(manifest: dict[str, Any]) -> bytes:
    return (json.dumps(manifest, sort_keys=True, separators=(",", ":")) + "\n").encode()


def _validate_manifest(manifest: Any, run_id: str, backup_id: str) -> dict[str, Any]:
    if not isinstance(manifest, dict) or set(manifest) != MANIFEST_FIELDS:
        raise BackupRepositoryError("invalid-manifest-fields")
    if manifest["schema"] != SCHEMA or manifest["run_id"] != run_id:
        raise BackupRepositoryError("manifest-identity-mismatch")
    if manifest["backup_id"] != backup_id:
        raise BackupRepositoryError("manifest-backup-id-mismatch")
    if not isinstance(manifest["cadence"], str) or manifest["cadence"] not in {"daily", "weekly"}:
        raise BackupRepositoryError("invalid-cadence")
    _validate_timestamp(manifest["created_at"])
    watermark = manifest["source_watermark"]
    if not isinstance(watermark, int) or isinstance(watermark, bool) or watermark < 0:
        raise BackupRepositoryError("invalid-source-watermark")
    _require_identifier(manifest["schema_version"], "invalid-schema-version")
    _require_identifier(manifest["key_id"], "invalid-key-id")
    members = manifest["members"]
    if not isinstance(members, list) or not members or len(members) > MAX_MEMBERS:
        raise BackupRepositoryError("invalid-members")
    names: list[str] = []
    for entry in members:
        if not isinstance(entry, dict) or set(entry) != {"name", "size_bytes", "sha256"}:
            raise BackupRepositoryError("invalid-member-entry")
        name = entry["name"]
        if (
            not isinstance(name, str)
            or not MEMBER_RE.fullmatch(name)
            or name in {"manifest.json", ".complete", ".complete.tmp", ".staging"}
        ):
            raise BackupRepositoryError("invalid-member-name")
        size = entry["size_bytes"]
        if not isinstance(size, int) or isinstance(size, bool) or size <= 0:
            raise BackupRepositoryError("invalid-member-size")
        digest = entry["sha256"]
        if not isinstance(digest, str) or not re.fullmatch(r"[0-9a-f]{64}", digest):
            raise BackupRepositoryError("invalid-member-digest")
        names.append(name)
    if names != sorted(set(names)):
        raise BackupRepositoryError("duplicate-or-unsorted-members")
    if len(_manifest_bytes(manifest)) > MAX_MANIFEST_BYTES:
        raise BackupRepositoryError("manifest-too-large")
    return manifest


def _parse_json_no_duplicates(content: bytes) -> Any:
    def object_pairs(pairs: list[tuple[str, Any]]) -> dict[str, Any]:
        result: dict[str, Any] = {}
        for name, value in pairs:
            if name in result:
                raise BackupRepositoryError("duplicate-manifest-key")
            result[name] = value
        return result

    try:
        return json.loads(content, object_pairs_hook=object_pairs)
    except (UnicodeDecodeError, json.JSONDecodeError) as error:
        raise BackupRepositoryError("invalid-manifest-json") from error


def _read_complete(directory: Path, run_id: str) -> dict[str, Any]:
    if directory.is_symlink() or not directory.is_dir():
        raise BackupRepositoryError("invalid-backup-directory")
    _require_identifier(directory.name, "invalid-backup-id")
    marker = directory / ".complete"
    manifest_path = directory / "manifest.json"
    for path in (marker, manifest_path):
        if path.is_symlink() or not path.is_file():
            raise BackupRepositoryError("incomplete-backup")
    marker_info = marker.lstat()
    manifest_info = manifest_path.lstat()
    if not stat.S_ISREG(marker_info.st_mode) or not stat.S_ISREG(manifest_info.st_mode):
        raise BackupRepositoryError("invalid-backup-file")
    manifest_bytes = manifest_path.read_bytes()
    if len(manifest_bytes) > MAX_MANIFEST_BYTES:
        raise BackupRepositoryError("manifest-too-large")
    manifest = _validate_manifest(_parse_json_no_duplicates(manifest_bytes), run_id, directory.name)
    expected_marker = hashlib.sha256(manifest_bytes).hexdigest().encode() + b"\n"
    if marker.read_bytes() != expected_marker:
        raise BackupRepositoryError("complete-marker-mismatch")
    expected_names = {".complete", "manifest.json"} | {entry["name"] for entry in manifest["members"]}
    actual_names = {entry.name for entry in directory.iterdir()}
    if actual_names != expected_names:
        raise BackupRepositoryError("backup-member-set-mismatch")
    for entry in manifest["members"]:
        member = directory / entry["name"]
        if member.is_symlink() or not member.is_file():
            raise BackupRepositoryError("invalid-backup-member")
        size, digest = _sha256_file(member)
        if size != entry["size_bytes"] or digest != entry["sha256"]:
            raise BackupRepositoryError("member-checksum-mismatch")
    return {"path": directory, "manifest": manifest}


def publish_backup(
    repository: Path,
    run_id: str,
    backup_id: str,
    cadence: str,
    created_at: str,
    source_watermark: int,
    schema_version: str,
    key_id: str,
    members: dict[str, bytes],
    *,
    available_bytes: int | None = None,
    _inject_failure_before_complete: bool = False,
) -> Path:
    """Publish one immutable synthetic backup, writing `.complete` last."""

    root = _repository_root(repository, run_id)
    _require_identifier(backup_id, "invalid-backup-id")
    if not isinstance(cadence, str) or cadence not in {"daily", "weekly"}:
        raise BackupRepositoryError("invalid-cadence")
    _validate_timestamp(created_at)
    if not isinstance(source_watermark, int) or isinstance(source_watermark, bool) or source_watermark < 0:
        raise BackupRepositoryError("invalid-source-watermark")
    _require_identifier(schema_version, "invalid-schema-version")
    _require_identifier(key_id, "invalid-key-id")
    entries = _validate_members(members)
    total_bytes = sum(entry["size_bytes"] for entry in entries)
    free_bytes = shutil.disk_usage(root).free if available_bytes is None else available_bytes
    require_capacity(total_bytes, free_bytes)

    manifest = {
        "schema": SCHEMA,
        "run_id": run_id,
        "backup_id": backup_id,
        "cadence": cadence,
        "created_at": created_at,
        "source_watermark": source_watermark,
        "schema_version": schema_version,
        "key_id": key_id,
        "members": entries,
    }
    manifest_bytes = _manifest_bytes(manifest)
    final = root / backup_id
    try:
        final.mkdir(mode=0o700)
    except OSError as error:
        raise BackupRepositoryError("backup-exists-or-unavailable") from error

    stage = final / ".staging"
    try:
        stage.mkdir(mode=0o700)
        for name, content in sorted(members.items()):
            _write_private(stage / name, content)
        _write_private(stage / "manifest.json", manifest_bytes)
        for entry in entries:
            size, digest = _sha256_file(stage / entry["name"])
            if size != entry["size_bytes"] or digest != entry["sha256"]:
                raise BackupRepositoryError("staged-checksum-mismatch")
        if _inject_failure_before_complete:
            raise BackupRepositoryError("injected-before-complete")

        for name in [entry["name"] for entry in entries] + ["manifest.json"]:
            os.replace(stage / name, final / name)
        stage.rmdir()
        marker_bytes = hashlib.sha256(manifest_bytes).hexdigest().encode() + b"\n"
        marker_temp = final / ".complete.tmp"
        _write_private(marker_temp, marker_bytes)
        os.replace(marker_temp, final / ".complete")
        directory_fd = os.open(final, os.O_RDONLY | getattr(os, "O_DIRECTORY", 0))
        try:
            os.fsync(directory_fd)
        finally:
            os.close(directory_fd)
        _read_complete(final, run_id)
        return final
    except Exception:
        if final.exists() and not final.is_symlink():
            shutil.rmtree(final)
        raise


def list_complete_backups(repository: Path, run_id: str) -> list[dict[str, Any]]:
    root = _repository_root(repository, run_id)
    complete: list[dict[str, Any]] = []
    for entry in sorted(root.iterdir(), key=lambda path: path.name):
        if entry.name.startswith("."):
            continue
        if entry.is_symlink() or not entry.is_dir():
            raise BackupRepositoryError("unexpected-repository-entry")
        marker = entry / ".complete"
        if marker.is_symlink():
            raise BackupRepositoryError("invalid-complete-marker")
        if not marker.exists():
            continue
        complete.append(_read_complete(entry, run_id))
    return complete


def prune_backups(repository: Path, run_id: str) -> list[str]:
    """Keep the newest daily/weekly complete backups for this RUN_ID only."""

    root = _repository_root(repository, run_id)
    backups = list_complete_backups(root, run_id)
    removed: list[str] = []
    for cadence, limit in (("daily", DAILY_RETENTION), ("weekly", WEEKLY_RETENTION)):
        ordered = sorted(
            (item for item in backups if item["manifest"]["cadence"] == cadence),
            key=lambda item: (item["manifest"]["created_at"], item["manifest"]["backup_id"]),
            reverse=True,
        )
        for item in ordered[limit:]:
            path = item["path"]
            if path.parent != root or path.is_symlink():
                raise BackupRepositoryError("refusing-foreign-backup")
            shutil.rmtree(path)
            removed.append(path.name)
    return sorted(removed)


def retained_key_ids(repository: Path, run_id: str) -> set[str]:
    return {item["manifest"]["key_id"] for item in list_complete_backups(repository, run_id)}
