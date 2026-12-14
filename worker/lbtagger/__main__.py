"""CLI entry point for `python -m lbtagger worker|query|check-env`."""

from __future__ import annotations

import json
import sys

from .models import check_env
from .query import main as query_main
from .worker import run_worker


def main(argv: list[str] | None = None) -> int:
    args = sys.argv[1:] if argv is None else argv
    if not args:
        print("usage: python -m lbtagger <worker|query|check-env>", file=sys.stderr)
        return 2
    sub = args[0].lower()
    if sub == "worker":
        return run_worker()
    if sub == "query":
        return query_main(args[1:])
    if sub in ("check-env", "check_env"):
        print(json.dumps(check_env(), separators=(",", ":"), ensure_ascii=False))
        return 0
    print(f"unknown subcommand: {sub}", file=sys.stderr)
    return 2


if __name__ == "__main__":
    raise SystemExit(main())
