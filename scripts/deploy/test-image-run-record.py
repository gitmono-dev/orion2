#!/usr/bin/env python3
"""Offline tests for the local image build record resolver."""

from __future__ import annotations

import json
import importlib.util
import os
import subprocess
import sys
import tempfile
from types import SimpleNamespace
from unittest.mock import patch
import unittest
from pathlib import Path


RESOLVER = Path(__file__).with_name("resolve-image-record.py")
CANDIDATE = "a" * 40
RELEASE_HEAD = "b" * 40
SPEC = importlib.util.spec_from_file_location("resolve_image_record", RESOLVER)
if SPEC is None or SPEC.loader is None:
    raise RuntimeError("could not load image record resolver")
RESOLVER_MODULE = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(RESOLVER_MODULE)


def record(**updates: object) -> dict[str, object]:
    value: dict[str, object] = {
        "schema": "orion2.image-run.v1",
        "build_id": "local-build-20261109-01",
        "status": "completed",
        "conclusion": "success",
        "candidate_sha": CANDIDATE,
        "release_head_sha": RELEASE_HEAD,
    }
    value.update(updates)
    return value


class ImageRunRecordTests(unittest.TestCase):
    def setUp(self) -> None:
        self.directory = tempfile.TemporaryDirectory(prefix="orion2-image-record-")
        self.root = Path(self.directory.name)
        self.path = self.root / "record.json"
        self.write_record(record())

    def tearDown(self) -> None:
        self.directory.cleanup()

    def write_record(self, value: dict[str, object] | bytes) -> None:
        content = value if isinstance(value, bytes) else json.dumps(value).encode()
        if self.path.exists():
            self.path.chmod(0o600)
        self.path.write_bytes(content)
        self.path.chmod(0o400)

    def invoke(
        self,
        *args: str,
        candidate: str = CANDIDATE,
        release_head: str = RELEASE_HEAD,
    ) -> subprocess.CompletedProcess[str]:
        return subprocess.run(
            [
                sys.executable,
                str(RESOLVER),
                "--completed-success",
                "--candidate",
                candidate,
                "--release-head",
                release_head,
                "--record",
                str(self.path),
                *args,
            ],
            check=False,
            capture_output=True,
            text=True,
        )

    def test_completed_success_returns_build_id_only(self) -> None:
        result = self.invoke()
        self.assertEqual(result.returncode, 0)
        self.assertEqual(result.stdout, "local-build-20261109-01\n")
        self.assertEqual(result.stderr, "")

    def test_rejects_running_status(self) -> None:
        self.write_record(record(status="in_progress"))
        self.assert_rejected("status")

    def test_rejects_unknown_status(self) -> None:
        self.write_record(record(status="paused"))
        self.assert_rejected("status")

    def test_rejects_failed_conclusion(self) -> None:
        self.write_record(record(conclusion="failure"))
        self.assert_rejected("conclusion")

    def test_rejects_candidate_mismatch(self) -> None:
        self.write_record(record(candidate_sha="c" * 40))
        self.assert_rejected("candidate")

    def test_rejects_malformed_candidate_argument(self) -> None:
        self.assert_rejected("usage", candidate="not-a-sha")

    def test_rejects_release_head_mismatch(self) -> None:
        self.write_record(record(release_head_sha="c" * 40))
        self.assert_rejected("release-head")

    def test_rejects_malformed_release_head_argument(self) -> None:
        self.assert_rejected("usage", release_head="not-a-sha")

    def test_rejects_malformed_record_candidate_sha(self) -> None:
        self.write_record(record(candidate_sha="not-a-sha"))
        self.assert_rejected("record")

    def test_rejects_malformed_record_release_head_sha(self) -> None:
        self.write_record(record(release_head_sha="not-a-sha"))
        self.assert_rejected("record")

    def test_rejects_invalid_build_id(self) -> None:
        self.write_record(record(build_id="../outside"))
        self.assert_rejected("build-id")

    def test_rejects_unknown_field(self) -> None:
        value = record()
        value["workflow_url"] = "https://example.invalid"
        self.write_record(value)
        self.assert_rejected("record")

    def test_rejects_missing_field(self) -> None:
        value = record()
        del value["conclusion"]
        self.write_record(value)
        self.assert_rejected("record")

    def test_rejects_duplicate_json_key(self) -> None:
        content = (
            '{"schema":"orion2.image-run.v1","schema":"orion2.image-run.v1",'
            '"build_id":"local-build-01","status":"completed",'
            '"conclusion":"success","candidate_sha":"'
            + CANDIDATE
            + '","release_head_sha":"'
            + RELEASE_HEAD
            + '"}'
        ).encode()
        self.write_record(content)
        self.assert_rejected("record")

    def test_rejects_malformed_json(self) -> None:
        self.write_record(b"{")
        self.assert_rejected("record")

    def test_rejects_symlink(self) -> None:
        target = self.root / "target.json"
        target.write_bytes(self.path.read_bytes())
        target.chmod(0o400)
        self.path.unlink()
        self.path.symlink_to(target)
        self.assert_rejected("record")

    def test_rejects_writable_record(self) -> None:
        self.path.chmod(0o600)
        self.assert_rejected("record-permissions")

    def test_rejects_non_regular_record(self) -> None:
        self.path.unlink()
        self.path.mkdir()
        self.assert_rejected("record")

    def test_rejects_oversized_record(self) -> None:
        self.write_record(b" " * 65_537)
        self.assert_rejected("record-size")

    def test_rejects_record_changed_during_read(self) -> None:
        current = self.path.stat()
        before = SimpleNamespace(
            st_dev=current.st_dev,
            st_ino=current.st_ino,
            st_mode=current.st_mode,
            st_uid=current.st_uid,
            st_size=current.st_size,
            st_mtime_ns=current.st_mtime_ns,
            st_ctime_ns=current.st_ctime_ns,
        )
        after = SimpleNamespace(
            st_dev=before.st_dev,
            st_ino=before.st_ino,
            st_mode=before.st_mode,
            st_uid=before.st_uid,
            st_size=before.st_size,
            st_mtime_ns=before.st_mtime_ns,
            st_ctime_ns=before.st_ctime_ns + 1,
        )
        with patch("os.fstat", side_effect=[before, after]):
            with self.assertRaises(RESOLVER_MODULE.Rejected) as error:
                RESOLVER_MODULE.read_record(str(self.path))
        self.assertEqual(error.exception.reason, "record-changed")

    def test_rejects_repeated_mode(self) -> None:
        self.assert_rejected("usage", "--completed-success")

    def test_rejects_repeated_record_argument(self) -> None:
        self.assert_rejected("usage", "--record", str(self.path))

    def test_rejects_missing_required_argument(self) -> None:
        self.assert_rejected("usage", "--record")

    def assert_rejected(
        self,
        reason: str,
        *args: str,
        candidate: str = CANDIDATE,
        release_head: str = RELEASE_HEAD,
    ) -> None:
        result = self.invoke(*args, candidate=candidate, release_head=release_head)
        self.assertEqual(result.returncode, 2)
        self.assertEqual(result.stdout, "")
        self.assertEqual(
            result.stderr,
            f"image record resolution rejected: {reason}\n",
        )


if __name__ == "__main__":
    unittest.main()
