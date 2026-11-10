#!/usr/bin/env python3
"""Verify a local cutover tool against a private worktree identity record."""

from __future__ import annotations

import hashlib
import json
import os
from pathlib import Path
import re
import stat
import subprocess


MEMBERS = (
    "scripts/deploy/check-cutover.sh",
    "scripts/deploy/local_cutover_contract.py",
    "scripts/deploy/local_cutover_runtime.py",
    "scripts/deploy/with-release-pins.sh",
)
SCHEMA = "orion2.local-operator-provenance.v1"


class OperatorProvenanceError(ValueError):
    """Raised when local operator identity is missing or inconsistent."""


def _reject(reason: str) -> None:
    raise OperatorProvenanceError(reason)


def _json(value) -> bytes:
    return (json.dumps(value, sort_keys=True, separators=(",", ":")) + "\n").encode()


def _root(path: Path) -> Path:
    if not path.is_absolute() or path.is_symlink() or path.resolve(strict=True) != path:
        _reject("invalid-operator-root")
    if not stat.S_ISDIR(path.stat().st_mode):
        _reject("invalid-operator-root")
    return path


def create_record(root: Path, output: Path) -> Path:
    root = _root(root)
    expected = os.environ.get("ORION_EXPECTED_OPERATOR_TOOL_SHA")
    if not expected or re.fullmatch(r"[0-9a-f]{40}", expected) is None:
        _reject("expected-operator-sha-required")
    head = subprocess.run(
        ["libra", "rev-parse", "HEAD"], cwd=root, check=True,
        capture_output=True, text=True, timeout=10,
    ).stdout.strip()
    if head != expected:
        _reject("operator-head-mismatch")
    members = []
    for relative in MEMBERS:
        path = root / relative
        info = path.lstat()
        if not stat.S_ISREG(info.st_mode) or stat.S_ISLNK(info.st_mode):
            _reject("invalid-operator-member")
        content = path.read_bytes()
        if len(content) > 1 << 20:
            _reject("operator-member-too-large")
        members.append({
            "path": relative,
            "sha256": hashlib.sha256(content).hexdigest(),
            "worktree_blob": subprocess.run(
                ["libra", "hash-object", str(path)], cwd=root, check=True,
                capture_output=True, text=True, timeout=10,
            ).stdout.strip(),
        })
    body = {"schema": SCHEMA, "operator_tool_sha": head, "members": members}
    envelope = {"provenance": body, "provenance_sha256": hashlib.sha256(_json(body)).hexdigest()}
    output.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
    content = _json(envelope)
    descriptor = os.open(output, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o600)
    with os.fdopen(descriptor, "wb") as destination:
        destination.write(content)
        destination.flush()
        os.fsync(destination.fileno())
    if output.read_bytes() != content:
        _reject("operator-record-readback")
    return output


def verify_operator(root: Path) -> str:
    root = _root(root)
    expected = os.environ.get("ORION_EXPECTED_OPERATOR_TOOL_SHA")
    if not expected:
        _reject("expected-operator-sha-required")
    record_value = os.environ.get("ORION_OPERATOR_PROVENANCE_RECORD")
    if not record_value:
        _reject("operator-provenance-record-required")
    record_path = Path(record_value)
    if not record_path.is_absolute() or record_path.is_symlink():
        _reject("invalid-operator-record")
    info = record_path.lstat()
    if not stat.S_ISREG(info.st_mode) or stat.S_IMODE(info.st_mode) != 0o600:
        _reject("invalid-operator-record")
    content = record_path.read_bytes()
    if len(content) > 65536:
        _reject("invalid-operator-record")
    try:
        envelope = json.loads(content)
        body = envelope["provenance"]
    except (json.JSONDecodeError, KeyError, TypeError) as error:
        raise OperatorProvenanceError("invalid-operator-record") from error
    if body.get("schema") != SCHEMA or body.get("operator_tool_sha") != expected:
        _reject("operator-pin-mismatch")
    if envelope.get("provenance_sha256") != hashlib.sha256(_json(body)).hexdigest():
        _reject("operator-record-digest-mismatch")
    for member in body.get("members", []):
        if member.get("path") not in MEMBERS:
            _reject("unexpected-operator-member")
        path = root / member["path"]
        if path.is_symlink() or not path.is_file():
            _reject("invalid-operator-member")
        if hashlib.sha256(path.read_bytes()).hexdigest() != member.get("sha256"):
            _reject("operator-member-mismatch")
    if [member.get("path") for member in body.get("members", [])] != list(MEMBERS):
        _reject("operator-member-set-mismatch")
    return f"local operator provenance ok: operator_tool_sha={expected}"
