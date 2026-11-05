#!/usr/bin/env bash
set -euo pipefail
umask 077

MODE="${1:-}"
[[ "${MODE}" == "--acl-fixtures" || "${MODE}" == "--credential-fixtures" || "${MODE}" == "--sequential-fixtures" || "${MODE}" == "--source-rejection-fixtures" ]] || { printf 'usage: check-release-identity.sh --acl-fixtures|--credential-fixtures|--sequential-fixtures|--source-rejection-fixtures\n' >&2; exit 2; }
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
GH_AS="${ROOT}/scripts/deploy/gh-as.sh"
WORK="$(mktemp -d "${ROOT}/target/tmp/prd87-identity.XXXXXX")"
CHILD_PID=""
cleanup() {
  if [[ -n "${CHILD_PID}" ]]; then
    kill -TERM "${CHILD_PID}" 2>/dev/null || true
    wait "${CHILD_PID}" 2>/dev/null || true
  fi
  rm -rf -- "${WORK}"
}
trap cleanup EXIT
mkdir -p "${WORK}/bin" "${WORK}/probe/bin" "${WORK}/home" "${WORK}/tmp"
MARKER="${WORK}/called"
ARGS_LOG="${WORK}/arguments"
CONTEXT_LOG="${WORK}/context"
TOKEN_READ_MARKER="${WORK}/token-read"
PREAD_LOG="${WORK}/pread-arguments"
SEQUENCE_LOG="${WORK}/sequence"
for role in read dispatch variable; do
  printf 'token-%s-canary\n' "${role}" > "${WORK}/${role}.token"
  chmod 0600 "${WORK}/${role}.token"
done
cat > "${WORK}/bin/gh" <<'SH'
#!/usr/bin/env bash
set -euo pipefail
IFS= read -r expected_token < "${FAKE_GH_EXPECTED_TOKEN_FILE:?required}"
[[ -n "${GH_TOKEN:-}" && "${GH_TOKEN}" == "${expected_token}" ]] || exit 71
[[ "${GH_REPO:-}" == "gitmono-dev/orion2" && "${GH_HOST:-}" == "github.com" ]] || exit 72
prefix="${TMPDIR:?required}/orion2-gh-as-${FAKE_GH_ROLE:?required}-"
config_id="${GH_CONFIG_DIR#"${prefix}"}"
[[ "${config_id}" != "${GH_CONFIG_DIR}" && "${config_id}" =~ ^[1-9][0-9]*$ ]] || exit 73
[[ -d "${GH_CONFIG_DIR}" && ! -L "${GH_CONFIG_DIR}" ]] || exit 74
[[ "$(stat -c '%u|%a' "${GH_CONFIG_DIR}")" == "$(id -u)|700" ]] || exit 75
for argument in "$@"; do
  [[ "${argument}" != *"${expected_token}"* ]] || exit 76
done
printf 'called\n' > "${FAKE_GH_MARKER:?required}"
printf '%s\n' "$@" > "${FAKE_GH_ARGS:?required}"
printf '%s|%s|%s|%s|%s\n' "${FAKE_GH_ROLE}" "${GH_REPO}" "${GH_HOST}" "$$" "${GH_CONFIG_DIR}" > "${FAKE_GH_CONTEXT:?required}"
if [[ "${FAKE_GH_SIGNAL_TEST:-0}" == "1" ]]; then
  exec /usr/bin/python3 -c 'import os
import pathlib
import signal
signal.signal(signal.SIGTERM, lambda signum, frame: (_ for _ in ()).throw(SystemExit(143)))
pathlib.Path(os.environ["FAKE_GH_PID_FILE"]).write_text(str(os.getpid()), encoding="utf-8")
pathlib.Path(os.environ["FAKE_GH_READY_FILE"]).write_text("ready", encoding="utf-8")
signal.pause()'
fi
printf '%s\n' "${FAKE_GH_STDOUT:-fake gh stdout}"
printf '%s\n' "${FAKE_GH_STDERR:-fake gh stderr}" >&2
exit "${FAKE_GH_RC:-0}"
SH
cat > "${WORK}/probe/bin/python3" <<'SH'
#!/usr/bin/env bash
: > "${FAKE_PREAD_MARKER:?required}"
printf '%s\n' "$@" > "${FAKE_PREAD_LOG:?required}"
exec /usr/bin/python3 "$@"
SH
cat > "${WORK}/probe/bin/stat" <<'SH'
#!/usr/bin/env bash
if [[ -n "${FAKE_STAT_OWNER:-}" || -n "${FAKE_STAT_MODE:-}" ]]; then
  printf 'regular file|%s|%s\n' "${FAKE_STAT_OWNER:-$(id -u)}" "${FAKE_STAT_MODE:-600}"
