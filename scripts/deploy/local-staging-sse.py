#!/usr/bin/env python3
"""Read paginated SSE through TLS, disconnect, and resume without gaps."""

from __future__ import annotations

import argparse
import json
import os
from pathlib import Path
import re
import socket
import ssl


ID_RE = re.compile(r"[A-Za-z0-9][A-Za-z0-9._-]{0,127}")
TOTAL = 201
DISCONNECT_AFTER = 101
MAX_STREAM_BYTES = 128 * 1024
MAX_BUFFER = 64 * 1024
MAX_FRAME = 16 * 1024
EVENT_TYPES = {"log.chunk", "log.complete"}
EVENT_FIELDS = {
    "log.chunk": {
        "type", "namespace", "version", "environment_id", "attempt_id",
        "sequence", "cursor", "data",
    },
    "log.complete": {
        "type", "namespace", "version", "environment_id", "attempt_id",
        "sequence", "cursor",
    },
}


class SseError(ValueError):
    pass


class SseReader:
    """Bounded incremental SSE parser; no complete HTTP response is retained."""

    def __init__(self) -> None:
        # A read may end inside a chunk and a chunk inside an event, so undecoded chunked
        # bytes wait in `wire`; `buffer` holds only the headers and then decoded events.
        self.wire = bytearray()
        self.buffer = bytearray()
        self.headers = True
        self.chunked = False
        self.bytes_read = 0

    def feed(self, data: bytes) -> list[dict[str, object]]:
        if not data or len(self.wire) + len(self.buffer) + len(data) > MAX_BUFFER:
            raise SseError("stream-buffer")
        self.bytes_read += len(data)
        (self.wire if self.chunked else self.buffer).extend(data)
        if self.headers:
            if (separator := self._next_separator()) is not None:
                start, size = separator
                frame = bytes(self.buffer[:start])
                del self.buffer[:start + size]
                try:
                    lines = frame.decode("ascii").splitlines()
                    status = int(lines[0].split(" ", 2)[1])
                    headers = {
                        name.lower(): value.strip()
                        for name, value in (
                            line.split(":", 1) for line in lines[1:]
                        )
                    }
                except (ValueError, IndexError, UnicodeError) as error:
                    raise SseError("http-headers") from error
                if status != 200:
                    try:
                        length = int(headers["content-length"])
                    except (KeyError, ValueError) as error:
                        raise SseError("http-headers") from error
                    if length > MAX_FRAME:
                        raise SseError("http-headers")
                    body = bytes(self.buffer[:length])
                    if len(body) == length:
                        del self.buffer[:length]
                        try:
                            document = json.loads(body)
                            if not isinstance(document, dict):
                                raise ValueError("error envelope must be an object")
                            error = document.get("error", {})
                            if not isinstance(error, dict):
                                raise ValueError("error must be an object")
                            code = error.get("code", "unknown")
                            message = error.get("message", "unknown")
                        except (json.JSONDecodeError, ValueError, AttributeError):
                            code = "invalid-envelope"
                            message = "invalid-envelope"
                        if (
                            isinstance(code, str)
                            and re.fullmatch(r"[a-z_]+", code)
                            and isinstance(message, str)
                            and re.fullmatch(r"[A-Za-z0-9 _{}.-]+", message)
                        ):
                            raise SseError(f"http-status-{status}-{code}-{message}")
                    raise SseError(f"http-status-{status}")
                if headers.get("content-type") != "text/event-stream":
                    raise SseError("http-headers")
                self.chunked = headers.get("transfer-encoding", "").lower() == "chunked"
                self.headers = False
                if self.chunked:
                    self.wire, self.buffer = self.buffer, self.wire
        if self.chunked:
            while True:
                if self.wire.startswith(b"\r\n"):
                    del self.wire[:2]
                line_end = self.wire.find(b"\r\n")
                if line_end < 0:
                    break
                try:
                    size = int(self.wire[:line_end].split(b";", 1)[0], 16)
                except ValueError as error:
                    raise SseError("chunk-size") from error
                if size > MAX_FRAME:
                    raise SseError("chunk-size")
                if size == 0:
                    self.wire.clear()
                    break
                end = line_end + 2 + size
                if len(self.wire) < end + 2:
                    break
                if self.wire[end:end + 2] != b"\r\n":
                    raise SseError("chunk-terminator")
                self.buffer.extend(self.wire[line_end + 2:end])
                del self.wire[:end + 2]
        if self.bytes_read > MAX_STREAM_BYTES:
            raise SseError("stream-size")
        events = [] if self.headers else self._feed_events()
        if len(self.buffer) > (4096 if self.headers else MAX_FRAME):
            raise SseError("frame-limit")
        return events

    def _feed_events(self) -> list[dict[str, object]]:
        events = []
        while (separator := self._next_separator()) is not None:
            start, size = separator
            frame = bytes(self.buffer[:start])
            del self.buffer[:start + size]
            if len(frame) > MAX_FRAME or not frame:
                raise SseError("event-frame")
            if frame.startswith(b":"):
                continue
            fields = dict(
                line.decode("utf-8").split(": ", 1)
                for line in frame.splitlines()
                if line.startswith((b"event: ", b"data: ", b"id: "))
            )
            if "event" not in fields or "data" not in fields or "id" not in fields:
                raise SseError("event-fields")
            try:
                event = json.loads(fields["data"])
            except json.JSONDecodeError as error:
                raise SseError("event-json") from error
            if not isinstance(event, dict):
                raise SseError("event-json")
            event_type = fields["event"]
            sequence = event.get("sequence")
            if (
                event_type not in EVENT_TYPES
                or set(event) != EVENT_FIELDS[event_type]
                or event.get("type") != event_type
                or event.get("namespace") != "orion.v1"
                or event.get("version") != 1
                or event.get("environment_id") != "env01"
                or not isinstance(event.get("attempt_id"), str)
                or ID_RE.fullmatch(event["attempt_id"]) is None
                or ".." in event["attempt_id"]
                or isinstance(sequence, bool)
                or not isinstance(sequence, int)
                or not 1 <= sequence <= TOTAL
                or event.get("cursor") != str(sequence)
                or fields["id"] != str(sequence)
                or (event_type == "log.chunk" and not event.get("data"))
            ):
                raise SseError("event-contract")
            event["_event"] = event_type
            events.append(event)
        if len(self.buffer) > MAX_FRAME:
            raise SseError("frame-limit")
        return events

    def _next_separator(self) -> tuple[int, int] | None:
        candidates = [
            (index, len(separator))
            for separator in (b"\r\n\r\n", b"\n\n")
            if (index := self.buffer.find(separator)) >= 0
        ]
        return min(candidates) if candidates else None


