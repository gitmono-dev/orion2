# Local image build record

## Coordinated OCI release (`release.yml`)

`gitmono-dev/mega2`, `gitmono-dev/megaui` and this repository release together
under one stable `v<major>.<minor>.<patch>` tag. Pushing that tag here runs
`.github/workflows/release.yml`:

1. `release-gate` rejects any other tag form, then runs
   `.github/scripts/release-gate.mjs`. It passes only when, in all three
   repositories, the tag points at the `main` HEAD, the latest `main` push run
   of the quality gate (`ci.yml` here and in `megaui`, `repository-gates.yml` in
   `mega2`) succeeded for that HEAD, and `main` did not move during the check. It
   waits up to 120 seconds per partner for a tag that is not there yet.
2. `build` builds `orion-server`, `orion-worker` and `orion-buck2` natively for
   `linux/amd64` and `linux/arm64` and pushes them to GHCR by digest.
3. `publish` creates the two-platform manifests
   `ghcr.io/gitmono-dev/orion-{server,worker,buck2}` tagged `v<version>` and
   `<version>`, verifies them, and uploads their digests as
   `orion2-manifest-digests-attempt-<n>`. It then moves `<major>.<minor>` and
   `latest`, but only when this is the newest release they cover. If the
   repository has both the `DOCKER_USER` variable and the `DOCKER_PAT` secret,
   the same manifests also go to `<DOCKER_USER>/orion-*` on Docker Hub, with
   identical digests.

The check runs in one direction only. This repository is private, so the `mega2`
and `megaui` gates cannot see it and pass without it. To release:

1. Confirm that the latest quality gate on `main` is green in all three
   repositories, including `orion2 CI`.
2. Set `workspace.package.version` in `Cargo.toml` to the release version, and
   push it before tagging so that CI runs on the commit that will be tagged.
3. Create the annotated tag on each `main` HEAD, check that each one
   dereferences to that HEAD, then push the three tags one after another.
4. If a gate gave up before a partner tag arrived, push the missing tag and
   re-run the failed job. Fix any other failure forward with a new version in
   all three repositories; do not move a published tag.

