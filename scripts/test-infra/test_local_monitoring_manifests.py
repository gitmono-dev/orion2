#!/usr/bin/env python3
"""Offline fixtures for exact local monitoring-manifest membership and integrity."""

from __future__ import annotations

import hashlib
import json
import os
from pathlib import Path
import stat
import sys
import tempfile
import unittest
from unittest import mock


sys.dont_write_bytecode = True
SCRIPT_DIR = Path(__file__).resolve().parent
REPO_ROOT = SCRIPT_DIR.parents[1]
sys.path.insert(0, str(SCRIPT_DIR))

from local_monitoring_manifests import (
    MONITORING_MEMBERS,
    EXCLUDED_MEMBERS,
    SCHEMA,
    MonitoringManifestError,
    create_monitoring_manifest,
    verify_monitoring_manifest,
)


class LocalMonitoringManifestTests(unittest.TestCase):
    def setUp(self) -> None:
        self.source_temp = tempfile.TemporaryDirectory(prefix="orion2-prd-38-source-")
        self.source_root = Path(self.source_temp.name).resolve()
        self.output_temp = tempfile.TemporaryDirectory(prefix="orion2-prd-38-output-")
        self.output_root = Path(self.output_temp.name).resolve()
        self.run_id = "prd-38-fixture-a"

        for relative in MONITORING_MEMBERS:
            source = REPO_ROOT / relative
            destination = self.source_root / relative
            destination.parent.mkdir(parents=True, exist_ok=True)
            destination.write_bytes(source.read_bytes())
            destination.chmod(0o644)

        self.manifest_path = create_monitoring_manifest(
            self.source_root, self.run_id, self.output_root
        )

    def tearDown(self) -> None:
        self.output_temp.cleanup()
        self.source_temp.cleanup()

    def read_envelope(self) -> dict[str, object]:
        return json.loads(self.manifest_path.read_text(encoding="utf-8"))

    def write_envelope(self, envelope: dict[str, object]) -> None:
        content = (json.dumps(envelope, sort_keys=True, separators=(",", ":")) + "\n").encode()
        self.manifest_path.write_bytes(content)
        self.manifest_path.chmod(0o600)

    @staticmethod
    def seal(body: dict[str, object]) -> dict[str, object]:
        encoded = (json.dumps(body, ensure_ascii=False, sort_keys=True, separators=(",", ":")) + "\n").encode()
        return {"manifest": body, "manifest_sha256": hashlib.sha256(encoded).hexdigest()}

    def test_real_monitoring_assets_form_exact_sorted_component_manifest(self) -> None:
        envelope = self.read_envelope()
        body = envelope["manifest"]
        members = body["members"]

        self.assertEqual(body["schema"], SCHEMA)
        self.assertEqual(body["component"], "monitoring")
        self.assertEqual(body["run_id"], self.run_id)
        self.assertEqual([member["path"] for member in members], list(MONITORING_MEMBERS))
        self.assertTrue(set(MONITORING_MEMBERS).isdisjoint(EXCLUDED_MEMBERS))

    def test_checkout_sources_create_only_a_run_scoped_temporary_record(self) -> None:
        with tempfile.TemporaryDirectory(prefix="orion2-prd-38-real-") as temporary:
            output = Path(temporary).resolve()
            path = create_monitoring_manifest(REPO_ROOT, "prd-38-real-checkout", output)

            self.assertTrue(path.is_relative_to(output))
            self.assertEqual(path.parent.name, "prd-38-real-checkout")
            self.assertEqual(stat.S_IMODE(path.stat().st_mode), 0o600)
            verify_monitoring_manifest(REPO_ROOT, "prd-38-real-checkout", path)

    def test_each_member_records_exact_size_and_sha256(self) -> None:
        body = self.read_envelope()["manifest"]

        for member in body["members"]:
            source = self.source_root / member["path"]
            content = source.read_bytes()
            self.assertEqual(member["size"], len(content))
            self.assertEqual(member["sha256"], hashlib.sha256(content).hexdigest())

    def test_manifest_digest_and_source_readback_are_valid(self) -> None:
        envelope = self.read_envelope()
        body = envelope["manifest"]
        body_bytes = (json.dumps(body, ensure_ascii=False, sort_keys=True, separators=(",", ":")) + "\n").encode()

        self.assertEqual(envelope["manifest_sha256"], hashlib.sha256(body_bytes).hexdigest())
        self.assertEqual(
            verify_monitoring_manifest(self.source_root, self.run_id, self.manifest_path),
            envelope["manifest_sha256"],
        )

    def test_manifest_bytes_are_canonical_private_and_have_no_partial_file(self) -> None:
        self.assertEqual(stat.S_IMODE(self.manifest_path.stat().st_mode), 0o600)
        self.assertFalse(list(self.manifest_path.parent.glob(".monitoring.manifest.*.tmp")))
        self.assertEqual(
            self.manifest_path.read_bytes(),
            (json.dumps(self.read_envelope(), ensure_ascii=False, sort_keys=True, separators=(",", ":")) + "\n").encode(),
        )

    def test_repeated_publish_is_idempotent_and_does_not_replace_manifest(self) -> None:
        before = self.manifest_path.read_bytes()
        inode = self.manifest_path.stat().st_ino

        repeated = create_monitoring_manifest(self.source_root, self.run_id, self.output_root)

        self.assertEqual(repeated, self.manifest_path)
        self.assertEqual(repeated.read_bytes(), before)
        self.assertEqual(repeated.stat().st_ino, inode)

    def test_run_ids_have_distinct_private_output_paths(self) -> None:
        other = create_monitoring_manifest(self.source_root, "prd-38-fixture-b", self.output_root)

        self.assertNotEqual(other, self.manifest_path)
        self.assertEqual(other.parent.name, "prd-38-fixture-b")
        self.assertEqual(self.manifest_path.parent.name, self.run_id)
        self.assertEqual(stat.S_IMODE(other.parent.stat().st_mode), 0o700)
        self.assertEqual(stat.S_IMODE(self.manifest_path.parent.stat().st_mode), 0o700)

    def test_invalid_run_ids_are_rejected(self) -> None:
        for run_id in ("../escape", "Uppercase", "", "a" * 49):
            with self.subTest(run_id=run_id), self.assertRaisesRegex(MonitoringManifestError, "invalid-run-id"):
                create_monitoring_manifest(self.source_root, run_id, self.output_root)

    def test_temporary_output_root_inside_source_is_rejected(self) -> None:
        output = self.source_root / "temporary-output"
        output.mkdir()

        with self.assertRaisesRegex(MonitoringManifestError, "invalid-temporary-root"):
            create_monitoring_manifest(self.source_root, "prd-38-invalid", output)

    def test_system_temp_root_is_not_used_as_shared_output_directory(self) -> None:
        with self.assertRaisesRegex(MonitoringManifestError, "invalid-temporary-root"):
            create_monitoring_manifest(
                self.source_root,
                "prd-38-invalid",
                Path(tempfile.gettempdir()).resolve(strict=True),
            )

    def test_symlinked_source_root_is_rejected(self) -> None:
        alias = self.output_root / "source-alias"
        alias.symlink_to(self.source_root, target_is_directory=True)

        with self.assertRaisesRegex(MonitoringManifestError, "invalid-source-root"):
            create_monitoring_manifest(alias, "prd-38-invalid", self.output_root)

    def test_missing_monitoring_source_is_rejected_without_publishing_partial_manifest(self) -> None:
        (self.source_root / MONITORING_MEMBERS[0]).unlink()
        output = self.output_root / "prd-38-missing"

        with self.assertRaisesRegex(MonitoringManifestError, "missing-monitoring-member"):
            create_monitoring_manifest(self.source_root, "prd-38-missing", self.output_root)

        self.assertFalse((output / "monitoring.manifest.json").exists())
        self.assertFalse(list(output.glob(".monitoring.manifest.*.tmp")))

    def test_symlinked_monitoring_source_is_rejected(self) -> None:
        source = self.source_root / MONITORING_MEMBERS[0]
        outside = self.output_root / "outside.yaml"
        outside.write_bytes(source.read_bytes())
        source.unlink()
        source.symlink_to(outside)

        with self.assertRaisesRegex(MonitoringManifestError, "symlink-monitoring-member"):
            create_monitoring_manifest(self.source_root, "prd-38-symlink", self.output_root)

    def test_changed_source_is_rejected_during_readback(self) -> None:
        source = self.source_root / MONITORING_MEMBERS[0]
        source.write_bytes(source.read_bytes() + b"changed\n")

        with self.assertRaisesRegex(MonitoringManifestError, "monitoring-member-integrity-mismatch"):
            verify_monitoring_manifest(self.source_root, self.run_id, self.manifest_path)

    def test_missing_member_in_manifest_is_rejected(self) -> None:
        envelope = self.read_envelope()
        body = envelope["manifest"]
        body["members"].pop()
        self.write_envelope(self.seal(body))

        with self.assertRaisesRegex(MonitoringManifestError, "monitoring-member-set-mismatch"):
            verify_monitoring_manifest(self.source_root, self.run_id, self.manifest_path)

    def test_duplicate_member_in_manifest_is_rejected(self) -> None:
        envelope = self.read_envelope()
        body = envelope["manifest"]
        body["members"][1] = dict(body["members"][0])
        self.write_envelope(self.seal(body))

        with self.assertRaisesRegex(MonitoringManifestError, "monitoring-member-integrity-mismatch"):
            verify_monitoring_manifest(self.source_root, self.run_id, self.manifest_path)

    def test_extra_member_in_manifest_is_rejected(self) -> None:
        envelope = self.read_envelope()
        body = envelope["manifest"]
        body["members"].append(
            {"path": "deploy/compose.yaml", "sha256": "0" * 64, "size": 1}
        )
        self.write_envelope(self.seal(body))

        with self.assertRaisesRegex(MonitoringManifestError, "monitoring-member-set-mismatch"):
            verify_monitoring_manifest(self.source_root, self.run_id, self.manifest_path)

    def test_path_traversal_member_is_rejected(self) -> None:
        envelope = self.read_envelope()
        body = envelope["manifest"]
        body["members"][0]["path"] = "../../outside.yaml"
        self.write_envelope(self.seal(body))

        with self.assertRaisesRegex(MonitoringManifestError, "monitoring-member-integrity-mismatch"):
            verify_monitoring_manifest(self.source_root, self.run_id, self.manifest_path)

    def test_wrong_component_is_rejected(self) -> None:
        envelope = self.read_envelope()
        body = envelope["manifest"]
        body["component"] = "backup"
        self.write_envelope(self.seal(body))

        with self.assertRaisesRegex(MonitoringManifestError, "manifest-identity-mismatch"):
            verify_monitoring_manifest(self.source_root, self.run_id, self.manifest_path)

    def test_wrong_manifest_digest_is_rejected(self) -> None:
        envelope = self.read_envelope()
        envelope["manifest_sha256"] = "0" * 64
        self.write_envelope(envelope)

        with self.assertRaisesRegex(MonitoringManifestError, "manifest-digest-mismatch"):
            verify_monitoring_manifest(self.source_root, self.run_id, self.manifest_path)

    def test_duplicate_json_keys_are_rejected(self) -> None:
        body = self.read_envelope()["manifest"]
        encoded_body = json.dumps(body, ensure_ascii=False, sort_keys=True, separators=(",", ":"))
        digest = hashlib.sha256((encoded_body + "\n").encode()).hexdigest()
        duplicate = f'{{"manifest":{encoded_body},"manifest":{encoded_body},"manifest_sha256":"{digest}"}}\n'
        self.manifest_path.write_text(duplicate, encoding="utf-8")
        self.manifest_path.chmod(0o600)

        with self.assertRaisesRegex(MonitoringManifestError, "duplicate-manifest-key"):
            verify_monitoring_manifest(self.source_root, self.run_id, self.manifest_path)

    def test_noncanonical_json_is_rejected(self) -> None:
        envelope = self.read_envelope()
        self.manifest_path.write_text(json.dumps(envelope, indent=2), encoding="utf-8")
        self.manifest_path.chmod(0o600)

        with self.assertRaisesRegex(MonitoringManifestError, "noncanonical-manifest-encoding"):
            verify_monitoring_manifest(self.source_root, self.run_id, self.manifest_path)

    def test_wrong_run_id_directory_is_rejected(self) -> None:
        with self.assertRaisesRegex(MonitoringManifestError, "run-id-manifest-scope-mismatch"):
            verify_monitoring_manifest(self.source_root, "prd-38-fixture-b", self.manifest_path)

    def test_symlinked_manifest_is_rejected(self) -> None:
        target = self.output_root / "other.manifest"
        target.write_bytes(self.manifest_path.read_bytes())
        target.chmod(0o600)
        self.manifest_path.unlink()
        self.manifest_path.symlink_to(target)

        with self.assertRaisesRegex(MonitoringManifestError, "invalid-manifest-file"):
            verify_monitoring_manifest(self.source_root, self.run_id, self.manifest_path)

    def test_public_manifest_permissions_are_rejected(self) -> None:
        self.manifest_path.chmod(0o644)

        with self.assertRaisesRegex(MonitoringManifestError, "invalid-manifest-file"):
            verify_monitoring_manifest(self.source_root, self.run_id, self.manifest_path)

    def test_failed_atomic_publish_leaves_no_partial_record(self) -> None:
        with tempfile.TemporaryDirectory(prefix="orion2-prd-38-failure-") as temporary:
            output_root = Path(temporary).resolve()
            with mock.patch("local_monitoring_manifests.os.link", side_effect=OSError("injected")):
                with self.assertRaisesRegex(MonitoringManifestError, "manifest-publish-failed"):
                    create_monitoring_manifest(self.source_root, "prd-38-failure", output_root)

            run_dir = output_root / "prd-38-failure"
            self.assertFalse((run_dir / "monitoring.manifest.json").exists())
            self.assertFalse(list(run_dir.glob(".monitoring.manifest.*.tmp")))


if __name__ == "__main__":
    unittest.main(verbosity=2)
