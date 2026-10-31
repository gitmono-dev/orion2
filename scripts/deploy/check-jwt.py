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
if len(sys.argv) != 1:
    raise SystemExit("usage: scripts/deploy/check-jwt.py")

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
token = token_path.read_bytes().strip()
header, payload, signature = token.split(b".")
expected = hmac.new(secret_value, header + b"." + payload, hashlib.sha256).digest()
actual = base64.urlsafe_b64decode(signature + b"=" * (-len(signature) % 4))
if not hmac.compare_digest(actual, expected):
    raise SystemExit("signer returned an invalid HMAC")
claims = json.loads(base64.urlsafe_b64decode(payload + b"=" * (-len(payload) % 4)))
if claims["exp"] - claims["nbf"] != 60 or claims["scope"] != "task.read":
    raise SystemExit("signer returned invalid claims")
for scope, ttl in (("runner.dispatch", "60"), ("task.read", "901")):
    output = directory / f"rejected-{scope}-{ttl}"
    rejected_fd = os.open(output, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    rejected = subprocess.run(
        command[:-5] + ["--scope", scope, "--ttl-seconds", ttl, "--output-fd", str(rejected_fd)],
        pass_fds=(rejected_fd,),
        capture_output=True,
        check=False,
    )
    os.close(rejected_fd)
    if rejected.returncode == 0 or output.read_bytes():
        raise SystemExit("signer accepted an invalid scope or TTL")
subprocess.run(["cargo", "test", "-p", "orion-contracts", "prd19_"], cwd=ROOT, check=True)
subprocess.run(["cargo", "test", "-p", "orion-server", "--lib", "prd19_"], cwd=ROOT, check=True)
print("jwt ok")
