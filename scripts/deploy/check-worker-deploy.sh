#!/usr/bin/env bash
set -euo pipefail

export PYTHONDONTWRITEBYTECODE=1

SCRIPT_PATH="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)/$(basename -- "${BASH_SOURCE[0]}")"
SCRIPT_DIR="$(dirname -- "${SCRIPT_PATH}")"
DEFAULT_REPO_ROOT="$(cd -- "${SCRIPT_DIR}/../.." && pwd)"
REPO_ROOT="${ORION_DEPLOY_ROOT:-${DEFAULT_REPO_ROOT}}"

CLEANUP_PATHS=()
cleanup_all() {
  local p
  for p in "${CLEANUP_PATHS[@]+"${CLEANUP_PATHS[@]}"}"; do
    if [[ -n "$p" && -e "$p" ]]; then
      rm -rf -- "$p"
    fi
  done
}
trap cleanup_all EXIT

make_private_tmpdir() {
  local __out_var="$1"
  local dir
  dir="$(umask 077 && mktemp -d)"
  chmod 700 "$dir"
  CLEANUP_PATHS+=("$dir")
  printf -v "$__out_var" '%s' "$dir"
}

usage() {
  cat >&2 <<'EOF'
Usage:
  check-worker-deploy.sh
  check-worker-deploy.sh --check-compose <compose_file> [--env-file <env_file>]
  check-worker-deploy.sh --self-test
EOF
}

require_cmd() {
  local cmd="$1"
  if ! command -v "$cmd" >/dev/null 2>&1; then
    echo "ERROR: required command not found: ${cmd}" >&2
    return 1
  fi
}

run_compose_config() {
  local compose_file="$1"
  local env_file="$2"
  local mode="$3"

  local -a cmd=(docker compose)
  if [[ -n "$env_file" ]]; then
    cmd+=(--env-file "$env_file")
  fi
  cmd+=(-f "$compose_file" config)
  case "$mode" in
    quiet)
      cmd+=(--quiet)
      ;;
    json)
      cmd+=(--format json)
      ;;
    uninterp-json)
      cmd+=(--no-interpolate --no-path-resolution --format json)
      ;;
    *)
      echo "ERROR: internal invalid run_compose_config mode: ${mode}" >&2
      return 1
      ;;
  esac

  "${cmd[@]}"
}

