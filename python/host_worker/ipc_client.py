"""Worker-side `lbap.ipc.v1` session client (PSD §3.1).

Direction convention (ADR-015): the worker is the initiator — it announces
`run.start` (with an idempotency key), begins turns, streams `run.event`
frames, and reports `run.done`; the supervisor persists every step through
the legal run-state graph and answers with typed acks. Message types are
role-agnostic so later milestones can add supervisor-initiated dispatch.

Token auth never uses argv: the one-time token is read from an inherited
file descriptor (`LBAP_IPC_TOKEN_FD`) or a `0600` secret file
(`LBAP_IPC_TOKEN_FILE`), both handed over by the supervisor.
"""

from __future__ import annotations

import asyncio
import json
import os
from collections import deque
from pathlib import Path
from typing import Any

from .ipc import MAX_FRAME_BYTES, PROTOCOL_NAME, FrameDecoder, encode_frame

HELLO_TIMEOUT_S = 10.0
ACK_TIMEOUT_S = 30.0

TOKEN_FD_ENV = "LBAP_IPC_TOKEN_FD"
TOKEN_FILE_ENV = "LBAP_IPC_TOKEN_FILE"


class IpcClientError(RuntimeError):
    """Base class for lbap.ipc.v1 client failures."""


class TokenSourceError(IpcClientError):
    """The one-time token could not be obtained from FD or 0600 file."""


class IpcAuthError(IpcClientError):
    """The supervisor rejected our hello (token mismatch)."""


class IpcProtocolError(IpcClientError):
    """Protocol/version mismatch or an unexpected frame shape."""


class IpcServerError(IpcClientError):
    """The supervisor replied with an error frame mid-session."""


def read_token_from_fd(fd: int) -> str:
    """Read the whole token from an inherited FD, then close the FD."""
    chunks: list[bytes] = []
    try:
        while True:
            chunk = os.read(fd, 4096)
            if not chunk:
                break
            chunks.append(chunk)
    finally:
        os.close(fd)
    token = b"".join(chunks).decode("utf-8").strip()
    if not token:
        raise TokenSourceError(f"inherited FD {fd} delivered an empty token")
    return token


def read_token_from_file(path: str | Path) -> str:
    """Read the token from a secret file, refusing any wider mode than 0600."""
    p = Path(path)
    try:
        mode = p.stat().st_mode & 0o777
    except OSError as exc:
        raise TokenSourceError(f"token file {p} is unreadable: {exc}") from exc
    if mode & 0o077:
        raise TokenSourceError(
            f"token file {p} has mode {oct(mode)}; a one-time token file must be 0600"
        )
    token = p.read_text(encoding="utf-8").strip()
    if not token:
        raise TokenSourceError(f"token file {p} is empty")
    return token


def token_from_environment(env: dict[str, str] | None = None) -> str:
    """Resolve the one-time token from FD or 0600 file env vars — never argv."""
    target = os.environ if env is None else env
    fd_value = target.get(TOKEN_FD_ENV, "").strip()
    file_value = target.get(TOKEN_FILE_ENV, "").strip()
    if fd_value:
        if not fd_value.isdigit():
            raise TokenSourceError(f"{TOKEN_FD_ENV} must be an integer FD, got {fd_value!r}")
        return read_token_from_fd(int(fd_value))
    if file_value:
        return read_token_from_file(file_value)
    raise TokenSourceError(
        f"no token source: set {TOKEN_FD_ENV} (inherited FD) or {TOKEN_FILE_ENV} (0600 file)"
    )


def encode_canonical_frame(message: Any) -> bytes:
    """Byte-canonical frame used by golden-vector tests on both languages:
    keys sorted, no whitespace, raw UTF-8, 4-byte big-endian length prefix.

    Live frames may use any JSON key order (decoders parse JSON); the
    canonical form exists so Rust and Python can assert byte-identical
    serialization in tests.
    """
    payload = json.dumps(message, ensure_ascii=False, separators=(",", ":"), sort_keys=True)
    raw = payload.encode("utf-8")
    if len(raw) > MAX_FRAME_BYTES:
        raise ValueError(f"frame exceeds {MAX_FRAME_BYTES}")
    return len(raw).to_bytes(4, "big") + raw


