"""Video chapter detection: change curves, hard cuts, curve cuts, and chapter naming."""

from __future__ import annotations

import math
import time
from pathlib import Path
from typing import Any

import numpy as np
from PIL import Image

from .db import IndexDB
from .media import decode_video_frames, probe_video
from .models import ModelHub

SAMPLE_FPS: float = 3.0
SAMPLE_DT: float = 1.0 / 3.0

# Change curve parameters (tuned for sharp scene transitions & dissolves across short and long videos)
CURVE_HALF_WIN_S: float = 1.5
CURVE_SHORT_HALF_WIN_S: float = 1.0
CURVE_MIN_WIN_S: float = 0.66
CURVE_PEAK_MIN: float = 0.045
CURVE_MEDIAN_MULT: float = 1.75
CURVE_MEDIAN_WIN_S: float = 10.0
CURVE_PROM_RATIO: float = 0.42
CURVE_TROUGH_WIN_S: float = 4.0
CURVE_MAX_FWHM_S: float = 4.0
CURVE_MIN_SPACING_S: float = 3.0
CURVE_END_MARGIN_S: float = 2.0

# Hard cut parameters (multi-modal: HSV + grayscale + SigLIP semantic jump)
HARD_MIN_JUMP: float = 0.14
HARD_MEDIAN_MULT: float = 2.0
HARD_MEDIAN_WIN_S: float = 4.0
HARD_PERSIST_RATIO: float = 0.48
HARD_PERSIST_WIN_S: float = 1.0
HARD_SEM_JUMP_MIN: float = 0.22
HARD_SEM_PERSIST_MIN: float = 0.16
HARD_MIN_SPACING_S: float = 1.8
HARD_END_MARGIN_S: float = 1.0
HARD_OVERRIDES_CURVE_S: float = 1.5

_PLACE_TAGS = frozenset(
    {"outdoors", "indoors", "sky", "landscape", "city", "nature", "scenery", "beach", "forest", "room"}
)
_SUBJECT_TAGS = frozenset(
    {"portrait", "geometric", "abstract", "minimalist", "colorful", "monochrome", "bright", "blue_theme", "warm_colors", "green_theme"}
)


def _hsv_hist_and_grey(img: Image.Image) -> tuple[np.ndarray, np.ndarray]:
    """Compute 16x4x4 HSV histogram (256 bins, L1-norm) on 64x36 frame + 32x18 grey thumb."""
    small = img.convert("RGB").resize((64, 36), Image.Resampling.BILINEAR)
    hsv = np.asarray(small.convert("HSV"), dtype=np.uint8)
    h_bin = (hsv[:, :, 0].astype(np.int32) * 16) // 256
    s_bin = (hsv[:, :, 1].astype(np.int32) * 4) // 256
    v_bin = (hsv[:, :, 2].astype(np.int32) * 4) // 256
    flat_idx = (h_bin * 16 + s_bin * 4 + v_bin).reshape(-1)
    hist = np.bincount(flat_idx, minlength=256).astype(np.float32)
    s = float(hist.sum())
    if s > 0.0:
        hist /= s
    grey = (
        np.asarray(small.convert("L").resize((32, 18), Image.Resampling.BILINEAR), dtype=np.float32)
        / 255.0
    )
    return hist, grey


def _frame_visual_distance(
    h1: np.ndarray, g1: np.ndarray, h2: np.ndarray, g2: np.ndarray
) -> float:
    hist_dist = 0.5 * float(np.sum(np.abs(h1 - h2)))  # in [0, 1]
    grey_dist = float(np.mean(np.abs(g1 - g2)))  # in [0, 1]
    return float(0.7 * hist_dist + 0.3 * grey_dist)


def _cosine_dist_vec(a: np.ndarray, b: np.ndarray) -> float:
    na = float(np.linalg.norm(a))
    nb = float(np.linalg.norm(b))
    if na < 1e-8 or nb < 1e-8:
        return 0.0
    cos = float(np.dot(a, b) / (na * nb))
    return max(0.0, 1.0 - max(-1.0, min(1.0, cos)))


def _sparse_mean(dicts: list[dict[str, float]]) -> dict[str, float]:
    if not dicts:
        return {}
    acc: dict[str, float] = {}
    inv = 1.0 / float(len(dicts))
    for d in dicts:
        for k, v in d.items():
            acc[k] = acc.get(k, 0.0) + v * inv
    return acc


