"""Unified tagging pipeline with swappable I/O edges (MountSource vs MemorySource)."""

from __future__ import annotations

from concurrent.futures import ThreadPoolExecutor
import ctypes
import math
import os
import queue
import sys
import threading
import time
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any, Callable

import numpy as np
from PIL import Image

from .chapters import run_chapters_pass
from .config import (
    DB_BATCH_SIZE,
    GPU_BATCH_FRAME_BUDGET,
    GPU_BATCH_SIZE,
    GPU_TURN_MUTEX_NAME,
    NATIVE_VIDEO_PREVIEW_EXTS,
    PREP_WORKERS,
    READ_AHEAD_QUEUE,
    VIDEO_DENSE_INTERVAL_S,
    VIDEO_DENSE_MAX_FRAMES,
    VIDEO_DUP_INTERVAL_S,
    VIDEO_DUP_MAX_FRAMES,
    VIDEO_DUP_START_S,
    VIDEO_FPS,
    VIDEO_MAX_FRAMES,
    VIDEO_MAX_SIDE,
    classify_media_ext,
    is_reserved_rel,
    normalize_rel,
)
from .db import IndexDB
from .dupes import compute_phash64, run_dupes_pass
from .fingerprint import compute_fingerprint
from .given import load_given_from_mount, persist_given
from .media import (
    decode_animated_image_frames,
    decode_image,
    generate_hover_preview,
    hash_bytes,
    hash_file,
    iter_video_frames,
    make_thumbnail_bytes,
    probe_video,
    write_thumbnail,
)
from .models import ModelHub
from .sealed import seal_lbt, verify_and_import_lbt

_RATING_SEVERITY = {
    "general": 0,
    "sensitive": 1,
    "questionable": 2,
    "explicit": 3,
}

EventCallback = Callable[[str, dict[str, Any]], None]
StopCheck = Callable[[], bool]


class GpuTurnLock:
    """Cross-process GPU turn mutex (`Local\\LockedBooruGpuTurn` on Windows)."""

    def __init__(
        self,
        name: str = GPU_TURN_MUTEX_NAME,
        on_wait: Callable[[float], None] | None = None,
        stop_check: StopCheck | None = None,
    ) -> None:
        self.name = name
        self.on_wait = on_wait
        self.stop_check = stop_check
        self._handle: int | None = None
        self._acquired = False
        self._fallback_lock = threading.Lock()

    def acquire(self) -> bool:
        if sys.platform != "win32":
            self._fallback_lock.acquire()
            self._acquired = True
            return True

        kernel32 = ctypes.windll.kernel32
        kernel32.CreateMutexW.argtypes = [ctypes.c_void_p, ctypes.c_bool, ctypes.c_wchar_p]
        kernel32.CreateMutexW.restype = ctypes.c_void_p
        kernel32.WaitForSingleObject.argtypes = [ctypes.c_void_p, ctypes.c_uint32]
        kernel32.WaitForSingleObject.restype = ctypes.c_uint32

        handle = kernel32.CreateMutexW(None, False, self.name)
        if not handle:
            return True
        self._handle = int(handle)

        WAIT_OBJECT_0 = 0x00000000
        WAIT_ABANDONED = 0x00000080
        WAIT_TIMEOUT = 0x00000102

        t0 = time.monotonic()
        last_emit = 0.0
        while True:
            res = kernel32.WaitForSingleObject(ctypes.c_void_p(self._handle), 200)
            if res in (WAIT_OBJECT_0, WAIT_ABANDONED):
                self._acquired = True
                return True
            if res == WAIT_TIMEOUT:
                elapsed = time.monotonic() - t0
                if elapsed >= 1.0 and (elapsed - last_emit) >= 1.0:
                    last_emit = elapsed
                    if self.on_wait is not None:
                        self.on_wait(round(elapsed, 2))
                if self.stop_check and self.stop_check():
                    self._close_handle()
                    return False
                continue
            # Unexpected failure — proceed rather than hanging forever
            self._close_handle()
            return True

    def _close_handle(self) -> None:
        if self._handle is not None and sys.platform == "win32":
            kernel32 = ctypes.windll.kernel32
            kernel32.CloseHandle.argtypes = [ctypes.c_void_p]
            kernel32.CloseHandle(ctypes.c_void_p(self._handle))
            self._handle = None

    def release(self) -> None:
        if sys.platform != "win32":
            if self._acquired:
                self._fallback_lock.release()
                self._acquired = False
            return
        if self._handle is not None:
            if self._acquired:
                kernel32 = ctypes.windll.kernel32
                kernel32.ReleaseMutex.argtypes = [ctypes.c_void_p]
                kernel32.ReleaseMutex(ctypes.c_void_p(self._handle))
                self._acquired = False
            self._close_handle()

    def __enter__(self) -> "GpuTurnLock":
        self.acquire()
        return self

    def __exit__(self, exc_type, exc, tb) -> None:
        self.release()


