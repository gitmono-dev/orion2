#!/usr/bin/env python3
"""Verify restart fencing and active-only lease replay in local staging."""

from __future__ import annotations

import argparse
import os
from pathlib import Path
import re
import signal
import socket
import subprocess
import sys
import time


ID_RE = re.compile(r"[A-Za-z0-9][A-Za-z0-9._-]{0,127}")
RUN_ID_RE = re.compile(r"[a-z0-9][a-z0-9-]{0,47}")


class LeaseError(ValueError):
    pass


def validate_id(value: str) -> str:
    if ID_RE.fullmatch(value) is None or ".." in value:
        raise LeaseError("invalid-id")
    return value


def postgres(run_id: str, database: str, sql: str) -> str:
    if RUN_ID_RE.fullmatch(run_id) is None or not re.fullmatch(
        r"ors_lease_recovery_[a-z0-9_]+", database
    ):
        raise LeaseError("invalid-database")
    result = subprocess.run(
        [
            "docker", "exec", f"orion2-{run_id}-postgres-1", "psql", "-U", "orion2",
            "-d", database, "-tAX", "-v", "ON_ERROR_STOP=1", "-c", sql,
        ],
        capture_output=True, text=True, timeout=10, check=False,
    )
    if result.returncode != 0:
        raise LeaseError("database-query")
    return result.stdout.removesuffix("\n")


def lock_key(run_id: str) -> int:
    value = 0xCBF29CE484222325
    for byte in f"staging-worker-{run_id}".encode():
        value = ((value ^ byte) * 0x100000001B3) & 0xFFFFFFFFFFFFFFFF
    return value - (1 << 64) if value >= 1 << 63 else value


def wait_lock(run_id: str, database: str, expected: int) -> None:
    key = lock_key(run_id)
    sql = (
        "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' "
        f"AND granted AND ((classid::bigint << 32) | objid::bigint) = {key}"
    )
    for _ in range(300):
        if postgres(run_id, database, sql) == str(expected):
            return
        time.sleep(0.1)
    raise LeaseError("advisory-lock-timeout")


def ready() -> bool:
    try:
        with socket.create_connection(("127.0.0.1", 8080), timeout=1) as connection:
            connection.settimeout(5)
            connection.sendall(
                b"GET /v1/ready HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n"
            )
            response = connection.recv(256)
    except OSError:
        return False
    return response.startswith(b"HTTP/1.1 200 ")


def wait_ready() -> None:
    for _ in range(300):
        if ready():
            return
        time.sleep(0.1)
    raise LeaseError("restart-not-ready")


def wait_original_exit(pid: int) -> None:
    for _ in range(300):
        try:
            status = Path(f"/proc/{pid}/stat").read_text(encoding="ascii").split(") ", 1)[1][0]
        except (OSError, IndexError):
            status = "Z"
        if status == "Z":
            break
        time.sleep(0.05)
    else:
        raise LeaseError("original-server-stop-timeout")
    for _ in range(100):
        with socket.socket() as connection:
            connection.settimeout(0.1)
            if connection.connect_ex(("127.0.0.1", 8080)) != 0:
                return
        time.sleep(0.05)
    raise LeaseError("original-listener-stop-timeout")


def wait_exit(process: subprocess.Popen[bytes]) -> None:
    try:
        status = process.wait(timeout=35)
    except subprocess.TimeoutExpired as error:
        raise LeaseError("server-stop-timeout") from error
    if status != 0:
        raise LeaseError("server-stop-nonzero")


def restart_server(args: argparse.Namespace) -> subprocess.Popen[bytes]:
    secret = args.work / "secrets/database-url"
    if not secret.is_file() or secret.is_symlink():
        raise LeaseError("database-url-file")
    if secret.stat().st_mode & 0o077:
        raise LeaseError("database-url-permissions")
    environment = os.environ.copy()
    environment.update({
        "ORION_LISTEN": "127.0.0.1:8080",
        "ORION_DATABASE_URL_FILE": str(secret),
        "ORION_JWT_HMAC_SECRET_FILE": str(args.work / "secrets/jwt-hmac"),
        "ORION_JWT_ISSUER": "https://orion2.internal/issuer",
        "ORION_JWT_AUDIENCE": "orion.v1.server",
        "ORION_JWT_CURRENT_KEY_ID": "orion2-current",
        "ORION_S3_ENDPOINT": args.s3_endpoint,
        "ORION_S3_BUCKET": args.bucket,
        "ORION_S3_ACCESS_KEY_ID_FILE": str(args.work / "secrets/s3-access"),
        "ORION_S3_SECRET_ACCESS_KEY_FILE": str(args.work / "secrets/s3-secret"),
        "ORION_DB_MAX_CONNECTIONS": "2",
        "ORION_MIGRATION_TIMEOUT_SECONDS": "60",
        "ORION_SHUTDOWN_TIMEOUT_SECONDS": os.environ.get(
            "ORION_STAGING_SHUTDOWN_TIMEOUT_SECONDS", "10"
        ),
        "ORION_LOCK_KEY": f"staging-worker-{args.run_id}",
    })
    environment.pop("ORION_DATABASE_URL", None)
    log = (args.work / "server.log").open("ab", buffering=0)
    process = subprocess.Popen(
        [args.server_bin], env=environment, stdout=log, stderr=log,
    )
    log.close()
    return process


