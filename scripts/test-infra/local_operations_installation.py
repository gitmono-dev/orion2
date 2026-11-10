"""Install a verified operations fixture tree under a private RUN_ID root."""

from __future__ import annotations

import argparse
from dataclasses import dataclass
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import stat
import sys
import tempfile
import uuid
from typing import Any

from local_operations_manifests import OPERATIONS_MEMBERS, verify_operations_manifest


SCHEMA = "orion2.local-operations-install.v1"
RUN_ID_RE = re.compile(r"^[a-z0-9][a-z0-9-]{0,48}$")
SHA256_RE = re.compile(r"^[0-9a-f]{64}$")
MAX_MEMBER_BYTES = 1 << 20
MAX_RECORD_BYTES = 64 * 1024


class OperationsInstallError(ValueError):
    """Raised when a local operations fixture installation is invalid."""


@dataclass(frozen=True)
class Installation:
    install_id: str
    manifest_sha256: str
    install_tool_sha256: str
    path: Path
    current: Path


def _reject(reason: str) -> None:
    raise OperationsInstallError(reason)


def _canonical_json(value: Any) -> bytes:
    try:
        return (
            json.dumps(
                value,
                allow_nan=False,
                ensure_ascii=True,
                sort_keys=True,
                separators=(",", ":"),
            )
            + "\n"
        ).encode("ascii")
    except (TypeError, ValueError, UnicodeEncodeError) as error:
        raise OperationsInstallError("invalid-record-value") from error


def _canonical_directory(path: Path, reason: str) -> Path:
    if not path.is_absolute():
        _reject(reason)
    try:
        info = path.lstat()
        canonical = path.resolve(strict=True)
    except OSError as error:
        raise OperationsInstallError(reason) from error
    if canonical != path or stat.S_ISLNK(info.st_mode) or not stat.S_ISDIR(info.st_mode):
        _reject(reason)
    current = path
    while True:
        try:
            ancestor = current.lstat()
        except OSError as error:
            raise OperationsInstallError(reason) from error
        if stat.S_ISLNK(ancestor.st_mode) or not stat.S_ISDIR(ancestor.st_mode):
            _reject(reason)
        if current == current.parent:
            break
        current = current.parent
    return path


def _read_regular_file(path: Path, *, maximum: int, reason: str) -> bytes:
    try:
        info = path.lstat()
    except OSError as error:
        raise OperationsInstallError(reason) from error
    if stat.S_ISLNK(info.st_mode) or not stat.S_ISREG(info.st_mode):
        _reject(reason)
    flags = os.O_RDONLY | os.O_CLOEXEC | os.O_NOFOLLOW | os.O_NONBLOCK
    try:
        descriptor = os.open(path, flags)
    except OSError as error:
        raise OperationsInstallError(reason) from error
    try:
        before = os.fstat(descriptor)
        if (
            not stat.S_ISREG(before.st_mode)
            or (before.st_dev, before.st_ino) != (info.st_dev, info.st_ino)
            or before.st_size > maximum
        ):
            _reject(reason)
        content = bytearray()
        while chunk := os.read(descriptor, min(64 * 1024, maximum + 1 - len(content))):
            content.extend(chunk)
            if len(content) > maximum:
                _reject(reason)
        after = os.fstat(descriptor)
        if (
            (after.st_dev, after.st_ino, after.st_size, after.st_mtime_ns, after.st_ctime_ns)
            != (before.st_dev, before.st_ino, before.st_size, before.st_mtime_ns, before.st_ctime_ns)
            or len(content) != after.st_size
        ):
            _reject(reason)
        return bytes(content)
    finally:
        os.close(descriptor)


def _read_source_member(root: Path, relative: str) -> bytes:
    parts = relative.split("/")
    if not parts or any(part in ("", ".", "..") for part in parts):
        _reject("invalid-member-path")
    path = root
    for index, part in enumerate(parts):
        path = path / part
        try:
            info = path.lstat()
        except OSError as error:
            raise OperationsInstallError("missing-source-member") from error
        if stat.S_ISLNK(info.st_mode):
            _reject("symlink-source-member")
        is_last = index == len(parts) - 1
        if (is_last and not stat.S_ISREG(info.st_mode)) or (
            not is_last and not stat.S_ISDIR(info.st_mode)
        ):
            _reject("invalid-source-member-type")
    if path.resolve(strict=True) != path:
        _reject("noncanonical-source-member")
    return _read_regular_file(path, maximum=MAX_MEMBER_BYTES, reason="invalid-source-member")


