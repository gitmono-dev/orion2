#!/usr/bin/env python3
"""Deterministic local fake-caller/host state machine for cutover tests."""

from __future__ import annotations

from pathlib import Path
from typing import Any

from local_cutover_contract import CutoverContractError, default_identity, write_record


class FakeCutover:
    """An in-memory maintenance caller with no production or network adapter."""

    def __init__(self, run_id: str) -> None:
        self.run_id = run_id
        self.identity = default_identity()
        self.caller = "A"
        self.candidate = "stopped"
        self.namespace = "preserved"
        self.business_data_writes = 0
        self.trust = "local-test"
        self.calls: list[str] = []
        self.failure: str | None = None

    def _check_active(self) -> None:
        if (self.caller == "B") != (self.candidate == "active"):
            raise CutoverContractError("multiple-or-missing-active-control-plane")

    def _identity(self) -> None:
        if self.identity != default_identity():
            raise CutoverContractError("candidate-identity-changed")

    def _health(self) -> None:
        self.calls.append("host.proxy-health")
        self._identity()
        if self.failure == "health" or self.candidate != "active":
            raise CutoverContractError("candidate-health-failed")

    def _ready(self) -> None:
        self.calls.append("host.readiness")
        self._identity()
        if self.failure == "ready" or self.candidate != "active":
            raise CutoverContractError("candidate-readiness-failed")

    def _stop(self) -> None:
        self.calls.append("host.stop-candidate")
        if self.failure == "stop":
            raise CutoverContractError("candidate-stop-failed")
        self.candidate = "stopped"

    def _restore(self) -> None:
        self.calls.append("caller.restore-A")
        if self.failure == "restore":
            raise CutoverContractError("caller-restore-failed")
        self.caller = "A"

    def rollback(self) -> None:
        self._stop()
        self._restore()
        if self.caller != "A" or self.candidate != "stopped" or self.namespace != "preserved":
            raise CutoverContractError("rollback-terminal-state")

    def rehearse(self) -> dict[str, Any]:
        self.calls.append("caller.select-B")
        self.caller = "B"
        self.candidate = "active"
        try:
            self._health()
            self._ready()
            self._check_active()
            self.rollback()
        except CutoverContractError:
            self.rollback()
            raise
        self._check_active()
        return self.state()

    def cutover(self) -> dict[str, Any]:
        self.calls.append("host.redeploy-same-candidate")
        self.candidate = "active"
        try:
            self._health()
            self._ready()
            self.calls.append("caller.select-private-v1")
            self.caller = "B"
            self.calls.append("caller.signed-read:task.read:404")
            self.calls.append("caller.signed-read:wrong-scope:401")
            self._check_active()
            self._identity()
        except CutoverContractError:
            self._stop()
            self._restore()
            self._check_active()
            raise
        return self.state()

    def observe(self, clock=None, samples: list[bool] | None = None) -> dict[str, Any]:
        clock = clock or (lambda: 0)
        if self.caller != "B" or self.candidate != "active":
            raise CutoverContractError("observe-requires-active-candidate")
        self.calls.append("host.timer-installed-backup")
        self.calls.append("host.unfreeze")
        self._ready()
        observations = []
        samples = samples if samples is not None else [True] * 31
        if len(samples) != 31:
            raise CutoverContractError("observation-window-incomplete")
        for offset in range(0, 901, 30):
            if clock() != offset:
                raise CutoverContractError("observation-clock-changed")
            if not samples[offset // 30]:
                raise CutoverContractError("observation-readiness-failed")
            self._ready()
            self._check_active()
            self._identity()
            observations.append(offset)
        self.calls.append("observe.window:900:30")
        return self.state() | {"samples": observations, "new_failures": 0, "secret_leaks": 0}

    def state(self) -> dict[str, Any]:
        return {
            "caller": self.caller,
            "candidate": self.candidate,
            "active_control_planes": int(self.candidate == "active"),
            "business_data_writes": self.business_data_writes,
            "namespace": self.namespace,
            "trust": self.trust,
            "calls": self.calls,
            "real_caller_accesses": 0,
            "real_host_accesses": 0,
        }


def rehearse(run_id: str, root: Path) -> Path:
    fixture = FakeCutover(run_id)
    fixture.rehearse()
    path = write_record("rehearse", run_id, fixture.identity, root)
    print("local rehearsal ok: caller=A candidate=stopped active=0 namespace=preserved")
    return path


def cutover(run_id: str, root: Path) -> Path:
    fixture = FakeCutover(run_id)
    fixture.cutover()
    path = write_record("cutover", run_id, fixture.identity, root)
    print("local cutover ok: caller=B active=1 signed-read=404/401 namespace=preserved")
    return path


def observe(run_id: str, root: Path) -> Path:
    fixture = FakeCutover(run_id)
    fixture.cutover()
    ticks = iter(range(0, 901, 30))
    fixture.observe(clock=lambda: next(ticks, 900))
    path = write_record("observe", run_id, fixture.identity, root)
    print("local observe ok: timer=installed samples=31 window=900 interval=30 active=1")
    return path


def isolation(run_id: str, root: Path) -> dict[str, Any]:
    results = {}
    for mode in ("rehearse", "cutover", "observe"):
        fixture = FakeCutover(run_id)
        if mode == "rehearse":
            state = fixture.rehearse()
        else:
            state = fixture.cutover()
            if mode == "observe":
                ticks = iter(range(0, 901, 30))
                state = fixture.observe(clock=lambda: next(ticks, 900))
        if state["real_caller_accesses"] != 0 or state["real_host_accesses"] != 0:
            raise CutoverContractError("real-production-access")
        results[mode] = {"calls": state["calls"], "real_caller_accesses": 0, "real_host_accesses": 0}
    print("local cutover isolation ok: real-caller=0 real-host=0 methods=exact")
    return results
