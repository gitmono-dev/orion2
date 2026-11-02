#!/usr/bin/env bash
set -euo pipefail
umask 077

MODE="${1:-}"
[[ "${MODE}" == "--acl-fixtures" ]] || { printf 'usage: check-release-identity.sh --acl-fixtures\n' >&2; exit 2; }
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
GH_AS="${ROOT}/scripts/deploy/gh-as.sh"
WORK="$(mktemp -d "${ROOT}/target/tmp/prd69-acl.XXXXXX")"
trap 'rm -rf -- "${WORK}"' EXIT
mkdir -p "${WORK}/bin" "${WORK}/home"
MARKER="${WORK}/called"
ARGS_LOG="${WORK}/arguments"
for role in read dispatch variable; do
  printf 'token-%s-canary\n' "${role}" > "${WORK}/${role}.token"
  chmod 0600 "${WORK}/${role}.token"
done
cat > "${WORK}/bin/gh" <<'SH'
#!/usr/bin/env bash
printf 'called\n' > "${FAKE_GH_MARKER:?required}"
printf '%s\n' "$@" > "${FAKE_GH_ARGS:?required}"
printf 'fake gh stdout\n'
printf 'fake gh stderr\n' >&2
exit "${FAKE_GH_RC:-0}"
SH
chmod 0755 "${WORK}/bin/gh"
export FAKE_GH_MARKER="${MARKER}" FAKE_GH_ARGS="${ARGS_LOG}"
FIXTURES=0

fail() {
  printf 'release identity fixture failed: %s\n' "$1" >&2
  exit 1
}

call() {
  local role="$1"
  shift
  local -a environment=(
    "PATH=${WORK}/bin:/usr/bin:/bin"
    "HOME=${WORK}/home"
    "FAKE_GH_MARKER=${FAKE_GH_MARKER}"
    "FAKE_GH_ARGS=${FAKE_GH_ARGS}"
  )
  case "${role}" in
    read) environment+=("ORION_RELEASE_READ_TOKEN_FD=3") ;;
    dispatch) environment+=("ORION_RELEASE_DISPATCH_TOKEN_FD=4") ;;
    variable) environment+=("ORION_RELEASE_VARIABLE_TOKEN_FD=5") ;;
  esac
  env -i "${environment[@]}" "${GH_AS}" "${role}" "$@"
}

run_case() {
  local expected="$1"
  shift
  FIXTURES=$((FIXTURES + 1))
  rm -f "${MARKER}" "${ARGS_LOG}"
  local rc=0 output=""
  set +e
  output="$("$@" 2>&1)"
  rc=$?
  set -e
  [[ "${rc}" == "${expected}" ]] || fail "unexpected exit ${rc}, expected ${expected}: $*"
  if [[ "${expected}" == "0" ]]; then
    [[ -f "${MARKER}" ]] || fail "valid call did not reach fake gh: $*"
  else
    [[ ! -e "${MARKER}" ]] || fail "rejected call reached fake gh: $*"
  fi
  [[ "${output}" != *token-read-canary* && "${output}" != *token-dispatch-canary* && "${output}" != *token-variable-canary* ]] || fail "token canary leaked: $*"
}

allow() {
  run_case 0 "$@"
}

reject() {
  run_case 2 "$@"
}

exec 3< "${WORK}/read.token"
exec 4< "${WORK}/dispatch.token"
exec 5< "${WORK}/variable.token"
SHA="0123456789abcdef0123456789abcdef01234567"
NAMES=(
  ORION_CANDIDATE_SHA OPERATIONS_SOURCE_SHA OPERATIONS_RELEASE_HEAD_SHA
  ORION_IMAGE_RESOLVER_TOOL_SHA ORION_OPERATIONS_RESOLVER_TOOL_SHA
  ORION_INSTALLER_BLOB_ID ORION_GH_AS_SHA ORION_CI_GREEN_SHA ORION_PIN_TOOL_SHA
)

