#!/usr/bin/env python3
"""Inject bounded dependency faults into a run-scoped local staging server."""

from __future__ import annotations

import argparse
import json
import os
from pathlib import Path
import re
import signal
import socket
import subprocess
import threading
import time


RUN_ID_RE = re.compile(r"[a-z0-9][a-z0-9-]{0,47}")
ID_RE = re.compile(r"[A-Za-z0-9][A-Za-z0-9._-]{0,127}")
DATABASE_RE = re.compile(r"ors_dependency_failure_[a-z0-9_]+")
BUCKET_RE = re.compile(r"or2-dependency-failure-[a-z0-9][a-z0-9-]{0,47}")
READY = {"namespace": "orion.v1", "version": 1, "status": "ready"}
UNAVAILABLE = {"namespace": "orion.v1", "version": 1, "status": "unavailable"}


class RecoveryError(ValueError):
    pass


def validated_database_url(path: Path, database: str, port: int) -> str:
    if not path.is_file() or path.is_symlink() or path.stat().st_mode & 0o077:
        raise RecoveryError("database-url-file")
    value = path.read_text(encoding="utf-8").strip()
    if re.fullmatch(
        rf"postgresql://[A-Za-z0-9_]+:[0-9a-f]{{48}}@127\.0\.0\.1:{port}/{re.escape(database)}",
        value,
    ) is None:
        raise RecoveryError("database-url")
    return value


def postgres(run_id: str, database: str, sql: str) -> str:
    result = subprocess.run(
        [
            "docker", "exec", f"orion2-{run_id}-postgres-1", "psql", "-U", "orion2",
            "-d", database, "-tAX", "-v", "ON_ERROR_STOP=1", "-c", sql,
        ],
        capture_output=True, text=True, timeout=10, check=False,
    )
    if result.returncode != 0:
        raise RecoveryError("database-query")
    return result.stdout.removesuffix("\n")


def readiness(port: int = 8080) -> tuple[int, dict[str, object]]:
    try:
        with socket.create_connection(("127.0.0.1", port), timeout=2) as connection:
            connection.settimeout(5)
            connection.sendall(
                b"GET /v1/ready HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n"
            )
            response = bytearray()
            while len(response) <= 16384:
                chunk = connection.recv(2048)
                if not chunk:
                    break
                response.extend(chunk)
    except OSError as error:
        raise RecoveryError("readiness-connection") from error
    header, separator, body = bytes(response).partition(b"\r\n\r\n")
    try:
        status = int(header.split(b" ", 2)[1])
        document = json.loads(body)
    except (ValueError, json.JSONDecodeError) as error:
        raise RecoveryError("readiness-response") from error
    if not separator or not isinstance(document, dict) or len(response) > 16384:
        raise RecoveryError("readiness-response")
    return status, document


def wait_ready(
    expected_status: int, expected: dict[str, object], pid: int, stage: str
) -> None:
    for _ in range(300):
        try:
            if readiness() == (expected_status, expected):
                return
        except RecoveryError:
            pass
        try:
            os.kill(pid, 0)
        except OSError as error:
            raise RecoveryError("server-exited-during-dependency-failure") from error
        time.sleep(0.1)
    if stage == "restart":
        raise RecoveryError(f"server-restart-not-ready-status-{readiness()[0]}")
    raise RecoveryError(f"readiness-timeout-{stage}")


class FaultProxy:
    """A loopback byte-forwarding proxy with a bounded gate for injected stalls."""

    def __init__(self, upstream_port: int) -> None:
        if not 1 <= upstream_port <= 65535:
            raise RecoveryError("upstream-port")
        self.upstream_port = upstream_port
        self.stall = threading.Event()
        self.stopping = threading.Event()
        self.listener = socket.socket()
        self.listener.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        self.listener.bind(("127.0.0.1", 0))
        self.listener.listen(16)
        self.listener.settimeout(0.2)
        self.port = self.listener.getsockname()[1]
        self.connections: set[socket.socket] = set()
        self.lock = threading.Lock()
        self.thread = threading.Thread(target=self._accept, daemon=True)
        self.thread.start()

    def _accept(self) -> None:
        while not self.stopping.is_set():
            try:
                client, _ = self.listener.accept()
                upstream = socket.create_connection(("127.0.0.1", self.upstream_port), timeout=2)
            except (TimeoutError, OSError):
                continue
            client.settimeout(0.2)
            upstream.settimeout(0.2)
            with self.lock:
                self.connections.update((client, upstream))
            threading.Thread(target=self._forward, args=(client, upstream), daemon=True).start()
            threading.Thread(target=self._forward, args=(upstream, client), daemon=True).start()

    def _forward(self, source: socket.socket, destination: socket.socket) -> None:
        try:
            while not self.stopping.is_set():
                if self.stall.wait(0.05):
                    continue
                try:
                    data = source.recv(16384)
                except TimeoutError:
                    continue
                if not data:
                    break
                destination.sendall(data)
        except OSError:
            pass
        finally:
            for connection in (source, destination):
                try:
                    connection.shutdown(socket.SHUT_RDWR)
                except OSError:
                    pass

    def close(self) -> None:
        self.stopping.set()
        self.listener.close()
        self.thread.join(timeout=3)
        with self.lock:
            connections = list(self.connections)
        for connection in connections:
            try:
                connection.close()
            except OSError:
                pass
        if self.thread.is_alive():
            raise RecoveryError("fault-proxy-cleanup")


