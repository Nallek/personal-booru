"""End-to-end tests for JSON-lines worker protocol, stop-file, add_mem, and stdout privacy."""

from __future__ import annotations

import base64
import io
import json
import os
import re
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

from PIL import Image, ImageDraw

from lbtagger.db import IndexDB
from lbtagger.media import hash_bytes
from lbtagger.sealed import verify_and_import_lbt

WORKER_DIR = Path(__file__).resolve().parents[2]
_HEX_HASH_RE = re.compile(r"\b[0-9a-f]{32,128}\b", re.IGNORECASE)
_FORBIDDEN_TAG_WORDS = (
    "scenery",
    "outdoors",
    "indoors",
    "blue_theme",
    "warm_colors",
    "green_theme",
    "minimalist",
    "high_contrast",
    "mascot_alpha",
)


def _make_png_bytes(color: tuple[int, int, int], shape: str = "rect") -> bytes:
    im = Image.new("RGB", (240, 180), color)
    draw = ImageDraw.Draw(im)
    if shape == "rect":
        draw.rectangle([20, 20, 140, 120], fill=(240, 240, 240))
    else:
        draw.polygon([(20, 160), (220, 150), (160, 15)], fill=(20, 20, 20))
        draw.ellipse([10, 10, 90, 90], fill=(250, 220, 40))
    buf = io.BytesIO()
    im.save(buf, format="PNG")
    return buf.getvalue()


class TestWorkerProtocol(unittest.TestCase):
    def _run_worker(self, commands: list[dict]) -> list[dict]:
        env = dict(os.environ)
        env["PYTHONPATH"] = str(WORKER_DIR)
        env["LB_MOCK_MODELS"] = "1"
        stdin_text = "".join(json.dumps(c) + "\n" for c in commands)
        proc = subprocess.run(
            [sys.executable, "-m", "lbtagger", "worker"],
            input=stdin_text,
            capture_output=True,
            text=True,
            env=env,
            timeout=60,
        )
        self.assertEqual(proc.returncode, 0, proc.stderr)
        events = [json.loads(line) for line in proc.stdout.splitlines() if line.strip()]
        return events

    def test_tag_incremental_start_over_and_stdout_privacy(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            raw1 = _make_png_bytes((30, 100, 230), shape="rect")
            raw2 = _make_png_bytes((220, 70, 40), shape="poly")
            (root / "img1.png").write_bytes(raw1)
            (root / "img2.png").write_bytes(raw2)
            hashes = set(hash_bytes(raw1)) | set(hash_bytes(raw2))

            events = self._run_worker(
                [
                    {"cmd": "tag", "folder": str(root), "batch_size": 2, "pause_s": 0.0},
                    {"cmd": "tag", "folder": str(root), "batch_size": 2, "pause_s": 0.0},
                    {"cmd": "start_over", "folder": str(root), "then_tag": True, "batch_size": 2, "pause_s": 0.0},
                ]
            )

            ev_names = [e["event"] for e in events]
            self.assertEqual(ev_names[0], "hello")
            self.assertIn("stage", ev_names)
            self.assertIn("total", ev_names)
            self.assertIn("item", ev_names)
            self.assertIn("cleared", ev_names)

            finished = [e for e in events if e["event"] == "finished"]
            self.assertEqual(len(finished), 3)
            self.assertEqual(finished[0]["summary"]["tagged"], 2)
            self.assertEqual(finished[1]["summary"]["tagged"], 0)
            self.assertEqual(finished[1]["summary"]["skipped"], 2)
            self.assertEqual(finished[2]["summary"]["tagged"], 2)

            # Strict privacy audit: NO tag names, scores, hashes, or pixels on stdout!
            for ev in events:
                raw_line = json.dumps(ev)
                self.assertNotIn("score", ev)
                self.assertNotIn("tags", ev)
                self.assertNotIn("sha256", ev)
                self.assertNotIn("md5", ev)
                self.assertNotIn("pixels", ev)
                for h in hashes:
                    self.assertNotIn(h, raw_line)
                self.assertIsNone(_HEX_HASH_RE.search(raw_line), f"hex hash leaked in {raw_line}")
                for word in _FORBIDDEN_TAG_WORDS:
                    self.assertNotIn(word, raw_line, f"tag word leaked in {raw_line}")

    def test_stop_file_stops_cleanly(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            stop_file = root / "stop.flag"
            stop_file.write_text("stop", encoding="utf-8")
            (root / "img1.png").write_bytes(_make_png_bytes((50, 150, 50)))

            events = self._run_worker(
                [
                    {
                        "cmd": "tag",
                        "folder": str(root),
                        "batch_size": 2,
                        "stop_file": str(stop_file),
                    }
                ]
            )
            finished = [e for e in events if e["event"] == "finished"]
            self.assertEqual(len(finished), 1)
            self.assertEqual(finished[0]["outcome"], "stopped")
            self.assertEqual(finished[0]["summary"]["tagged"], 0)

    def test_add_mem_returns_valid_sealed_lbt(self) -> None:
        raw = _make_png_bytes((120, 40, 200))
        sha = hash_bytes(raw)[0]
        key_hex = "ab" * 32
        events = self._run_worker(
            [
                {
                    "cmd": "add_mem",
                    "rel": "ram_item.png",
                    "data": base64.b64encode(raw).decode("ascii"),
                    "given": {"page": "https://example.test/p", "file": "https://example.test/f.png"},
                    "tag_key_hex": key_hex,
                }
            ]
        )
        sealed_evs = [e for e in events if e["event"] == "sealed"]
        self.assertEqual(len(sealed_evs), 1)
        self.assertTrue(sealed_evs[0]["ok"])
        lbt_bytes = base64.b64decode(sealed_evs[0]["lbt_b64"])

        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            (root / "ram_item.png").write_bytes(raw)
            ok, item_id = verify_and_import_lbt(
                root, lbt_bytes, bytes.fromhex(key_hex), {sha: "ram_item.png"}, is_mock=True
            )
            self.assertTrue(ok)
            with IndexDB.open_mount(root) as db:
                row = db.get_item_by_id(int(item_id))
                self.assertIsNotNone(row)
                self.assertEqual(row["path"], "ram_item.png")


if __name__ == "__main__":
    unittest.main()
