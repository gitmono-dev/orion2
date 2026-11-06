# Release identity

`gh-as.sh` is a fail-closed wrapper around `gh`. It is not a release workflow and
does not bypass Environment approvals. Invocation is:

```text
scripts/deploy/gh-as.sh <read|dispatch|variable> -- <gh arguments>
```

The three roles are separate. `read` cannot dispatch or set variables, `dispatch`
cannot read or set variables, and `variable` cannot dispatch or read CI. Unknown
roles, missing role delimiters, write commands under `read`, other workflows,
other repositories, aliases, extensions, GraphQL and method overrides are
rejected before any token is read.

## Allowed commands

- `dispatch -- workflow dispatch release.yml --ref main -f
  candidate_sha=<40 lowercase hex>`.
- `dispatch -- workflow dispatch operations-release.yml --ref main -f
  mode=<core|monitoring|control|backup|final> -f
  deployment_source_sha=<40 lowercase hex>`.
- `variable -- variable set <approved-name> --env production --body
  <40 lowercase hex>`.
- `read -- variable get <approved-name> --env production`.
- `read -- run list`, optionally followed by `--branch main --event push
  --limit 2`.
- `read -- run watch <positive-run-id> [--exit-status] [--interval 1..60]`.
- `read -- run download <positive-run-id> --name <artifact-name> --dir
  <absolute-output-directory>`.
- `read -- api --method GET
  repos/gitmono-dev/orion2/actions/runs?head_sha=<sha>&branch=main&event=push&per_page=2`.

The nine variable names are `ORION_CANDIDATE_SHA`, `OPERATIONS_SOURCE_SHA`,
`OPERATIONS_RELEASE_HEAD_SHA`, `ORION_IMAGE_RESOLVER_TOOL_SHA`,
`ORION_OPERATIONS_RESOLVER_TOOL_SHA`, `ORION_INSTALLER_BLOB_ID`,
`ORION_GH_AS_SHA`, `ORION_CI_GREEN_SHA` and `ORION_PIN_TOOL_SHA`. Variable writes
accept only a full 40-character lowercase hexadecimal value in `production`.
Read-back uses `read -- variable get`, never the write role.

## CI run selection and verdict

`check-ci-green.sh <40 lowercase hex>` uses the `read` role and the fixed GET
endpoint above. It returns the positive integer ID of exactly one run whose
`head_sha` equals the input, `head_branch` is `main`, `event` is `push` and
workflow `name` is `orion2 CI`. Malformed SHA values are rejected before any
query. Missing runs, multiple matching runs, malformed responses and invalid
IDs are rejected; the command never substitutes the caller's HEAD, another
branch or another workflow, and never picks the newest of multiple matches.
The query is bounded to two results and does not scan run history.

After selection, the same run object must again match the requested SHA, main,
push and `orion2 CI`, and must be `completed` with conclusion `success`.
Queued, in_progress, failure and cancelled states are not green. Only a unique
completed/success run returns its ID. Run
`scripts/deploy/check-ci-green.sh --self-test selection` for 16 selection
fixtures, `--self-test verdict` for eight verdict fixtures, or `--self-test`
for all 24. These tests are offline and do not read credentials.

## Release tool pins

`check-release-pins.sh --assert-gh-as` and `--assert-ci-green` read the
corresponding non-secret SHA from the production Environment through the `read`
role. The selected `BOOTSTRAP_TOOL_ROOT` or `PIN_TOOL_ROOT` must be an absolute,
non-symlink, clean detached checkout whose HEAD equals that registered commit.
The checker then compares the tool's blob ID and the on-disk SHA-256 with the
content stored in that commit. Missing or malformed pins, wrong checkouts,
missing blobs and content mismatches are rejected; the current HEAD is never a
substitute for a registered pin.

`--authorized` performs both assertions in read-only mode. It does not change
the working directory or write Environment values. Registration remains an
explicit CI-gated `variable set` followed by `read` and the relevant assertion.
Run `check-release-pins.sh --offline-fixtures` for ten local blob and negative
fixtures; this mode does not read the Environment or credentials.

`with-release-pins.sh` is the read-only authorization entrypoint. It must run
from `PIN_TOOL_ROOT/scripts/deploy`; its gh-as, CI checker and pin checker paths
are absolute within that root. The entrypoint cross-checks the production
`ORION_PIN_TOOL_SHA` with the out-of-band expected SHA. CI and legacy-pin
assertions run in their respective authorized steps, not against a new pin root
with an old checkout SHA. The entrypoint does not change the working directory,
bootstrap a root or register Environment variables.

