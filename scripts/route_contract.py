#!/usr/bin/env python3
"""UI⇄Rust route-contract guard (v2.0.3, closes B1-style drift).

Parses every `/api/v1/*` and `/api/v4/*` path + HTTP method declared in
`ui/src/api.ts` (both the `req(...)` helper and raw `fetch(...)` calls)
and asserts an exact matching `.route("<path>", get(...).post(...))`
exists in `crates/api-server/src/*.rs`.

Normalization:
- `${expr}` template holes and `{param}` axum params both become `{P}`
  (parameter NAMES may drift, the shape must not);
- query strings (`?x=y`) are stripped;
- a UI path ending in a dynamic final segment may match a set of literal
  Rust routes sharing the same base (e.g. `/approvals/{id}/grant|deny`
  served as two literal routes) or a base route followed by a query
  blob (e.g. `/recordings/{s}/video?key=…` served at `.../video`).

Exit 0 = every UI route exists in the Rust router with the same method.
Exit 1 = drift (the ledger names the missing pairs).

Run: `python3 scripts/route_contract.py` (CI: agent-hygiene job).
"""

from __future__ import annotations

import re
import sys
from pathlib import Path

REPO = Path(__file__).resolve().parents[1]
API_TS = REPO / "ui" / "src" / "api.ts"
RUST_DIR = REPO / "crates" / "api-server" / "src"

METHOD_AHEAD = re.compile(r"method:\s*[\"']([A-Za-z]+)[\"']")
TOP_MEMBER = re.compile(r"\n  [A-Za-z_$][A-Za-z0-9_$]*\s*:")
QUERY = re.compile(r"\?.*$")
RUST_PARAM = re.compile(r"\{[^}]+\}")
RUST_METHODS = re.compile(r"\b(get|post|put|patch|delete|head)\s*\(")


def norm_ui(path: str) -> str:
    # queries first, then any remaining hole/param shape
    return RUST_PARAM.sub("{P}", QUERY.sub("", path))


def norm_rust(path: str) -> str:
    return RUST_PARAM.sub("{P}", path)


def ui_routes() -> list[tuple[str, str]]:
    text = API_TS.read_text(encoding="utf-8")
    found: list[tuple[str, str]] = []
    i, n = 0, len(text)
    while i < n:
        c = text[i]
        if c not in "\"'`":
            i += 1
            continue
        # Consume one string/template literal. Inside backticks, whole
        # `${…}` expressions collapse to `{P}` (quotes inside them must
        # not terminate the literal — see decideApproval).
        j = i + 1
        parts: list[str] = []
        while j < n:
            ch = text[j]
            if ch == "\\":
                j += 2
                continue
            if c == "`" and ch == "$" and j + 1 < n and text[j + 1] == "{":
                depth, k = 1, j + 2
                while k < n and depth:
                    if text[k] == "{":
                        depth += 1
                    elif text[k] == "}":
                        depth -= 1
                    k += 1
                parts.append("{P}")
                j = k
                continue
            if ch == c:
                break
            parts.append(ch)
            j += 1
        lit = "".join(parts)
        if lit.startswith("/api/v1/") or lit.startswith("/api/v4/"):
            # Method: search only THIS entry's region (until the next
            # top-level `  member:` line) so a neighbour's `method:` never
            # bleeds into an otherwise-GET call.
            nxt = TOP_MEMBER.search(text, j + 1)
            window = text[j + 1 : nxt.start() if nxt else min(j + 400, n)]
            mm = METHOD_AHEAD.search(window)
            method = (mm.group(1) if mm else "GET").upper()
            found.append((method, norm_ui(lit)))
        i = j + 1
    seen: set[tuple[str, str]] = set()
    out: list[tuple[str, str]] = []
    for pair in found:
        if pair not in seen:
            seen.add(pair)
            out.append(pair)
    return out


def rust_routes() -> set[tuple[str, str]]:
    routes: set[tuple[str, str]] = set()
    for src in sorted(RUST_DIR.glob("*.rs")):
        text = src.read_text(encoding="utf-8")
        for m in re.finditer(r"\.route\(", text):
            # m.end() sits right after the `.route(` opening paren.
            open_paren = m.end() - 1
            pm = re.search(r"[\"'](/api/v[14][^\"']*)[\"']", text[m.end() :])
            if not pm:
                continue
            # Paren-match the WHOLE route call so every chained method
            # token (get(..).post(..), axum::routing::patch(..)…) is seen.
            depth, j = 0, open_paren
            for j in range(open_paren, len(text)):
                if text[j] == "(":
                    depth += 1
                elif text[j] == ")":
                    depth -= 1
                    if depth == 0:
                        break
            body = text[open_paren:j]
            for mm in RUST_METHODS.finditer(body):
                routes.add((mm.group(1).upper(), norm_rust(pm.group(1))))
    return routes


def matches(method: str, p: str, rust: set[tuple[str, str]]) -> bool:
    if (method, p) in rust:
        return True
    # Tolerance: a UI path ending in a dynamic final segment may map onto
    # literal sibling routes (…/grant + …/deny) or a base route whose UI
    # caller appends a query blob (…/video{P} vs …/video).
    if p.endswith("/{P}"):
        base = p[: -(len("{P}") + 1)]  # drop "{P}" AND the joining "/"
        for m2, p2 in rust:
            if m2 == method and p2.startswith(base + "/"):
                tail = p2[len(base) + 1 :]
                if tail and tail != "{P}" and "/" not in tail:
                    return True
    return False


def main() -> int:
    ui = ui_routes()
    rust = rust_routes()
    if not ui or not rust:
        print("FAIL: parsing produced no routes "
              f"(ui={len(ui)}, rust={len(rust)})")
        return 1
    missing = [(m, p) for (m, p) in ui if not matches(m, p, rust)]
    exact = sum(1 for (m, p) in ui if (m, p) in rust)
    print(f"route contract: {len(ui)} UI routes checked against "
          f"{len(rust)} Rust router entries ({exact} exact)")
    for m, p in ui:
        mark = "OK " if (m, p) in rust else ("q" if matches(m, p, rust) else "MISS")
        print(f"  [{mark}] {m:6} {p}")
    if missing:
        print(f"FAIL: {len(missing)} UI route(s) missing in the Rust router:")
        for m, p in missing:
            print(f"  {m} {p}")
        return 1
    print("PASS: every UI route exists in the Rust router with the same method.")
    return 0


if __name__ == "__main__":
    sys.exit(main())