check_compose() {
  local compose_file="$1"
  local env_file="${2:-}"

  require_cmd docker || return 1
  require_cmd python3 || return 1

  if [[ ! -f "$compose_file" ]]; then
    echo "ERROR: compose file not found: ${compose_file}" >&2
    return 1
  fi
  if [[ -n "$env_file" && ! -f "$env_file" ]]; then
    echo "ERROR: env file not found: ${env_file}" >&2
    return 1
  fi

  if ! run_compose_config "$compose_file" "$env_file" quiet; then
    echo "ERROR: docker compose config --quiet failed for ${compose_file}" >&2
    return 1
  fi

  local tmp_dir=""
  make_private_tmpdir tmp_dir

  local uninterp_json_file="${tmp_dir}/uninterp.json"
  local resolved_json_file="${tmp_dir}/resolved.json"
  (umask 077 && : >"$uninterp_json_file" && : >"$resolved_json_file")
  chmod 600 "$uninterp_json_file" "$resolved_json_file"

  if ! run_compose_config "$compose_file" "$env_file" uninterp-json >"$uninterp_json_file"; then
    echo "ERROR: docker compose config --no-interpolate --format json failed for ${compose_file}" >&2
    rm -rf -- "$tmp_dir"
    return 1
  fi

  if ! run_compose_config "$compose_file" "$env_file" json >"$resolved_json_file"; then
    echo "ERROR: docker compose config --format json failed for ${compose_file}" >&2
    rm -rf -- "$tmp_dir"
    return 1
  fi

  local rc=0
  python3 - "$compose_file" "$uninterp_json_file" "$resolved_json_file" <<'PY' || rc=$?
import json
import re
import sys
from pathlib import Path

compose_path = Path(sys.argv[1])
uninterp = json.loads(Path(sys.argv[2]).read_text(encoding="utf-8"))
resolved = json.loads(Path(sys.argv[3]).read_text(encoding="utf-8"))

errors: list[str] = []

PRIVATE_PATH_PATTERNS = [
    re.compile(r"""(?<![A-Za-z0-9_.-])/(?:home|Users|run/media)/[^\s/:'",;)}\]]+"""),
    re.compile(r"""(?i)(?<![A-Za-z0-9_.-])/mnt/[a-z]/Users/[^\s/:'",;)}\]]+"""),
    re.compile(r"""(?i)(?<![A-Za-z0-9_.-])[A-Z]:\\Users\\[^\s\\:'",;)}\]]+"""),
]

SECRET_VALUE_PATTERNS = [
    ("private key header", re.compile(r"-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----")),
    ("GitHub classic PAT", re.compile(r"\bghp_[A-Za-z0-9]{20,}\b")),
    ("GitHub fine-grained PAT", re.compile(r"\bgithub_pat_[A-Za-z0-9_]{20,}\b")),
    ("AWS access key ID", re.compile(r"\bAKIA[0-9A-Z]{16}\b")),
    ("sk- secret token", re.compile(r"\bsk-[A-Za-z0-9]{20,}\b")),
    ("JWT token", re.compile(r"\beyJ[A-Za-z0-9_-]{10,}\.eyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\b")),
    (
        "hardcoded credential in URI",
        re.compile(
            r"(?:postgres|postgresql|mysql|mariadb|redis|rediss|amqp|amqps|mongodb|http|https)"
            r"://[^:/@\s]+:[^${@\s][^@\s]*@"
        ),
    ),
]

SENSITIVE_KEY_RE = re.compile(
    r"(?:^|_)(?:PASSWORD|PASSWD|SECRET|SECRET_KEY|ACCESS_KEY|TOKEN|PRIVATE_KEY|API_KEY|BEARER|AUTH_KEY|HMAC|JWT)(?:$|_)",
    re.IGNORECASE,
)
NON_SECRET_SUFFIXES = (
    "_FILE",
    "_ISSUER",
    "_AUDIENCE",
    "_KEY_ID",
    "_TTL",
    "_TTL_SECS",
    "_MODE",
    "_HEADER",
    "_ENABLED",
    "_DIR",
    "_PATH",
    "_URL",
    "_ENDPOINT",
    "_HOST",
    "_PORT",
    "_TIMEOUT",
    "_SECONDS",
    "_INTERVAL",
    "_MARGIN",
    "_COUNT",
    "_MAX",
    "_MIN",
    "_BYTES",
    "_NAME",
    "_USER",
    "_USERNAME",
)
STRICT_ENV_INTERP_RE = re.compile(r"^\$\{[A-Za-z_][A-Za-z0-9_]*(?::?\?[^}]*)?\}$")
URI_WITH_INTERP_RE = re.compile(
    r"^(?:postgres|postgresql|mysql|mariadb|redis|rediss|amqp|amqps|mongodb|http|https)://[^:/@\s]+:\$\{[A-Za-z_][A-Za-z0-9_]*(?::?\?[^}]*)?\}@[^\s]+$"
)


def is_sensitive_env_key(key: str) -> bool:
    upper = key.upper()
    if any(upper.endswith(suffix) for suffix in NON_SECRET_SUFFIXES):
        return False
    return bool(SENSITIVE_KEY_RE.search(upper))


def check_key_value_map(kv_map, context: str) -> None:
    items: list[tuple[str, str]] = []
    if isinstance(kv_map, dict):
        for k, v in kv_map.items():
            items.append((str(k), "" if v is None else str(v).strip()))
    elif isinstance(kv_map, list):
        for entry in kv_map:
            if isinstance(entry, str) and "=" in entry:
                k, v = entry.split("=", 1)
                items.append((k.strip(), v.strip()))
    for env_key, val_str in items:
        scan_strings_for_secrets_and_paths(val_str, f"{context} {env_key}", check_paths=True)
        if is_sensitive_env_key(env_key):
            if not val_str:
                errors.append(
                    f"{context}: sensitive key {env_key} must use ${{VAR:?...}} interpolation"
                )
            elif not (STRICT_ENV_INTERP_RE.match(val_str) or URI_WITH_INTERP_RE.match(val_str)):
                errors.append(
                    f"{context}: sensitive key {env_key} has hardcoded value or default fallback (must use ${{VAR:?...}})"
                )


def scan_strings_for_secrets_and_paths(obj, context: str, check_paths: bool = True) -> None:
    if isinstance(obj, str):
        for label, pat in SECRET_VALUE_PATTERNS:
            if pat.search(obj):
                errors.append(f"{context}: hardcoded {label} detected")
        if check_paths:
            for pat in PRIVATE_PATH_PATTERNS:
                if pat.search(obj):
                    errors.append(f"{context}: private absolute path is forbidden")
    elif isinstance(obj, dict):
        for k, v in obj.items():
            scan_strings_for_secrets_and_paths(v, f"{context}.{k}", check_paths=check_paths)
    elif isinstance(obj, list):
        for idx, v in enumerate(obj):
            scan_strings_for_secrets_and_paths(v, f"{context}[{idx}]", check_paths=check_paths)


def contains_docker_sock(obj) -> bool:
    if isinstance(obj, str):
        return "docker.sock" in obj
    if isinstance(obj, dict):
        return any(contains_docker_sock(v) for v in obj.values())
    if isinstance(obj, list):
        return any(contains_docker_sock(v) for v in obj)
    return False


# 1. Full uninterpolated, non-path-resolved Compose JSON scan (parsed by Docker Compose itself:
#    handles flow-style `{...}`, anchors/merges, `x-` extensions, and all `include:` forms
#    including filenames with spaces and nested includes, while keeping relative paths unexpanded
#    and stripping YAML comments).
scan_strings_for_secrets_and_paths(uninterp, "compose", check_paths=True)

# 2. Key-aware sensitive credential scan on uninterpolated services.environment and build.args.
uninterp_services = uninterp.get("services") or {}
if not isinstance(uninterp_services, dict) or not uninterp_services:
    errors.append(f"{compose_path}: compose config defines no services")

for svc_name, svc in uninterp_services.items():
    if not isinstance(svc, dict):
        continue
    check_key_value_map(svc.get("environment") or {}, f"service '{svc_name}' env")

    # Check both secret patterns and sensitive keys on build.args
    if "build" in svc and isinstance(svc["build"], dict) and "args" in svc["build"]:
        check_key_value_map(svc["build"]["args"], f"service '{svc_name}' build.args")

# 3. Resolved Compose JSON structural scan (after env interpolation).
services = resolved.get("services") or {}
if not isinstance(services, dict) or not services:
    errors.append(f"{compose_path}: resolved compose config defines no services")

for svc_name, svc in services.items():
    if not isinstance(svc, dict):
        continue

    nm = svc.get("network_mode")
    if nm is not None and str(nm).strip().lower() == "host":
        errors.append(f"service '{svc_name}': network_mode: host is forbidden")

    if contains_docker_sock(svc):
        errors.append(f"service '{svc_name}': docker.sock reference is forbidden")

    for port in svc.get("ports") or []:
        if isinstance(port, dict):
            host_ip = str(port.get("host_ip") or "").strip()
            published = str(port.get("published") or "").strip()
            target = port.get("target")
            if host_ip != "127.0.0.1":
                errors.append(
                    f"service '{svc_name}': published port {published or '?'}->{target} must bind host_ip 127.0.0.1 (got {host_ip!r})"
                )
        elif isinstance(port, str):
            if not port.startswith("127.0.0.1:"):
                errors.append(
                    f"service '{svc_name}': published port {port!r} must bind 127.0.0.1"
                )
        else:
            errors.append(f"service '{svc_name}': unsupported port declaration {port!r}")

if errors:
    for err in errors:
        print(f"ERROR: {err}", file=sys.stderr)
    sys.exit(1)

print(f"OK: compose static check passed ({compose_path}, {len(services)} services)")
PY
  rm -rf -- "$tmp_dir"
  return "$rc"
}

