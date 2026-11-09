#!/usr/bin/env python3
"""Restore a RUN_ID-local encrypted synthetic DB/object backup and measure RTO."""

from __future__ import annotations

import hashlib
import hmac
import json
import os
from pathlib import Path
import random
import re
import shutil
import stat
import subprocess
import sys
import tempfile
import time
from typing import BinaryIO

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parent))

from local_encrypted_backup import MAGIC, TestKey, _associated_data, _mac_key


ROOT = Path(__file__).resolve().parents[2]
TOOL_VERSION = "orion2-local-restore-rto-v1"
SCHEMA_VERSION = "orion2-test-fixture-v1"
OBJECT_SIZE = 1 << 30
WATERMARK = 1042
ATTEMPT_SEQUENCES = [1, 8, 21, 34]
CHUNK_SIZE = 1024 * 1024
MEMBER_FIELDS = {
    "name",
    "size_bytes",
    "sha256",
    "plaintext_size_bytes",
    "plaintext_sha256",
}
MANIFEST_FIELDS = {
    "schema",
    "tool_version",
    "run_id",
    "backup_id",
    "schema_version",
    "key_id",
    "source_server_version",
    "object_id",
    "object_key",
    "object_size_bytes",
    "object_sha256",
    "source_watermark",
    "attempt_sequences",
    "members",
}


class RestoreFixtureError(RuntimeError):
    """Raised when the local restore fixture fails a required invariant."""


def _stage(argv: list[str]) -> str:
    if argv and argv[0] == "openssl":
        return "openssl"
    if argv and argv[0] == "docker":
        if "inspect" in argv:
            return "docker-inspect"
        if "/usr/bin/rc" in argv:
            index = argv.index("/usr/bin/rc")
            if index + 1 < len(argv):
                return f"rustfs-{argv[index + 1]}"
        for command in ("psql", "pg_dump", "pg_restore"):
            if command in argv:
                return command
    return Path(argv[0]).name if argv else "empty-command"


def _run(
    argv: list[str],
    *,
    stdin: BinaryIO | None = None,
    input_data: bytes | None = None,
    stdout: BinaryIO | int = subprocess.PIPE,
    timeout: int = 3600,
) -> subprocess.CompletedProcess[bytes]:
    if stdin is not None and input_data is not None:
        raise RestoreFixtureError("invalid-local-command-input")
    kwargs: dict[str, object] = {
        "stdout": stdout,
        "stderr": subprocess.PIPE,
        "timeout": timeout,
        "check": False,
        "close_fds": True,
    }
    if input_data is not None:
        kwargs["input"] = input_data
    else:
        kwargs["stdin"] = stdin
    try:
        result = subprocess.run(argv, **kwargs)
    except (OSError, subprocess.TimeoutExpired) as error:
        raise RestoreFixtureError(f"local-test-command-unavailable-or-timed-out:{_stage(argv)}") from error
    if result.returncode != 0:
        detail = result.stderr.decode("utf-8", "replace").strip().splitlines()
        message = detail[-1][:240].replace(str(ROOT), "<workspace>") if detail else "no diagnostic"
        raise RestoreFixtureError(f"local-test-command-failed:{_stage(argv)}:{result.returncode}:{message}")
    return result


def _run_optional(argv: list[str], *, stdout: BinaryIO | int = subprocess.DEVNULL) -> int:
    try:
        return subprocess.run(
            argv,
            stdin=subprocess.DEVNULL,
            stdout=stdout,
            stderr=subprocess.DEVNULL,
            timeout=30,
            check=False,
            close_fds=True,
        ).returncode
    except (OSError, subprocess.TimeoutExpired):
        return 127


def _file_digest(path: Path) -> tuple[int, str]:
    digest = hashlib.sha256()
    size = 0
    with path.open("rb") as source:
        while chunk := source.read(CHUNK_SIZE):
            size += len(chunk)
            digest.update(chunk)
    return size, digest.hexdigest()


def _write_private(path: Path, content: bytes) -> None:
    descriptor = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    with os.fdopen(descriptor, "wb") as output:
        output.write(content)
        output.flush()
        os.fsync(output.fileno())


def _canonical_json(value: object) -> bytes:
    return (json.dumps(value, sort_keys=True, separators=(",", ":")) + "\n").encode("utf-8")


def _json_no_duplicates(data: bytes) -> object:
    def pairs(items: list[tuple[str, object]]) -> dict[str, object]:
        result: dict[str, object] = {}
        for key, value in items:
            if key in result:
                raise RestoreFixtureError("duplicate-manifest-key")
            result[key] = value
        return result

    try:
        return json.loads(data, object_pairs_hook=pairs)
    except (UnicodeDecodeError, json.JSONDecodeError) as error:
        raise RestoreFixtureError("invalid-manifest") from error


def _hash_copy(source: BinaryIO, destination: BinaryIO) -> tuple[int, str]:
    digest = hashlib.sha256()
    size = 0
    while chunk := source.read(CHUNK_SIZE):
        destination.write(chunk)
        digest.update(chunk)
        size += len(chunk)
    return size, digest.hexdigest()


