"""JSON-lines stdin/stdout worker process protocol for Personal Booru."""

from __future__ import annotations

import base64
import json
import os
import queue
import sys
import threading
import time
from pathlib import Path
from typing import Any

from .chapters import run_chapters_pass
from .config import UNLOCK_BATCH_SIZE, UNLOCK_PAUSE_S, normalize_rel
from .db import IndexDB
from .dupes import run_dupes_pass
from .fingerprint import compute_fingerprint
from .media import decode_image
from .models import ModelHub, check_env
from .pipeline import (
    GpuTurnLock,
    PreparedMedia,
    persist_scored_item_to_mount,
    prepare_media_from_bytes,
    prepare_media_from_mount,
    run_mount_tag_job,
    score_prepared_batch,
    tag_bytes_to_sealed,
)
import numpy as np
from .sealed import verify_and_import_lbt


def _validate_safe_rel(raw_rel: str, folder: Path | None = None) -> tuple[str, Path | None]:
    """Validate a vault-relative path, rejecting traversal, drive letters, and escapes."""
    if not raw_rel or "\x00" in raw_rel:
        raise ValueError("invalid_rel_path")
    if raw_rel.startswith(("/", "\\")):
        raise ValueError("invalid_rel_path")
    rel = normalize_rel(raw_rel)
    if not rel or ":" in rel:
        raise ValueError("invalid_rel_path")
    parts = [p for p in rel.split("/") if p != ""]
    if not parts or any(p in (".", "..") for p in parts):
        raise ValueError("invalid_rel_path")
    clean_rel = "/".join(parts)
    if folder is None:
        return clean_rel, None
    root = folder.resolve()
    full = (root / clean_rel).resolve()
    if full == root or not full.is_relative_to(root):
        raise ValueError("invalid_rel_path")
    return clean_rel, full


