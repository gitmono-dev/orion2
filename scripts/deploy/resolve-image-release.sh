#!/usr/bin/env -S bash -p
# Select the image release run that one workflow_dispatch of release.yml
# created, or revalidate its completed/success state by candidate and release
# head. There is no record-file mode. stdout carries only the run ID; a
# rejection prints one reason line on stderr.

# The interpreter line starts bash in privileged mode, so it imports no shell
# functions and ignores an inherited SHELLOPTS, BASHOPTS or BASH_ENV. Started
# any other way, for example as `bash resolve-image-release.sh`, bash has
# already applied them before this line. The script then refuses to go on,
# but only the interpreter line protects: an imported function can replace
# any builtin, even the printf and exit used to refuse.
if [[ $- != *p* ]]; then
  printf 'image release resolution rejected: shell\n' >&2
  exit 2
fi
set -euo pipefail
umask 077
IFS=$' \t\n'
unset CDPATH

fail() {
  printf 'image release resolution rejected: %s\n' "$1" >&2
  exit 2
}

# environment_ok: no entry of the NUL-separated environment on stdin defines a
# shell function or sets BASH_SOURCE. Privileged mode keeps only this shell
# from importing a function; gh-as.sh, which reads the token, would still
# import one. Every bash takes BASH_SOURCE from the environment, and this
# script finds gh-as.sh, and gh-as.sh finds pread-token.py, through it.
environment_ok() {
  local entry
  while IFS= read -r -d '' entry; do
    [[ "${entry}" != BASH_FUNC_* && "${entry}" != BASH_SOURCE=* ]] || return 1
  done
}

# Inherited state that would run other code inside gh-as or trace its token,
# and state that bash takes from the environment even in privileged mode: a
# function nesting limit, a read timeout, a compatibility level and POSIX
# mode. An inherited EXECIGNORE hides no command until a shell assigns it
# again; it is refused all the same. The loop rejects them before any read,
# external command or function other than fail runs. Every PATH element must
# be absolute; an empty element also fails, because a colon then follows a
# colon.
[[ "${SHELLOPTS@a}" != *x* && "${BASHOPTS@a}" != *x* ]] || fail shell
for name in BASH_ENV ENV BASH_XTRACEFD FUNCNEST TMOUT EXECIGNORE BASH_COMPAT POSIXLY_CORRECT \
  ${!PYTHON*} ${!LD_*}; do
  [[ ! -v ${name} ]] || fail shell
done
{ environment_ok < "/proc/$$/environ"; } 2> /dev/null || fail shell
[[ ":${PATH-}:" != *:[!/]* ]] || fail shell

SCRIPT_DIR="$(cd -P -- "$(dirname -- "${BASH_SOURCE[0]}")" 2> /dev/null && pwd -P)" || fail shell
# The character lists are spelled out because in a locale such as
# en_US.UTF-8 a range such as 1-9 or a-f also matches other characters.
SHA_PATTERN='^[0123456789abcdef]{40}$'
FD_PATTERN='^[123456789][0123456789]{0,8}$'
RUN_ID_PATTERN='^[123456789][0123456789]{0,18}$'
WORKFLOW_NAME='orion2 image release'
LIST_WINDOW=20
POLL_LIMIT=24
POLL_INTERVAL=5
WORK_DIR=''

# Helper commands' own messages are discarded throughout: a rejection prints
# only its reason line, and a failed removal neither prints nor changes the
# exit status. Commands that run outside a command substitution sit in a
# redirected group, which also discards the shell's report of a child killed
# by a signal.
cleanup() {
  if [[ -n "${WORK_DIR}" ]]; then
    { rm -rf -- "${WORK_DIR}"; } 2> /dev/null || :
  fi
}

# fd_ok <fd>: an open regular file owned by this user, mode 400 or 600.
# Unless LC_ALL is C, stat names the file type in the caller's language.
fd_ok() {
  local kind
  [[ "$1" =~ ${FD_PATTERN} ]] && (( $1 >= 3 )) && [[ -f "/proc/self/fd/$1" ]] || return 1
  kind="$(LC_ALL=C stat -Lc '%F:%u:%a' -- "/proc/self/fd/$1" 2> /dev/null)" || return 1
  [[ "${kind}" == "regular file:${USER_ID}:400" || "${kind}" == "regular file:${USER_ID}:600" ]]
}