Deploy by the digests in the artifact, for example as `ORION_SERVER_IMAGE`. The
packages are private like the repository, so pulling them needs a GHCR login with
`read:packages`. The images run as UID/GID `10001`; see
[server.md](server.md#host-network-deployment-topology) and
[worker.md](worker.md#container-image-roles) for the file ownership this needs.

`release-gate.mjs` and `release-gate.test.mjs` are byte-identical in the three
repositories; change them together. Check them with
`node --test .github/scripts/release-gate.test.mjs`.

## Local build bundle

The Mega2 build flow can package the verified `orion-server` binary as a
content-addressed local artifact. This is a deterministic USTAR archive, not
an OCI image or registry publication. Its name is
`orion-server-<build_id>.tar`, and it contains only `manifest.json` and
`orion-server`.

Create a private output directory, then package the binary and the matching
PRD-11 record:

```bash
mkdir -m 700 -p ".tmp/test-infra/${RUN_ID}/bundles"
BUNDLE_ID="$(python3 scripts/deploy/package-local-build-bundle.py \
  --candidate "${CANDIDATE_SHA}" \
  --release-head "${RELEASE_HEAD_SHA}" \
  --binary "$(pwd -P)/target/release/orion-server" \
  --record "$(pwd -P)/.tmp/test-infra/${RUN_ID}/image-run.json" \
  --output-dir "$(pwd -P)/.tmp/test-infra/${RUN_ID}/bundles")"
BUNDLE_NAME="orion-server-${BUNDLE_ID}.tar"
```

The packager asks `resolve-image-record.py` to validate the sealed local record,
checks that its build ID matches the binary digest, writes a fixed USTAR
manifest and executable binary member, and verifies the staged archive before
publishing it. Publication uses a no-overwrite hard link and mode `0400`.
Repeated publication of an existing build ID fails and leaves that bundle
unchanged. The manifest schema is `orion2.build-bundle.v1`; it records the
build ID, binary SHA-256 and size, and the candidate/source SHA labels from the
record. These local labels are not remote CI or production provenance.

Verify a bundle without extracting it:

```bash
python3 scripts/deploy/verify-local-build-bundle.py \
  --bundle "$(pwd -P)/.tmp/test-infra/${RUN_ID}/bundles/${BUNDLE_NAME}" \
  --candidate "${CANDIDATE_SHA}" \
  --source-sha "${RELEASE_HEAD_SHA}"
```

Success prints only the build ID. The verifier requires a regular, non-symlink
archive owned by the current user with mode `0400`; it checks the exact two
USTAR members, canonical manifest, source labels and streamed binary digest.
It does not extract archive paths or access credentials/network services.
Run `python3 scripts/deploy/test-local-build-bundle.py` for the offline
producer/verifier fixtures; `scripts/ci/run-integration.sh` includes the same
suite in its local aggregate.

To run the complete local integration suite against that bundle's server
binary, use a fresh RUN_ID and the same candidate/source labels used to create
the bundle:

```bash
python3 scripts/deploy/run-local-build-bundle-smoke.py \
  --bundle "$(pwd -P)/.tmp/test-infra/${BUNDLE_RUN_ID}/bundles/${BUNDLE_NAME}" \
  --candidate "${CANDIDATE_SHA}" \
  --source-sha "${RELEASE_HEAD_SHA}" \
  --run-id "prd-13-test-$(date -u +%Y%m%dt%H%M%Sz)"
```

The driver refuses a RUN_ID that still owns test resources, verifies the
bundle before extraction, and exposes only its `orion-server` member to the
existing `scripts/ci/run-integration.sh` process as `ORION_SERVER_BIN`. That
runner manages the existing Postgres/RustFS test Compose stack, evidence, and
teardown. The driver verifies cleanup again and removes its private extracted
binary directory on exit. This exercises the selected binary in local tests;
it does not create a production deployment or establish release provenance.
The offline driver fixtures are `python3
scripts/deploy/test-local-build-bundle-smoke.py` and are included in the local
integration aggregate.

The active image verification path is local and test-only. It reads a sealed
build record from the local test workspace; it does not call GitHub, a remote
workflow, a registry, or a production Environment.

The record schema is `orion2.image-run.v1` and contains exactly these fields:

```json
{
  "schema": "orion2.image-run.v1",
  "build_id": "sha256-<64-character binary SHA-256>",
  "status": "completed",
  "conclusion": "success",
  "candidate_sha": "<40-character candidate SHA>",
  "release_head_sha": "<40-character source SHA>"
}
```

The file must be a regular, non-symlink file owned by the current user, mode
`0400`, and no larger than 64 KiB. Duplicate JSON keys, extra fields, malformed
SHA values, mismatched candidate/source SHAs, non-success states, and invalid
build IDs fail closed. The verifier reads the file once and rejects metadata
that changes during the read.

The local producer runs the fixed offline build command
`cargo build --offline --locked --release -p orion-server`, hashes the output
binary, then atomically creates a new record with mode `0400`. It never
overwrites a record and writes nothing if Cargo fails or the binary is missing.
The candidate and release-head SHA values are local labels used only for the
resolver comparison; they are not a remote CI result or production attestation.
Invoke it with an existing, trusted output directory:

```bash
python3 scripts/deploy/build-local-image-record.py \
  --candidate "${CANDIDATE_SHA}" \
  --release-head "${RELEASE_HEAD_SHA}" \
  --record "${RECORD_PATH}"
```

Offline producer fixtures run with
`python3 scripts/deploy/test-local-image-build-record.py`.

```bash
python3 scripts/deploy/resolve-image-record.py \
  --completed-success \
  --candidate "${CANDIDATE_SHA}" \
  --release-head "${RELEASE_HEAD_SHA}" \
  --record ".tmp/test-infra/${RUN_ID}/image-run.json"
```

On success, stdout contains only the local `build_id`. A rejection exits 2 and
prints one reason code to stderr. The offline fixture suite is
`python3 scripts/deploy/test-image-run-record.py`.

The fixture runner locates the resolver as a regular, non-symlink sibling of
its own canonical script path. It does not use the current working directory
to select the verifier. The resolver rejects a symlink entry point or a
mismatch between `argv[0]` and its source path before it reads a build record.
It also checks every directory from the resolver's parent through `/`: each
must be canonical and owned by root or the effective user, and group/other
write access is rejected except on sticky shared directories. The resolver
file must be regular, owned by root or the effective user, and not group/other
writable. Unsafe roots fail with the `root` reason before the record is opened.
The fixtures cover hostile working directories and these path failures without
network access or external commands.

The local `scripts/ci/run-integration.sh` aggregate runs the verifier suite as
`image-record-fixtures` and the producer suite as `image-build-record-fixtures`.
Their exit statuses contribute to the aggregate result, so a fixture failure
fails the integration run.

## Local operations installation fixture

PRD-79's installation fixture verifies the PRD-31 operations manifest using
only a private RUN_ID directory below the system temporary root. It copies the
11 explicit fixture sources into a read-only version directory, writes a
non-sensitive `ops.env` and integrity record, then atomically switches the
relative `current` symlink. The fixture can select an earlier verified version
to exercise local rollback. Run its offline cases with:

```bash
python3 scripts/test-infra/test_local_operations_installation.py
```

This is test-only filesystem behavior. It does not install an operations
bundle, write host paths, require root, or contact GitHub, a registry, a
staging target, or production.

## Local installation tool source gate

The PRD-75 source gate applies only to the local installation fixture. The
caller supplies the expected 64-character SHA-256; the helper checks that its
own path is the canonical, regular, non-symlink
`scripts/test-infra/local_operations_installation.py` and that its bounded
readback matches that value. Run the read-only check with:

```bash
python3 scripts/test-infra/local_operations_installation.py \
  --check-only --expected-sha256 "${INSTALL_TOOL_SHA256}"
```

The command prints the verified digest. The installation API requires the
same expected digest and performs this gate before it creates or changes a
RUN_ID installation root. This caller-supplied local value is not a remote
CI result, Libra blob pin, release provenance, or host installation proof.

The local prewrite fixture first installs one valid RUN_ID version, then checks
that an invalid tool digest, manifest, changed member, missing member, or
symlinked member is rejected without changing that installation tree, record,
`ops.env`, or `current`. Run the fixture with:

```bash
python3 scripts/test-infra/test_local_operations_install_prewrite.py
```

This exercises the local helper only; it does not execute a host installer.

## Local installation fault guard fixture

`local_install_fault_guard.py` is a test-infrastructure helper, not an
installer or runtime switch. Its checker creates an exclusive, RUN_ID-bound
sentinel only inside a private temporary scratch root, and the guard requires
that sentinel together with `ORION_TEST_FAULT_INJECTION=1`. Tests use temporary
paths to model staging and production destinations; `/opt/orion2` and
`/etc/orion2` are rejected by path comparison before filesystem access. No host
paths are read or changed. Run the fixture with:

```bash
python3 scripts/test-infra/test_local_install_fault_guard.py
```

The rejection suite verifies that the checker cannot create a sentinel without
the explicit variable, and that a variable by itself, a missing marker, bad
content, a non-regular marker, a symlink, or a marker copied from another
RUN_ID never authorizes injection or changes the scratch snapshot:

```bash
python3 scripts/test-infra/test_local_install_fault_guard_rejections.py
```

The local installation record failure fixture authorizes its injected record
write error through that same RUN_ID scoped sentinel guard. It verifies both
first install and replacement failure paths: the existing version, record,
`current` link, and scratch snapshot stay intact, and no staged version is left
behind. The fixture does not run a host installer or register a release blob.

```bash
python3 scripts/test-infra/test_local_operations_install_record_failure.py
```

The target parity fixture installs one verified operations manifest into two
private temporary roots. It compares immutable record bytes and source member
bytes, checks that each `current` and `ops.env` point only inside their own
root, and confirms reinstalling one target leaves the other unchanged. These
are local fixture roots, not staging or production hosts.

```bash
python3 scripts/test-infra/test_local_operations_target_parity.py
```

## Historical GitHub release tooling (not used by the current design)

The material below documents tooling created by the superseded production
rollout plan. It is retained as history and must not be used by the current
local/test-only Orion2–Mega2 build-system work. The `release.yml` it dispatches
with a `candidate_sha` was never the tag-triggered workflow described above,
which has no manual trigger.

## Release identity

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

## Image run selection

`resolve-image-release.sh` returns the ID of the image release run that one
dispatch of `release.yml` created, then can revalidate that run after it has
finished. It has two modes:

```text
scripts/deploy/resolve-image-release.sh --wait-created --candidate <sha>
  --release-head <sha> --environment production
```

Both SHAs are full 40-character lowercase hexadecimal values. Each option is
given once, in any order, with its value as the next argument. The
`--option=value` form, unknown or repeated options, missing values, positional
arguments and modes other than `--wait-created` and `--completed-success`,
including any installed-record mode, are rejected before any GitHub call.
The completed-success form uses the same required arguments but replaces the
mode:

```text
scripts/deploy/resolve-image-release.sh --completed-success --candidate <sha>
  --release-head <sha> --environment production
```

Release cards run the file directly, so it stays executable. Its
`#!/usr/bin/env -S bash -p` line starts the first
`bash` on the caller's `PATH` in privileged mode and needs an `env` with `-S`
(GNU coreutils 8.30 or later). Because that lookup comes before the `PATH`
check below, the caller's `PATH` must list only trusted absolute directories.
On success it exits 0 with only the positive run ID and a newline on stdout
and nothing on stderr. A rejection exits 2 and prints exactly one line,
`image release resolution rejected: <reason>`, on stderr; the `shell` check
below names the two cases in which bash itself may print first. Output from
gh-as.sh, gh and the other commands it runs is discarded.

The image release workflow that PRD-12 adds must be the only workflow named
`orion2 image release`, take the single input `candidate_sha`, and set its run
name to exactly

```text
orion2 image release candidate=<candidate> head=<release head>
```

where the candidate is the `candidate_sha` input and the release head is the
full commit SHA the run was dispatched on (`github.sha`). Under the run-name
rule for release dispatches, the title prefix is the mode and, for the image
release, the source is the candidate. A run matches only when its display
title is exactly this text, its workflow is `orion2 image release`, its branch
is `main` and its event is `workflow_dispatch`. Push, schedule and other
events, other branches, other workflows, and titles with another candidate or
head are never selected.

Checks run in this order, and a rejection names the first that fails:

1. `shell`: bash is not in privileged mode, which the interpreter line turns
   on (for example, the file was run as `bash resolve-image-release.sh`); or
   the environment holds an exported shell function (`BASH_FUNC_*`), an
   exported `SHELLOPTS` or `BASHOPTS`, any of `BASH_ENV`, `ENV`,
   `BASH_XTRACEFD`, `FUNCNEST`, `TMOUT`, `EXECIGNORE`, `BASH_COMPAT`,
   `POSIXLY_CORRECT`, `BASH_SOURCE`, `PYTHON*` or `LD_*`, or a `PATH` with
   an empty or relative element. Even in privileged mode, bash takes
   `FUNCNEST`, `TMOUT`, `BASH_COMPAT` and `POSIXLY_CORRECT` from the
   environment; they set a function nesting limit, a `read` timeout, the
   compatibility level and POSIX mode. An inherited `EXECIGNORE` hides no
   command until a shell assigns it again; it is refused all the same. Bash
   also takes `BASH_SOURCE`, through which this command finds gh-as.sh and
   gh-as.sh finds `pread-token.py`. In privileged mode, bash neither imports
   inherited functions nor applies inherited options or startup files, so
   the reason line is all it prints, unless `BASH_COMPAT` is out of range:
   bash then warns about it before the first line. Started without
   privileged mode, bash has done both before the first line, so this
   rejection is a report, not a protection: what bash imported or applied
   may already have run or printed to stderr, and an imported function can
   replace any builtin, even the `printf` and `exit` that reject. The
   function and `BASH_SOURCE` checks read the environment from `/proc`, so
   where `/proc` is missing every run is rejected here. These checks catch
   state left in the caller's environment; they are not a sandbox, since
   `LD_*` variables, for example, act on `env` and bash before the first
   line. The command itself reads no token before these checks.
2. `usage`, then `environment` for any Environment but `production`.
3. `role`: the descriptor rules below.
4. `tmp`: `TMPDIR` (default `/tmp`) is not an absolute, canonical directory
   that, with every parent, is owned by root or the caller and is not group-
   or other-writable unless sticky; or the private directory created under
   it is not the caller's mode 700 directory.
5. `variable`: reading `ORION_CANDIDATE_SHA` from the `production`
   Environment failed or timed out. `candidate`: the value is not a full
   lowercase SHA equal to `--candidate`. No run is listed after either.
6. In `--wait-created` mode, up to 24 `read -- run list` calls, five seconds
   apart. `list`: a call
   failed or timed out, or a wait failed; neither is retried. Each listing
   must have exactly 20 lines (`window`). Its first bad line rejects it:
   `malformed` for a line without exactly nine tab-separated fields or with a
   run ID seen earlier in the listing, `run-id` for an ID that is not a
   positive integer of at most 19 digits. Then `multiple`: two or more runs
   match, whatever their status. Then `completed`: the only match has
   completed, whatever its conclusion, and cannot be told from an earlier
   run. Then `status`: the only match has a conclusion although it has not
   completed, or its status is not exactly `queued`, `in_progress`,
   `waiting`, `requested` or `pending`, the statuses gh prints for a run
   that has not completed; an empty, unknown or differently spelt status is
   refused. Only the match's status and conclusion are checked, not those of
   other runs. Otherwise the match is returned at once, from the first
   listing that shows it, and no later listing is read.
7. In `--wait-created` mode, after 24 listings without a match: `empty` if
   the last listing had no `orion2 image release` run, otherwise `timeout`.

In `--wait-created` mode, a returned ID means only that the matching run
exists and had not completed when it was listed. It is not a
completed/success result, and exit status 0 is not a success verdict. Each
accepted status means only this:

- `queued`: the run has been created and has not started. It may still
  wait for a runner, fail or be cancelled.
- `in_progress`: the run has started and has not completed. It may still
  fail or be cancelled.
- `waiting`, `requested` and `pending` are returned the same way. A run is
  `waiting` while a job awaits approval for an Environment, as PRD-12's
  push job will. GitHub's documentation says that a workflow queued while
  another one in the same concurrency group is in progress will be pending;
  it does not say which status gh then prints.

The wait is bounded the same way for each of them: the run is returned from
the first of the 24 listings that shows it, and a run that none of them
shows is never returned. Success is established only after the caller has
watched the run until it completes, as PRD-12 does with
`run watch --exit-status` under `timeout 20m`, and PRD-76's
`--completed-success` has then returned the same ID.

`--completed-success` performs one `run list` after the same production
Environment candidate check. It requires the explicitly supplied
`--release-head`; that head need not be stored in the Environment. It returns
the original positive run ID only when exactly one row has the exact display
title, workflow, main branch and `workflow_dispatch` event, with state
`completed` and conclusion `success`. A missing match, a different candidate
or head, multiple matches, malformed listing or invalid run ID fails closed;
an exact match in any state other than `completed` is rejected as `status`,
and a completed run whose conclusion is not `success` is rejected as
`conclusion`. It never waits or retries. PRD-12 calls it after `run watch
--exit-status` and requires the returned ID to equal the dispatched run ID
before downloading the artifact.

The caller's locale changes none of these checks. The patterns list their
characters, because in a locale such as `en_US.UTF-8` a range such as `1-9`
also matches other characters. `awk`, gh-as.sh and the `stat` call that
reads a descriptor's file type run with `LC_ALL=C`: `stat` otherwise names
file types in the caller's language, and gh-as.sh compares them with English
text. The other `stat` calls print only numbers. Run on its own, gh-as.sh
does not set `LC_ALL=C` yet: it follows the caller's locale, and where `stat`
names file types in another language it rejects every descriptor.

Only `ORION_RELEASE_READ_TOKEN_FD` is used. It must be a decimal number of at
least 3 without a leading zero that names an open regular file owned by the
caller with mode 400 or 600. `GITHUB_TOKEN`, `GITHUB_ENTERPRISE_TOKEN` and
every `GH_*` variable must be unset, even when empty. A caller may also hold
the dispatch or variable descriptor. A non-empty
`ORION_RELEASE_DISPATCH_TOKEN_FD` or `ORION_RELEASE_VARIABLE_TOKEN_FD` must
name a descriptor of at least 3 that is not the read descriptor, not the other
variable's descriptor and not another descriptor of the read token file. The
command unsets both variables and closes those descriptors right after these
checks, before it creates the private directory or runs gh-as.sh.

Each gh-as call runs under `timeout --signal=TERM --kill-after=5s 30s` with
`TMPDIR` set to the private directory, where gh-as.sh creates its
configuration directory. The private directory is removed on exit; a failed
removal does not change the exit status. A resolution makes at most 25 calls
and 23 waits, about 990 seconds in the worst case. HUP, INT and TERM take
effect after the current call or wait, within 35 seconds, with exit status
129, 130 and 143; the private directory is removed after that call finishes.

Limits:

- `run list` shows the 20 newest runs of all workflows. A dispatched run is
  missed once 20 newer runs exist, and the command then times out. A check
  made after the release completes, such as PRD-76's `--completed-success`,
  is more exposed to this.
- The window check assumes that the repository has at least 20 runs, as
  orion2 does. With fewer runs every listing is rejected (`window`) unless a
  title with line feeds pads it to 20 lines. In a full window such a title
  always changes the line count and is rejected.
- A line that cannot be parsed, for example from a title with a tab, rejects
  every listing (`malformed`) until that run leaves the window. This denies
  selection; it never selects another run. Another gh output limit or format
  is rejected the same way (`window` or `malformed`).
- A listing cannot tell a run dispatched on a tag named `main` from one on the
  `main` branch. Before PRD-12 dispatches, the repository needs a tag ruleset
  that forbids `refs/tags/main` and a `production` deployment policy limited
  to the `main` branch.
- A second dispatch for the same candidate and head may become visible only
  after the command returns. Do not dispatch twice. When the run has
  completed, select it again with PRD-76's `--completed-success` and require
  the same ID. A retry with the same candidate and head is rejected
  (`completed` or `multiple`) until the earlier run has left the window.
- A dispatched run that has already completed when a listing first shows it
  is rejected (`completed`) too, and so is one whose status or conclusion
  is refused (`status`). The release command then stops, and the retry rule
  above applies. A status that GitHub adds later is refused until a card
  changes this command.
- GitHub keeps a run's ID when the run is re-run, and lists it again in a
  status that has not completed, such as `queued`, `in_progress` or
  `waiting`. A listing cannot tell a re-run of an earlier image release run
  for the same candidate and head from a new dispatch, so do not re-run image
  release runs.
- A rejection does not stop a run that the release command has already
  dispatched, and gh-as.sh has no command that cancels a run. A rejection
  names no run, so refuse the `production` approval for every image release
  run whose title has this candidate and head and that was created before
  the next release command for them starts: no caller watches or verifies
  those runs.

The pinned gh-as.sh does not fit PRD-12 yet. It accepts `workflow dispatch`,
which gh 2.103.3 does not have (it has `workflow run`), requires `--name` for
`run download`, and rejects a call while another role's descriptor variable is
set. PRD-12 needs a gh-as.sh change and an authorized pin rotation first.

`scripts/deploy/check-release-resolvers.sh --image-selection` runs 164 offline
fixtures in a private directory under `TMPDIR`, so it also runs from a
read-only checkout. They execute the real resolver and gh-as.sh with stand-in
`gh`, `timeout`, `sleep` and `rm` commands, fake token files and recorded
waits; they never contact GitHub, never read a credential and write nothing
under the checkout. Five of them run the resolver in the `en_US.UTF-8`
locale, two also with `LANGUAGE=de`: one sets the locale with `LANG`, the
other with `LC_ALL`, which a `LANG=C` prefix in the resolver would not undo.
So that they cannot pass vacuously, the checker fails before them unless that
locale widens bracket ranges and `LANGUAGE=de` makes `stat` name file types
in a language other than English, also when `LC_ALL` sets the locale and
`LANG` is `C`.

`scripts/deploy/check-release-resolvers.sh --image-wait` runs 53 offline
fixtures the same way, in three sets counted apart. The `queued` and
`in_progress` sets, 6 fixtures each, show for that status that the run is
returned from the first listing that shows it, also beside five runs in
that status that each differ from it only in candidate, head, branch, event
or workflow, and that no later listing is read, although the next one shows
the run completed/success or no longer shows it; that a run first shown in
the 24th listing is returned and one first shown only in a 25th is not
(`timeout`, after 24 listings and 23 waits); and that a match first shown
completed/success (`completed`), or in that status with a conclusion
(`status`), is refused, although the next listing would return it. The 41
`other` fixtures show for `waiting`, `requested` and `pending` that a match
in that status is returned after a wait, also beside five runs in that
status that each differ from it in one field, and also when first shown in
the 24th listing; that those five alone through 24 listings end in
`timeout`, not `empty`, although a 25th listing would show the match; and
that a match in that status with a conclusion is refused (`status`). The
fixtures in which a match in one of the five statuses has a conclusion use
a different conclusion for each status, `success` only for `queued`. The
`other` fixtures also show that a `queued` match beside two
`action_required` runs that differ from it is returned; that an older image
release run, which gh lists after the match, does not change the decision:
a `queued` match is returned although that run is completed/success, and an
`in_progress` match with a conclusion is refused (`status`) although that
run is queued; and that a match is refused (`status`) whose status is empty
or unknown, is one of the five or `completed` capitalised or with a space
before or after it, is `in-progress`, or is `success` with `completed` as
its conclusion, and so is one that has completed without a conclusion
(`completed`); in each of these the next listing would return the match.
The checker fails unless the sets have exactly 6, 6 and 41 fixtures and
return 3, 3 and 11 IDs, and unless each fixture decides at its second
listing or later, no listing before that shows the match, the deciding and
the next listing hold exactly the runs given (besides the runs that pad
each listing to 20), a returned match has its set's status (any of the five
in `other`), and the next listing would return a refused match but not a
returned one.

`--image-state` runs the one-listing completed-success fixtures, including
success, in_progress, failure, cancelled, missing or unreadable Environment
candidate, omitted release head, candidate/head metadata mismatch, multiple
matches, absent run, malformed listing, invalid run ID, failed listing and
timed-out listing.
`--image` runs selection, wait and state fixtures in sequence. Run all three
modes; the aggregate provides that combined check. CI runs none of these modes
yet.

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
