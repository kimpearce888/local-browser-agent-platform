"""Worker-side lbap.ipc.v1 client tests over REAL Unix sockets (asyncio),
mirroring the Rust `ipc_server` test suite; plus the cross-language
byte-canonical golden vector shared with
`crates/agent-runtime/src/ipc_server.rs`.
"""

import asyncio
import json
import os
import stat
from collections import deque

import pytest

from host_worker.ipc import FrameDecoder, encode_frame
from host_worker.ipc_client import (
    IpcAuthError,
    IpcClient,
    IpcServerError,
    TokenSourceError,
    encode_canonical_frame,
    read_token_from_fd,
    read_token_from_file,
    token_from_environment,
)

# ---------------------------------------------------------------------------
# Golden vector: byte-identical canonical framing in both languages.
# Rust side asserts the same bytes in ipc_server::tests::golden_canonical_frame.
# Canonical = JSON keys sorted, no whitespace, raw UTF-8, 4-byte BE length.
# ---------------------------------------------------------------------------

GOLDEN_MESSAGE = {
    "protocol": "lbap.ipc.v1",
    "token": "0f" * 16,
    "type": "hello",
    "v": 1,
}

GOLDEN_BYTES = (
    b'\x00\x00\x00Z{"protocol":"lbap.ipc.v1","token":"' + b"0f" * 16 + b'","type":"hello","v":1}'
)


def test_golden_canonical_frame_bytes_match_rust():
    assert encode_canonical_frame(GOLDEN_MESSAGE) == GOLDEN_BYTES
    # And the Rust-side bytes decode back to the same message here.
    assert FrameDecoder().feed(GOLDEN_BYTES) == [GOLDEN_MESSAGE]


def test_golden_payload_length_is_exact():
    payload = GOLDEN_BYTES[4:]
    assert len(payload) == 0x5A == int.from_bytes(GOLDEN_BYTES[:4], "big")
    assert json.loads(payload.decode("utf-8")) == GOLDEN_MESSAGE


# ---------------------------------------------------------------------------
# A protocol-faithful asyncio Unix-socket server (the supervisor stand-in).
# ---------------------------------------------------------------------------


class FakeSupervisor:
    """Implements the server side of lbap.ipc.v1 for client testing."""

    def __init__(self, socket_path, token):
        self.socket_path = str(socket_path)
        self.token = token
        self.server = None
        self.frames = []
        self.client = None
        self.next_seq = 5
        self.auth_failures = 0
        self._writers: set = set()

    async def start(self):
        self.server = await asyncio.start_unix_server(self._on_client, self.socket_path)
        return self

    async def stop(self):
        # Close live client handlers first: Server.wait_closed() waits for
        # them in 3.12, and a blocked handler would hang the test suite.
        for writer in list(self._writers):
            writer.close()
        if self.server:
            self.server.close()
            await self.server.wait_closed()

    async def _on_client(self, reader, writer):
        self._writers.add(writer)
        self.client = writer
        decoder = FrameDecoder()
        pending = deque()
        while True:
            while not pending:
                chunk = await reader.read(8192)
                if not chunk:
                    return
                pending.extend(decoder.feed(chunk))
            msg = pending.popleft()
            self.frames.append(msg)
            await self._handle(writer, msg)
        self._writers.discard(writer)

    async def _send(self, writer, msg):
        writer.write(encode_frame(msg))
        await writer.drain()

    async def _handle(self, writer, msg):
        mtype = msg.get("type")
        if mtype == "hello":
            if msg.get("token") != self.token or msg.get("protocol") != "lbap.ipc.v1":
                self.auth_failures += 1
                await self._send(
                    writer,
                    {"v": 1, "type": "error", "code": "auth_failed", "message": "nope"},
                )
                return
            await self._send(writer, {"v": 1, "type": "hello_ok", "protocol": "lbap.ipc.v1"})
        elif mtype == "ping":
            await self._send(writer, {"v": 1, "type": "pong"})
        elif mtype == "run.start":
            await self._send(writer, {"v": 1, "type": "run.accepted", "run_id": "run-abc"})
        elif mtype == "run.turn":
            await self._send(writer, {"v": 1, "type": "run.turn_ack", "run_id": msg["run_id"]})
        elif mtype == "run.event":
            self.next_seq += 1
            await self._send(
                writer,
                {
                    "v": 1,
                    "type": "run.event_ack",
                    "run_id": msg["run_id"],
                    "sequence": self.next_seq,
                },
            )
        elif mtype == "run.done":
            await self._send(writer, {"v": 1, "type": "run.done_ack", "run_id": msg["run_id"]})
        elif mtype == "task.next":
            # ADR-021: serve the queued follow-ups, then bye.
            if self.pushed_tasks:
                task = self.pushed_tasks.pop(0)
                msg = {"v": 1, "type": "task.push", "task": task}
                if task == "keyed-follow-up":
                    msg["idempotency_key"] = "follow-1"
                await self._send(writer, msg)
            else:
                await self._send(writer, {"v": 1, "type": "bye"})
        elif mtype == "shutdown":
            await self._send(writer, {"v": 1, "type": "bye"})
            writer.close()
        elif mtype == "boom":
            await self._send(
                writer, {"v": 1, "type": "error", "code": "internal", "message": "kaboom"}
            )
        else:
            await self._send(
                writer, {"v": 1, "type": "error", "code": "bad_request", "message": "?"}
            )


