#!/usr/bin/env python3
import base64
import hashlib
import hmac
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[2]
MODE = sys.argv[1] if len(sys.argv) == 2 else "default"
if len(sys.argv) > 2 or MODE not in {"default", "rotation"}:
    raise SystemExit("usage: scripts/deploy/check-jwt.py [rotation]")


def decoded(segment):
    return json.loads(base64.urlsafe_b64decode(segment + b"=" * (-len(segment) % 4)))


def verify_token(path, secret, key_id):
    header, payload, signature = path.read_bytes().strip().split(b".")
    expected = hmac.new(secret, header + b"." + payload, hashlib.sha256).digest()
    actual = base64.urlsafe_b64decode(signature + b"=" * (-len(signature) % 4))
    if not hmac.compare_digest(actual, expected) or decoded(header).get("kid") != key_id:
        raise SystemExit("signer returned an invalid HMAC or key ID")
    return decoded(payload)


work = tempfile.TemporaryDirectory(prefix="check-jwt-", dir=ROOT / "target" / "tmp")
directory = Path(work.name)
secret = directory / "secret"
secret_value = b"check-jwt-test-only-hmac-secret-32-bytes"
secret.write_bytes(secret_value)
secret.chmod(0o600)
token_path = directory / "token"
fd = os.open(token_path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
command = [
    sys.executable,
    str(ROOT / "scripts" / "deploy" / "issue-token.py"),
    "--secret-file",
    str(secret),
    "--issuer",
    "https://orion.staging.test/issuer",
    "--audience",
    "orion.v1.staging.server",
    "--subject",
    "service01",
    "--environment-id",
    "env01",
    "--ttl-seconds",
    "60",
    "--output-fd",
    str(fd),
    "--now",
    "100",
    "--key-id",
    "staging-current",
]
result = subprocess.run(
    command + ["--scope", "task.read"],
    pass_fds=(fd,),
    capture_output=True,
    check=False,
)
os.close(fd)
if result.returncode != 0 or result.stdout or result.stderr:
    raise SystemExit("signer did not write exclusively to the protected fd")
claims = verify_token(token_path, secret_value, "staging-current")
if claims["exp"] - claims["nbf"] != 60 or claims["scope"] != "task.read":
    raise SystemExit("signer returned invalid claims")
for scope, ttl in (("runner.dispatch", "60"), ("task.read", "901")):
    output = directory / f"rejected-{scope}-{ttl}"
    rejected_fd = os.open(output, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    rejected = subprocess.run(
        command
        + ["--scope", scope, "--ttl-seconds", ttl, "--output-fd", str(rejected_fd)],
        pass_fds=(rejected_fd,),
        capture_output=True,
        check=False,
    )
    os.close(rejected_fd)
    if rejected.returncode == 0 or output.read_bytes():
        raise SystemExit("signer accepted an invalid scope or TTL")
if MODE == "rotation":
    previous = directory / "previous-secret"
    previous_value = b"previous-check-jwt-only-hmac-secret-32b"
    previous.write_bytes(previous_value)
    previous.chmod(0o600)
    previous_token = directory / "previous-token"
    previous_fd = os.open(previous_token, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    previous_command = command.copy()
    previous_command[command.index("--secret-file") + 1] = str(previous)
    previous_command[command.index("--key-id") + 1] = "staging-previous"
    previous_command[command.index("--output-fd") + 1] = str(previous_fd)
    previous_result = subprocess.run(
        previous_command + ["--scope", "task.read"],
        pass_fds=(previous_fd,),
        capture_output=True,
        check=False,
    )
    os.close(previous_fd)
    if previous_result.returncode != 0 or previous_result.stdout or previous_result.stderr:
        raise SystemExit("previous signer did not use the protected fd")
    verify_token(previous_token, previous_value, "staging-previous")
test_filter = "prd52_" if MODE == "rotation" else "prd19_"
subprocess.run(["cargo", "test", "-p", "orion-contracts", test_filter], cwd=ROOT, check=True)
subprocess.run(
    ["cargo", "test", "-p", "orion-server", "--lib", test_filter], cwd=ROOT, check=True
)
print(f"jwt {MODE} ok")
