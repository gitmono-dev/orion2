#!/usr/bin/env bash
# Offline fixtures for the release resolvers.
#   --image-selection  unique image release run selection (resolve-image-release.sh)
#   --image-wait       bounded waits for that run: queued and in_progress, counted
#                      apart, and the other statuses
#   --image-state      completed/success revalidation of that run
#   --image            all image resolver fixture sets
# The fixtures execute the real resolver and the real gh-as.sh with stub gh,
# sleep, timeout and rm commands, fake token files and recorded (not elapsed)
# waits, inside a private directory under TMPDIR. They never contact GitHub,
# never read a real credential and write nothing under this checkout.
set -euo pipefail
umask 077
IFS=$' \t\n'
unset CDPATH
# The checker's own patterns and commands use the C locale; each fixture sets
# its own environment.
export LC_ALL=C

SCRIPT_DIR="$(cd -P -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)"

# A declaration keyword on the same line as a command substitution hides the
# substitution's exit status; the resolver also exports nothing.
HIDDEN_STATUS_PATTERN='^[[:space:]]*(export|local|declare|readonly|typeset)([[:space:]].*)?(\$\(|`)'
EXPORT_PATTERN='^[[:space:]]*(export|(declare|typeset|local)[[:space:]]+-[[:alpha:]]*x)([[:space:]]|$)'

usage() {
  printf 'usage: check-release-resolvers.sh --image-selection | --image-wait | --image-state | --image\n' >&2
  exit 2
}

fixture_failed() {
  printf 'release resolver fixture failed: %s\n' "$1" >&2
  exit 1
}

# Credentials the caller holds are not passed on: role descriptors are closed
# and role and GitHub CLI variables unset before any fixture runs.
release_inherited_roles() {
  local name value
  for name in ORION_RELEASE_READ_TOKEN_FD ORION_RELEASE_DISPATCH_TOKEN_FD ORION_RELEASE_VARIABLE_TOKEN_FD; do
    if [[ -v ${name} ]]; then
      value="${!name}"
      if [[ "${value}" =~ ^[1-9][0-9]{0,8}$ ]] && (( value >= 3 )); then
        exec {value}<&-
      fi
      unset "${name}"
    fi
  done
  for name in GITHUB_TOKEN GITHUB_ENTERPRISE_TOKEN ${!GH_*}; do
    unset "${name}"
  done
}

# The static patterns must catch every declaration form that hides a status.
static_self_test() {
  local dir="$1" form n=0
  local -a forms=(
    'local x="$(true)"'
    'local x=$(true)'
    'export X="$(true)"'
    'local a=1 b="$(true)"'
    'declare -r y="${z}" w=$(true)'
    'readonly r=`true`'
    'local -a arr=($(true))'
    'typeset t="$( true )"'
  )
  for form in "${forms[@]}"; do
    n=$((n + 1))
    printf '%s\n' "${form}" > "${dir}/form-${n}"
    grep -qE "${HIDDEN_STATUS_PATTERN}" "${dir}/form-${n}" || fixture_failed "static check misses: ${form}"
  done
  printf '%s\n' 'x="$(true)"' 'export x' '# local y="$(true)"' > "${dir}/form-plain"
  if grep -qE "${HIDDEN_STATUS_PATTERN}" "${dir}/form-plain"; then
    fixture_failed "static check rejects a plain assignment"
  fi
  for form in 'export x' 'declare -x x=1' 'typeset -rx x=1' 'local -x x'; do
    printf '%s\n' "${form}" > "${dir}/form-export"
    grep -qE "${EXPORT_PATTERN}" "${dir}/form-export" || fixture_failed "export check misses: ${form}"
  done
}

static_checks() {
  local resolver="$1" file first
  for file in "${resolver}" "${SCRIPT_DIR}/check-release-resolvers.sh" "${SCRIPT_DIR}/gh-as.sh"; do
    bash -n "${file}" || fixture_failed "syntax error in ${file##*/}"
  done
  for file in "${resolver}" "${SCRIPT_DIR}/check-release-resolvers.sh"; do
    if grep -nE "${HIDDEN_STATUS_PATTERN}" "${file}" >&2; then
      fixture_failed "assignment hides a command status in ${file##*/}"
    fi
  done
  if grep -nE "${EXPORT_PATTERN}" "${resolver}" >&2; then
    fixture_failed "the resolver exports a variable"
  fi
  # There is no record-file mode, so the resolver names no such file.
  if grep -nE '/etc/|\.json' "${resolver}" >&2; then
    fixture_failed "the resolver refers to a record file"
  fi
  # Release cards execute the resolver directly, and it executes gh-as.sh. Its
  # interpreter line starts bash in privileged mode.
  [[ -x "${resolver}" && -x "${SCRIPT_DIR}/gh-as.sh" ]] || fixture_failed "resolver or gh-as.sh is not executable"
  IFS= read -r first < "${resolver}"
  [[ "${first}" == '#!/usr/bin/env -S bash -p' ]] || fixture_failed "resolver interpreter line"
}

write_image_stubs() {
  local bin="$1"
  mkdir -p "${bin}"
  # GitHub stand-in: accepts only the two read calls the resolver may make and
  # answers from the case directory. Any other call is recorded and fails.
  cat > "${bin}/gh" <<'SH'
#!/usr/bin/env bash
set -euo pipefail
c="${FIXTURE_CASE:?}"
reject() {
  printf 'gh %s\n' "$1" >> "${c}/rejects"
  exit 95
}
# Only whether the token matched is recorded, never its value.
[[ "${GH_TOKEN:-}" == fixture-read-token ]] || reject token
[[ "${GH_REPO:-}" == gitmono-dev/orion2 && "${GH_HOST:-}" == github.com ]] || reject target
# gh-as places its configuration directory in the resolver's private directory.
private="$(dirname -- "${GH_CONFIG_DIR:-/}")"
[[ "$(dirname -- "${private}")" == "${FIXTURE_TMP_PARENT:-${c}/tmp}" ]] || reject private-parent
[[ "${private##*/}" == orion2-image-resolver.* && "${GH_CONFIG_DIR##*/}" == orion2-gh-as-read-* ]] || reject private-name
[[ -d "${private}" && ! -L "${private}" && -d "${GH_CONFIG_DIR}" ]] || reject private-type
[[ "$(stat -c '%a' -- "${private}")" == 700 ]] || reject private-mode
printf '%s\n' "${private}" >> "${c}/private-dirs"
# Only the read descriptor reaches the child.
[[ -e "/proc/self/fd/${FIXTURE_READ_FD}" ]] || reject read-descriptor
for fd in ${FIXTURE_CLOSED_FDS}; do
  [[ ! -e "/proc/self/fd/${fd}" ]] || reject "open-descriptor-${fd}"
done
[[ -z "${ORION_RELEASE_DISPATCH_TOKEN_FD+x}" && -z "${ORION_RELEASE_VARIABLE_TOKEN_FD+x}" ]] || reject other-role-variable
printf '%s\n' "$*" >> "${c}/gh-calls"
case "$*" in
  "variable get ORION_CANDIDATE_SHA --env production")
    if [[ -e "${c}/env.hang" ]]; then
      exec "${FIXTURE_REAL_SLEEP}" 60
    fi
    if [[ -e "${c}/env.rc" ]]; then
      printf 'gh: stub failure canary\n' >&2
      exit "$(<"${c}/env.rc")"
    fi
    cat -- "${c}/env"
    ;;
  "run list")
    n="$(grep -c '^run list$' "${c}/gh-calls")"
    f="${c}/list.${n}"
    if [[ ! -e "${f}" ]]; then
      f="${c}/list.default"
    fi
    if [[ -e "${c}/list.${n}.hang" ]]; then
      exec "${FIXTURE_REAL_SLEEP}" 60
    fi
    if [[ -e "${c}/list.${n}.stubborn" ]]; then
      trap '' TERM
      exec "${FIXTURE_REAL_SLEEP}" 60
    fi
    if [[ -e "${c}/list.${n}.groupterm" ]]; then
      # A TERM sent to the whole process group during this call.
      t="$(awk '{print $4}' "/proc/${PPID}/stat")"
      [[ "$(tr '\0' ' ' < "/proc/${t}/cmdline")" == *"/resolve-image-release.sh "* ]] || reject term-target
      kill -TERM "${t}"
      kill -TERM "$$"
    fi
    if [[ -e "${c}/list.${n}.term" ]]; then
      # Signal the resolver (timeout's parent) during this call with the signal
      # the marker names, then write into the configuration directory after
      # the resolver would have exited had it not waited for the call.
      sig="$(<"${c}/list.${n}.term")"
      t="$(awk '{print $4}' "/proc/${PPID}/stat")"
      [[ "$(tr '\0' ' ' < "/proc/${t}/cmdline")" == *"/resolve-image-release.sh "* ]] || reject term-target
      kill -s "${sig}" "${t}"
      "${FIXTURE_REAL_SLEEP}" 1
      mkdir -p -- "${GH_CONFIG_DIR}"
      : > "${GH_CONFIG_DIR}/late-write"
      : > "${c}/term-call-done"
    fi
    cat -- "${f}"
    if [[ -e "${c}/list.${n}.rc" ]]; then
      printf 'gh: stub failure canary\n' >&2
      exit "$(<"${c}/list.${n}.rc")"
    fi
    ;;
  *)
    reject "call $*"
    ;;