def _verify_envelope_authenticity(
    path: Path,
    key: TestKey,
    run_id: str,
    name: str,
) -> None:
    try:
        with path.open("rb") as envelope:
            prefix = envelope.read(len(MAGIC) + 32)
            if len(prefix) != len(MAGIC) + 32 or not prefix.startswith(MAGIC):
                raise RestoreFixtureError("invalid-encryption-envelope")
            actual_tag = prefix[len(MAGIC) :]
            ciphertext_header = envelope.read(16)
            if len(ciphertext_header) != 16 or not ciphertext_header.startswith(b"Salted__"):
                raise RestoreFixtureError("invalid-encryption-envelope")
            salt = ciphertext_header[8:16]
            mac = hmac.new(_mac_key(key, run_id, name, salt), digestmod=hashlib.sha256)
            mac.update(MAGIC + _associated_data(run_id, name) + b"\x00" + salt)
            mac.update(ciphertext_header)
            while chunk := envelope.read(CHUNK_SIZE):
                mac.update(chunk)
    except OSError as error:
        raise RestoreFixtureError("encrypted-member-unavailable") from error
    if not hmac.compare_digest(mac.digest(), actual_tag):
        raise RestoreFixtureError("authentication-failed")


def _inspect_bundle(path: Path, run_id: str) -> dict[str, object]:
    if path.is_symlink() or not path.is_dir():
        raise RestoreFixtureError("invalid-backup-directory")
    try:
        names = {entry.name for entry in path.iterdir()}
    except OSError as error:
        raise RestoreFixtureError("backup-directory-unavailable") from error
    if "manifest.json" not in names or ".complete" not in names:
        raise RestoreFixtureError("incomplete-backup")

    manifest_path = path / "manifest.json"
    marker_path = path / ".complete"
    for item in (manifest_path, marker_path):
        try:
            info = item.lstat()
        except OSError as error:
            raise RestoreFixtureError("incomplete-backup") from error
        if not stat.S_ISREG(info.st_mode) or item.is_symlink() or info.st_size > 1024 * 1024:
            raise RestoreFixtureError("invalid-backup-file")

    manifest_bytes = manifest_path.read_bytes()
    marker = hashlib.sha256(manifest_bytes).hexdigest().encode("ascii") + b"\n"
    if marker_path.read_bytes() != marker:
        raise RestoreFixtureError("complete-marker-mismatch")
    parsed = _json_no_duplicates(manifest_bytes)
    if not isinstance(parsed, dict) or set(parsed) != MANIFEST_FIELDS:
        raise RestoreFixtureError("invalid-manifest-fields")
    manifest = parsed
    if manifest["schema"] != "orion2.local-restore-rto.v1":
        raise RestoreFixtureError("unsupported-backup-schema")
    if manifest["tool_version"] != TOOL_VERSION:
        raise RestoreFixtureError("unsupported-tool-version")
    if manifest["run_id"] != run_id:
        raise RestoreFixtureError("backup-run-id-mismatch")
    if manifest["schema_version"] != SCHEMA_VERSION:
        raise RestoreFixtureError("unsupported-schema-version")
    if not isinstance(manifest["key_id"], str) or not re.fullmatch(r"test-[0-9a-f]{24}", manifest["key_id"]):
        raise RestoreFixtureError("invalid-key-id")
    if not isinstance(manifest["source_server_version"], int) or manifest["source_server_version"] < 1:
        raise RestoreFixtureError("invalid-source-server-version")
    if manifest["object_id"] != "synthetic-object-001":
        raise RestoreFixtureError("invalid-object-id")
    if manifest["object_key"] != "objects/synthetic-001.data":
        raise RestoreFixtureError("invalid-object-key")
    if manifest["object_size_bytes"] != OBJECT_SIZE:
        raise RestoreFixtureError("invalid-object-size")
    if not isinstance(manifest["object_sha256"], str) or not re.fullmatch(r"[0-9a-f]{64}", manifest["object_sha256"]):
        raise RestoreFixtureError("invalid-object-checksum")
    if manifest["source_watermark"] != WATERMARK:
        raise RestoreFixtureError("invalid-source-watermark")
    if manifest["attempt_sequences"] != ATTEMPT_SEQUENCES:
        raise RestoreFixtureError("invalid-attempt-sequences")
    backup_id = manifest["backup_id"]
    if not isinstance(backup_id, str) or backup_id != f"restore-rto-{run_id}":
        raise RestoreFixtureError("invalid-backup-id")

    members = manifest["members"]
    expected_names = {"database.dump.enc", "object.data.enc"}
    if not isinstance(members, list) or len(members) != len(expected_names):
        raise RestoreFixtureError("invalid-backup-members")
    member_names: list[str] = []
    for member in members:
        if not isinstance(member, dict) or set(member) != MEMBER_FIELDS:
            raise RestoreFixtureError("invalid-backup-member")
        name = member["name"]
        if not isinstance(name, str) or name not in expected_names:
            raise RestoreFixtureError("invalid-backup-member-name")
        if (
            not isinstance(member["size_bytes"], int)
            or member["size_bytes"] <= 0
            or not isinstance(member["plaintext_size_bytes"], int)
            or member["plaintext_size_bytes"] <= 0
            or not isinstance(member["sha256"], str)
            or not re.fullmatch(r"[0-9a-f]{64}", member["sha256"])
            or not isinstance(member["plaintext_sha256"], str)
            or not re.fullmatch(r"[0-9a-f]{64}", member["plaintext_sha256"])
        ):
            raise RestoreFixtureError("invalid-backup-member-metadata")
        member_names.append(name)
    if sorted(member_names) != sorted(expected_names):
        raise RestoreFixtureError("invalid-backup-members")
    if member_names != sorted(member_names):
        raise RestoreFixtureError("unsorted-backup-members")
    by_name = {str(member["name"]): member for member in members}
    object_member = by_name["object.data.enc"]
    if (
        object_member["plaintext_size_bytes"] != manifest["object_size_bytes"]
        or object_member["plaintext_sha256"] != manifest["object_sha256"]
    ):
        raise RestoreFixtureError("manifest-object-member-mismatch")
    if names != expected_names | {"manifest.json", ".complete"}:
        raise RestoreFixtureError("backup-member-set-mismatch")

    for member in members:
        name = str(member["name"])
        item = path / name
        try:
            info = item.lstat()
        except OSError as error:
            raise RestoreFixtureError("invalid-backup-member") from error
        if not stat.S_ISREG(info.st_mode) or item.is_symlink():
            raise RestoreFixtureError("invalid-backup-member")
        size, digest = _file_digest(item)
        if size != member["size_bytes"] or digest != member["sha256"]:
            raise RestoreFixtureError("member-checksum-mismatch")
    return manifest


