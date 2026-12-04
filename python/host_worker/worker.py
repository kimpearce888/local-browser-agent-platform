"""Worker entrypoint.

    python -m host_worker --self-check

The full `Agent` execution loop (M1-05) speaks `lbap.ipc.v1` over the
session Unix socket; today's entrypoint runs the deterministic pre-flight
so CI proves the pinned stack is importable and configured correctly
without a browser or an LLM server.
"""

from __future__ import annotations

import argparse
import json
import sys

from .version_check import CloudKeyPresentError, VersionMismatchError, run_self_check


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(prog="lbap-host-worker")
    parser.add_argument(
        "--self-check",
        action="store_true",
        help="verify telemetry kill-switch, cloud-key absence, and locked versions",
    )
    args = parser.parse_args(argv)
    if not args.self_check:
        # M1-05 replaces this with the lbap.ipc.v1 serve loop.
        print(json.dumps({"error": "no mode selected; pass --self-check"}))
        return 2
    try:
        report = run_self_check()
    except (VersionMismatchError, CloudKeyPresentError) as exc:
        print(json.dumps({"status": "error", "reason": str(exc)}))
        return 1
    print(json.dumps({"status": "ok", **report}))
    return 0


if __name__ == "__main__":
    sys.exit(main())
