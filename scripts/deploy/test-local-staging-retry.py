#!/usr/bin/env python3
"""Offline checks for the staging retry verifier's parsing and comparisons."""

from __future__ import annotations

import importlib.util
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest import mock

SCRIPT_DIR = Path(__file__).resolve().parent
sys.path.insert(0, str(SCRIPT_DIR))
# The integration runner exports shell options; they are not Python variables.
os.environ.pop("SHELLOPTS", None)
SPEC = importlib.util.spec_from_file_location("local_staging_retry", SCRIPT_DIR / "local-staging-retry.py")
assert SPEC is not None and SPEC.loader is not None
retry = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(retry)


class LocalStagingRetryTests(unittest.TestCase):
    def setUp(self) -> None:
        self.temporary = tempfile.TemporaryDirectory(prefix="orion2-prd-64-")
        self.work = Path(self.temporary.name)
        (self.work / "secrets").mkdir()

    def tearDown(self) -> None:
        self.temporary.cleanup()

    def write_token(self, name: str = "task-read") -> None:
        path = self.work / "secrets" / f"{name}.token"
        path.write_text("header.payload.signature\n")
        path.chmod(0o600)

    def test_token_requires_private_regular_file(self) -> None:
        self.write_token()
        self.assertEqual(retry.token(self.work, "task-read"), "header.payload.signature")
        (self.work / "secrets/task-read.token").chmod(0o644)
        with self.assertRaisesRegex(retry.RetryError, "token-file"):
            retry.token(self.work, "task-read")

    def test_symlink_token_is_rejected(self) -> None:
        self.write_token("other")
        (self.work / "secrets/task-read.token").symlink_to(self.work / "secrets/other.token")
        with self.assertRaisesRegex(retry.RetryError, "token-file"):
            retry.token(self.work, "task-read")

    def test_identifier_validation_rejects_traversal_and_empty_values(self) -> None:
        retry.identifiers("att-valid.1", "task-valid_2")
        for value in ("", "../escape", "bad value", "a" * 129):
            with self.assertRaisesRegex(retry.RetryError, "invalid-identifier"):
                retry.identifiers(value)

    def test_query_uses_run_scoped_postgres_and_bounded_timeout(self) -> None:
        completed = subprocess.CompletedProcess([], 0, "row\n", "")
        with mock.patch.object(retry.subprocess, "run", return_value=completed) as run:
            self.assertEqual(retry.query("prd-64-test", "ors_test", "SELECT 1"), "row")
        arguments = run.call_args.args[0]
        self.assertEqual(arguments[:3], ["docker", "exec", "orion2-prd-64-test-postgres-1"])
        self.assertEqual(run.call_args.kwargs["timeout"], 15)

    def test_database_failure_and_malformed_target_json_are_rejected(self) -> None:
        with mock.patch.object(retry.subprocess, "run", return_value=subprocess.CompletedProcess([], 1, "", "")):
            with self.assertRaisesRegex(retry.RetryError, "database-query"):
                retry.query("prd-64-test", "ors_test", "SELECT 1")
        with mock.patch.object(retry, "query", return_value="not-json"):
            with self.assertRaises(json.JSONDecodeError):
                retry.target_rows("prd-64-test", "ors_test", "att-valid")

    def test_api_target_comparison_drops_only_envelope_fields(self) -> None:
        self.write_token()
        row = {key: key for key in retry.TARGET_FIELDS}
        for name in ("created_at", "updated_at"):
            row[name] = "2026-11-10T06:23:18.123456+00:00"
        document = {
            "namespace": "orion.v1", "version": 1, "next_cursor": None,
            "items": [{"namespace": "orion.v1", "version": 1, **row}],
        }
        with mock.patch.object(retry, "request", return_value=(200, document)):
            self.assertEqual(retry.api_targets(self.work, "127.0.0.1", 8081, "att-valid"), [row])

    def test_target_extra_fields_and_unbounded_page_are_rejected(self) -> None:
        self.write_token()
        row = {key: key for key in retry.TARGET_FIELDS}
        base = {"namespace": "orion.v1", "version": 1, "next_cursor": None}
        for document in (
            {**base, "items": [{"namespace": "orion.v1", "version": 1, **row, "extra": "bad"}]},
            {**base, "next_cursor": "next", "items": []},
        ):
            with mock.patch.object(retry, "request", return_value=(200, document)):
                with self.assertRaises(retry.RetryError):
                    retry.api_targets(self.work, "127.0.0.1", 8081, "att-valid")

    def test_http_request_sends_credentials_without_writing_them_to_files(self) -> None:
        self.write_token()
        # Token rejection only accepts the HTTP status, never a response secret.
        with mock.patch.object(retry, "request", return_value=(401, {})) as request:
            retry.reject_token(self.work, "127.0.0.1", 8081, "task-valid", "task-read")
        self.assertEqual(request.call_args.args[5], "header.payload.signature")
        self.assertEqual(list((self.work / "secrets").iterdir()), [self.work / "secrets/task-read.token"])

    def test_token_success_does_not_count_as_rejection(self) -> None:
        self.write_token()
        with mock.patch.object(retry, "request", return_value=(200, {})):
            with self.assertRaisesRegex(retry.RetryError, "token-not-rejected"):
                retry.reject_token(self.work, "127.0.0.1", 8081, "task-valid", "task-read")

    def test_original_log_record_covers_cursor_chunk_and_manifest(self) -> None:
        attempt = "att-original"
        chunk = {
            "namespace": "orion.v1", "version": 1, "environment_id": "env01",
            "attempt_id": attempt, "sequence": 1, "cursor": "1",
            "data": "orion2 staging protocol output\n",
        }
        manifest = {
            "namespace": "orion.v1", "version": 1, "environment_id": "env01",
            "attempt_id": attempt, "last_sequence": 1,
        }
        objects = {
            f"environment/env01/build/{attempt}/log/1.json": json.dumps(chunk).encode(),
            f"environment/env01/build/{attempt}/log/manifest.json": json.dumps(manifest).encode(),
        }
        cursor = f"1|complete|environment/env01/build/{attempt}/log/manifest.json"
        with (
            mock.patch.object(retry, "query", return_value=cursor),
            mock.patch.object(
                retry, "object_sha256",
                side_effect=lambda _run, _bucket, key: (
                    __import__("hashlib").sha256(objects[key]).hexdigest(), objects[key]
                ),
            ),
        ):
            state = retry.original_state("prd-64-test", "ors_test", "or2-test", attempt)
        document = json.loads(state)
        self.assertEqual(document["cursor"], cursor)
        self.assertEqual(len(document["chunk_sha256"]), 64)
        self.assertEqual(len(document["manifest_sha256"]), 64)

    def test_original_log_rejects_changed_chunk_body(self) -> None:
        chunk = {"attempt_id": "att-original", "sequence": 1, "data": "changed\n"}
        manifest = {
            "namespace": "orion.v1", "version": 1, "environment_id": "env01",
            "attempt_id": "att-original", "last_sequence": 1,
        }
        with (
            mock.patch.object(
                retry, "query",
                return_value="1|complete|environment/env01/build/att-original/log/manifest.json",
            ),
            mock.patch.object(
                retry, "object_sha256",
                side_effect=[("a" * 64, json.dumps(chunk).encode()), ("b" * 64, json.dumps(manifest).encode())],
            ),
        ):
            with self.assertRaisesRegex(retry.RetryError, "log-object-content"):
                retry.original_state("prd-64-test", "ors_test", "or2-test", "att-original")

    def test_target_timestamp_formats_are_normalized_and_invalid_values_fail(self) -> None:
        rows = [{"created_at": "2026-11-10 06:23:18.123456+00", "updated_at": "2026-11-10T06:23:18.123456+00:00"}]
        retry.normalize_timestamps(rows)
        self.assertEqual(rows[0]["created_at"], rows[0]["updated_at"])
        with self.assertRaisesRegex(retry.RetryError, "target-timestamp"):
            retry.normalize_timestamps([{"created_at": "invalid", "updated_at": "invalid"}])


if __name__ == "__main__":
    unittest.main(verbosity=2)