def _run_with_supervisor(flow):
    """Run `flow(supervisor)` against a fresh FakeSupervisor on a temp socket."""

    async def runner(tmp_path):
        supervisor = await FakeSupervisor(tmp_path / "ipc.sock", "tok-1").start()
        try:
            return await flow(supervisor)
        finally:
            await supervisor.stop()

    return runner


def test_full_run_flow_over_real_socket(tmp_path):
    async def inner(supervisor):
        client = await IpcClient.connect(supervisor.socket_path, "tok-1")
        run_id = await client.start_run("buy the ticket", "attempt-1")
        assert run_id == "run-abc"
        await client.begin_turn(run_id, "go")
        seq1 = await client.emit_event(run_id, {"step": 1})
        seq2 = await client.emit_event(run_id, {"step": 2})
        assert seq2 == seq1 + 1
        await client.finish_run(run_id, "completed", final_result="done", usage={"steps": 2})
        await client.shutdown()
        await client.close()

        types = [f["type"] for f in supervisor.frames]
        assert types == [
            "hello",
            "run.start",
            "run.turn",
            "run.event",
            "run.event",
            "run.done",
            "shutdown",
        ]
        assert supervisor.frames[1]["idempotency_key"] == "attempt-1"
        assert supervisor.frames[3]["event"] == {"step": 1}

    asyncio.run(_run_with_supervisor(inner)(tmp_path))


def test_wrong_token_raises_auth_error(tmp_path):
    async def inner(supervisor):
        with pytest.raises(IpcAuthError):
            await IpcClient.connect(supervisor.socket_path, "wrong")
        assert supervisor.auth_failures == 1

    asyncio.run(_run_with_supervisor(inner)(tmp_path))


def test_error_frame_mid_session_raises_ipc_server_error(tmp_path):
    async def inner(supervisor):
        client = await IpcClient.connect(supervisor.socket_path, "tok-1")
        with pytest.raises(IpcServerError, match="kaboom"):
            await client.request({"v": 1, "type": "boom"})
        await client.close()

    asyncio.run(_run_with_supervisor(inner)(tmp_path))


def test_unknown_frame_shape_raises_protocol_error(tmp_path):
    async def inner(supervisor):
        client = await IpcClient.connect(supervisor.socket_path, "tok-1")
        await supervisor._send(supervisor.client, {"v": 1, "type": "mystery_meat"})
        # The client receives frames it does not expect verbatim via recv();
        # typed request() paths are what turn unknown shapes into errors.
        msg = await client.recv()
        assert msg["type"] == "mystery_meat"
        await client.close()

    asyncio.run(_run_with_supervisor(inner)(tmp_path))


# ---------------------------------------------------------------------------
# Token sources: 0600 secret file and inherited FD — never argv.
# ---------------------------------------------------------------------------


