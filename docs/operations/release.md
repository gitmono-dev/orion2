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

PRD-93 does not run the PRD-86 rotation helper. The helper at the historically
recorded pin cannot satisfy the read and variable role environment requirements
in one invocation. Its withdrawn command also lacked independent checkout and
tool verification, and had no recovery after a failed write or readback; do
not use it. The PRD-93 task card instead registers two inline commands: a
rotation command and a read-only resolution command. Take them from the card
text at the commit being pinned. Run them only after that commit's exact CI
succeeds, with authorization for that run, and with the prerequisites below.
The rotation command has since run once, with authorization, using the card
text at PRD-93's implementation commit
`7391d5fcc1d5ff495e1b64ef8b421f5273e34852` after that commit's exact CI
succeeded. It exited 0. On 2026-11-07 the read role read `ORION_PIN_TOOL_SHA`
back as that SHA, and the new root's wrapper verified it. The PRD-93 task card
records the host checks and the run.

The trust anchor is the reviewed card text plus the old root's tools at the
PRD-86 commit, replacing the historical helper. Before any GitHub or token
access, both commands refuse imported shell functions, exported shell options,
`BASH_ENV`, `GITHUB_TOKEN`, any `GH_*`, `PYTHON*` or `LD_*` variable and a
dispatch descriptor. These checks catch accidental inheritance only and cannot
defend against a hostile environment: bash reads `BASH_ENV` before the command
starts, and an exported function can shadow the builtins the checks use, so
`env -i` with a trusted `PATH` is required. Both commands then authenticate the
old root `PRD86_TOOL_ROOT` at `ORION_PREVIOUS_PIN_TOOL_SHA` and, in forward
mode, the new root
`PIN_TOOL_ROOT` at `ORION_EXPECTED_PIN_TOOL_SHA`. Each root must be a canonical
absolute directory other than the working directory. It and its ancestors must
be owned by UID 0, with no group or other write bit along the path. It must be a
clean, detached checkout at the expected SHA, and every tool the command can
execute must match that commit's blob by SHA-256.

In forward mode, the rotation command checks the target's CI with the old
root's checker and reads the current pin. That value must equal the source. It
then prints `release pin write attempted: <sha>`, writes the target with the
variable role, reads it back with the read role and runs the target root's
wrapper. New-root tools run only after the readback matches. Reverse mode swaps
source and target, never reads the new root and verifies with the old root's
wrapper. Each gh-as, CI checker and wrapper child keeps only its own role
descriptor and variable, uses a private `TMPDIR` that is removed on exit, and
has its stderr discarded. A failed removal does not change the exit status.
Libra and system tools still inherit both
descriptors, so `PATH` must contain only trusted tools. Each Libra or gh-as call
has a 30-second limit, the CI check 45 seconds and the wrapper 300 seconds,
each with a five-second kill grace. The write must start within 900 seconds of
the local checks completing.

Rotation exit statuses:

- 0: the target is registered, read back and verified by the wrapper.
- 2: refused before this invocation attempted a write, so this invocation did
  not change the pin. A current value other than the source is printed only
  when it is a full 40-character lowercase hexadecimal SHA.
- 3: a write was attempted and the registered value is unknown. Handle any other
  non-zero status, including termination by a signal, the same way.
- 4: the target is registered and read back, but wrapper verification failed.
  Do not release. After a forward rotation, run the rotation command in
  `reverse` mode to restore the source. If reverse mode itself exits 4,
  escalate.

After status 3, wait until the rotation command has exited. Then run the
resolution command with the same mode, SHAs and roots, passing only the read
descriptor; a result taken while the rotation command still runs is not
meaningful. It waits 120 seconds, then reads the pin three times, 10 seconds
apart.

Resolution exit statuses:

- 0: all three reads equal the target and the mode's wrapper verifies it.
- 5: all three reads equal the source, so no write was observed. The rotation
  may be retried with fresh authorization, and the retry writes only after it
  reads the source again.
- 4: the target is registered but verification fails; handle it as rotation
  status 4.
- 3: a read failed, the reads disagreed or a third value was seen. Do not
  release, and escalate. Handle any other non-zero status the same way.
