#!/usr/bin/env python3
"""Offline fixtures for completed local operations and installed metadata."""

from __future__ import annotations

import unittest

from local_operations_record import select_completed_success
from local_operations_run_selection import SelectionError


SOURCE = "1" * 40
HEAD = "2" * 40
OPERATION_ID = 4_236_000_123


def environment_context(**values: str) -> dict[str, str]:
    return {"mode": "environment", **values}


def operation(
    *,
    operation_id: object = OPERATION_ID,
    origin: str = "local-build",
    state: str = "completed",
    conclusion: object = "success",
    source_sha: str = SOURCE,
    head_sha: str = HEAD,
    title_source: str = SOURCE,
    title_head: str = HEAD,
) -> dict[str, object]:
    return {
        "operation_id": operation_id,
        "origin": origin,
        "display_title": (
            "orion2-local-operation mode=final "
            f"source={title_source} head={title_head}"
        ),
        "state": state,
        "conclusion": conclusion,
        "source_sha": source_sha,
        "head_sha": head_sha,
    }


class LocalOperationsRecordTests(unittest.TestCase):
    def select_environment(
        self,
        snapshots: list[list[dict[str, object]]],
        *,
        source_context: dict[str, str] | None = None,
        release_head_sha: str | None = HEAD,
    ) -> int:
        return select_completed_success(
            snapshots,
            source_context=(
                environment_context(OPERATIONS_SOURCE_SHA=SOURCE)
                if source_context is None
                else source_context
            ),
            release_head_sha=release_head_sha,
        )

    def test_completed_success_returns_original_operation_id(self) -> None:
        self.assertEqual(
            self.select_environment([[operation()]]),
            OPERATION_ID,
        )

    def test_unfinished_states_are_rejected(self) -> None:
        for state in ("queued", "running"):
            with self.subTest(state=state), self.assertRaises(SelectionError) as error:
                self.select_environment([[operation(state=state, conclusion=None)]])
            self.assertEqual(error.exception.reason, "status")

    def test_failure_and_cancelled_conclusions_are_rejected(self) -> None:
        for conclusion in ("failure", "cancelled"):
            with (
                self.subTest(conclusion=conclusion),
                self.assertRaises(SelectionError) as error,
            ):
                self.select_environment([[operation(conclusion=conclusion)]])
            self.assertEqual(error.exception.reason, "conclusion")

    def test_environment_source_must_be_present_and_valid(self) -> None:
        for context in (
            environment_context(),
            environment_context(OPERATIONS_SOURCE_SHA="bad-sha"),
        ):
            with self.subTest(context=context), self.assertRaises(SelectionError) as error:
                self.select_environment([[operation()]], source_context=context)
            self.assertEqual(error.exception.reason, "environment-source")

    def test_environment_mode_requires_explicit_release_head(self) -> None:
        with self.assertRaises(SelectionError) as error:
            self.select_environment([[operation()]], release_head_sha=None)
        self.assertEqual(error.exception.reason, "release-head")

    def test_installed_record_supplies_head_without_release_head_input(self) -> None:
        operation_record = operation()
        record = {"source_sha": SOURCE, "head_sha": HEAD}
        result = select_completed_success(
            [[operation_record]],
            source_context={"mode": "installed-record", "final_source_sha": SOURCE},
            installed_record=record,
        )
        self.assertEqual(result, OPERATION_ID)

    def test_installed_record_source_must_match_final_source(self) -> None:
        with self.assertRaises(SelectionError) as error:
            select_completed_success(
                [[operation()]],
                source_context={"mode": "installed-record", "final_source_sha": SOURCE},
                installed_record={"source_sha": "3" * 40, "head_sha": HEAD},
            )
        self.assertEqual(error.exception.reason, "record-source")

    def test_installed_record_head_must_match_actual_operation_head(self) -> None:
        with self.assertRaises(SelectionError) as error:
            select_completed_success(
                [[operation(head_sha="3" * 40)]],
                source_context={"mode": "installed-record", "final_source_sha": SOURCE},
                installed_record={"source_sha": SOURCE, "head_sha": HEAD},
            )
        self.assertEqual(error.exception.reason, "operation-head")

    def test_operation_source_must_match_resolved_source(self) -> None:
        with self.assertRaises(SelectionError) as error:
            self.select_environment([[operation(source_sha="3" * 40)]])
        self.assertEqual(error.exception.reason, "operation-source")

    def test_multiple_exact_matches_fail_closed_even_with_same_id(self) -> None:
        with self.assertRaises(SelectionError) as error:
            self.select_environment([[operation(), operation()]])
        self.assertEqual(error.exception.reason, "multiple")

    def test_invalid_operation_id_is_rejected(self) -> None:
        with self.assertRaises(SelectionError) as error:
            self.select_environment([[operation(operation_id=True)]])
        self.assertEqual(error.exception.reason, "operation-id")

    def test_nonlocal_origin_does_not_satisfy_selection(self) -> None:
        with self.assertRaises(SelectionError) as error:
            self.select_environment([[operation(origin="remote")]])
        self.assertEqual(error.exception.reason, "timeout")

    def test_malformed_title_is_rejected(self) -> None:
        record = operation()
        record["display_title"] = "not a local operation title"
        with self.assertRaises(SelectionError) as error:
            self.select_environment([[record]])
        self.assertEqual(error.exception.reason, "title")

    def test_snapshot_scan_is_bounded(self) -> None:
        snapshots = [[operation(title_head="3" * 40)] for _ in range(24)]
        snapshots.append([operation()])
        with self.assertRaises(SelectionError) as error:
            self.select_environment(snapshots)
        self.assertEqual(error.exception.reason, "timeout")

    def test_malformed_installed_record_is_rejected(self) -> None:
        with self.assertRaises(SelectionError) as error:
            select_completed_success(
                [[operation()]],
                source_context={"mode": "installed-record", "final_source_sha": SOURCE},
                installed_record={"source_sha": SOURCE},
            )
        self.assertEqual(error.exception.reason, "installed-record")


if __name__ == "__main__":
    unittest.main(verbosity=2)