def verify_install_tool(expected_sha256: str) -> tuple[Path, str]:
    if not isinstance(expected_sha256, str) or SHA256_RE.fullmatch(expected_sha256) is None:
        _reject("invalid-expected-install-tool-sha256")
    path = Path(__file__).absolute()
    repository = path.parents[2]
    expected_path = repository / "scripts" / "test-infra" / "local_operations_installation.py"
    if path != expected_path:
        _reject("invalid-install-tool-path")
    _canonical_directory(repository, "invalid-install-tool-root")
    _canonical_directory(repository / ".libra", "invalid-install-tool-root")
    _canonical_directory(path.parent, "invalid-install-tool-directory")
    content = _read_regular_file(path, maximum=MAX_MEMBER_BYTES, reason="invalid-install-tool")
    actual_sha256 = hashlib.sha256(content).hexdigest()
    if actual_sha256 != expected_sha256:
        _reject("install-tool-sha256-mismatch")
    return path, actual_sha256


def _write_new_file(path: Path, content: bytes) -> None:
    descriptor = os.open(
        path,
        os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_CLOEXEC | os.O_NOFOLLOW,
        0o600,
    )
    try:
        offset = 0
        while offset < len(content):
            offset += os.write(descriptor, content[offset:])
        os.fsync(descriptor)
        os.fchmod(descriptor, 0o444)
    finally:
        os.close(descriptor)


def _member_records(manifest_path: Path, run_id: str) -> list[dict[str, str | int]]:
    content = _read_regular_file(
        manifest_path, maximum=MAX_RECORD_BYTES, reason="invalid-source-manifest"
    )
    try:
        envelope = json.loads(content.decode("utf-8"))
        body = envelope["manifest"]
        members = body["members"]
    except (UnicodeDecodeError, json.JSONDecodeError, KeyError, TypeError) as error:
        raise OperationsInstallError("invalid-source-manifest") from error
    if body.get("run_id") != run_id or [item.get("path") for item in members] != list(
        OPERATIONS_MEMBERS
    ):
        _reject("source-manifest-members-mismatch")
    return members


def _manifest_digest(run_id: str, members: list[dict[str, str | int]]) -> str:
    body = {
        "component": "operations-fixtures",
        "members": members,
        "run_id": run_id,
        "schema": "orion2.operations-fixture-manifest.v1",
    }
    return hashlib.sha256(_canonical_json(body)).hexdigest()


def _verify_manifest(source_root: Path, run_id: str, manifest_path: Path) -> str:
    try:
        return verify_operations_manifest(source_root, run_id, manifest_path)
    except ValueError as error:
        raise OperationsInstallError(str(error)) from error


def _write_record(stage: Path, run_id: str, record: dict[str, Any]) -> None:
    record_path = stage / run_id / "operations-release.json"
    _write_new_file(record_path, _canonical_json(record))


def _read_record(install_path: Path, run_id: str) -> dict[str, Any]:
    record_path = install_path / run_id / "operations-release.json"
    content = _read_regular_file(
        record_path, maximum=MAX_RECORD_BYTES, reason="invalid-install-record"
    )
    try:
        record = json.loads(content.decode("ascii"))
    except (UnicodeDecodeError, json.JSONDecodeError) as error:
        raise OperationsInstallError("invalid-install-record") from error
    if not isinstance(record, dict) or _canonical_json(record) != content:
        _reject("noncanonical-install-record")
    return record