class WorkerServer:
    """Long-lived JSON-lines worker handling tag, chapter, dupes, add, add_mem, and start_over."""

    def __init__(self, stdin=None, stdout=None) -> None:
        self._stdin = sys.stdin if stdin is None else stdin
        self._stdout = sys.stdout if stdout is None else stdout
        self._write_lock = threading.Lock()
        self._cmd_queue: queue.Queue[dict[str, Any] | None] = queue.Queue()
        self._stop_event = threading.Event()
        self._eof_event = threading.Event()
        self._active_job = threading.Event()
        self._last_cmd_ts = 0.0
        self._hubs: dict[str, ModelHub] = {}

    def _get_hub(self, mount_root: Path | None) -> ModelHub:
        key = str(mount_root) if mount_root is not None else "__mem__"
        hub = self._hubs.get(key)
        if hub is None:
            hub = ModelHub(mount_root=mount_root)
            self._hubs[key] = hub
        hub.set_status_callback(self._on_hub_status)
        return hub

    def _on_hub_status(self, message: str, is_log: bool) -> None:
        self.emit("detail", {"detail": message})
        if is_log:
            self.emit("log", {"message": message})

    def emit(self, event: str, fields: dict[str, Any] | None = None) -> None:
        """Emit a single JSON-lines event to stdout (never carrying tag names, scores, hashes, or pixels)."""
        payload: dict[str, Any] = {"event": event}
        if fields:
            payload.update(fields)
        # Always escape non-ASCII to \uXXXX so the wire protocol is 100% 7-bit ASCII
        # even if Windows launches Python without PYTHONUTF8=1 (e.g. cp1252/cp932 stdout).
        line = json.dumps(payload, separators=(",", ":"), ensure_ascii=True)
        with self._write_lock:
            self._stdout.write(line + "\n")
            self._stdout.flush()

    def _stdin_reader(self) -> None:
        try:
            for raw_line in self._stdin:
                line = raw_line.strip()
                if not line:
                    continue
                try:
                    msg = json.loads(line)
                except json.JSONDecodeError:
                    self.emit(
                        "finished",
                        {"code": 2, "outcome": "error", "summary": {"reason": "bad_json"}},
                    )
                    continue
                if isinstance(msg, dict) and msg.get("cmd") == "stop":
                    self._stop_event.set()
                    if not self._active_job.is_set():
                        self._cmd_queue.put(msg)
                    continue
                if isinstance(msg, dict):
                    self._last_cmd_ts = time.monotonic()
                    self._cmd_queue.put(msg)
        finally:
            self._eof_event.set()
            if self._active_job.is_set() and (time.monotonic() - self._last_cmd_ts) > 0.05:
                self._stop_event.set()
            self._cmd_queue.put(None)

    def _make_stop_check(self, stop_file: str | None) -> Any:
        sf = Path(stop_file) if stop_file else None

        def _check() -> bool:
            if self._stop_event.is_set():
                return True
            if sf is not None and sf.exists():
                return True
            return False

        return _check

    def run(self) -> int:
        for stream in (self._stdin, self._stdout):
            reconf = getattr(stream, "reconfigure", None)
            if callable(reconf):
                try:
                    reconf(encoding="utf-8", errors="replace")
                except Exception:
                    pass
        reader = threading.Thread(target=self._stdin_reader, daemon=True)
        reader.start()

        # Probe mock state once for hello banner
        probe_hub = self._get_hub(None)
        self.emit(
            "hello",
            {
                "v": 1,
                "mock": probe_hub.is_mock,
            },
        )

        while True:
            msg = self._cmd_queue.get()
            if msg is None:
                break
            cmd = str(msg.get("cmd") or "").strip().lower()
            if cmd == "quit":
                break
            if cmd == "stop":
                self._stop_event.clear()
                self.emit(
                    "finished",
                    {"code": 0, "outcome": "stopped", "summary": {}},
                )
                continue

            # Reset stop flag at the beginning of a new non-stop command
            self._stop_event.clear()
            self._active_job.set()
            try:
                self._dispatch(cmd, msg)
            except Exception as exc:
                err_msg = f"{type(exc).__name__}: {str(exc)[:160]}".strip(": ")
                self.emit(
                    "finished",
                    {
                        "code": 1,
                        "outcome": "error",
                        "summary": {"error": err_msg},
                    },
                )
            finally:
                self._active_job.clear()

        return 0

    def _dispatch(self, cmd: str, msg: dict[str, Any]) -> None:
        stop_file = msg.get("stop_file")
        stop_check = self._make_stop_check(stop_file)

        if cmd == "check_env":
            info = check_env()
            self.emit("env", info)
            self.emit("finished", {"code": 0, "outcome": "ok", "summary": {}})
            return

        if cmd == "tag":
            folder = Path(str(msg["folder"]))
            item_id = msg.get("item_id")
            hub = self._get_hub(folder)
            if item_id is not None:
                t0 = time.monotonic()
                target_id = int(item_id)
                self.emit("stage", {"stage": "tag"})
                self.emit("total", {"total": 1, "unit": "files"})
                self.emit("progress", {"done": 0, "total": 1})
                with IndexDB.open_mount(folder) as db:
                    row = db.conn.execute(
                        "SELECT path, kind, sha256, size, mtime FROM items WHERE id = ?",
                        (target_id,),
                    ).fetchone()
                    if row is None:
                        raise ValueError(f"item {target_id} not found")
                    rel = str(row["path"])
                    kind = str(row["kind"])
                    sha256 = str(row["sha256"])
                    item_size = int(row["size"] or 0)
                    item_mtime = float(row["mtime"] or 0.0)
                    fname = rel.rsplit("/", 1)[-1]
                    # Clear previous tag_removed entries on explicit retag so fresh AI tags apply
                    db.conn.execute("DELETE FROM tag_removed WHERE item_id = ?", (target_id,))
                    db.commit()
                self.emit("start", {"rel": rel, "kind": kind})

                if kind == "bundle":
                    shots_dir = folder / ".lockedbooru" / "bundle_shots" / sha256
                    img_exts = {".png", ".jpg", ".jpeg", ".webp"}
                    shot_files = (
                        sorted(
                            p
                            for p in shots_dir.iterdir()
                            if p.is_file() and p.suffix.lower() in img_exts
                        )[:24]
                        if shots_dir.is_dir()
                        else []
                    )
                    if not shot_files:
                        thumbs_dir = folder / ".imagetagger" / "thumbs"
                        for ext in (".png", ".jpg", ".jpeg", ".webp"):
                            cand = thumbs_dir / f"{sha256}{ext}"
                            if cand.is_file():
                                shot_files = [cand]
                                break
                    if not shot_files:
                        raise ValueError(
                            "No screenshots captured for this game yet — capture a screenshot first, then AI-tag."
                        )
                    self.emit(
                        "detail",
                        {
                            "detail": f"Decoding {len(shot_files)} screenshot{'s' if len(shot_files) != 1 else ''} for {fname}…"
                        },
                    )
                    frames: list[tuple[float, Any]] = []
                    for idx, sp in enumerate(shot_files):
                        try:
                            im, _meta = decode_image(sp, path_hint=sp.name)
                            frames.append((float(idx), im))
                        except Exception:
                            continue
                    if not frames:
                        raise ValueError("Could not decode any saved screenshots for this game.")
                    prep = PreparedMedia(
                        rel=rel,
                        kind="image",
                        sha256=sha256,
                        md5="",
                        sha512="",
                        size=item_size,
                        mtime=item_mtime,
                        width=frames[0][1].width,
                        height=frames[0][1].height,
                        duration=0.0,
                        lossless=True,
                        animated=False,
                        frames=frames,
                    )
                    self.emit("file", {"done": 0, "total": len(frames), "unit": "frames"})
                    self.emit(
                        "detail",
                        {
                            "detail": f"AI-tagging {fname} from {len(frames)} screenshot{'s' if len(frames) != 1 else ''} with WD-EVA02 & SigLIP2…"
                        },
                    )
                    with GpuTurnLock(
                        on_wait=lambda s: self.emit("wait", {"cause": "turn", "s": s}),
                        stop_check=stop_check,
                    ):
                        if stop_check():
                            self.emit(
                                "finished",
                                {"code": 0, "outcome": "stopped", "summary": {"tagged": 0}},
                            )
                            return
                        payload = score_prepared_batch([prep], hub)[0]
                    with IndexDB.open_mount(folder) as db:
                        db.conn.execute(
                            "UPDATE items SET media = ?, rating = ? WHERE id = ?",
                            (payload["media"], payload["rating"], target_id),
                        )
                        db.upsert_item_tags(
                            target_id,
                            [(t[0], t[1], float(t[2]), t[3]) for t in payload["tags"]],
                            replace_source="wd",
                        )
                        if payload.get("emb"):
                            db.upsert_emb(
                                target_id, np.asarray(payload["emb"], dtype=np.float32)
                            )
                        db.apply_folder_rules_for_item(target_id)
                        db.recompute_all_tag_counts()
                        db.commit()
                    ms = int((time.monotonic() - t0) * 1000)
                    self.emit("file", {"done": len(frames), "total": len(frames), "unit": "frames"})
                    self.emit(
                        "item",
                        {
                            "item_id": target_id,
                            "rel": rel,
                            "kind": "bundle",
                            "frames": len(frames),
                            "tag_count": len(payload["tags"]),
                            "ms": ms,
                        },
                    )
                    self.emit("progress", {"done": 1, "total": 1})
                    self.emit(
                        "log",
                        {
                            "message": f"AI-tagged game {fname} from {len(frames)} screenshot{'s' if len(frames) != 1 else ''} ({len(payload['tags'])} tags · {ms / 1000:.1f}s)"
                        },
                    )
                    self.emit(
                        "finished",
                        {
                            "code": 0,
                            "outcome": "ok",
                            "summary": {
                                "tagged": 1,
                                "videos": 0,
                                "frames_scored": len(frames),
                                "hashed": 0,
                                "elapsed_s": round(time.monotonic() - t0, 3),
                            },
                        },
                    )
                    return

                self.emit("detail", {"detail": f"Preparing {fname} for retagging…"})
                prep = prepare_media_from_mount(folder, rel)
                self.emit("file", {"done": 0, "total": max(1, len(prep.frames)), "unit": "frames"})
                self.emit(
                    "detail",
                    {"detail": f"Retagging {fname} ({len(prep.frames)} frame{'s' if len(prep.frames) != 1 else ''}) with WD-EVA02 & SigLIP2…"},
                )
                with GpuTurnLock(
                    on_wait=lambda s: self.emit("wait", {"cause": "turn", "s": s}),
                    stop_check=stop_check,
                ):
                    if stop_check():
                        self.emit("finished", {"code": 0, "outcome": "stopped", "summary": {"tagged": 0}})
                        return
                    payload = score_prepared_batch([prep], hub)[0]
                with IndexDB.open_mount(folder) as db:
                    new_id = persist_scored_item_to_mount(db, folder, prep, payload)
                    parent_sids = {
                        int(r[0])
                        for r in db.conn.execute(
                            "SELECT series_id FROM manga_pages WHERE page_item_id = ?",
                            (new_id,),
                        ).fetchall()
                    }
                    if parent_sids and hasattr(db, "sync_dirty_manga_tags"):
                        db.sync_dirty_manga_tags(parent_sids, recompute_counts=False)
                    db.recompute_all_tag_counts()
                    db.commit()
                ms = int((time.monotonic() - t0) * 1000)
                self.emit("file", {"done": len(prep.frames), "total": max(1, len(prep.frames)), "unit": "frames"})
                self.emit(
                    "item",
                    {
                        "item_id": new_id,
                        "rel": rel,
                        "kind": prep.kind,
                        "frames": len(prep.frames),
                        "tag_count": len(payload["tags"]),
                        "ms": ms,
                    },
                )
                self.emit("progress", {"done": 1, "total": 1})
                self.emit("log", {"message": f"Retagged {fname} ({len(payload['tags'])} tags · {ms / 1000:.1f}s)"})
                self.emit(
                    "finished",
                    {
                        "code": 0,
                        "outcome": "ok",
                        "summary": {
                            "tagged": 1,
                            "videos": 1 if prep.kind == "video" else 0,
                            "frames_scored": len(prep.frames),
                            "hashed": 1,
                            "elapsed_s": round(time.monotonic() - t0, 3),
                        },
                    },
                )
                return

            batch_size = int(msg.get("batch_size", UNLOCK_BATCH_SIZE))
            pause_s = float(
                msg.get(
                    "pause_s",
                    UNLOCK_PAUSE_S if batch_size <= UNLOCK_BATCH_SIZE else 0.0,
                )
            )
            run_dupes = bool(msg.get("run_dupes", True))
            run_chapters = bool(msg.get("run_chapters", False))
            summary = run_mount_tag_job(
                folder,
                hub,
                batch_size=batch_size,
                pause_s=pause_s,
                run_dupes=run_dupes,
                run_chapters=run_chapters,
                emit=self.emit,
                stop_check=stop_check,
            )
            outcome = "stopped" if summary.pop("stopped", False) else "ok"
            self.emit("finished", {"code": 0, "outcome": outcome, "summary": summary})
            return

        if cmd == "dupes":
            t0 = time.monotonic()
            folder = Path(str(msg["folder"]))
            self.emit("stage", {"stage": "dupes"})
            with IndexDB.open_mount(folder) as db:
                res = run_dupes_pass(db, folder, emit=self.emit, stop_check=stop_check)
            if res["aside"] > 0:
                self.emit("aside", {"count": res["aside"]})
            outcome = "stopped" if stop_check() else "ok"
            res["elapsed_s"] = round(time.monotonic() - t0, 3)
            self.emit("finished", {"code": 0, "outcome": outcome, "summary": res})
            return

        if cmd == "chapter":
            t0 = time.monotonic()
            folder = Path(str(msg["folder"]))
            item_id = msg.get("item_id")
            hub = self._get_hub(folder)
            self.emit("stage", {"stage": "chapters"})
            with GpuTurnLock(
                on_wait=lambda s: self.emit("wait", {"cause": "turn", "s": s}),
                stop_check=stop_check,
            ):
                if stop_check():
                    self.emit(
                        "finished",
                        {"code": 0, "outcome": "stopped", "summary": {"videos": 0, "chapters": 0}},
                    )
                    return
                with IndexDB.open_mount(folder) as db:
                    if item_id is not None:
                        # Clear suppressed chapter positions so explicit single-video rechaptering starts fresh
                        db.conn.execute("DELETE FROM bookmark_gone WHERE item_id = ?", (int(item_id),))
                        db.commit()
                    res = run_chapters_pass(
                        db,
                        folder,
                        hub,
                        item_id=int(item_id) if item_id is not None else None,
                        emit=self.emit,
                        stop_check=stop_check,
                    )
            outcome = "stopped" if stop_check() else "ok"
            res["elapsed_s"] = round(time.monotonic() - t0, 3)
            self.emit("finished", {"code": 0, "outcome": outcome, "summary": res})
            return

        if cmd == "add":
            t0 = time.monotonic()
            folder = Path(str(msg["folder"]))
            rel, full = _validate_safe_rel(str(msg["rel"]), folder)
            assert full is not None
            raw_bytes = base64.b64decode(str(msg["data"]))
            given = msg.get("given")
            hub = self._get_hub(folder)
            # Ensure file exists inside mount (write only inside mount if absent)
            if not full.exists():
                full.parent.mkdir(parents=True, exist_ok=True)
                full.write_bytes(raw_bytes)
            st = full.stat()
            prep = prepare_media_from_bytes(rel, raw_bytes, given=given, mtime=float(st.st_mtime))
            prep.full_path = full
            self.emit("start", {"rel": rel, "kind": prep.kind})
            with GpuTurnLock(
                on_wait=lambda s: self.emit("wait", {"cause": "turn", "s": s}),
                stop_check=stop_check,
            ):
                payload = score_prepared_batch([prep], hub)[0]
            with IndexDB.open_mount(folder) as db:
                item_id = persist_scored_item_to_mount(db, folder, prep, payload)
                db.recompute_all_tag_counts()
                db.commit()
            ms = int((time.monotonic() - t0) * 1000)
            self.emit(
                "item",
                {
                    "item_id": item_id,
                    "rel": rel,
                    "kind": prep.kind,
                    "frames": len(prep.frames),
                    "tag_count": len(payload["tags"]),
                    "ms": ms,
                },
            )
            self.emit(
                "finished",
                {
                    "code": 0,
                    "outcome": "ok",
                    "summary": {"tagged": 1, "elapsed_s": round(time.monotonic() - t0, 3)},
                },
            )
            return

        if cmd == "add_mem":
            t0 = time.monotonic()
            rel, _ = _validate_safe_rel(str(msg["rel"]), None)
            raw_bytes = base64.b64decode(str(msg["data"]))
            given = msg.get("given")
            key_hex = str(msg["tag_key_hex"])
            key_bytes = bytes.fromhex(key_hex)
            hub = self._get_hub(None)
            with GpuTurnLock(
                on_wait=lambda s: self.emit("wait", {"cause": "turn", "s": s}),
                stop_check=stop_check,
            ):
                lbt_bytes, payload = tag_bytes_to_sealed(
                    rel, raw_bytes, key_bytes, hub, given=given
                )
            self.emit(
                "sealed",
                {
                    "ok": True,
                    "lbt_b64": base64.b64encode(lbt_bytes).decode("ascii"),
                    "bytes": len(lbt_bytes),
                    "tag_count": len(payload["tags"]),
                },
            )
            self.emit(
                "finished",
                {
                    "code": 0,
                    "outcome": "ok",
                    "summary": {"tagged": 1, "elapsed_s": round(time.monotonic() - t0, 3)},
                },
            )
            return

        if cmd == "import_lbt":
            t0 = time.monotonic()
            folder = Path(str(msg["folder"]))
            lbt_bytes = base64.b64decode(str(msg["lbt_b64"]))
            key_bytes = bytes.fromhex(str(msg["tag_key_hex"]))
            known_files = dict(msg.get("known_files") or {})
            hub = self._get_hub(folder)
            ok, info = verify_and_import_lbt(
                folder,
                lbt_bytes,
                key_bytes,
                known_files,
                expected_fp=compute_fingerprint(is_mock=hub.is_mock),
                is_mock=hub.is_mock,
            )
            self.emit(
                "finished",
                {
                    "code": 0 if ok else 1,
                    "outcome": "ok" if ok else "rejected",
                    "summary": {
                        "imported": 1 if ok else 0,
                        "reason": None if ok else str(info),
                        "elapsed_s": round(time.monotonic() - t0, 3),
                    },
                },
            )
            return

        if cmd == "start_over":
            t0 = time.monotonic()
            folder = Path(str(msg["folder"]))
            then_tag = bool(msg.get("then_tag", False))
            self.emit("stage", {"stage": "clear"})
            with IndexDB.open_mount(folder) as db:
                cleared = db.start_over(folder)
            self.emit("cleared", cleared)

            if then_tag and not stop_check():
                batch_size = int(msg.get("batch_size", UNLOCK_BATCH_SIZE))
                pause_s = float(
                    msg.get(
                        "pause_s",
                        UNLOCK_PAUSE_S if batch_size <= UNLOCK_BATCH_SIZE else 0.0,
                    )
                )
                hub = self._get_hub(folder)
                summary = run_mount_tag_job(
                    folder,
                    hub,
                    batch_size=batch_size,
                    pause_s=pause_s,
                    run_dupes=bool(msg.get("run_dupes", True)),
                    run_chapters=bool(msg.get("run_chapters", False)),
                    emit=self.emit,
                    stop_check=stop_check,
                )
                outcome = "stopped" if summary.pop("stopped", False) else "ok"
                summary.update(cleared)
                summary["elapsed_s"] = round(time.monotonic() - t0, 3)
                self.emit("finished", {"code": 0, "outcome": outcome, "summary": summary})
            else:
                cleared["elapsed_s"] = round(time.monotonic() - t0, 3)
                self.emit("finished", {"code": 0, "outcome": "ok", "summary": cleared})
            return

        self.emit(
            "finished",
            {
                "code": 2,
                "outcome": "error",
                "summary": {"reason": "unknown_cmd"},
            },
        )


def run_worker() -> int:
    server = WorkerServer()
    return server.run()
