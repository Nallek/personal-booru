"""Perceptual hashing, auto-dedup, upscale-aware ranking, video/crop/trim similarity."""

from __future__ import annotations

import math
from collections import OrderedDict
from dataclasses import dataclass
from pathlib import Path
from typing import Any

import numpy as np
from PIL import Image

from .config import (
    ASPECT_TOL,
    AUTO_BITS,
    CROP_SIGLIP_MIN,
    CROP_TOP_K,
    THUMBS_REL,
    UNSURE_MAX_BITS,
    UPSCALE_CAP,
    UPSCALE_MIN_LINEAR,
    UPSCALE_RATIO,
    VIDEO_DENSE_INTERVAL_S,
    VIDEO_DENSE_MAX_FRAMES,
    VIDEO_DUP_DUR_TOL_S,
    VIDEO_DUP_INTERVAL_S,
    VIDEO_DUP_MATCH_RATIO,
    VIDEO_DUP_MAX_FRAMES,
    VIDEO_DUP_START_S,
)
from .db import IndexDB, i64_to_u64
from .media import decode_image, decode_video_frames


def _build_dct_matrix(n: int = 32) -> np.ndarray:
    k = np.arange(n, dtype=np.float64)[:, None]
    i = np.arange(n, dtype=np.float64)[None, :]
    mat = np.cos(math.pi * (2.0 * i + 1.0) * k / (2.0 * n))
    mat[0, :] *= math.sqrt(1.0 / n)
    mat[1:, :] *= math.sqrt(2.0 / n)
    return mat


_DCT32 = _build_dct_matrix(32)

_ORIENTATION_TRANSFORMS: tuple[tuple[str, Any], ...] = (
    ("rot0", None),
    ("rot90", Image.Transpose.ROTATE_90),
    ("rot180", Image.Transpose.ROTATE_180),
    ("rot270", Image.Transpose.ROTATE_270),
    ("flip_h", Image.Transpose.FLIP_LEFT_RIGHT),
    ("flip_v", Image.Transpose.FLIP_TOP_BOTTOM),
    ("transpose", Image.Transpose.TRANSPOSE),
    ("transverse", Image.Transpose.TRANSVERSE),
)

_MIRROR_ORIENTS = frozenset({"flip_h", "flip_v", "transpose", "transverse"})
_SWAP_ASPECT_ORIENTS = frozenset({"rot90", "rot270", "transpose", "transverse"})


def compute_phash64(img: Image.Image) -> int:
    """Compute a 64-bit DCT perceptual hash on a 32x32 grayscale version of `img`."""
    gray = img.convert("L").resize((32, 32), Image.Resampling.LANCZOS)
    arr = np.asarray(gray, dtype=np.float64)
    dct = _DCT32 @ arr @ _DCT32.T
    low = dct[:8, :8].reshape(-1)
    # Use AC coefficients for median stability against brightness offset
    med = float(np.median(low[1:]))
    bits = low > med
    h = 0
    for idx, flag in enumerate(bits):
        if flag:
            h |= 1 << idx
    return h


def compute_all_8_phashes(img: Image.Image) -> list[tuple[str, int]]:
    """Compute 64-bit pHash for all 8 dihedral orientations (4 rotations x 2 flips)."""
    # Resize once to 32x32 grayscale before applying exact discrete dihedral transforms
    # Note: for non-square images, orient first on a modest 64x64 or directly on img?
    # Applying on `img` (or 128x128 preserving aspect) preserves aspect ratio identically.
    small = img.convert("L")
    if max(small.size) > 256:
        scale = 256.0 / float(max(small.size))
        small = small.resize(
            (max(1, int(round(small.width * scale))), max(1, int(round(small.height * scale)))),
            Image.Resampling.LANCZOS,
        )
    out: list[tuple[str, int]] = []
    for name, op in _ORIENTATION_TRANSFORMS:
        oriented = small if op is None else small.transpose(op)
        out.append((name, compute_phash64(oriented)))
    return out


def hamming64(a: int, b: int) -> int:
    return ((a ^ b) & ((1 << 64) - 1)).bit_count()


def best_orientation_match(
    a_orients: list[tuple[str, int]],
    b_hash_rot0: int,
) -> tuple[str, int, bool]:
    """Return `(best_orient, best_dist, is_ambiguous_rotation)`."""
    scored = [(name, hamming64(h, b_hash_rot0)) for name, h in a_orients]
    scored.sort(key=lambda x: x[1])
    best_orient, best_dist = scored[0]
    # Check if a different orientation is nearly tied within the unsure band
    ambiguous = False
    if len(scored) > 1 and best_orient != "rot0":
        second_orient, second_dist = scored[1]
        if second_dist <= UNSURE_MAX_BITS and abs(second_dist - best_dist) <= 2:
            ambiguous = True
    return best_orient, best_dist, ambiguous