def _verify_install(
    install_path: Path,
    run_id: str,
    *,
    expected_manifest_sha256: str | None = None,
    expected_tool_sha256: str | None = None,
) -> dict[str, Any]:
    _canonical_directory(install_path, "invalid-installation-directory")
    info = install_path.stat()
    if info.st_uid != os.getuid() or stat.S_IMODE(info.st_mode) != 0o555:
        _reject("invalid-installation-directory")
    record = _read_record(install_path, run_id)
    expected_keys = {
        "current_target",
        "install_id",
        "install_tool_path",
        "install_tool_sha256",
        "manifest_sha256",
        "members",
        "run_id",
        "schema",
    }
    if set(record) != expected_keys or record.get("schema") != SCHEMA:
        _reject("invalid-install-record")
    install_id = record["install_id"]
    tool_sha = record["install_tool_sha256"]
    if not isinstance(tool_sha, str) or SHA256_RE.fullmatch(tool_sha) is None:
        _reject("install-record-mismatch")
    tool_path, actual_tool_sha = verify_install_tool(tool_sha)
    members = record["members"]
    if (
        not isinstance(members, list)
        or [entry.get("path") for entry in members if isinstance(entry, dict)]
        != list(OPERATIONS_MEMBERS)
        or len(members) != len(OPERATIONS_MEMBERS)
        or any(
            set(entry) != {"path", "sha256", "size"}
            or not isinstance(entry["path"], str)
            or not isinstance(entry["size"], int)
            or isinstance(entry["size"], bool)
            or entry["size"] < 0
            or not isinstance(entry["sha256"], str)
            or SHA256_RE.fullmatch(entry["sha256"]) is None
            for entry in members
            if isinstance(entry, dict)
        )
        or any(not isinstance(entry, dict) for entry in members)
    ):
        _reject("invalid-install-members")
    manifest_sha = _manifest_digest(run_id, members)
    if (
        record["run_id"] != run_id
        or record["manifest_sha256"] != manifest_sha
        or record["current_target"] != f"versions/{install_id}"
        or not isinstance(install_id, str)
        or SHA256_RE.fullmatch(install_id) is None
        or record["install_tool_path"] != str(tool_path)
        or actual_tool_sha != tool_sha
        or install_id != hashlib.sha256(f"{manifest_sha}:{tool_sha}".encode("ascii")).hexdigest()
        or install_path.name != install_id
    ):
        _reject("install-record-mismatch")
    if expected_manifest_sha256 is not None and manifest_sha != expected_manifest_sha256:
        _reject("manifest-readback-mismatch")
    if expected_tool_sha256 is not None and tool_sha != expected_tool_sha256:
        _reject("install-tool-mismatch")
    expected_files = set(OPERATIONS_MEMBERS) | {f"{run_id}/operations-release.json", "ops.env"}
    actual_files: set[str] = set()
    actual_directories: set[str] = set()
    for path in install_path.rglob("*"):
        relative = path.relative_to(install_path).as_posix()
        info = path.lstat()
        if stat.S_ISLNK(info.st_mode):
            _reject("invalid-install-member")
        if stat.S_ISDIR(info.st_mode):
            actual_directories.add(relative)
        elif stat.S_ISREG(info.st_mode):
            actual_files.add(relative)
        else:
            _reject("invalid-install-member")
        if info.st_uid != os.getuid() or stat.S_IMODE(info.st_mode) != (
            0o555 if stat.S_ISDIR(info.st_mode) else 0o444
        ):
            _reject("invalid-install-member")
    if actual_files != expected_files or actual_directories != {
        "scripts",
        "scripts/test-infra",
        run_id,
    }:
        _reject("install-member-set-mismatch")
    run_root = install_path.parent.parent
    expected_ops_env = (
        f"ORION_OPERATIONS_CURRENT={run_root / 'current'}\n"
        f"ORION_OPERATIONS_INSTALL={install_path}\n"
        f"ORION_OPERATIONS_MANIFEST_SHA256={manifest_sha}\n"
    ).encode("utf-8")
    actual_ops_env = _read_regular_file(
        install_path / "ops.env", maximum=MAX_RECORD_BYTES, reason="invalid-ops-env"
    )
    if actual_ops_env != expected_ops_env:
        _reject("ops-env-mismatch")
    for entry in members:
        content = _read_source_member(install_path, entry["path"])
        if len(content) != entry["size"] or hashlib.sha256(content).hexdigest() != entry["sha256"]:
            _reject("installed-member-integrity-mismatch")
    return record


