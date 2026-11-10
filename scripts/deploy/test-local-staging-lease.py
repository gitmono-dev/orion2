#!/usr/bin/env python3
"""Offline fixtures for the local staging lease-recovery verifier."""

from __future__ import annotations

import importlib.util
from pathlib import Path
import tempfile
import unittest
from unittest import mock


SPEC = importlib.util.spec_from_file_location(
    "local_staging_lease", Path(__file__).resolve().parent / "local-staging-lease.py"
)
assert SPEC is not None and SPEC.loader is not None
lease = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(lease)


class LocalStagingLeaseTests(unittest.TestCase):
    def setUp(self) -> None:
        self.temporary = tempfile.TemporaryDirectory(prefix="orion2-prd-67-")
        self.work = Path(self.temporary.name)
        (self.work / "secrets").mkdir()

    def tearDown(self) -> None:
        self.temporary.cleanup()

    def test_lock_key_matches_recovery_fnv_vector(self) -> None:
        self.assertEqual(lease.lock_key("prd-16-fixture"), 3828498550152867196)
        self.assertNotEqual(lease.lock_key("a"), lease.lock_key("b"))

    def test_database_query_is_run_scoped_and_bounded(self) -> None:
        with mock.patch.object(lease.subprocess, "run") as run:
            run.return_value = lease.subprocess.CompletedProcess([], 0, "1\n", "")
            self.assertEqual(
                lease.postgres(
                    "prd-67-fixture", "ors_lease_recovery_prd_67_fixture", "SELECT 1"
                ),
                "1",
            )
        command = run.call_args.args[0]
        self.assertIn("orion2-prd-67-fixture-postgres-1", command)
        self.assertEqual(run.call_args.kwargs["timeout"], 10)

    def test_invalid_ids_and_database_names_are_rejected(self) -> None:
        for value in ("", "../escape", "not valid"):
            with self.assertRaisesRegex(lease.LeaseError, "invalid-id"):
                lease.validate_id(value)
        with self.assertRaisesRegex(lease.LeaseError, "invalid-database"):
            lease.postgres("prd-67-fixture", "postgres", "SELECT 1")

    def test_failed_database_and_stop_status_are_rejected(self) -> None:
        with mock.patch.object(
            lease.subprocess, "run",
            return_value=lease.subprocess.CompletedProcess([], 1, "", ""),
        ):
            with self.assertRaisesRegex(lease.LeaseError, "database-query"):
                lease.postgres("prd-67-fixture", "ors_lease_recovery_prd_67_fixture", "SELECT 1")
        process = mock.MagicMock()
        process.wait.return_value = 1
        with self.assertRaisesRegex(lease.LeaseError, "server-stop-nonzero"):
            lease.wait_exit(process)
        secret = self.work / "secrets/database-url"
        secret.write_text("postgresql://fixture", encoding="utf-8")
        secret.chmod(0o644)
        args = mock.MagicMock()
        args.work = self.work
        with self.assertRaisesRegex(lease.LeaseError, "database-url-permissions"):
            lease.restart_server(args)

    def test_restart_uses_secret_files_and_preserves_real_s3_endpoint(self) -> None:
        secret = self.work / "secrets/database-url"
        secret.write_text("postgresql://fixture", encoding="utf-8")
        secret.chmod(0o600)
        process = mock.MagicMock()
        process.pid = 4321
        args = mock.MagicMock()
        args.work = self.work
        args.s3_endpoint = "http://127.0.0.1:19000"
        args.bucket = "fixture-bucket"
        args.run_id = "prd-67-fixture"
        args.server_bin = Path("/fixture/orion-server")
        with (
            mock.patch.dict(lease.os.environ, {"ORION_DATABASE_URL": "ambient"}, clear=True),
            mock.patch.object(lease.subprocess, "Popen", return_value=process) as popen,
        ):
            result = lease.restart_server(args)
        self.assertIs(result, process)
        environment = popen.call_args.kwargs["env"]
        self.assertNotIn("ORION_DATABASE_URL", environment)
        self.assertEqual(environment["ORION_S3_ENDPOINT"], "http://127.0.0.1:19000")
        self.assertEqual(environment["ORION_LOCK_KEY"], "staging-worker-prd-67-fixture")

    def test_incomplete_state_rejects_completion_and_partial_output(self) -> None:
        args = mock.MagicMock()
        args.run_id = "prd-67-fixture"
        args.database = "ors_lease_recovery_prd_67_fixture"
        for state in ("succeeded|completed|1|1", "running|incomplete|1|0"):
            with mock.patch.object(lease, "postgres", return_value=state):
                with self.assertRaisesRegex(lease.LeaseError, "partial-completion"):
                    lease.incomplete_state(args, "attempt-fixture", "running")
        for status in ("leased", "running", "pending", "failed"):
            with mock.patch.object(
                lease, "postgres", return_value=f"{status}|incomplete|0|0"
            ):
                lease.incomplete_state(args, "attempt-fixture", status)
        with self.assertRaisesRegex(lease.LeaseError, "invalid-incomplete-status"):
            lease.incomplete_state(args, "attempt-fixture", "succeeded")

    def test_stale_verifier_rejects_lease_or_object_changes(self) -> None:
        args = mock.MagicMock()
        args.run_id = "prd-67-fixture"
        args.database = "ors_lease_recovery_prd_67_fixture"
        args.bucket = "fixture-bucket"
        args.active_attempt = "active-attempt"
        args.active_lease = "active-lease"
        args.expired_attempt = "expired-attempt"
        args.expired_lease = "expired-lease"
        with mock.patch.object(lease, "postgres", return_value="3|claimed|expired"):
            with self.assertRaisesRegex(lease.LeaseError, "stale-lease-state"):
                lease.verify_stale(args)
        with (
            mock.patch.object(lease, "postgres", return_value="2|acked|expired"),
            mock.patch.object(lease, "incomplete_state"),
            mock.patch.object(
                lease.subprocess, "run",
                return_value=lease.subprocess.CompletedProcess([], 0, "object", ""),
            ),
        ):
            with self.assertRaisesRegex(lease.LeaseError, "partial-chunk"):
                lease.verify_stale(args)


if __name__ == "__main__":
    unittest.main(verbosity=2)