@dataclass
class PreparedMedia:
    rel: str
    kind: str  # 'image' | 'video'
    sha256: str
    md5: str
    sha512: str
    size: int
    mtime: float
    width: int
    height: int
    duration: float
    lossless: bool
    animated: bool
    frames: list[tuple[float, Image.Image]]  # 1 frame for static image; N frames for video
    phash: int | None = None
    vhash: list[tuple[int, float, int]] = field(default_factory=list)
    vdense: list[tuple[int, float, int]] = field(default_factory=list)
    given: Any = None
    full_path: Path | None = None
    thumb_bytes: bytes | None = None
    error: str | None = None
    prep_ms: int = 0


def prepare_media_from_bytes(
    rel: str,
    data: bytes,
    *,
    given: Any = None,
    mtime: float = 0.0,
) -> PreparedMedia:
    """Decode and hash media purely in RAM (MemorySource edge for add mode)."""
    t0 = time.monotonic()
    norm_rel = normalize_rel(rel)
    kind = classify_media_ext(norm_rel)
    if kind is None:
        raise ValueError(f"unsupported media type: {norm_rel}")

    sha256, md5, sha512 = hash_bytes(data)
    size = len(data)
    return _decode_prepared(
        source=data,
        rel=norm_rel,
        kind=kind,
        sha256=sha256,
        md5=md5,
        sha512=sha512,
        size=size,
        mtime=mtime,
        given=given,
        full_path=None,
        t0=t0,
    )


def prepare_media_from_mount(
    mount_root: Path | str,
    rel: str,
) -> PreparedMedia:
    """Decode and hash media from the mounted container (MountSource edge)."""
    t0 = time.monotonic()
    root = Path(mount_root)
    norm_rel = normalize_rel(rel)
    full = root / norm_rel
    kind = classify_media_ext(norm_rel)
    if kind is None:
        raise ValueError(f"unsupported media type: {norm_rel}")

    st = full.stat()
    sha256, md5, sha512, size = hash_file(full)
    given = load_given_from_mount(root, sha256)
    return _decode_prepared(
        source=full,
        rel=norm_rel,
        kind=kind,
        sha256=sha256,
        md5=md5,
        sha512=sha512,
        size=size,
        mtime=float(st.st_mtime),
        given=given,
        full_path=full,
        t0=t0,
    )


def _decode_prepared(
    *,
    source: Path | bytes,
    rel: str,
    kind: str,
    sha256: str,
    md5: str,
    sha512: str,
    size: int,
    mtime: float,
    given: Any,
    full_path: Path | None,
    t0: float,
) -> PreparedMedia:
    if kind == "image":
        img, meta = decode_image(source, path_hint=rel)
        phash = compute_phash64(img)
        duration = 0.0
        frames: list[tuple[float, Image.Image]] = [(0.0, img)]
        if meta["animated"]:
            anim_frames, anim_dur = decode_animated_image_frames(
                source, max_frames=VIDEO_MAX_FRAMES, max_side=VIDEO_MAX_SIDE
            )
            if anim_frames:
                frames = anim_frames
                duration = anim_dur
        thumb_bytes = make_thumbnail_bytes(frames[0][1]) if frames else None
        return PreparedMedia(
            rel=rel,
            kind="image",
            sha256=sha256,
            md5=md5,
            sha512=sha512,
            size=size,
            mtime=mtime,
            width=int(meta["width"]),
            height=int(meta["height"]),
            duration=duration,
            lossless=bool(meta["lossless"]),
            animated=bool(meta["animated"]),
            frames=frames,
            phash=phash,
            given=given,
            full_path=full_path,
            thumb_bytes=thumb_bytes,
            prep_ms=int((time.monotonic() - t0) * 1000),
        )

    # Video: SINGLE-PASS ffmpeg decode for BOTH tagging frames (0..VIDEO_MAX_FRAMES-1)
    # AND dense/sparse perceptual video hashes (vdense / vhash) — eliminates duplicate ffmpeg spawns!
    info = probe_video(source)
    duration = float(info["duration"])
    max_dense = VIDEO_DENSE_MAX_FRAMES
    if duration > 0.0:
        max_dense = min(max_dense, max(1, int(math.ceil(duration)) + 1))
    total_decode_limit = max(VIDEO_MAX_FRAMES, max_dense)

    frames: list[tuple[float, Image.Image]] = []
    vdense: list[tuple[int, float, int]] = []
    for idx, (t_sec, rgb) in enumerate(
        iter_video_frames(
            source,
            fps=VIDEO_FPS,
            max_frames=total_decode_limit,
            max_side=VIDEO_MAX_SIDE,
            start_s=0.0,
        )
    ):
        if idx < max_dense:
            vdense.append((idx, round(t_sec, 3), compute_phash64(rgb)))
        if len(frames) < VIDEO_MAX_FRAMES:
            frames.append((t_sec, rgb))

    if not frames:
        raise RuntimeError("video produced zero decodable frames")
    width = int(info["width"]) or frames[0][1].width
    height = int(info["height"]) or frames[0][1].height
    if duration <= 0.0:
        duration = max(len(vdense), len(frames)) / max(VIDEO_FPS, 1e-6)

    vhash: list[tuple[int, float, int]] = []
    if vdense:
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

    thumb_bytes = make_thumbnail_bytes(frames[0][1])
    return PreparedMedia(
        rel=rel,
        kind="video",
        sha256=sha256,
        md5=md5,
        sha512=sha512,
        size=size,
        mtime=mtime,
        width=width,
        height=height,
        duration=round(duration, 3),
        lossless=False,
        animated=True,
        frames=frames,
        vhash=vhash,
        vdense=vdense,
        given=given,
        full_path=full_path,
        thumb_bytes=thumb_bytes,
        prep_ms=int((time.monotonic() - t0) * 1000),
    )