def _encrypt_file(source: Path, target: Path, key: TestKey, run_id: str, name: str) -> dict[str, object]:
    ciphertext = target.with_suffix(target.suffix + ".ciphertext")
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
    try:
        with source.open("rb") as input_file, ciphertext.open("xb") as output_file:
            _run(command, stdin=input_file, stdout=output_file)
    except OSError as error:
        raise RestoreFixtureError("encryption-file-operation-failed") from error
    os.chmod(ciphertext, 0o600)

    with ciphertext.open("rb") as encrypted:
        header = encrypted.read(16)
        if len(header) != 16 or not header.startswith(b"Salted__"):
            raise RestoreFixtureError("invalid-encryption-envelope")
        salt = header[8:16]
        mac = hmac.new(_mac_key(key, run_id, name, salt), digestmod=hashlib.sha256)
        mac.update(MAGIC + _associated_data(run_id, name) + b"\x00" + salt)
        encrypted.seek(0)
        while chunk := encrypted.read(CHUNK_SIZE):
            mac.update(chunk)
    try:
        with target.open("xb") as envelope, ciphertext.open("rb") as encrypted:
            envelope.write(MAGIC)
            envelope.write(mac.digest())
            _hash_copy(encrypted, envelope)
            envelope.flush()
            os.fsync(envelope.fileno())
    except OSError as error:
        raise RestoreFixtureError("encrypted-backup-write-failed") from error
    ciphertext.unlink()
    os.chmod(target, 0o400)
    plain_size, plain_digest = _file_digest(source)
    envelope_size, envelope_digest = _file_digest(target)
    return {
        "name": name,
        "size_bytes": envelope_size,
        "sha256": envelope_digest,
        "plaintext_size_bytes": plain_size,
        "plaintext_sha256": plain_digest,
    }