def _validate_run_root(scratch_root: Path, run_id: str, source_root: Path) -> Path:
    if not isinstance(run_id, str) or RUN_ID_RE.fullmatch(run_id) is None:
        _reject("invalid-run-id")
    scratch = _canonical_directory(Path(scratch_root), "invalid-scratch-root")
    source = _canonical_directory(Path(source_root), "invalid-source-root")
    system_temp = Path(tempfile.gettempdir()).resolve(strict=True)
    info = scratch.stat()
    if (
        scratch == system_temp
        or not scratch.is_relative_to(system_temp)
        or scratch.is_relative_to(source)
        or info.st_uid != os.getuid()
        or stat.S_IMODE(info.st_mode) & 0o077
    ):
        _reject("invalid-scratch-root")
    run_root = scratch / run_id
    try:
        run_root.mkdir(mode=0o700)
    except FileExistsError:
        pass
    except OSError as error:
        raise OperationsInstallError("invalid-run-root") from error
    _canonical_directory(run_root, "invalid-run-root")
    run_info = run_root.stat()
    if run_info.st_uid != os.getuid() or stat.S_IMODE(run_info.st_mode) != 0o700:
        _reject("invalid-run-root")
    return run_root


def _write_ops_env(stage: Path, current: Path, install_path: Path, manifest_sha: str) -> None:
    values = (
        f"ORION_OPERATIONS_CURRENT={current}",
        f"ORION_OPERATIONS_INSTALL={install_path}",
        f"ORION_OPERATIONS_MANIFEST_SHA256={manifest_sha}",
    )
    if any("\n" in value or "\r" in value for value in values):
        _reject("invalid-ops-env-value")
    _write_new_file(stage / "ops.env", ("\n".join(values) + "\n").encode("utf-8"))


def _make_read_only(root: Path) -> None:
    for path in sorted(root.rglob("*"), key=lambda item: len(item.parts), reverse=True):
        info = path.lstat()
        if stat.S_ISLNK(info.st_mode):
            _reject("symlink-in-installation")
        os.chmod(path, 0o555 if stat.S_ISDIR(info.st_mode) else 0o444)
    os.chmod(root, 0o555)


def _remove_stage(path: Path) -> None:
    if not path.exists():
        return
    for child in path.rglob("*"):
        if child.is_symlink():
            child.unlink()
        elif child.is_dir():
            child.chmod(0o700)
        else:
            child.chmod(0o600)
    path.chmod(0o700)
    shutil.rmtree(path)


def _fsync_directory(path: Path) -> None:
    descriptor = os.open(path, os.O_RDONLY | os.O_DIRECTORY | os.O_CLOEXEC)
    try:
        os.fsync(descriptor)
    finally:
        os.close(descriptor)


def _replace_current(run_root: Path, current: Path, target: str) -> None:
    temporary_link = run_root / f".current-{uuid.uuid4().hex}"
    os.symlink(target, temporary_link)
    try:
        os.replace(temporary_link, current)
        _fsync_directory(run_root)
    finally:
        temporary_link.unlink(missing_ok=True)


def _switch_current(
    run_root: Path, current: Path, target: str, new_install: Path, run_id: str
) -> None:
    previous: str | None = None
    try:
        info = current.lstat()
    except FileNotFoundError:
        info = None
    except OSError as error:
        raise OperationsInstallError("invalid-current-link") from error
    if info is not None:
        if not stat.S_ISLNK(info.st_mode):
            _reject("invalid-current-link")
        previous = os.readlink(current)
        if Path(previous).is_absolute() or ".." in Path(previous).parts:
            _reject("invalid-current-target")
        try:
            previous_path = (run_root / previous).resolve(strict=True)
        except OSError as error:
            raise OperationsInstallError("invalid-current-target") from error
        versions_root = run_root / "versions"
        if previous_path.parent != versions_root.resolve(strict=True):
            _reject("invalid-current-target")
        _verify_install(previous_path, run_id)

    try:
        _replace_current(run_root, current, target)
        if os.readlink(current) != target or current.resolve(strict=True) != new_install:
            _reject("current-readback-mismatch")
        _verify_install(new_install, run_id)
    except (OSError, OperationsInstallError) as error:
        try:
            if previous is None:
                current.unlink(missing_ok=True)
                _fsync_directory(run_root)
            else:
                _replace_current(run_root, current, previous)
        except OSError as rollback_error:
            raise OperationsInstallError("current-rollback-failed") from rollback_error
        if isinstance(error, OperationsInstallError):
            raise
        raise OperationsInstallError("current-switch-failed") from error


