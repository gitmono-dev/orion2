#!/usr/bin/env python3
"""Bounded parser and resume tests for the local staging SSE client."""

from __future__ import annotations

import importlib.util
import json
from pathlib import Path
import unittest

SCRIPT_DIR = Path(__file__).resolve().parent
SPEC = importlib.util.spec_from_file_location("local_staging_sse", SCRIPT_DIR / "local-staging-sse.py")
assert SPEC is not None and SPEC.loader is not None
sse = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(sse)


def frame(sequence: int, kind: str = "log.chunk") -> bytes:
    event = {
        "type": kind, "namespace": "orion.v1", "version": 1, "environment_id": "env01",
        "attempt_id": "att-test", "sequence": sequence, "cursor": str(sequence),
    }
    if kind == "log.chunk":
        event["data"] = "bounded"
    return f"event: {kind}\ndata: {json.dumps(event)}\nid: {sequence}\n\n".encode()


class LocalStagingSseTests(unittest.TestCase):
    def ready(self) -> sse.SseReader:
        reader = sse.SseReader()
        self.assertEqual(reader.feed(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\n"), [])
        return reader

    def test_fragmented_events_parse_across_socket_reads(self) -> None:
        reader = self.ready()
        payload = frame(1) + frame(2)
        received = []
        for byte in payload:
            received.extend(reader.feed(bytes([byte])))
        self.assertEqual(sse.chunks(received), [1, 2])
        self.assertEqual(reader.buffer, b"")

    def test_http_chunked_frames_parse_across_socket_reads(self) -> None:
        payload = frame(1) + frame(2)
        middle = len(payload) // 2
        encoded = (
            b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n"
            b"Transfer-Encoding: chunked\r\n\r\n"
            + f"{middle:x}\r\n".encode() + payload[:middle] + b"\r\n"
            + f"{len(payload) - middle:x}\r\n".encode() + payload[middle:] + b"\r\n"
        )
        reader = sse.SseReader()
        received = []
        for byte in encoded:
            received.extend(reader.feed(bytes([byte])))
        self.assertEqual(sse.chunks(received), [1, 2])
        self.assertEqual(reader.buffer, b"")

    def test_read_chunk_and_event_boundaries_are_independent(self) -> None:
        payload = frame(1) + frame(2) + frame(2, "log.complete")
        for chunk in (7, len(frame(1)), len(payload)):
            encoded = (
                b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n"
                b"Transfer-Encoding: chunked\r\n\r\n"
            )
            for start in range(0, len(payload), chunk):
                part = payload[start:start + chunk]
                encoded += f"{len(part):x}\r\n".encode() + part + b"\r\n"
            encoded += b"0\r\n\r\n"
            for read in (1, 50, len(encoded)):
                with self.subTest(chunk=chunk, read=read):
                    reader = sse.SseReader()
                    received = []
                    for start in range(0, len(encoded), read):
                        received.extend(reader.feed(encoded[start:start + read]))
                    self.assertEqual(
                        [(event["_event"], event["sequence"]) for event in received],
                        [("log.chunk", 1), ("log.chunk", 2), ("log.complete", 2)],
                    )
                    self.assertEqual((reader.wire, reader.buffer), (b"", b""))

    def test_crlf_events_and_keepalive_are_accepted(self) -> None:
        reader = self.ready()
        events = reader.feed(b": keepalive\r\n\r\n" + frame(1).replace(b"\n", b"\r\n"))
        self.assertEqual(sse.chunks(events), [1])

    def test_non_200_and_wrong_content_type_fail(self) -> None:
        for response, error in (
            (b"HTTP/1.1 401 Unauthorized\r\nContent-Type: application/json\r\n\r\n", "http-headers"),
            (b"HTTP/1.1 400 Bad Request\r\nContent-Type: application/json\r\nContent-Length: 52\r\n\r\n"
             b'{"error":{"code":"invalid_request","message":"bad"}}', "invalid_request"),
            (b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\r\n", "http-headers"),
        ):
            with self.assertRaisesRegex(sse.SseError, error):
                sse.SseReader().feed(response)

    def test_large_frame_and_buffer_growth_are_rejected(self) -> None:
        reader = self.ready()
        with self.assertRaisesRegex(sse.SseError, "frame-limit"):
            reader.feed(b"x" * (sse.MAX_FRAME + 1))
        with self.assertRaisesRegex(sse.SseError, "stream-buffer"):
            reader.feed(b"x" * (sse.MAX_BUFFER + 1))

    def test_missing_data_and_malformed_json_are_rejected(self) -> None:
        for payload in (b"event: log.chunk\n\n", b"event: log.chunk\ndata: invalid\n\n"):
            with self.assertRaises(sse.SseError):
                self.ready().feed(payload)

    def test_unknown_event_extra_field_and_id_mismatch_are_rejected(self) -> None:
        extra = json.loads(frame(1).split(b"data: ", 1)[1].split(b"\n", 1)[0])
        extra["unexpected"] = True
        wrong_id = frame(1).replace(b"id: 1", b"id: 2")
        unknown = frame(1).replace(b'"log.chunk"', b'"log.other"').replace(
            b"event: log.chunk", b"event: log.other"
        )
        for payload in (
            b"event: log.chunk\ndata: " + json.dumps(extra).encode() + b"\nid: 1\n\n",
            wrong_id,
            unknown,
        ):
            with self.assertRaisesRegex(sse.SseError, "event-contract"):
                self.ready().feed(payload)

    def test_exact_resume_sequence_rejects_duplicate_gap_and_completion_mismatch(self) -> None:
        self.assertEqual(sse.chunks([{"_event": "log.chunk", "sequence": 101}, {"_event": "log.complete", "sequence": 101}]), [101])
        for sequence in (100, 102):
            self.assertNotEqual(sse.chunks([{"_event": "log.chunk", "sequence": sequence}]), [101])


if __name__ == "__main__":
    unittest.main(verbosity=2)
