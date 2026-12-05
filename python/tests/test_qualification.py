"""M1-07d qualification suite tests against a real local HTTP fixture
implementing the OpenAI-compatible surface (models / chat / tools /
json mode / vision / SSE streaming).
"""

import json
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import urlparse

import pytest

from host_worker.qualification import qualify


class ChatFixtureHandler(BaseHTTPRequestHandler):
    def log_message(self, *args):  # silence
        return

    def _json(self, payload, status=200):
        body = json.dumps(payload).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):  # noqa: N802
        if urlparse(self.path).path == "/v1/models":
            self._json({"data": [{"id": "probe-model"}]})
        else:
            self.send_response(404)
            self.end_headers()

    def do_POST(self):  # noqa: N802
        if urlparse(self.path).path != "/v1/chat/completions":
            self.send_response(404)
            self.end_headers()
            return
        length = int(self.headers.get("Content-Length", "0"))
        body = json.loads(self.rfile.read(length) or b"{}")

        if body.get("stream"):
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.end_headers()
            for i in range(3):
                chunk = json.dumps({"choices": [{"delta": {"content": f"c{i}"}}]})
                self.wfile.write(f"data: {chunk}\n\n".encode())
                self.wfile.flush()
                time.sleep(0.01)
            self.wfile.write(b"data: [DONE]\n\n")
            return

        message = {"role": "assistant", "content": "OK"}
        if "tools" in body:
            message = {
                "role": "assistant",
                "content": None,
                "tool_calls": [
                    {
                        "id": "call_1",
                        "type": "function",
                        "function": {"name": "echo", "arguments": '{"text": "probe"}'},
                    }
                ],
            }
        elif (body.get("response_format") or {}).get("type") == "json_object":
            message = {"role": "assistant", "content": '{"ok": true}'}
        elif isinstance(body.get("messages", [{}])[-1].get("content"), list):
            # vision request (image_url parts) — succeed like a VLM would
            message = {"role": "assistant", "content": "I see a 1x1 image."}
        self._json(
            {
                "choices": [{"message": message}],
                "usage": {"prompt_tokens": 5, "completion_tokens": 4},
            }
        )


@pytest.fixture()
def fixture_base_url():
    server = ThreadingHTTPServer(("127.0.0.1", 0), ChatFixtureHandler)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    yield f"http://127.0.0.1:{server.server_address[1]}"
    server.shutdown()
    server.server_close()


def test_full_capability_record_against_a_vlm_like_server(fixture_base_url):
    record = qualify(
        base_url=fixture_base_url,
        model="probe-model",
        ctx_tokens=8192,
        vision=True,
    )
    assert record["reachable"] is True
    assert record["chat"] is True
    assert record["tool_calling"] is True
    assert record["structured_json"] is True
    assert record["vision_screenshot"] is True
    assert record["streaming_cancel"] is True
    assert record["python_repl_exec"] is True
    assert record["context_window_tokens"] == 8192
    # 4 completion tokens over the measured wall time — a positive rate.
    assert isinstance(record["tokens_per_sec"], float) and record["tokens_per_sec"] > 0


def test_text_only_model_reports_null_vision_not_failure(fixture_base_url):
    record = qualify(base_url=fixture_base_url, model="probe-model", vision=False)
    assert record["vision_screenshot"] is None, "not applicable ≠ failed"
    assert record["chat"] is True


def test_unreachable_server_short_circuits_honestly():
    record = qualify(base_url="http://127.0.0.1:1", model="m")
    assert record["reachable"] is False
    # No other capability was "tested" — the record must not pretend.
    assert record["chat"] is None
    assert record["tool_calling"] is None
    assert record["structured_json"] is None


def test_invalid_base_url_is_a_config_error():
    from host_worker.qualification import QualificationError

    with pytest.raises(QualificationError):
        qualify(base_url="gopher://127.0.0.1:70", model="m")


def test_cli_writes_the_capability_record(fixture_base_url, tmp_path):
    from host_worker.qualification import main

    out = tmp_path / "caps.json"
    spec = json.dumps(
        {
            "model": "probe-model",
            "base_url": fixture_base_url,
            "ctx_tokens": 8192,
            "vision": False,
        }
    )
    exit_code = main(["--spec", spec, "--out", str(out)])
    assert exit_code == 0
    saved = json.loads(out.read_text())
    assert saved["model"] == "probe-model"
    assert saved["context_window_tokens"] == 8192
    assert saved["reachable"] is True
