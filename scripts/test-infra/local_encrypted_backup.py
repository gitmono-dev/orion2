#!/usr/bin/env python3
"""Local-only authenticated encryption fixture for synthetic backup members."""

from __future__ import annotations

from contextlib import contextmanager
from dataclasses import dataclass, field
import hashlib
import hmac
import os
from pathlib import Path
import re
import shutil
import stat
import subprocess
import tempfile
from typing import Iterator

from local_backup_freeze import BackupFailureAlert, FreezeSnapshot, LocalBackupFreeze
from local_backup_repository import BackupRepositoryError, list_complete_backups, publish_backup


MAGIC = b"ORION2-ENC-BACKUP\x01"
MAC_DOMAIN = b"orion2 local backup fixture mac v1\x00"
MAX_MEMBERS = 64
MAX_MEMBER_BYTES = 1024 * 1024
MAX_MEMBER_NAME_BYTES = 128
RUN_ID_RE = re.compile(r"^[a-z0-9][a-z0-9-]{0,48}$")
MEMBER_RE = re.compile(r"^[A-Za-z0-9][A-Za-z0-9._-]{0,127}$")


class LocalEncryptedBackupError(ValueError):
    """Raised when the local encrypted backup fixture is invalid."""


@dataclass(frozen=True, slots=True)
class TestKey:
    path: Path
    secret: bytes = field(repr=False)
    key_id: str


@dataclass(frozen=True, slots=True)
class EncryptedBackupResult:
    path: Path
    key_id: str
    run_id: str
    source_watermark: int
    member_names: tuple[str, ...]


def _validate_inputs(run_id: str, members: dict[str, bytes]) -> None:
    if not isinstance(run_id, str) or not RUN_ID_RE.fullmatch(run_id):
        raise LocalEncryptedBackupError("invalid-run-id")
    if not isinstance(members, dict) or not members or len(members) > MAX_MEMBERS:
        raise LocalEncryptedBackupError("invalid-members")
    for name, content in members.items():
        if (
            not isinstance(name, str)
            or not MEMBER_RE.fullmatch(name)
            or len(name.encode("utf-8")) > MAX_MEMBER_NAME_BYTES
            or name in {"manifest.json", ".complete", ".complete.tmp", ".staging"}
        ):
            raise LocalEncryptedBackupError("invalid-member-name")
        if not isinstance(content, bytes) or not content or len(content) > MAX_MEMBER_BYTES:
            raise LocalEncryptedBackupError("invalid-member-content")