esac
SH
  # Waits are recorded in the trace instead of elapsing. FIXTURE_TERM_AT_SLEEP=k
  # sends TERM to the resolver during its k-th wait.
  cat > "${bin}/sleep" <<'SH'
#!/usr/bin/env bash
set -euo pipefail
c="${FIXTURE_CASE:?}"
printf 'sleep %s\n' "$*" >> "${c}/trace"
for fd in ${FIXTURE_CLOSED_FDS}; do
  if [[ -e "/proc/self/fd/${fd}" ]]; then
    printf 'sleep open-descriptor-%s\n' "${fd}" >> "${c}/rejects"
    exit 93
  fi
done
waits="$(grep -c '^sleep ' "${c}/trace")"
if (( waits == ${FIXTURE_TERM_AT_SLEEP:-0} )); then
  kill -TERM "${PPID}"
fi
# A TERM sent to the whole process group also stops this wait.
if (( waits == ${FIXTURE_GROUP_TERM_AT_SLEEP:-0} )); then
  kill -TERM "${PPID}"
  kill -TERM "$$"
fi
if (( waits == ${FIXTURE_SLEEP_FAIL_AT:-0} )); then
  printf 'sleep: stub failure canary\n' >&2
  exit 1
fi
SH
  # Accept only the resolver's bounded read-role call and gh-as's token read.
  # FIXTURE_CALL_LIMIT shortens the enforced limit for hanging calls; the
  # resolver must still pass exactly --signal=TERM --kill-after=5s 30s.
  cat > "${bin}/timeout" <<'SH'
#!/usr/bin/env bash
set -euo pipefail
c="${FIXTURE_CASE:?}"
if [[ "$#" -ge 6 && "$1" == --signal=TERM && "$2" == --kill-after=5s && "$3" == 30s && "$4" == "${FIXTURE_GH_AS}" && "$5" == read && "$6" == -- ]]; then
  printf 'gh-as %s\n' "${*:7}" >> "${c}/trace"
  if [[ -n "${FIXTURE_CALL_LIMIT:-}" ]]; then
    exec "${FIXTURE_REAL_TIMEOUT}" --signal=TERM --kill-after=1s "${FIXTURE_CALL_LIMIT}" "${@:4}"
  fi
  exec "${FIXTURE_REAL_TIMEOUT}" "$@"
fi
if [[ "$#" -eq 5 && "$1" == 5 && "$2" == python3 && "$3" == "${FIXTURE_PREAD}" && "$4" == --fd && "$5" == "${FIXTURE_READ_FD}" ]]; then
  printf 'pread\n' >> "${c}/trace"
  exec "${FIXTURE_REAL_TIMEOUT}" "$@"
fi
printf 'timeout %s\n' "$*" >> "${c}/rejects"
exit 97
SH
  # FIXTURE_RM_FAIL makes the resolver's cleanup fail.
  cat > "${bin}/rm" <<'SH'
#!/usr/bin/env bash
set -euo pipefail
if [[ -n "${FIXTURE_RM_FAIL:-}" ]]; then
  printf 'rm %s\n' "$*" >> "${FIXTURE_CASE:?}/rm-calls"
  printf 'rm: stub failure canary\n' >&2
  exit 1
fi
exec "${FIXTURE_REAL_RM:?}" "$@"
SH
  chmod 0755 "${bin}/gh" "${bin}/sleep" "${bin}/timeout" "${bin}/rm"
}