The configured entrypoint must itself be protected and authenticated out of
band: a substituted wrapper can execute before its own checks. The host must
also provide a trusted shell and execution environment, including a trusted
PATH, Libra and system utilities that untrusted users cannot replace or
influence. Before executing the selected root's checker, the trusted wrapper
independently checks the canonical root and its ancestors, the clean detached
checkout and expected HEAD,
and the checker's on-disk SHA-256 against its blob in the expected commit. It
then runs `release-root.sh --check-pin-path` and `--check-root`. The root must be
an absolute, non-symlink directory distinct from the caller. The root and every
ancestor must be root-owned in production and must not be group- or
world-writable. Relative paths, symlinks, caller-owned roots, unexpected owners,
writable ancestors and modified checkers are rejected before gh-as or token
access. The wrapper bounds each Libra query to 30 seconds, each checker call to
45 seconds, and the GH read to 30 seconds, with TERM followed by a five-second
forced-kill grace period. These per-call limits do not bound the entire workflow
or filesystem operations; the host must also bound the authorized invocation.

Run `check-release-pins.sh --pin-root-path-fixtures` for eight path, ownership,
permission and wrapper-canary checks. Non-root fixtures pass their real UID
explicitly and use the repository's bounded temporary directory; they do not
fake `stat` results or enable non-root production roots.

`release-root.sh --check-root <root> --expected-head <sha>` adds the generic
checkout gate used by release, resolver and installed-tool verifiers. Before a
verifier runs, the root must pass the same path and permission checks, be clean
and detached, and have exactly the expected HEAD. The input must be a canonical
absolute path: aliases, symlink components and trailing slashes are rejected.
Failed status or HEAD queries also reject the checkout. The generic and
registered-root gates explicitly request all untracked files and suppress the
branch header, overriding Libra's `status.showUntrackedFiles` and `status.branch`
settings. Full reporting is necessary because normal mode can hide a nested
metadata-only checkout. The gates use a quiet status exit code, with a 30-second
deadline and a five-second forced-kill grace period. Status may recursively scan
untracked contents and use memory proportional to the checkout, so the host must
bound the checkout size and the authorized invocation. Production defaults to
owner UID 0.
Fixtures may append `--expected-owner <uid>` with their real UID;
the root itself must have that exact owner, and its ancestors must be owned by
root or that UID. This is a test boundary, not an ambient production override.

The path check does not recursively inspect checkout contents. The host must
prevent untrusted users from writing files and directories inside the checkout,
including ignored files, for the entire time it is used.

Run `check-release-pins.sh --generic-root-fixtures` for a valid real clone and
rejection cases including path aliases, dirty or attached checkouts, unexpected
owners, writable ancestors and failing Libra queries. The checkout fixtures also
exercise the authorization wrapper and assert that failed queries prevent its
GH read.

The authorization entrypoint also calls `--check-root` with the protected
`ORION_EXPECTED_PIN_TOOL_SHA` before any gh-as or token access. A dirty or
attached checkout, a missing or malformed expected SHA, or a HEAD mismatch is
rejected locally. Only after these checks does it read `ORION_PIN_TOOL_SHA` from
the production Environment and require the registered value to equal the same
out-of-band SHA. A missing or mismatched Environment pin still fails closed.

Run `check-release-pins.sh --pin-root-checkout-fixtures` for two valid checkout
cases and twenty rejections. The fixtures cover a modified checker even when
status falsely says clean, configured branch headers and hidden untracked files,
a metadata-only nested checkout, failed queries and timeouts for each precheck
Libra query type and both checker calls. Canaries prove precheck failures occur before the
checker or fake read, and that checker timeouts occur before a fake read. The two
Environment failures use a fake read only after local validation. Real fixture
commits and explicit fixture UIDs keep these tests independent of real
credentials and the production Environment.

Before the Environment read, the entrypoint also compares `gh-as.sh`,
`pread-token.py`, `check-ci-green.sh`, `check-release-pins.sh`,
`release-root.sh` and its own blob and on-disk SHA-256 with the expected pin
tree. Hostile working-directory tools, a lying gh-as or checker, and a modified
wrapper cannot substitute self-attestation for this external root. The wrapper
fixtures reject a dirty or writable pin root before credential access; they do
not establish the safety of the old-root rotation procedure.

PRD-93 rotation is blocked. The PRD-86 helper at the historically recorded pin
cannot satisfy the read and variable role environment requirements in one
invocation. The withdrawn rotation command also lacked sufficient independent
checkout and tool verification and could not establish the pin's state after a
failed write or readback. A timed-out write may already have taken effect, and
an attempted restoration can also fail or race with a delayed write. Until an
authoritative outcome is established, the pin state is indeterminate and no
old-pin preservation can be claimed. Do not use that command. A reviewed,
bounded recovery and rotation procedure must be established before any
authorized attempt. The current host root and Environment pin have not been
verified by this analysis.