@contextmanager
def temporary_test_key(parent: Path) -> Iterator[TestKey]:
    """Create a random key file in a private temporary directory and remove it."""

    root = Path(parent)
    try:
        info = root.lstat()
        canonical = root.resolve(strict=True)
    except OSError as error:
        raise LocalEncryptedBackupError("invalid-key-parent") from error
    if not stat.S_ISDIR(info.st_mode) or root.is_symlink() or canonical != root:
        raise LocalEncryptedBackupError("invalid-key-parent")

    temporary_root = Path(tempfile.mkdtemp(prefix=".backup-key-", dir=root))
    os.chmod(temporary_root, 0o700)
    key_path = temporary_root / "key.hex"
    secret = os.urandom(32)
    key_bytes = secret.hex().encode("ascii") + b"\n"
    descriptor = -1
    try:
        descriptor = os.open(key_path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
        with os.fdopen(descriptor, "wb") as key_file:
            descriptor = -1
            key_file.write(key_bytes)
            key_file.flush()
            os.fsync(key_file.fileno())
        key_id = f"test-{hashlib.sha256(secret).hexdigest()[:24]}"
        yield TestKey(key_path, secret, key_id)
    finally:
        if descriptor >= 0:
            os.close(descriptor)
        shutil.rmtree(temporary_root, ignore_errors=True)


def _openssl(data: bytes, key: TestKey, *, decrypt: bool) -> bytes:
    command = [
        "openssl",
        "enc",
        "-aes-256-ctr",
        "-salt",
        "-pbkdf2",
        "-iter",
        "100000",
        "-md",
        "sha256",
        "-pass",
        f"file:{key.path}",
    ]
    if decrypt:
        command.insert(2, "-d")
    try:
        result = subprocess.run(
            command,
            input=data,
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            check=False,
            timeout=15,
            close_fds=True,
        )
    except (OSError, subprocess.TimeoutExpired) as error:
        raise LocalEncryptedBackupError("openssl-operation-failed") from error
    if result.returncode != 0:
        raise LocalEncryptedBackupError("openssl-operation-failed")
    return result.stdout


def _associated_data(run_id: str, member_name: str) -> bytes:
    return run_id.encode("ascii") + b"\x00" + member_name.encode("ascii")


def _mac_key(key: TestKey, run_id: str, member_name: str, salt: bytes) -> bytes:
    info = MAC_DOMAIN + _associated_data(run_id, member_name) + b"\x00" + salt
    return hmac.new(key.secret, info, hashlib.sha256).digest()


def encrypt_member(plaintext: bytes, key: TestKey, run_id: str, member_name: str) -> bytes:
    _validate_inputs(run_id, {member_name: plaintext})
    ciphertext = _openssl(plaintext, key, decrypt=False)
    if len(ciphertext) < 16 or not ciphertext.startswith(b"Salted__"):
        raise LocalEncryptedBackupError("invalid-openssl-envelope")
    salt = ciphertext[8:16]
    authenticated = MAGIC + _associated_data(run_id, member_name) + b"\x00" + salt + ciphertext
    tag = hmac.new(_mac_key(key, run_id, member_name, salt), authenticated, hashlib.sha256).digest()
    return MAGIC + tag + ciphertext


def decrypt_member(envelope: bytes, key: TestKey, run_id: str, member_name: str) -> bytes:
    if not isinstance(envelope, bytes) or len(envelope) < len(MAGIC) + 32 + 16:
        raise LocalEncryptedBackupError("invalid-envelope")
    if not isinstance(run_id, str) or not RUN_ID_RE.fullmatch(run_id):
        raise LocalEncryptedBackupError("invalid-run-id")
    if not isinstance(member_name, str) or not MEMBER_RE.fullmatch(member_name):
        raise LocalEncryptedBackupError("invalid-member-name")
    if not envelope.startswith(MAGIC):
        raise LocalEncryptedBackupError("invalid-envelope")

    offset = len(MAGIC)
    tag = envelope[offset : offset + 32]
    ciphertext = envelope[offset + 32 :]
    if not ciphertext.startswith(b"Salted__") or len(ciphertext) < 16:
        raise LocalEncryptedBackupError("invalid-envelope")
    salt = ciphertext[8:16]
    authenticated = MAGIC + _associated_data(run_id, member_name) + b"\x00" + salt + ciphertext
    expected = hmac.new(_mac_key(key, run_id, member_name, salt), authenticated, hashlib.sha256).digest()
    if not hmac.compare_digest(tag, expected):
        raise LocalEncryptedBackupError("authentication-failed")
    return _openssl(ciphertext, key, decrypt=True)


def _remove_partial_backup(repository: Path, backup_path: Path) -> None:
    if backup_path.parent != repository or backup_path.is_symlink():
        return
    if backup_path.exists() and backup_path.is_dir():
        shutil.rmtree(backup_path)


def _validate_attempt_target(repository: Path, run_id: str, backup_id: str) -> Path:
    if not isinstance(backup_id, str) or not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9._-]{0,63}", backup_id):
        raise LocalEncryptedBackupError("invalid-backup-id")
    root = Path(repository)
    try:
        root_info = root.lstat()
        canonical_root = root.resolve(strict=True)
        run_root = root.parent
        run_info = run_root.lstat()
        canonical_run_root = run_root.resolve(strict=True)
    except OSError as error:
        raise LocalEncryptedBackupError("invalid-repository-root") from error
    if (
        not root.is_absolute()
        or root.is_symlink()
        or not stat.S_ISDIR(root_info.st_mode)
        or canonical_root != root
        or root.name != "backup-repository"
        or run_root.name != run_id
        or run_root.is_symlink()
        or not stat.S_ISDIR(run_info.st_mode)
        or canonical_run_root != run_root
    ):
        raise LocalEncryptedBackupError("repository-run-id-mismatch")

    target = root / backup_id
    try:
        target.lstat()
    except FileNotFoundError:
        return target
    except OSError as error:
        raise LocalEncryptedBackupError("backup-target-unavailable") from error
    raise LocalEncryptedBackupError("backup-id-already-exists")