def aspect_diff(w_a: int, h_a: int, w_b: int, h_b: int, swapped: bool = False) -> float:
    if w_a <= 0 or h_a <= 0 or w_b <= 0 or h_b <= 0:
        return 0.0
    ar_a = w_a / float(h_a)
    ar_b = (h_b / float(w_b)) if swapped else (w_b / float(h_b))
    return abs(ar_a - ar_b) / max(ar_a, ar_b, 1e-6)


def detect_naive_upscale(hi_img: Image.Image, lo_img: Image.Image) -> bool:
    """Return True if `hi_img` appears to be a blurry upscale of `lo_img`."""
    w_hi, h_hi = hi_img.size
    w_lo, h_lo = lo_img.size
    if w_lo <= 0 or h_lo <= 0 or w_hi <= 0 or h_hi <= 0:
        return False
    lin = max(w_hi / float(w_lo), h_hi / float(h_lo))
    if lin < UPSCALE_MIN_LINEAR:
        return False

    # Cap inspection dimension for speed
    cap_hi = min(max(w_hi, h_hi), UPSCALE_CAP)
    if max(w_hi, h_hi) > cap_hi:
        s = cap_hi / float(max(w_hi, h_hi))
        hi_g = hi_img.convert("L").resize(
            (max(2, int(round(w_hi * s))), max(2, int(round(h_hi * s)))),
            Image.Resampling.LANCZOS,
        )
    else:
        hi_g = hi_img.convert("L")
    lo_g = lo_img.convert("L")

    # Roundtrip hi_g down to lo_g size and back to hi_g size
    roundtrip_hi = hi_g.resize(lo_g.size, Image.Resampling.BICUBIC).resize(
        hi_g.size, Image.Resampling.BICUBIC
    )
    hi_arr = np.asarray(hi_g, dtype=np.float32)
    rt_hi_arr = np.asarray(roundtrip_hi, dtype=np.float32)
    hi_octave_detail = float(np.mean(np.abs(hi_arr - rt_hi_arr)))

    # Reference detail of lo_g in its own top octave (downscale by 1/lin and back)
    sub_w = max(2, int(round(lo_g.width / lin)))
    sub_h = max(2, int(round(lo_g.height / lin)))
    roundtrip_lo = lo_g.resize((sub_w, sub_h), Image.Resampling.BICUBIC).resize(
        lo_g.size, Image.Resampling.BICUBIC
    )
    lo_arr = np.asarray(lo_g, dtype=np.float32)
    rt_lo_arr = np.asarray(roundtrip_lo, dtype=np.float32)
    lo_octave_detail = float(np.mean(np.abs(lo_arr - rt_lo_arr)))

    if lo_octave_detail < 1e-3:
        return False
    ratio = hi_octave_detail / lo_octave_detail
    return ratio < UPSCALE_RATIO


@dataclass
class ImageRankInfo:
    item_id: int
    width: int
    height: int
    lossless: bool
    size: int
    image: Image.Image | None = None


def choose_better_image(a: ImageRankInfo, b: ImageRankInfo) -> tuple[int, int]:
    """Return `(keep_id, drop_id)` using upscale-aware quality ranking.

    Order:
    1. Upscale check (if larger image is a blurry upscale of smaller, keep genuine smaller)
    2. Pixels (width * height)
    3. Lossless > lossy
    4. File size (larger > smaller)
    5. Tie -> keep existing (smaller `item_id`).
    """
    pix_a = max(0, a.width) * max(0, a.height)
    pix_b = max(0, b.width) * max(0, b.height)

    # Upscale check if pixel counts differ sufficiently and images are available
    if a.image is not None and b.image is not None and pix_a != pix_b:
        hi, lo = (a, b) if pix_a > pix_b else (b, a)
        lin = max(
            hi.width / float(max(lo.width, 1)),
            hi.height / float(max(lo.height, 1)),
        )
        if lin >= UPSCALE_MIN_LINEAR:
            if detect_naive_upscale(hi.image, lo.image):
                return lo.item_id, hi.item_id

    eff_a = min(a.width, UPSCALE_CAP) * min(a.height, UPSCALE_CAP)
    eff_b = min(b.width, UPSCALE_CAP) * min(b.height, UPSCALE_CAP)
    key_a = (eff_a, pix_a, 1 if a.lossless else 0, a.size, -a.item_id)
    key_b = (eff_b, pix_b, 1 if b.lossless else 0, b.size, -b.item_id)
    if key_a >= key_b:
        return a.item_id, b.item_id
    return b.item_id, a.item_id


def choose_better_video(
    a_id: int,
    a_w: int,
    a_h: int,
    a_size: int,
    a_dur: float,
    b_id: int,
    b_w: int,
    b_h: int,
    b_size: int,
    b_dur: float,
) -> tuple[int, int]:
    """Rank videos by resolution, then bitrate, then existing item on tie."""
    res_a = max(0, a_w) * max(0, a_h)
    res_b = max(0, b_w) * max(0, b_h)
    br_a = a_size / max(a_dur, 0.1)
    br_b = b_size / max(b_dur, 0.1)
    key_a = (res_a, br_a, -a_id)
    key_b = (res_b, br_b, -b_id)
    if key_a >= key_b:
        return a_id, b_id
    return b_id, a_id