Run `check-release-pins.sh --pin-impersonation-fixtures` for the positive path
and seven impersonation/rotation cases. Run
`check-release-pins.sh --command-contract docs/plan/plan-20261030-production-rollout.md`
to parse every task card's authorized command with `shlex.split`, require the
five-token `bash -euo pipefail -c` wrapper, run `bash -n` on the decoded script,
and enforce the operator gate and `libra cat-file -p`. Negative fixtures cover
unbalanced quotes, non-five-token wrappers and missing `-p`.

The current checkout's `rotate-release-pin.sh` uses the previous root's gh-as
for registration and readback, and treats the new root as input. It requires
distinct, canonical read and variable descriptor numbers, validates an optional
dispatch descriptor, and closes the other named role descriptors in each child
before clearing their environment variables. Each CI or gh-as call has a
30-second deadline and a five-second forced-kill grace period; the host must
bound the whole invocation and prevent unlisted credential descriptors from
being inherited. This helper and its fixtures do not fix or validate the helper
in the historically pinned PRD-86 commit.

Run `with-release-pins.sh --offline-fixtures` and
`rotate-release-pin.sh --offline-fixtures` to verify fixed-path execution,
unchanged working directories, old-root-only registration and candidate
rejection without credentials or Environment access. The rotation fixtures also
check actual child descriptor closure, optional dispatch, invalid or reused
FDs, and a shortened timeout against a process that ignores TERM.

## Credential boundary

`read`, `dispatch` and `variable` use respectively
`ORION_RELEASE_READ_TOKEN_FD`, `ORION_RELEASE_DISPATCH_TOKEN_FD` and
`ORION_RELEASE_VARIABLE_TOKEN_FD`. The selected descriptor must be at least 3,
reference a regular file owned by the caller, and have mode 0400 or 0600. The
other two descriptors must be absent. Missing, reused or multiple credential
sources are rejected. Inherited `GH_TOKEN`, `GITHUB_TOKEN`, `GH_REPO`, `GH_HOST`
and `GH_CONFIG_DIR` are also rejected.

Unsealed regular files with the wrong owner or mode, pipes, symlink descriptors
and directories are rejected before the token helper or `gh` runs. There is no
fallback to ambient tokens, inherited `gh` authentication or host configuration.
Callers must open credential files without following symlinks, for example with
`O_NOFOLLOW`; the wrapper validates the resulting descriptor rather than
reconstructing how an already-opened path was traversed.

The wrapper checks command ACL before inspecting a descriptor. It invokes the
adjacent `pread-token.py` with Python 3, which uses `os.pread(fd, 16385, 0)` to
read from offset zero without advancing the shared descriptor offset. Repeated
calls with the same sealed regular file therefore do not return EOF. The
wrapper rejects empty values and values larger than 16 KiB, then injects the
token only into that child process. It fixes `gitmono-dev/orion2` and
`github.com` rather than using a git remote or shared configuration. Tokens are
never command-line arguments or intermediate plaintext files. `exec gh`
preserves the original arguments, exit status and signal delivery without
leaving a wrapper process.

Each invocation receives a separate role-specific `GH_CONFIG_DIR` with mode
0700. The wrapper does not enable shell tracing, dump its environment, create
an intermediate token file or pass a token as an argument.

Run `scripts/deploy/check-release-identity.sh --acl-fixtures`,
`scripts/deploy/check-release-identity.sh --credential-fixtures`,
`scripts/deploy/check-release-identity.sh --sequential-fixtures` and
`scripts/deploy/check-release-identity.sh --source-rejection-fixtures` with a
local fake `gh`; these modes do not contact GitHub or consume real credentials.
The 64 ACL fixtures assert every valid role boundary and reject invalid workflow
IDs, variable names, environments, SHA values and extra flags. The 31 credential
fixtures use three distinct token canaries and cover role selection, missing,
reused or multiple descriptors, descriptor type, owner and mode, malformed
descriptor values and inherited GitHub settings. They also verify argument
fidelity, fixed repository and host, an isolated configuration directory, exit
status 37 and TERM delivery with status 143 without a wrapper process.

The ten source-rejection fixtures independently count unsealed regular files,
pipes, symlink descriptors, directories and ambient authentication. Each case
proves that neither the token helper nor `gh` runs and that no canary reaches
stdout, stderr or fixture evidence.

The seven sequential fixtures start with all three regular-file descriptors at
EOF and execute `check-ci → variable set → variable get` and
`resolve → watch → resolve → download`. They verify the expected role canary,
helper descriptor and unchanged shared offset on every step. Rejected calls
neither read a token nor invoke `gh`; no token canary appears in stdout, stderr
or fixture evidence. `python3 scripts/deploy/pread-token.py --self-test`
independently performs two real zero-offset reads from a sealed temporary
regular file and verifies that its shared offset remains unchanged.