else
  exec /usr/bin/stat "$@"
fi
SH
chmod 0755 "${WORK}/bin/gh" "${WORK}/probe/bin/python3" "${WORK}/probe/bin/stat"
export FAKE_GH_MARKER="${MARKER}" FAKE_GH_ARGS="${ARGS_LOG}"
FIXTURES=0
SEQUENCE_STEPS=0

fail() {
  printf 'release identity fixture failed: %s\n' "$1" >&2
  exit 1
}

call() {
  local role="$1"
  shift
  local name fd_name="" fd_number=""
  local -a environment=(
    "PATH=${WORK}/probe/bin:${WORK}/bin:/usr/bin:/bin"
    "HOME=${WORK}/home"
    "TMPDIR=${WORK}/tmp"
    "FAKE_GH_MARKER=${FAKE_GH_MARKER}"
    "FAKE_GH_ARGS=${FAKE_GH_ARGS}"
    "FAKE_GH_CONTEXT=${CONTEXT_LOG}"
    "FAKE_GH_ROLE=${role}"
    "FAKE_GH_EXPECTED_TOKEN_FILE=${WORK}/${role}.token"
    "FAKE_PREAD_MARKER=${TOKEN_READ_MARKER}"
    "FAKE_PREAD_LOG=${PREAD_LOG}"
  )
  for name in GH_TOKEN GITHUB_TOKEN GH_REPO GH_HOST GH_CONFIG_DIR \
    ORION_RELEASE_READ_TOKEN_FD ORION_RELEASE_DISPATCH_TOKEN_FD ORION_RELEASE_VARIABLE_TOKEN_FD \
    FAKE_GH_RC FAKE_GH_SIGNAL_TEST FAKE_GH_PID_FILE FAKE_GH_READY_FILE \
    FAKE_GH_STDOUT FAKE_GH_STDERR FAKE_STAT_OWNER FAKE_STAT_MODE; do
    [[ -v ${name} ]] && environment+=("${name}=${!name}")
  done
  case "${role}" in
    read) fd_name=ORION_RELEASE_READ_TOKEN_FD; fd_number=3 ;;
    dispatch) fd_name=ORION_RELEASE_DISPATCH_TOKEN_FD; fd_number=4 ;;
    variable) fd_name=ORION_RELEASE_VARIABLE_TOKEN_FD; fd_number=5 ;;
  esac
  if [[ -n "${fd_name}" && ! -v ${fd_name} ]]; then
    environment+=("${fd_name}=${fd_number}")
  fi
  if [[ -n "${GH_AS_OPEN_SYMLINK:-}" ]]; then
    python3 -c 'import os
import sys
descriptor = os.open(sys.argv[1], os.O_PATH | os.O_NOFOLLOW)
os.dup2(descriptor, int(sys.argv[2]))
os.execv("/usr/bin/env", sys.argv[3:])' "${GH_AS_OPEN_SYMLINK}" "${fd_number}" env -i "${environment[@]}" "${GH_AS}" "${role}" "$@"
  elif [[ "${GH_AS_EXEC_CALL:-0}" == "1" ]]; then
    exec env -i "${environment[@]}" "${GH_AS}" "${role}" "$@"
  else
    env -i "${environment[@]}" "${GH_AS}" "${role}" "$@"
  fi
}

assert_no_canaries() {
  local file evidence canary
  for file in "${WORK}/stdout" "${WORK}/stderr" "${MARKER}" "${ARGS_LOG}" "${CONTEXT_LOG}" "${PREAD_LOG}" "${SEQUENCE_LOG}"; do
    [[ -e "${file}" ]] || continue
    evidence="$(<"${file}")"
    for canary in token-read-canary token-dispatch-canary token-variable-canary; do
      [[ "${evidence}" != *"${canary}"* ]] || fail "token canary leaked to ${file}: $1"
    done
  done
}