# tmp_ok <dir>: an absolute canonical directory; it and every parent up to /
# are directories owned by root or this user and are not writable by group or
# others unless sticky.
tmp_ok() {
  local dir="$1" real meta
  [[ "${dir}" == /* ]] || return 1
  real="$(realpath -e -- "${dir}" 2> /dev/null)" || return 1
  [[ "${real}" == "${dir}" ]] || return 1
  while :; do
    [[ -d "${dir}" && ! -L "${dir}" ]] || return 1
    meta="$(stat -c '%u %a' -- "${dir}" 2> /dev/null)" || return 1
    [[ "${meta%% *}" == 0 || "${meta%% *}" == "${USER_ID}" ]] || return 1
    (( (8#${meta#* } & 8#022) == 0 || (8#${meta#* } & 8#1000) != 0 )) || return 1
    [[ "${dir}" != / ]] || return 0
    dir="$(dirname -- "${dir}")" || return 1
  done
}

# Every GitHub call uses the read role under a bounded timeout, with TMPDIR set
# to the private directory so that gh-as creates its configuration directory
# there, and with LC_ALL=C, because gh-as.sh compares stat's file type with
# English text and its patterns follow the locale. Child stderr is discarded;
# the reason line is the only diagnostic.
read_role() {
  {
    LC_ALL=C TMPDIR="${WORK_DIR}" timeout --signal=TERM --kill-after=5s 30s \
      "${SCRIPT_DIR}/gh-as.sh" read -- "$@"
  } 2> /dev/null
}

# Classify one saved `run list` response read from stdin. Prints shared listing
# errors, mode-specific state errors, "one <id>", "none" (image release runs,
# none matching) or "no-image" (no image release run).
select_run() {
  RESOLVER_TITLE="${TITLE}" RESOLVER_WORKFLOW="${WORKFLOW_NAME}" RESOLVER_WINDOW="${LIST_WINDOW}" RESOLVER_MODE="${MODE}" \
    LC_ALL=C awk -F '\t' '
    bad == "" && NF != 9 { bad = "malformed" }
    bad == "" && ($7 !~ /^[1-9][0-9]*$/ || length($7) > 19) { bad = "run-id" }
    bad == "" && (($7 "") in seen) { bad = "malformed" }
    NF != 9 { next }
    { seen[$7 ""] = 1 }
    ($4 "") != ENVIRON["RESOLVER_WORKFLOW"] { next }
    { image++ }
    ($3 "") == ENVIRON["RESOLVER_TITLE"] && ($5 "") == "main" && ($6 "") == "workflow_dispatch" {
      matches++
      id = $7
      state = $1
      conclusion = $2
    }
    END {
      if (NR != ENVIRON["RESOLVER_WINDOW"] + 0) print "window"
      else if (bad != "") print bad
      else if (matches > 1) print "multiple"
      else if (matches == 1 && ENVIRON["RESOLVER_MODE"] == "completed-success" && state != "completed") print "status"
      else if (matches == 1 && ENVIRON["RESOLVER_MODE"] == "completed-success" && conclusion != "success") print "conclusion"
      else if (matches == 1 && ENVIRON["RESOLVER_MODE"] == "completed-success") print "one " id
      else if (matches == 1 && state == "completed") print "completed"
      else if (matches == 1 && conclusion != "") print "status"
      else if (matches == 1 && state !~ /^(queued|in_progress|waiting|requested|pending)$/) print "status"
      else if (matches == 1) print "one " id
      else if (image == 0) print "no-image"
      else print "none"
    }' 2> /dev/null
}

MODE=''
CANDIDATE=''
RELEASE_HEAD=''
ENVIRONMENT=''
seen_candidate=0
seen_head=0
seen_environment=0
while (( $# > 0 )); do
  case "$1" in
    --wait-created)
      [[ -z "${MODE}" ]] || fail usage
      MODE=wait-created
      shift
      ;;
    --completed-success)
      [[ -z "${MODE}" ]] || fail usage
      MODE=completed-success
      shift
      ;;
    --candidate)
      (( $# >= 2 && seen_candidate == 0 )) || fail usage
      CANDIDATE="$2"
      seen_candidate=1
      shift 2
      ;;
    --release-head)
      (( $# >= 2 && seen_head == 0 )) || fail usage
      RELEASE_HEAD="$2"
      seen_head=1
      shift 2
      ;;
    --environment)
      (( $# >= 2 && seen_environment == 0 )) || fail usage
      ENVIRONMENT="$2"
      seen_environment=1
      shift 2
      ;;
    *)
      fail usage
      ;;
  esac
done
[[ "${MODE}" == wait-created || "${MODE}" == completed-success ]] || fail usage
[[ "${CANDIDATE}" =~ ${SHA_PATTERN} && "${RELEASE_HEAD}" =~ ${SHA_PATTERN} ]] || fail usage
(( seen_environment == 1 )) || fail usage
[[ "${ENVIRONMENT}" == production ]] || fail environment
TITLE="${WORKFLOW_NAME} candidate=${CANDIDATE} head=${RELEASE_HEAD}"

# Only the read role is used. A caller may also hold the variable or dispatch
# descriptor; a non-empty variable must name another descriptor that is not the
# read token file. Both variables are unset and those descriptors closed here,
# so no child inherits them.
for name in GITHUB_TOKEN GITHUB_ENTERPRISE_TOKEN ${!GH_*}; do
  [[ ! -v ${name} ]] || fail role
done
USER_ID="$(id -u 2> /dev/null)" || fail role
READ_FD="${ORION_RELEASE_READ_TOKEN_FD-}"
fd_ok "${READ_FD}" || fail role
READ_FILE="$(stat -Lc '%d:%i' -- "/proc/self/fd/${READ_FD}" 2> /dev/null)" || fail role
OTHER_FDS=()
for name in ORION_RELEASE_VARIABLE_TOKEN_FD ORION_RELEASE_DISPATCH_TOKEN_FD; do
  other_fd=''
  if [[ -v ${name} ]]; then
    other_fd="${!name}"
    unset "${name}"
  fi
  [[ -n "${other_fd}" ]] || continue
  [[ "${other_fd}" =~ ${FD_PATTERN} ]] && (( other_fd >= 3 && other_fd != READ_FD )) || fail role
  for seen_fd in "${OTHER_FDS[@]}"; do
    (( seen_fd != other_fd )) || fail role
  done
  if [[ -e "/proc/self/fd/${other_fd}" ]]; then
    other_file="$(stat -Lc '%d:%i' -- "/proc/self/fd/${other_fd}" 2> /dev/null)" || fail role
    [[ "${other_file}" != "${READ_FILE}" ]] || fail role
  fi
  OTHER_FDS+=("${other_fd}")
done
for fd in "${OTHER_FDS[@]}"; do
  exec {fd}<&-
done

TMP_ROOT="${TMPDIR-/tmp}"
tmp_ok "${TMP_ROOT}" || fail tmp
trap cleanup EXIT
trap 'exit 129' HUP
trap 'exit 130' INT
trap 'exit 143' TERM
WORK_DIR="$(mktemp -d "${TMP_ROOT}/orion2-image-resolver.XXXXXXXX" 2> /dev/null)" || fail tmp
[[ -d "${WORK_DIR}" && ! -L "${WORK_DIR}" ]] || fail tmp
[[ "$(stat -c '%u:%a' -- "${WORK_DIR}" 2> /dev/null)" == "${USER_ID}:700" ]] || fail tmp

if ! ENV_CANDIDATE="$(read_role variable get ORION_CANDIDATE_SHA --env production)"; then
  fail variable
fi
[[ "${ENV_CANDIDATE}" =~ ${SHA_PATTERN} && "${ENV_CANDIDATE}" == "${CANDIDATE}" ]] || fail candidate

LISTING="${WORK_DIR}/run-list"
if [[ "${MODE}" == completed-success ]]; then
  read_role run list > "${LISTING}" || fail list
  VERDICT="$(select_run < "${LISTING}")" || fail malformed
  case "${VERDICT}" in
    'one '*)
      RUN_ID="${VERDICT#one }"
      [[ "${RUN_ID}" =~ ${RUN_ID_PATTERN} ]] || fail run-id
      printf '%s\n' "${RUN_ID}"
      exit 0
      ;;
    none|no-image)
      fail not-found
      ;;
    window|malformed|run-id|multiple|status|conclusion)
      fail "${VERDICT}"
      ;;
    *)
      fail malformed
      ;;
  esac
fi

attempt=1
while :; do
  read_role run list > "${LISTING}" || fail list
  VERDICT="$(select_run < "${LISTING}")" || fail malformed
  case "${VERDICT}" in
    'one '*)
      RUN_ID="${VERDICT#one }"
      [[ "${RUN_ID}" =~ ${RUN_ID_PATTERN} ]] || fail run-id
      printf '%s\n' "${RUN_ID}"
      exit 0
      ;;
    none|no-image) ;;
    window|malformed|run-id|multiple|completed|status|conclusion)
      fail "${VERDICT}"
      ;;
    *)
      fail malformed
      ;;
  esac
  if (( attempt >= POLL_LIMIT )); then
    [[ "${VERDICT}" == none ]] || fail empty
    fail timeout
  fi
  attempt=$((attempt + 1))
  { sleep "${POLL_INTERVAL}"; } 2> /dev/null || fail list
done
