//! `lbap.ipc.v1` — length-prefixed JSON framing over the session Unix socket
//! (PSD §3.1: one-time token auth via inherited FD / 0600 secret file, never
//! argv). Rust and Python share this exact framing.

use std::collections::VecDeque;

pub const PROTOCOL_NAME: &str = "lbap.ipc.v1";

/// 4-byte big-endian length prefix (u32), then UTF-8 JSON bytes.
pub const LENGTH_PREFIX_BYTES: usize = 4;

/// Refuse absurd frames early; real messages (prompts, DOM snapshots) stay
/// far below this bound.
pub const MAX_FRAME_BYTES: u32 = 32 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum IpcError {
    #[error("frame of {0} bytes exceeds protocol limit of {1}")]
    FrameTooLarge(u32, u32),
    #[error("frame payload is not valid UTF-8 JSON: {0}")]
    InvalidJson(String),
    #[error("connection closed mid-frame (needed {0} more bytes)")]
    TruncatedFrame(u32),
}

/// Encode one message into a length-prefixed frame.
pub fn encode_frame(value: &serde_json::Value) -> Result<Vec<u8>, IpcError> {
    let payload = serde_json::to_vec(value).map_err(|e| IpcError::InvalidJson(e.to_string()))?;
    let len = u32::try_from(payload.len())
        .map_err(|_| IpcError::FrameTooLarge(u32::MAX, MAX_FRAME_BYTES))?;
    if len > MAX_FRAME_BYTES {
        return Err(IpcError::FrameTooLarge(len, MAX_FRAME_BYTES));
    }
    let mut out = Vec::with_capacity(LENGTH_PREFIX_BYTES + payload.len());
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(&payload);
    Ok(out)
}

/// Incremental decoder: feed network bytes in any chunking, receive whole
/// messages as soon as each frame completes.
#[derive(Debug, Default)]
pub struct FrameDecoder {
    buffer: VecDeque<u8>,
}

impl FrameDecoder {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Feed raw bytes; returns every message that completed with this feed.
    pub fn feed(&mut self, bytes: &[u8]) -> Result<Vec<serde_json::Value>, IpcError> {
        self.buffer.extend(bytes.iter().copied());
        let mut messages = Vec::new();
        loop {
            if self.buffer.len() < LENGTH_PREFIX_BYTES {
                return Ok(messages);
            }
            let len = u32::from_be_bytes([
                self.buffer[0],
                self.buffer[1],
                self.buffer[2],
                self.buffer[3],
            ]);
            if len > MAX_FRAME_BYTES {
                return Err(IpcError::FrameTooLarge(len, MAX_FRAME_BYTES));
            }
            let frame_len = usize::try_from(len).unwrap_or(usize::MAX);
            if self.buffer.len() < LENGTH_PREFIX_BYTES + frame_len {
                return Ok(messages);
            }
            self.drain(LENGTH_PREFIX_BYTES);
            let payload: Vec<u8> = self.drain(frame_len);
            let text =
                String::from_utf8(payload).map_err(|e| IpcError::InvalidJson(e.to_string()))?;
            let value =
                serde_json::from_str(&text).map_err(|e| IpcError::InvalidJson(e.to_string()))?;
            messages.push(value);
        }
    }

    fn drain(&mut self, n: usize) -> Vec<u8> {
        self.buffer.drain(..n).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn decode_all(bytes: &[u8]) -> Vec<serde_json::Value> {
        let mut dec = FrameDecoder::new();
        dec.feed(bytes).expect("feed")
    }

    #[test]
    fn protocol_constants_match_spec() {
        assert_eq!(PROTOCOL_NAME, "lbap.ipc.v1");
        assert_eq!(LENGTH_PREFIX_BYTES, 4);
    }

    #[test]
    fn roundtrip_single_frame() {
        let msg = json!({"type": "run.turn", "run_id": "r1", "prompt": "hi"});
        let bytes = encode_frame(&msg).expect("encode");
        assert_eq!(bytes[0..4], (bytes.len() as u32 - 4).to_be_bytes());
        assert_eq!(decode_all(&bytes), vec![msg]);
    }

    #[test]
    fn multiple_messages_in_one_stream() {
        let a = json!({"seq": 1});
        let b = json!({"seq": 2});
        let c = json!({"seq": 3});
        let mut stream = Vec::new();
        stream.extend(encode_frame(&a).expect("a"));
        stream.extend(encode_frame(&b).expect("b"));
        stream.extend(encode_frame(&c).expect("c"));
        assert_eq!(decode_all(&stream), vec![a, b, c]);
    }

    #[test]
    fn chunked_feeds_assemble_frames() {
        let msg = json!({"k": "payload-".repeat(40)});
        let bytes = encode_frame(&msg).expect("encode");
        let mut dec = FrameDecoder::new();
        let mut got = Vec::new();
        for chunk in bytes.chunks(7) {
            got.extend(dec.feed(chunk).expect("chunk"));
        }
        assert_eq!(got, vec![msg]);
    }

    #[test]
    fn oversized_length_is_rejected_without_allocating() {
        let mut dec = FrameDecoder::new();
        let huge = u32::MAX;
        let err = dec.feed(&huge.to_be_bytes()).expect_err("must reject");
        assert!(matches!(err, IpcError::FrameTooLarge(u32::MAX, _)));
    }

    #[test]
    fn invalid_utf8_payload_is_reported() {
        let mut bytes = encode_frame(&json!({"ok": true})).expect("encode");
        let n = bytes.len();
        bytes.truncate(n - 1);
        bytes.push(0xFF);
        // Corrupt the last payload byte but keep the declared length valid.
        let mut dec = FrameDecoder::new();
        let err = dec.feed(&bytes).expect_err("invalid utf8 must fail");
        assert!(matches!(err, IpcError::InvalidJson(_)));
    }
}
