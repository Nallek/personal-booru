"""Unit tests for near-duplicates, upscale ranking, crops, trimmed videos, and chapters."""

from __future__ import annotations

import subprocess
import tempfile
import unittest
from pathlib import Path

import numpy as np
from PIL import Image, ImageDraw

from lbtagger.chapters import (
    SAMPLE_DT,
    analyze_video_chapters,
    compute_change_curve,
    detect_curve_cuts,
    merge_cuts,
    name_chapter,
    run_chapters_pass,
)
from lbtagger.db import IndexDB
from lbtagger.dupes import (
    ImageRankInfo,
    best_orientation_match,
    choose_better_image,
    compare_vhash_pair,
    compute_all_8_phashes,
    compute_phash64,
    confirm_crop_pair,
    detect_naive_upscale,
    detect_trimmed_video,
    hamming64,
    run_dupes_pass,
)
from lbtagger.media import find_ffmpeg
from lbtagger.models import ModelHub
from lbtagger.pipeline import run_mount_tag_job


def make_detailed_scene(w: int = 320, h: int = 240, seed: int = 7) -> Image.Image:
    rng = np.random.default_rng(seed)
    # Build rich multi-frequency SFW geometric landscape (asymmetric so flips/rotations differ)
    y = np.linspace(0.0, 1.0, h, dtype=np.float32)[:, None]
    x = np.linspace(0.0, 1.0, w, dtype=np.float32)[None, :]
    r = np.clip(40 + 180 * x + 30 * np.sin(18 * y) + rng.normal(0, 8, (h, w)), 0, 255)
    g = np.clip(60 + 160 * y + 25 * np.cos(14 * x) + rng.normal(0, 8, (h, w)), 0, 255)
    b = np.clip(200 - 120 * y + 25 * np.sin(20 * (x + y)) + rng.normal(0, 8, (h, w)), 0, 255)
    arr = np.stack([r, g, b], axis=2).astype(np.uint8)
    im = Image.fromarray(arr, mode="RGB")
    draw = ImageDraw.Draw(im)
    draw.rectangle([20, 25, w // 3, h // 2], fill=(240, 210, 40), outline=(20, 20, 20), width=3)
    draw.polygon([(w // 2, 30), (w - 30, h - 40), (w // 2 + 20, h - 20)], fill=(30, 80, 200))
    for k in range(0, w, 16):
        draw.line([(k, h - 50), (k + 8, h - 10)], fill=(250, 250, 250), width=2)
    return im


def make_multiscene_video(path: Path) -> bool:
    """Create a 12-second SFW video with 3 distinct 4-second scenes (hard cuts at 4s and 8s)."""
    ffmpeg = find_ffmpeg()
    if not ffmpeg:
        return False
    flt = (
        "color=c=0x1e60d0:s=160x120:r=10:d=4[v0];"
        "color=c=0xd83020:s=160x120:r=10:d=4,drawbox=x=20:y=20:w=80:h=60:color=yellow@1:t=fill[v1];"
        "color=c=0x188838:s=160x120:r=10:d=4,drawbox=x=60:y=40:w=70:h=50:color=white@1:t=fill[v2];"
        "[v0][v1][v2]concat=n=3:v=1:a=0[out]"
    )
    cmd = [
        ffmpeg,
        "-hide_banner",
        "-loglevel",
        "error",
        "-y",
        "-filter_complex",
        flt,
        "-map",
        "[out]",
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


class TestDupesAndChapters(unittest.TestCase):
    def test_8_orientation_phash(self) -> None:
        im = make_detailed_scene(320, 240)
        h_orig = compute_phash64(im)

        rot90 = im.transpose(Image.Transpose.ROTATE_90)
        orient, dist, _ = best_orientation_match(compute_all_8_phashes(rot90), h_orig)
        self.assertLessEqual(dist, 4)
        self.assertEqual(orient, "rot270")  # rotating rot90 by 270 restores orig

        flipped = im.transpose(Image.Transpose.FLIP_LEFT_RIGHT)
        orient_f, dist_f, _ = best_orientation_match(compute_all_8_phashes(flipped), h_orig)
        self.assertLessEqual(dist_f, 4)
        self.assertEqual(orient_f, "flip_h")

    def test_upscale_aware_ranking(self) -> None:
        genuine_small = make_detailed_scene(240, 180)
        naive_upscale = genuine_small.resize((480, 360), Image.Resampling.BILINEAR)
        self.assertTrue(detect_naive_upscale(naive_upscale, genuine_small))

        keep, drop = choose_better_image(
            ImageRankInfo(1, 240, 180, True, 40000, genuine_small),
            ImageRankInfo(2, 480, 360, True, 120000, naive_upscale),
        )
        self.assertEqual((keep, drop), (1, 2))

        # Genuine higher-res with real fine detail beats downscaled small copy
        genuine_hi = make_detailed_scene(480, 360, seed=9)
        downscaled = genuine_hi.resize((240, 180), Image.Resampling.LANCZOS)
        self.assertFalse(detect_naive_upscale(genuine_hi, downscaled))
        keep2, drop2 = choose_better_image(
            ImageRankInfo(1, 240, 180, True, 40000, downscaled),
            ImageRankInfo(2, 480, 360, True, 120000, genuine_hi),
        )
        self.assertEqual((keep2, drop2), (2, 1))

        # Lossless > lossy at same resolution
        keep3, _ = choose_better_image(
            ImageRankInfo(1, 320, 240, False, 50000),
            ImageRankInfo(2, 320, 240, True, 40000),
        )
        self.assertEqual(keep3, 2)

        # Tie -> keep existing (smaller item_id)
        keep4, _ = choose_better_image(
            ImageRankInfo(1, 320, 240, True, 50000),
            ImageRankInfo(2, 320, 240, True, 50000),
        )
        self.assertEqual(keep4, 1)

    def test_auto_dedup_mirror_and_not_dup_memory(self) -> None:
        im = make_detailed_scene(320, 240)
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            im.save(root / "orig.png", format="PNG")
            im.save(root / "copy.jpg", format="JPEG", quality=75)
            im.transpose(Image.Transpose.FLIP_LEFT_RIGHT).save(root / "mirrored.png", format="PNG")

            hub = ModelHub(mount_root=root, force_mock=True)
            res = run_mount_tag_job(root, hub, batch_size=2, pause_s=0.0, run_dupes=True)
            self.assertEqual(res["aside"], 1)
            self.assertGreaterEqual(res["similar"], 1)

            with IndexDB.open_mount(root) as db:
                # Lossless orig.png kept; lossy copy.jpg set aside
                paths = {r["path"] for r in db.all_items()}
                self.assertIn("orig.png", paths)
                self.assertNotIn("copy.jpg", paths)
                self.assertIn("mirrored.png", paths)

                sim = db.conn.execute("SELECT id, kind, status FROM similar").fetchall()
                self.assertTrue(any(r["kind"] == "mirror" and r["status"] == "open" for r in sim))
                # Mark as not_dup and verify re-running dupes remembers decision
                db.conn.execute("UPDATE similar SET status = 'not_dup'")
                db.commit()
                res2 = run_dupes_pass(db, root)
                self.assertEqual(res2["similar"], 0)

    def test_video_dupe_and_trim_and_crop(self) -> None:
        h_seq = [(i, float(i * 2 + 1), (0xA5A5A5A5A5A5A5A5 ^ (i * 0x01010101))) for i in range(6)]
        is_dup, avg = compare_vhash_pair(h_seq, 12.0, h_seq, 12.4)
        self.assertTrue(is_dup)
        self.assertEqual(avg, 0.0)

        long_dense = [(i, float(i), (0x123456789ABCDEF0 ^ (i * 0x1010101010101))) for i in range(10)]
        short_dense = [(i, float(i), long_dense[i + 3][2]) for i in range(4)]
        matched, avg_d, offset_s = detect_trimmed_video(short_dense, 4.0, long_dense, 10.0)
        self.assertTrue(matched)
        self.assertAlmostEqual(offset_s, 3.0)

        # Crop confirmation
        full_im = make_detailed_scene(400, 300)
        crop_im = full_im.crop((60, 40, 280, 220))
        crop_info = confirm_crop_pair(crop_im, full_im)
        self.assertIsNotNone(crop_info)

    def test_chapter_curve_and_hard_cuts_and_guards(self) -> None:
        # Synthetic curve test: clear transition at t=8s in a 16s timeline
        n = int(round(16.0 / SAMPLE_DT))
        embs = []
        tags = []
        v1 = np.zeros(16, dtype=np.float32)
        v1[0] = 1.0
        v2 = np.zeros(16, dtype=np.float32)
        v2[1] = 1.0
        for i in range(n):
            if i * SAMPLE_DT < 8.0:
                embs.append(v1)
                tags.append({"sky": 0.9, "outdoors": 0.8})
            else:
                embs.append(v2)
                tags.append({"indoors": 0.9, "night": 0.8})
        curve = compute_change_curve(embs, tags, dt=SAMPLE_DT)
        cuts = detect_curve_cuts(curve, duration=16.0, dt=SAMPLE_DT)
        self.assertEqual(len(cuts), 1)
        self.assertAlmostEqual(cuts[0], 8.0, delta=0.5)

        # Hard cut overrides curve cut within 1.5s
        merged = merge_cuts([8.2], [8.0, 14.0])
        self.assertEqual(merged, [8.2, 14.0])

        # Naming fallback without Florence image
        hub = ModelHub(mount_root=None, force_mock=True)
        lbl = name_chapter(hub, None, {"portrait": 0.8, "city": 0.7, "night": 0.9}, 2)
        self.assertIn("at night", lbl)
        self.assertLessEqual(len(lbl), 48)
        self.assertEqual(name_chapter(hub, None, {}, 3), "Scene 3")

        if not find_ffmpeg():
            return

        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            vid = root / "scenes.mp4"
            self.assertTrue(make_multiscene_video(vid))
            run_mount_tag_job(root, hub, batch_size=2, pause_s=0.0, run_dupes=False)

            with IndexDB.open_mount(root) as db:
                item = db.get_item_by_path("scenes.mp4")
                assert item is not None
                vid_id = int(item["id"])
                # Place a user bookmark at 4.1s (should guard auto-bookmark around 4.0s)
                db.conn.execute(
                    "INSERT INTO bookmarks (item_id, t, label, created_at, auto) VALUES (?, 4.1, 'User Cut', 1, 0)",
                    (vid_id,),
                )
                db.commit()

                res = run_chapters_pass(db, root, hub, item_id=vid_id)
                self.assertEqual(res["videos"], 1)
                # Curve stored as float16 LE
                c_row = db.conn.execute(
                    "SELECT sample_dt, data FROM curves WHERE item_id = ?", (vid_id,)
                ).fetchone()
                self.assertIsNotNone(c_row)
                arr = np.frombuffer(c_row["data"], dtype="<f2")
                self.assertGreater(len(arr), 10)

                # Hard cut around 8s becomes auto bookmark; ~4s guarded by user bookmark at 4.1s
                auto_bms = db.conn.execute(
                    "SELECT t, label FROM bookmarks WHERE item_id = ? AND auto = 1 ORDER BY t",
                    (vid_id,),
                ).fetchall()
                self.assertGreaterEqual(len(auto_bms), 1)
                for bm in auto_bms:
                    self.assertGreater(abs(float(bm["t"]) - 4.1), 1.0)
                    self.assertLessEqual(len(bm["label"]), 80)


if __name__ == "__main__":
    unittest.main()