class IpcClient:
    """Authenticated lbap.ipc.v1 client over a session Unix socket."""

    def __init__(self, reader: asyncio.StreamReader, writer: asyncio.StreamWriter) -> None:
        self._reader = reader
        self._writer = writer
        self._decoder = FrameDecoder()
        self._pending: deque[dict[str, Any]] = deque()

    # M13-05 (D30): bounded transport retry with exponential backoff —
    # the endpoint file/socket may appear a beat after the worker starts.
    CONNECT_ATTEMPTS = 3
    CONNECT_BACKOFF_S = (0.5, 1.0, 2.0)

    @classmethod
    async def _open_transport(
        cls, socket_path: str | Path
    ) -> tuple[asyncio.StreamReader, asyncio.StreamWriter]:
        # Transport (M12-01): a Unix socket by path; on Windows the
        # supervisor writes an endpoint file whose content is
        # `tcp:127.0.0.1:<port>` — detect it and open loopback TCP.
        path = Path(socket_path)
        content = ""
        if path.is_file():
            try:
                content = path.read_text().strip()
            except OSError:
                content = ""
        if content.startswith("tcp:"):
            host, port_s = content[4:].rsplit(":", 1)
            return await asyncio.wait_for(
                asyncio.open_connection(host, int(port_s)), HELLO_TIMEOUT_S
            )
        return await asyncio.wait_for(
            asyncio.open_unix_connection(str(path)), HELLO_TIMEOUT_S
        )

    @classmethod
    async def connect(cls, socket_path: str | Path, token: str) -> IpcClient:
        last_error: Exception | None = None
        for attempt in range(cls.CONNECT_ATTEMPTS):
            try:
                reader, writer = await cls._open_transport(socket_path)
                break
            except (OSError, FileNotFoundError, TimeoutError) as exc:
                # Transport-level failures retry (bounded, exponential);
                # protocol/auth errors below do NOT — they are honest.
                last_error = exc
                if attempt < cls.CONNECT_ATTEMPTS - 1:
                    delay = cls.CONNECT_BACKOFF_S[min(attempt, len(cls.CONNECT_BACKOFF_S) - 1)]
                    await asyncio.sleep(delay)
        else:
            raise IpcProtocolError(
                f"ipc transport unreachable after {cls.CONNECT_ATTEMPTS} "
                f"attempts: {last_error}"
            )
        client = cls(reader, writer)
        try:
            await client._send({"v": 1, "type": "hello", "protocol": PROTOCOL_NAME, "token": token})
            reply = await client.recv()
        except BaseException:
            writer.close()
            raise
        if reply is None:
            raise IpcProtocolError("connection closed before hello_ok")
        if reply.get("type") == "error":
            code = reply.get("code")
            writer.close()
            if code == "auth_failed":
                raise IpcAuthError(reply.get("message", "auth failed"))
            if code == "protocol_mismatch":
                raise IpcProtocolError(reply.get("message", "protocol mismatch"))
            raise IpcServerError(reply.get("message", "hello rejected"))
        if reply.get("type") != "hello_ok" or reply.get("protocol") != PROTOCOL_NAME:
            writer.close()
            raise IpcProtocolError(f"unexpected hello reply: {reply!r}")
        return client

    async def _send(self, message: dict[str, Any]) -> None:
        self._writer.write(encode_frame(message))
        await self._writer.drain()

    async def recv(self) -> dict[str, Any] | None:
        """Next frame, or None when the supervisor closed the connection."""
        while not self._pending:
            chunk = await self._reader.read(8192)
            if not chunk:
                return None
            self._pending.extend(self._decoder.feed(chunk))
        return self._pending.popleft()

    async def request(
        self, message: dict[str, Any], *, timeout_s: float = ACK_TIMEOUT_S
    ) -> dict[str, Any]:
        """Send one request and await its ack frame."""
        await self._send(message)
        reply = await asyncio.wait_for(self.recv(), timeout_s)
        if reply is None:
            raise IpcProtocolError("connection closed while awaiting an ack")
        if reply.get("type") == "error":
            raise IpcServerError(reply.get("code", "error"), reply.get("message", ""))
        return reply

    # ---- typed session operations -------------------------------------------

    async def start_run(self, task: str, idempotency_key: str | None = None) -> str:
        msg: dict[str, Any] = {"v": 1, "type": "run.start", "task": task}
        if idempotency_key:
            msg["idempotency_key"] = idempotency_key
        reply = await self.request(msg)
        if reply.get("type") != "run.accepted" or not reply.get("run_id"):
            raise IpcProtocolError(f"unexpected run.start reply: {reply!r}")
        return str(reply["run_id"])

    async def begin_turn(self, run_id: str, prompt: str) -> None:
        reply = await self.request({"v": 1, "type": "run.turn", "run_id": run_id, "prompt": prompt})
        if reply.get("type") != "run.turn_ack":
            raise IpcProtocolError(f"unexpected run.turn reply: {reply!r}")

    async def emit_event(self, run_id: str, event: dict[str, Any]) -> int:
        reply = await self.request({"v": 1, "type": "run.event", "run_id": run_id, "event": event})
        if reply.get("type") != "run.event_ack" or "sequence" not in reply:
            raise IpcProtocolError(f"unexpected run.event reply: {reply!r}")
        return int(reply["sequence"])

    async def finish_run(
        self,
        run_id: str,
        status: str,
        final_result: str | None = None,
        usage: dict[str, Any] | None = None,
        judgement: str | None = None,
    ) -> None:
        msg: dict[str, Any] = {"v": 1, "type": "run.done", "run_id": run_id, "status": status}
        if final_result is not None:
            msg["final_result"] = final_result
        if usage is not None:
            msg["usage"] = usage
        if judgement is not None:
            # The verdict travels as structured JSON (PSD §4 judgement
            # field) — parsed here so the wire shape matches usage's.
            try:
                msg["judgement"] = json.loads(judgement)
            except ValueError:
                msg["judgement"] = {"raw": judgement}
        reply = await self.request(msg)
        if reply.get("type") != "run.done_ack":
            raise IpcProtocolError(f"unexpected run.done reply: {reply!r}")

    async def next_task(self) -> tuple[str, str | None] | None:
        """Ask the supervisor for the next follow-up task (ADR-021).

        The worker stays the initiator: it announces readiness after a
        finished run; the supervisor answers either `task.push` (execute
        on the SAME agent runner — browser-use `add_new_task()`
        continuation) or `bye` (nothing queued; the worker then sends
        `shutdown`). Returns None when the session is over.
        """
        reply = await self.request({"v": 1, "type": "task.next"})
        if reply.get("type") == "bye":
            return None
        task = reply.get("task")
        if reply.get("type") != "task.push" or not task or not isinstance(task, str):
            raise IpcProtocolError(f"unexpected task.next reply: {reply!r}")
        key = reply.get("idempotency_key")
        return (task, str(key) if key else None)

    async def shutdown(self) -> None:
        """Ask the supervisor to close the session politely."""
        await self._send({"v": 1, "type": "shutdown"})
        reply = await asyncio.wait_for(self.recv(), ACK_TIMEOUT_S)
        if reply is None or reply.get("type") != "bye":
            raise IpcProtocolError(f"expected bye, got {reply!r}")

    async def close(self) -> None:
        self._writer.close()
        await self._writer.wait_closed()