run_case() {
  local expected="$1"
  shift
  local reaches_gh="${allow_gh:-0}"
  FIXTURES=$((FIXTURES + 1))
  rm -f "${MARKER}" "${ARGS_LOG}" "${CONTEXT_LOG}" "${TOKEN_READ_MARKER}" "${PREAD_LOG}" "${WORK}/stdout" "${WORK}/stderr"
  local rc=0
  set +e
  "$@" > "${WORK}/stdout" 2> "${WORK}/stderr"
  rc=$?
  set -e
  [[ "${rc}" == "${expected}" ]] || fail "unexpected exit ${rc}, expected ${expected}: $*"
  if [[ "${expected}" == "0" || "${reaches_gh}" == "1" ]]; then
    [[ -f "${MARKER}" && -f "${TOKEN_READ_MARKER}" && -f "${PREAD_LOG}" ]] || fail "valid call did not pread its token and reach fake gh: $*"
  else
    [[ ! -e "${MARKER}" && ! -e "${TOKEN_READ_MARKER}" && ! -e "${PREAD_LOG}" ]] || fail "rejected call read a token or reached fake gh: $*"
  fi
  assert_no_canaries "$*"
}

allow() {
  run_case 0 "$@"
}

allow_exit() {
  allow_gh=1 run_case "$@"
}

reject() {
  run_case 2 "$@"
}

record_step() {
  local expected_role="$1" expected_fd="$2" label="$3"
  shift 3
  local actual_role actual_repo actual_host actual_pid actual_config
  IFS='|' read -r actual_role actual_repo actual_host actual_pid actual_config < "${CONTEXT_LOG}"
  [[ "${actual_role}" == "${expected_role}" ]] || fail "wrong role for ${label}: ${actual_role}"
  printf '%s\n' "$@" > "${WORK}/expected-arguments"
  cmp -s "${WORK}/expected-arguments" "${ARGS_LOG}" || fail "wrong gh arguments for ${label}"
  printf '%s\n' "${ROOT}/scripts/deploy/pread-token.py" --fd "${expected_fd}" > "${WORK}/expected-pread"
  cmp -s "${WORK}/expected-pread" "${PREAD_LOG}" || fail "wrong pread descriptor for ${label}"
  python3 -c 'import os
import sys
descriptor = int(sys.argv[1])
if os.lseek(descriptor, 0, os.SEEK_CUR) != os.fstat(descriptor).st_size:
    raise SystemExit("pread advanced a shared descriptor offset")' "${expected_fd}" || fail "shared offset changed for ${label}"
  printf '%s|%s\n' "${label}" "${actual_role}" >> "${SEQUENCE_LOG}"
  SEQUENCE_STEPS=$((SEQUENCE_STEPS + 1))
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

if [[ "${MODE}" == "--acl-fixtures" ]]; then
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
exit 0
fi

if [[ "${MODE}" == "--credential-fixtures" ]]; then
for role in read dispatch variable; do
  case "${role}" in
    read) arguments=(-- run list) ;;
    dispatch) arguments=(-- workflow dispatch release.yml --ref main -f candidate_sha="${SHA}") ;;
    variable) arguments=(-- variable set ORION_GH_AS_SHA --env production --body "${SHA}") ;;
  esac
  FAKE_GH_STDOUT="stdout-${role}" FAKE_GH_STDERR="stderr-${role}" allow call "${role}" "${arguments[@]}"
  [[ "$(<"${WORK}/stdout")" == "stdout-${role}" && "$(<"${WORK}/stderr")" == "stderr-${role}" ]] || fail "unexpected role output: ${role}"
  IFS='|' read -r actual_role actual_repo actual_host actual_pid actual_config < "${CONTEXT_LOG}"
  [[ "${actual_role}" == "${role}" && "${actual_repo}" == "gitmono-dev/orion2" && "${actual_host}" == "github.com" ]] || fail "wrong child context: ${role}"
  [[ "${actual_pid}" =~ ^[1-9][0-9]*$ && "${actual_config}" == "${WORK}/tmp/orion2-gh-as-${role}-${actual_pid}" ]] || fail "shared or invalid config: ${role}"