check_default_worker_deploy() {
  local root="$1"

  require_cmd docker || return 1
  require_cmd python3 || return 1

  local compose_file="${root}/deploy/compose.worker.yaml"
  local tmp_dir=""
  make_private_tmpdir tmp_dir

  local tmp_env="${tmp_dir}/dummy.env"
  local resolved_json_file="${tmp_dir}/resolved.json"
  (umask 077 && : >"$tmp_env" && : >"$resolved_json_file")
  chmod 600 "$tmp_env" "$resolved_json_file"

  cat >"$tmp_env" <<'EOF'
ORION_TEST_PG_PASSWORD=dummy-pg-password
ORION_TEST_S3_ACCESS_KEY_ID=dummy-s3-access-key
ORION_TEST_S3_SECRET_ACCESS_KEY=dummy-s3-secret-key
ORION_SECRET_DIR=/tmp/orion-dummy-secrets
SCORPIO_HOST_STORE_DIR=/tmp/orion-dummy-scorpio-store
EOF

  # 1. Generic compose checks on deploy/compose.worker.yaml (scrubbing caller secret vars)
  if ! env \
    -u ORION_TEST_PG_PASSWORD \
    -u ORION_TEST_S3_ACCESS_KEY_ID \
    -u ORION_TEST_S3_SECRET_ACCESS_KEY \
    -u ORION_SECRET_DIR \
    -u SCORPIO_HOST_STORE_DIR \
    bash "${SCRIPT_PATH}" --check-compose "$compose_file" --env-file "$tmp_env"; then
    rm -rf -- "$tmp_dir"
    return 1
  fi

  # 2. Worker-specific Dockerfiles, examples, and resolved compose.worker.yaml invariants
  if ! env \
    -u ORION_TEST_PG_PASSWORD \
    -u ORION_TEST_S3_ACCESS_KEY_ID \
    -u ORION_TEST_S3_SECRET_ACCESS_KEY \
    -u ORION_SECRET_DIR \
    -u SCORPIO_HOST_STORE_DIR \
    docker compose --env-file "$tmp_env" -f "$compose_file" config --format json >"$resolved_json_file"; then
    echo "ERROR: docker compose config --format json failed for ${compose_file}" >&2
    rm -rf -- "$tmp_dir"
    return 1
  fi

  local rc=0
  python3 - "$root" "$resolved_json_file" <<'PY' || rc=$?
import json
import re
import shlex
import sys
import tomllib
from pathlib import Path
from urllib.parse import urlparse

root = Path(sys.argv[1]).resolve()
resolved = json.loads(Path(sys.argv[2]).read_text(encoding="utf-8"))
errors: list[str] = []

PRIVATE_PATH_PATTERNS = [
    re.compile(r"""(?<![A-Za-z0-9_.-])/(?:home|Users|run/media)/[^\s/:'",;)}\]]+"""),
    re.compile(r"""(?i)(?<![A-Za-z0-9_.-])/mnt/[a-z]/Users/[^\s/:'",;)}\]]+"""),
    re.compile(r"""(?i)(?<![A-Za-z0-9_.-])[A-Z]:\\Users\\[^\s\\:'",;)}\]]+"""),
]
SECRET_VALUE_PATTERNS = [
    ("private key header", re.compile(r"-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----")),
    ("GitHub classic PAT", re.compile(r"\bghp_[A-Za-z0-9]{20,}\b")),
    ("GitHub fine-grained PAT", re.compile(r"\bgithub_pat_[A-Za-z0-9_]{20,}\b")),
    ("AWS access key ID", re.compile(r"\bAKIA[0-9A-Z]{16}\b")),
    ("sk- secret token", re.compile(r"\bsk-[A-Za-z0-9]{20,}\b")),
    ("JWT token", re.compile(r"\beyJ[A-Za-z0-9_-]{10,}\.eyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\b")),
]


def scan_hygiene(path: Path, text: str) -> None:
    for lineno, raw_line in enumerate(text.splitlines(), start=1):
        stripped = raw_line.strip()
        if not stripped or stripped.startswith("#"):
            continue
        for pat in PRIVATE_PATH_PATTERNS:
            if pat.search(stripped):
                errors.append(f"{path}:{lineno}: private absolute path is forbidden")
        for label, pat in SECRET_VALUE_PATTERNS:
            if pat.search(stripped):
                errors.append(f"{path}:{lineno}: hardcoded {label} detected")


def parse_dockerfile(path: Path) -> list[tuple[str, str]]:
    text = path.read_text(encoding="utf-8")
    scan_hygiene(path, text)
    instructions: list[tuple[str, str]] = []
    buf = ""
    for raw_line in text.splitlines():
        stripped = raw_line.strip()
        if not buf and (not stripped or stripped.startswith("#")):
            continue
        if stripped.startswith("#"):
            continue
        if stripped.endswith("\\"):
            buf += stripped[:-1].rstrip() + " "
            continue
        buf += stripped
        parts = buf.split(None, 1)
        if parts:
            op = parts[0].upper()
            arg = parts[1].strip() if len(parts) > 1 else ""
            instructions.append((op, arg))
        buf = ""
    if buf.strip():
        parts = buf.strip().split(None, 1)
        instructions.append((parts[0].upper(), parts[1].strip() if len(parts) > 1 else ""))
    return instructions


def strip_run_flags(arg: str) -> str:
    tokens = shlex.split(arg, posix=True)
    idx = 0
    while idx < len(tokens) and tokens[idx].startswith("--"):
        idx += 1
    rest = arg.lstrip()
    for _ in range(idx):
        m = re.match(r"^--[^\s]+\s+", rest)
        if not m:
            break
        rest = rest[m.end() :]
    return rest


def split_shell_subcommands(cmd_str: str) -> list[list[str]]:
    lexer = shlex.shlex(cmd_str, posix=True, punctuation_chars=";&|")
    lexer.whitespace_split = True
    tokens = list(lexer)
    subcommands: list[list[str]] = []
    cur: list[str] = []
    for tok in tokens:
        if tok in ("&&", "||", ";", "|", "&"):
            if cur:
                subcommands.append(cur)
                cur = []
        else:
            cur.append(tok)
    if cur:
        subcommands.append(cur)
    return subcommands


def has_cargo_build_bin(instructions: list[tuple[str, str]], bin_name: str, pkg: str | None = None) -> bool:
    for op, arg in instructions:
        if op != "RUN":
            continue
        body = strip_run_flags(arg)
        for sub in split_shell_subcommands(body):
            if len(sub) >= 2 and sub[0] == "cargo" and sub[1] == "build":
                if "--release" in sub and "--locked" in sub:
                    bin_ok = "--bin" in sub and sub[sub.index("--bin") + 1 : sub.index("--bin") + 2] == [bin_name]
                    pkg_ok = True
                    if pkg is not None:
                        pkg_ok = ("-p" in sub and sub[sub.index("-p") + 1 : sub.index("-p") + 2] == [pkg]) or (
                            "--package" in sub
                            and sub[sub.index("--package") + 1 : sub.index("--package") + 2] == [pkg]
                        )
                    if bin_ok and pkg_ok:
                        return True
    return False


def has_final_stage_copy_to(instructions: list[tuple[str, str]], dest_path: str) -> bool:
    stages: list[list[tuple[str, str]]] = []
    for op, arg in instructions:
        if op == "FROM":
            stages.append([(op, arg)])
        elif stages:
            stages[-1].append((op, arg))
    if len(stages) < 2:
        return False
    final_stage = stages[-1]
    for op, arg in final_stage:
        if op != "COPY":
            continue
        toks = shlex.split(arg, posix=True)
        has_from = any(t.startswith("--from=") for t in toks)
        non_flags = [t for t in toks if not t.startswith("--")]
        if has_from and len(non_flags) >= 2 and non_flags[-1] == dest_path:
            return True
    return False


def parse_exec_healthcheck(path: Path, instructions: list[tuple[str, str]]) -> list[str] | None:
    """Return the final stage's JSON exec-form HEALTHCHECK CMD argv, or None on error."""
    stages: list[list[tuple[str, str]]] = []
    for op, arg in instructions:
        if op == "FROM":
            stages.append([(op, arg)])
        elif stages:
            stages[-1].append((op, arg))
    if not stages:
        return None
    hc_entries = [arg for op, arg in stages[-1] if op == "HEALTHCHECK"]
    if not hc_entries:
        return None
    last_hc = hc_entries[-1].strip()
    if last_hc.upper() == "NONE" or last_hc.upper().startswith("NONE "):
        errors.append(f"{path}: HEALTHCHECK NONE is forbidden")
        return None
    m = re.search(r"\bCMD\s+(.*)$", last_hc)
    if not m:
        errors.append(f"{path}: HEALTHCHECK missing CMD")
        return None
    cmd_part = m.group(1).strip()
    if not cmd_part.startswith("["):
        errors.append(f"{path}: HEALTHCHECK must use JSON exec-form CMD [...]")
        return None
    try:
        argv = json.loads(cmd_part)
    except json.JSONDecodeError:
        errors.append(f"{path}: invalid JSON exec-form HEALTHCHECK")
        return None
    if not isinstance(argv, list) or not argv or not all(isinstance(x, str) for x in argv):
        errors.append(f"{path}: HEALTHCHECK JSON CMD must be a non-empty string array")
        return None
    return argv


def is_valid_buck2_curl_healthcheck(argv: list[str]) -> bool:
    if not argv or argv[0] != "curl":
        return False
    has_fail = False
    operands: list[str] = []
    idx = 1
    end_of_opts = False
    while idx < len(argv):
        tok = argv[idx]
        if end_of_opts:
            operands.append(tok)
            idx += 1
            continue
        if tok == "--":
            end_of_opts = True
            idx += 1
            continue
        if tok in ("--fail",):
            has_fail = True
            idx += 1
            continue
        if tok in ("--silent", "--show-error"):
            idx += 1
            continue
        if tok in ("--max-time", "--connect-timeout"):
            if idx + 1 >= len(argv) or not re.match(r"^[0-9]+(?:\.[0-9]+)?$", argv[idx + 1]):
                return False
            idx += 2
            continue
        if tok.startswith("--max-time=") or tok.startswith("--connect-timeout="):
            val = tok.split("=", 1)[1]
            if not re.match(r"^[0-9]+(?:\.[0-9]+)?$", val):
                return False
            idx += 1
            continue
        if tok.startswith("--"):
            # Reject any non-allowlisted long option (e.g. --output, --fail-early, etc.)
            return False
        if tok.startswith("-") and len(tok) > 1:
            # Strict short-option cluster allowlist: only f, s, S, and m (which consumes next arg)
            chars = tok[1:]
            j = 0
            while j < len(chars):
                ch = chars[j]
                if ch == "f":
                    has_fail = True
                elif ch in ("s", "S"):
                    pass
                elif ch == "m":
                    rest_val = chars[j + 1 :]
                    if rest_val:
                        if not re.match(r"^[0-9]+(?:\.[0-9]+)?$", rest_val):
                            return False
                        break
                    else:
                        if idx + 1 >= len(argv) or not re.match(r"^[0-9]+(?:\.[0-9]+)?$", argv[idx + 1]):
                            return False
                        idx += 1
                else:
                    return False
                j += 1
            idx += 1
            continue
        operands.append(tok)
        idx += 1

    if not has_fail or len(operands) != 1:
        return False
    parsed = urlparse(operands[0])
    return (
        parsed.scheme == "http"
        and parsed.hostname == "127.0.0.1"
        and parsed.port == 2730
        and parsed.path == "/health"
        and not parsed.params
        and not parsed.query
        and not parsed.fragment
    )


def validate_dockerfile_server(path: Path) -> None:
    if not path.is_file():
        errors.append(f"missing required Dockerfile: {path}")
        return
    ins = parse_dockerfile(path)
    from_count = sum(1 for op, _ in ins if op == "FROM")
    if from_count < 2:
        errors.append(f"{path}: must be a multi-stage Dockerfile")
    if not has_cargo_build_bin(ins, "orion-server", pkg="orion-server"):
        errors.append(f"{path}: missing `cargo build --release --locked -p orion-server --bin orion-server`")
    if not has_final_stage_copy_to(ins, "/usr/local/bin/orion-server"):
        errors.append(f"{path}: final stage must COPY --from=... /usr/local/bin/orion-server")
    argv = parse_exec_healthcheck(path, ins)
    if argv != ["/usr/local/bin/orion-server", "health-check", "--ready"]:
        errors.append(
            f"{path}: HEALTHCHECK must be exact exec-form [\"/usr/local/bin/orion-server\", \"health-check\", \"--ready\"]"
        )


def validate_dockerfile_worker(path: Path) -> None:
    if not path.is_file():
        errors.append(f"missing required Dockerfile: {path}")
        return
    ins = parse_dockerfile(path)
    from_count = sum(1 for op, _ in ins if op == "FROM")
    if from_count < 2:
        errors.append(f"{path}: must be a multi-stage Dockerfile")
    has_libra_ctx = any(
        op == "COPY" and any(t == "--from=libra" for t in shlex.split(arg, posix=True))
        for op, arg in ins
    )
    if not has_libra_ctx:
        errors.append(f"{path}: must use named build context `COPY --from=libra`")
    for bin_name, pkg in [("orion-worker", "orion-worker"), ("orion-mst2-fixture", "orion-worker"), ("libra", None)]:
        if not has_cargo_build_bin(ins, bin_name, pkg=pkg):
            errors.append(f"{path}: missing `cargo build --release --locked` for bin `{bin_name}`")
        if not has_final_stage_copy_to(ins, f"/usr/local/bin/{bin_name}"):
            errors.append(f"{path}: final stage must COPY --from=... /usr/local/bin/{bin_name}")


def validate_dockerfile_buck2(path: Path) -> None:
    if not path.is_file():
        errors.append(f"missing required Dockerfile: {path}")
        return
    ins = parse_dockerfile(path)
    from_count = sum(1 for op, _ in ins if op == "FROM")
    if from_count < 2:
        errors.append(f"{path}: must be a multi-stage Dockerfile")
    sha_ok = False
    for op, arg in ins:
        if op == "RUN":
            for sub in split_shell_subcommands(strip_run_flags(arg)):
                if sub and sub[0] == "sha256sum" and ("-c" in sub or "--check" in sub):
                    sha_ok = True
    if not sha_ok:
        errors.append(f"{path}: must verify Buck2 artifact with `sha256sum -c`")
    if not has_cargo_build_bin(ins, "orion-worker", pkg="orion-worker"):
        errors.append(f"{path}: missing `cargo build --release --locked -p orion-worker --bin orion-worker`")
    if not has_final_stage_copy_to(ins, "/usr/local/bin/orion-worker"):
        errors.append(f"{path}: final stage must COPY --from=... /usr/local/bin/orion-worker")
    if not has_final_stage_copy_to(ins, "/usr/local/bin/buck2"):
        errors.append(f"{path}: final stage must COPY --from=... /usr/local/bin/buck2")

    argv = parse_exec_healthcheck(path, ins)
    if argv is None or not is_valid_buck2_curl_healthcheck(argv):
        errors.append(f"{path}: missing strict exec-form curl -f HEALTHCHECK probing http://127.0.0.1:2730/health")


def validate_scorpio_toml_example(path: Path) -> None:
    if not path.is_file():
        errors.append(f"missing required example config: {path}")
        return
    text = path.read_text(encoding="utf-8")
    scan_hygiene(path, text)
    try:
        data = tomllib.loads(text)
    except tomllib.TOMLDecodeError as exc:
        errors.append(f"{path}: invalid TOML: {exc}")
        return
    unknown_sections = set(data.keys()) - {"server", "mst2"}
    if unknown_sections:
        errors.append(f"{path}: unexpected top-level TOML sections: {sorted(unknown_sections)}")
    server = data.get("server")
    mst2 = data.get("mst2")
    if not isinstance(server, dict) or server.get("store_path") != "/var/lib/scorpiofs/store":
        errors.append(f"{path}: [server].store_path must be '/var/lib/scorpiofs/store'")
    if not isinstance(mst2, dict) or not str(mst2.get("base_url") or "").strip():
        errors.append(f"{path}: [mst2].base_url must be non-empty")
    if isinstance(mst2, dict) and str(mst2.get("auth_token") or "") != "":
        errors.append(f"{path}: [mst2].auth_token must remain empty in committed example")


def validate_worker_env_example(path: Path) -> None:
    if not path.is_file():
        errors.append(f"missing required example config: {path}")
        return
    text = path.read_text(encoding="utf-8")
    scan_hygiene(path, text)
    seen: dict[str, str] = {}
    forbidden_inline_secret_keys = {
        "ORION_WORKER_JWT",
        "ORION_WORKER_JWT_HMAC_SECRET",
        "ORION_WORKER_MEGA2_TOKEN",
        "ORION_JWT_HMAC_SECRET",
    }
    for lineno, raw_line in enumerate(text.splitlines(), start=1):
        stripped = raw_line.strip()
        if not stripped or stripped.startswith("#"):
            continue
        if "=" not in stripped:
            errors.append(f"{path}:{lineno}: invalid env line (missing '=')")
            continue
        k, v = stripped.split("=", 1)
        k = k.strip()
        v = v.strip()
        if not re.match(r"^[A-Z][A-Z0-9_]*$", k):
            errors.append(f"{path}:{lineno}: invalid env key {k!r}")
            continue
        if k in seen:
            errors.append(f"{path}:{lineno}: duplicate env key {k}")
        if k in forbidden_inline_secret_keys:
            errors.append(f"{path}:{lineno}: inline secret key {k} is forbidden in example env")
        seen[k] = v

    expected_pairs = {
        "ORION_ALLOW_CONTAINER_BRIDGE": "1",
        "ORION_WORKER_WORKSPACE_BACKEND": "scorpiofs",
        "ORION_WORKER_EXECUTOR": "buck2",
        "ORION_WORKER_SCORPIO_STORE_ROOT": "/var/lib/scorpiofs/store",
    }
    for k, expected in expected_pairs.items():
        if seen.get(k) != expected:
            errors.append(f"{path}: expected {k}={expected} (got {seen.get(k)!r})")


def find_bind_mount_source(svc: dict, target: str, propagation: str) -> str | None:
    for vol in svc.get("volumes") or []:
        if not isinstance(vol, dict):
            continue
        if vol.get("type") == "bind" and vol.get("target") == target:
            bind_cfg = vol.get("bind") or {}
            if bind_cfg.get("propagation") == propagation:
                src = str(vol.get("source") or "").strip()
                if src:
                    return src
    return None


def has_volume_mount(svc: dict, source: str, target: str) -> bool:
    for vol in svc.get("volumes") or []:
        if isinstance(vol, dict) and vol.get("source") == source and vol.get("target") == target:
            return True
    return False


def validate_worker_compose_semantics() -> None:
    services = resolved.get("services") or {}
    required_services = {
        "postgres",
        "rustfs",
        "rustfs-init",
        "orion-server",
        "mst2-fixture",
        "scorpiofs",
        "buck2",
        "orion-worker",
    }
    missing = sorted(required_services - set(services.keys()))
    if missing:
        errors.append(f"compose.worker.yaml: missing required services: {missing}")
        return

    networks = resolved.get("networks") or {}
    if not networks or not any(isinstance(n, dict) and n.get("driver") == "bridge" for n in networks.values()):
        errors.append("compose.worker.yaml: must define an isolated bridge network")

    # scorpiofs checks
    scorpio = services["scorpiofs"]
    build = scorpio.get("build") or {}
    ctx = build.get("context")
    df_name = build.get("dockerfile") or "Dockerfile"
    if not ctx:
        errors.append("compose.worker.yaml: scorpiofs service missing build.context")
    else:
        df_path = Path(ctx) / df_name
        if not df_path.is_file():
            errors.append(f"compose.worker.yaml: resolved scorpiofs Dockerfile does not exist: {df_path}")

    scorpio_src = find_bind_mount_source(scorpio, "/var/lib/scorpiofs/store", "rshared")
    if scorpio_src is None:
        errors.append("compose.worker.yaml: scorpiofs must bind-mount /var/lib/scorpiofs/store with propagation=rshared")

    devices = [
        d.get("source") if isinstance(d, dict) else str(d)
        for d in (scorpio.get("devices") or [])
    ]
    if not any(d == "/dev/fuse" or str(d).startswith("/dev/fuse:") for d in devices):
        errors.append("compose.worker.yaml: scorpiofs must expose /dev/fuse device")

    caps = set(scorpio.get("cap_add") or [])
    for req_cap in ("SYS_ADMIN", "DAC_READ_SEARCH"):
        if req_cap not in caps:
            errors.append(f"compose.worker.yaml: scorpiofs missing cap_add {req_cap}")

    if "apparmor:unconfined" not in (scorpio.get("security_opt") or []):
        errors.append("compose.worker.yaml: scorpiofs missing security_opt apparmor:unconfined")

    # buck2 checks
    buck2 = services["buck2"]
    buck2_src = find_bind_mount_source(buck2, "/var/lib/scorpiofs/store", "rslave")
    if buck2_src is None:
        errors.append("compose.worker.yaml: buck2 must bind-mount /var/lib/scorpiofs/store with propagation=rslave")
    if not has_volume_mount(buck2, "orion-buck2-state", "/var/lib/orion-buck2-state"):
        errors.append("compose.worker.yaml: buck2 must mount orion-buck2-state at /var/lib/orion-buck2-state")
    if not has_volume_mount(buck2, "orion-worker-attempts", "/var/lib/orion-worker/attempts"):
        errors.append("compose.worker.yaml: buck2 must mount shared orion-worker-attempts at /var/lib/orion-worker/attempts")

    # orion-worker checks
    worker = services["orion-worker"]
    worker_src = find_bind_mount_source(worker, "/var/lib/scorpiofs/store", "rslave")
    if worker_src is None:
        errors.append("compose.worker.yaml: orion-worker must bind-mount /var/lib/scorpiofs/store with propagation=rslave")
    if not has_volume_mount(worker, "orion-worker-attempts", "/var/lib/orion-worker/attempts"):
        errors.append("compose.worker.yaml: orion-worker must mount shared orion-worker-attempts at /var/lib/orion-worker/attempts")
    depends = worker.get("depends_on") or {}
    for upstream in ("orion-server", "mst2-fixture", "scorpiofs", "buck2"):
        dep_cfg = depends.get(upstream)
        if not isinstance(dep_cfg, dict) or dep_cfg.get("condition") != "service_healthy":
            errors.append(
                f"compose.worker.yaml: orion-worker must depend on {upstream} with condition: service_healthy"
            )

    # Shared host source invariant across rshared (scorpiofs) and rslave (buck2, orion-worker)
    if scorpio_src is not None and buck2_src is not None and scorpio_src != buck2_src:
        errors.append(
            f"compose.worker.yaml: buck2 rslave source ({buck2_src!r}) must match scorpiofs rshared source ({scorpio_src!r})"
        )
    if scorpio_src is not None and worker_src is not None and scorpio_src != worker_src:
        errors.append(
            f"compose.worker.yaml: orion-worker rslave source ({worker_src!r}) must match scorpiofs rshared source ({scorpio_src!r})"
        )


validate_dockerfile_server(root / "deploy" / "Dockerfile.server")
validate_dockerfile_worker(root / "deploy" / "Dockerfile.worker")
validate_dockerfile_buck2(root / "deploy" / "Dockerfile.buck2")
validate_scorpio_toml_example(root / "deploy" / "worker-scorpio.toml.example")
validate_worker_env_example(root / "deploy" / "orion-worker.env.example")
validate_worker_compose_semantics()

if errors:
    for err in errors:
        print(f"ERROR: {err}", file=sys.stderr)
    sys.exit(1)

print(f"OK: default worker deploy bundle validated ({root})")
PY
  rm -rf -- "$tmp_dir"
  return "$rc"
}