- 2: its own checks refused before any Environment read.

A write that lands after the waiting period can only set that attempt's target.
Release entrypoints still compare the registered pin with an out-of-band
expected SHA and fail closed.

Prerequisites for either command:

- one operator and no concurrent rotation;
- the PRD-86 root unchanged, and the new root built at the commit being pinned;
- read-only Libra queries in both roots must succeed for the invoker, or the
  command refuses before any GitHub call;
- a read token file and, for the rotation command only, a distinct variable
  token file, each owned by the invoker with mode 0400 or 0600 and passed as a
  descriptor of at least 3; the resolution command refuses to run when
  `ORION_RELEASE_VARIABLE_TOKEN_FD` is set;
- a trusted `PATH`, `env -i` with only the documented variables, and no other
  inherited credential descriptors;
- a host-level bound on the whole invocation.

Run `check-release-pins.sh --pin-impersonation-fixtures` for the positive path
and seven impersonation/rotation cases. Run
`check-release-pins.sh --command-contract docs/plan/plan-20261030-production-rollout.md`
to parse every task card's authorized command with `shlex.split`, require the
five-token `bash -euo pipefail -c` wrapper, run `bash -n` on the decoded script,
and enforce the operator gate and `libra cat-file -p`. Negative fixtures cover
unbalanced quotes, non-five-token wrappers and missing `-p`.

The current checkout's `rotate-release-pin.sh` serves later rotations from the
PRD-93 root; the PRD-93 commands do not call it. It uses the previous root's
gh-as for registration and readback, and treats the new root as input. It requires
distinct, canonical read and variable descriptor numbers, validates an optional
dispatch descriptor, and closes the other named role descriptors in each child
before clearing their environment variables. Each CI or gh-as call has a
30-second deadline and a five-second forced-kill grace period; the host must
bound the whole invocation and prevent unlisted credential descriptors from
being inherited. Once it has attempted the write, a failed write, readback or
comparison exits 3 with `release pin state indeterminate` instead of the
refusal status 2, because the registered value is then unknown. Establish it
read-only before any retry or release. This helper and its fixtures do not fix
or validate the helper in the historically pinned PRD-86 commit.

Run `with-release-pins.sh --offline-fixtures` and
`rotate-release-pin.sh --offline-fixtures` to verify fixed-path execution,
unchanged working directories, old-root-only registration and candidate
rejection without credentials or Environment access. The rotation fixtures also
check actual child descriptor closure, optional dispatch, invalid or reused
FDs, a shortened timeout against a process that ignores TERM, and status 3
after a failed write, readback or comparison.

Run `check-release-pins.sh --legacy-rotation-fixtures docs/plan/plan-20261030-production-rollout.md`
to execute the PRD-93 card's two commands. It extracts them from the plan and
requires their root checks to be identical. It changes only the owner literal
to the fixture UID, so ancestors may then be owned by root or that UID, and for
selected cases it also lowers the deadline literal. It then runs the commands
under `env -i` against real Libra fixture roots, a fake `gh` and synthetic
SHAs. A fake `sleep` records the resolution command's waits in the tool trace
instead of waiting. The 94 cases cover:

- four successful rotations: forward, reverse, forward with a failed removal of
  the private directory, and a reverse rollback after failed verification that
  keeps the forward environment, so `PIN_TOOL_ROOT` still names the new root,
  which is now dirty and group-writable;
- 53 refusals before any GitHub call;
- 11 refusals at run time before the write;
- 7 indeterminate outcomes and one verification failure;
- 18 resolution outcomes.

They check exit statuses, GitHub calls, the bounded tool trace including the
order of the resolution waits, that canaries are never executed, cleanup, that a
failed removal keeps the exit status, that the reverse rollback and a reverse
resolution with the new root still named run no tool or Libra query in it, and
that non-SHA values are not disclosed. The old
root uses this checkout's gh-as, CI checker and token helper, and the fixture
fails unless their blobs equal the PRD-86 commit's. CI uses a shallow clone, so
the old wrapper is emulated verbatim from that commit's command path. No token
or Environment is used.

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