def chunks(events: list[dict[str, object]]) -> list[int]:
    return [
        event["sequence"] for event in events
        if event.get("_event") == "log.chunk" and isinstance(event.get("sequence"), int)
    ]


def read_stream(
    work: Path, host: str, port: int, attempt: str, after: int, stop: int
) -> tuple[list[dict[str, object]], SseReader, bool]:
    if ID_RE.fullmatch(attempt) is None or ".." in attempt:
        raise SseError("invalid-attempt")
    token_path = work / "secrets/log-read.token"
    if not token_path.is_file() or token_path.is_symlink() or token_path.stat().st_mode & 0o077:
        raise SseError("token-file")
    credential = token_path.read_text(encoding="ascii").strip()
    query = f"?after={after}" if after else ""
    resume = f"Last-Event-ID: {after}\r\n" if after else ""
    headers = (
        f"GET /v1/attempts/{attempt}/logs{query} HTTP/1.1\r\n"
        "Host: orion2.internal\r\n"
        f"Authorization: Bearer {credential}\r\n"
        f"X-Request-Id: req-sse-{after}\r\n"
        f"{resume}Connection: close\r\n\r\n"
    )
    reader = SseReader()
    received: list[dict[str, object]] = []
    completed = False
    context = ssl.create_default_context(cafile=work / "ca/ca.crt")
    with socket.create_connection((host, port), timeout=10) as connection:
        with context.wrap_socket(connection, server_hostname="orion2.internal") as client:
            client.settimeout(20)
            client.sendall(headers.encode("ascii"))
            disconnected = False
            while not disconnected:
                if reader.bytes_read + 4096 > MAX_STREAM_BYTES:
                    raise SseError("stream-size")
                data = client.recv(4096)
                if not data:
                    break
                for event in reader.feed(data):
                    sequence = event.get("sequence")
                    if not isinstance(sequence, int):
                        raise SseError("event-sequence")
                    received.append(event)
                    if stop and event.get("_event") == "log.chunk" and sequence == stop:
                        disconnected = True
                        break
                    if event.get("_event") == "log.complete":
                        completed = True
                        disconnected = True
                        break
    return received, reader, completed


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--work", required=True, type=Path)
    parser.add_argument("--attempt", required=True)
    parser.add_argument("--host", default="127.0.0.1")
    parser.add_argument("--port", type=int, default=8081)
    args = parser.parse_args()
    try:
        first, _, _ = read_stream(
            args.work, args.host, args.port, args.attempt, 0, DISCONNECT_AFTER
        )
        if chunks(first) != list(range(1, DISCONNECT_AFTER + 1)):
            raise SseError("initial-sequence")
        resumed, _, _ = read_stream(args.work, args.host, args.port, args.attempt, DISCONNECT_AFTER, 0)
        combined = first + resumed
        if any(event.get("attempt_id") != args.attempt for event in combined):
            raise SseError("event-attempt")
        if chunks(combined) != list(range(1, TOTAL + 1)):
            raise SseError("resume-sequence")
        completions = [
            event["sequence"] for event in combined
            if event.get("_event") == "log.complete"
        ]
        if completions != [TOTAL]:
            raise SseError("completion")
        print("local staging sse: pages=3 disconnect=101 resume=102 chunks=201 unique=201 complete=201")
        return 0
    except (SseError, OSError, UnicodeError) as error:
        print(f"local staging sse rejected: {error}", file=os.sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