def _decrypt_file(
    source: Path,
    target: Path,
    key: TestKey,
    run_id: str,
    name: str,
    expected_size: int,
    expected_digest: str,
) -> None:
    ciphertext = target.with_suffix(target.suffix + ".ciphertext")
    try:
        with source.open("rb") as envelope, ciphertext.open("xb") as raw:
            prefix = envelope.read(len(MAGIC) + 32)
            if len(prefix) != len(MAGIC) + 32 or not prefix.startswith(MAGIC):
                raise RestoreFixtureError("invalid-encryption-envelope")
            expected_tag = prefix[len(MAGIC) :]
            first = envelope.read(16)
            if len(first) != 16 or not first.startswith(b"Salted__"):
                raise RestoreFixtureError("invalid-encryption-envelope")
            salt = first[8:16]
            mac = hmac.new(_mac_key(key, run_id, name, salt), digestmod=hashlib.sha256)
            mac.update(MAGIC + _associated_data(run_id, name) + b"\x00" + salt)
            mac.update(first)
            raw.write(first)
            while chunk := envelope.read(CHUNK_SIZE):
                mac.update(chunk)
                raw.write(chunk)
            raw.flush()
            os.fsync(raw.fileno())
        if not hmac.compare_digest(mac.digest(), expected_tag):
            raise RestoreFixtureError("authentication-failed")
        command = [
            "openssl",
            "enc",
            "-d",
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
        with ciphertext.open("rb") as encrypted, target.open("xb") as plaintext:
            _run(command, stdin=encrypted, stdout=plaintext)
            plaintext.flush()
            os.fsync(plaintext.fileno())
    except OSError as error:
        raise RestoreFixtureError("decryption-file-operation-failed") from error
    finally:
        ciphertext.unlink(missing_ok=True)
    size, actual_digest = _file_digest(target)
    if size != expected_size or actual_digest != expected_digest:
        raise RestoreFixtureError("plaintext-checksum-mismatch")


class LocalRestore:
    def __init__(self, run_id: str) -> None:
        self.run_id = run_id
        self.suffix = re.sub(r"[^a-z0-9]", "_", run_id)
        self.source_db = f"orion2_p23_src_{self.suffix}"
        self.target_db = f"orion2_p23_dst_{self.suffix}"
        self.fail_db = f"orion2_p23_fail_{self.suffix}"
        self.compose_project = ""
        self.pg_container = ""
        self.storage_container = ""
        self.pg_user = ""
        self.bucket = ""
        self.prefix = ""
        self.work: Path | None = None
        self.key: TestKey | None = None
        self.created_dbs: set[str] = set()
        self.created_objects: set[str] = set()
        self.work_parent: Path | None = None

    def initialize(self) -> None:
        if not re.fullmatch(r"[a-z0-9][a-z0-9-]{0,48}", self.run_id):
            raise RestoreFixtureError("invalid-run-id")
        manifest_path = ROOT / ".tmp" / "test-infra" / self.run_id / "endpoints.json"
        if manifest_path.is_symlink() or not manifest_path.is_file():
            raise RestoreFixtureError("missing-run-manifest")
        try:
            manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
        except (OSError, json.JSONDecodeError) as error:
            raise RestoreFixtureError("invalid-run-manifest") from error
        if not isinstance(manifest, dict) or manifest.get("run_id") != self.run_id:
            raise RestoreFixtureError("run-manifest-identity-mismatch")
        expected_project = f"orion2-{self.run_id}"
        expected_database = f"orion2_{self.suffix}"
        postgres = manifest.get("postgres")
        rustfs = manifest.get("rustfs")
        if not isinstance(postgres, dict) or not isinstance(rustfs, dict):
            raise RestoreFixtureError("run-manifest-scope-mismatch")
        if (
            manifest.get("compose_project") != expected_project
            or postgres.get("database") != expected_database
            or postgres.get("user") != "orion2"
            or postgres.get("host") != "127.0.0.1"
            or rustfs.get("bucket") != expected_project
            or rustfs.get("prefix") != f"run/{self.run_id}"
            or not str(rustfs.get("endpoint", "")).startswith("http://127.0.0.1:")
        ):
            raise RestoreFixtureError("run-manifest-scope-mismatch")
        self.compose_project = expected_project
        self.pg_container = f"{self.compose_project}-postgres-1"
        self.storage_container = f"{self.compose_project}-rustfs-init-1"
        self.pg_user = postgres["user"]
        self.bucket = rustfs["bucket"]
        self.prefix = rustfs["prefix"]
        for container in (self.pg_container, self.storage_container):
            result = _run(
                [
                    "docker",
                    "inspect",
                    "--format",
                    "{{json .Config.Labels}}",
                    container,
                ]
            )
            try:
                labels = json.loads(result.stdout.decode("utf-8").strip())
            except (json.JSONDecodeError, AttributeError) as error:
                raise RestoreFixtureError("invalid-test-service-labels") from error
            if labels.get("orion2.test.owner") != "pt01-03" or labels.get("orion2.test.run_id") != self.run_id:
                raise RestoreFixtureError("test-service-ownership-mismatch")
            running = _run(
                ["docker", "inspect", "--format", "{{.State.Running}}", container]
            ).stdout.decode("ascii").strip()
            if running != "true":
                raise RestoreFixtureError("test-service-not-running")

        self._pg_query(
            self._default_db(),
            "SELECT 1",
        )
        self._rc(["ls", f"rustfs/{self.bucket}/{self.prefix}/"])
        for database in (self.source_db, self.target_db, self.fail_db):
            if self._database_exists(database):
                raise RestoreFixtureError("RUN_ID database name collision")
        suffix_prefix = f"{self.prefix}/restore-rto/{self.run_id}"
        self.source_object = f"{suffix_prefix}/source/objects/synthetic-001.data"
        self.target_object = f"{suffix_prefix}/target/objects/synthetic-001.data"
        self.fail_object = f"{suffix_prefix}/failure-probe/sentinel.data"
        for key in (self.source_object, self.target_object, self.fail_object):
            if self._object_exists(key):
                raise RestoreFixtureError("RUN_ID object name collision")

        self.work_parent = ROOT / ".tmp" / "test-infra" / self.run_id
        if self.work_parent.is_symlink() or not self.work_parent.is_dir():
            raise RestoreFixtureError("invalid-run-work-directory")
        self.work = Path(tempfile.mkdtemp(prefix="restore-rto-", dir=self.work_parent))
        os.chmod(self.work, 0o700)

    def _default_db(self) -> str:
        return f"orion2_{self.suffix}"

    def _pg_query(self, database: str, sql: str) -> str:
        result = _run(
            [
                "docker",
                "exec",
                "-i",
                "--user",
                "postgres",
                self.pg_container,
                "psql",
                "-X",
                "-A",
                "-t",
                "-F",
                "\t",
                "-v",
                "ON_ERROR_STOP=1",
                "-U",
                self.pg_user,
                "-d",
                database,
            ],
            input_data=sql.encode("utf-8"),
        )
        return result.stdout.decode("utf-8").strip()

    def _rc(self, args: list[str], *, stdin: BinaryIO | None = None, stdout: BinaryIO | int = subprocess.PIPE) -> subprocess.CompletedProcess[bytes]:
        return _run(
            ["docker", "exec", "-i", self.storage_container, "/usr/bin/rc", *args],
            stdin=stdin,
            stdout=stdout,
        )

    def _object_exists(self, key: str) -> bool:
        return _run_optional(
            [
                "docker",
                "exec",
                self.storage_container,
                "/usr/bin/rc",
                "stat",
                f"rustfs/{self.bucket}/{key}",
            ]
        ) == 0

    def _database_exists(self, database: str) -> bool:
        value = self._pg_query(
            self._default_db(),
            f"SELECT count(*) FROM pg_database WHERE datname = '{database}'",
        )
        return value == "1"

    def _create_database(self, database: str) -> None:
        self.created_dbs.add(database)
        self._pg_query(self._default_db(), f'CREATE DATABASE "{database}"')

    def _drop_database(self, database: str) -> None:
        self._pg_query(
            self._default_db(),
            "SELECT pg_terminate_backend(pid) FROM pg_stat_activity "
            f"WHERE datname = '{database}' AND pid <> pg_backend_pid()",
        )
        self._pg_query(self._default_db(), f'DROP DATABASE IF EXISTS "{database}"')
        self.created_dbs.discard(database)

    def _upload(self, key: str, path: Path) -> None:
        self.created_objects.add(key)
        with path.open("rb") as body:
            self._rc(["pipe", f"rustfs/{self.bucket}/{key}"], stdin=body, stdout=subprocess.DEVNULL)

    def _download(self, key: str, path: Path) -> None:
        with path.open("xb") as output:
            self._rc(["cat", f"rustfs/{self.bucket}/{key}"], stdout=output)

    def _generate_object(self, path: Path) -> str:
        generator = random.Random(0x4F52494F4E32)
        digest = hashlib.sha256()
        remaining = OBJECT_SIZE
        with path.open("xb") as output:
            while remaining:
                amount = min(CHUNK_SIZE, remaining)
                chunk = generator.randbytes(amount)
                output.write(chunk)
                digest.update(chunk)
                remaining -= amount
            output.flush()
            os.fsync(output.fileno())
        os.chmod(path, 0o600)
        return digest.hexdigest()

    def _create_source(self, body: Path, object_sha: str) -> int:
        self._create_database(self.source_db)
        self._pg_query(
            self.source_db,
            "CREATE TABLE public.backup_fixture_schema (schema_version text PRIMARY KEY);"
            f"INSERT INTO public.backup_fixture_schema VALUES ('{SCHEMA_VERSION}');"
            "CREATE TABLE public.backup_fixture_items ("
            "object_id text PRIMARY KEY, object_key text NOT NULL UNIQUE, size_bytes bigint NOT NULL, "
            "sha256 text NOT NULL, source_watermark bigint NOT NULL, attempt_sequences bigint[] NOT NULL);"
            "INSERT INTO public.backup_fixture_items VALUES ("
            "'synthetic-object-001', 'objects/synthetic-001.data', "
            f"{OBJECT_SIZE}, '{object_sha}', {WATERMARK}, '{{{','.join(map(str, ATTEMPT_SEQUENCES))}}}');",
        )
        version = int(self._pg_query(self.source_db, "SHOW server_version_num"))
        self._upload(self.source_object, body)
        source_readback = self.work / "source-before.data"
        self._download(self.source_object, source_readback)
        size, digest = _file_digest(source_readback)
        source_readback.unlink()
        if size != OBJECT_SIZE or digest != object_sha:
            raise RestoreFixtureError("source-object-readback-mismatch")
        return version

    def _make_key(self) -> TestKey:
        assert self.work is not None
        secret = os.urandom(32)
        key_path = self.work / "restore-test-key"
        _write_private(key_path, secret.hex().encode("ascii") + b"\n")
        key_id = f"test-{hashlib.sha256(secret).hexdigest()[:24]}"
        key = TestKey(path=key_path, secret=secret, key_id=key_id)
        self.key = key
        return key

    def _build_bundle(self, body: Path, object_sha: str, server_version: int, key: TestKey) -> Path:
        assert self.work is not None
        bundle = self.work / f"restore-rto-{self.run_id}"
        bundle.mkdir(mode=0o700)
        self.bundle = bundle

        dump_path = self.work / "database.dump"
        with dump_path.open("xb") as dump:
            _run(
                [
                    "docker",
                    "exec",
                    "--user",
                    "postgres",
                    self.pg_container,
                    "pg_dump",
                    "-U",
                    self.pg_user,
                    "--format=custom",
                    "--no-owner",
                    "--no-acl",
                    "-d",
                    self.source_db,
                ],
                stdout=dump,
            )
        os.chmod(dump_path, 0o600)
        db_member = _encrypt_file(dump_path, bundle / "database.dump.enc", key, self.run_id, "database.dump.enc")
        obj_member = _encrypt_file(body, bundle / "object.data.enc", key, self.run_id, "object.data.enc")
        dump_path.unlink()
        members = sorted((db_member, obj_member), key=lambda item: str(item["name"]))
        manifest: dict[str, object] = {
            "schema": "orion2.local-restore-rto.v1",
            "tool_version": TOOL_VERSION,
            "run_id": self.run_id,
            "backup_id": f"restore-rto-{self.run_id}",
            "schema_version": SCHEMA_VERSION,
            "key_id": key.key_id,
            "source_server_version": server_version,
            "object_id": "synthetic-object-001",
            "object_key": "objects/synthetic-001.data",
            "object_size_bytes": OBJECT_SIZE,
            "object_sha256": object_sha,
            "source_watermark": WATERMARK,
            "attempt_sequences": ATTEMPT_SEQUENCES,
            "members": members,
        }
        manifest_bytes = _canonical_json(manifest)
        temp_manifest = bundle / "manifest.json.tmp"
        temp_complete = bundle / ".complete.tmp"
        _write_private(temp_manifest, manifest_bytes)
        os.replace(temp_manifest, bundle / "manifest.json")
        _write_private(temp_complete, hashlib.sha256(manifest_bytes).hexdigest().encode("ascii") + b"\n")
        os.replace(temp_complete, bundle / ".complete")
        for path in (bundle / "manifest.json", bundle / ".complete"):
            os.chmod(path, 0o400)
        return bundle

    def _variant(self, name: str, mutation: str) -> Path:
        assert self.work is not None
        bundle = self.bundle
        variant = self.work / f"negative-{name}"
        variant.mkdir(mode=0o700)
        manifest = json.loads((bundle / "manifest.json").read_text(encoding="utf-8"))
        for member in manifest["members"]:
            source = bundle / member["name"]
            destination = variant / member["name"]
            if mutation == "missing-member" and member["name"] == "object.data.enc":
                continue
            if mutation == "bad-authentication-tag" and member["name"] == "object.data.enc":
                with source.open("rb") as encrypted, destination.open("xb") as damaged:
                    prefix = encrypted.read(len(MAGIC) + 32)
                    if len(prefix) != len(MAGIC) + 32 or not prefix.startswith(MAGIC):
                        raise RestoreFixtureError("invalid-encryption-envelope")
                    tag = prefix[len(MAGIC) :]
                    damaged.write(MAGIC + bytes([tag[0] ^ 1]) + tag[1:])
                    shutil.copyfileobj(encrypted, damaged, length=CHUNK_SIZE)
                    damaged.flush()
                    os.fsync(damaged.fileno())
                size, digest = _file_digest(destination)
                member["size_bytes"] = size
                member["sha256"] = digest
                os.chmod(destination, 0o400)
            else:
                os.link(source, destination)
        if mutation == "extra-member":
            _write_private(variant / "unexpected.bin", b"unexpected")
        if mutation == "unknown-tool":
            manifest["tool_version"] = "unrecognized-tool-v9"
        if mutation == "bad-member-checksum":
            for member in manifest["members"]:
                if member["name"] == "object.data.enc":
                    member["sha256"] = "0" * 64
        manifest_bytes = _canonical_json(manifest)
        _write_private(variant / "manifest.json", manifest_bytes)
        marker = hashlib.sha256(manifest_bytes).hexdigest().encode("ascii") + b"\n"
        if mutation == "bad-marker":
            marker = b"0" * 64 + b"\n"
        _write_private(variant / ".complete", marker)
        return variant

    def _expect_bundle_rejection(self, name: str, mutation: str, reason: str) -> None:
        variant = self._variant(name, mutation)
        try:
            try:
                _inspect_bundle(variant, self.run_id)
            except RestoreFixtureError as error:
                if str(error) != reason:
                    raise RestoreFixtureError("negative-bundle-fixture-failed") from error
            else:
                raise RestoreFixtureError("invalid-backup-was-accepted")
        finally:
            shutil.rmtree(variant)
        if self._database_exists(self.target_db) or self._object_exists(self.target_object):
            raise RestoreFixtureError("invalid-backup-created-target-resources")

    def _expect_authentication_rejection(self, bundle: Path, key: TestKey) -> None:
        variant = self._variant("bad-authentication-tag", "bad-authentication-tag")
        try:
            manifest = _inspect_bundle(variant, self.run_id)
            object_member = next(member for member in manifest["members"] if member["name"] == "object.data.enc")
            try:
                _verify_envelope_authenticity(
                    variant / "object.data.enc",
                    key,
                    self.run_id,
                    "object.data.enc",
                )
            except RestoreFixtureError as error:
                if str(error) != "authentication-failed":
                    raise
            else:
                raise RestoreFixtureError("invalid-authentication-tag-was-accepted")
            if object_member["size_bytes"] != OBJECT_SIZE + len(MAGIC) + 32 + 16:
                raise RestoreFixtureError("invalid-authentication-fixture-size")
        finally:
            shutil.rmtree(variant)
        if self._database_exists(self.target_db) or self._object_exists(self.target_object):
            raise RestoreFixtureError("invalid-authentication-created-target-resources")

    def _pg_restore(self, dump_path: Path) -> None:
        with dump_path.open("rb") as dump:
            _run(
                [
                    "docker",
                    "exec",
                    "-i",
                    "--user",
                    "postgres",
                    self.pg_container,
                    "pg_restore",
                    "--exit-on-error",
                    "--no-owner",
                    "--no-acl",
                    "-U",
                    self.pg_user,
                    "-d",
                    self.target_db,
                ],
                stdin=dump,
                stdout=subprocess.DEVNULL,
            )

    def _row(self, database: str) -> str:
        return self._pg_query(
            database,
            "SELECT object_id, object_key, size_bytes, sha256, source_watermark, "
            "array_to_json(attempt_sequences)::text FROM public.backup_fixture_items",
        )

    def _validate_graph(self, database: str, manifest: dict[str, object]) -> None:
        expected = "\t".join(
            (
                str(manifest["object_id"]),
                str(manifest["object_key"]),
                str(manifest["object_size_bytes"]),
                str(manifest["object_sha256"]),
                str(manifest["source_watermark"]),
                json.dumps(manifest["attempt_sequences"], separators=(",", ":")),
            )
        )
        if self._row(database) != expected:
            raise RestoreFixtureError("database-object-graph-mismatch")
        schema_version = self._pg_query(database, "SELECT schema_version FROM public.backup_fixture_schema")
        if schema_version != SCHEMA_VERSION:
            raise RestoreFixtureError("restored-schema-version-mismatch")

    def _failure_cleanup_probe(self) -> None:
        failure_key = f"{self.prefix}/restore-rto/{self.run_id}/failure-probe/sentinel.data"
        db_created = False
        object_created = False
        body = self.work / "failure-sentinel"
        try:
            self.created_dbs.add(self.fail_db)
            self._pg_query(self._default_db(), f'CREATE DATABASE "{self.fail_db}"')
            db_created = True
            _write_private(body, b"synthetic-cleanup-probe\n")
            self.created_objects.add(failure_key)
            with body.open("rb") as stream:
                self._rc(
                    ["pipe", f"rustfs/{self.bucket}/{failure_key}"],
                    stdin=stream,
                    stdout=subprocess.DEVNULL,
                )
            object_created = True
            raise RestoreFixtureError("injected-local-cleanup-probe")
        except RestoreFixtureError as error:
            if str(error) != "injected-local-cleanup-probe":
                raise
        finally:
            if object_created:
                _run(
                    ["docker", "exec", self.storage_container, "/usr/bin/rc", "rm", f"rustfs/{self.bucket}/{failure_key}"],
                    stdout=subprocess.DEVNULL,
                )
                self.created_objects.discard(failure_key)
            if db_created:
                self._pg_query(
                    self._default_db(),
                    "SELECT pg_terminate_backend(pid) FROM pg_stat_activity "
                    f"WHERE datname = '{self.fail_db}' AND pid <> pg_backend_pid()",
                )
                self._pg_query(self._default_db(), f'DROP DATABASE "{self.fail_db}"')
                self.created_dbs.discard(self.fail_db)
            body.unlink(missing_ok=True)
        if self._database_exists(self.fail_db) or self._object_exists(failure_key):
            raise RestoreFixtureError("injected-failure-cleanup-incomplete")

    def run(self) -> int:
        self.initialize()
        assert self.work is not None
        try:
            source_body = self.work / "source-object.data"
            object_sha = self._generate_object(source_body)
            print("generated synthetic object", flush=True)
            source_version = self._create_source(source_body, object_sha)
            print("seeded isolated source database and object", flush=True)
            key = self._make_key()
            bundle = self._build_bundle(source_body, object_sha, source_version, key)
            source_body.unlink()
            print("built encrypted complete backup set", flush=True)

            self._expect_bundle_rejection("unknown-tool", "unknown-tool", "unsupported-tool-version")
            self._expect_bundle_rejection("bad-marker", "bad-marker", "complete-marker-mismatch")
            self._expect_bundle_rejection("missing-member", "missing-member", "backup-member-set-mismatch")
            self._expect_bundle_rejection("extra-member", "extra-member", "backup-member-set-mismatch")
            self._expect_bundle_rejection("bad-checksum", "bad-member-checksum", "member-checksum-mismatch")
            assert self.key is not None
            self._expect_authentication_rejection(bundle, self.key)
            print("rejected invalid backup variants before target writes", flush=True)

            started = time.monotonic()
            manifest = _inspect_bundle(bundle, self.run_id)
            for member in manifest["members"]:
                _verify_envelope_authenticity(
                    bundle / str(member["name"]),
                    self.key,
                    self.run_id,
                    str(member["name"]),
                )
            self._pg_query(self._default_db(), "SELECT 1")
            self._rc(["ls", f"rustfs/{self.bucket}/{self.prefix}/"])
            self._create_database(self.target_db)
            target_version = int(self._pg_query(self.target_db, "SHOW server_version_num"))
            if target_version != source_version or target_version != manifest["source_server_version"]:
                raise RestoreFixtureError("target-postgresql-version-mismatch")

            db_member = next(item for item in manifest["members"] if item["name"] == "database.dump.enc")
            object_member = next(item for item in manifest["members"] if item["name"] == "object.data.enc")
            dump_path = self.work / "restored-database.dump"
            _decrypt_file(
                bundle / "database.dump.enc",
                dump_path,
                self.key,
                self.run_id,
                "database.dump.enc",
                int(db_member["plaintext_size_bytes"]),
                str(db_member["plaintext_sha256"]),
            )
            self._pg_restore(dump_path)
            dump_path.unlink()
            self._validate_graph(self.target_db, manifest)

            restored_object = self.work / "restored-object.data"
            _decrypt_file(
                bundle / "object.data.enc",
                restored_object,
                self.key,
                self.run_id,
                "object.data.enc",
                int(object_member["plaintext_size_bytes"]),
                str(object_member["plaintext_sha256"]),
            )
            target_key = f"{self.prefix}/restore-rto/{self.run_id}/target/{manifest['object_key']}"
            self.target_object = target_key
            self._upload(target_key, restored_object)
            target_readback = self.work / "target-readback.data"
            self._download(target_key, target_readback)
            target_size, target_digest = _file_digest(target_readback)
            if target_size != manifest["object_size_bytes"] or target_digest != manifest["object_sha256"]:
                raise RestoreFixtureError("target-object-readback-mismatch")
            target_readback.unlink()
            restored_object.unlink()
            self._validate_graph(self.target_db, manifest)

            source_row = self._row(self.source_db)
            self._validate_graph(self.source_db, manifest)
            source_after = self.work / "source-after.data"
            self._download(self.source_object, source_after)
            source_size, source_digest = _file_digest(source_after)
            source_after.unlink()
            if source_row != self._row(self.source_db):
                raise RestoreFixtureError("source-database-changed")
            if source_size != OBJECT_SIZE or source_digest != manifest["object_sha256"]:
                raise RestoreFixtureError("source-object-changed")
            elapsed = time.monotonic() - started
            if elapsed > 3600:
                raise RestoreFixtureError("local-restore-rto-exceeded")

            self._failure_cleanup_probe()
            print(f"restored and verified isolated target in {elapsed:.3f} seconds", flush=True)
        finally:
            self.cleanup()
        print(f"RUN_ID local restore RTO passed: bytes={OBJECT_SIZE} elapsed_seconds={elapsed:.3f}")
        return 0

    def cleanup(self) -> None:
        errors: list[str] = []
        if self.created_objects and _run_optional(["docker", "inspect", self.storage_container]) != 0:
            errors.append("object-service-unavailable-during-cleanup")
        for key in sorted(self.created_objects, reverse=True):
            rc = _run_optional(
                [
                    "docker",
                    "exec",
                    self.storage_container,
                    "/usr/bin/rc",
                    "rm",
                    f"rustfs/{self.bucket}/{key}",
                ]
            )
            if rc == 0 or not self._object_exists(key):
                self.created_objects.discard(key)
            else:
                errors.append("object-cleanup-failed")
        for database in sorted(self.created_dbs, reverse=True):
            try:
                self._pg_query(
                    self._default_db(),
                    "SELECT pg_terminate_backend(pid) FROM pg_stat_activity "
                    f"WHERE datname = '{database}' AND pid <> pg_backend_pid()",
                )
                self._pg_query(self._default_db(), f'DROP DATABASE IF EXISTS "{database}"')
                self.created_dbs.discard(database)
            except RestoreFixtureError:
                errors.append("database-cleanup-failed")
        if self.key is not None:
            self.key = None
        if self.work is not None:
            work = self.work
            if work.parent != self.work_parent or work.is_symlink():
                errors.append("work-directory-identity-mismatch")
            else:
                shutil.rmtree(work, ignore_errors=True)
                if work.exists():
                    errors.append("work-directory-cleanup-failed")
            self.work = None
        if errors:
            raise RestoreFixtureError(",".join(sorted(set(errors))))


def main() -> int:
    try:
        fixture = LocalRestore(os.environ.get("RUN_ID", ""))
        return fixture.run()
    except RestoreFixtureError as error:
        print(f"local restore RTO fixture failed: {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