# image_fixtures <selection|wait|state>: the shared setup, helpers and stubs, then
# that set's cases. The case functions run inside it and use its variables;
# each declares its own counters.
image_fixtures() {
  local mode="$1" work_name work resolver bash_bin real_timeout real_sleep real_rm fixture_path tool
  local rfd dfd vfd sfd ofd mfd nfd closed_fd fd
  local C H O WF TITLE case_dir case_seq=0 name line i
  local -a LINES=() FILLER=() A=() A_STATE=() bad_args=() fixture_fds=() token_fds=()
  case "${mode}" in
    selection) work_name=prd72-image-selection ;;
    wait) work_name=prd81-image-wait ;;
    state) work_name=prd76-image-state ;;
    *) fixture_failed "unknown fixture set ${mode}" ;;
  esac
  resolver="${SCRIPT_DIR}/resolve-image-release.sh"
  for tool in resolve-image-release.sh gh-as.sh pread-token.py check-release-resolvers.sh; do
    [[ -f "${SCRIPT_DIR}/${tool}" && ! -L "${SCRIPT_DIR}/${tool}" ]] || fixture_failed "missing ${tool}"
  done
  release_inherited_roles
  work="$(mktemp -d "${TMPDIR:-/tmp}/orion2-${work_name}.XXXXXXXX")"
  FIXTURE_WORK="${work}"
  trap 'rm -rf -- "${FIXTURE_WORK}"' EXIT
  work="$(cd -P -- "${work}" && pwd -P)"
  static_self_test "${work}"
  static_checks "${resolver}"
  bash_bin="$(command -v bash)"
  real_timeout="$(command -v timeout)"
  real_sleep="$(command -v sleep)"
  real_rm="$(command -v rm)"
  write_image_stubs "${work}/bin"
  fixture_path="${work}/bin:/usr/bin:/bin"
  # The real gh must be unreachable: the stubs come first on the fixture PATH.
  line="$(env -i PATH="${fixture_path}" "${bash_bin}" -c 'command -v gh sleep timeout rm')"
  [[ "${line}" == "${work}/bin/gh"$'\n'"${work}/bin/sleep"$'\n'"${work}/bin/timeout"$'\n'"${work}/bin/rm" ]] || fixture_failed "stub commands are not first on PATH"
  # A startup file that prints a line if any shell reads it.
  printf 'printf "startup file read\\n" >&2\n' > "${work}/startup-file"

  # Fake token files; their contents only select the stub's read role.
  printf 'fixture-read-token' > "${work}/read-token"
  printf 'fixture-dispatch-token' > "${work}/dispatch-token"
  printf 'fixture-variable-token' > "${work}/variable-token"
  printf 'fixture-read-token' > "${work}/read-token-0400"
  printf 'fixture-read-token' > "${work}/read-token-0644"
  chmod 0600 "${work}/read-token" "${work}/dispatch-token" "${work}/variable-token"
  chmod 0400 "${work}/read-token-0400"
  chmod 0644 "${work}/read-token-0644"
  exec {rfd}< "${work}/read-token"
  exec {dfd}< "${work}/dispatch-token"
  exec {vfd}< "${work}/variable-token"
  # The read token file again under a second number.
  exec {sfd}< "${work}/read-token"
  exec {ofd}< "${work}/read-token-0400"
  exec {mfd}< "${work}/read-token-0644"
  # Open but not a regular file, and a number known to be closed.
  exec {nfd}< /dev/null
  exec {closed_fd}< /dev/null
  exec {closed_fd}<&-
  fixture_fds=("${rfd}" "${dfd}" "${vfd}" "${sfd}" "${ofd}" "${mfd}" "${nfd}")
  token_fds=("${rfd}" "${dfd}" "${vfd}" "${sfd}" "${ofd}" "${mfd}")

  C=0123456789abcdef0123456789abcdef01234567
  H=89abcdef0123456789abcdef0123456789abcdef
  O=fedcba9876543210fedcba9876543210fedcba98
  WF='orion2 image release'
  TITLE="${WF} candidate=${C} head=${H}"

  # add <status> <conclusion> <title> <workflow> <branch> <event> <id> [elapsed] [started]
  # appends one `gh run list` line. As in production, the conclusion is empty
  # exactly when the run has not completed.
  add() {
    if [[ "$1" == completed ]]; then
      [[ -n "$2" ]] || fixture_failed "row $7: completed without a conclusion"
    else
      [[ -z "$2" ]] || fixture_failed "row $7: $1 with a conclusion"
    fi
    printf -v line '%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s' "$1" "$2" "$3" "$4" "$5" "$6" "$7" "${8:-0s}" "${9:-2026-11-07T09:20:00Z}"
    LINES+=("${line}")
  }
  # add_match <id> [status] [conclusion]: the exact image release run.
  add_match() {
    add "${2:-queued}" "${3:-}" "${TITLE}" "${WF}" main workflow_dispatch "$1"
  }
  # add_image <id> <title> [event] [branch] [workflow]: a queued run.
  add_image() {
    add queued '' "$2" "${5:-${WF}}" "${4:-main}" "${3:-workflow_dispatch}" "$1"
  }
  add_raw() {
    LINES+=("$1")
  }
  # emit <k|default>: the added lines, padded with the newest filler runs to the
  # 20 lines of a full window, become the response to the k-th `run list`.
  emit() {
    local n="${#LINES[@]}" k
    (( n <= 20 )) || fixture_failed "listing ${1} has more than 20 runs"
    {
      for (( k = 0; k < n; k++ )); do
        printf '%s\n' "${LINES[k]}"
      done
      for (( k = 0; k < 20 - n; k++ )); do
        printf '%s\n' "${FILLER[k]}"
      done
    } > "${case_dir}/list.${1}"
    LINES=()
  }
  # emit_raw <k|default>: the added lines exactly, without padding.
  emit_raw() {
    local k
    : > "${case_dir}/list.${1}"
    for (( k = 0; k < ${#LINES[@]}; k++ )); do
      printf '%s\n' "${LINES[k]}" >> "${case_dir}/list.${1}"
    done
    LINES=()
  }

  # Filler: other workflows' runs as gh 2.103.3 prints them without a TTY. The
  # first line is a verbatim line from this repository's listing.
  add completed success 'docs(plan): complete PRD-93 with the authorized final pin rotation' 'orion2 CI' main push 42359262842 22m30s 2026-11-07T09:19:45Z
  add in_progress '' 'feat(deploy): select the image release run' 'orion2 CI' main push 42359262841 4m2s 2026-11-07T09:16:05Z
  add queued '' 'fix(ci): keep the runner image pinned' 'orion2 CI' prd-72-resolver pull_request 42359262840 0s 2026-11-07T09:15:00Z
  for (( i = 3; i < 20; i++ )); do
    if (( i % 4 == 0 )); then
      add completed failure "test(ci): exercise fixture ${i}" 'orion2 CI' main push "$(( 42359262842 - i ))" 3m1s 2026-11-07T08:00:00Z
    else
      add completed success "docs(plan): record evidence ${i}" 'orion2 CI' main push "$(( 42359262842 - i ))" 21m25s 2026-11-07T07:00:00Z
    fi
  done
  FILLER=("${LINES[@]}")
  LINES=()

  # new_case: a fresh case directory, numbered across all sets of this run so
  # that no case sees another case's listings or markers.
  new_case() {
    local item
    case_seq=$((case_seq + 1))
    case_dir="${work}/cases/${case_seq}"
    [[ ! -e "${case_dir}" ]] || fixture_failed "case directory ${case_seq} exists"
    mkdir -p "${case_dir}/tmp" "${case_dir}/cwd" "${case_dir}/home"
    printf '%s\n' "${C}" > "${case_dir}/env"
    for item in trace gh-calls private-dirs rejects; do
      : > "${case_dir}/${item}"
    done
    LINES=()
    emit default
  }

  # expected_trace <candidate reads> <listings>[+]: "+" means a wait also
  # follows the last listing (the resolver was stopped during that wait).
  expected_trace() {
    local gets="$1" lists="${2%+}" last_wait=0 k
    if [[ "$2" == *+ ]]; then
      last_wait=1
    fi
    if (( gets == 1 )); then
      printf 'gh-as variable get ORION_CANDIDATE_SHA --env production\npread\n'
    fi
    for (( k = 1; k <= lists; k++ )); do
      printf 'gh-as run list\npread\n'
      if (( k < lists || last_wait == 1 )); then
        printf 'sleep 5\n'
      fi
    done
  }

  # run_case <category> <label> <rc> <stdout> <reason> <gets> <listings> [NAME=value|-NAME|@bash ...] -- <arguments>
  # The resolver is executed directly; @bash starts it as `bash <resolver>`.
  run_case() {
    local category="$1" label="$2" want_rc="$3" want_out="$4" want_reason="$5" gets="$6" lists="$7"
    local item rc=0 keep=' ' read_fd closed='' private pos k
    local -a assignments=() launcher=()
    local -A vars=(
      [PATH]="${fixture_path}"
      [HOME]="${case_dir}/home"
      [TMPDIR]="${case_dir}/tmp"
      [ORION_RELEASE_READ_TOKEN_FD]="${rfd}"
      [FIXTURE_CASE]="${case_dir}"
      [FIXTURE_GH_AS]="${SCRIPT_DIR}/gh-as.sh"
      [FIXTURE_PREAD]="${SCRIPT_DIR}/pread-token.py"
      [FIXTURE_REAL_TIMEOUT]="${real_timeout}"
      [FIXTURE_REAL_SLEEP]="${real_sleep}"
      [FIXTURE_REAL_RM]="${real_rm}"
    )
    shift 7
    while (( $# > 0 )) && [[ "$1" != -- ]]; do
      item="$1"
      shift
      if [[ "${item}" == '@bash' ]]; then
        launcher=("${bash_bin}")
      elif [[ "${item}" == -* ]]; then
        unset "vars[${item#-}]"
      else
        vars["${item%%=*}"]="${item#*=}"
      fi
    done
    [[ "${1:-}" == -- ]] || fixture_failed "${label}: case syntax"
    shift
    # Fixture descriptors named by a role variable stay open for the resolver;
    # all others are closed. Children must see only the read descriptor.
    for item in ORION_RELEASE_READ_TOKEN_FD ORION_RELEASE_DISPATCH_TOKEN_FD ORION_RELEASE_VARIABLE_TOKEN_FD; do
      if [[ "${vars[${item}]-}" =~ ^[0-9]{1,9}$ ]]; then
        keep+="$((10#${vars[${item}]})) "
      fi
    done
    read_fd="${rfd}"
    if [[ "${vars[ORION_RELEASE_READ_TOKEN_FD]-}" =~ ^[0-9]{1,9}$ ]]; then
      read_fd="$((10#${vars[ORION_RELEASE_READ_TOKEN_FD]}))"
    fi
    for fd in "${fixture_fds[@]}"; do
      if (( fd != read_fd )); then
        closed+="${fd} "
      fi
    done
    vars[FIXTURE_READ_FD]="${read_fd}"
    vars[FIXTURE_CLOSED_FDS]="${closed% }"
    for item in "${!vars[@]}"; do
      assignments+=("${item}=${vars[${item}]}")
    done
    (
      cd "${case_dir}/cwd" || exit 96
      for fd in "${fixture_fds[@]}"; do
        if [[ "${keep}" != *" ${fd} "* ]]; then
          exec {fd}<&-
        fi
      done
      # The resolver's traps need default dispositions, whatever this
      # checker inherited.
      exec env -i --default-signal=HUP,INT,TERM "${assignments[@]}" "${launcher[@]}" "${resolver}" "$@"
    ) > "${case_dir}/stdout" 2> "${case_dir}/stderr" < /dev/null || rc=$?
    # A call that outlives a stopped resolver must have finished first.
    if [[ -n "${vars[FIXTURE_WAIT_FOR]-}" ]]; then
      for (( k = 0; k < 100; k++ )); do
        [[ ! -e "${case_dir}/${vars[FIXTURE_WAIT_FOR]}" ]] || break
        "${real_sleep}" 0.1
      done
      [[ -e "${case_dir}/${vars[FIXTURE_WAIT_FOR]}" ]] || fixture_failed "${label}: ${vars[FIXTURE_WAIT_FOR]} missing"
    fi
    [[ "${rc}" == "${want_rc}" ]] || fixture_failed "${label}: exit ${rc}, want ${want_rc}: $(head -c 300 "${case_dir}/stderr")"
    if [[ -n "${want_out}" ]]; then
      printf '%s\n' "${want_out}" | cmp -s - "${case_dir}/stdout" || fixture_failed "${label}: stdout"
    else
      [[ ! -s "${case_dir}/stdout" ]] || fixture_failed "${label}: unexpected stdout"
    fi
    if [[ -n "${want_reason}" ]]; then
      printf 'image release resolution rejected: %s\n' "${want_reason}" | cmp -s - "${case_dir}/stderr" || fixture_failed "${label}: stderr $(head -c 300 "${case_dir}/stderr")"
    else
      [[ ! -s "${case_dir}/stderr" ]] || fixture_failed "${label}: unexpected stderr $(head -c 300 "${case_dir}/stderr")"
    fi
    expected_trace "${gets}" "${lists}" > "${case_dir}/trace.want"
    cmp -s "${case_dir}/trace.want" "${case_dir}/trace" || fixture_failed "${label}: trace"
    sed -n 's/^gh-as //p' "${case_dir}/trace.want" | cmp -s - "${case_dir}/gh-calls" || fixture_failed "${label}: GitHub calls"
    [[ ! -s "${case_dir}/rejects" ]] || fixture_failed "${label}: rejected call $(head -n 3 "${case_dir}/rejects")"
    if [[ -n "${vars[FIXTURE_RM_FAIL]-}" ]]; then
      # The failed removal leaves the private directory; the status stands.
      [[ -s "${case_dir}/private-dirs" ]] || fixture_failed "${label}: no private directory"
      while IFS= read -r private; do
        [[ -d "${private}" ]] || fixture_failed "${label}: private directory was removed"
        printf 'rm -rf -- %s\n' "${private}" | cmp -s - "${case_dir}/rm-calls" || fixture_failed "${label}: cleanup call"
        "${real_rm}" -rf -- "${private}"
      done < <(sort -u "${case_dir}/private-dirs")
    fi
    while IFS= read -r private; do
      [[ ! -e "${private}" ]] || fixture_failed "${label}: private directory remains"
    done < "${case_dir}/private-dirs"
    for item in tmp cwd home; do
      [[ -z "$(find "${case_dir}/${item}" -mindepth 1 -print -quit)" ]] || fixture_failed "${label}: files left in ${item}"
    done
    # Nothing read a token descriptor; pread-token.py leaves the offset at 0.
    for fd in "${token_fds[@]}"; do
      IFS= read -r pos < "/proc/self/fdinfo/${fd}"
      [[ "${pos}" == $'pos:\t0' ]] || fixture_failed "${label}: token descriptor offset moved"
    done
    if grep -qF -e fixture-read-token -e fixture-dispatch-token -e fixture-variable-token -- \
      "${case_dir}/stdout" "${case_dir}/stderr" "${case_dir}/trace" "${case_dir}/gh-calls" "${case_dir}/rejects"; then
      fixture_failed "${label}: token text in the output"
    fi
    categories[${category}]=$(( ${categories[${category}]} + 1 ))
    count=$((count + 1))
    if (( want_rc == 0 )); then
      positive=$((positive + 1))
    fi
  }

  A=(--wait-created --candidate "${C}" --release-head "${H}" --environment production)
  A_STATE=(--completed-success --candidate "${C}" --release-head "${H}" --environment production)
  "image_${mode}_cases"
  exec {rfd}<&- {dfd}<&- {vfd}<&- {sfd}<&- {ofd}<&- {mfd}<&- {nfd}<&-
}

# image_state_cases: completed/success revalidation uses one listing and the
# same exact candidate/head identity as dispatch-time selection.
image_state_cases() {
  local count=0 positive=0 name
  local -A categories=([success]=0 [status]=0 [conclusion]=0 [candidate]=0 [head]=0 [multiple]=0 [extra]=0)

  new_case
  add_match 42360000001 completed success
  emit default
  run_case success exact-completed-success 0 42360000001 '' 1 1 -- "${A_STATE[@]}"

  new_case
  add_match 42360000001 in_progress
  emit default
  run_case status in-progress 2 '' status 1 1 -- "${A_STATE[@]}"

  for name in failure cancelled; do
    new_case
    add_match 42360000001 completed "${name}"
    emit default
    run_case conclusion "completed-${name}" 2 '' conclusion 1 1 -- "${A_STATE[@]}"
  done

  # The Environment candidate is read before any run listing and must be a
  # single full SHA equal to the explicit candidate.
  new_case
  : > "${case_dir}/env"
  run_case candidate environment-candidate-missing 2 '' candidate 1 0 -- "${A_STATE[@]}"
  new_case
  printf '1\n' > "${case_dir}/env.rc"
  run_case candidate environment-candidate-read-fails 2 '' variable 1 0 -- "${A_STATE[@]}"

  # The release head is an explicit request input, not an Environment value.
  new_case
  run_case extra missing-release-head 2 '' usage 0 0 -- --completed-success --candidate "${C}" --environment production

  # A title with another candidate or release head is not the requested run.
  new_case
  add_image 42360000001 "${WF} candidate=${O} head=${H}"
  emit default
  run_case candidate metadata-candidate-differs 2 '' not-found 1 1 -- "${A_STATE[@]}"
  new_case
  add_image 42360000001 "${WF} candidate=${C} head=${O}"
  emit default
  run_case head metadata-release-head-differs 2 '' not-found 1 1 -- "${A_STATE[@]}"

  # Ambiguous exact matches are rejected even if both have successful state.
  new_case
  add_match 42360000001 completed success
  add_match 42360000002 completed success
  emit default
  run_case multiple two-completed-success-matches 2 '' multiple 1 1 -- "${A_STATE[@]}"

  # Empty, failed, malformed and hanging lists fail closed without a retry.
  new_case
  emit default
  run_case extra no-exact-run 2 '' not-found 1 1 -- "${A_STATE[@]}"
  new_case
  add_raw 'malformed run row'
  emit default
  run_case extra malformed-list-row 2 '' malformed 1 1 -- "${A_STATE[@]}"
  new_case
  printf '1\n' > "${case_dir}/list.1.rc"
  run_case extra list-fails 2 '' list 1 1 -- "${A_STATE[@]}"
  new_case
  : > "${case_dir}/list.1.hang"
  run_case extra list-hangs 2 '' list 1 1 FIXTURE_CALL_LIMIT=3s -- "${A_STATE[@]}"
  new_case
  add_match 0 completed success
  emit default
  run_case extra invalid-run-id 2 '' run-id 1 1 -- "${A_STATE[@]}"

  (( ${categories[success]} == 1 && ${categories[status]} == 1 && ${categories[conclusion]} == 2 &&
    ${categories[candidate]} == 3 && ${categories[head]} == 1 && ${categories[multiple]} == 1 &&
    ${categories[extra]} == 6 )) || fixture_failed "image state categories"
  (( count == 15 && positive == 1 )) || fixture_failed "image state fixture count ${count}"
  printf 'image state fixtures ok: %d (success=%d status=%d conclusion=%d candidate=%d head=%d multiple=%d extra=%d; positive=%d)\n' \
    "${count}" "${categories[success]}" "${categories[status]}" "${categories[conclusion]}" \
    "${categories[candidate]}" "${categories[head]}" "${categories[multiple]}" "${categories[extra]}" "${positive}"
}

# image_selection_cases: unique run selection.
image_selection_cases() {
  local count=0 positive=0
  local -A categories=([empty]=0 [multiple]=0 [title]=0 [run-id]=0 [timeout]=0 [event]=0 [candidate]=0 [head]=0 [extra]=0)

  # 1. Empty run set. The last of 24 listings decides between `empty` (no image
  # release run) and `timeout`; an empty listing fails at once.
  new_case
  run_case empty no-image-runs 2 '' empty 1 24 -- "${A[@]}"
  new_case
  add_image 42360000001 "${WF} candidate=${O} head=${H}"
  emit default
  emit 24
  run_case empty image-runs-then-none 2 '' empty 1 24 -- "${A[@]}"
  new_case
  emit_raw default
  run_case empty empty-listing 2 '' window 1 1 -- "${A[@]}"

  # 2. Multiple matching runs fail at once, whatever their status.
  new_case
  add_match 42360000001
  add_match 42360000002 in_progress
  emit default
  run_case multiple two-at-first 2 '' multiple 1 1 -- "${A[@]}"
  new_case
  emit 1
  emit 2
  add_match 42360000001
  add_match 42360000002 waiting
  emit default
  run_case multiple two-at-third 2 '' multiple 1 3 -- "${A[@]}"
  new_case
  add_match 42360000001 completed success
  add_match 42360000002
  emit default
  run_case multiple completed-and-queued 2 '' multiple 1 1 -- "${A[@]}"
  new_case
  add_match 42360000001
  add_match 42360000001
  emit default
  run_case multiple same-run-twice 2 '' malformed 1 1 -- "${A[@]}"

  # 3. A displayTitle with another candidate or head, a shortened one, or any
  # other text, is never selected; a run whose title forges extra lines is
  # refused.
  new_case
  add_image 42360000001 "${WF} candidate=${O} head=${H}"
  emit default
  run_case title candidate-differs 2 '' timeout 1 24 -- "${A[@]}"
  new_case
  add_image 42360000001 "${WF} candidate=${C} head=${O}"
  emit 1
  add_image 42360000001 "${WF} candidate=${C} head=${O}"
  add_match 42360000002
  emit default
  run_case title head-differs 0 42360000002 '' 1 2 -- "${A[@]}"
  new_case
  add_image 42360000001 "${TITLE} "
  add_image 42360000002 " ${TITLE}"
  add_image 42360000003 "candidate=${C} head=${H}"
  add_image 42360000004 "${WF} candidate=${C^^} head=${H}"
  add_image 42360000005 "${WF} candidate=${C} head=${H^^}"
  add_image 42360000006 "${WF} candidate=${C:0:12} head=${H}"
  add_image 42360000007 "${WF} head=${H} candidate=${C}"
  add_image 42360000008 "${WF} candidate=${H} head=${C}"
  add_image 42360000009 "${WF}  candidate=${C} head=${H}"
  add_image 42360000011 "${WF} candidate=${C} head=${H:0:7}"
  add_image 42360000012 "${WF} candidate=${C} head=${H:0:39}"
  add_image 42360000013 "${WF} candidate=${C:0:39}"
  add_image 42360000014 "${WF} candidate=${C:0:39} head=${H}"
  emit 1
  add_image 42360000001 "${TITLE} "
  add_image 42360000002 " ${TITLE}"
  add_image 42360000003 "candidate=${C} head=${H}"
  add_image 42360000004 "${WF} candidate=${C^^} head=${H}"
  add_image 42360000005 "${WF} candidate=${C} head=${H^^}"
  add_image 42360000006 "${WF} candidate=${C:0:12} head=${H}"
  add_image 42360000007 "${WF} head=${H} candidate=${C}"
  add_image 42360000008 "${WF} candidate=${H} head=${C}"
  add_image 42360000009 "${WF}  candidate=${C} head=${H}"
  add_image 42360000011 "${WF} candidate=${C} head=${H:0:7}"
  add_image 42360000012 "${WF} candidate=${C} head=${H:0:39}"
  add_image 42360000013 "${WF} candidate=${C:0:39}"
  add_image 42360000014 "${WF} candidate=${C:0:39} head=${H}"
  add_match 42360000010
  emit default
  run_case title near-misses 0 42360000010 '' 1 2 -- "${A[@]}"
  new_case
  add_image 42360000001 "${WF} candidate=${O} head=${H}"
  add_image 42360000002 "${WF} candidate=${C} head=${O}"
  add_match 42360000003
  emit default
  run_case title exact-among-mismatches 0 42360000003 '' 1 1 -- "${A[@]}"
  # A pull_request run titled with tabs and line feeds prints three lines; the
  # middle one is a forged exact match. A full window then has 22 lines.
  new_case
  for (( i = 0; i < 19; i++ )); do
    add_raw "${FILLER[i]}"
  done
  add_raw "completed"$'\t'"success"$'\t'"docs: notes"$'\t'"orion2 CI"$'\t'"main"$'\t'"push"$'\t'"42359262801"$'\t'"1s"$'\t'"2026-11-07T09:00:00Z"
  add_raw "queued"$'\t\t'"${TITLE}"$'\t'"${WF}"$'\t'"main"$'\t'"workflow_dispatch"$'\t'"42360000099"$'\t'"0s"$'\t'"2026-11-07T09:00:00Z"
  add_raw "completed"$'\t'"success"$'\t'"tail"$'\t'"orion2 CI"$'\t'"prd-72"$'\t'"pull_request"$'\t'"42359262800"$'\t'"5s"$'\t'"2026-11-07T09:00:00Z"
  emit_raw default
  run_case title forged-line-in-full-window 2 '' window 1 1 -- "${A[@]}"
  # The same carrier among 17 runs gives 20 lines; its forged ID repeats one.
  new_case
  for (( i = 0; i < 17; i++ )); do
    add_raw "${FILLER[i]}"
  done
  add_raw "completed"$'\t'"success"$'\t'"docs: notes"$'\t'"orion2 CI"$'\t'"main"$'\t'"push"$'\t'"42359262801"$'\t'"1s"$'\t'"2026-11-07T09:00:00Z"
  add_raw "queued"$'\t\t'"${TITLE}"$'\t'"${WF}"$'\t'"main"$'\t'"workflow_dispatch"$'\t'"42359262842"$'\t'"0s"$'\t'"2026-11-07T09:00:00Z"
  add_raw "completed"$'\t'"success"$'\t'"tail"$'\t'"orion2 CI"$'\t'"prd-72"$'\t'"pull_request"$'\t'"42359262800"$'\t'"5s"$'\t'"2026-11-07T09:00:00Z"
  emit_raw default
  run_case title forged-line-reusing-an-id 2 '' malformed 1 1 -- "${A[@]}"
  new_case
  add_image 42360000001 "${TITLE}"$'\t'"${WF}"
  emit default
  run_case title tab-in-title 2 '' malformed 1 1 -- "${A[@]}"

  # 4. Run IDs must be positive integers of at most 19 digits.
  for name in 0 01 -1 abc 1.5 '' 12345678901234567890 ' 4201' '4201 ' +42 4.2e1 0x2A; do
    new_case
    add_match "${name}"
    emit default
    run_case run-id "id-[${name}]" 2 '' run-id 1 1 -- "${A[@]}"
  done
  # Every line's ID is checked, not only the match's.
  for name in x41 12345678901234567890; do
    new_case
    add_match 42360000001
    add completed success 'docs(plan): record evidence' 'orion2 CI' main push "${name}"
    emit default
    run_case run-id "bad-id-after-match-[${name}]" 2 '' run-id 1 1 -- "${A[@]}"
  done
  new_case
  add_match 9223372036854775807
  emit default
  run_case run-id nineteen-digits 0 9223372036854775807 '' 1 1 -- "${A[@]}"

  # 5. The wait is bounded: 24 listings, 5 seconds apart.
  new_case
  add_image 42360000001 "${WF} candidate=${O} head=${O}"
  add_image 42360000002 "${WF} candidate=${C} head=${O}" workflow_dispatch release
  emit default
  run_case timeout unrelated-image-runs 2 '' timeout 1 24 -- "${A[@]}"
  new_case
  emit 1
  emit 2
  emit 3
  add_match 42360000001
  emit default
  run_case timeout appears-at-fourth 0 42360000001 '' 1 4 -- "${A[@]}"
  new_case
  add_match 42360000001
  emit 24
  run_case timeout appears-at-last 0 42360000001 '' 1 24 -- "${A[@]}"
  new_case
  add_image 42360000001 "${WF} candidate=${O} head=${H}"
  emit 24
  run_case timeout last-listing-decides 2 '' timeout 1 24 -- "${A[@]}"

  # 6. Only workflow_dispatch runs are selected.
  new_case
  add completed success "${TITLE}" "${WF}" main push 42360000001
  emit default
  run_case event push-only 2 '' timeout 1 24 -- "${A[@]}"
  new_case
  for name in schedule workflow_run repository_dispatch pull_request push dynamic; do
    add_image "4236000010${#LINES[@]}" "${TITLE}" "${name}"
  done
  emit 1
  for name in schedule workflow_run repository_dispatch pull_request push dynamic; do
    add_image "4236000010${#LINES[@]}" "${TITLE}" "${name}"
  done
  add_match 42360000200
  emit default
  run_case event other-events 0 42360000200 '' 1 2 -- "${A[@]}"
  new_case
  add_image 42360000001 "${TITLE}" push
  add_image 42360000002 "${TITLE}" schedule
  add_match 42360000003
  emit default
  run_case event dispatch-among-others 0 42360000003 '' 1 1 -- "${A[@]}"

  # 7. --candidate must equal the Environment's ORION_CANDIDATE_SHA, checked
  # before any listing; the listing would otherwise match either value.
  for name in "${O}" "${C^^}" "${C:0:39}" '' "${C}x" "${C} "; do
    new_case
    printf '%s\n' "${name}" > "${case_dir}/env"
    add_match 42360000001
    add_image 42360000002 "${WF} candidate=${name} head=${H}"
    emit default
    run_case candidate "env-[${name}]" 2 '' candidate 1 0 -- "${A[@]}"
  done
  new_case
  printf '%s\n%s\n' "${C}" "${C}" > "${case_dir}/env"
  run_case candidate env-two-lines 2 '' candidate 1 0 -- "${A[@]}"
  new_case
  printf '1\n' > "${case_dir}/env.rc"
  run_case candidate env-get-fails 2 '' variable 1 0 -- "${A[@]}"
  new_case
  : > "${case_dir}/env.hang"
  run_case candidate env-get-hangs 2 '' variable 1 0 FIXTURE_CALL_LIMIT=3s -- "${A[@]}"

  # 8. The title head must equal the full --release-head argument.
  new_case
  add_match 42360000001
  emit 1
  add_match 42360000001
  add_image 42360000002 "${WF} candidate=${C} head=${O}"
  emit default
  run_case head other-release-head 0 42360000002 '' 1 2 -- --wait-created --candidate "${C}" --release-head "${O}" --environment production
  new_case
  add_match 42360000001
  add_image 42360000002 "${WF} candidate=${C} head=${O}"
  emit default
  run_case head same-rows-match 0 42360000001 '' 1 1 -- "${A[@]}"
  # A title whose head is only the start of --release-head names another run.
  new_case
  add_image 42360000001 "${WF} candidate=${C} head=${H:0:7}"
  add_image 42360000002 "${WF} candidate=${C} head=${H:0:39}"
  emit 1
  add_image 42360000001 "${WF} candidate=${C} head=${H:0:7}"
  add_image 42360000002 "${WF} candidate=${C} head=${H:0:39}"
  add_match 42360000003
  emit default
  run_case head shortened-heads-in-titles 0 42360000003 '' 1 2 -- "${A[@]}"
  for name in "${H:0:7}" "${H:0:39}" "${H^^}" "${H}0" ''; do
    new_case
    run_case head "release-head-[${name}]" 2 '' usage 0 0 -- --wait-created --candidate "${C}" --release-head "${name}" --environment production
  done

  # Interface: invalid or repeated modes and options are refused before any
  # GitHub call, including a record-file mode.
  for name in none unknown positional installed installed-equals repeated-mode repeated missing twice no-environment no-candidate no-head equals short-candidate upper-candidate empty-candidate; do
    case "${name}" in
      none) bad_args=() ;;
      unknown) bad_args=("${A[@]}" --verbose) ;;
      positional) bad_args=("${A[@]}" extra) ;;
      installed) bad_args=("${A[@]}" --installed-record /etc/orion2/operations-release.json) ;;
      installed-equals) bad_args=("${A[@]}" --installed-record=/etc/orion2/operations-release.json) ;;
      repeated-mode) bad_args=(--wait-created --completed-success --candidate "${C}" --release-head "${H}" --environment production) ;;
      repeated) bad_args=("${A[@]}" --candidate "${C}") ;;
      missing) bad_args=(--wait-created --candidate "${C}" --release-head "${H}" --environment) ;;
      twice) bad_args=(--wait-created "${A[@]}") ;;
      no-environment) bad_args=(--wait-created --candidate "${C}" --release-head "${H}") ;;
      no-candidate) bad_args=(--wait-created --release-head "${H}" --environment production) ;;
      no-head) bad_args=(--wait-created --candidate "${C}" --environment production) ;;
      equals) bad_args=(--wait-created "--candidate=${C}" --release-head "${H}" --environment production) ;;
      short-candidate) bad_args=(--wait-created --candidate "${C:0:39}" --release-head "${H}" --environment production) ;;
      upper-candidate) bad_args=(--wait-created --candidate "${C^^}" --release-head "${H}" --environment production) ;;
      empty-candidate) bad_args=(--wait-created --candidate '' --release-head "${H}" --environment production) ;;
    esac
    new_case
    run_case extra "usage-${name}" 2 '' usage 0 0 -- "${bad_args[@]}"
  done
  new_case
  run_case extra environment-staging 2 '' environment 0 0 -- --wait-created --candidate "${C}" --release-head "${H}" --environment staging

  # Inherited shell state that could run other code inside gh-as or trace its
  # token, or that bash applies even in privileged mode, is refused before any
  # GitHub call. Privileged mode ignores the inherited options and startup
  # file, so nothing is traced, echoed or read before the one reason line. The
  # xtrace and verbose cases are refused by the same check as the plain
  # SHELLOPTS case; what keeps an inherited xtrace from tracing is privileged
  # mode itself, which the interpreter-line check in static_checks guards. The
  # BASH_SOURCE value is a path in the stub directory: a resolver that took it
  # would ask timeout to run a gh-as.sh there, which the stub refuses. An
  # inherited EXECIGNORE hides no command until a shell assigns it again, so
  # its case shows only that the variable is refused.
  for name in 'BASH_FUNC_timeout%%=() {  :; }' 'BASH_FUNC_declare%%=() {  :; }' 'BASH_FUNC_umask%%=() {  printf imported >&2; }' \
    SHELLOPTS=braceexpand:hashall:interactive-comments SHELLOPTS=braceexpand:hashall:interactive-comments:xtrace \
    SHELLOPTS=braceexpand:hashall:interactive-comments:verbose BASHOPTS=checkwinsize \
    "BASH_ENV=${work}/startup-file" "ENV=${work}/startup-file" BASH_XTRACEFD=2 "PYTHONPATH=${work}" \
    "LD_LIBRARY_PATH=${work}" "PATH=${fixture_path}:" "PATH=bin:${fixture_path}" "PATH=.:${fixture_path}" \
    FUNCNEST=1 TMOUT=1 "EXECIGNORE=${work}/bin/timeout" BASH_COMPAT=50 POSIXLY_CORRECT=1 \
    "BASH_SOURCE=${work}/bin/resolve-image-release.sh"; do
    new_case
    run_case extra "shell-[${name%%=*}=${name#*=}]" 2 '' shell 0 0 "${name}" -- "${A[@]}"
  done
  # Started as `bash <resolver>`, bash is not in privileged mode and may have
  # imported functions already; the resolver refuses before running any.
  new_case
  run_case extra not-privileged 2 '' shell 0 0 @bash 'BASH_FUNC_umask%%=() {  printf imported >&2; }' -- "${A[@]}"

  # Credential sources: only a valid read descriptor, no GitHub CLI variables,
  # and other role descriptors that are distinct and not the read token file.
  for name in -ORION_RELEASE_READ_TOKEN_FD ORION_RELEASE_READ_TOKEN_FD= ORION_RELEASE_READ_TOKEN_FD=2 ORION_RELEASE_READ_TOKEN_FD=x \
    "ORION_RELEASE_READ_TOKEN_FD=${closed_fd}" "ORION_RELEASE_READ_TOKEN_FD=0${rfd}" "ORION_RELEASE_READ_TOKEN_FD=${nfd}" \
    "ORION_RELEASE_READ_TOKEN_FD=${mfd}" "ORION_RELEASE_DISPATCH_TOKEN_FD=${rfd}" "ORION_RELEASE_VARIABLE_TOKEN_FD=${rfd}" \
    ORION_RELEASE_VARIABLE_TOKEN_FD=1 "ORION_RELEASE_DISPATCH_TOKEN_FD=0${dfd}" "ORION_RELEASE_DISPATCH_TOKEN_FD=${sfd}" \
    GH_TOKEN=fixture GH_TOKEN= GITHUB_TOKEN= GH_REPO=gitmono-dev/orion2 GH_HOST=github.com "GH_CONFIG_DIR=${work}/home" \
    GH_DEBUG=1 GH_ENTERPRISE_TOKEN=x GITHUB_ENTERPRISE_TOKEN=x; do
    new_case
    run_case extra "role-[${name}]" 2 '' role 0 0 "${name}" -- "${A[@]}"
  done
  new_case
  run_case extra role-others-share-descriptor 2 '' role 0 0 "ORION_RELEASE_VARIABLE_TOKEN_FD=${dfd}" "ORION_RELEASE_DISPATCH_TOKEN_FD=${dfd}" -- "${A[@]}"
  # Valid other role descriptors are closed and their variables unset before
  # any child runs; empty variables count as absent.
  for name in "ORION_RELEASE_DISPATCH_TOKEN_FD=${dfd}" "ORION_RELEASE_VARIABLE_TOKEN_FD=${vfd}" "ORION_RELEASE_DISPATCH_TOKEN_FD=${closed_fd}" \
    ORION_RELEASE_DISPATCH_TOKEN_FD= ORION_RELEASE_VARIABLE_TOKEN_FD=; do
    new_case
    add_match 42360000001
    emit default
    run_case extra "other-role-[${name}]" 0 42360000001 '' 1 1 "${name}" -- "${A[@]}"
  done
  new_case
  add_match 42360000001
  emit 2
  run_case extra both-other-roles-across-a-wait 0 42360000001 '' 1 2 "ORION_RELEASE_DISPATCH_TOKEN_FD=${dfd}" "ORION_RELEASE_VARIABLE_TOKEN_FD=${vfd}" -- "${A[@]}"
  new_case
  add_match 42360000001
  emit default
  run_case extra read-token-mode-400 0 42360000001 '' 1 1 "ORION_RELEASE_READ_TOKEN_FD=${ofd}" -- "${A[@]}"
  new_case
  add_match 42360000001
  emit default
  run_case extra inherited-environment 0 42360000001 '' 1 1 LANG=C TERM=xterm-256color USER=operator LOGNAME=operator \
    SHELL=/bin/bash EDITOR=vi "ORION_RELEASE_DISPATCH_TOKEN_FD=${dfd}" "ORION_RELEASE_VARIABLE_TOKEN_FD=${vfd}" -- "${A[@]}"

  # The caller's locale changes no check. In en_US.UTF-8 a bracket range such
  # as 1-9 or a-f also matches U+00BD, U+0663 or U+00E9, and with LANGUAGE=de
  # stat names file types in German, which gh-as.sh does not accept. LC_ALL
  # outranks LANG, so a LANG=C prefix would not undo a caller's LC_ALL. These
  # cases show something only on a host that behaves so; the probe requires it.
  for name in $'\xc2\xbd' $'\xd9\xa3'; do
    env -i LANG=en_US.UTF-8 "${bash_bin}" -c '[[ $1 =~ ^[1-9][0-9]{0,8}$ ]]' _ "${name}" || fixture_failed "locale probe: en_US.UTF-8 ranges"
  done
  env -i LANG=en_US.UTF-8 "${bash_bin}" -c '[[ $1 =~ ^[0-9a-f]{40}$ ]]' _ $'\xc3\xa9'"${C:1}" || fixture_failed "locale probe: en_US.UTF-8 ranges"
  line="$(env -i LANG=en_US.UTF-8 LANGUAGE=de PATH=/usr/bin:/bin stat -Lc '%F' -- "${work}/read-token")" || fixture_failed "locale probe: stat"
  [[ -n "${line}" && "${line}" != 'regular file' ]] || fixture_failed "locale probe: LANGUAGE=de"
  line="$(env -i LC_ALL=en_US.UTF-8 LANGUAGE=de LANG=C PATH=/usr/bin:/bin stat -Lc '%F' -- "${work}/read-token")" || fixture_failed "locale probe: stat"
  [[ -n "${line}" && "${line}" != 'regular file' ]] || fixture_failed "locale probe: LC_ALL"
  # With range patterns these two values reach the resolver's arithmetic, whose
  # error line comes before the role line; only the exact stderr check notices
  # that. Either way the value is rejected, as no such descriptor can exist.
  new_case
  run_case extra locale-read-descriptor 2 '' role 0 0 LANG=en_US.UTF-8 $'ORION_RELEASE_READ_TOKEN_FD=\xc2\xbd' -- "${A[@]}"
  new_case
  run_case extra locale-other-descriptor 2 '' role 0 0 LANG=en_US.UTF-8 $'ORION_RELEASE_VARIABLE_TOKEN_FD=\xd9\xa3' -- "${A[@]}"
  new_case
  run_case extra locale-candidate 2 '' usage 0 0 LANG=en_US.UTF-8 -- --wait-created --candidate $'\xc3\xa9'"${C:1}" --release-head "${H}" --environment production
  new_case
  add_match 42360000001
  emit default
  run_case extra locale-messages 0 42360000001 '' 1 1 LANG=en_US.UTF-8 LANGUAGE=de -- "${A[@]}"
  new_case
  add_match 42360000001
  emit default
  run_case extra locale-messages-lc-all 0 42360000001 '' 1 1 LC_ALL=en_US.UTF-8 LANGUAGE=de -- "${A[@]}"

  # TMPDIR: absolute, canonical, and safe up to /; sticky directories are safe.
  new_case
  run_case extra tmpdir-relative 2 '' tmp 0 0 TMPDIR=../tmp -- "${A[@]}"
  new_case
  run_case extra tmpdir-empty 2 '' tmp 0 0 TMPDIR= -- "${A[@]}"
  new_case
  run_case extra tmpdir-missing 2 '' tmp 0 0 "TMPDIR=${case_dir}/missing" -- "${A[@]}"
  new_case
  run_case extra tmpdir-trailing-slash 2 '' tmp 0 0 "TMPDIR=${case_dir}/tmp/" -- "${A[@]}"
  new_case
  ln -s tmp "${case_dir}/link"
  run_case extra tmpdir-symlink 2 '' tmp 0 0 "TMPDIR=${case_dir}/link" -- "${A[@]}"
  new_case
  mkdir "${case_dir}/shared"
  chmod 0770 "${case_dir}/shared"
  run_case extra tmpdir-group-writable 2 '' tmp 0 0 "TMPDIR=${case_dir}/shared" -- "${A[@]}"
  new_case
  mkdir -p "${case_dir}/shared/inner"
  chmod 0775 "${case_dir}/shared"
  run_case extra tmpdir-parent-group-writable 2 '' tmp 0 0 "TMPDIR=${case_dir}/shared/inner" -- "${A[@]}"
  new_case
  mkdir "${case_dir}/sticky"
  chmod 1777 "${case_dir}/sticky"
  add_match 42360000001
  emit default
  run_case extra tmpdir-sticky 0 42360000001 '' 1 1 "TMPDIR=${case_dir}/sticky" "FIXTURE_TMP_PARENT=${case_dir}/sticky" -- "${A[@]}"
  [[ -z "$(find "${case_dir}/sticky" -mindepth 1 -print -quit)" ]] || fixture_failed "tmpdir-sticky: files left"
  new_case
  add_match 42360000001
  emit default
  run_case extra tmpdir-unset 0 42360000001 '' 1 1 -TMPDIR FIXTURE_TMP_PARENT=/tmp -- "${A[@]}"

  # Listing shape: exactly 20 lines of nine fields with distinct IDs.
  new_case
  for (( i = 0; i < 19; i++ )); do
    add_raw "${FILLER[i]}"
  done
  emit_raw default
  run_case extra nineteen-lines 2 '' window 1 1 -- "${A[@]}"
  new_case
  add_match 42360000001
  for (( i = 0; i < 20; i++ )); do
    add_raw "${FILLER[i]}"
  done
  emit_raw default
  run_case extra twenty-one-lines 2 '' window 1 1 -- "${A[@]}"
  new_case
  printf -v line '%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s' queued '' "${TITLE}" "${WF}" main workflow_dispatch 42360000001 0s
  add_raw "${line}"
  emit default
  run_case extra eight-field-match 2 '' malformed 1 1 -- "${A[@]}"
  new_case
  add_match 42360000001
  printf -v line '%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s' completed success 'docs(plan): x' 'orion2 CI' main push 42360000002 1s
  add_raw "${line}"
  emit default
  run_case extra eight-fields-after-match 2 '' malformed 1 1 -- "${A[@]}"
  new_case
  add_match 42360000001
  add_raw ''
  emit default
  run_case extra blank-line 2 '' malformed 1 1 -- "${A[@]}"

  # A unique match that has already completed is refused, because it cannot be
  # told from an earlier run. A match in one of the five statuses that gh
  # prints for a run that has not completed is returned; the --image-wait
  # fixtures cover the other statuses.
  for name in success failure cancelled; do
    new_case
    add_match 42360000001 completed "${name}"
    emit default
    run_case extra "completed-${name}" 2 '' completed 1 1 -- "${A[@]}"
  done
  for name in queued in_progress waiting requested pending; do
    new_case
    add_match 42360000001 "${name}"
    emit default
    run_case extra "status-${name}" 0 42360000001 '' 1 1 -- "${A[@]}"
  done
  new_case
  add_image 42360000001 "${TITLE}" workflow_dispatch release
  add_image 42360000002 "${TITLE}" workflow_dispatch main 'orion2 CI'
  emit 1
  add_image 42360000001 "${TITLE}" workflow_dispatch release
  add_image 42360000002 "${TITLE}" workflow_dispatch main 'orion2 CI'
  add_match 42360000003
  emit default
  run_case extra branch-or-workflow-differs 0 42360000003 '' 1 2 -- "${A[@]}"

  # Failed and hanging calls stop the resolver at once; gh's own stderr is
  # discarded. Hanging calls are cut by the per-call timeout (shortened here).
  new_case
  printf '1\n' > "${case_dir}/list.1.rc"
  run_case extra list-fails 2 '' list 1 1 -- "${A[@]}"
  new_case
  add_match 42360000001
  emit 1
  printf '1\n' > "${case_dir}/list.1.rc"
  run_case extra list-fails-with-a-match 2 '' list 1 1 -- "${A[@]}"
  new_case
  printf '1\n' > "${case_dir}/list.3.rc"
  run_case extra list-fails-later 2 '' list 1 3 -- "${A[@]}"
  new_case
  : > "${case_dir}/list.3.hang"
  run_case extra list-hangs 2 '' list 1 3 FIXTURE_CALL_LIMIT=3s -- "${A[@]}"
  new_case
  : > "${case_dir}/list.2.stubborn"
  run_case extra list-ignores-term 2 '' list 1 2 FIXTURE_CALL_LIMIT=3s -- "${A[@]}"

  # Signals take effect after the current call or wait; the private directory
  # is removed only after the call has finished.
  new_case
  run_case extra term-during-wait 143 '' '' 1 2+ FIXTURE_TERM_AT_SLEEP=2 -- "${A[@]}"
  for name in TERM:143 HUP:129 INT:130; do
    new_case
    add_match 42360000001
    emit 2
    line="${name%:*}"
    printf '%s\n' "${line}" > "${case_dir}/list.2.term"
    run_case extra "${line,,}-during-call" "${name#*:}" '' '' 1 2 FIXTURE_WAIT_FOR=term-call-done -- "${A[@]}"
  done
  # A TERM to the whole process group also stops the call or wait itself; the
  # shell's report of that child is not printed.
  new_case
  run_case extra term-to-group-during-wait 143 '' '' 1 2+ FIXTURE_GROUP_TERM_AT_SLEEP=2 -- "${A[@]}"
  new_case
  : > "${case_dir}/list.2.groupterm"
  run_case extra term-to-group-during-call 143 '' '' 1 2 -- "${A[@]}"
  # A failed wait stops the resolver like a failed listing.
  new_case
  run_case extra wait-fails 2 '' list 1 2+ FIXTURE_SLEEP_FAIL_AT=2 -- "${A[@]}"
  # A failed cleanup keeps the exit status and output.
  new_case
  add_match 42360000001
  emit default
  run_case extra cleanup-fails 0 42360000001 '' 1 1 FIXTURE_RM_FAIL=1 -- "${A[@]}"

  for name in empty multiple title run-id timeout event candidate head; do
    (( ${categories[${name}]} > 0 )) || fixture_failed "no ${name} fixture"
  done
  (( positive > 0 )) || fixture_failed "no positive fixture"
  (( count == 164 )) || fixture_failed "fixture count ${count}"
  printf 'image selection fixtures ok: %d (empty=%d multiple=%d title=%d run-id=%d timeout=%d event=%d candidate=%d head=%d extra=%d; positive=%d)\n' \
    "${count}" "${categories[empty]}" "${categories[multiple]}" "${categories[title]}" "${categories[run-id]}" \
    "${categories[timeout]}" "${categories[event]}" "${categories[candidate]}" "${categories[head]}" "${categories[extra]}" "${positive}"
}

