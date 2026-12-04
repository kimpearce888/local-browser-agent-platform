"""Tests for lbap.ipc.v1 framing (mirrors Rust agent-runtime tests)."""

import json

import pytest

from host_worker.ipc import PROTOCOL_NAME, FrameDecoder, FrameError, encode_frame


def test_protocol_name_matches_spec():
    assert PROTOCOL_NAME == "lbap.ipc.v1"


def test_single_frame_roundtrip():
    msg = {"type": "run.turn", "run_id": "r1", "prompt": "hi"}
    raw = encode_frame(msg)
    assert len(raw) >= 4
    assert int.from_bytes(raw[:4], "big") == len(raw) - 4
    assert FrameDecoder().feed(raw) == [msg]


def test_multiple_messages_in_one_stream():
    msgs = [{"seq": i} for i in range(1, 4)]
    stream = b"".join(encode_frame(m) for m in msgs)
    assert FrameDecoder().feed(stream) == msgs


def test_chunked_feeds_assemble_frames():
    msg = {"k": "payload-" * 40}
    raw = encode_frame(msg)
    decoder = FrameDecoder()
    got: list = []
    for i in range(0, len(raw), 7):
        got.extend(decoder.feed(raw[i : i + 7]))
    assert got == [msg]


def test_oversized_declared_length_rejected():
    decoder = FrameDecoder()
    with pytest.raises(FrameError, match="exceeds"):
        decoder.feed((2**32 - 1).to_bytes(4, "big"))


def test_encode_rejects_oversized_payload(monkeypatch):
    import host_worker.ipc as ipc

    monkeypatch.setattr(ipc, "MAX_FRAME_BYTES", 16)
    with pytest.raises(FrameError):
        ipc.encode_frame({"x": "y" * 32})


def test_invalid_payload_bytes_are_reported():
    raw = bytearray(encode_frame({"ok": True}))
    raw[-1] = 0xFF
    with pytest.raises(FrameError):
        FrameDecoder().feed(bytes(raw))


def test_json_payload_matches_rust_framing():
    """Rust encodes compact JSON without spaces; Python must interop."""
    raw = encode_frame({"a": 1, "b": [1, 2]})
    payload = raw[4:].decode("utf-8")
    assert payload == '{"a":1,"b":[1,2]}'
    assert json.loads(payload) == {"a": 1, "b": [1, 2]}