def advisory_lock_key(run_id: str) -> int:
    value = 0xCBF29CE484222325
    for byte in f"staging-worker-{run_id}".encode():
        value = ((value ^ byte) * 0x100000001B3) & 0xFFFFFFFFFFFFFFFF
    return value - (1 << 64) if value >= 1 << 63 else value


def unchanged_state(run_id: str, database: str, bucket: str, attempt: str) -> str:
    state = postgres(
        run_id, database,
        "SELECT (SELECT status || '|' || (completed_at IS NULL) FROM build_attempts "
        f"WHERE attempt_id = '{attempt}') || '|' || "
        "(SELECT count(*) FROM build_log_cursors) || '|' || "
        "(SELECT count(*) FROM target_statuses WHERE status = 'success')",
    )
    if state != "pending|true|0|0":
        raise RecoveryError("forged-completion")
    for key in ("1.json", "manifest.json"):
        result = subprocess.run(
            [
                "docker", "exec", f"orion2-{run_id}-rustfs-init-1", "/usr/bin/rc", "stat",
                f"rustfs/{bucket}/environment/env01/build/{attempt}/log/{key}",
            ],
            capture_output=True, text=True, timeout=10, check=False,
        )
        if result.returncode == 0 or result.stdout.strip():
            raise RecoveryError("forged-log-object")
        error = (result.stderr + result.stdout).lower()
        if "not found" not in error and "does not exist" not in error and "no such" not in error:
            raise RecoveryError("log-object-check")
    return state


def wait_server_exit(pid: int) -> None:
    for _ in range(200):
        try:
            status = Path(f"/proc/{pid}/stat").read_text(encoding="ascii").split(") ", 1)[1][0]
        except (OSError, IndexError):
            status = "Z"
        if status == "Z":
            break
        time.sleep(0.05)
    else:
        raise RecoveryError("server-shutdown-timeout")
    for _ in range(100):
        with socket.socket() as connection:
            connection.settimeout(0.1)
            if connection.connect_ex(("127.0.0.1", 8080)) != 0:
                return
        time.sleep(0.05)
    raise RecoveryError("listener-shutdown-timeout")


def restart_server(work: Path, pid: int, database_url: str) -> subprocess.Popen[bytes]:
    environment = os.environ.copy()
    if environment.pop("ORION_STAGING_RECOVERY_REEXEC", None) != "1":
        raise RecoveryError("staging-reexec-environment")
    environment.update({
        "ORION_LISTEN": "127.0.0.1:8080",
        "ORION_S3_ENDPOINT": f"http://127.0.0.1:{os.environ['ORION_STAGING_RECOVERY_S3_PORT']}",
        "ORION_JWT_ISSUER": environment["ORION_STAGING_RECOVERY_JWT_ISSUER"],
        "ORION_JWT_AUDIENCE": environment["ORION_STAGING_RECOVERY_JWT_AUDIENCE"],
        "ORION_JWT_CURRENT_KEY_ID": environment["ORION_STAGING_RECOVERY_JWT_KEY_ID"],
        "ORION_S3_BUCKET": environment.get("ORION_STAGING_RECOVERY_BUCKET", ""),
        "ORION_DB_MAX_CONNECTIONS": "2",
        "ORION_MIGRATION_TIMEOUT_SECONDS": "60",
        "ORION_SHUTDOWN_TIMEOUT_SECONDS": "10",
        "ORION_LOCK_KEY": environment["ORION_STAGING_RECOVERY_LOCK_KEY"],
        "ORION_JWT_HMAC_SECRET_FILE": str(work / "secrets/jwt-hmac"),
        "ORION_S3_ACCESS_KEY_ID_FILE": str(work / "secrets/s3-access"),
        "ORION_S3_SECRET_ACCESS_KEY_FILE": str(work / "secrets/s3-secret"),
    })
    if not environment["ORION_S3_BUCKET"]:
        raise RecoveryError("staging-bucket")
    environment.pop("ORION_DATABASE_URL", None)
    secret = work / "secrets/database-url"
    secret.write_text(database_url, encoding="utf-8")
    secret.chmod(0o600)
    environment["ORION_DATABASE_URL_FILE"] = str(secret)
    log = (work / "server.log").open("ab", buffering=0)
    process = subprocess.Popen(
        [os.environ["ORION_SERVER_BIN"]], env=environment, stdout=log, stderr=log,
    )
    log.close()
    try:
        os.kill(pid, signal.SIGTERM)
        wait_server_exit(pid)
        for _ in range(50):
            with socket.socket() as listener:
                listener.settimeout(0.1)
                if listener.connect_ex(("127.0.0.1", 8080)) != 0:
                    break
            time.sleep(0.05)
        wait_ready(200, READY, process.pid, "restart")
        (work / "replacement-server.pid").write_text(f"{process.pid}\n", encoding="ascii")
        return process
    except BaseException:
        if process.poll() is not None:
            print(f"local staging replacement exit: {process.returncode}", file=os.sys.stderr, flush=True)
            try:
                for line in (work / "server.log").read_text(errors="replace").splitlines()[-5:]:
                    print(f"local staging replacement log: {line}", file=os.sys.stderr, flush=True)
            except OSError:
                pass
        process.terminate()
        process.wait(timeout=10)
        raise