done
reject call read -- workflow dispatch release.yml --ref main -f candidate_sha="${SHA}"
reject call read -- variable set ORION_GH_AS_SHA --env production --body "${SHA}"
reject call dispatch -- variable set ORION_GH_AS_SHA --env production --body "${SHA}"
reject call dispatch -- run list
reject call variable -- workflow dispatch release.yml --ref main -f candidate_sha="${SHA}"
reject call variable -- run list
ORION_RELEASE_READ_TOKEN_FD= reject call read -- run list
ORION_RELEASE_READ_TOKEN_FD=9 reject call read -- run list
ORION_RELEASE_DISPATCH_TOKEN_FD=3 ORION_RELEASE_READ_TOKEN_FD=3 reject call dispatch -- workflow dispatch release.yml --ref main -f candidate_sha="${SHA}"
ORION_RELEASE_READ_TOKEN_FD=3 ORION_RELEASE_DISPATCH_TOKEN_FD=4 ORION_RELEASE_VARIABLE_TOKEN_FD=5 reject call read -- run list
ORION_RELEASE_READ_TOKEN_FD=abc reject call read -- run list
ORION_RELEASE_READ_TOKEN_FD=-1 reject call read -- run list
ORION_RELEASE_READ_TOKEN_FD=2 reject call read -- run list
exec 6< "${WORK}/tmp"
ORION_RELEASE_READ_TOKEN_FD=6 reject call read -- run list
exec 6<&-
mkfifo "${WORK}/fifo"
exec 7<> "${WORK}/fifo"
ORION_RELEASE_READ_TOKEN_FD=7 reject call read -- run list
exec 7<&-
FAKE_STAT_OWNER=$(( $(id -u) + 1 )) reject call read -- run list
FAKE_STAT_MODE=640 reject call read -- run list
for name in GH_TOKEN GITHUB_TOKEN GH_REPO GH_HOST GH_CONFIG_DIR; do
  printf -v "${name}" '%s' 'untrusted-inherited-value'
  reject call read -- run list
  unset "${name}"
done
chmod 0400 "${WORK}/read.token"
allow call read -- run list
chmod 0600 "${WORK}/read.token"
call_without_remote() {
  (cd "${WORK}" && call "$@")
}
allow call_without_remote read -- run list
allow call read -- api --method GET "repos/gitmono-dev/orion2/actions/runs?head_sha=${SHA}&branch=main&event=push&per_page=2"
printf '%s\n' api --method GET "repos/gitmono-dev/orion2/actions/runs?head_sha=${SHA}&branch=main&event=push&per_page=2" > "${WORK}/expected-arguments"
cmp -s "${WORK}/expected-arguments" "${ARGS_LOG}" || fail "exec gh changed argument boundaries or contents"
FAKE_GH_RC=37 allow_exit 37 call read -- run watch 987 --exit-status --interval 7
rm -f "${MARKER}" "${ARGS_LOG}" "${CONTEXT_LOG}" "${TOKEN_READ_MARKER}" "${WORK}/stdout" "${WORK}/stderr" "${WORK}/pid" "${WORK}/ready"
FIXTURES=$((FIXTURES + 1))
(
  GH_AS_EXEC_CALL=1 FAKE_GH_SIGNAL_TEST=1 FAKE_GH_PID_FILE="${WORK}/pid" FAKE_GH_READY_FILE="${WORK}/ready" \
    call read -- run watch 987 --exit-status --interval 7
) > "${WORK}/stdout" 2> "${WORK}/stderr" &
CHILD_PID=$!
for ((attempt = 0; attempt < 150; attempt++)); do
  [[ -f "${WORK}/ready" ]] && break
  kill -0 "${CHILD_PID}" 2>/dev/null || fail "signal fixture exited before becoming ready"
  sleep 0.02
done
[[ -f "${WORK}/ready" && -f "${WORK}/pid" ]] || fail "signal fixture did not become ready"
signal_pid="$(<"${WORK}/pid")"
[[ "${signal_pid}" == "${CHILD_PID}" ]] || fail "exec left a wrapper process between the caller and gh"
kill -TERM "${CHILD_PID}"
set +e
wait "${CHILD_PID}"
rc=$?
set -e
CHILD_PID=""
[[ "${rc}" == "143" ]] || fail "signal fixture returned ${rc} instead of 143"
[[ -f "${MARKER}" && -f "${TOKEN_READ_MARKER}" ]] || fail "signal fixture did not reach fake gh"
assert_no_canaries "signal delivery"
gh_as_snapshot="$(<"${GH_AS}")"
[[ "${gh_as_snapshot}" == *'exec gh "$@"'* ]] || fail "gh-as does not exec the original argument vector"
[[ "${gh_as_snapshot}" != *'set -x'* && "${gh_as_snapshot}" != *'set -ex'* && "${gh_as_snapshot}" != *'export -p'* && "${gh_as_snapshot}" != *'printenv'* ]] || fail "gh-as exposes its execution or environment"
FIXTURES=$((FIXTURES + 1))
(( FIXTURES > 0 )) || fail "no credential fixtures were executed"
printf 'release identity credential fixtures ok: %d\n' "${FIXTURES}"
exit 0
fi

