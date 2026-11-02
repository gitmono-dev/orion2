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

## Credential boundary

`read`, `dispatch` and `variable` use respectively
`ORION_RELEASE_READ_TOKEN_FD`, `ORION_RELEASE_DISPATCH_TOKEN_FD` and
`ORION_RELEASE_VARIABLE_TOKEN_FD`. The selected descriptor must be at least 3,
reference a regular file owned by the caller, and have mode 0400 or 0600. The
other two descriptors must be absent. Missing, reused or multiple credential
sources are rejected. Inherited `GH_TOKEN`, `GITHUB_TOKEN`, `GH_REPO`, `GH_HOST`
and `GH_CONFIG_DIR` are also rejected.

The wrapper checks command ACL before inspecting a descriptor. It reads at most
16 KiB from the selected descriptor, rejects empty or oversized values, then
injects the token only into that child process. It fixes
`gitmono-dev/orion2` and `github.com` rather than using a git remote or shared
configuration. Tokens are never command-line arguments. `exec gh` preserves the
original arguments, exit status and signal delivery without leaving a wrapper
process.

Run `scripts/deploy/check-release-identity.sh --acl-fixtures` to exercise the
allow-list with a local fake `gh`; this does not contact GitHub or consume real
credentials. The fixture asserts every valid role boundary and rejects invalid
workflow IDs, variable names, environments, SHA values, extra flags and shared
credential sources. It also verifies that rejected calls never invoke `gh` or
print a token canary.
