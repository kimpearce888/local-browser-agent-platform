"""M1-07c: real search backends tested against a real local HTTP server
(`http.server` in a thread on 127.0.0.1:0) — fixture pages mirror the
documented SearXNG JSON API and the DuckDuckGo Lite HTML structure.
"""

import json
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import parse_qs, urlparse

import pytest

from host_worker.local_search import run_local_search, set_backend
from host_worker.search_backends import (
    SearchBackendConfigError,
    configure_from_env,
    duckduckgo_lite_backend,
    searxng_backend,
)

SEARXNG_PAYLOAD = {
    "query": "uv ruff",
    "results": [
        {"title": "Ruff docs", "url": "http://127.0.0.1:1/ruff", "content": "An fast linter"},
        {"title": "uv guide", "url": "http://127.0.0.1:1/uv", "content": "Python packaging"},
    ],
}

# Mirrors the DuckDuckGo Lite table structure (result-link anchors,
# result-snippet cells), trimmed to the parts the parser reads.
DDG_LITE_HTML = """<html><body><table>
<tr><td>1.</td><td>
<a rel="nofollow noopener" class="result-link" href="http://127.0.0.1:1/ruff">Ruff docs</a>
</td></tr>
<tr><td class="result-snippet">An fast linter</td></tr>
<tr><td>2.</td><td>
<a rel="nofollow noopener" class="result-link" href="http://127.0.0.1:1/uv">uv guide</a>
</td></tr>
<tr><td class="result-snippet">Python packaging</td></tr>
</table></body></html>"""


class FixtureHandler(BaseHTTPRequestHandler):
    def log_message(self, *args):  # silence the fixture server
        return

    def do_GET(self):  # noqa: N802 (stdlib naming)
        parsed = urlparse(self.path)
        query = parse_qs(parsed.query)
        if parsed.path == "/search" and query.get("format") == ["json"]:
            payload = dict(SEARXNG_PAYLOAD)
            payload["query"] = (query.get("q") or [""])[0]
            body = json.dumps(payload).encode()
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.end_headers()
            self.wfile.write(body)
        elif parsed.path == "/boom":
            self.send_response(500)
            self.end_headers()
            self.wfile.write(b"nope")
        elif parsed.path == "/lite/":
            body = DDG_LITE_HTML.encode()
            self.send_response(200)
            self.send_header("Content-Type", "text/html")
            self.end_headers()
            self.wfile.write(body)
        else:
            self.send_response(404)
            self.end_headers()


@pytest.fixture()
def fixture_base_url():
    server = ThreadingHTTPServer(("127.0.0.1", 0), FixtureHandler)
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    yield f"http://127.0.0.1:{server.server_address[1]}"
    server.shutdown()
    server.server_close()


class TestSearxngBackend:
    def test_parses_the_json_api(self, fixture_base_url):
        backend = searxng_backend(fixture_base_url)
        result = backend("uv ruff")
        assert result["status"] == "ok"
        assert result["engine"] == "searxng"
        assert result["query"] == "uv ruff"
        assert result["results"] == [
            {"title": "Ruff docs", "url": "http://127.0.0.1:1/ruff", "snippet": "An fast linter"},
            {"title": "uv guide", "url": "http://127.0.0.1:1/uv", "snippet": "Python packaging"},
        ]

    def test_server_errors_are_honest_structured_answers(self, fixture_base_url):
        backend = searxng_backend(fixture_base_url + "/boom")
        result = backend("anything")
        assert result["status"] == "error"
        assert "searxng" in result["reason"]

    def test_unreachable_server_is_an_error_not_empty_results(self):
        backend = searxng_backend("http://127.0.0.1:1")
        result = backend("anything")
        assert result["status"] == "error"

    def test_config_rejects_non_http_base_url(self):
        with pytest.raises(SearchBackendConfigError):
            searxng_backend("ftp://127.0.0.1:8888")


class TestDuckDuckGoLiteBackend:
    def test_parses_result_links_and_snippets(self, fixture_base_url):
        # base_url is injectable: the fixture serves the lite HTML at /lite/.
        backend = duckduckgo_lite_backend(base_url=fixture_base_url + "/lite/")
        result = backend("uv ruff")

        assert result["status"] == "ok"
        assert result["engine"] == "duckduckgo"
        assert result["results"] == [
            {"title": "Ruff docs", "url": "http://127.0.0.1:1/ruff", "snippet": "An fast linter"},
            {"title": "uv guide", "url": "http://127.0.0.1:1/uv", "snippet": "Python packaging"},
        ]

    def test_network_errors_are_structured(self):
        # Hermetic: a bound-then-closed loopback port is guaranteed
        # unreachable (CI runners have real internet; the default endpoint
        # would actually answer — this suite must never call out).
        listener = ThreadingHTTPServer(("127.0.0.1", 0), FixtureHandler)
        port = listener.server_address[1]
        listener.server_close()
        backend = duckduckgo_lite_backend(base_url=f"http://127.0.0.1:{port}/lite/")
        result = backend("anything")
        assert result["status"] == "error"
        assert "results" not in result
        assert "duckduckgo" in result["reason"]


class TestConfigureFromEnv:
    def test_unset_and_off_return_none(self):
        assert configure_from_env({}) is None
        assert configure_from_env({"LBAP_LOCAL_SEARCH_BACKEND": "off"}) is None

    def test_searxng_requires_a_url(self):
        with pytest.raises(SearchBackendConfigError):
            configure_from_env({"LBAP_LOCAL_SEARCH_BACKEND": "searxng"})

    def test_searxng_builds_a_working_backend(self, fixture_base_url):
        backend = configure_from_env(
            {
                "LBAP_LOCAL_SEARCH_BACKEND": "searxng",
                "LBAP_SEARXNG_URL": fixture_base_url,
            }
        )
        assert backend is not None
        result = backend("uv ruff")
        assert result["status"] == "ok"
        assert result["results"][0]["title"] == "Ruff docs"

    def test_unknown_name_is_a_loud_startup_error(self):
        with pytest.raises(SearchBackendConfigError):
            configure_from_env({"LBAP_LOCAL_SEARCH_BACKEND": "yahoo"})


def test_backend_plugs_into_the_existing_local_search_seam(fixture_base_url):
    set_backend(searxng_backend(fixture_base_url))
    try:
        # The seam returns the structured dict (the browser-use tool action
        # is what json-dumps it for the model).
        answer = run_local_search("uv ruff")
        assert answer["status"] == "ok"
        assert answer["engine"] == "searxng"
    finally:
        set_backend(None)
    assert run_local_search("anything")["status"] == "unavailable"