def incomplete_state(args: argparse.Namespace, attempt: str, expected_status: str) -> None:
    if expected_status not in {"leased", "running", "pending", "failed"}:
        raise LeaseError("invalid-incomplete-status")
    state = postgres(
        args.run_id, args.database,
        "SELECT (SELECT status || '|' || CASE WHEN completed_at IS NULL "
        "THEN 'incomplete' ELSE 'completed' END FROM build_attempts "
        f"WHERE attempt_id = '{attempt}') || '|' || "
        "(SELECT count(*) FROM build_log_cursors WHERE latest_committed_sequence > 0) || '|' || "
        "(SELECT count(*) FROM target_statuses WHERE status = 'success')",
    )
    if state != f"{expected_status}|incomplete|0|0":
        raise LeaseError(f"partial-completion:{attempt}:{state}")


def recover(args: argparse.Namespace) -> None:
    active_attempt, active_lease, expired_attempt, expired_lease, fence_session = (
        validate_id(value) for value in (
            args.active_attempt, args.active_lease, args.expired_attempt,
            args.expired_lease, args.fence_session,
        )
    )
    key = lock_key(args.run_id)
    fence_session = postgres(
        args.run_id, args.database,
        "SELECT session_id FROM worker_sessions WHERE worker_id = 'worker-fence' "
        "AND status = 'connected'",
    )
    if fence_session != args.fence_session:
        raise LeaseError("external-fence-session")
    initial_lock = postgres(
        args.run_id, args.database,
        "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND granted "
        f"AND ((classid::bigint << 32) | objid::bigint) = {key}",
    )
    if initial_lock != "1":
        raise LeaseError("initial-advisory-lock")
    os.kill(args.server_pid, signal.SIGTERM)
    wait_lock(args.run_id, args.database, 0)
    wait_original_exit(args.server_pid)
    print("local staging lease: stop released dedicated advisory lock", flush=True)
    replacement = restart_server(args)
    (args.work / "replacement-server.pid").write_text(
        f"{replacement.pid}\n", encoding="ascii"
    )
    try:
        wait_ready()
        wait_lock(args.run_id, args.database, 1)
        state = postgres(
            args.run_id, args.database,
            "SELECT (SELECT status FROM worker_sessions "
            f"WHERE session_id = '{fence_session}') || '|' || "
            "(SELECT count(*) FROM dispatch_leases WHERE status IN ('claimed', 'acked')) || '|' || "
            "(SELECT count(*) FROM dispatch_leases) || '|' || "
            f"(SELECT status FROM dispatch_leases WHERE lease_id = '{expired_lease}')",
        )
        if state != "disconnected|1|2|expired":
            raise LeaseError("fence-or-active-only-replay")
        for attempt, lease, expected_status in (
            (active_attempt, active_lease, "running"),
            (expired_attempt, expired_lease, "pending"),
        ):
            incomplete_state(args, attempt, expected_status)
        print(
            "local staging lease: lock=reacquired session=fenced replay=active-only "
            "expired=not-replayed leases=2",
            flush=True,
        )
        if replacement.poll() is not None:
            raise LeaseError("replacement-server-stopped")
    except BaseException:
        replacement.terminate()
        try:
            replacement.wait(timeout=10)
        except subprocess.TimeoutExpired:
            replacement.kill()
            replacement.wait(timeout=5)
        raise


def verify_stale(args: argparse.Namespace) -> None:
    active_attempt, active_lease, expired_attempt, expired_lease = (
        validate_id(value) for value in (
            args.active_attempt, args.active_lease, args.expired_attempt, args.expired_lease,
        )
    )
    state = postgres(
        args.run_id, args.database,
        "SELECT (SELECT count(*) FROM dispatch_leases) || '|' || "
        f"(SELECT status FROM dispatch_leases WHERE lease_id = '{active_lease}') || '|' || "
        f"(SELECT status FROM dispatch_leases WHERE lease_id = '{expired_lease}')",
    )
    if state not in {"2|claimed|expired", "2|acked|expired"}:
        raise LeaseError(f"stale-lease-state:{state}")
    incomplete_state(args, active_attempt, "running")
    incomplete_state(args, expired_attempt, "pending")
    for attempt in (active_attempt, expired_attempt):
        result = subprocess.run(
            [
                "docker", "exec", f"orion2-{args.run_id}-rustfs-init-1", "/usr/bin/rc", "stat",
                f"rustfs/{args.bucket}/environment/env01/build/{attempt}/log/1.json",
            ],
            capture_output=True, text=True, timeout=10, check=False,
        )
        if result.returncode == 0 or result.stdout.strip():
            raise LeaseError("partial-chunk")
        if "not found" not in (result.stderr + result.stdout).lower() and "does not exist" not in (
            result.stderr + result.stdout
        ).lower():
            raise LeaseError("chunk-check")
    print("local staging lease: stale-worker=stale_lease no-partial-completion leases=2", flush=True)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("mode", choices=("restart", "verify-stale"))
    parser.add_argument("--work", required=True, type=Path)
    parser.add_argument("--run-id", required=True)
    parser.add_argument("--database", required=True)
    parser.add_argument("--bucket", required=True)
    parser.add_argument("--active-attempt", required=True)
    parser.add_argument("--active-lease", required=True)
    parser.add_argument("--expired-attempt", required=True)
    parser.add_argument("--expired-lease", required=True)
    parser.add_argument("--fence-session", required=True)
    parser.add_argument("--server-pid", required=True, type=int)
    parser.add_argument("--server-bin", required=True, type=Path)
    parser.add_argument("--s3-endpoint", required=True)
    args = parser.parse_args()
    try:
        if args.mode == "restart":
            recover(args)
        else:
            verify_stale(args)
        return 0
    except (LeaseError, OSError, subprocess.SubprocessError) as error:
        print(f"local staging lease rejected: {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
