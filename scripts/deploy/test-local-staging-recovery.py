#!/usr/bin/env python3
"""Offline fixtures for bounded local staging dependency-failure recovery."""

from __future__ import annotations

import importlib.util
import json
from pathlib import Path
import socket
import tempfile
import threading
import unittest
from unittest import mock


SPEC = importlib.util.spec_from_file_location(
    "local_staging_recovery", Path(__file__).resolve().parent / "local-staging-recovery.py"
)
assert SPEC is not None and SPEC.loader is not None
recovery = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(recovery)


class LocalStagingRecoveryTests(unittest.TestCase):
    def setUp(self) -> None:
        self.temporary = tempfile.TemporaryDirectory(prefix="orion2-prd-16-")
        self.work = Path(self.temporary.name)
        (self.work / "secrets").mkdir()

    def tearDown(self) -> None:
        self.temporary.cleanup()

    def write_database_url(self, value: str = "") -> Path:
        path = self.work / "secrets/database-url"
        path.write_text(
            value or "postgresql://orion2_staging_dependency_failure:"
            + "a" * 48
            + "@127.0.0.1:15432/ors_dependency_failure_prd_16_fixture\n",
            encoding="utf-8",
        )
        path.chmod(0o600)
        return path

    def test_ready_contract_and_database_url_validation(self) -> None:
        path = self.write_database_url()
        value = recovery.validated_database_url(path, "ors_dependency_failure_prd_16_fixture", 15432)
        self.assertTrue(value.startswith("postgresql://"))
        self.assertEqual(recovery.READY["status"], "ready")
        self.assertEqual(recovery.UNAVAILABLE["status"], "unavailable")
        path.chmod(0o644)
        with self.assertRaisesRegex(recovery.RecoveryError, "database-url-file"):
            recovery.validated_database_url(path, "ors_dependency_failure_prd_16_fixture", 15432)

    def test_wrong_database_or_remote_database_url_is_rejected(self) -> None:
        for value in (
            "postgresql://orion2_staging_dependency_failure:" + "a" * 48 + "@127.0.0.1:15432/other",
            "postgresql://orion2_staging_dependency_failure:" + "a" * 48 + "@example.invalid:15432/ors_dependency_failure_prd_16_fixture",
        ):
            path = self.write_database_url(value)
            with self.assertRaisesRegex(recovery.RecoveryError, "database-url"):
                recovery.validated_database_url(path, "ors_dependency_failure_prd_16_fixture", 15432)

    def test_readiness_rejects_malformed_and_closed_responses(self) -> None:
        with mock.patch.object(socket, "create_connection", side_effect=OSError("closed")):
            with self.assertRaisesRegex(recovery.RecoveryError, "readiness-connection"):
                recovery.readiness()
        response = mock.MagicMock()
        response.__enter__.return_value = response
        response.recv.side_effect = [b"HTTP/1.1 503 Service Unavailable\r\n\r\nnot-json", b""]
        with mock.patch.object(socket, "create_connection", return_value=response):
            with self.assertRaisesRegex(recovery.RecoveryError, "readiness-response"):
                recovery.readiness()

    def test_readiness_parses_exact_ready_and_unavailable_contracts(self) -> None:
        for document, status in ((recovery.READY, 200), (recovery.UNAVAILABLE, 503)):
            response = mock.MagicMock()
            response.__enter__.return_value = response
            body = json.dumps(document).encode()
            response.recv.side_effect = [
                f"HTTP/1.1 {status} Test\r\nContent-Length: {len(body)}\r\n\r\n".encode() + body,
                b"",
            ]
            with mock.patch.object(socket, "create_connection", return_value=response):
                self.assertEqual(recovery.readiness(), (status, document))

    def test_advisory_lock_key_matches_known_fnv_vector(self) -> None:
        self.assertEqual(recovery.advisory_lock_key("prd-16-fixture"), 3828498550152867196)
        self.assertNotEqual(recovery.advisory_lock_key("a"), recovery.advisory_lock_key("b"))

    def test_fault_proxy_forwards_and_recovers_after_stall(self) -> None:
        upstream = socket.socket()
        upstream.bind(("127.0.0.1", 0))
        upstream.listen(1)
        upstream.settimeout(3)
        received: list[bytes] = []

        def serve() -> None:
            connection, _ = upstream.accept()
            with connection:
                connection.settimeout(0.2)
                while not received:
                    try:
                        data = connection.recv(1024)
                    except TimeoutError:
                        continue
                    if not data:
                        break
                    received.append(data)
                    connection.sendall(data)
                    break

        thread = threading.Thread(target=serve)
        thread.start()
        proxy = recovery.FaultProxy(upstream.getsockname()[1])
        try:
            with socket.create_connection(("127.0.0.1", proxy.port), timeout=2) as client:
                client.settimeout(0.1)
                client.sendall(b"bounded")
                proxy.stall.set()
                with self.assertRaises(TimeoutError):
                    client.recv(7)
                proxy.stall.clear()
                client.settimeout(3)
                self.assertEqual(client.recv(7), b"bounded")
            thread.join(timeout=3)
            self.assertEqual(received, [b"bounded"])
        finally:
            proxy.close()
            upstream.close()
            thread.join(timeout=3)

    def test_replacement_uses_the_injected_object_store_proxy(self) -> None:
        process = mock.MagicMock()
        process.pid = 4321
        secret = self.work / "secrets/database-url"
        secret.write_text("postgresql://fixture", encoding="utf-8")
        environment = {
            "ORION_STAGING_RECOVERY_REEXEC": "1",
            "ORION_STAGING_RECOVERY_S3_PORT": "19000",
            "ORION_STAGING_RECOVERY_JWT_ISSUER": "issuer",
            "ORION_STAGING_RECOVERY_JWT_AUDIENCE": "audience",
            "ORION_STAGING_RECOVERY_JWT_KEY_ID": "key",
            "ORION_STAGING_RECOVERY_BUCKET": "bucket",
            "ORION_STAGING_RECOVERY_LOCK_KEY": "lock",
            "ORION_SERVER_BIN": "/fixture/orion-server",
        }
        with (
            mock.patch.dict(recovery.os.environ, environment, clear=True),
            mock.patch.object(recovery.subprocess, "Popen", return_value=process) as popen,
            mock.patch.object(recovery.os, "kill"),
            mock.patch.object(recovery, "wait_server_exit"),
            mock.patch.object(recovery, "wait_ready"),
            mock.patch.object(recovery.socket, "socket") as listener,
        ):
            listener.return_value.__enter__.return_value.connect_ex.return_value = 1
            recovery.restart_server(self.work, 1234, "postgresql://fixture")
        self.assertEqual(
            popen.call_args.kwargs["env"]["ORION_S3_ENDPOINT"],
            "http://127.0.0.1:19000",
        )
        self.assertNotIn("ORION_DATABASE_URL", popen.call_args.kwargs["env"])

    def test_missing_or_unexpected_log_objects_are_rejected(self) -> None:
        with mock.patch.object(recovery, "postgres", return_value="pending|true|0|0"):
            for result, reason in (
                (recovery.subprocess.CompletedProcess([], 0, "", ""), "forged-log-object"),
                (recovery.subprocess.CompletedProcess([], 1, "", "denied"), "log-object-check"),
            ):
                with mock.patch.object(recovery.subprocess, "run", return_value=result):
                    with self.assertRaisesRegex(recovery.RecoveryError, reason):
                        recovery.unchanged_state(
                            "prd-16-fixture", "ors_dependency_failure_prd_16_fixture",
                            "or2-dependency-failure-prd-16-fixture", "att-fixture",
                        )
            missing = recovery.subprocess.CompletedProcess([], 1, "", "Object does not exist")
            with mock.patch.object(recovery.subprocess, "run", return_value=missing):
                self.assertEqual(
                    recovery.unchanged_state(
                        "prd-16-fixture", "ors_dependency_failure_prd_16_fixture",
                        "or2-dependency-failure-prd-16-fixture", "att-fixture",
                    ),
                    "pending|true|0|0",
                )

    def test_successful_or_forged_completion_state_is_rejected(self) -> None:
        for state in ("succeeded|false|1|1", "pending|true|1|0"):
            with mock.patch.object(recovery, "postgres", return_value=state):
                with self.assertRaisesRegex(recovery.RecoveryError, "forged-completion"):
                    recovery.unchanged_state(
                        "prd-16-fixture", "ors_dependency_failure_prd_16_fixture",
                        "or2-dependency-failure-prd-16-fixture", "att-fixture",
                    )


if __name__ == "__main__":
    unittest.main(verbosity=2)
