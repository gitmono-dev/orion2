#!/usr/bin/env python3
import argparse
import base64
import hashlib
import hmac
import json
import os
import re
import stat
import time

SCOPES = {"task.write", "task.read", "log.read", "runner.connect"}
ID = re.compile(r"^[A-Za-z0-9][A-Za-z0-9._-]{0,127}$")


def encode(value):
    return base64.urlsafe_b64encode(value).rstrip(b"=")


def protected_file(path, minimum_bytes=1):
    info = os.stat(path)
    if not stat.S_ISREG(info.st_mode) or info.st_uid != os.getuid() or info.st_mode & 0o077:
        raise SystemExit("secret file must be a regular owner-only file")
    with open(path, "rb") as source:
        value = source.read()
    if value.endswith(b"\n"):
        value = value[:-1]
    if value.endswith(b"\r"):
        value = value[:-1]
    if len(value) < minimum_bytes or b"\n" in value or b"\r" in value:
        raise SystemExit("secret file must contain one non-empty value")
    return value


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--secret-file", required=True)
    parser.add_argument("--issuer", required=True)
    parser.add_argument("--audience", required=True)
    parser.add_argument("--subject", required=True)
    parser.add_argument("--environment-id", required=True)
    parser.add_argument("--scope", required=True)
    parser.add_argument("--ttl-seconds", required=True, type=int)
    parser.add_argument("--output-fd", required=True, type=int)
    parser.add_argument("--now", type=int)
    parser.add_argument("--key-id")
    args = parser.parse_args()
    if not args.issuer.startswith("https://") or args.issuer == "https://orion.test/issuer":
        raise SystemExit("issuer must be a non-test HTTPS issuer")
    if not args.audience or any(character in args.audience for character in "\r\n\x00"):
        raise SystemExit("audience is invalid")
    if args.scope not in SCOPES:
        raise SystemExit("scope is not allowed")
    if not 1 <= args.ttl_seconds <= 900:
        raise SystemExit("TTL must be 1..900 seconds")
    if not ID.fullmatch(args.environment_id) or ".." in args.environment_id:
        raise SystemExit("environment ID is invalid")
    if not args.subject or len(args.subject) > 128 or ".." in args.subject:
        raise SystemExit("subject is invalid")
    if args.key_id is not None and (not ID.fullmatch(args.key_id) or ".." in args.key_id):
        raise SystemExit("key ID is invalid")
    if args.output_fd < 3:
        raise SystemExit("output must be a protected file descriptor")
    info = os.fstat(args.output_fd)
    if not stat.S_ISREG(info.st_mode) or info.st_uid != os.getuid() or info.st_mode & 0o077:
        raise SystemExit("output must be a regular owner-only file descriptor")
    secret = protected_file(args.secret_file, 32)
    now = int(time.time()) if args.now is None else args.now
    claims = {
        "iss": args.issuer,
        "aud": [args.audience],
        "sub": args.subject,
        "environment_id": args.environment_id,
        "scope": args.scope,
        "exp": now + args.ttl_seconds,
        "nbf": now,
        "jti": f"jti{secrets_token()}",
    }
    header_claims = {"alg": "HS256", "typ": "JWT"}
    if args.key_id is not None:
        header_claims["kid"] = args.key_id
    header = encode(json.dumps(header_claims, separators=(",", ":")).encode())
    payload = encode(json.dumps(claims, separators=(",", ":")).encode())
    signature = encode(hmac.new(secret, header + b"." + payload, hashlib.sha256).digest())
    with os.fdopen(os.dup(args.output_fd), "wb", closefd=True) as output:
        output.write(header + b"." + payload + b"." + signature + b"\n")


def secrets_token():
    import secrets

    return secrets.token_hex(16)


if __name__ == "__main__":
    main()
