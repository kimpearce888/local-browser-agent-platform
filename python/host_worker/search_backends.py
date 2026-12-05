"""Real local search backends for `host_worker.local_search`
(PSD §3.1 / PRD FR-06, M1-07): replace billed cloud `web_search=True`
with a SearXNG instance or the DuckDuckGo Lite HTML endpoint.

Design notes:
- Backends are plain functions `(query) -> dict` matching the existing
  `local_search.Backend` contract, so `run_local_search` and the
  browser-use tool registration are untouched.
- HTTP is `urllib.request` with an injectable opener: tests run against
  a local fixture server; production honors the split-plane egress rules
  (SearXNG is a self-hosted service; DuckDuckGo is the one sanctioned
  internet fetch for search and keeps working through an explicit proxy
  if the operator configures one).
- SearXNG parses the JSON API (`/search?q=...&format=json`); DuckDuckGo
  Lite parses the result-link anchors/snippets from the HTML table via
  `html.parser` (no extra dependency).
- Failures are honest structured answers, never silent empty results.
"""

from __future__ import annotations

import json
import urllib.error
import urllib.parse
import urllib.request
from collections.abc import Callable
from html.parser import HTMLParser
from typing import Any

DEFAULT_TIMEOUT_S = 10.0
SEARCH_UNAVAILABLE = "unavailable"

Opener = Callable[..., Any]  # urllib.request.urlopen-shaped


class SearchBackendConfigError(ValueError):
    """Raised when the backend configuration itself is invalid."""


def _fetch_json(url: str, opener: Opener, timeout: float) -> dict[str, Any]:
    with opener(url, timeout=timeout) as response:
        body = response.read().decode("utf-8", errors="replace")
    return json.loads(body)


def _fetch_text(url: str, opener: Opener, timeout: float) -> str:
    with opener(url, timeout=timeout) as response:
        return response.read().decode("utf-8", errors="replace")


def searxng_backend(
    base_url: str,
    timeout: float = DEFAULT_TIMEOUT_S,
    opener: Opener = urllib.request.urlopen,
) -> Callable[[str], dict[str, Any]]:
    """Build a backend against a self-hosted SearXNG JSON API."""
    if not base_url.lower().startswith(("http://", "https://")):
        raise SearchBackendConfigError(f"SearXNG base_url must be http(s), got {base_url!r}")
    endpoint = base_url.rstrip("/") + "/search"

    def search(query: str) -> dict[str, Any]:
        url = f"{endpoint}?{urllib.parse.urlencode({'q': query, 'format': 'json'})}"
        try:
            payload = _fetch_json(url, opener, timeout)
        except (urllib.error.URLError, TimeoutError, json.JSONDecodeError, OSError) as exc:
            return {"status": "error", "reason": f"searxng: {exc}", "query": query}
        results = [
            {
                "title": item.get("title", ""),
                "url": item.get("url", ""),
                "snippet": item.get("content", ""),
            }
            for item in payload.get("results", [])
        ]
        return {"status": "ok", "engine": "searxng", "query": query, "results": results}

    return search


class _DuckDuckGoLiteParser(HTMLParser):
    """Extract (title, url, snippet) triples from DuckDuckGo Lite HTML.

    Real page structure: each result is a table row whose anchor has
    class `result-link`; the snippet is a following cell with class
    `result-snippet`. Parse in document order and pair them up.
    """

    def __init__(self) -> None:
        super().__init__()
        self.results: list[dict[str, str]] = []
        self._in_link = False
        self._link_href = ""
        self._link_text: list[str] = []
        self._in_snippet = False
        self._snippet_text: list[str] = []

    def handle_starttag(self, tag: str, attrs: list[tuple[str, str | None]]) -> None:
        class_attr = dict(attrs).get("class", "")
        if tag == "a" and "result-link" in class_attr:
            self._in_link = True
            self._link_href = dict(attrs).get("href") or ""
            self._link_text = []
        elif tag == "td" and "result-snippet" in class_attr:
            self._in_snippet = True
            self._snippet_text = []

    def handle_data(self, data: str) -> None:
        if self._in_link:
            self._link_text.append(data)
        elif self._in_snippet:
            self._snippet_text.append(data)

    def handle_endtag(self, tag: str) -> None:
        if tag == "a" and self._in_link:
            self._in_link = False
            self.results.append(
                {
                    "title": "".join(self._link_text).strip(),
                    "url": self._link_href,
                    "snippet": "",
                }
            )
        elif tag == "td" and self._in_snippet:
            self._in_snippet = False
            snippet = "".join(self._snippet_text).strip()
            if self.results:
                self.results[-1]["snippet"] = snippet


def duckduckgo_lite_backend(
    timeout: float = DEFAULT_TIMEOUT_S,
    opener: Opener = urllib.request.urlopen,
    base_url: str = "https://lite.duckduckgo.com/lite/",
) -> Callable[[str], dict[str, Any]]:
    """Build a backend against the DuckDuckGo Lite HTML endpoint
    (`base_url` is overridable so tests can point at a local fixture)."""

    def search(query: str) -> dict[str, Any]:
        url = base_url.rstrip("/") + "/" + "?" + urllib.parse.urlencode({"q": query})
        try:
            page = _fetch_text(url, opener, timeout)
        except (urllib.error.URLError, TimeoutError, OSError) as exc:
            return {"status": "error", "reason": f"duckduckgo: {exc}", "query": query}
        parser = _DuckDuckGoLiteParser()
        parser.feed(page)
        return {
            "status": "ok",
            "engine": "duckduckgo",
            "query": query,
            "results": parser.results,
        }

    return search


BACKEND_LOCAL_SEARCH_ENV = "LBAP_LOCAL_SEARCH_BACKEND"
SEARXNG_URL_ENV = "LBAP_SEARXNG_URL"


def configure_from_env(
    env: dict[str, str] | None = None,
    opener: Opener = urllib.request.urlopen,
) -> Callable[[str], dict[str, Any]] | None:
    """Resolve the worker's search backend from env (M1-07 wiring).

    - unset/`off` → None (the honest "unavailable" answer stays);
    - `searxng` → SearXNG JSON API at `LBAP_SEARXNG_URL` (required);
    - `duckduckgo` → DuckDuckGo Lite.

    Raises:
        SearchBackendConfigError: on an unknown backend name or a missing
            SearXNG URL — loud at startup, never mid-task.
    """
    import os

    target = os.environ if env is None else env
    name = target.get(BACKEND_LOCAL_SEARCH_ENV, "").strip().lower()
    if not name or name == "off":
        return None
    if name == "searxng":
        base_url = target.get(SEARXNG_URL_ENV, "").strip()
        if not base_url:
            raise SearchBackendConfigError(
                f"{SEARXNG_URL_ENV} is required when {BACKEND_LOCAL_SEARCH_ENV}=searxng"
            )
        return searxng_backend(base_url, opener=opener)
    if name == "duckduckgo":
        return duckduckgo_lite_backend(opener=opener)
    raise SearchBackendConfigError(
        f"{BACKEND_LOCAL_SEARCH_ENV} must be 'off', 'searxng' or 'duckduckgo', got {name!r}"
    )