reject call read
reject call unknown -- run list
reject call read run
reject call read -- variable set ORION_GH_AS_SHA --env production --body "${SHA}"
reject call dispatch -- variable get ORION_GH_AS_SHA --env production
reject call variable -- workflow dispatch release.yml --ref main -f candidate_sha="${SHA}"

allow call dispatch -- workflow dispatch release.yml --ref main -f candidate_sha="${SHA}"
for mode in core monitoring control backup final; do
  allow call dispatch -- workflow dispatch operations-release.yml --ref main -f mode="${mode}" -f deployment_source_sha="${SHA}"
done
reject call dispatch -- workflow dispatch other.yml --ref main -f candidate_sha="${SHA}"
reject call dispatch -- workflow dispatch release.yml --ref other -f candidate_sha="${SHA}"
reject call dispatch -- workflow dispatch release.yml --ref main -f candidate_sha=abc
reject call dispatch -- workflow dispatch release.yml --ref main -f candidate_sha="${SHA}" -f extra=value
reject call dispatch -- workflow dispatch operations-release.yml --ref main -f mode=other -f deployment_source_sha="${SHA}"
reject call dispatch -- workflow dispatch operations-release.yml --ref main -f deployment_source_sha="${SHA}" -f mode=core

for name in "${NAMES[@]}"; do
  allow call variable -- variable set "${name}" --env production --body "${SHA}"
  allow call read -- variable get "${name}" --env production
done
reject call variable -- variable set OTHER_SHA --env production --body "${SHA}"
reject call variable -- variable set ORION_GH_AS_SHA --env staging --body "${SHA}"
reject call variable -- variable set ORION_GH_AS_SHA --env production --body abc
reject call variable -- variable set ORION_GH_AS_SHA --env production --body "${SHA}" --hostname example.com
reject call read -- variable get ORION_GH_AS_SHA
reject call read -- variable get ORION_GH_AS_SHA --env staging
reject call read -- variable get ORION_GH_AS_SHA --env production --repo other/repository

allow call read -- run list
allow call read -- run list --branch main --event push --limit 2
reject call read -- run list --workflow other.yml
allow call read -- run watch 123 --exit-status --interval 20
reject call read -- run watch 123 --hostname example.com
reject call read -- run watch 123 --interval 0
allow call read -- run download 123 --name evidence --dir "${WORK}/download"
reject call read -- run download 123 --name .. --dir "${WORK}/download"
reject call read -- run download 123 --name evidence --dir relative
allow call read -- api --method GET "repos/gitmono-dev/orion2/actions/runs?head_sha=${SHA}&branch=main&event=push&per_page=2"
reject call read -- api --method POST "repos/gitmono-dev/orion2/actions/runs?head_sha=${SHA}&branch=main&event=push&per_page=2"
reject call read -- api --method GET "repos/other/repository/actions/runs?head_sha=${SHA}&branch=main&event=push&per_page=2"
reject call read -- api --method GET "repos/gitmono-dev/orion2/actions/runs?branch=main&event=push&per_page=2"
reject call read -- api --method GET "repos/gitmono-dev/orion2/actions/runs?head_sha=${SHA}&branch=main&event=push&per_page=2&page=2"
reject call read -- api --method GET "repos/gitmono-dev/orion2/actions/runs?head_sha=${SHA}&branch=main&event=push&per_page=2" -f head_sha="${SHA}"
reject call read -- api --method GET "repos/gitmono-dev/orion2/actions/runs?head_sha=${SHA}&branch=main&event=push&per_page=2" --raw-field head_sha="${SHA}"
reject call read -- api --method GET "repos/gitmono-dev/orion2/actions/runs?head_sha=${SHA}&branch=main&event=push&per_page=2" --repo other/repository
reject call read -- api --method GET "repos/gitmono-dev/orion2/actions/runs?head_sha=${SHA}&branch=main&event=push&per_page=2" --hostname example.com
reject call read -- api graphql
reject call read -- extension list
reject call read -- alias list

(( FIXTURES > 0 )) || fail "no ACL fixtures were executed"
printf 'release identity ACL fixtures ok: %d\n' "${FIXTURES}"