def score_prepared_batch(
    items: list[PreparedMedia],
    hub: ModelHub,
) -> list[dict[str, Any]]:
    """Run batched WD + SigLIP inference across prepared items, returning canonical item dicts.

    Produces identical outputs whether items came from MountSource or MemorySource!
    """
    if not items:
        return []

    flat_images: list[Image.Image] = []
    spans: list[tuple[int, int]] = []
    for item in items:
        start = len(flat_images)
        for _, im in item.frames:
            flat_images.append(im)
        spans.append((start, len(flat_images)))

    wd_all = hub.tag_images_batch(flat_images)
    sig_all = hub.embed_and_style_batch(flat_images)

    payloads: list[dict[str, Any]] = []
    for item, (start, end) in zip(items, spans):
        wds = wd_all[start:end]
        sigs = sig_all[start:end]

        # Aggregate tags across frames (max score per tag)
        agg_tags: dict[str, tuple[str, float]] = {}
        best_rating = "general"
        best_sev = -1
        for wr in wds:
            sev = _RATING_SEVERITY.get(wr.rating, 0)
            if sev > best_sev:
                best_sev = sev
                best_rating = wr.rating
            for name, cat, score in wr.tags:
                prev = agg_tags.get(name)
                if prev is None or score > prev[1]:
                    agg_tags[name] = (cat, score)

        tags_list = [
            [name, cat, round(float(score), 4), "wd"]
            for name, (cat, score) in sorted(agg_tags.items(), key=lambda kv: (-kv[1][1], kv[0]))
        ]

        # Aggregate SigLIP style (sum scores across frames) & normalized mean embedding
        style_totals = {"photo": 0.0, "2d": 0.0, "3d": 0.0}
        embs = []
        for sr in sigs:
            for k in style_totals:
                style_totals[k] += float(sr.style_scores.get(k, 0.0))
            embs.append(sr.embedding)
        media_style = max(style_totals.items(), key=lambda kv: kv[1])[0]
        mean_emb = np.mean(embs, axis=0).astype(np.float32)
        enorm = float(np.linalg.norm(mean_emb))
        if enorm > 1e-8:
            mean_emb = mean_emb / enorm

        frames_payload: list[dict[str, Any]] = []
        if item.kind == "video" or item.animated:
            for idx, ((t_sec, _), wr) in enumerate(zip(item.frames, wds)):
                frames_payload.append(
                    {
                        "idx": idx,
                        "t": round(float(t_sec), 3),
                        "tags": [[n, c, round(float(sc), 4)] for n, c, sc in wr.tags],
                    }
                )

        payload: dict[str, Any] = {
            "sha256": item.sha256,
            "md5": item.md5,
            "sha512": item.sha512,
            "kind": item.kind,
            "media": media_style,
            "rating": best_rating,
            "width": item.width,
            "height": item.height,
            "duration": round(float(item.duration), 3),
            "size": item.size,
            "lossless": item.lossless,
            "animated": item.animated,
            "tags": tags_list,
            "emb": [round(float(v), 6) for v in mean_emb.tolist()],
        }
        if item.phash is not None:
            payload["phash"] = int(item.phash)
        if item.vhash:
            payload["vhash"] = [[idx, round(t, 3), int(h)] for idx, t, h in item.vhash]
        if item.vdense:
            payload["vdense"] = [[idx, round(t, 3), int(h)] for idx, t, h in item.vdense]
        if frames_payload:
            payload["frames"] = frames_payload
            payload["timeline_fps"] = VIDEO_FPS

        payloads.append(payload)

    return payloads


