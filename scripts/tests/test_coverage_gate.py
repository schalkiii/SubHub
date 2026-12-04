"""Unit tests for scripts/coverage_gate.py."""

from __future__ import annotations

import contextlib
import io
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from coverage_gate import check, summarize  # noqa: E402


def record(path: str, hit: int, lines: int) -> str:
    return f"SF:{path}\nLH:{hit}\nLF:{lines}\nend_of_record\n"


class CoverageGateTests(unittest.TestCase):
    def run_summarize(self, body: str) -> tuple[float, float, float]:
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "lcov.info"
            path.write_text(body, encoding="utf-8")
            with contextlib.redirect_stdout(io.StringIO()):
                return summarize(str(path))

    def test_core_without_server_is_rejected(self) -> None:
        body = record("/work/SubHub/core/src/model.rs", 90, 100)
        with self.assertRaises(SystemExit) as raised:
            self.run_summarize(body)
        self.assertIn("server", str(raised.exception))

    def test_server_without_core_is_rejected(self) -> None:
        body = record("/work/SubHub/server/src/lib.rs", 50, 100)
        with self.assertRaises(SystemExit) as raised:
            self.run_summarize(body)
        self.assertIn("core", str(raised.exception))

    def test_total_ignores_unrelated_files(self) -> None:
        body = (
            record("/work/SubHub/core/src/model.rs", 100, 100)
            + record("/work/SubHub/server/src/lib.rs", 50, 100)
            + record("/work/SubHub/app/src/main.rs", 0, 1000)
        )
        core, server, total = self.run_summarize(body)
        self.assertEqual(core, 100.0)
        self.assertEqual(server, 50.0)
        self.assertEqual(total, 75.0)

    def test_floor_check_reports_each_failure(self) -> None:
        self.assertEqual(check(92.0, 74.0), [])
        failures = check(89.0, 69.0)
        self.assertEqual(len(failures), 2)
        self.assertIn("core", failures[0])
        self.assertIn("total", failures[1])


if __name__ == "__main__":
    unittest.main()
