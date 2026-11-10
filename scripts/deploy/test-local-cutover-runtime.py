#!/usr/bin/env python3
"""Local fake-host checks for rehearsal and rollback."""

from __future__ import annotations

from pathlib import Path
import sys
import tempfile
import unittest


sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parent))
from local_cutover_contract import CutoverContractError
from local_cutover_runtime import FakeCutover, isolation, rehearse


class LocalCutoverRuntimeTests(unittest.TestCase):
    def test_rehearsal_moves_b_then_restores_a_and_stops_candidate(self) -> None:
        fixture = FakeCutover("prd-98")
        state = fixture.rehearse()
        self.assertEqual(state["caller"], "A")
        self.assertEqual(state["candidate"], "stopped")
        self.assertEqual(state["active_control_planes"], 0)
        self.assertEqual(state["business_data_writes"], 0)
        self.assertEqual(state["namespace"], "preserved")
        self.assertIn("host.proxy-health", state["calls"])
        self.assertIn("host.readiness", state["calls"])

    def test_health_failure_stops_before_readiness(self) -> None:
        fixture = FakeCutover("prd-98-health")
        fixture.failure = "health"
        with self.assertRaisesRegex(CutoverContractError, "health"):
            fixture.rehearse()
        self.assertNotIn("host.readiness", fixture.calls)
        self.assertEqual((fixture.caller, fixture.candidate), ("A", "stopped"))

    def test_readiness_failure_also_rolls_back(self) -> None:
        fixture = FakeCutover("prd-98-ready")
        fixture.failure = "ready"
        with self.assertRaisesRegex(CutoverContractError, "readiness"):
            fixture.rehearse()
        self.assertEqual((fixture.caller, fixture.candidate), ("A", "stopped"))

    def test_rollback_state_is_independently_asserted(self) -> None:
        fixture = FakeCutover("prd-104")
        fixture.caller, fixture.candidate = "B", "active"
        fixture.rollback()
        self.assertEqual(fixture.caller, "A")
        self.assertEqual(fixture.candidate, "stopped")
        self.assertEqual(fixture.namespace, "preserved")
        self.assertEqual(fixture.business_data_writes, 0)

    def test_rehearsal_writes_private_contract_record(self) -> None:
        with tempfile.TemporaryDirectory(prefix="orion2-prd98-") as directory:
            root = Path(directory)
            root.chmod(0o700)
            self.assertTrue(rehearse("prd-98", root).is_file())

    def test_cutover_redeploys_same_candidate_and_checks_signed_reads(self) -> None:
        fixture = FakeCutover("prd-99")
        state = fixture.cutover()
        self.assertEqual(state["caller"], "B")
        self.assertEqual(state["active_control_planes"], 1)
        self.assertIn("host.redeploy-same-candidate", state["calls"])
        self.assertIn("caller.select-private-v1", state["calls"])
        self.assertIn("caller.signed-read:task.read:404", state["calls"])
        self.assertIn("caller.signed-read:wrong-scope:401", state["calls"])

    def test_cutover_failure_stops_candidate_and_restores_original_caller(self) -> None:
        fixture = FakeCutover("prd-105")
        fixture.caller = "B"
        fixture.failure = "health"
        with self.assertRaisesRegex(CutoverContractError, "health"):
            fixture.cutover()
        self.assertEqual(fixture.caller, "A")
        self.assertEqual(fixture.candidate, "stopped")
        self.assertEqual(fixture.state()["active_control_planes"], 0)

    def test_observe_uses_installed_timer_and_exact_accelerated_window(self) -> None:
        fixture = FakeCutover("prd-100")
        fixture.cutover()
        ticks = iter(range(0, 901, 30))
        state = fixture.observe(clock=lambda: next(ticks, 900))
        self.assertEqual(state["samples"], list(range(0, 901, 30)))
        self.assertEqual(state["new_failures"], 0)
        self.assertEqual(state["secret_leaks"], 0)
        self.assertIn("host.timer-installed-backup", state["calls"])
        self.assertIn("host.unfreeze", state["calls"])

    def test_observe_rejects_short_window_and_failed_sample(self) -> None:
        fixture = FakeCutover("prd-100-short")
        fixture.cutover()
        with self.assertRaisesRegex(CutoverContractError, "incomplete"):
            fixture.observe(clock=lambda: 900, samples=[True])
        fixture = FakeCutover("prd-100-failed")
        fixture.cutover()
        samples = [True] * 31
        samples[10] = False
        ticks = iter(range(0, 901, 30))
        with self.assertRaisesRegex(CutoverContractError, "readiness-failed"):
            fixture.observe(clock=lambda: next(ticks, 900), samples=samples)

    def test_all_modes_have_zero_real_access_and_explicit_method_sets(self) -> None:
        with tempfile.TemporaryDirectory(prefix="orion2-prd106-") as directory:
            root = Path(directory)
            root.chmod(0o700)
            results = isolation("prd-106", root)
        self.assertEqual(set(results), {"rehearse", "cutover", "observe"})
        for result in results.values():
            self.assertEqual(result["real_caller_accesses"], 0)
            self.assertEqual(result["real_host_accesses"], 0)
            self.assertTrue(result["calls"])


if __name__ == "__main__":
    unittest.main(verbosity=2)