def compute_video_hashes(
    source: Path | str | bytes,
    duration: float = 0.0,
) -> tuple[list[tuple[int, float, int]], list[tuple[int, float, int]]]:
    """Compute both `vhash` (every 2s from 1s, max 32) and `vdense` (every 1s) for a video."""
    # Sample at 1 fps (dense) so we only run ffmpeg ONCE and derive both vdense and vhash!
    max_dense = VIDEO_DENSE_MAX_FRAMES
    if duration > 0:
        max_dense = min(max_dense, max(1, int(math.ceil(duration)) + 1))

    frames = decode_video_frames(
        source,
        fps=1.0 / VIDEO_DENSE_INTERVAL_S,
        max_frames=max_dense,
        max_side=384,
        start_s=0.0,
    )
    vdense: list[tuple[int, float, int]] = []
    for idx, (t_sec, im) in enumerate(frames):
        vdense.append((idx, round(t_sec, 3), compute_phash64(im)))

    vhash: list[tuple[int, float, int]] = []
    # Pick timestamps closest to 1s, 3s, 5s, ... (every 2s from 1s, max 32 frames)
    if vdense:
        # indices 1, 3, 5, ... at 1 fps correspond to t = 1s, 3s, 5s, ...
        if len(vdense) == 1:
            vhash.append((0, vdense[0][1], vdense[0][2]))
        else:
            step = max(1, int(round(VIDEO_DUP_INTERVAL_S / VIDEO_DENSE_INTERVAL_S)))
            start_idx = min(len(vdense) - 1, int(round(VIDEO_DUP_START_S / VIDEO_DENSE_INTERVAL_S)))
            for out_idx, src_idx in enumerate(range(start_idx, len(vdense), step)):
                if out_idx >= VIDEO_DUP_MAX_FRAMES:
                    break
                _, t_s, h = vdense[src_idx]
                vhash.append((out_idx, t_s, h))
    return vhash, vdense


def compare_vhash_pair(
    a_hashes: list[tuple[int, float, int]],
    a_dur: float,
    b_hashes: list[tuple[int, float, int]],
    b_dur: float,
) -> tuple[bool, float]:
    """Check whether two videos are duplicates (`|dur_a - dur_b| <= 1.0`, >=90% frames <=10 bits)."""
    if abs(a_dur - b_dur) > VIDEO_DUP_DUR_TOL_S:
        return False, 64.0
    n = min(len(a_hashes), len(b_hashes))
    if n == 0:
        return False, 64.0
    dists = [hamming64(a_hashes[i][2], b_hashes[i][2]) for i in range(n)]
    within = sum(1 for d in dists if d <= AUTO_BITS)
    avg_dist = float(sum(dists)) / float(n)
    return (within / float(n)) >= VIDEO_DUP_MATCH_RATIO, avg_dist


def detect_trimmed_video(
    short_dense: list[tuple[int, float, int]],
    short_dur: float,
    long_dense: list[tuple[int, float, int]],
    long_dur: float,
) -> tuple[bool, float, float]:
    """Check if `short_dense` matches a contiguous subsequence of `long_dense`.

    Returns `(matched, avg_dist, offset_s)`.
    """
    if long_dur - short_dur <= VIDEO_DUP_DUR_TOL_S:
        return False, 64.0, 0.0
    m = len(short_dense)
    n = len(long_dense)
    if m < 2 or n <= m:
        return False, 64.0, 0.0

    best_ratio = 0.0
    best_avg = 64.0
    best_offset = 0.0
    for start in range(0, n - m + 1):
        dists = [hamming64(short_dense[k][2], long_dense[start + k][2]) for k in range(m)]
        ratio = sum(1 for d in dists if d <= AUTO_BITS) / float(m)
        avg_d = float(sum(dists)) / float(m)
        if ratio > best_ratio or (ratio == best_ratio and avg_d < best_avg):
            best_ratio = ratio
            best_avg = avg_d
            best_offset = float(long_dense[start][1])

    return best_ratio >= 0.85, best_avg, best_offset


def confirm_crop_pair(img_a: Image.Image, img_b: Image.Image) -> dict[str, Any] | None:
    """Confirm whether one image is a crop of the other.

    Uses OpenCV ORB/SIFT feature matching + homography if `cv2` is installed,
    falling back to pure-numpy multi-scale normalized cross-correlation (NCC).
    """
    try:
        import cv2  # type: ignore

        return _confirm_crop_cv2(cv2, img_a, img_b)
    except Exception:
        return _confirm_crop_numpy(img_a, img_b)