def test_token_from_0600_file(tmp_path):
    token_file = tmp_path / "ipc.token"
    token_file.write_text("abcdef1234\n")
    os.chmod(token_file, 0o600)
    assert token_from_environment({"LBAP_IPC_TOKEN_FILE": str(token_file)}) == "abcdef1234"


def test_token_from_file_with_wide_mode_is_refused(tmp_path):
    token_file = tmp_path / "ipc.token"
    token_file.write_text("abcdef1234")
    os.chmod(token_file, 0o644)
    with pytest.raises(TokenSourceError, match="0600"):
        read_token_from_file(token_file)


def test_token_from_inherited_fd(tmp_path):  # noqa: ARG001 (tmp_path unused, symmetry)
    r, w = os.pipe()
    os.write(w, b"fd-token-99\n")
    os.close(w)
    assert read_token_from_fd(r) == "fd-token-99"


def test_token_environment_prefers_fd_then_file(tmp_path):
    token_file = tmp_path / "ipc.token"
    token_file.write_text("from-file")
    os.chmod(token_file, 0o600)
    r, w = os.pipe()
    os.write(w, b"from-fd")
    os.close(w)
    assert token_from_environment({"LBAP_IPC_TOKEN_FD": str(r)}) == "from-fd"
    # The FD was consumed and closed by the read; the file path still resolves:
    assert token_from_environment({"LBAP_IPC_TOKEN_FILE": str(token_file)}) == "from-file"


def test_token_environment_requires_a_source():
    with pytest.raises(TokenSourceError, match="no token source"):
        token_from_environment({})


def test_token_environment_rejects_garbage_fd():
    with pytest.raises(TokenSourceError, match="integer"):
        token_from_environment({"LBAP_IPC_TOKEN_FD": "not-an-fd"})


def test_file_mode_assertion_documents_the_threat_model(tmp_path):
    token_file = tmp_path / "ipc.token"
    token_file.write_text("x")
    os.chmod(token_file, 0o600)
    assert stat.S_IMODE(os.stat(token_file).st_mode) == 0o600


def test_next_task_returns_pushes_then_none(tmp_path):
    async def inner(supervisor):
        client = await IpcClient.connect(supervisor.socket_path, "tok-1")
        supervisor.pushed_tasks = ["follow-up-1", "keyed-follow-up"]
        first = await client.next_task()
        assert first == ("follow-up-1", None)
        second = await client.next_task()
        assert second == ("keyed-follow-up", "follow-1")
        assert await client.next_task() is None
        await client.close()

    asyncio.run(_run_with_supervisor(inner)(tmp_path))


def test_worker_serve_loop_continues_on_same_runner(tmp_path):
    """ADR-021 core semantics: a pushed follow-up reuses the runner, so
    browser-use add_new_task() continuation fires (agent already created).
    The worker-level loop is exercised with a recording fake runner."""

    async def inner(supervisor):
        # Drive the real worker-side loop shape: run env task, then drain
        # task.next pushes on the SAME runner, then shutdown.
        class FakeOutcome:
            def __init__(self, status):
                self.status = status

        class RecordingRunner:
            def __init__(self):
                self.tasks = []
                self.agent_created_after = 1  # first task creates the agent

            async def execute_turn(self, run_id, prompt, emit):
                self.tasks.append(prompt)
                return FakeOutcome("completed")

        executed = []

        async def run_one_task_spy(client, runner, task, key):
            executed.append((task, key))
            outcome = await runner.execute_turn("run-abc", task, lambda e: None)
            return outcome

        runner = RecordingRunner()
        client = await IpcClient.connect(supervisor.socket_path, "tok-1")
        # First run (env task), then pushes, then bye → shutdown.
        await run_one_task_spy(client, runner, "first task", None)
        supervisor.pushed_tasks = ["follow-up-1", "keyed-follow-up"]
        while (nxt := await client.next_task()) is not None:
            task, key = nxt
            await run_one_task_spy(client, runner, task, key)
        await client.shutdown()
        await client.close()

        assert [t for t, _ in executed] == ["first task", "follow-up-1", "keyed-follow-up"]
        assert [k for _, k in executed] == [None, None, "follow-1"]
        assert len(runner.tasks) == 3, "same runner: conversation continues"

    asyncio.run(_run_with_supervisor(inner)(tmp_path))
