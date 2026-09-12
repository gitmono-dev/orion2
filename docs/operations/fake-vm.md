# Fake VM adapter (PT01-04V)

`orion-test-support::FakeVmAdapter` is an in-memory VM lifecycle stand-in.
It uses a fixed seed and `VirtualClock`. It does not start QEMU, KVM, or
host processes.

## Cases

`cargo test -p orion-test-support --test fake_vm` covers create/status,
idempotent retry, replace failure, shutdown failure/timeout, and cleanup.
After `cleanup`, `outstanding()` is zero.