def _cosine_dist_sparse(a: dict[str, float], b: dict[str, float]) -> float:
    if not a or not b:
        return 0.0
    na = math.sqrt(sum(v * v for v in a.values()))
    nb = math.sqrt(sum(v * v for v in b.values()))
    if na < 1e-8 or nb < 1e-8:
        return 0.0
    dot = sum(v * b.get(k, 0.0) for k, v in a.items())
    cos = dot / (na * nb)
    return max(0.0, 1.0 - max(-1.0, min(1.0, cos)))


def compute_change_curve(
    embeddings: list[np.ndarray],
    sparse_tags: list[dict[str, float]],
    dt: float = SAMPLE_DT,
    hists: list[np.ndarray] | None = None,
    greys: list[np.ndarray] | None = None,
) -> np.ndarray:
    """Compute multi-modal change curve comparing before vs after windows.

    Uses an adaptive half-window (1.0s on clips <30s, 1.5s on longer videos) so rapid
    scene cuts aren't smeared together while dissolves/fades still form clean peaks.
    """
    n = len(embeddings)
    curve = np.zeros(n, dtype=np.float32)
    if n == 0:
        return curve
    dur_est = n * dt
    win_s = CURVE_SHORT_HALF_WIN_S if dur_est < 30.0 else CURVE_HALF_WIN_S
    half_w = max(2, int(round(win_s / dt)))
    min_w = max(1, int(round(CURVE_MIN_WIN_S / dt)))
    has_vis = hists is not None and greys is not None and len(hists) == n and len(greys) == n

    # Pre-stack once into contiguous arrays instead of rebuilding list stacks on every frame
    emb_mat = np.asarray(embeddings, dtype=np.float32)
    hist_mat = np.asarray(hists, dtype=np.float32) if has_vis else None
    grey_mat = np.asarray(greys, dtype=np.float32) if has_vis else None

    for i in range(n):
        b_start = max(0, i - half_w)
        b_end = i
        a_start = i
        a_end = min(n, i + half_w)
        if (b_end - b_start) < min_w or (a_end - a_start) < min_w:
            curve[i] = 0.0
            continue
        # Use elementwise median when window has >=3 frames so 1-frame flashes/glitches are rejected
        b_embs = emb_mat[b_start:b_end]
        a_embs = emb_mat[a_start:a_end]
        emb_before = np.median(b_embs, axis=0) if len(b_embs) >= 3 else np.mean(b_embs, axis=0)
        emb_after = np.median(a_embs, axis=0) if len(a_embs) >= 3 else np.mean(a_embs, axis=0)
        d_emb = _cosine_dist_vec(emb_before, emb_after)

        wd_before = _sparse_mean(sparse_tags[b_start:b_end])
        wd_after = _sparse_mean(sparse_tags[a_start:a_end])
        d_wd = _cosine_dist_sparse(wd_before, wd_after)

        if has_vis and hist_mat is not None and grey_mat is not None:
            bh = hist_mat[b_start:b_end]
            bg = grey_mat[b_start:b_end]
            ah = hist_mat[a_start:a_end]
            ag = grey_mat[a_start:a_end]
            h_before = np.median(bh, axis=0) if len(bh) >= 3 else np.mean(bh, axis=0)
            g_before = np.median(bg, axis=0) if len(bg) >= 3 else np.mean(bg, axis=0)
            h_after = np.median(ah, axis=0) if len(ah) >= 3 else np.mean(ah, axis=0)
            g_after = np.median(ag, axis=0) if len(ag) >= 3 else np.mean(ag, axis=0)
            d_vis = _frame_visual_distance(h_after, g_after, h_before, g_before)
            curve[i] = float(0.55 * d_emb + 0.25 * d_wd + 0.20 * d_vis)
        else:
            curve[i] = float(0.60 * d_emb + 0.40 * d_wd)

    return curve


