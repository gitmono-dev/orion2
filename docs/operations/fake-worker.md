# Fake worker (PT01-04W)

`orion-test-support::FakeWorker` is an in-memory, deterministic stand-in for
the frozen `orion.v1` WebSocket worker contract. It reads `orion-contracts`
types and fixtures. It does not start a network service, sign production
JWTs, or implement scheduler leases.

## Clock

Tests pass a `VirtualClock` and call `advance`. Heartbeat timeout is 1000 ms
of virtual time. `observe` records `TimedOut` when the worker stays connected
without a heartbeat past that bound.

## Cases

`cargo test -p orion-test-support --test fake_worker` covers:

- register success
- JWT auth rejection
- disconnect / reconnect
- virtual-clock timeout
- foreign assignment
- stale completion, including a `lease_id` that does not match the assigned task

These results prove fake/contract semantics only. The accepted message
order after register is `task → ack → output → complete`. Heartbeats are
allowed after register. A fixed generator seed plus `VirtualClock` makes
the session reproducible.
