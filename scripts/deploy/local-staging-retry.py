#!/usr/bin/env python3
"""Verify retry, immutable log cursors, leases, tokens and target rows locally."""

from __future__ import annotations

import argparse
import datetime
import hashlib
import json
from pathlib import Path
import re
import socket
import ssl
import subprocess
import time


ID_RE = re.compile(r"[A-Za-z0-9][A-Za-z0-9._-]{0,127}")
RUN_ID_RE = re.compile(r"[a-z0-9][a-z0-9-]{0,47}")
TARGET_FIELDS = (
    "status_id", "attempt_id", "task_id", "target_path", "target_package",
    "target_name", "target_configuration", "category", "identifier", "action",
    "status", "created_at", "updated_at",
)


class RetryError(ValueError):
    pass


def identifiers(*values: str) -> None:
    if any(ID_RE.fullmatch(value) is None or ".." in value for value in values):
        raise RetryError("invalid-identifier")


def query(run_id: str, database: str, sql: str) -> str:
    if RUN_ID_RE.fullmatch(run_id) is None:
        raise RetryError("invalid-run-id")
    result = subprocess.run(
        [
            "docker", "exec", f"orion2-{run_id}-postgres-1",
            "psql", "-U", "orion2", "-d", database, "-tAX", "-c", sql,
        ],
        check=False, capture_output=True, text=True, timeout=15,
    )
    if result.returncode != 0:
        raise RetryError("database-query")
    return result.stdout.removesuffix("\n")


def object_sha256(run_id: str, bucket: str, key: str) -> tuple[str, bytes]:
    result = subprocess.run(
        [
            "docker", "exec", "-i", f"orion2-{run_id}-rustfs-init-1",
            "/usr/bin/rc", "cat", f"rustfs/{bucket}/{key}",
        ],
        check=False, capture_output=True, timeout=15,
    )
    if result.returncode != 0 or result.stderr or len(result.stdout) > 65536:
        raise RetryError("log-object-read")
    return hashlib.sha256(result.stdout).hexdigest(), result.stdout


def original_state(run_id: str, database: str, bucket: str, attempt: str) -> str:
    identifiers(attempt)
    if len(bucket) > 63 or not re.fullmatch(r"[a-z0-9][a-z0-9-]+", bucket):
        raise RetryError("invalid-bucket")
    cursor = query(
        run_id, database,
        "SELECT latest_committed_sequence || '|' || status || '|' || manifest_object_key "
        f"FROM build_log_cursors WHERE attempt_id = '{attempt}'",
    )
    _, _, manifest_key = cursor.split("|")
    if manifest_key != f"environment/env01/build/{attempt}/log/manifest.json":
        raise RetryError("log-manifest-key")
    chunk_digest, chunk = object_sha256(
        run_id, bucket, f"environment/env01/build/{attempt}/log/1.json"
    )
    manifest_digest, manifest = object_sha256(run_id, bucket, manifest_key)
    try:
        chunk_document = json.loads(chunk)
        manifest_document = json.loads(manifest)
    except json.JSONDecodeError as error:
        raise RetryError("log-object-json") from error
    if (
        chunk_document.get("data") != "orion2 staging protocol output\n"
        or chunk_document.get("attempt_id") != attempt
        or chunk_document.get("sequence") != 1
        or manifest_document != {
            "namespace": "orion.v1", "version": 1, "environment_id": "env01",
            "attempt_id": attempt, "last_sequence": 1,
        }
    ):
        raise RetryError("log-object-content")
    return json.dumps({
        "cursor": cursor, "chunk_sha256": chunk_digest, "manifest_sha256": manifest_digest,
    }, sort_keys=True, separators=(",", ":"))


def wait_original(run_id: str, database: str, bucket: str, task: str, attempt: str) -> str:
    identifiers(task, attempt)
    for _ in range(80):
        state = query(
            run_id, database,
            "SELECT (SELECT status FROM tasks WHERE task_id = "
            f"'{task}') || '|' || (SELECT status || '|' || lease_id FROM build_attempts "
            f"WHERE attempt_id = '{attempt}') || '|' || (SELECT status FROM dispatch_leases "
            f"WHERE attempt_id = '{attempt}')",
        )
        if state.startswith("failed|failed|lease-") and state.endswith("|released"):
            break
        time.sleep(0.1)
    else:
        raise RetryError("original-attempt-timeout")
    cursor = original_state(run_id, database, bucket, attempt)
    sequence, status, manifest = json.loads(cursor)["cursor"].split("|")
    if sequence != "1" or status != "complete" or not manifest:
        raise RetryError("original-log-incomplete")
    return cursor