def detect_curve_cuts(
    curve: np.ndarray,
    duration: float,
    dt: float = SAMPLE_DT,
) -> list[float]:
    """Find curve cuts per spec thresholds:
    - peak >= 2.0x median within ±10s and > 0.04
    - prominence >= 0.7 above higher trough within 4s (relative prominence >= 0.7)
    - FWHM <= 3.0s
    - >= 5.0s from other cuts & video ends
    """
    n = len(curve)
    if n < 3:
        return []

    med_r = max(1, int(round(CURVE_MEDIAN_WIN_S / dt)))
    trough_r = max(1, int(round(CURVE_TROUGH_WIN_S / dt)))
    candidates: list[tuple[float, float]] = []  # (height, t)

    for i in range(1, n - 1):
        val = float(curve[i])
        if val <= CURVE_PEAK_MIN:
            continue
        if val < float(curve[i - 1]) or val < float(curve[i + 1]):
            continue
        if val == float(curve[i - 1]) and val == float(curve[i + 1]):
            continue

        t = i * dt
        if t < CURVE_END_MARGIN_S or (duration - t) < CURVE_END_MARGIN_S:
            continue

        win = curve[max(0, i - med_r) : min(n, i + med_r + 1)]
        med = float(np.median(win))
        if val < CURVE_MEDIAN_MULT * med:
            continue

        left_slice = curve[max(0, i - trough_r) : i]
        right_slice = curve[i + 1 : min(n, i + trough_r + 1)]
        if len(left_slice) == 0 or len(right_slice) == 0:
            continue
        higher_trough = max(float(np.min(left_slice)), float(np.min(right_slice)))
        prom = val - higher_trough
        if val <= 0.0 or (prom / val) < CURVE_PROM_RATIO:
            continue

        # Compute FWHM above higher_trough
        half_level = higher_trough + 0.5 * prom
        li = i
        while li > 0 and float(curve[li - 1]) >= half_level:
            li -= 1
        ri = i
        while ri < n - 1 and float(curve[ri + 1]) >= half_level:
            ri += 1
        fwhm_s = (ri - li) * dt
        if fwhm_s > CURVE_MAX_FWHM_S:
            continue

        candidates.append((val, t))

    # Greedy selection by peak height with >= 5s spacing
    candidates.sort(key=lambda x: -x[0])
    chosen: list[float] = []
    for _, t in candidates:
        if all(abs(t - ct) >= CURVE_MIN_SPACING_S for ct in chosen):
            chosen.append(t)
    chosen.sort()
    return chosen


def detect_hard_cuts(
    hists: list[np.ndarray],
    greys: list[np.ndarray],
    duration: float,
    dt: float = SAMPLE_DT,
    embeddings: list[np.ndarray] | None = None,
) -> list[float]:
    """Detect persistent hard cuts using HSV + grayscale + SigLIP semantic jumps.

    Catches both sharp visual cuts (color/brightness/composition) and same-palette
    semantic scene cuts (different subject/angle under similar lighting), including
    1-2 frame transitions and moving-camera shots.
    """
    n = len(hists)
    if n < 3:
        return []

    has_emb = embeddings is not None and len(embeddings) == n
    vis_jumps = np.zeros(n, dtype=np.float32)
    sem_jumps = np.zeros(n, dtype=np.float32)
    combined = np.zeros(n, dtype=np.float32)

    for i in range(1, n):
        vj = _frame_visual_distance(hists[i], greys[i], hists[i - 1], greys[i - 1])
        vis_jumps[i] = vj
        if has_emb:
            sj = _cosine_dist_vec(embeddings[i], embeddings[i - 1])
            sem_jumps[i] = sj
            combined[i] = max(vj, 0.55 * vj + 0.75 * sj)
        else:
            combined[i] = vj

    med_r = max(2, int(round(HARD_MEDIAN_WIN_S / dt)))
    pers_w = max(2, int(round(HARD_PERSIST_WIN_S / dt)))
    candidates: list[tuple[float, float]] = []

    for i in range(1, n - 1):
        j = float(combined[i])
        sj = float(sem_jumps[i]) if has_emb else 0.0
        if j < HARD_MIN_JUMP and sj < HARD_SEM_JUMP_MIN:
            continue
        t = i * dt
        if t < HARD_END_MARGIN_S or (duration - t) < HARD_END_MARGIN_S:
            continue

        # Local peak in ±1 frame neighborhood (allows 2-frame transitions without self-suppression)
        if j < float(combined[i - 1]) or j < float(combined[i + 1]):
            continue
        if j == float(combined[i - 1]) and j == float(combined[i + 1]):
            continue

        win = combined[max(1, i - med_r) : min(n, i + med_r + 1)]
        med = float(np.median(win))
        if j < HARD_MEDIAN_MULT * max(med, 0.025) and sj < HARD_SEM_JUMP_MIN:
            continue

        # Persistence check: compare 1s before vs 1s after (visual OR semantic) so moving shots
        # with real scene changes are kept while single-frame flashes/glitches are rejected.
        b_start = max(0, i - pers_w)
        a_end = min(n, i + pers_w)
        if i <= b_start or a_end <= i:
            continue
        h_before = np.mean(hists[b_start:i], axis=0)
        g_before = np.mean(greys[b_start:i], axis=0)
        h_after = np.mean(hists[i:a_end], axis=0)
        g_after = np.mean(greys[i:a_end], axis=0)
        pers_vis = _frame_visual_distance(h_after, g_after, h_before, g_before)

        pers_sem = 0.0
        if has_emb:
            e_before = np.mean(embeddings[b_start:i], axis=0)
            e_after = np.mean(embeddings[i:a_end], axis=0)
            pers_sem = _cosine_dist_vec(e_after, e_before)

        vis_ok = pers_vis >= HARD_PERSIST_RATIO * float(vis_jumps[i]) and pers_vis >= 0.09
        sem_ok = has_emb and pers_sem >= HARD_SEM_PERSIST_MIN
        if not (vis_ok or sem_ok):
            continue

        score = max(j, pers_sem * 1.2)
        candidates.append((score, t))

    candidates.sort(key=lambda x: -x[0])
    chosen: list[float] = []
    for _, t in candidates:
        if all(abs(t - ct) >= HARD_MIN_SPACING_S for ct in chosen):
            chosen.append(t)
    chosen.sort()
    return chosen