def install_operations_fixture(
    source_root: Path,
    manifest_path: Path,
    run_id: str,
    scratch_root: Path,
    *,
    expected_tool_sha256: str,
) -> Installation:
    source = _canonical_directory(Path(source_root), "invalid-source-root")
    if not isinstance(run_id, str) or RUN_ID_RE.fullmatch(run_id) is None:
        _reject("invalid-run-id")
    tool_path, tool_sha = verify_install_tool(expected_tool_sha256)
    manifest = Path(manifest_path)
    if not manifest.is_absolute():
        _reject("invalid-source-manifest")
    manifest_sha = _verify_manifest(source, run_id, manifest)
    members = _member_records(manifest, run_id)
    install_id = hashlib.sha256(
        f"{manifest_sha}:{tool_sha}".encode("ascii")
    ).hexdigest()
    run_root = _validate_run_root(Path(scratch_root), run_id, source)
    versions_root = run_root / "versions"
    try:
        versions_root.mkdir(mode=0o700)
    except FileExistsError:
        pass
    _canonical_directory(versions_root, "invalid-versions-directory")
    version_info = versions_root.stat()
    if version_info.st_uid != os.getuid() or stat.S_IMODE(version_info.st_mode) != 0o700:
        _reject("invalid-versions-directory")
    current = run_root / "current"
    final = versions_root / install_id
    target = f"versions/{install_id}"

    if final.exists():
        _verify_install(
            final,
            run_id,
            expected_manifest_sha256=manifest_sha,
            expected_tool_sha256=tool_sha,
        )
        _switch_current(run_root, current, target, final, run_id)
        return Installation(install_id, manifest_sha, tool_sha, final, current)
    try:
        final.lstat()
    except FileNotFoundError:
        pass
    else:
        _reject("installation-id-conflict")

    stage = Path(tempfile.mkdtemp(prefix=".install-", dir=versions_root))
    try:
        stage.chmod(0o700)
        for entry in members:
            relative = entry["path"]
            content = _read_source_member(source, relative)
            if len(content) != entry["size"] or hashlib.sha256(content).hexdigest() != entry["sha256"]:
                _reject("source-member-changed")
            destination = stage / relative
            destination.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
            _write_new_file(destination, content)

        record = {
            "current_target": target,
            "install_id": install_id,
            "install_tool_path": str(tool_path),
            "install_tool_sha256": tool_sha,
            "manifest_sha256": manifest_sha,
            "members": members,
            "run_id": run_id,
            "schema": SCHEMA,
        }
        (stage / run_id).mkdir(mode=0o700)
        _write_ops_env(stage, current, final, manifest_sha)
        _write_record(stage, run_id, record)
        _make_read_only(stage)
        os.rename(stage, final)
        _fsync_directory(versions_root)
        _verify_install(
            final,
            run_id,
            expected_manifest_sha256=manifest_sha,
            expected_tool_sha256=tool_sha,
        )
    except (OSError, OperationsInstallError) as error:
        _remove_stage(stage)
        if final.exists() and final != current.resolve(strict=False):
            _remove_stage(final)
        if isinstance(error, OperationsInstallError):
            raise
        raise OperationsInstallError("installation-publish-failed") from error

    _switch_current(run_root, current, target, final, run_id)
    return Installation(install_id, manifest_sha, tool_sha, final, current)


def _main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(prog="local_operations_installation.py")
    parser.add_argument("--check-only", action="store_true")
    parser.add_argument("--expected-sha256", required=True)
    arguments = parser.parse_args(argv)
    if not arguments.check_only:
        parser.error("--check-only is required")
    try:
        _, actual_sha256 = verify_install_tool(arguments.expected_sha256)
    except OperationsInstallError as error:
        print(f"local installation tool check rejected: {error}", file=sys.stderr)
        return 2
    print(actual_sha256)
    return 0


if __name__ == "__main__":
    raise SystemExit(_main())