def token(work: Path, name: str) -> str:
    path = work / "secrets" / f"{name}.token"
    before = path.lstat()
    if not path.is_file() or path.is_symlink() or before.st_mode & 0o077:
        raise RetryError("token-file")
    return path.read_text(encoding="ascii").strip()


def request(
    work: Path, host: str, port: int, method: str, path: str,
    credential: str, request_id: str, body: dict[str, object] | None = None,
) -> tuple[int, dict[str, object]]:
    identifiers(request_id)
    try:
        address = socket.inet_aton(host)
    except OSError as error:
        raise RetryError("invalid-host") from error
    if not 1 <= port <= 65535 or address[0] == 0 or address[0] >= 224:
        raise RetryError("invalid-address")
    encoded = b"" if body is None else json.dumps(body, separators=(",", ":")).encode()
    headers = {
        "Host": "orion2.internal", "Authorization": f"Bearer {credential}",
        "X-Request-Id": request_id, "Connection": "close",
    }
    if body is not None:
        headers.update({"Content-Type": "application/json", "Content-Length": str(len(encoded))})
    message = f"{method} {path} HTTP/1.1\r\n" + "".join(
        f"{name}: {value}\r\n" for name, value in headers.items()
    ) + "\r\n"
    context = ssl.create_default_context(cafile=work / "ca" / "ca.crt")
    with socket.create_connection((host, port), timeout=5) as connection:
        with context.wrap_socket(connection, server_hostname="orion2.internal") as client:
            client.settimeout(5)
            client.sendall(message.encode("ascii") + encoded)
            response = bytearray()
            while len(response) <= 65536:
                chunk = client.recv(4096)
                if not chunk:
                    break
                response.extend(chunk)
    if len(response) > 65536 or not response.startswith(b"HTTP/1.1 "):
        raise RetryError("http-response")
    header, separator, content = bytes(response).partition(b"\r\n\r\n")
    if not separator:
        raise RetryError("http-response")
    try:
        status = int(header.split(b" ", 2)[1])
        document = json.loads(content)
    except (ValueError, json.JSONDecodeError) as error:
        raise RetryError("http-response") from error
    if not isinstance(document, dict):
        raise RetryError("http-json")
    return status, document


def reject_token(
    work: Path, host: str, port: int, task: str, name: str,
) -> None:
    status, _ = request(
        work, host, port, "POST", f"/v1/tasks/{task}/retry", token(work, name),
        f"req-reject-{name}", {"namespace": "orion.v1", "version": 1},
    )
    if status != 401:
        raise RetryError(f"token-not-rejected-{name}")


def target_rows(run_id: str, database: str, attempt: str) -> list[dict[str, str]]:
    identifiers(attempt)
    content = query(
        run_id, database,
        "SELECT COALESCE(json_agg(row_to_json(target_row) ORDER BY status_id), '[]'::json)::text "
        "FROM (SELECT status_id, attempt_id, task_id, target_path, target_package, "
        "target_name, target_configuration, category, identifier, action, status, "
        "created_at::text, updated_at::text FROM target_statuses "
        f"WHERE attempt_id = '{attempt}') AS target_row",
    )
    rows = json.loads(content)
    if not isinstance(rows, list) or any(
        not isinstance(row, dict) or set(row) != set(TARGET_FIELDS) for row in rows
    ):
        raise RetryError("target-database-json")
    normalize_timestamps(rows)
    return rows


def normalize_timestamps(rows: list[dict[str, str]]) -> None:
    try:
        for row in rows:
            for name in ("created_at", "updated_at"):
                row[name] = datetime.datetime.fromisoformat(row[name]).isoformat()
    except ValueError as error:
        raise RetryError("target-timestamp") from error


def api_targets(
    work: Path, host: str, port: int, attempt: str,
) -> list[dict[str, str]]:
    status, document = request(
        work, host, port, "GET", f"/v1/attempts/{attempt}/targets?limit=100",
        token(work, "task-read"), "req-targets",
    )
    if status != 200 or document.get("namespace") != "orion.v1" or document.get("version") != 1:
        raise RetryError("target-api")
    if document.get("next_cursor") is not None or not isinstance(document.get("items"), list):
        raise RetryError("target-pagination")
    items = document["items"]
    if any(
        not isinstance(row, dict) or set(row) != set(TARGET_FIELDS) | {"namespace", "version"}
        or row.get("namespace") != "orion.v1" or row.get("version") != 1
        for row in items
    ):
        raise RetryError("target-api-json")
    rows = [{key: row[key] for key in TARGET_FIELDS} for row in items]
    normalize_timestamps(rows)
    return rows