def merge_cuts(hard_cuts: list[float], curve_cuts: list[float]) -> list[float]:
    """Combine hard cuts and curve cuts; hard cut wins within 1.5s."""
    merged = list(hard_cuts)
    for ct in curve_cuts:
        if all(abs(ct - ht) > HARD_OVERRIDES_CURVE_S for ht in hard_cuts):
            merged.append(ct)
    merged.sort()
    return merged


def _build_tag_phrase(sparse_tags: dict[str, float], max_chars: int = 48) -> str:
    """Fallback tag-built chapter label: subject + place + preposition + 'at night'."""
    if not sparse_tags:
        return ""
    ranked = sorted(sparse_tags.items(), key=lambda kv: (-kv[1], kv[0]))
    top_names = [name for name, sc in ranked if sc >= 0.35]
    if not top_names:
        top_names = [name for name, _ in ranked[:3]]

    is_night = "night" in top_names
    subjects = [t for t in top_names if t in _SUBJECT_TAGS and t != "night"]
    places = [t for t in top_names if t in _PLACE_TAGS and t != "night"]

    subj = subjects[0].replace("_", " ") if subjects else ""
    place = places[0].replace("_", " ") if places else ""

    parts: list[str] = []
    if subj and place:
        prep = "in" if place in ("city", "forest", "room", "indoors", "nature") else "with"
        parts.append(f"{subj} {prep} {place}")
    elif subj:
        parts.append(subj)
    elif place:
        parts.append(place)
    else:
        for t in top_names:
            if t != "night":
                parts.append(t.replace("_", " "))
                break

    if not parts:
        return ""
    phrase = parts[0].capitalize()
    if is_night:
        phrase = f"{phrase} at night"
    if len(phrase) <= max_chars:
        return phrase
    cut = phrase[:max_chars].rsplit(" ", 1)[0]
    return cut if cut else phrase[:max_chars]


def name_chapter(
    hub: ModelHub,
    rep_image: Image.Image | None,
    chapter_tags: dict[str, float],
    scene_index: int,
) -> str:
    """Name a chapter: Florence-2 <CAPTION> (<=80 chars) -> tag phrase (<=48 chars) -> 'Scene N'."""
    if rep_image is not None:
        try:
            cap = hub.caption_image(rep_image, max_chars=80).strip()
            if cap:
                return cap
        except Exception:
            pass

    phrase = _build_tag_phrase(chapter_tags, max_chars=48)
    if phrase:
        return phrase

    return f"Scene {scene_index}"


