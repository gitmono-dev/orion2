#!/usr/bin/env python3
import argparse
import os
import stat
import sys
import tempfile

TOKEN_READ_LIMIT = 16 * 1024 + 1


def self_test() -> None:
    payload = b"pread-self-test-canary\n"
    with tempfile.TemporaryFile(prefix="orion2-pread-self-test-") as stream:
        stream.write(payload)
        stream.flush()
        stream.seek(7)
        descriptor = stream.fileno()
        metadata = os.fstat(descriptor)
        if not stat.S_ISREG(metadata.st_mode):
            raise SystemExit("pread self-test requires a regular file")
        if metadata.st_uid != os.getuid() or stat.S_IMODE(metadata.st_mode) != 0o600:
            raise SystemExit("pread self-test requires a sealed regular file")
        before = stream.tell()
        first = os.pread(descriptor, len(payload), 0)
        middle = stream.tell()
        second = os.pread(descriptor, len(payload), 0)
        after = stream.tell()
        if first != payload or second != payload:
            raise SystemExit("pread self-test returned different content")
        if before != 7 or middle != before or after != before:
            raise SystemExit("pread self-test changed the shared file offset")
    print("pread self-test ok: reads=2 shared_offset=7")


def main() -> None:
    parser = argparse.ArgumentParser()
    source = parser.add_mutually_exclusive_group(required=True)
    source.add_argument("--fd", type=int)
    source.add_argument("--self-test", action="store_true")
    arguments = parser.parse_args()
    if arguments.self_test:
        self_test()
        return
    try:
        content = os.pread(arguments.fd, TOKEN_READ_LIMIT, 0)
    except OSError as error:
        raise SystemExit("credential read failed") from error
    sys.stdout.buffer.write(content)


if __name__ == "__main__":
    main()