assert_pass() {
  local label="$1"
  shift
  if ! "$@" >/dev/null 2>&1; then
    echo "SELF-TEST FAIL (expected pass): ${label}" >&2
    "$@" || true
    return 1
  fi
}

assert_fail() {
  local label="$1"
  shift
  if "$@" >/dev/null 2>&1; then
    echo "SELF-TEST FAIL (expected fail, but passed): ${label}" >&2
    return 1
  fi
}

run_cli_compose() {
  bash "${SCRIPT_PATH}" --check-compose "$@"
}

run_cli_default() {
  ORION_DEPLOY_ROOT="$1" bash "${SCRIPT_PATH}"
}

run_self_test() {
  require_cmd docker || return 1
  require_cmd python3 || return 1

  local tmp_dir=""
  make_private_tmpdir tmp_dir

  # ---- 1. Compose --check-compose positive & negative fixtures ----
  local valid_env="${tmp_dir}/valid.env"
  cat >"$valid_env" <<'EOF'
TEST_DB_PASSWORD=dummy-test-password
EOF

  local good_compose="${tmp_dir}/good.yaml"
  local comment_priv_example
  comment_priv_example="/ho""me/example/not-active"
  cat >"$good_compose" <<EOF
# Comment-only line mentioning ${comment_priv_example} and docker.sock is ignored.
networks:
  isolated-net:
    driver: bridge
services:
  app:
    image: alpine:3.20
    networks:
      - isolated-net
    environment:
      APP_PASSWORD: \${TEST_DB_PASSWORD:?TEST_DB_PASSWORD is required}
      APP_JWT_ISSUER: https://orion2.internal/issuer
      APP_SECRET_FILE: /run/secrets/app_secret
    ports:
      - "127.0.0.1:18080:8080"
EOF
  assert_pass "compose positive fixture (with harmless comment)" run_cli_compose "$good_compose" --env-file "$valid_env"

  # Negative: missing required env var (isolated from caller env)
  local empty_env="${tmp_dir}/empty.env"
  : >"$empty_env"
  assert_fail "compose missing required env var" env -u TEST_DB_PASSWORD bash "${SCRIPT_PATH}" --check-compose "$good_compose" --env-file "$empty_env"

  # Negative: invalid compose YAML syntax
  local bad_syntax="${tmp_dir}/bad-syntax.yaml"
  printf 'services:\n  app: [unclosed\n' >"$bad_syntax"
  assert_fail "compose invalid YAML syntax" run_cli_compose "$bad_syntax" --env-file "$valid_env"

  # Negative: docker.sock mount (short syntax)
  local bad_sock="${tmp_dir}/bad-sock.yaml"
  cat >"$bad_sock" <<'EOF'
services:
  app:
    image: alpine:3.20
    volumes:
      - /var/run/docker.sock:/var/run/docker.sock
EOF
  assert_fail "compose docker.sock mount" run_cli_compose "$bad_sock"

  # Negative: network_mode: host
  local bad_host_net="${tmp_dir}/bad-host-net.yaml"
  cat >"$bad_host_net" <<'EOF'
services:
  app:
    image: alpine:3.20
    network_mode: host
EOF
  assert_fail "compose network_mode host" run_cli_compose "$bad_host_net"

  # Negative: non-loopback published port (implicit 0.0.0.0)
  local bad_port_any="${tmp_dir}/bad-port-any.yaml"
  cat >"$bad_port_any" <<'EOF'
services:
  app:
    image: alpine:3.20
    ports:
      - "18080:8080"
EOF
  assert_fail "compose implicit 0.0.0.0 port" run_cli_compose "$bad_port_any"

  # Negative: explicit 0.0.0.0 published port
  local bad_port_zero="${tmp_dir}/bad-port-zero.yaml"
  cat >"$bad_port_zero" <<'EOF'
services:
  app:
    image: alpine:3.20
    ports:
      - "0.0.0.0:18080:8080"
EOF
  assert_fail "compose explicit 0.0.0.0 port" run_cli_compose "$bad_port_zero"

  # Negative: long-syntax non-loopback port
  local bad_port_long="${tmp_dir}/bad-port-long.yaml"
  cat >"$bad_port_long" <<'EOF'
services:
  app:
    image: alpine:3.20
    ports:
      - target: 8080
        published: "18080"
        host_ip: 192.168.1.10
EOF
  assert_fail "compose long-syntax non-loopback port" run_cli_compose "$bad_port_long"

  # Negative: hardcoded secret literal in sensitive env key
  local bad_secret_literal="${tmp_dir}/bad-secret-literal.yaml"
  cat >"$bad_secret_literal" <<'EOF'
services:
  app:
    image: alpine:3.20
    environment:
      POSTGRES_PASSWORD: hardcoded-secret-value
EOF
  assert_fail "compose hardcoded secret literal" run_cli_compose "$bad_secret_literal"

  # Negative: flow-style YAML hardcoded secret
  local bad_secret_flow="${tmp_dir}/bad-secret-flow.yaml"
  cat >"$bad_secret_flow" <<'EOF'
services:
  app:
    image: alpine:3.20
    environment: {POSTGRES_PASSWORD: hardcoded-flow-secret}
EOF
  assert_fail "compose flow-style hardcoded secret" run_cli_compose "$bad_secret_flow"

  # Negative: YAML extension anchor hardcoded secret
  local bad_secret_ext="${tmp_dir}/bad-secret-ext.yaml"
  cat >"$bad_secret_ext" <<'EOF'
x-common-env: &common-env
  POSTGRES_PASSWORD: anchored-hardcoded-secret
services:
  app:
    image: alpine:3.20
    environment:
      <<: *common-env
EOF
  assert_fail "compose YAML extension hardcoded secret" run_cli_compose "$bad_secret_ext"

  # Negative: default fallback secret in sensitive env key
  local bad_secret_default="${tmp_dir}/bad-secret-default.yaml"
  cat >"$bad_secret_default" <<'EOF'
services:
  app:
    image: alpine:3.20
    environment:
      POSTGRES_PASSWORD: ${TEST_DB_PASSWORD:-fallback-secret}
EOF
  assert_fail "compose default fallback secret" run_cli_compose "$bad_secret_default"

  # Negative: hardcoded credential in URI
  local bad_uri_secret="${tmp_dir}/bad-uri-secret.yaml"
  cat >"$bad_uri_secret" <<'EOF'
services:
  app:
    image: alpine:3.20
    environment:
      DATABASE_URL: postgres://user:plainpass@db:5432/app
EOF
  assert_fail "compose hardcoded URI password" run_cli_compose "$bad_uri_secret"

  # Negative: hardcoded credential in build.args
  local bad_build_arg="${tmp_dir}/bad-build-arg.yaml"
  cat >"$bad_build_arg" <<'EOF'
services:
  app:
    build: {context: ., args: {PASSWORD: hardcoded-build-arg-value}}
EOF
  assert_fail "compose hardcoded build.args secret" run_cli_compose "$bad_build_arg"

  # Negative: inline include pointing to child YAML with private absolute path
  local inc_dir="${tmp_dir}/inc-inline"
  mkdir -p "$inc_dir"
  local fake_priv_dir
  fake_priv_dir="/ho""me/alice/project"
  cat >"${inc_dir}/child.yaml" <<EOF
services:
  child:
    image: alpine:3.20
    volumes:
      - ${fake_priv_dir}:/work:ro
EOF
  cat >"${inc_dir}/parent.yaml" <<'EOF'
include: child.yaml
services:
  app:
    image: alpine:3.20
EOF
  assert_fail "compose inline include private absolute path" run_cli_compose "${inc_dir}/parent.yaml"

  # Negative: inline include with spaces pointing to child YAML with private absolute path
  local inc_space="${tmp_dir}/inc-space"
  mkdir -p "$inc_space"
  cat >"${inc_space}/child config.yaml" <<EOF
services:
  spaced:
    image: alpine:3.20
    volumes:
      - ${fake_priv_dir}/private:/work:ro
EOF
  cat >"${inc_space}/parent.yaml" <<'EOF'
include: "child config.yaml"
services:
  app:
    image: alpine:3.20
EOF
  assert_fail "compose include with space filename private absolute path" run_cli_compose "${inc_space}/parent.yaml"

  # Negative: nested include list pointing to grandchild YAML with private absolute path
  local inc_nested="${tmp_dir}/inc-nested"
  mkdir -p "$inc_nested"
  cat >"${inc_nested}/grandchild.yaml" <<EOF
services:
  gc:
    image: alpine:3.20
    volumes:
      - ${fake_priv_dir}:/gc:ro
EOF
  cat >"${inc_nested}/mid.yaml" <<'EOF'
include: [grandchild.yaml]
services:
  mid:
    image: alpine:3.20
EOF
  cat >"${inc_nested}/root.yaml" <<'EOF'
include:
  - path: mid.yaml
services:
  root:
    image: alpine:3.20
EOF
  assert_fail "compose nested include private absolute path" run_cli_compose "${inc_nested}/root.yaml"

  # Negative: private absolute path (ASCII and non-ASCII account names)
  local bad_private_path="${tmp_dir}/bad-private-path.yaml"
  cat >"$bad_private_path" <<EOF
services:
  app:
    image: alpine:3.20
    volumes:
      - ${fake_priv_dir}:/work:ro
EOF
  assert_fail "compose private absolute path" run_cli_compose "$bad_private_path"

  local bad_private_unicode="${tmp_dir}/bad-private-unicode.yaml"
  local fake_priv_unicode
  fake_priv_unicode="/ho""me/用户/project"
  cat >"$bad_private_unicode" <<EOF
services:
  app:
    image: alpine:3.20
    volumes:
      - ${fake_priv_unicode}:/work:ro
EOF
  assert_fail "compose unicode private absolute path" run_cli_compose "$bad_private_unicode"

  # ---- 2. Default worker deploy mode positive & negative fixtures ----
  local fake_ws="${tmp_dir}/workspace"
  local fake_repo="${fake_ws}/orion2"
  local fake_scorpio="${fake_ws}/scorpiofs"
  mkdir -p "${fake_repo}/deploy" "${fake_scorpio}"
  printf 'FROM scratch\n' >"${fake_scorpio}/Dockerfile"
  cp "${REPO_ROOT}/deploy/Dockerfile.server" "${fake_repo}/deploy/"
  cp "${REPO_ROOT}/deploy/Dockerfile.worker" "${fake_repo}/deploy/"
  cp "${REPO_ROOT}/deploy/Dockerfile.buck2" "${fake_repo}/deploy/"
  cp "${REPO_ROOT}/deploy/compose.worker.yaml" "${fake_repo}/deploy/"
  cp "${REPO_ROOT}/deploy/worker-scorpio.toml.example" "${fake_repo}/deploy/"
  cp "${REPO_ROOT}/deploy/orion-worker.env.example" "${fake_repo}/deploy/"

  # Verify default mode leaves zero temporary directories behind in TMPDIR
  local clean_tmp="${tmp_dir}/clean-tmpdir-check"
  mkdir -p "$clean_tmp"
  assert_pass "default mode positive repo copy" env TMPDIR="$clean_tmp" ORION_DEPLOY_ROOT="$fake_repo" bash "${SCRIPT_PATH}"
  if [[ -n "$(ls -A "$clean_tmp")" ]]; then
    echo "SELF-TEST FAIL: default mode leaked temp files in TMPDIR: $(ls -A "$clean_tmp")" >&2
    return 1
  fi

  # Negative: missing scorpiofs Dockerfile
  mv "${fake_scorpio}/Dockerfile" "${fake_scorpio}/Dockerfile.bak"
  assert_fail "default mode missing scorpiofs Dockerfile" run_cli_default "$fake_repo"
  mv "${fake_scorpio}/Dockerfile.bak" "${fake_scorpio}/Dockerfile"

  # Negative: rshared removed from scorpiofs mount
  sed 's/propagation: rshared/propagation: rprivate/' "${fake_repo}/deploy/compose.worker.yaml" >"${fake_repo}/deploy/compose.worker.yaml.tmp"
  mv "${fake_repo}/deploy/compose.worker.yaml.tmp" "${fake_repo}/deploy/compose.worker.yaml"
  assert_fail "default mode missing scorpiofs rshared" run_cli_default "$fake_repo"
  cp "${REPO_ROOT}/deploy/compose.worker.yaml" "${fake_repo}/deploy/"

  # Negative: rslave removed from buck2/orion-worker mount
  sed 's/propagation: rslave/propagation: rprivate/' "${fake_repo}/deploy/compose.worker.yaml" >"${fake_repo}/deploy/compose.worker.yaml.tmp"
  mv "${fake_repo}/deploy/compose.worker.yaml.tmp" "${fake_repo}/deploy/compose.worker.yaml"
  assert_fail "default mode missing rslave" run_cli_default "$fake_repo"
  cp "${REPO_ROOT}/deploy/compose.worker.yaml" "${fake_repo}/deploy/"

  # Negative: rslave bind mount points to a different host source than scorpiofs rshared
  python3 - "${fake_repo}/deploy/compose.worker.yaml" <<'PY'
import sys
from pathlib import Path
p = Path(sys.argv[1])
txt = p.read_text(encoding="utf-8")
old = "source: ${SCORPIO_HOST_STORE_DIR:?SCORPIO_HOST_STORE_DIR is required}"
first = txt.find(old)
second = txt.find(old, first + len(old))
assert first != -1 and second != -1
txt = txt[:second] + "source: /tmp/other-store-dir" + txt[second + len(old):]
p.write_text(txt, encoding="utf-8")
PY
  assert_fail "default mode mismatched rshared/rslave host source" run_cli_default "$fake_repo"
  cp "${REPO_ROOT}/deploy/compose.worker.yaml" "${fake_repo}/deploy/"

  # Negative: Dockerfile.server spoofed echo HEALTHCHECK
  sed 's|CMD \["/usr/local/bin/orion-server", "health-check", "--ready"\]|CMD echo /usr/local/bin/orion-server health-check --ready|' "${fake_repo}/deploy/Dockerfile.server" >"${fake_repo}/deploy/Dockerfile.server.tmp"
  mv "${fake_repo}/deploy/Dockerfile.server.tmp" "${fake_repo}/deploy/Dockerfile.server"
  assert_fail "default mode Dockerfile.server echo HEALTHCHECK spoof" run_cli_default "$fake_repo"
  cp "${REPO_ROOT}/deploy/Dockerfile.server" "${fake_repo}/deploy/"

  # Negative: Dockerfile.buck2 missing sha256sum
  sed 's/sha256sum/true/' "${fake_repo}/deploy/Dockerfile.buck2" >"${fake_repo}/deploy/Dockerfile.buck2.tmp"
  mv "${fake_repo}/deploy/Dockerfile.buck2.tmp" "${fake_repo}/deploy/Dockerfile.buck2"
  assert_fail "default mode Dockerfile.buck2 missing sha256sum" run_cli_default "$fake_repo"
  cp "${REPO_ROOT}/deploy/Dockerfile.buck2" "${fake_repo}/deploy/"

  # Negative: Dockerfile.buck2 curl -o /tmp/file (no -f) HEALTHCHECK spoof
  sed 's|CMD \["curl", "-fsS", "--max-time", "2", "http://127.0.0.1:2730/health"\]|CMD ["curl", "-o", "/tmp/file", "http://127.0.0.1:2730/health"]|' "${fake_repo}/deploy/Dockerfile.buck2" >"${fake_repo}/deploy/Dockerfile.buck2.tmp"
  mv "${fake_repo}/deploy/Dockerfile.buck2.tmp" "${fake_repo}/deploy/Dockerfile.buck2"
  assert_fail "default mode Dockerfile.buck2 curl -o /tmp/file spoof" run_cli_default "$fake_repo"
  cp "${REPO_ROOT}/deploy/Dockerfile.buck2" "${fake_repo}/deploy/"

  # Negative: Dockerfile.buck2 curl -o -f HEALTHCHECK spoof
  sed 's|CMD \["curl", "-fsS", "--max-time", "2", "http://127.0.0.1:2730/health"\]|CMD ["curl", "-o", "-f", "http://127.0.0.1:2730/health"]|' "${fake_repo}/deploy/Dockerfile.buck2" >"${fake_repo}/deploy/Dockerfile.buck2.tmp"
  mv "${fake_repo}/deploy/Dockerfile.buck2.tmp" "${fake_repo}/deploy/Dockerfile.buck2"
  assert_fail "default mode Dockerfile.buck2 curl -o -f spoof" run_cli_default "$fake_repo"
  cp "${REPO_ROOT}/deploy/Dockerfile.buck2" "${fake_repo}/deploy/"

  # Negative: worker-scorpio.toml.example non-empty auth_token
  sed 's/auth_token = ""/auth_token = "leaked-token"/' "${fake_repo}/deploy/worker-scorpio.toml.example" >"${fake_repo}/deploy/worker-scorpio.toml.example.tmp"
  mv "${fake_repo}/deploy/worker-scorpio.toml.example.tmp" "${fake_repo}/deploy/worker-scorpio.toml.example"
  assert_fail "default mode non-empty scorpio auth_token" run_cli_default "$fake_repo"
  cp "${REPO_ROOT}/deploy/worker-scorpio.toml.example" "${fake_repo}/deploy/"

  # Negative: orion-worker.env.example inline secret key
  printf '\nORION_WORKER_JWT=dummy\n' >>"${fake_repo}/deploy/orion-worker.env.example"
  assert_fail "default mode inline JWT in env example" run_cli_default "$fake_repo"
  cp "${REPO_ROOT}/deploy/orion-worker.env.example" "${fake_repo}/deploy/"

  echo "OK: check-worker-deploy.sh --self-test passed (29 cases + zero-temp-leak check)"
}

main() {
  if [[ $# -eq 0 ]]; then
    check_default_worker_deploy "$REPO_ROOT"
    return 0
  fi

  case "$1" in
    --self-test)
      if [[ $# -ne 1 ]]; then
        usage
        return 2
      fi
      run_self_test
      ;;
    --check-compose)
      shift
      if [[ $# -lt 1 ]]; then
        usage
        return 2
      fi
      local compose_file="$1"
      shift
      local env_file=""
      while [[ $# -gt 0 ]]; do
        case "$1" in
          --env-file)
            if [[ $# -lt 2 ]]; then
              usage
              return 2
            fi
            env_file="$2"
            shift 2
            ;;
          *)
            usage
            return 2
            ;;
        esac
      done
      check_compose "$compose_file" "$env_file"
      ;;
    -h|--help)
      usage
      ;;
    *)
      usage
      return 2
      ;;
  esac
}

main "$@"