def recover(args: argparse.Namespace) -> None:
    run_id = os.environ.get("RUN_ID", "")
    if (
        RUN_ID_RE.fullmatch(run_id) is None or ID_RE.fullmatch(args.attempt) is None
        or ".." in args.attempt or DATABASE_RE.fullmatch(args.database) is None
        or BUCKET_RE.fullmatch(args.bucket) is None or not 1 <= args.server_pid <= 4194304
    ):
        raise RecoveryError("invalid-input")
    database_url = validated_database_url(
        args.work / "secrets/database-url", args.database, args.postgres_port
    )
    unchanged_state(run_id, args.database, args.bucket, args.attempt)
    proxies: list[FaultProxy] = []
    replacement: subprocess.Popen[bytes] | None = None
    try:
        for dependency in ("database", "object_store"):
            print(f"local staging recovery: stage={dependency}-restart", flush=True)
            proxy = FaultProxy(args.postgres_port if dependency == "database" else args.s3_port)
            proxies.append(proxy)
            if dependency == "database":
                database_url = database_url.replace(
                    f":{args.postgres_port}/", f":{proxy.port}/"
                )
            else:
                os.environ["ORION_STAGING_RECOVERY_S3_PORT"] = str(proxy.port)
            replacement = restart_server(args.work, args.server_pid, database_url)
            args.server_pid = replacement.pid
            print(f"local staging recovery: stage={dependency}-stall", flush=True)
            proxy.stall.set()
            wait_ready(503, UNAVAILABLE, replacement.pid, f"{dependency}-failure")
            unchanged_state(run_id, args.database, args.bucket, args.attempt)
            proxy.stall.clear()
            wait_ready(200, READY, replacement.pid, f"{dependency}-recovery")
            unchanged_state(run_id, args.database, args.bucket, args.attempt)
            print(f"local staging recovery: {dependency}=503 recovered=ready no-forged-output", flush=True)
        key = advisory_lock_key(run_id)
        terminated = postgres(
            run_id, args.database,
            "SELECT count(pg_terminate_backend(pid)) FROM pg_locks WHERE locktype = 'advisory' "
            f"AND ((classid::bigint << 32) | objid::bigint) = {key}",
        )
        if terminated != "1":
            raise RecoveryError("advisory-lock-not-found")
        assert replacement is not None
        status = replacement.wait(timeout=15)
        if status == 0:
            raise RecoveryError("lock-loss-exited-zero")
        with socket.socket() as connection:
            connection.settimeout(1)
            if connection.connect_ex(("127.0.0.1", 8080)) == 0:
                raise RecoveryError("listener-remained-open")
        unchanged_state(run_id, args.database, args.bucket, args.attempt)
        print("local staging recovery: lock-loss=bounded-nonzero listener=closed no-forged-output", flush=True)
    finally:
        if replacement is not None and replacement.poll() is None:
            replacement.terminate()
            try:
                replacement.wait(timeout=10)
            except subprocess.TimeoutExpired:
                replacement.kill()
                replacement.wait(timeout=5)
        for proxy in reversed(proxies):
            proxy.close()


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--work", required=True, type=Path)
    parser.add_argument("--attempt", required=True)
    parser.add_argument("--database", required=True)
    parser.add_argument("--bucket", required=True)
    parser.add_argument("--server-pid", required=True, type=int)
    parser.add_argument("--postgres-port", required=True, type=int)
    parser.add_argument("--s3-endpoint", required=True)
    args = parser.parse_args()
    match = re.fullmatch(r"http://127\.0\.0\.1:([0-9]+)", args.s3_endpoint)
    if match is None:
        print("local staging recovery rejected: s3-endpoint", file=os.sys.stderr)
        return 1
    args.s3_port = int(match.group(1))
    os.environ["ORION_STAGING_RECOVERY_S3_PORT"] = str(args.s3_port)
    try:
        recover(args)
        return 0
    except (RecoveryError, OSError, subprocess.SubprocessError) as error:
        print(f"local staging recovery rejected: {error}", file=os.sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