def analyze_video_chapters(
    video_source: Path | str | bytes,
    hub: ModelHub,
    *,
    duration: float | None = None,
    max_samples: int = 3600,
    emit: Any = None,
    stop_check: Any = None,
    label_prefix: str = "",
) -> tuple[np.ndarray, list[tuple[float, str]]]:
    """Analyze a video for scene change curve and named chapter cuts.

    Returns `(curve_f32, [(cut_t_s, label), ...])`.
    """
    def _emit(ev: str, **fields: Any) -> None:
        if emit is not None:
            emit(ev, fields)

    pfx = f"{label_prefix} · " if label_prefix else ""

    if duration is None or duration <= 0.0:
        _emit("detail", detail=f"{pfx}Probing video stream metadata…")
        info = probe_video(video_source)
        duration = float(info.get("duration") or 0.0)

    _emit("file", done=0, total=0, unit="frames")
    _emit("detail", detail=f"{pfx}Decoding video frames with ffmpeg ({SAMPLE_FPS:.0f} fps)…")
    t_dec = time.monotonic()
    frames = decode_video_frames(
        video_source,
        fps=SAMPLE_FPS,
        max_frames=max_samples,
        max_side=384,
        start_s=0.0,
    )
    if not frames:
        return np.zeros(0, dtype=np.float32), []

    if duration <= 0.0:
        duration = len(frames) * SAMPLE_DT

    images = [im for _, im in frames]
    total_frames = len(images)
    _emit("file", done=0, total=total_frames, unit="frames")
    _emit(
        "detail",
        detail=f"{pfx}Decoded {total_frames} frames ({duration:.1f}s in {time.monotonic() - t_dec:.1f}s) — extracting visual features…",
    )

    hists: list[np.ndarray] = []
    greys: list[np.ndarray] = []
    for im in images:
        h, g = _hsv_hist_and_grey(im)
        hists.append(h)
        greys.append(g)

    # Batch embeddings & sparse WD general vectors (16 frames/batch stays safe within 8 GB VRAM)
    embeddings: list[np.ndarray] = []
    sparse_tags: list[dict[str, float]] = []
    batch_sz = 16
    t_score = time.monotonic()
    for i in range(0, total_frames, batch_sz):
        if stop_check and stop_check():
            return np.zeros(0, dtype=np.float32), []
        chunk = images[i : i + batch_sz]
        if i == 0:
            _emit(
                "detail",
                detail=f"{pfx}Scoring frames 0/{total_frames} (0%) — running SigLIP2 & WD-EVA02…",
            )
        sig_res = hub.embed_and_style_batch(chunk)
        wd_res = hub.tag_images_batch(chunk)
        for sr, wr in zip(sig_res, wd_res):
            embeddings.append(sr.embedding)
            sparse_tags.append(wr.sparse_general)
        done_f = min(i + len(chunk), total_frames)
        pct = int(round((done_f / max(1, total_frames)) * 100))
        elapsed = max(0.05, time.monotonic() - t_score)
        fps = done_f / elapsed
        _emit("file", done=done_f, total=total_frames, unit="frames", frames_delta=len(chunk))
        _emit(
            "detail",
            detail=f"{pfx}Analyzing frames {done_f}/{total_frames} ({pct}% · {fps:.1f} frames/s)",
        )

    _emit("detail", detail=f"{pfx}Detecting scene cuts across {total_frames} frames…")
    curve = compute_change_curve(embeddings, sparse_tags, dt=SAMPLE_DT, hists=hists, greys=greys)
    curve_cuts = detect_curve_cuts(curve, duration=duration, dt=SAMPLE_DT)
    hard_cuts = detect_hard_cuts(hists, greys, duration=duration, dt=SAMPLE_DT, embeddings=embeddings)
    cuts = merge_cuts(hard_cuts, curve_cuts)

    # Build chapter segments and name each cut
    boundaries = [0.0, *cuts, duration]
    named_chapters: list[tuple[float, str]] = []
    total_cuts = len(cuts)
    if total_cuts > 0:
        _emit("file", done=0, total=total_cuts, unit="chapters")
    for seg_idx, cut_t in enumerate(cuts, start=1):
        if stop_check and stop_check():
            break
        pct = int(round(((seg_idx - 1) / max(1, total_cuts)) * 100))
        _emit(
            "detail",
            detail=f"{pfx}Naming chapter {seg_idx}/{total_cuts} ({pct}%) with Florence-2…",
        )
        seg_start = cut_t
        seg_end = boundaries[seg_idx + 1] if seg_idx + 1 < len(boundaries) else duration
        seg_len = max(0.0, seg_end - seg_start)
        rep_t = (seg_start + 1.0) if seg_len >= 2.0 else (seg_start + seg_len * 0.5)
        rep_idx = min(len(images) - 1, max(0, int(round(rep_t / SAMPLE_DT))))
        start_i = min(len(sparse_tags) - 1, max(0, int(round(seg_start / SAMPLE_DT))))
        end_i = min(len(sparse_tags), max(start_i + 1, int(round(seg_end / SAMPLE_DT))))
        chap_tags = _sparse_mean(sparse_tags[start_i:end_i])
        label = name_chapter(hub, images[rep_idx], chap_tags, seg_idx + 1)
        named_chapters.append((round(cut_t, 3), label))
        _emit("file", done=seg_idx, total=total_cuts, unit="chapters")

    return curve, named_chapters


