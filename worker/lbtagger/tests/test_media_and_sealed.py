"""Unit tests for media decoding, MountSource vs MemorySource parity, and sealed `.lbt`."""

from __future__ import annotations

import io
import json
import struct
import subprocess
import tempfile
import unittest
from pathlib import Path

import numpy as np
from PIL import Image, ImageDraw

from lbtagger.config import PREVIEWS_REL, THUMBS_REL
from lbtagger.db import IndexDB
from lbtagger.fingerprint import compute_fingerprint
from lbtagger.media import (
    decode_image,
    decode_video_frames,
    find_ffmpeg,
    generate_hover_preview,
    hash_bytes,
    hash_file,
    prepare_wd_image,
    write_thumbnail,
)
from lbtagger.models import ModelHub
from lbtagger.pipeline import (
    prepare_media_from_bytes,
    prepare_media_from_mount,
    score_prepared_batch,
    tag_bytes_to_sealed,
)
from lbtagger.sealed import LBT_MAGIC, seal_lbt, verify_and_import_lbt


def make_synthetic_image(w: int = 320, h: int = 240, color=(40, 120, 220)) -> Image.Image:
    im = Image.new("RGB", (w, h), color)
    draw = ImageDraw.Draw(im)
    draw.rectangle([w // 4, h // 4, 3 * w // 4, 3 * h // 4], fill=(230, 190, 60))
    draw.ellipse([w // 3, h // 3, 2 * w // 3, 2 * h // 3], fill=(40, 170, 90))
    return im


def make_synthetic_mp4(path: Path, seconds: int = 3) -> bool:
    ffmpeg = find_ffmpeg()
    if not ffmpeg:
        return False
    cmd = [
        ffmpeg,
        "-hide_banner",
        "-loglevel",
        "error",
        "-y",
        "-f",
        "lavfi",
        "-i",
        f"testsrc=duration={seconds}:size=320x240:rate=10",
        "-c:v",
        "libx264",
        "-pix_fmt",
        "yuv420p",
        "-movflags",
        "+faststart",
        str(path),
    ]
    proc = subprocess.run(cmd, capture_output=True)
    return proc.returncode == 0 and path.exists()


class TestMediaAndSealed(unittest.TestCase):
    def test_single_read_hashing_and_exif_and_wd_prep(self) -> None:
        im = make_synthetic_image(200, 100)
        buf = io.BytesIO()
        exif = Image.Exif()
        exif[274] = 6  # Rotate 90 CW (200x100 -> 100x200 after EXIF transpose)
        im.save(buf, format="JPEG", exif=exif.tobytes())
        raw = buf.getvalue()

        with tempfile.TemporaryDirectory() as td:
            p = Path(td) / "exif.jpg"
            p.write_bytes(raw)
            h_file = hash_file(p)
            h_bytes = hash_bytes(raw)
            self.assertEqual(h_file[:3], h_bytes)
            self.assertEqual(h_file[3], len(raw))

            dec_f, meta_f = decode_image(p)
            dec_b, meta_b = decode_image(raw, path_hint="exif.jpg")
            self.assertEqual(dec_f.size, (100, 200))
            self.assertEqual(dec_b.size, (100, 200))
            self.assertFalse(meta_f["lossless"])
            self.assertEqual(meta_f["width"], meta_b["width"])

            wd = prepare_wd_image(dec_f, 448)
            self.assertEqual(wd.size, (448, 448))
            # White padding on left/right edges
            self.assertEqual(wd.getpixel((0, 0)), (255, 255, 255))

            thumb = write_thumbnail(Path(td), h_bytes[0], dec_f)
            self.assertTrue(thumb.is_file())
            self.assertIn(THUMBS_REL, thumb.as_posix())

    def test_mount_vs_memory_parity_image(self) -> None:
        im = make_synthetic_image(300, 220)
        buf = io.BytesIO()
        im.save(buf, format="PNG")
        raw = buf.getvalue()

        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            (root / "sample.png").write_bytes(raw)
            hub_mount = ModelHub(mount_root=root, force_mock=True)
            hub_mem = ModelHub(mount_root=None, force_mock=True)

            pm_mount = prepare_media_from_mount(root, "sample.png")
            pm_mem = prepare_media_from_bytes("sample.png", raw)

            res_mount = score_prepared_batch([pm_mount], hub_mount)[0]
            res_mem = score_prepared_batch([pm_mem], hub_mem)[0]
            self.assertEqual(res_mount, res_mem)

    def test_video_piped_decoding_and_hover_preview(self) -> None:
        if not find_ffmpeg():
            self.skipTest("ffmpeg not installed")
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            vid = root / "clip.mp4"
            self.assertTrue(make_synthetic_mp4(vid, seconds=3))
            raw = vid.read_bytes()

            f_path = decode_video_frames(vid, fps=1.0, max_frames=16)
            f_pipe = decode_video_frames(raw, fps=1.0, max_frames=16)
            self.assertGreaterEqual(len(f_path), 2)
            self.assertEqual(len(f_path), len(f_pipe))
            self.assertEqual(f_path[0][1].size, f_pipe[0][1].size)

            # Parity between mount and memory for video
            hub = ModelHub(mount_root=None, force_mock=True)
            pm_m = prepare_media_from_mount(root, "clip.mp4")
            pm_b = prepare_media_from_bytes("clip.mp4", raw)
            p_m = score_prepared_batch([pm_m], hub)[0]
            p_b = score_prepared_batch([pm_b], hub)[0]
            self.assertEqual(p_m["tags"], p_b["tags"])
            self.assertEqual(p_m["media"], p_b["media"])
            self.assertEqual(p_m["rating"], p_b["rating"])
            self.assertEqual(p_m["vhash"], p_b["vhash"])

            prev = generate_hover_preview(vid, root, p_m["sha256"])
            self.assertIsNotNone(prev)
            assert prev is not None
            self.assertTrue(prev.is_file())
            self.assertIn(PREVIEWS_REL, prev.as_posix())

    def test_sealed_lbt_import_and_all_6_rejections(self) -> None:
        im = make_synthetic_image(256, 256)
        buf = io.BytesIO()
        im.save(buf, format="PNG")
        raw = buf.getvalue()
        sha = hash_bytes(raw)[0]
        key = b"\x42" * 32
        hub = ModelHub(mount_root=None, force_mock=True)
        fp = compute_fingerprint(is_mock=True)
        given = {"site": "danbooru", "post": "99", "rating": "g", "tags": {"general": ["sky"]}}

        lbt, payload = tag_bytes_to_sealed("art.png", raw, key, hub, given=given)
        self.assertTrue(lbt.startswith(LBT_MAGIC))

        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            (root / "art.png").write_bytes(raw)
            known = {sha: "art.png"}

            # 1. bad_magic
            ok, reason = verify_and_import_lbt(root, b"XXXX" + lbt[4:], key, known, is_mock=True)
            self.assertFalse(ok)
            self.assertEqual(reason, "bad_magic")

            # 2. bad_mac
            tampered = lbt[:-1] + bytes([lbt[-1] ^ 0xFF])
            ok, reason = verify_and_import_lbt(root, tampered, key, known, is_mock=True)
            self.assertFalse(ok)
            self.assertEqual(reason, "bad_mac")

            # 3. bad_version
            bad_v_hdr = json.dumps(
                {"v": 99, "sha": sha, "size": len(raw), "fp": fp, "outcome": "item", "item": payload}
            ).encode("utf-8")
            import hashlib, hmac

            body = LBT_MAGIC + struct.pack("<I", len(bad_v_hdr)) + bad_v_hdr
            bad_v_lbt = body + hmac.new(key, body, hashlib.sha256).digest()
            ok, reason = verify_and_import_lbt(root, bad_v_lbt, key, known, is_mock=True)
            self.assertFalse(ok)
            self.assertEqual(reason, "bad_version")

            # 4. bad_fingerprint
            bad_fp_lbt = seal_lbt(
                sha=sha, size=len(raw), fp="0" * 64, item=payload, key_bytes=key
            )
            ok, reason = verify_and_import_lbt(root, bad_fp_lbt, key, known, is_mock=True)
            self.assertFalse(ok)
            self.assertEqual(reason, "bad_fingerprint")

            # 5. unknown_sha
            ok, reason = verify_and_import_lbt(root, lbt, key, {}, is_mock=True)
            self.assertFalse(ok)
            self.assertEqual(reason, "unknown_sha")

            # Happy import
            ok, item_id = verify_and_import_lbt(root, lbt, key, known, is_mock=True)
            self.assertTrue(ok)
            self.assertIsInstance(item_id, int)
            self.assertTrue((root / THUMBS_REL / f"{sha}.jpg").is_file())

            # 6. already_tagged
            ok, reason = verify_and_import_lbt(root, lbt, key, known, is_mock=True)
            self.assertFalse(ok)
            self.assertEqual(reason, "already_tagged")


if __name__ == "__main__":
    unittest.main()