def persist_scored_item_to_mount(
    db: IndexDB,
    mount_root: Path,
    prep: PreparedMedia,
    payload: dict[str, Any],
) -> int:
    """Write scored item + hashes + tags + frames + phash/vhash/emb + thumb/preview to mount."""
    item_id = db.upsert_item(
        sha256=prep.sha256,
        path=prep.rel,
        kind=payload["kind"],
        media=payload["media"],
        rating=payload["rating"],
        width=payload["width"],
        height=payload["height"],
        duration=payload["duration"],
        size=prep.size,
        mtime=prep.mtime,
    )
    db.upsert_item_hashes(prep.sha256, prep.md5, prep.sha512)
    db.upsert_item_tags(
        item_id,
        [(t[0], t[1], float(t[2]), t[3]) for t in payload["tags"]],
        replace_source="wd",
    )

    if payload.get("frames"):
        frames_data = [
            (
                int(f["idx"]),
                float(f["t"]),
                [(ft[0], ft[1], float(ft[2])) for ft in f["tags"]],
            )
            for f in payload["frames"]
        ]
        db.upsert_frames_and_timeline(
            item_id, float(payload.get("timeline_fps", VIDEO_FPS)), frames_data
        )

    if payload.get("phash") is not None:
        db.upsert_phash(
            item_id,
            int(payload["phash"]),
            int(payload["width"]),
            int(payload["height"]),
            bool(payload["lossless"]),
            prep.size,
        )
    if payload.get("vhash"):
        db.upsert_vhash(
            item_id, [(int(e[0]), float(e[1]), int(e[2])) for e in payload["vhash"]]
        )
    if payload.get("vdense"):
        db.upsert_vdense(
            item_id, [(int(e[0]), float(e[1]), int(e[2])) for e in payload["vdense"]]
        )
    if payload.get("emb"):
        db.upsert_emb(item_id, np.asarray(payload["emb"], dtype=np.float32))

    if prep.given is not None:
        persist_given(db, prep.sha256, item_id, prep.given)

    db.apply_folder_rules_for_item(item_id)

    # Thumbnail directly inside mount (uses precomputed JPEG bytes from producer worker when available)
    if prep.thumb_bytes is not None:
        write_thumbnail(mount_root, prep.sha256, None, precomputed_bytes=prep.thumb_bytes)
    elif prep.frames:
        write_thumbnail(mount_root, prep.sha256, prep.frames[0][1])

    # Browser-native videos (.webm/.mp4/.m4v) and animated images (.gif/.webp) play natively on hover
    # without needing slow CPU transcoding! Only non-native containers (.mkv/.avi/.mov/etc.) need a
    # preview clip, generated asynchronously off the GPU hot path.
    if prep.full_path is not None and prep.kind == "video":
        ext_low = Path(prep.rel).suffix.lower()
        if ext_low not in NATIVE_VIDEO_PREVIEW_EXTS:
            src_p = prep.full_path
            sha = prep.sha256
            threading.Thread(
                target=generate_hover_preview,
                args=(src_p, mount_root, sha),
                daemon=True,
                name="lb-preview",
            ).start()

    return item_id


def tag_bytes_to_sealed(
    rel: str,
    data: bytes,
    key_bytes: bytes,
    hub: ModelHub,
    *,
    given: Any = None,
) -> tuple[bytes, dict[str, Any]]:
    """In-memory add mode: score bytes in RAM and seal into `LBT1` without touching disk."""
    prep = prepare_media_from_bytes(rel, data, given=given)
    payload = score_prepared_batch([prep], hub)[0]
    fp = compute_fingerprint(is_mock=hub.is_mock)
    lbt = seal_lbt(
        sha=prep.sha256,
        size=prep.size,
        fp=fp,
        item=payload,
        key_bytes=key_bytes,
        given=given,
        outcome="item",
    )
    return lbt, payload


