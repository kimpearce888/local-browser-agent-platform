"""`lbap.ipc.v1` length-prefixed JSON framing (mirrors
`crates/agent-runtime/src/ipc.rs`).

Frame = 4-byte big-endian u32 length + UTF-8 JSON payload. Auth uses a
one-time token delivered over an inherited FD or a 0600 secret file — never
argv (PSD §3.1).
"""

from __future__ import annotations

import json
import struct
from typing import Any

LENGTH_PREFIX_BYTES = 4
MAX_FRAME_BYTES = 32 * 1024 * 1024
PROTOCOL_NAME = "lbap.ipc.v1"


class FrameError(ValueError):
    """Raised for malformed, oversized, or truncated frames."""


def encode_frame(message: Any) -> bytes:
    """Serialize one message into a length-prefixed frame."""
    payload = json.dumps(message, ensure_ascii=False, separators=(",", ":")).encode("utf-8")
    if len(payload) > MAX_FRAME_BYTES:
        raise FrameError(f"frame of {len(payload)} bytes exceeds {MAX_FRAME_BYTES}")
    return struct.pack("!I", len(payload)) + payload


class FrameDecoder:
    """Incremental decoder: feed arbitrary chunks, get whole messages."""

    def __init__(self) -> None:
        self._buffer = bytearray()

    def feed(self, data: bytes) -> list[Any]:
        """Consume bytes; return every message completed by this feed."""
        self._buffer.extend(data)
        messages: list[Any] = []
        while True:
            if len(self._buffer) < LENGTH_PREFIX_BYTES:
                return messages
            (length,) = struct.unpack("!I", self._buffer[:LENGTH_PREFIX_BYTES])
            if length > MAX_FRAME_BYTES:
                raise FrameError(f"declared frame of {length} bytes exceeds {MAX_FRAME_BYTES}")
            end = LENGTH_PREFIX_BYTES + length
            if len(self._buffer) < end:
                return messages
            payload = bytes(self._buffer[LENGTH_PREFIX_BYTES:end])
            del self._buffer[:end]
            try:
                messages.append(json.loads(payload.decode("utf-8")))
            except UnicodeDecodeError as exc:
                raise FrameError(f"frame payload is not valid UTF-8: {exc}") from exc
            except json.JSONDecodeError as exc:
                raise FrameError(f"frame payload is not valid JSON: {exc}") from exc
