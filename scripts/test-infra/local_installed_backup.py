#!/usr/bin/env python3
"""Run small backup, restore and timer fixtures from a read-only installation."""

from __future__ import annotations

import argparse
from datetime import datetime, timezone
import hashlib
import os
from pathlib import Path
import shlex
import stat
import subprocess
import sys

from local_backup_repository import (
    create_repository,
    list_complete_backups,
    publish_backup,
)


MAX_REPRESENTATIVE_BYTES = 64 * 1024**2


def _canonical(path: Path) -> Path:
    if not path.is_absolute() or path.is_symlink() or path.resolve(strict=True) != path:
        raise ValueError("noncanonical-installed-ops-path")
    return path


def _source(work: Path) -> dict[str, bytes]:
    members = {}
    for name in ("database.dump", "objects.index"):
        path = work / "source" / name
        info = path.lstat()
        if not stat.S_ISREG(info.st_mode) or stat.S_ISLNK(info.st_mode):
            raise ValueError("invalid-representative-source")
        members[name] = path.read_bytes()
    if sum(map(len, members.values())) > MAX_REPRESENTATIVE_BYTES:
        raise ValueError("representative-data-exceeds-64-mib")
    return members


def backup(work: Path, run_id: str, backup_id: str) -> Path:
    work = _canonical(work)
    if not stat.S_ISDIR(work.stat().st_mode) or stat.S_IMODE(work.stat().st_mode) & 0o077:
        raise ValueError("public-installed-ops-work")
    members = _source(work)
    repository = work / run_id / "backup-repository"
    if not repository.exists():
        repository = create_repository(work, run_id)
    directory = publish_backup(
        repository, run_id, backup_id, "daily",
        datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        len(members["database.dump"]), "schema-v2", "local-installed-ops", members,
    )
    records = list_complete_backups(repository, run_id)
    if [record["path"] for record in records].count(directory) != 1:
        raise ValueError("installed-backup-readback-mismatch")
    print(f"installed backup complete: bytes={sum(map(len, members.values()))}")
    return directory


def restore(work: Path, run_id: str, backup_id: str) -> None:
    work = _canonical(work)
    records = list_complete_backups(work / run_id / "backup-repository", run_id)
    matches = [record for record in records if record["manifest"]["backup_id"] == backup_id]
    if len(matches) != 1:
        raise ValueError("installed-backup-not-unique")
    original = _source(work)
    restored = work / "restored" / backup_id
    restored.mkdir(mode=0o700, parents=True, exist_ok=False)
    for name, expected in original.items():
        content = (matches[0]["path"] / name).read_bytes()
        if hashlib.sha256(content).digest() != hashlib.sha256(expected).digest():
            raise ValueError("installed-restore-checksum-mismatch")
        descriptor = os.open(restored / name, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
        with os.fdopen(descriptor, "wb") as output:
            output.write(content)
    print(f"installed restore verified: backup={backup_id}")


def run_timer(work: Path, run_id: str, install: Path) -> None:
    work, install = _canonical(work), _canonical(install)
    service = work / "orion2-installed-backup.service"
    timer = work / "orion2-installed-backup.timer"
    helper = install / "scripts/test-infra/local_installed_backup.py"
    fields = {}
    for line in service.read_text(encoding="utf-8").splitlines():
        if line.startswith(("ExecStart=", "Type=", "WorkingDirectory=")):
            key, value = line.split("=", 1)
            fields[key] = value
    command = shlex.split(fields.get("ExecStart", ""))
    expected = [sys.executable, str(helper), "backup", "--work", str(work), "--run-id", run_id, "--backup-id", "timer-001"]
    if fields.get("Type") != "oneshot" or command != expected:
        raise ValueError("timer-does-not-use-installed-service")
    if "OnCalendar=*-*-* 00:00:00" not in timer.read_text(encoding="utf-8"):
        raise ValueError("timer-schedule-mismatch")
    subprocess.run(command, timeout=60, check=True)
    if not (work / run_id / "backup-repository/timer-001/.complete").is_file():
        raise ValueError("timer-backup-not-complete")
    print("installed timer invoked the same read-only service")


def main() -> int:
    parser = argparse.ArgumentParser(prog="local_installed_backup.py")
    parser.add_argument("mode", choices=("backup", "restore", "timer"))
    parser.add_argument("--work", required=True, type=Path)
    parser.add_argument("--run-id", required=True)
    parser.add_argument("--backup-id", default="manual-001")
    parser.add_argument("--install", type=Path)
    args = parser.parse_args()
    try:
        if args.mode == "backup":
            backup(args.work, args.run_id, args.backup_id)
        elif args.mode == "restore":
            restore(args.work, args.run_id, args.backup_id)
        else:
            if args.install is None:
                raise ValueError("timer-install-path-required")
            run_timer(args.work, args.run_id, args.install)
    except (OSError, ValueError, subprocess.SubprocessError) as error:
        print(f"installed ops rejected: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