if [[ "${MODE}" == "--sequential-fixtures" ]]; then
rm -f "${SEQUENCE_LOG}"
for role in read dispatch variable; do
  IFS='|' read -r kind owner mode < <(stat -Lc '%F|%u|%a' "${WORK}/${role}.token")
  [[ "${kind}" == "regular file" && "${owner}" == "$(id -u)" && "${mode}" == "600" ]] || fail "unsealed sequential token file: ${role}"
done
python3 -c 'import os
import sys
for value in sys.argv[1:]:
    descriptor = int(value)
    os.lseek(descriptor, os.fstat(descriptor).st_size, os.SEEK_SET)' 3 4 5
ENDPOINT="repos/gitmono-dev/orion2/actions/runs?head_sha=${SHA}&branch=main&event=push&per_page=2"
allow call read -- api --method GET "${ENDPOINT}"
record_step read 3 check-ci api --method GET "${ENDPOINT}"
allow call variable -- variable set ORION_GH_AS_SHA --env production --body "${SHA}"
record_step variable 5 variable-set variable set ORION_GH_AS_SHA --env production --body "${SHA}"
allow call read -- variable get ORION_GH_AS_SHA --env production
record_step read 3 variable-get variable get ORION_GH_AS_SHA --env production
allow call read -- api --method GET "${ENDPOINT}"
record_step read 3 resolve api --method GET "${ENDPOINT}"
allow call read -- run watch 456 --exit-status --interval 9
record_step read 3 watch run watch 456 --exit-status --interval 9
allow call read -- api --method GET "${ENDPOINT}"
record_step read 3 resolve api --method GET "${ENDPOINT}"
allow call read -- run download 456 --name evidence --dir "${WORK}/download"
record_step read 3 download run download 456 --name evidence --dir "${WORK}/download"
printf '%s\n' 'check-ci|read' 'variable-set|variable' 'variable-get|read' 'resolve|read' 'watch|read' 'resolve|read' 'download|read' > "${WORK}/expected-sequence"
cmp -s "${WORK}/expected-sequence" "${SEQUENCE_LOG}" || fail "sequential command roles or order changed"
python3 -c 'import os
import sys
for value in sys.argv[1:]:
    descriptor = int(value)
    if os.lseek(descriptor, 0, os.SEEK_CUR) != os.fstat(descriptor).st_size:
        raise SystemExit("pread advanced a shared descriptor offset")' 3 4 5
(( SEQUENCE_STEPS == 7 && FIXTURES == 7 )) || fail "sequential fixtures were skipped"
assert_no_canaries "sequential fixtures"
printf 'release identity sequential fixtures ok: %d\n' "${SEQUENCE_STEPS}"
exit 0
fi

declare -A REJECTIONS=( [unsealed]=0 [pipe]=0 [symlink]=0 [directory]=0 [ambient]=0 )
reject_source() {
  local category="$1"
  shift
  reject "$@"
  REJECTIONS[${category}]=$(( ${REJECTIONS[${category}]} + 1 ))
}
chmod 0640 "${WORK}/read.token"
reject_source unsealed call read -- run list
chmod 0600 "${WORK}/read.token"
FAKE_STAT_OWNER=$(( $(id -u) + 1 )) reject_source unsealed call read -- run list
mkfifo "${WORK}/fifo"
exec 6<> "${WORK}/fifo"
ORION_RELEASE_READ_TOKEN_FD=6 reject_source pipe call read -- run list
exec 6<&-
ln -s -- "${WORK}/read.token" "${WORK}/read-link"
GH_AS_OPEN_SYMLINK="${WORK}/read-link" reject_source symlink call read -- run list
exec 6< "${WORK}/tmp"
ORION_RELEASE_READ_TOKEN_FD=6 reject_source directory call read -- run list
exec 6<&-
for name in GH_TOKEN GITHUB_TOKEN GH_REPO GH_HOST GH_CONFIG_DIR; do
  printf -v "${name}" '%s' 'untrusted-inherited-value'
  reject_source ambient call read -- run list
  unset "${name}"
done
for category in unsealed pipe symlink directory ambient; do
  (( ${REJECTIONS[${category}]} > 0 )) || fail "missing source rejection fixture: ${category}"
done
(( FIXTURES == 10 )) || fail "unexpected source rejection fixture count: ${FIXTURES}"
printf 'release identity source rejection fixtures ok: %d (unsealed=%d pipe=%d symlink=%d directory=%d ambient=%d)\n' \
  "${FIXTURES}" "${REJECTIONS[unsealed]}" "${REJECTIONS[pipe]}" "${REJECTIONS[symlink]}" "${REJECTIONS[directory]}" "${REJECTIONS[ambient]}"