# image_wait_cases: bounded waits. In the queued and in_progress sets the exact
# run first appears in that status after listings that do not show it; a third
# set covers the other statuses. Each set's cases and returned IDs are counted
# apart.
image_wait_cases() {
  local count=0 positive=0 S N R K T
  local -a spellings=()
  local -A categories=([queued]=0 [in_progress]=0 [other]=0)
  local -A positives=([queued]=0 [in_progress]=0 [other]=0)

  # near_runs <status>: five runs in that status, each one field off the exact
  # run: candidate, head, branch, event, workflow.
  near_runs() {
    add "$1" '' "${WF} candidate=${O} head=${H}" "${WF}" main workflow_dispatch 42360000021
    add "$1" '' "${WF} candidate=${C} head=${O}" "${WF}" main workflow_dispatch 42360000022
    add "$1" '' "${TITLE}" "${WF}" release workflow_dispatch 42360000023
    add "$1" '' "${TITLE}" "${WF}" main push 42360000024
    add "$1" '' "${TITLE}" 'orion2 CI' main workflow_dispatch 42360000025
  }
  # exact_run <status> [conclusion]: the exact run as given. Unlike add, it
  # does not check that a conclusion comes with completed and only with it,
  # so that it can also write pairs that gh never prints.
  exact_run() {
    printf -v line '%s\t%s\t%s\t%s\tmain\tworkflow_dispatch\t42360000001\t0s\t2026-11-07T09:20:00Z' \
      "$1" "${2-}" "${TITLE}" "${WF}"
    add_raw "${line}"
  }
  # older_run <status> [conclusion]: an image release run of another
  # candidate, created before the exact run (a lower ID, an earlier start)
  # and so listed after it.
  older_run() {
    add "$1" "${2-}" "${WF} candidate=${O} head=${H}" "${WF}" main workflow_dispatch 42360000000 0s 2026-11-07T09:19:50Z
  }
  # fixture_runs <k>: this case's own runs (IDs 4236...) in the k-th listing,
  # in order: each one's status, followed by /<conclusion> if it has one, or
  # =<status>/<conclusion> for the exact run.
  fixture_runs() {
    local f="${case_dir}/list.$1"
    [[ -e "${f}" ]] || f="${case_dir}/list.default"
    WANT_TITLE="${TITLE}" WANT_WORKFLOW="${WF}" awk -F '\t' '($7 "") ~ /^4236/ {
      exact = ($3 "") == ENVIRON["WANT_TITLE"] && ($4 "") == ENVIRON["WANT_WORKFLOW"] && ($5 "") == "main" && ($6 "") == "workflow_dispatch"
      entry = $1
      if (exact) entry = "=" $1 "/" $2
      else if (($2 "") != "") entry = $1 "/" $2
      printf "%s%s", sep, entry
      sep = " "
    }' "${f}"
  }
  # wait_case <category> <label> <rc> <stdout> <reason> <k> <runs at k> <runs at k+1> -- <arguments>
  # The resolver must decide at the k-th listing, after at least one wait.
  # Before run_case it checks that no earlier listing shows the exact run, that
  # the case's own runs in listings k and k+1 are exactly those given, that a
  # returned run is in a status the resolver accepts (the set's own status in
  # the queued and in_progress sets), and that a resolver reading on would end
  # otherwise: after a returned ID the next listing shows the run completed
  # or not at all, after a refusal it shows a run that would be returned.
  wait_case() {
    # The exact run's entry starts the listing or follows a space, and ends
    # at a space or at the end of the listing.
    local category="$1" label="$2" k="$6" shown j entry_start='(^| )' entry_end='( |$)'
    (( k >= 2 )) || fixture_failed "${label}: no wait"
    for (( j = 1; j <= k + 1; j++ )); do
      shown="$(fixture_runs "${j}")" || fixture_failed "${label}: listing ${j}"
      if (( j < k )); then
        [[ "${shown}" != *=* ]] || fixture_failed "${label}: run in listing ${j}"
      elif (( j == k )); then
        [[ "${shown}" == "$7" ]] || fixture_failed "${label}: listing ${j} holds ${shown}"
      else
        [[ "${shown}" == "$8" ]] || fixture_failed "${label}: listing ${j} holds ${shown}"
      fi
    done
    if (( $3 == 0 )); then
      if [[ "${category}" == other ]]; then
        [[ "$7" =~ ${entry_start}=(queued|in_progress|waiting|requested|pending)/${entry_end} ]] || fixture_failed "${label}: returned run"
      else
        [[ "$7" =~ ${entry_start}=${category}/${entry_end} ]] || fixture_failed "${label}: run not ${category}"
      fi
      [[ "$8" != *=* || "$8" =~ ${entry_start}=completed/success${entry_end} ]] || fixture_failed "${label}: next listing"
    else
      [[ "$8" =~ ${entry_start}=(queued|in_progress|waiting|requested|pending)/${entry_end} ]] || fixture_failed "${label}: next listing"
    fi
    run_case "$1" "$2" "$3" "$4" "$5" 1 "${k}" "${@:9}"
    if (( $3 == 0 )); then
      positives[${category}]=$(( ${positives[${category}]} + 1 ))
    fi
  }

  for S in queued in_progress; do
    N="${S} ${S} ${S} ${S} ${S}"
    # After three listings without image release runs; the next listing,
    # never read, shows the run completed with success.
    new_case
    emit 1
    emit 2
    emit 3
    exact_run "${S}"
    emit 4
    exact_run completed success
    emit default
    wait_case "${S}" "${S}-after-wait" 0 42360000001 '' 4 "=${S}/" =completed/success -- "${A[@]}"
    # Identity: runs in the same status that differ in one field each are
    # never selected, before or beside the exact run.
    new_case
    near_runs "${S}"
    emit default
    near_runs "${S}"
    exact_run "${S}"
    emit 3
    wait_case "${S}" "${S}-among-near-misses" 0 42360000001 '' 3 "${N} =${S}/" "${N}" -- "${A[@]}"
    # Bounds: first shown in the 24th listing, the last one read, the run is
    # returned; first shown only in a 25th, it is not, and the near misses
    # that persist through 24 listings and 23 waits end in `timeout`.
    new_case
    near_runs "${S}"
    emit default
    near_runs "${S}"
    exact_run "${S}"
    emit 24
    wait_case "${S}" "${S}-at-24th" 0 42360000001 '' 24 "${N} =${S}/" "${N}" -- "${A[@]}"
    new_case
    near_runs "${S}"
    emit default
    near_runs "${S}"
    exact_run "${S}"
    emit 25
    wait_case "${S}" "${S}-at-25th" 2 '' timeout 24 "${N}" "${N} =${S}/" -- "${A[@]}"
    # First shown completed with success, the run is refused, although the
    # next listing would show it in this status; so is a run in this status
    # that has a conclusion: success when queued, failure when in_progress.
    new_case
    near_runs "${S}"
    emit 1
    near_runs "${S}"
    exact_run completed success
    emit 2
    near_runs "${S}"
    exact_run "${S}"
    emit default
    wait_case "${S}" "${S}-completed-first" 2 '' completed 2 "${N} =completed/success" "${N} =${S}/" -- "${A[@]}"
    K=success
    [[ "${S}" == queued ]] || K=failure
    new_case
    near_runs "${S}"
    emit 1
    near_runs "${S}"
    exact_run "${S}" "${K}"
    emit 2
    near_runs "${S}"
    exact_run "${S}"
    emit default
    wait_case "${S}" "${S}-with-conclusion" 2 '' status 2 "${N} =${S}/${K}" "${N} =${S}/" -- "${A[@]}"
  done

  # The other statuses that gh prints for a run that has not completed are
  # returned after a wait the same way, also beside five runs in that status
  # that each differ from it in one field, and also from the 24th listing.
  # Those near misses alone through 24 listings and 23 waits end in `timeout`,
  # not `empty`: they are image release runs. Other runs' status is not
  # checked.
  for S in waiting requested pending; do
    N="${S} ${S} ${S} ${S} ${S}"
    new_case
    emit 1
    exact_run "${S}"
    emit 2
    exact_run completed success
    emit default
    wait_case other "${S}-after-wait" 0 42360000001 '' 2 "=${S}/" =completed/success -- "${A[@]}"
    new_case
    near_runs "${S}"
    emit default
    near_runs "${S}"
    exact_run "${S}"
    emit 3
    wait_case other "${S}-among-near-misses" 0 42360000001 '' 3 "${N} =${S}/" "${N}" -- "${A[@]}"
    new_case
    near_runs "${S}"
    emit default
    near_runs "${S}"
    exact_run "${S}"
    emit 24
    wait_case other "${S}-at-24th" 0 42360000001 '' 24 "${N} =${S}/" "${N}" -- "${A[@]}"
    new_case
    near_runs "${S}"
    emit default
    near_runs "${S}"
    exact_run "${S}"
    emit 25
    wait_case other "${S}-at-25th" 2 '' timeout 24 "${N}" "${N} =${S}/" -- "${A[@]}"
  done
  new_case
  emit 1
  add action_required '' "${WF} candidate=${O} head=${H}" "${WF}" main workflow_dispatch 42360000021
  add action_required '' "${TITLE}" 'orion2 CI' main workflow_dispatch 42360000025
  exact_run queued
  emit 2
  exact_run completed success
  emit default
  wait_case other other-runs-status-ignored 0 42360000001 '' 2 'action_required action_required =queued/' =completed/success -- "${A[@]}"
  # The exact run alone decides, also when an older image release run is
  # listed after it, as gh lists runs newest first: the run is returned
  # although that run completed with success, and an in_progress run with
  # the conclusion failure is refused although that run is queued.
  new_case
  older_run completed success
  emit 1
  exact_run queued
  older_run completed success
  emit 2
  exact_run completed success
  older_run completed success
  emit default
  wait_case other older-completed-run-ignored 0 42360000001 '' 2 '=queued/ completed/success' '=completed/success completed/success' -- "${A[@]}"
  new_case
  older_run queued
  emit 1
  exact_run in_progress failure
  older_run queued
  emit 2
  exact_run queued
  older_run queued
  emit default
  wait_case other older-queued-run-ignored 2 '' status 2 '=in_progress/failure queued' '=queued/ queued' -- "${A[@]}"
  # A conclusion on a waiting, requested or pending run (on a queued or
  # in_progress run above; each of the five has a different conclusion), or
  # any status but those five, is refused (`status`), although the next
  # listing would show the run queued. So is each of the five, and completed,
  # capitalised or with a space before or after it. Only completed exactly is
  # refused as completed, as here without a conclusion.
  for T in queued in_progress waiting requested pending completed; do
    spellings+=("${T^}:" " ${T}:" "${T} :")
  done
  for S in waiting:cancelled requested:skipped pending:timed_out : action_required: \
    "${spellings[@]}" in-progress: success:completed completed:; do
    new_case
    emit 1
    exact_run "${S%%:*}" "${S#*:}"
    emit 2
    exact_run queued
    emit default
    R=status
    [[ "${S}" != completed: ]] || R=completed
    wait_case other "status-[${S}]" 2 '' "${R}" 2 "=${S%%:*}/${S#*:}" =queued/ -- "${A[@]}"
  done

  (( ${categories[queued]} == 6 && ${positives[queued]} == 3 )) || fixture_failed "queued fixtures"
  (( ${categories[in_progress]} == 6 && ${positives[in_progress]} == 3 )) || fixture_failed "in_progress fixtures"
  (( ${categories[other]} == 41 && ${positives[other]} == 11 )) || fixture_failed "other fixtures"
  (( count == 53 && positive == 17 )) || fixture_failed "fixture count ${count}"
  printf 'image wait fixtures ok: %d (queued=%d in_progress=%d other=%d; positive=%d: queued=%d in_progress=%d other=%d)\n' \
    "${count}" "${categories[queued]}" "${categories[in_progress]}" "${categories[other]}" "${positive}" \
    "${positives[queued]}" "${positives[in_progress]}" "${positives[other]}"
}

case "${1:-}" in
  --image-selection)
    (( $# == 1 )) || usage
    image_fixtures selection
    ;;
  --image-wait)
    (( $# == 1 )) || usage
    image_fixtures wait
    ;;
  --image-state)
    (( $# == 1 )) || usage
    image_fixtures state
    ;;
  --image)
    (( $# == 1 )) || usage
    "${SCRIPT_DIR}/check-release-resolvers.sh" --image-selection
    "${SCRIPT_DIR}/check-release-resolvers.sh" --image-wait
    "${SCRIPT_DIR}/check-release-resolvers.sh" --image-state
    ;;
  *)
    usage
    ;;
esac
