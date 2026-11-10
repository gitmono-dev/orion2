# Local cutover fixtures

Orion2 is the build system used with Mega2. This checkout has no production
environment or production caller. The cutover tools therefore run local,
isolated fixtures and do not access GitHub, registries, remote hosts or real
credentials.

`check-cutover.sh <mode> --offline` accepts `rehearse`, `cutover`, `observe`
and `isolation`.
All three modes use the same exact candidate, deployment SHA, digest and binary
schema. A candidate/deployment mismatch or an incompatible old binary is
rejected. The only available trust domain is `local-test`; staging and
production credentials cannot be mixed into a fixture.

Each check records canonical JSON in a private RUN_ID directory, reads it back,
and asserts that the namespace is preserved with no business-data writes. A
caller can provide `--fixture-root` with an absolute private directory. Without
it, the fixture creates and removes its own temporary directory.

```bash
export RUN_ID="cutover-$(date -u +%Y%m%dt%H%M%Sz)"
scripts/deploy/check-cutover.sh rehearse --offline
scripts/deploy/check-cutover.sh cutover --offline
scripts/deploy/check-cutover.sh observe --offline
scripts/ci/check-deployment-artifacts.sh
```

These records are test evidence, not an online deployment or production
cutover attestation.

## Rehearsal, cutover and observation

The rehearsal uses an in-memory maintenance caller and host. It moves the
caller from A to B, checks proxy health and internal readiness, then restores
A and stops the candidate. Caller restoration and candidate shutdown are
separate terminal-state assertions. The namespace is preserved and the
business-data write count is zero. Health and readiness failures stop before
the remaining transition and exercise the same rollback path.

Cutover redeploys the same candidate, checks health and readiness again, and
selects only the local fake private `/v1` caller. Its signed-read fixtures
require an empty-resource 404 and a wrong-scope 401. A failure stops the
candidate and restores A, leaving no second active control plane.

Observation invokes the installed-backup timer fixture, unfreezes, then takes
31 readiness samples representing 0 through 900 seconds at 30-second
intervals. The accelerated clock makes the complete window deterministic; a
short window or failed sample is rejected. Candidate identity and the single
active control plane are checked at every sample.

`isolation` checks the explicit fake method list for all three modes and
requires zero real caller and host accesses. No network adapter, token or
production address exists in these fixtures.

## Local operator provenance

`check-operator-provenance.sh --operator-root ROOT` requires an expected local
HEAD SHA and a private provenance record. The record binds the final cutover
scripts' worktree blobs and SHA-256 values, is written with exclusive `0600`
creation and is read back. Missing expected values, a HEAD mismatch, changed
members, unexpected members and public or malformed records are rejected.
The same gate is available through `with-release-pins.sh --operator-root`.
This is local worktree identity evidence, not a remote pin write.
