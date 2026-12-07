#!/usr/bin/env python3
"""Boot a REAL embedded PostgreSQL 16 (pgserver wheel) for the
storage-pg parity tests, print the connection URL, and keep serving
until killed. Sets nothing secret; the URL goes to stdout and
LBAP_TEST_PG_URL is the contract the Rust tests read (ADR-041).

Usage:
  python3 scripts/dev_pg.py &            # background server
  export LBAP_TEST_PG_URL=$(cat /tmp/lbap-dev-pg.url)
"""
import sys
import time

try:
    import pgserver  # pip install pgserver (bundles PostgreSQL 16 binaries)
except ImportError:
    print("pgserver not installed: pip install pgserver", file=sys.stderr)
    sys.exit(1)


def main() -> None:
    import tempfile

    datadir = tempfile.mkdtemp(prefix="lbap-dev-pg-")
    # pgserver.get_server(datadir) starts and returns a handle exposing
    # .get_uri() and .cleanup(); the process-lifetime server is what we
    # want for the dev loop.
    server = pgserver.get_server(datadir)
    uri = server.get_uri()
    # pgserver's default db is 'postgres'; the tests only need runs/run_events.
    with open("/tmp/lbap-dev-pg.url", "w") as fh:
        fh.write(uri)
    print(uri, flush=True)
    print("LBAP dev PostgreSQL up; URL at /tmp/lbap-dev-pg.url", flush=True)
    try:
        while True:
            time.sleep(3600)
    except KeyboardInterrupt:
        server.cleanup()


if __name__ == "__main__":
    main()