def scan_mount_media(mount_root: Path | str) -> list[tuple[str, str, int, float]]:
    """Walk container mount skipping reserved directories using `os.scandir` (zero per-file stat syscalls on Windows).

    Returns sorted `(rel, kind, size, mtime)`.
    """
    root = Path(mount_root)
    results: list[tuple[str, str, int, float]] = []

    def _walk(cur_dir: Path, rel_prefix: str, is_root: bool) -> None:
        subdirs: list[tuple[str, Path]] = []
        files: list[tuple[str, str, int, float]] = []
        try:
            with os.scandir(cur_dir) as it:
                for entry in it:
                    name = entry.name
                    try:
                        if entry.is_dir(follow_symlinks=False):
                            if is_root and name.lower() in (".imagetagger", ".lockedbooru", "bundles"):
                                continue
                            ep = Path(entry.path)
                            if (ep / ".lb-bundle.json").is_file():
                                continue
                            subdirs.append((name, ep))
                            continue
                        if not entry.is_file(follow_symlinks=False):
                            continue
                    except OSError:
                        continue
                    rel = name if not rel_prefix else f"{rel_prefix}/{name}"
                    rel = normalize_rel(rel)
                    if is_reserved_rel(rel):
                        continue
                    kind = classify_media_ext(rel)
                    if kind is None:
                        continue
                    try:
                        st = entry.stat(follow_symlinks=False)
                    except OSError:
                        continue
                    files.append((rel, kind, int(st.st_size), float(st.st_mtime)))
        except OSError:
            return
        files.sort(key=lambda x: x[0])
        results.extend(files)
        subdirs.sort(key=lambda x: x[0])
        for dname, dpath in subdirs:
            sub_prefix = dname if not rel_prefix else f"{rel_prefix}/{dname}"
            _walk(dpath, sub_prefix, False)

    _walk(root, "", True)
    return results


def _drain_pending_pretags(root: Path, db: IndexDB) -> int:
    """Apply any sealed locked-drop pre-tag manifests (.lockedbooru/pending_pretags/*.json)."""
    pt_dir = root / ".lockedbooru" / "pending_pretags"
    if not pt_dir.is_dir():
        return 0
    applied_items = 0
    for mp in sorted(pt_dir.glob("*.json")):
        if not mp.is_file():
            continue
        try:
            data = json.loads(mp.read_text(encoding="utf-8"))
        except Exception:
            try:
                mp.unlink()
            except OSError:
                pass
            continue
        raw_tags = data.get("pre_tags") or []
        shas = data.get("sha256s") or []
        rels = data.get("rel_paths") or []
        if not raw_tags or (not shas and not rels):
            try:
                mp.unlink()
            except OSError:
                pass
            continue
        clean_tags: list[tuple[str, str, float, str]] = []
        for pair in raw_tags:
            if not isinstance(pair, (list, tuple)) or len(pair) < 2:
                continue
            tname = str(pair[0]).strip().lower().replace(" ", "_")
            tcat = str(pair[1]).strip().lower()
            if tcat not in ("general", "character", "copyright", "artist"):
                tcat = "general"
            if tname and len(tname) <= 100:
                clean_tags.append((tname, tcat, 1.0, "manual"))
        if not clean_tags:
            continue

        matched_ids: set[int] = set()
        rem_shas: list[str] = []
        for sha in shas:
            row = db.conn.execute("SELECT id FROM items WHERE sha256 = ?", (str(sha),)).fetchone()
            if row:
                matched_ids.add(int(row[0]))
            else:
                rem_shas.append(str(sha))
        rem_rels: list[str] = []
        for rel in rels:
            row = db.conn.execute("SELECT id FROM items WHERE lower(path) = lower(?)", (str(rel),)).fetchone()
            if row:
                matched_ids.add(int(row[0]))
            else:
                rem_rels.append(str(rel))

        if matched_ids:
            try:
                for iid in matched_ids:
                    db.upsert_item_tags(iid, clean_tags, replace_source=None)
                    applied_items += 1
            except Exception:
                continue

        if not rem_shas and not rem_rels:
            try:
                mp.unlink()
            except OSError:
                pass
        elif len(rem_shas) < len(shas) or len(rem_rels) < len(rels):
            data["sha256s"] = rem_shas
            data["rel_paths"] = rem_rels
            try:
                mp.write_text(json.dumps(data), encoding="utf-8")
            except OSError:
                pass
    return applied_items


