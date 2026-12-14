"""Unit tests for lbtagger.query parity with crates/store/src/query.rs."""

from __future__ import annotations

import json
import os
import subprocess
import sys
import unittest
from pathlib import Path

from lbtagger.query import parse_query

WORKER_DIR = Path(__file__).resolve().parents[2]


class TestQueryParser(unittest.TestCase):
    def test_empty_and_whitespace(self) -> None:
        res = parse_query("   \t  ")
        self.assertEqual(
            res,
            {
                "ok": True,
                "include_tags": [],
                "exclude_tags": [],
                "rating": None,
                "media": None,
                "kind": None,
                "include_folders": [],
                "exclude_folders": [],
                "order": "date",
            },
        )

    def test_tags_negation_and_dedup(self) -> None:
        res = parse_query("Sky Blue_Sky sky -Night -night a/b(c)+1!~?")
        self.assertTrue(res["ok"])
        self.assertEqual(res["include_tags"], ["sky", "blue_sky", "a/b(c)+1!~?"])
        self.assertEqual(res["exclude_tags"], ["night"])

    def test_keys_and_aliases(self) -> None:
        for alias, expected in [
            ("g", "general"),
            ("safe", "general"),
            ("GENERAL", "general"),
            ("s", "sensitive"),
            ("sensitive", "sensitive"),
            ("q", "questionable"),
            ("questionable", "questionable"),
            ("e", "explicit"),
            ("explicit", "explicit"),
        ]:
            r = parse_query(f"rating:{alias}")
            self.assertTrue(r["ok"], alias)
            self.assertEqual(r["rating"], expected)

        res = parse_query(
            "media:Photo type:VIDEO folder:Favourites -folder:Archive order:score order:likes"
        )
        self.assertTrue(res["ok"])
        self.assertEqual(res["media"], "photo")
        self.assertEqual(res["kind"], "video")
        self.assertEqual(res["include_folders"], ["favourites"])
        self.assertEqual(res["exclude_folders"], ["archive"])
        self.assertEqual(res["order"], "likes")

    def test_errors(self) -> None:
        cases = [
            ("-", "empty negation token"),
            ("-rating:g", "negated key:value is not allowed: -rating:g"),
            ("-media:2d", "negated key:value is not allowed: -media:2d"),
            ("-type:image", "negated key:value is not allowed: -type:image"),
            ("-order:likes", "negated key:value is not allowed: -order:likes"),
            ("unknown:val", "unknown search key: unknown"),
            ("rating:", "invalid value for rating: "),
            ("rating:bad", "invalid value for rating: bad"),
            ("media:gif", "invalid value for media: gif"),
            ("type:audio", "invalid value for type: audio"),
            ("order:random", "invalid value for order: random"),
            ("folder:" + "a" * 65, "invalid value for folder: " + "a" * 65),
            ("bad@tag", "invalid tag token: bad@tag"),
            ("--double", "invalid tag token: --double"),
            ("a" * 101, "invalid tag token: " + "a" * 101),
        ]
        for q, expected_err in cases:
            res = parse_query(q)
            self.assertFalse(res["ok"], f"expected failure for {q!r}")
            self.assertEqual(res["error"], expected_err, f"for {q!r}")

    def test_cli_single_line_json(self) -> None:
        env = dict(os.environ)
        env["PYTHONPATH"] = str(WORKER_DIR)
        proc = subprocess.run(
            [sys.executable, "-m", "lbtagger.query", "sky", "rating:safe", "-folder:old"],
            capture_output=True,
            text=True,
            env=env,
            check=True,
        )
        lines = proc.stdout.strip().splitlines()
        self.assertEqual(len(lines), 1)
        data = json.loads(lines[0])
        self.assertTrue(data["ok"])
        self.assertEqual(data["include_tags"], ["sky"])
        self.assertEqual(data["rating"], "general")
        self.assertEqual(data["exclude_folders"], ["old"])


if __name__ == "__main__":
    unittest.main()
