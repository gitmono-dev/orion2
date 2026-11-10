#!/usr/bin/env python3
"""Local-only identity, schema and cleanup contracts for cutover fixtures."""

from __future__ import annotations

import hashlib
import json
import os
from pathlib import Path
import re
import stat
import tempfile
from typing import Any


SCHEMA = "orion2.local-cutover-contract.v1"
MODES = ("rehearse", "cutover", "observe")
RUN_ID_RE = re.compile(r"^[a-z0-9][a-z0-9-]{0,47}$")
HEX_RE = re.compile(r"^[0-9a-f]+$")


class CutoverContractError(ValueError):
    """Raised when a local cutover fixture violates its shared contract."""


def _reject(reason: str) -> None:
    raise CutoverContractError(reason)


def _hex(value: Any, size: int) -> str:
    if not isinstance(value, str) or len(value) != size or HEX_RE.fullmatch(value) is None:
        _reject("invalid-candidate-identity")
    return value


def candidate_identity(candidate: str, digest: str, deployment_sha: str) -> dict[str, Any]:
    _hex(candidate, 40)
    _hex(deployment_sha, 40)
    if candidate != deployment_sha:
        _reject("candidate-deployment-mismatch")
    return {
        "candidate": candidate,
        "deployment_sha": deployment_sha,
        "digest": "sha256:" + _hex(digest.removeprefix("sha256:"), 64),
        "binary_schema": 1,
    }


def fixture_input(mode: str, run_id: str, identity: dict[str, Any]) -> dict[str, Any]:
    if mode not in MODES:
        _reject("invalid-cutover-mode")
    if RUN_ID_RE.fullmatch(run_id) is None:
        _reject("invalid-run-id")
    expected = candidate_identity("a" * 40, "b" * 64, "a" * 40)
    if identity != expected:
        _reject("unauthorized-candidate-or-schema")
    return {
        "mode": mode,
        "run_id": run_id,
        "trust_domain": "local-test",
        "candidate": identity,
    }


def canonical_json(value: Any) -> bytes:
    return (json.dumps(value, sort_keys=True, separators=(",", ":")) + "\n").encode()


def contract_record(mode: str, run_id: str, identity: dict[str, Any]) -> dict[str, Any]:
    request = fixture_input(mode, run_id, identity)
    body = {
        "schema": SCHEMA,
        "request": request,
        "checks": {
            "identity": "exact",
            "binary_schema": "current",
            "trust_isolated": True,
            "business_data_writes": 0,
            "namespace": "preserved",
            "cleanup": "complete",
        },
    }
    return {"contract": body, "contract_sha256": hashlib.sha256(canonical_json(body)).hexdigest()}


def _private_root(root: Path) -> Path:
    if not root.is_absolute() or root.is_symlink() or root.resolve(strict=True) != root:
        _reject("invalid-fixture-root")
    if not stat.S_ISDIR(root.stat().st_mode) or stat.S_IMODE(root.stat().st_mode) & 0o077:
        _reject("public-fixture-root")
    return root


def write_record(mode: str, run_id: str, identity: dict[str, Any], root: Path) -> Path:
    envelope = contract_record(mode, run_id, identity)
    directory = _private_root(root) / run_id
    directory.mkdir(mode=0o700, exist_ok=False)
    path = directory / f"{mode}-contract.json"
    content = canonical_json(envelope)
    descriptor = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o600)
    with os.fdopen(descriptor, "wb") as output:
        output.write(content)
        output.flush()
        os.fsync(output.fileno())
    if path.read_bytes() != content:
        _reject("contract-readback-mismatch")
    return path


def default_identity() -> dict[str, Any]:
    return candidate_identity("a" * 40, "b" * 64, "a" * 40)


def offline_check(mode: str, run_id: str, root: Path | None = None) -> Path:
    temporary = None
    if root is None:
        temporary = tempfile.TemporaryDirectory(prefix="orion2-cutover-contract-")
        root = Path(temporary.name)
        root.chmod(0o700)
    try:
        if mode == "rehearse":
            from local_cutover_runtime import rehearse

            path = rehearse(run_id, root)
            return path
        if mode == "cutover":
            from local_cutover_runtime import cutover

            path = cutover(run_id, root)
            return path
        if mode == "observe":
            from local_cutover_runtime import observe

            path = observe(run_id, root)
            return path
        path = write_record(mode, run_id, default_identity(), root)
        print(f"local cutover contract ok: mode={mode} schema=current trust=local-test")
        return path
    finally:
        if temporary is not None:
            temporary.cleanup()