def _confirm_crop_cv2(cv2: Any, img_a: Image.Image, img_b: Image.Image) -> dict[str, Any] | None:
    pix_a = img_a.width * img_a.height
    pix_b = img_b.width * img_b.height
    if pix_a == 0 or pix_b == 0:
        return None
    # A genuine crop must be noticeably smaller than the full image (same-size matches belong to pHash)
    area_ratio = min(pix_a, pix_b) / float(max(pix_a, pix_b))
    if area_ratio > 0.92 or area_ratio < 0.04:
        return None
    ga = np.asarray(img_a.convert("L"), dtype=np.uint8)
    gb = np.asarray(img_b.convert("L"), dtype=np.uint8)
    orb = cv2.ORB_create(nfeatures=800)
    kp1, des1 = orb.detectAndCompute(ga, None)
    kp2, des2 = orb.detectAndCompute(gb, None)
    if des1 is None or des2 is None or len(kp1) < 12 or len(kp2) < 12:
        return _confirm_crop_numpy(img_a, img_b)

    bf = cv2.BFMatcher(cv2.NORM_HAMMING, crossCheck=False)
    matches = bf.knnMatch(des1, des2, k=2)
    good = [m for m, n in matches if len((m, n)) == 2 and m.distance < 0.72 * n.distance]
    if len(good) < 16:
        return None
    pts1 = np.float32([kp1[m.queryIdx].pt for m in good]).reshape(-1, 1, 2)
    pts2 = np.float32([kp2[m.trainIdx].pt for m in good]).reshape(-1, 1, 2)
    H, mask = cv2.findHomography(pts1, pts2, cv2.RANSAC, 4.0)
    if H is None or mask is None:
        return None
    inliers = int(mask.ravel().sum())
    if inliers < 18 or (inliers / float(len(good))) < 0.35:
        return None
    # Reject degenerate / collapsed homographies (e.g., repetitive checkerboard floor patterns)
    det = float(np.linalg.det(H[:2, :2]))
    if not math.isfinite(det) or abs(det) < 0.04 or abs(det) > 25.0:
        return None
    # Ensure inliers span a real 2D area (not a single collinear strip)
    in_pts = pts1[mask.ravel() > 0].reshape(-1, 2)
    if len(in_pts) < 4:
        return None
    span_x = float(in_pts[:, 0].max() - in_pts[:, 0].min())
    span_y = float(in_pts[:, 1].max() - in_pts[:, 1].min())
    if span_x < ga.shape[1] * 0.15 or span_y < ga.shape[0] * 0.15:
        return None
    direction = "a_in_b" if (img_a.width * img_a.height) <= (img_b.width * img_b.height) else "b_in_a"
    return {"method": "orb", "inliers": inliers, "matches": len(good), "direction": direction}