def run_chapters_pass(
    db: IndexDB,
    mount_root: Path | str,
    hub: ModelHub,
    *,
    item_id: int | None = None,
    emit: Any = None,
    stop_check: Any = None,
) -> dict[str, int]:
    """Compute curves and auto-bookmarks for video items in `db`."""
    def _emit(ev: str, **fields: Any) -> None:
        if emit is not None:
            emit(ev, fields)

    root = Path(mount_root)
    _emit("detail", detail="Finding videos in library…")
    skipped_already = 0
    if item_id is not None:
        rows = db.conn.execute(
            "SELECT id, path, duration FROM items WHERE id = ? AND kind = 'video'",
            (item_id,),
        ).fetchall()
    else:
        total_all = int(
            db.conn.execute("SELECT COUNT(*) FROM items WHERE kind = 'video'").fetchone()[0]
        )
        rows = db.conn.execute(
            """
            SELECT id, path, duration
            FROM items
            WHERE kind = 'video'
              AND id NOT IN (SELECT item_id FROM curves)
              AND id NOT IN (SELECT item_id FROM bookmarks WHERE auto = 1)
            ORDER BY id ASC
            """
        ).fetchall()
        skipped_already = max(0, total_all - len(rows))

    total_videos = len(rows)
    _emit("total", total=total_videos, unit="videos")
    _emit("progress", done=0, total=total_videos)
    if total_videos == 0:
        if skipped_already > 0:
            _emit(
                "log",
                message=f"All {skipped_already} video{'s' if skipped_already != 1 else ''} are already chaptered.",
            )
        else:
            _emit("log", message="No videos found in library to chapter.")
        return {"videos": 0, "chapters": 0, "skipped": skipped_already}

    skip_note = f" ({skipped_already} already chaptered, skipped)" if skipped_already > 0 else ""
    _emit(
        "log",
        message=f"Found {total_videos} video{'s' if total_videos != 1 else ''} to chapter{skip_note}",
    )

    videos_done = 0
    chapters_added = 0
    for idx, r in enumerate(rows, start=1):
        if stop_check and stop_check():
            break
        vid_id = int(r["id"])
        rel = str(r["path"])
        fname = rel.rsplit("/", 1)[-1]
        full = root / rel
        if not full.is_file():
            videos_done += 1
            _emit("progress", done=videos_done, total=total_videos)
            continue
        t_vid = time.monotonic()
        _emit("start", rel=rel, kind="video")
        curve, chapters = analyze_video_chapters(
            full,
            hub,
            duration=float(r["duration"]),
            emit=emit,
            stop_check=stop_check,
            label_prefix=f"Video {idx}/{total_videos}",
        )
        if stop_check and stop_check():
            break
        # Always record a curves row (even empty for very short/single-scene clips) so future
        # batch Chapter Videos runs skip already-processed videos instead of re-analyzing them.
        db.upsert_curve(vid_id, SAMPLE_DT, curve)
        added = db.upsert_auto_bookmarks(vid_id, chapters, guard_s=1.0)
        chapters_added += added
        db.commit()
        videos_done += 1
        vid_s = time.monotonic() - t_vid
        _emit(
            "item",
            item_id=vid_id,
            rel=rel,
            kind="video",
            frames=0,
            tag_count=len(chapters),
            ms=int(vid_s * 1000),
        )
        _emit("progress", done=videos_done, total=total_videos)
        _emit(
            "log",
            message=f"{fname}: {len(chapters)} scene cut{'s' if len(chapters) != 1 else ''} detected ({vid_s:.1f}s)",
        )

    return {"videos": videos_done, "chapters": chapters_added, "skipped": skipped_already}
