from __future__ import annotations

import unittest

from local_operations_run_selection import (
    MAX_OPERATION_ID,
    SelectionError,
    select_operation_id,
)


SOURCE = "mega2-main"
HEAD = "a" * 40
OTHER_SOURCE = "mega2-release"
OTHER_HEAD = "b" * 40


def record(
    operation_id: object,
    *,
    mode: str = "component",
    source: str = SOURCE,
    head: str = HEAD,
    origin: str = "local-build",
) -> dict[str, object]:
    return {
        "operation_id": operation_id,
        "origin": origin,
        "display_title": (
            f"orion2-local-operation mode={mode} source={source} head={head}"
        ),
    }


def rejects(reason: str, snapshots: list[list[dict[str, object]]], **query: str) -> None:
    with unittest.TestCase().assertRaises(SelectionError) as raised:
        select_operation_id(snapshots, **query)
    unittest.TestCase().assertEqual(raised.exception.reason, reason)


class LocalOperationsRunSelectionTests(unittest.TestCase):
    def test_exact_component_record_is_selected(self) -> None:
        snapshots = [[], [record(42)]]
        self.assertEqual(select_operation_id(snapshots, "component", SOURCE, HEAD), 42)

    def test_exact_final_record_is_selected(self) -> None:
        snapshots = [[record(84, mode="final")]]
        self.assertEqual(select_operation_id(snapshots, "final", SOURCE, HEAD), 84)

    def test_empty_snapshots_fail_closed(self) -> None:
        rejects("empty", [], mode="component", source=SOURCE, head=HEAD)
        rejects("empty", [[], []], mode="component", source=SOURCE, head=HEAD)

    def test_multiple_exact_records_fail_even_when_ids_repeat(self) -> None:
        rejects(
            "multiple",
            [[record(42), record(42)]],
            mode="component",
            source=SOURCE,
            head=HEAD,
        )

    def test_mode_mismatch_is_not_selected(self) -> None:
        rejects(
            "timeout",
            [[record(42, mode="final")]],
            mode="component",
            source=SOURCE,
            head=HEAD,
        )

    def test_source_and_head_mismatch_are_not_selected(self) -> None:
        rejects(
            "timeout",
            [[record(42, source=OTHER_SOURCE), record(43, head=OTHER_HEAD)]],
            mode="component",
            source=SOURCE,
            head=HEAD,
        )

    def test_nonlocal_origin_is_not_selected(self) -> None:
        rejects(
            "timeout",
            [[record(42, origin="external-workflow")]],
            mode="component",
            source=SOURCE,
            head=HEAD,
        )

    def test_bounded_snapshot_exhaustion_fails_without_sleeping(self) -> None:
        snapshots = [[record(i + 1, source=OTHER_SOURCE)] for i in range(24)]
        snapshots.append([record(999, mode="component")])
        rejects("timeout", snapshots, mode="component", source=SOURCE, head=HEAD)

    def test_matching_records_with_invalid_ids_fail_closed(self) -> None:
        for operation_id in (True, False, 0, -1, "42", MAX_OPERATION_ID + 1):
            with self.subTest(operation_id=operation_id):
                rejects(
                    "operation-id",
                    [[record(operation_id)]],
                    mode="component",
                    source=SOURCE,
                    head=HEAD,
                )

    def test_unrelated_malformed_title_fails_closed(self) -> None:
        malformed = record(42)
        malformed["display_title"] = "orion2-local-operation mode=component"
        rejects(
            "title",
            [[malformed]],
            mode="component",
            source=SOURCE,
            head=HEAD,
        )

    def test_malformed_record_fails_closed(self) -> None:
        rejects(
            "record",
            [[{"operation_id": 42, "origin": "local-build"}]],
            mode="component",
            source=SOURCE,
            head=HEAD,
        )

    def test_invalid_queries_fail_closed(self) -> None:
        for mode, source, head in (
            ("other", SOURCE, HEAD),
            ([], SOURCE, HEAD),
            ("component", "bad source\n", HEAD),
            ("component", [], HEAD),
            ("component", SOURCE, HEAD.upper()),
        ):
            with self.subTest(mode=mode, source=source, head=head):
                with self.assertRaises(SelectionError) as raised:
                    select_operation_id([], mode, source, head)
                self.assertEqual(raised.exception.reason, "query")


if __name__ == "__main__":
    unittest.main()