def _confirm_crop_numpy(img_a: Image.Image, img_b: Image.Image) -> dict[str, Any] | None:
    """Pure-numpy multi-scale normalized cross-correlation crop verifier."""
    pix_a = img_a.width * img_a.height
    pix_b = img_b.width * img_b.height
    if pix_a == 0 or pix_b == 0:
        return None
    # Smaller image is the candidate crop inside the larger image
    if pix_a <= pix_b:
        small_im, large_im, direction = img_a, img_b, "a_in_b"
    else:
        small_im, large_im, direction = img_b, img_a, "b_in_a"

    # Must actually be noticeably smaller (otherwise pHash already catches full-frame dupes)
    area_ratio = (small_im.width * small_im.height) / float(large_im.width * large_im.height)
    if area_ratio > 0.92 or area_ratio < 0.04:
        return None

    # Downscale large image so max side == 96, scaling small image by the same factor
    scale = 96.0 / float(max(large_im.width, large_im.height))
    lw = max(8, int(round(large_im.width * scale)))
    lh = max(8, int(round(large_im.height * scale)))
    large_arr = np.asarray(
        large_im.convert("L").resize((lw, lh), Image.Resampling.LANCZOS),
        dtype=np.float32,
    )

    best_ncc = -1.0
    best_box = (0, 0, 0, 0)
    # Try natural scale and a small range around it in case crop was resized
    for mult in (1.0, 0.85, 1.15, 0.7, 1.3):
        tw = int(round(small_im.width * scale * mult))
        th = int(round(small_im.height * scale * mult))
        if tw < 6 or th < 6 or tw > lw or th > lh:
            continue
        # Skip if template covers almost all of large image
        if (tw * th) / float(lw * lh) > 0.92:
            continue
        tpl = np.asarray(
            small_im.convert("L").resize((tw, th), Image.Resampling.LANCZOS),
            dtype=np.float32,
        )
        t_mean = float(tpl.mean())
        t_zero = tpl - t_mean
        t_norm = float(np.linalg.norm(t_zero))
        if t_norm < 1e-3:
            continue

        step_y = max(1, (lh - th) // 24)
        step_x = max(1, (lw - tw) // 24)
        for y in range(0, lh - th + 1, step_y):
            for x in range(0, lw - tw + 1, step_x):
                patch = large_arr[y : y + th, x : x + tw]
                p_zero = patch - float(patch.mean())
                p_norm = float(np.linalg.norm(p_zero))
                if p_norm < 1e-3:
                    continue
                ncc = float(np.sum(t_zero * p_zero) / (t_norm * p_norm))
                if ncc > best_ncc:
                    best_ncc = ncc
                    best_box = (x, y, tw, th)

    if best_ncc >= 0.85:
        return {
            "method": "ncc",
            "ncc": round(best_ncc, 4),
            "direction": direction,
            "box": list(best_box),
        }
    return None


def _load_item_image(
    mount_root: Path | None, rel_path: str, sha256: str, *, prefer_thumb: bool = False
) -> Image.Image | None:
    if mount_root is None:
        return None
    order = (
        (mount_root / THUMBS_REL / f"{sha256}.jpg", mount_root / rel_path)
        if prefer_thumb
        else (mount_root / rel_path, mount_root / THUMBS_REL / f"{sha256}.jpg")
    )
    for cand in order:
        if cand.is_file():
            try:
                img, _ = decode_image(cand)
                return img
            except Exception:
                pass
    return None


def run_dupes_pass(
    db: IndexDB,
    mount_root: Path | str | None = None,
    *,
    emit: Any = None,
    stop_check: Any = None,
) -> dict[str, int]:
    """Run full near-duplicate, video duplicate, crop, and trimmed-video pass on `db`.

    Returns summary counts `{"aside": ..., "similar": ...}`.
    """
    def _emit(ev: str, **fields: Any) -> None:
        if emit is not None:
            emit(ev, fields)

    root = Path(mount_root) if mount_root is not None else None
    aside_count = 0
    similar_count = 0
    dropped_ids: set[int] = set()

    _emit("total", total=4, unit="phases")
    _emit("progress", done=0, total=4)
    _emit("detail", detail="Phase 1/4: Loading image perceptual hashes…")

    # Load owner-decided pairs ('not_dup'/'both') and previously restored set-aside SHA pairs
    decided_id_pairs: set[tuple[int, int]] = {
        (min(int(r[0]), int(r[1])), max(int(r[0]), int(r[1])))
        for r in db.conn.execute(
            "SELECT a_id, b_id FROM similar WHERE status IN ('not_dup', 'both')"
        ).fetchall()
    }
    try:
        restored_sha_pairs: set[tuple[str, str]] = {
            (str(r[0]), str(r[1]))
            for r in db.conn.execute("SELECT sha_a, sha_b FROM restored_dupes").fetchall()
        }
    except Exception:
        restored_sha_pairs = set()

    def _pair_is_protected(a_id: int, b_id: int, sha_a: str, sha_b: str) -> bool:
        if (min(a_id, b_id), max(a_id, b_id)) in decided_id_pairs:
            return True
        sk = (sha_a, sha_b) if sha_a <= sha_b else (sha_b, sha_a)
        return sk in restored_sha_pairs

    # ---- 1. Image pHash auto-dedup & unsure similar ----
    # Exclude manga pages so auto-dedup NEVER amputates pages out of an imported manga series!
    phash_rows = db.conn.execute(
        """
        SELECT p.item_id, p.hash, p.width, p.height, p.lossless, p.size, i.path, i.sha256
        FROM phash p
        JOIN items i ON i.id = p.item_id
        WHERE i.kind = 'image'
          AND i.id NOT IN (SELECT page_item_id FROM manga_pages)
        ORDER BY p.item_id ASC
        """
    ).fetchall()

    orient_cache: dict[int, list[tuple[str, int]]] = {}
    img_lru: OrderedDict[tuple[int, bool], Image.Image | None] = OrderedDict()
    MAX_IMG_CACHE = 32

    def _get_img(item_id: int, path: str, sha: str, *, prefer_thumb: bool = False) -> Image.Image | None:
        key = (item_id, prefer_thumb)
        if key in img_lru:
            img_lru.move_to_end(key)
            return img_lru[key]
        im = _load_item_image(root, path, sha, prefer_thumb=prefer_thumb)
        img_lru[key] = im
        while len(img_lru) > MAX_IMG_CACHE:
            img_lru.popitem(last=False)
        return im

    def _get_orients(item_id: int, rot0_h: int, path: str, sha: str) -> list[tuple[str, int]]:
        if item_id not in orient_cache:
            # Prefer 384px thumbnail for 8-orientation pHash (10x faster & tiny RAM vs full 4K image)
            im = _get_img(item_id, path, sha, prefer_thumb=True)
            if im is not None:
                orient_cache[item_id] = compute_all_8_phashes(im)
            else:
                orient_cache[item_id] = [("rot0", rot0_h)]
        return orient_cache[item_id]

    # Vectorized pre-filter: compute all rot0 + 8-orient hashes into a compact uint64 matrix
    n_img = len(phash_rows)
    if n_img >= 2:
        _emit("file", done=0, total=n_img, unit="images")
        _emit("detail", detail=f"Phase 1/4: Hashing & comparing {n_img} images (0%)…")
        rot0_arr = np.array([i64_to_u64(int(r["hash"])) for r in phash_rows], dtype=np.uint64)
        orient_names = [name for name, _ in _ORIENTATION_TRANSFORMS]
        orient_mat = np.zeros((n_img, 8), dtype=np.uint64)
        for idx, r in enumerate(phash_rows):
            if stop_check and stop_check():
                break
            orients = _get_orients(int(r["item_id"]), int(rot0_arr[idx]), str(r["path"]), str(r["sha256"]))
            if len(orients) == 8:
                for k in range(8):
                    orient_mat[idx, k] = np.uint64(orients[k][1])
            else:
                orient_mat[idx, :] = rot0_arr[idx]
            if (idx + 1) % 25 == 0 or idx + 1 == n_img:
                pct = int(round(((idx + 1) / max(1, n_img)) * 50))
                _emit("file", done=(idx + 1) // 2, total=n_img, unit="images")
                _emit("detail", detail=f"Phase 1/4: Computing 8-way hashes ({idx + 1}/{n_img} · {pct}%)…")

        # Vectorized Hamming distances via NumPy bitwise_count (C-speed; handles 10k items in ms!)
        for idx_b in range(1, n_img):
            if stop_check and stop_check():
                break
            if idx_b % 25 == 0 or idx_b == n_img - 1:
                done_i = (n_img // 2) + ((idx_b + 1) // 2)
                pct = min(100, int(round((done_i / max(1, n_img)) * 100)))
                _emit("file", done=min(n_img, done_i), total=n_img, unit="images")
                _emit("detail", detail=f"Phase 1/4: Comparing image pairs ({idx_b + 1}/{n_img} · {pct}%)…")
            rb = phash_rows[idx_b]
            b_id = int(rb["item_id"])
            if b_id in dropped_ids:
                continue
            # Shape: (idx_b, 8)
            xor_mat = rot0_arr[:idx_b, None] ^ orient_mat[idx_b : idx_b + 1, :]
            dists_mat = np.bitwise_count(xor_mat)
            min_dists = dists_mat.min(axis=1)
            cand_indices = np.flatnonzero(min_dists <= UNSURE_MAX_BITS)
            for idx_a_np in cand_indices:
                idx_a = int(idx_a_np)
                ra = phash_rows[idx_a]
                a_id = int(ra["item_id"])
                if a_id in dropped_ids or b_id in dropped_ids:
                    continue
                if _pair_is_protected(a_id, b_id, str(ra["sha256"]), str(rb["sha256"])):
                    continue
                row_d = dists_mat[idx_a]
                order = np.argsort(row_d, kind="stable")
                best_k = int(order[0])
                best_dist = int(row_d[best_k])
                orient = orient_names[best_k] if len(orient_cache[b_id]) == 8 else "rot0"
                ambiguous = False
                if len(orient_cache[b_id]) == 8 and orient != "rot0":
                    second_dist = int(row_d[int(order[1])])
                    if second_dist <= UNSURE_MAX_BITS and abs(second_dist - best_dist) <= 2:
                        ambiguous = True
                dist = best_dist

                swapped = orient in _SWAP_ASPECT_ORIENTS
                adiff = aspect_diff(
                    int(ra["width"]),
                    int(ra["height"]),
                    int(rb["width"]),
                    int(rb["height"]),
                    swapped=swapped,
                )

                if orient in _MIRROR_ORIENTS:
                    sim_id = db.record_similar(a_id, b_id, "mirror", float(dist), {"orient": orient})
                    if sim_id is not None:
                        similar_count += 1
                elif orient != "rot0" and ambiguous:
                    sim_id = db.record_similar(a_id, b_id, "rot", float(dist), {"orient": orient})
                    if sim_id is not None:
                        similar_count += 1
                elif dist <= AUTO_BITS and adiff <= ASPECT_TOL:
                    # Auto-dedup! Rank with upscale-aware quality check using full-res images
                    info_a = ImageRankInfo(
                        item_id=a_id,
                        width=int(ra["width"]),
                        height=int(ra["height"]),
                        lossless=bool(ra["lossless"]),
                        size=int(ra["size"]),
                        image=_get_img(a_id, str(ra["path"]), str(ra["sha256"])),
                    )
                    info_b = ImageRankInfo(
                        item_id=b_id,
                        width=int(rb["width"]),
                        height=int(rb["height"]),
                        lossless=bool(rb["lossless"]),
                        size=int(rb["size"]),
                        image=_get_img(b_id, str(rb["path"]), str(rb["sha256"])),
                    )
                    keep_id, drop_id = choose_better_image(info_a, info_b)
                    db.set_aside_item(keep_id, drop_id, reason="auto_dupe", mount_root=root)
                    dropped_ids.add(drop_id)
                    aside_count += 1
                elif dist <= AUTO_BITS and adiff > ASPECT_TOL:
                    sim_id = db.record_similar(
                        a_id, b_id, "aspect", float(dist), {"aspect_diff": round(adiff, 4), "orient": orient}
                    )
                    if sim_id is not None:
                        similar_count += 1
                else:
                    # 11..13 bits
                    sim_id = db.record_similar(a_id, b_id, "near", float(dist), {"orient": orient})
                    if sim_id is not None:
                        similar_count += 1

    _emit("progress", done=1, total=4)
    _emit("log", message=f"Image hash scan complete ({n_img} images · {aside_count} dupes, {similar_count} similar)")

    # ---- 2. Video duplicate detection (`vhash`) ----
    vid_rows = db.conn.execute(
        """
        SELECT id, width, height, size, duration, sha256 FROM items
        WHERE kind = 'video'
        ORDER BY id ASC
        """
    ).fetchall()
    _emit("file", done=0, total=len(vid_rows), unit="videos")
    _emit("detail", detail=f"Phase 2/4: Checking {len(vid_rows)} video fingerprints…")

    vhash_map: dict[int, list[tuple[int, float, int]]] = {}
    for vr in vid_rows:
        vid = int(vr["id"])
        rows = db.conn.execute(
            "SELECT idx, t, hash FROM vhash WHERE item_id = ? ORDER BY idx ASC", (vid,)
        ).fetchall()
        vhash_map[vid] = [(int(r[0]), float(r[1]), i64_to_u64(int(r[2]))) for r in rows]

    for idx_b in range(len(vid_rows)):
        if stop_check and stop_check():
            break
        rb = vid_rows[idx_b]
        b_id = int(rb["id"])
        if b_id in dropped_ids or not vhash_map.get(b_id):
            continue
        for idx_a in range(idx_b):
            ra = vid_rows[idx_a]
            a_id = int(ra["id"])
            if a_id in dropped_ids or b_id in dropped_ids or not vhash_map.get(a_id):
                continue
            if _pair_is_protected(a_id, b_id, str(ra["sha256"]), str(rb["sha256"])):
                continue
            is_dup, avg_d = compare_vhash_pair(
                vhash_map[a_id],
                float(ra["duration"]),
                vhash_map[b_id],
                float(rb["duration"]),
            )
            if is_dup:
                keep_id, drop_id = choose_better_video(
                    a_id,
                    int(ra["width"]),
                    int(ra["height"]),
                    int(ra["size"]),
                    float(ra["duration"]),
                    b_id,
                    int(rb["width"]),
                    int(rb["height"]),
                    int(rb["size"]),
                    float(rb["duration"]),
                )
                db.set_aside_item(keep_id, drop_id, reason="auto_dupe", mount_root=root)
                dropped_ids.add(drop_id)
                aside_count += 1

    _emit("progress", done=2, total=4)
    # ---- 3. Trimmed video detection (`vdense`) ----
    vdense_map: dict[int, list[tuple[int, float, int]]] = {}
    surviving_vids = [vr for vr in vid_rows if int(vr["id"]) not in dropped_ids]
    _emit("file", done=0, total=len(surviving_vids), unit="videos")
    _emit("detail", detail=f"Phase 3/4: Checking {len(surviving_vids)} videos for trimmed clips…")
    for vr in surviving_vids:
        vid = int(vr["id"])
        rows = db.conn.execute(
            "SELECT idx, t, hash FROM vdense WHERE item_id = ? ORDER BY idx ASC", (vid,)
        ).fetchall()
        vdense_map[vid] = [(int(r[0]), float(r[1]), i64_to_u64(int(r[2]))) for r in rows]

    for idx_b in range(len(surviving_vids)):
        if stop_check and stop_check():
            break
        rb = surviving_vids[idx_b]
        b_id = int(rb["id"])
        if len(vdense_map.get(b_id, [])) < 2:
            continue
        for idx_a in range(idx_b):
            ra = surviving_vids[idx_a]
            a_id = int(ra["id"])
            if len(vdense_map.get(a_id, [])) < 2:
                continue
            dur_a = float(ra["duration"])
            dur_b = float(rb["duration"])
            if abs(dur_a - dur_b) <= VIDEO_DUP_DUR_TOL_S:
                continue
            if dur_a < dur_b:
                short_id, long_id = a_id, b_id
                s_dur, l_dur = dur_a, dur_b
            else:
                short_id, long_id = b_id, a_id
                s_dur, l_dur = dur_b, dur_a
            matched, avg_d, offset_s = detect_trimmed_video(
                vdense_map[short_id], s_dur, vdense_map[long_id], l_dur
            )
            if matched:
                sim_id = db.record_similar(
                    long_id,
                    short_id,
                    "trim",
                    float(round(avg_d, 3)),
                    {"offset_s": round(offset_s, 2), "short_dur": round(s_dur, 2), "long_dur": round(l_dur, 2)},
                )
                if sim_id is not None:
                    similar_count += 1

    _emit("progress", done=3, total=4)
    # ---- 4. Crop detection (SigLIP top-5 >= 0.50 + feature/NCC confirmation) ----
    if root is not None:
        _emit("detail", detail="Phase 4/4: Checking cropped & resized images via SigLIP2 embeddings…")
        emb_rows = db.conn.execute(
            """
            SELECT e.item_id, e.vec, i.path, i.sha256, i.width, i.height
            FROM emb e
            JOIN items i ON i.id = e.item_id
            WHERE i.kind = 'image'
              AND i.id NOT IN (SELECT page_item_id FROM manga_pages)
            ORDER BY e.item_id ASC
            """
        ).fetchall()
        items_emb = [
            (
                int(r["item_id"]),
                np.frombuffer(r["vec"], dtype="<f4").copy(),
                str(r["path"]),
                str(r["sha256"]),
            )
            for r in emb_rows
            if int(r["item_id"]) not in dropped_ids
        ]
        if len(items_emb) >= 2:
            # Skip pairs already recorded as mirror/rot/near/aspect in `similar`
            existing_sim_pairs: set[tuple[int, int]] = {
                (min(int(r[0]), int(r[1])), max(int(r[0]), int(r[1])))
                for r in db.conn.execute("SELECT a_id, b_id FROM similar").fetchall()
            }
            seen_pairs: set[tuple[int, int]] = set(existing_sim_pairs)
            # Group by embedding vector dimension so mixed-dim rows (e.g. after model upgrade) never crash np.stack
            by_dim: dict[int, list[tuple[int, np.ndarray, str, str]]] = {}
            for rec in items_emb:
                if rec[1].ndim == 1 and rec[1].size > 0:
                    by_dim.setdefault(int(rec[1].shape[0]), []).append(rec)
            for group in by_dim.values():
                if len(group) < 2:
                    continue
                mat = np.stack([v for _, v, _, _ in group], axis=0)
                n_grp = len(group)
                tile_rows = 512
                _emit("file", done=0, total=n_grp, unit="images")
                for b_start in range(0, n_grp, tile_rows):
                    if stop_check and stop_check():
                        break
                    b_end = min(n_grp, b_start + tile_rows)
                    # Tiled matmul keeps peak RAM ~20 MB even at 10k+ images instead of N^2 400 MB
                    tile_sims = mat[b_start:b_end] @ mat.T
                    for local_i, i in enumerate(range(b_start, b_end)):
                        if stop_check and stop_check():
                            break
                        if (i + 1) % 25 == 0 or i + 1 == n_grp:
                            pct = int(round(((i + 1) / max(1, n_grp)) * 100))
                            _emit("file", done=i + 1, total=n_grp, unit="images")
                            _emit("detail", detail=f"Phase 4/4: Checking crops ({i + 1}/{n_grp} · {pct}%)…")
                        row_sims = tile_sims[local_i]
                        row_sims[i] = -1.0
                        if n_grp > CROP_TOP_K + 1:
                            cand_k = np.argpartition(-row_sims, CROP_TOP_K)[:CROP_TOP_K]
                            top_idx = cand_k[np.argsort(-row_sims[cand_k])]
                        else:
                            top_idx = np.argsort(-row_sims)[:CROP_TOP_K]
                        id_i = group[i][0]
                        sha_i = group[i][3]
                        for j in top_idx:
                            j = int(j)
                            cos_val = float(row_sims[j])
                            if cos_val < CROP_SIGLIP_MIN:
                                break
                            id_j = group[j][0]
                            sha_j = group[j][3]
                            pair = (min(id_i, id_j), max(id_i, id_j))
                            if pair in seen_pairs or _pair_is_protected(id_i, id_j, sha_i, sha_j):
                                continue
                            seen_pairs.add(pair)
                            im_i = _get_img(id_i, group[i][2], sha_i)
                            im_j = _get_img(id_j, group[j][2], sha_j)
                            if im_i is None or im_j is None:
                                continue
                            crop_info = confirm_crop_pair(im_i, im_j)
                            if crop_info is not None:
                                crop_info["cosine"] = round(cos_val, 4)
                                kind = f"crop_{crop_info.get('direction', 'pair')}"
                                sim_id = db.record_similar(
                                    pair[0], pair[1], kind, round(1.0 - cos_val, 4), crop_info
                                )
                                if sim_id is not None:
                                    similar_count += 1

    _emit("progress", done=4, total=4)
    _emit("log", message=f"Duplicate scan finished: {aside_count} auto-dupes set aside, {similar_count} similar pair(s)")
    db.commit()
    return {"aside": aside_count, "similar": similar_count}