def run_mount_tag_job(
    mount_root: Path | str,
    hub: ModelHub,
    *,
    batch_size: int = GPU_BATCH_SIZE,
    pause_s: float = 0.0,
    run_dupes: bool = True,
    run_chapters: bool = False,
    emit: EventCallback | None = None,
    stop_check: StopCheck | None = None,
) -> dict[str, Any]:
    """Run incremental tag job on a mounted container with read-ahead queue and GPU batching."""
    t0 = time.monotonic()
    root = Path(mount_root)
    batch_sz = max(1, int(batch_size))

    def _emit(ev: str, **fields: Any) -> None:
        if emit is not None:
            emit(ev, fields)

    _emit("stage", stage="scan")
    _emit("detail", detail="Scanning vault folders for new or modified media…")
    scanned = scan_mount_media(root)

    summary = {
        "tagged": 0,
        "skipped": 0,
        "unreadable": 0,
        "aside": 0,
        "similar": 0,
        "chapters": 0,
        "videos": 0,
        "frames_scored": 0,
        "hashed": 0,
        "stopped": False,
        "elapsed_s": 0.0,
    }

    with IndexDB.open_mount(root) as db:
        # Step 0: Drain & verify any sealed add-time `.lbt` blobs from `.lockedbooru/addtag/` before GPU tagging!
        addtag_dir = root / ".lockedbooru" / "addtag"
        addtag_key_path = root / ".lockedbooru" / "addtag.key"
        if addtag_dir.is_dir() and addtag_key_path.is_file():
            lbt_files = sorted(addtag_dir.glob("*.lbt"))
            if lbt_files:
                _emit("stage", stage="import_lbt")
                try:
                    key_bytes = addtag_key_path.read_bytes()
                except OSError:
                    key_bytes = b""
                if len(key_bytes) == 32:
                    # Build sha256 -> rel map only for unindexed media files on mount
                    existing_paths = {
                        str(r[0]) for r in db.conn.execute("SELECT path FROM items").fetchall()
                    }
                    known_files: dict[str, str] = {}
                    for rel, _k, _sz, _mt in scanned:
                        if rel in existing_paths:
                            continue
                        try:
                            sha_hex, _, _, _ = hash_file(root / rel)
                            known_files[sha_hex.lower()] = rel
                        except OSError:
                            continue
                    imported_any = False
                    for lbt_p in lbt_files:
                        if stop_check and stop_check():
                            summary["stopped"] = True
                            break
                        try:
                            lbt_raw = lbt_p.read_bytes()
                            ok_imp, info_imp = verify_and_import_lbt(
                                root,
                                lbt_raw,
                                key_bytes,
                                known_files,
                                db=db,
                                is_mock=hub.is_mock,
                            )
                            if ok_imp and isinstance(info_imp, int):
                                imported_any = True
                                summary["tagged"] += 1
                                summary["hashed"] += 1
                                _emit("item", item_id=info_imp, rel=lbt_p.stem, kind="image", frames=1, tag_count=0, ms=1)
                        except Exception:
                            pass
                        # Always remove consumed/rejected .lbt blob so it never re-runs
                        try:
                            lbt_p.unlink()
                        except OSError:
                            pass
                    if imported_any:
                        _drain_pending_pretags(root, db)
                        db.recompute_all_tag_counts()
                        db.commit()

        if _drain_pending_pretags(root, db) > 0:
            db.recompute_all_tag_counts()
            db.commit()

        # Filter already-tagged unchanged files and known unreadable files.
        # Files with ONLY `source = 'manual'` pre-tags (no AI `wd`/`given` tags and no `emb` row)
        # still get queued for AI tagging, while `upsert_item_tags` preserves all manual tags.
        tagged_item_ids: set[int] = {
            int(r[0])
            for r in db.conn.execute(
                "SELECT DISTINCT item_id FROM item_tags WHERE source != 'manual' UNION SELECT item_id FROM emb"
            ).fetchall()
        }
        # Preload page_item_id -> set of parent manga series_ids so we only sync affected series!
        page_to_series: dict[int, set[int]] = {}
        try:
            for r in db.conn.execute("SELECT page_item_id, series_id FROM manga_pages").fetchall():
                page_to_series.setdefault(int(r[0]), set()).add(int(r[1]))
        except Exception:
            pass
        existing_by_path: dict[str, tuple[int, int, float]] = {}
        for row in db.conn.execute("SELECT id, path, size, mtime FROM items").fetchall():
            existing_by_path[str(row[1])] = (int(row[0]), int(row[2]), float(row[3]))

        todo: list[tuple[str, str, int, float]] = []
        for rel, kind, size, mtime in scanned:
            ex = existing_by_path.get(rel)
            if (
                ex is not None
                and ex[0] in tagged_item_ids
                and ex[1] == size
                and abs(ex[2] - mtime) < 1e-2
            ):
                summary["skipped"] += 1
                continue
            if db.is_unreadable_unchanged(rel, size, mtime):
                summary["skipped"] += 1
                continue
            todo.append((rel, kind, size, mtime))

        total = len(todo)
        _emit("total", total=total, unit="files")
        _emit("stage", stage="tag")
        if total == 0:
            _emit("detail", detail=f"All {summary['skipped']} file(s) are already tagged and up to date.")
            _emit("log", message=f"All {summary['skipped']} files already tagged — nothing new to score.")
        else:
            _emit("detail", detail=f"Queued {total} new file(s) ({summary['skipped']} already tagged) — preparing first batch…")
            _emit("log", message=f"Found {total} new file{'s' if total != 1 else ''} to tag ({summary['skipped']} already tagged)")

        if total > 0:
            prep_q: queue.Queue[PreparedMedia | None] = queue.Queue(maxsize=READ_AHEAD_QUEUE)
            prod_stop = threading.Event()
            in_flight_sem = threading.BoundedSemaphore(max(READ_AHEAD_QUEUE, PREP_WORKERS * 2))

            def _prep_one(entry: tuple[str, str, int, float]) -> None:
                rel, kind, size, mtime = entry
                try:
                    if prod_stop.is_set() or (stop_check and stop_check()):
                        return
                    try:
                        pm = prepare_media_from_mount(root, rel)
                    except Exception as exc:
                        pm = PreparedMedia(
                            rel=rel,
                            kind=kind,
                            sha256="",
                            md5="",
                            sha512="",
                            size=size,
                            mtime=mtime,
                            width=0,
                            height=0,
                            duration=0.0,
                            lossless=False,
                            animated=False,
                            frames=[],
                            error=str(exc),
                        )
                    while not prod_stop.is_set():
                        try:
                            prep_q.put(pm, timeout=0.1)
                            break
                        except queue.Full:
                            if stop_check and stop_check():
                                prod_stop.set()
                                break
                finally:
                    in_flight_sem.release()

            def _producer() -> None:
                # 4 parallel workers overlap ffmpeg/PIL/hashing/thumb-encoding with GPU inference
                # so the RTX GPU stays saturated instead of waiting on serial CPU decode.
                workers = max(1, min(PREP_WORKERS, total))
                with ThreadPoolExecutor(max_workers=workers, thread_name_prefix="lb-prep") as pool:
                    futures = []
                    for entry in todo:
                        if prod_stop.is_set() or (stop_check and stop_check()):
                            break
                        while not in_flight_sem.acquire(timeout=0.1):
                            if prod_stop.is_set() or (stop_check and stop_check()):
                                break
                        else:
                            futures.append(pool.submit(_prep_one, entry))
                            continue
                        break
                    for fut in futures:
                        if prod_stop.is_set():
                            fut.cancel()
                        else:
                            try:
                                fut.result()
                            except Exception:
                                pass
                if not prod_stop.is_set():
                    try:
                        prep_q.put(None, timeout=0.5)
                    except queue.Full:
                        pass

            prod_thread = threading.Thread(target=_producer, daemon=True)
            prod_thread.start()

            done = 0
            pending_db = 0
            dirty_series_ids: set[int] = set()
            batch: list[PreparedMedia] = []
            batch_frames = 0

            def _flush_batch(cur_batch: list[PreparedMedia]) -> None:
                nonlocal done, pending_db
                if not cur_batch:
                    return
                # Commit any pending rows before scoring the next group (keeps UI responsive)
                db.commit()
                pending_db = 0
                if pause_s > 0.0 and done > 0:
                    time.sleep(pause_s)

                t_score = time.monotonic()
                total_batch_frames = sum(len(pm.frames) for pm in cur_batch)
                first_name = cur_batch[0].rel.rsplit("/", 1)[-1]
                _emit("file", done=0, total=max(1, total_batch_frames), unit="frames")
                _emit(
                    "detail",
                    detail=f"Scoring {first_name}" + (f" (+{len(cur_batch) - 1} more)" if len(cur_batch) > 1 else "") + f" ({total_batch_frames} frame{'s' if total_batch_frames != 1 else ''}) with WD-EVA02 & SigLIP2…",
                )
                payloads = score_prepared_batch(cur_batch, hub)
                score_ms = int((time.monotonic() - t_score) * 1000)
                per_item_ms = max(1, score_ms // max(1, len(cur_batch)))

                for pm, payload in zip(cur_batch, payloads):
                    item_id = persist_scored_item_to_mount(db, root, pm, payload)
                    if item_id in page_to_series:
                        dirty_series_ids.update(page_to_series[item_id])
                    done += 1
                    pending_db += 1
                    summary["tagged"] += 1
                    summary["hashed"] += 1
                    if pm.kind == "video":
                        summary["videos"] += 1
                    n_frames = len(pm.frames)
                    summary["frames_scored"] += n_frames
                    _emit(
                        "item",
                        item_id=item_id,
                        rel=pm.rel,
                        kind=pm.kind,
                        frames=n_frames,
                        tag_count=len(payload["tags"]),
                        ms=pm.prep_ms + per_item_ms,
                    )
                    _emit("file", done=n_frames, total=max(1, n_frames), unit="frames")
                    pct = int(round((done / max(1, total)) * 100))
                    _emit(
                        "detail",
                        detail=f"Tagged {pm.rel.rsplit('/', 1)[-1]} ({len(payload['tags'])} tags) — {done}/{total} ({pct}%)",
                    )
                    _emit(
                        "progress",
                        done=done,
                        total=total,
                        elapsed_s=round(time.monotonic() - t0, 3),
                    )

                # Always commit every completed GPU batch immediately so manual Stop,
                # Quick-Lock, or power loss NEVER loses already-tagged items.
                db.commit()
                if pending_db >= min(DB_BATCH_SIZE, 32):
                    if dirty_series_ids and hasattr(db, "sync_dirty_manga_tags"):
                        db.sync_dirty_manga_tags(dirty_series_ids, recompute_counts=False)
                        dirty_series_ids.clear()
                    db.recompute_all_tag_counts()
                    db.commit()
                    pending_db = 0

            with GpuTurnLock(
                on_wait=lambda s: _emit("wait", cause="turn", s=s),
                stop_check=stop_check,
            ) as lock:
                if stop_check and stop_check():
                    summary["stopped"] = True
                    prod_stop.set()
                else:
                    while True:
                        if stop_check and stop_check():
                            summary["stopped"] = True
                            prod_stop.set()
                            break
                        try:
                            pm = prep_q.get(timeout=0.08)
                        except queue.Empty:
                            # If producer is busy decoding a slow video and we already have a healthy
                            # GPU batch (>=16 frames or >=8 items), run the GPU immediately instead of idling!
                            if batch and (batch_frames >= 16 or len(batch) >= 8):
                                _flush_batch(batch)
                                batch = []
                                batch_frames = 0
                                if stop_check and stop_check():
                                    summary["stopped"] = True
                                    prod_stop.set()
                                    break
                            continue
                        if pm is None:
                            break
                        _emit("start", rel=pm.rel, kind=pm.kind)
                        if pm.error is not None:
                            db.record_unreadable(pm.rel, pm.size, pm.mtime, pm.error)
                            db.commit()
                            summary["unreadable"] += 1
                            done += 1
                            _emit(
                                "progress",
                                done=done,
                                total=total,
                                elapsed_s=round(time.monotonic() - t0, 3),
                            )
                            continue
                        # Check if identical sha256 already exists AND is already tagged at this path
                        ex_sha = db.get_item_by_sha(pm.sha256)
                        if (
                            ex_sha is not None
                            and str(ex_sha["path"]) == pm.rel
                            and int(ex_sha["id"]) in tagged_item_ids
                        ):
                            summary["skipped"] += 1
                            done += 1
                            _emit(
                                "progress",
                                done=done,
                                total=total,
                                elapsed_s=round(time.monotonic() - t0, 3),
                            )
                            continue
                        batch.append(pm)
                        batch_frames += len(pm.frames)
                        if len(batch) >= batch_sz or batch_frames >= GPU_BATCH_FRAME_BUDGET:
                            _flush_batch(batch)
                            batch = []
                            batch_frames = 0
                            if stop_check and stop_check():
                                summary["stopped"] = True
                                prod_stop.set()
                                break

                    if batch:
                        _flush_batch(batch)
                        batch = []
                        batch_frames = 0

            prod_stop.set()
            # Drain prep_q so producer cannot deadlock if blocked on put() during stop
            while True:
                try:
                    prep_q.get_nowait()
                except queue.Empty:
                    break
            prod_thread.join(timeout=1.5)
            if dirty_series_ids and hasattr(db, "sync_dirty_manga_tags"):
                db.sync_dirty_manga_tags(dirty_series_ids, recompute_counts=False)
                dirty_series_ids.clear()
            _drain_pending_pretags(root, db)
            db.recompute_all_tag_counts()
            db.commit()

        # Skip automatic duplicate pass on huge bulk imports (>200 files) so resumable tagging stays fast;
        # users can run "Scan for Duplicates" separately whenever ready.
        if (
            run_dupes
            and total <= 200
            and summary["tagged"] > 0
            and not summary["stopped"]
            and not (stop_check and stop_check())
        ):
            _emit("stage", stage="dupes")
            dupes_res = run_dupes_pass(db, root, emit=emit, stop_check=stop_check)
            summary["aside"] = dupes_res["aside"]
            summary["similar"] = dupes_res["similar"]
            if dupes_res["aside"] > 0:
                _emit("aside", count=dupes_res["aside"])

        if run_chapters and summary["tagged"] > 0 and not summary["stopped"] and not (stop_check and stop_check()):
            _emit("stage", stage="chapters")
            chap_res = run_chapters_pass(db, root, hub, emit=emit, stop_check=stop_check)
            summary["chapters"] = chap_res["chapters"]

        if summary["tagged"] > 0 or summary["unreadable"] > 0:
            db.commit()

    summary["elapsed_s"] = round(time.monotonic() - t0, 3)
    return summary
