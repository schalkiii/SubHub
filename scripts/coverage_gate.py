#!/usr/bin/env python3
"""Check line coverage for the pure core and for core + server.

The core crate owns protocol parsing and export, so it keeps a high floor.
The server layer includes process supervision and network error paths that are
exercised by the isolated E2E script; it only has a lower, regression-catching
floor here.
"""

from __future__ import annotations

import sys

CORE_MIN = 90.0
TOTAL_MIN = 70.0


def summarize(path: str) -> tuple[float, float]:
    total_hit = total_lines = 0
    core_hit = core_lines = 0
    current = ""
    file_hit = file_lines = 0

    for raw in open(path, encoding="utf-8"):
        line = raw.strip()
        if line.startswith("SF:"):
            current = line[3:]
            file_hit = file_lines = 0
        elif line.startswith("LF:"):
            file_lines = int(line[3:])
            total_lines += file_lines
        elif line.startswith("LH:"):
            file_hit = int(line[3:])
            total_hit += file_hit
        elif line == "end_of_record":
            if "/core/src/" in current:
                core_hit += file_hit
                core_lines += file_lines
            current = ""

    # An lcov without core records would otherwise divide by zero or pass
    # silently with a meaningless score.
    if not core_lines or not total_lines:
        raise SystemExit(
            f"coverage file has no core/server line records: {path}"
        )

    core = 100.0 * core_hit / core_lines
    total = 100.0 * total_hit / total_lines
    print(
        f"core   {core:6.2f}%  ({core_hit}/{core_lines})  "
        f"floor {CORE_MIN:.0f}%"
    )
    print(
        f"total  {total:6.2f}%  ({total_hit}/{total_lines})  "
        f"floor {TOTAL_MIN:.0f}%"
    )
    return core, total


def main() -> int:
    path = sys.argv[1] if len(sys.argv) > 1 else "lcov.info"
    core, total = summarize(path)
    failed = []
    if core < CORE_MIN:
        failed.append(f"core {core:.2f}% < {CORE_MIN:.0f}%")
    if total < TOTAL_MIN:
        failed.append(f"total {total:.2f}% < {TOTAL_MIN:.0f}%")
    if failed:
        print("coverage gate failed: " + ", ".join(failed), file=sys.stderr)
        return 1
    print("coverage gate passed")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