def retry_and_verify(args: argparse.Namespace, run_id: str) -> None:
    before = (args.work / "original-cursor").read_text(encoding="ascii")
    for name in ("expired", "wrong-scope"):
        reject_token(args.work, args.host, args.port, args.task, name)
    if original_state(run_id, args.database, args.bucket, args.attempt) != before:
        raise RetryError("original-log-changed-before-retry")
    attempts = query(
        run_id, args.database,
        f"SELECT count(*) FROM build_attempts WHERE task_id = '{args.task}'",
    )
    if attempts != "1":
        raise RetryError("rejected-token-created-attempt")
    status, document = request(
        args.work, args.host, args.port, "POST", f"/v1/tasks/{args.task}/retry",
        token(args.work, "task-write"), "req-retry-local",
        {"namespace": "orion.v1", "version": 1},
    )
    if status != 200 or document.get("status") != "accepted" or document.get("task_id") != args.task:
        raise RetryError("retry-response")
    retry = document.get("attempt_id")
    if not isinstance(retry, str):
        raise RetryError("retry-attempt")
    identifiers(retry)
    if retry == args.attempt:
        raise RetryError("retry-reused-attempt")
    if original_state(run_id, args.database, args.bucket, args.attempt) != before:
        raise RetryError("original-log-changed-by-retry")
    original_lease = query(
        run_id, args.database,
        f"SELECT lease_id FROM dispatch_leases WHERE attempt_id = '{args.attempt}'",
    )
    retry_lease = ""
    for _ in range(80):
        retry_lease = query(
            run_id, args.database,
            f"SELECT COALESCE(lease_id, '') FROM build_attempts WHERE attempt_id = '{retry}'",
        )
        if retry_lease:
            break
        time.sleep(0.1)
    if not retry_lease or retry_lease == original_lease:
        raise RetryError("retry-lease")
    identifiers(original_lease, retry_lease)
    boundaries = query(
        run_id, args.database,
        "SELECT (SELECT status FROM dispatch_leases WHERE lease_id = "
        f"'{original_lease}') || '|' || (SELECT attempt_id FROM dispatch_leases WHERE lease_id = "
        f"'{original_lease}') || '|' || (SELECT attempt_id FROM dispatch_leases WHERE lease_id = "
        f"'{retry_lease}')",
    )
    if boundaries != f"released|{args.attempt}|{retry}":
        raise RetryError("lease-boundary")
    expected = {
        "target_path": "//app:server", "target_package": "app", "target_name": "server",
        "target_configuration": "linux-x86_64", "category": "build",
        "identifier": "default", "action": "run",
    }
    for attempt, result in ((args.attempt, "failed"), (retry, "success")):
        for _ in range(80):
            rows = target_rows(run_id, args.database, attempt)
            if len(rows) == 1 and rows[0]["status"] == result:
                break
            time.sleep(0.1)
        else:
            raise RetryError("target-database-state")
        row = rows[0]
        if any(row[key] != value for key, value in expected.items()):
            raise RetryError("target-database-fields")
        if row["attempt_id"] != attempt or row["task_id"] != args.task:
            raise RetryError("target-attempt")
        if api_targets(args.work, args.host, args.port, attempt) != rows:
            raise RetryError("target-api-database-mismatch")
    if original_state(run_id, args.database, args.bucket, args.attempt) != before:
        raise RetryError("original-log-changed-after-retry")
    attempts = query(
        run_id, args.database,
        "SELECT count(*) || '|' || COALESCE(sum(attempt_number), 0) "
        f"FROM build_attempts WHERE task_id = '{args.task}'",
    )
    if attempts != "2|3":
        raise RetryError("retry-attempt-number")
    print("local staging retry: original-log=preserved retry-attempt=new lease=distinct targets=database-match")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("command", choices=("verify-original", "retry-and-verify"))
    parser.add_argument("--work", required=True, type=Path)
    parser.add_argument("--database", required=True)
    parser.add_argument("--bucket", required=True)
    parser.add_argument("--task", required=True)
    parser.add_argument("--attempt", required=True)
    parser.add_argument("--host", default="127.0.0.1")
    parser.add_argument("--port", type=int, default=8081)
    args = parser.parse_args()
    import os
    try:
        run_id = os.environ["RUN_ID"]
        identifiers(args.task, args.attempt)
        if args.command == "verify-original":
            cursor = wait_original(run_id, args.database, args.bucket, args.task, args.attempt)
            path = args.work / "original-cursor"
            path.write_text(cursor, encoding="ascii")
            path.chmod(0o600)
            print("local staging retry: original-failed log-sequence=1 cursor=complete")
        else:
            retry_and_verify(args, run_id)
        return 0
    except (KeyError, RetryError, OSError, subprocess.SubprocessError) as error:
        print(f"local staging retry rejected: {error}", file=os.sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
