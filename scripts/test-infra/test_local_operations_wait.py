from __future__ import annotations

import unittest

from local_operations_run_selection import SelectionError
from local_operations_wait import wait_for_operation_id


SOURCE = "mega2-main"
HEAD = "a" * 40
OTHER_SOURCE = "mega2-release"
OTHER_HEAD = "b" * 40


def record(
    operation_id: object,
    state: str = "queued",
    *,
    source: str = SOURCE,
    head: str = HEAD,
    origin: str = "local-build",
) -> dict[str, object]:
    return {
        "operation_id": operation_id,
        "origin": origin,
        "display_title": (
            f"orion2-local-operation mode=component source={source} head={head}"
        ),
        "state": state,
    }


class LocalOperationsWaitTests(unittest.TestCase):
    def assert_reason(
        self, reason: str, snapshots: list[list[dict[str, object]]], target: str = "queued"
    ) -> None:
        with self.assertRaises(SelectionError) as raised:
            wait_for_operation_id(snapshots, target, "component", SOURCE, HEAD)
        self.assertEqual(raised.exception.reason, reason)

    def test_queued_wait_returns_only_after_queued_is_observed(self) -> None:
        snapshots = [[record(42, "running")], [record(42, "queued")]]
        self.assertEqual(
            wait_for_operation_id(snapshots, "queued", "component", SOURCE, HEAD), 42
        )

    def test_running_wait_returns_only_after_running_is_observed(self) -> None:
        snapshots = [[record(42, "queued")], [record(42, "running")]]
        self.assertEqual(
            wait_for_operation_id(snapshots, "running", "component", SOURCE, HEAD), 42
        )

    def test_queued_target_rejects_running_and_completed(self) -> None:
        self.assert_reason("timeout", [[record(42, "running")]])
        self.assert_reason("timeout", [[record(42, "completed")]])

    def test_running_target_rejects_queued_and_completed(self) -> None:
        self.assert_reason("timeout", [[record(42, "queued")]], target="running")
        self.assert_reason("timeout", [[record(42, "completed")]], target="running")

    def test_multiple_exact_records_fail_even_when_ids_repeat(self) -> None:
        self.assert_reason("multiple", [[record(42), record(42)]])

    def test_source_and_head_mismatch_do_not_satisfy_wait(self) -> None:
        snapshots = [[
            record(42, source=OTHER_SOURCE),
            record(43, head=OTHER_HEAD),
        ]]
        self.assert_reason("timeout", snapshots)

    def test_nonlocal_origin_does_not_satisfy_wait(self) -> None:
        self.assert_reason(
            "timeout", [[record(42, origin="external-workflow")]]
        )

    def test_matching_records_with_invalid_ids_fail_closed(self) -> None:
        for operation_id in (True, False, 0, -1, "42", 9_223_372_036_854_775_808):
            with self.subTest(operation_id=operation_id):
                self.assert_reason("operation-id", [[record(operation_id)]])

    def test_bounded_snapshots_fail_without_waiting_for_a_later_match(self) -> None:
        snapshots = [[record(i + 1, "running")] for i in range(24)]
        snapshots.append([record(999, "queued")])
        self.assert_reason("timeout", snapshots)

    def test_empty_snapshots_fail_closed(self) -> None:
        self.assert_reason("empty", [])
        self.assert_reason("empty", [[], []], target="running")

    def test_invalid_state_and_malformed_record_fail_closed(self) -> None:
        self.assert_reason("state", [[record(42, "in_progress")]])
        malformed = record(42)
        del malformed["display_title"]
        self.assert_reason("record", [[malformed]])

    def test_completed_is_not_a_wait_target(self) -> None:
        with self.assertRaises(SelectionError) as raised:
            wait_for_operation_id(
                [[record(42, "completed")]],
                "completed",
                "component",
                SOURCE,
                HEAD,
            )
        self.assertEqual(raised.exception.reason, "state")


if __name__ == "__main__":
    unittest.main()
