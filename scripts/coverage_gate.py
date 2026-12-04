#!/usr/bin/env python3
"""Check line coverage for the pure core and for core + server.

The core crate owns protocol parsing and export, so it keeps a high floor.
The server layer includes process supervision and network error paths that are
exercised by the isolated E2E script; it only has a lower, regression-catching
floor here.

Both crates must be present in the lcov. A report that silently lost the server
records would otherwise pass on the core score alone.
"""

from __future__ import annotations

import sys

CORE_MIN = 90.0
TOTAL_MIN = 70.0


def _classify(path: str) -> str | None:
    normalized = path.replace("\\", "/")
    if "/core/src/" in normalized:
        return "core"
    if "/server/src/" in normalized:
        return "server"
    return None


def summarize(path: str) -> tuple[float, float, float]:
    core_hit = core_lines = 0
    server_hit = server_lines = 0
    current = ""
    file_hit = file_lines = 0

    with open(path, encoding="utf-8") as report:
        for raw in report:
            line = raw.strip()
            if line.startswith("SF:"):
                current = line[3:]
                file_hit = file_lines = 0
            elif line.startswith("LF:"):
                file_lines = int(line[3:])
            elif line.startswith("LH:"):
                file_hit = int(line[3:])
            elif line == "end_of_record":
                kind = _classify(current)
                if kind == "core":
                    core_hit += file_hit
                    core_lines += file_lines
                elif kind == "server":
                    server_hit += file_hit
                    server_lines += file_lines
                current = ""

    if not core_lines:
        raise SystemExit(f"coverage file has no core line records: {path}")
    if not server_lines:
        raise SystemExit(f"coverage file has no server line records: {path}")

    core = 100.0 * core_hit / core_lines
    server = 100.0 * server_hit / server_lines
    total = 100.0 * (core_hit + server_hit) / (core_lines + server_lines)
    print(
        f"core   {core:6.2f}%  ({core_hit}/{core_lines})  "
        f"floor {CORE_MIN:.0f}%"
    )
    print(f"server {server:6.2f}%  ({server_hit}/{server_lines})")
    total_hit = core_hit + server_hit
    total_lines = core_lines + server_lines
    print(
        f"total  {total:6.2f}%  ({total_hit}/{total_lines})  "
        f"floor {TOTAL_MIN:.0f}%"
    )
    return core, server, total


def check(core: float, total: float) -> list[str]:
    failed = []
    if core < CORE_MIN:
        failed.append(f"core {core:.2f}% < {CORE_MIN:.0f}%")
    if total < TOTAL_MIN:
        failed.append(f"total {total:.2f}% < {TOTAL_MIN:.0f}%")
    return failed


def main() -> int:
    path = sys.argv[1] if len(sys.argv) > 1 else "lcov.info"
    core, _server, total = summarize(path)
    failed = check(core, total)
    if failed:
        print("coverage gate failed: " + ", ".join(failed), file=sys.stderr)
        return 1
    print("coverage gate passed")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
