#!/usr/bin/env python3
"""M8-01: multi-page fixture site + OpenAI-compatible mock LLM (LM Studio
dialect). Serves on one port:

- /v1/models + /v1/chat/completions (+ /chat/completions): the mock LLM —
  returns the SAME tool-call plan the M7 e2e proved completes real runs
  (navigate to the fixture home page, then finish with success=true).
- /, /products, /cart, /form, /done: a REAL multi-page local site the
  agent drives (links, a form, dynamic content per visit).
"""

from __future__ import annotations

import json
import re
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

VISITS: dict[str, int] = {}

PAGES = {
    "/": ("LBAP Fixture — Home", "<h1>Fixture Home</h1><p id='welcome'>Welcome to the local fixture site.</p>"
          "<ul><li><a href='/products'>Products</a></li><li><a href='/form'>Form</a></li></ul>"),
    "/products": ("LBAP Fixture — Products", "<h1>Products</h1><ul>"
                  "<li data-sku='fx-1'>Fixture Widget — 19.90</li><li data-sku='fx-2'>Fixture Gizmo — 42.00</li></ul>"
                  "<p><a href='/cart'>Cart</a></p>"),
    "/cart": ("LBAP Fixture — Cart", "<h1>Cart</h1><p id='count'>0 items</p><p><a href='/form'>Checkout</a></p>"),
    "/form": ("LBAP Fixture — Form", "<h1>Checkout</h1><form action='/done' method='get'>"
              "<input name='email' placeholder='email' aria-label='email'>"
              "<button type='submit'>Place order</button></form>"),
    "/done": ("LBAP Fixture — Order placed", "<h1>Order placed</h1><p id='ok'>Thanks — order recorded.</p>"),
}


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *args):  # noqa: N802 — keep the walkthrough stdout clean
        return

    def do_POST(self):  # noqa: N802
        # M10-07: browser-use 1.0.9 (via pydantic-ai's OpenAI provider)
        # POSTs /v1/chat/completions — BaseHTTPRequestHandler 501s a POST
        # when no do_POST exists. Delegate to the SAME handler the GET
        # path used (routing on self.command, not the method name).
        self.handle_any()

    def do_GET(self):  # noqa: N802
        self.handle_any()

    def handle_any(self):
        path = self.path.split("?")[0]
        if path.startswith("/v1/models"):
            body = json.dumps({"data": [{"id": "fixture-agent", "object": "model"}]}).encode()
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)
            return
        if "chat/completions" in path and self.command == "POST":
            length = int(self.headers.get("Content-Length") or 0)
            body = json.loads(self.rfile.read(length) or b"{}")
            VISITS["llm"] = VISITS.get("llm", 0) + 1
            # M10-07: the worker's agent is browser-use 1.0.9 — a Python-REPL
            # harness agent exposing exactly ONE tool (`python`) whose code
            # calls synchronous browser-harness helpers (new_tab/goto_url/
            # wait_for_load/page_info). The M8-era "browser:Navigate" /
            # "agent:done" tool names no longer exist in that surface, so
            # the canned plan drives the REAL protocol: turn 1 navigates
            # through the REPL, turn 2 answers as plain text (pydantic-ai
            # finishes the run on a no-tool-call reply).
            if VISITS.get("llm", 0) % 2 == 1:
                code = (
                    "new_tab('http://127.0.0.1:" + PORT + "/'); "
                    "wait_for_load(); page_info()"
                )
                tool = {
                    "id": "call-fixture-navigate",
                    "type": "function",
                    "function": {"name": "python", "arguments": json.dumps({"code": code})},
                }
                payload = {
                    "id": "chatcmpl-m8",
                    "object": "chat.completion",
                    "model": body.get("model", "fixture-agent"),
                    "choices": [{"index": 0, "finish_reason": "tool_calls", "message": {"role": "assistant", "tool_calls": [tool]}}],
                }
            else:
                payload = {
                    "id": "chatcmpl-m8",
                    "object": "chat.completion",
                    "model": body.get("model", "fixture-agent"),
                    "choices": [{"index": 0, "finish_reason": "stop", "message": {"role": "assistant", "content": "Fixture page opened and verified; task finished successfully."}}],
                }
            out = json.dumps(payload).encode()
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(out)))
            self.end_headers()
            self.wfile.write(out)
            return
        if self.command != "GET":
            self.send_response(404)
            self.end_headers()
            return
        # M10-07: honest traffic probe — the walkthrough's HAR assert needs
        # an independent signal that the agent browser REALLY reached the
        # fixture site (the HAR is per-session and can miss agent tabs).
        if path == "/stats":
            body = json.dumps(VISITS).encode()
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)
            return
        page = PAGES.get(path)
        if page is None:
            self.send_response(404)
            self.end_headers()
            return
        title, html = page
        VISITS[path] = VISITS.get(path, 0) + 1
        # /cart reflects the visit count — dynamic content a real agent must read.
        html = re.sub(r"<p id='count'>\d+ items</p>", f"<p id='count'>{VISITS[path]} items</p>", html)
        doc = f"<!doctype html><html><head><title>{title}</title></head><body>{html}<p>visit {VISITS[path]}</p></body></html>"
        data = doc.encode()
        self.send_response(200)
        self.send_header("Content-Type", "text/html; charset=utf-8")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)


def main() -> None:
    global PORT
    import sys
    PORT = sys.argv[1] if len(sys.argv) > 1 else "8919"
    server = ThreadingHTTPServer(("127.0.0.1", int(PORT)), Handler)
    print(f"m8 fixture+llm ready on 127.0.0.1:{PORT}", flush=True)
    server.serve_forever()


if __name__ == "__main__":
    main()