def create_encrypted_backup(
    freeze: LocalBackupFreeze,
    snapshot: FreezeSnapshot,
    repository: Path,
    run_id: str,
    backup_id: str,
    created_at: str,
    members: dict[str, bytes],
) -> EncryptedBackupResult:
    """Publish encrypted synthetic members and unfreeze only after full readback."""

    _validate_inputs(run_id, members)
    if (
        not isinstance(freeze, LocalBackupFreeze)
        or not isinstance(snapshot, FreezeSnapshot)
        or freeze.run_id != run_id
        or snapshot.run_id != run_id
    ):
        raise LocalEncryptedBackupError("snapshot-run-id-mismatch")
    freeze.validate_snapshot(snapshot)
    repository_path = Path(repository)
    encrypted: dict[str, bytes] = {}
    backup_path: Path | None = None

    try:
        with temporary_test_key(repository_path.parent) as key:
            for name, plaintext in sorted(members.items()):
                encrypted[name] = encrypt_member(plaintext, key, run_id, name)

            backup_path = publish_backup(
                repository_path,
                run_id,
                backup_id,
                "daily",
                created_at,
                snapshot.db_watermark,
                "synthetic-v1",
                key.key_id,
                encrypted,
            )
            complete = next(
                (
                    item
                    for item in list_complete_backups(repository_path, run_id)
                    if item["manifest"]["backup_id"] == backup_id
                ),
                None,
            )
            if complete is None or complete["path"] != backup_path:
                raise LocalEncryptedBackupError("complete-backup-not-found")
            manifest = complete["manifest"]
            if (
                manifest["run_id"] != run_id
                or manifest["source_watermark"] != snapshot.db_watermark
                or manifest["key_id"] != key.key_id
                or {entry["name"] for entry in manifest["members"]} != set(members)
            ):
                raise LocalEncryptedBackupError("manifest-binding-mismatch")

            for name, plaintext in sorted(members.items()):
                stored = (backup_path / name).read_bytes()
                if decrypt_member(stored, key, run_id, name) != plaintext:
                    raise LocalEncryptedBackupError("member-readback-mismatch")

            freeze.unfreeze_after_success(snapshot, backup_path)
            return EncryptedBackupResult(
                backup_path,
                key.key_id,
                run_id,
                snapshot.db_watermark,
                tuple(sorted(members)),
            )
    except (BackupRepositoryError, OSError) as error:
        if backup_path is not None:
            _remove_partial_backup(repository_path, backup_path)
        raise LocalEncryptedBackupError("backup-publication-failed") from error
    except Exception:
        if backup_path is not None:
            _remove_partial_backup(repository_path, backup_path)
        raise


def attempt_encrypted_backup(
    freeze: LocalBackupFreeze,
    snapshot: FreezeSnapshot,
    repository: Path,
    run_id: str,
    backup_id: str,
    created_at: str,
    members: dict[str, bytes],
) -> EncryptedBackupResult | BackupFailureAlert:
    """Run one local backup attempt and recover only its failed target on error."""

    _validate_inputs(run_id, members)
    if (
        not isinstance(freeze, LocalBackupFreeze)
        or not isinstance(snapshot, FreezeSnapshot)
        or freeze.run_id != run_id
        or snapshot.run_id != run_id
    ):
        raise LocalEncryptedBackupError("snapshot-run-id-mismatch")
    freeze.validate_snapshot(snapshot)
    repository_path = Path(repository)
    _validate_attempt_target(repository_path, run_id, backup_id)

    try:
        return create_encrypted_backup(
            freeze,
            snapshot,
            repository_path,
            run_id,
            backup_id,
            created_at,
            members,
        )
    except Exception:
        return freeze.recover_after_failure(snapshot, repository_path, backup_id)
