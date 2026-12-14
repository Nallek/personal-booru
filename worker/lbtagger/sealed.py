"""Sealed add-time `.lbt` format (`LBT1`) and unlock-time verification/import."""

from __future__ import annotations

import hashlib
import hmac
import json
import struct
from pathlib import Path
from typing import Any

import numpy as np

from .db import IndexDB
from .fingerprint import compute_fingerprint
from .given import persist_given
from .media import (
    decode_animated_image_frames,
    decode_image,
    decode_video_frames,
    generate_hover_preview,
    write_thumbnail,
)

LBT_MAGIC = b"LBT1"
LBT_VERSION = 1
_MAC_LEN = 32


def seal_lbt(
    *,
    sha: str,
    size: int,
    fp: str,
    item: dict[str, Any],
    key_bytes: bytes,
    given: Any = None,
    outcome: str = "item",
) -> bytes:
    """Seal an add-time tag result into `LBT1` format with HMAC-SHA-256."""
    if not key_bytes:
        raise ValueError("key_bytes must not be empty")
    header_obj: dict[str, Any] = {
        "v": LBT_VERSION,
        "sha": sha.lower(),
        "size": int(size),
        "fp": fp,
        "outcome": outcome,
        "item": item,
        "given": given,
    }
    header_bytes = json.dumps(
        header_obj, sort_keys=True, separators=(",", ":"), ensure_ascii=False
    ).encode("utf-8")
    body = LBT_MAGIC + struct.pack("<I", len(header_bytes)) + header_bytes
    mac = hmac.new(key_bytes, body, hashlib.sha256).digest()
    return body + mac


def parse_and_verify_lbt(
    lbt_bytes: bytes,
    key_bytes: bytes,
    expected_fp: str,
) -> tuple[dict[str, Any] | None, str | None]:
    """Validate format, magic, MAC, version, and fingerprint of a sealed `.lbt` blob.

    Returns `(payload_dict, None)` on success or `(None, rejection_reason)` on failure.
    Rejection reasons: `bad_magic`, `bad_mac`, `bad_version`, `bad_fingerprint`.
    """
    if len(lbt_bytes) < 4 + 4 + _MAC_LEN:
        return None, "bad_magic"
    if lbt_bytes[:4] != LBT_MAGIC:
        return None, "bad_magic"

    header_len = struct.unpack("<I", lbt_bytes[4:8])[0]
    if len(lbt_bytes) != 8 + header_len + _MAC_LEN:
        return None, "bad_magic"

    signed_part = lbt_bytes[:-_MAC_LEN]
    given_mac = lbt_bytes[-_MAC_LEN:]
    expected_mac = hmac.new(key_bytes, signed_part, hashlib.sha256).digest()
    if not hmac.compare_digest(given_mac, expected_mac):
        return None, "bad_mac"

    try:
        header = json.loads(lbt_bytes[8 : 8 + header_len].decode("utf-8"))
    except (UnicodeDecodeError, json.JSONDecodeError):
        return None, "bad_magic"

    if not isinstance(header, dict) or header.get("v") != LBT_VERSION:
        return None, "bad_version"

    if header.get("fp") != expected_fp:
        return None, "bad_fingerprint"

    return header, None


def verify_and_import_lbt(
    mount_root: Path | str,
    lbt_bytes: bytes,
    key_bytes: bytes,
    known_files: dict[str, str],
    *,
    db: IndexDB | None = None,
    expected_fp: str | None = None,
    is_mock: bool = False,
) -> tuple[bool, int | str]:
    """Verify a sealed `.lbt` blob and import it into the mount's SQLite index.

    `known_files` maps `sha256 -> relative_path` for files currently inside the mount.
    Returns `(True, item_id)` on accept, or `(False, reason)` where reason is one of:
    `bad_magic`, `bad_mac`, `bad_version`, `bad_fingerprint`, `unknown_sha`, `already_tagged`.
    """
    fp = expected_fp if expected_fp is not None else compute_fingerprint(is_mock=is_mock)
    payload, err = parse_and_verify_lbt(lbt_bytes, key_bytes, fp)
    if err is not None or payload is None:
        return False, err or "bad_magic"

    sha = str(payload.get("sha") or "").lower()
    if not sha or sha not in known_files:
        return False, "unknown_sha"

    rel_path = known_files[sha]
    root = Path(mount_root)
    owns_db = db is None
    conn_db = IndexDB.open_mount(root) if owns_db else db
    assert conn_db is not None

    try:
        if conn_db.get_item_by_sha(sha) is not None:
            return False, "already_tagged"

        item_data = payload.get("item") or {}
        full_path = root / rel_path
        st = full_path.stat() if full_path.exists() else None
        size = int(item_data.get("size") or (st.st_size if st else payload.get("size", 0)))
        mtime = float(st.st_mtime if st else 0.0)

        kind = str(item_data.get("kind") or "image")
        item_id = conn_db.upsert_item(
            sha256=sha,
            path=rel_path,
            kind=kind,
            media=str(item_data.get("media") or "2d"),
            rating=str(item_data.get("rating") or "general"),
            width=int(item_data.get("width") or 0),
            height=int(item_data.get("height") or 0),
            duration=float(item_data.get("duration") or 0.0),
            size=size,
            mtime=mtime,
        )

        md5 = str(item_data.get("md5") or "")
        sha512 = str(item_data.get("sha512") or "")
        if md5:
            conn_db.upsert_item_hashes(sha, md5, sha512)

        tags = [
            (str(t[0]), str(t[1]), float(t[2]), str(t[3]) if len(t) > 3 else "wd")
            for t in (item_data.get("tags") or [])
        ]
        if tags:
            conn_db.upsert_item_tags(item_id, tags)

        if item_data.get("frames"):
            frames_data = [
                (
                    int(f["idx"]),
                    float(f["t"]),
                    [(str(ft[0]), str(ft[1]), float(ft[2])) for ft in f.get("tags", [])],
                )
                for f in item_data["frames"]
            ]
            conn_db.upsert_frames_and_timeline(
                item_id,
                float(item_data.get("timeline_fps") or 1.0),
                frames_data,
            )

        if item_data.get("phash") is not None:
            conn_db.upsert_phash(
                item_id,
                int(item_data["phash"]),
                int(item_data.get("width") or 0),
                int(item_data.get("height") or 0),
                bool(item_data.get("lossless", False)),
                size,
            )

        if item_data.get("vhash"):
            conn_db.upsert_vhash(
                item_id,
                [(int(e[0]), float(e[1]), int(e[2])) for e in item_data["vhash"]],
            )

        if item_data.get("vdense"):
            conn_db.upsert_vdense(
                item_id,
                [(int(e[0]), float(e[1]), int(e[2])) for e in item_data["vdense"]],
            )

        if item_data.get("emb"):
            conn_db.upsert_emb(item_id, np.asarray(item_data["emb"], dtype=np.float32))

        if payload.get("given") is not None:
            persist_given(conn_db, sha, item_id, payload["given"])

        conn_db.recompute_all_tag_counts()
        conn_db.apply_folder_rules_for_item(item_id)
        conn_db.commit()

        # Generate thumbnail & optional hover preview inside the mount
        if full_path.exists():
            try:
                if kind == "video":
                    frames = decode_video_frames(full_path, fps=1.0, max_frames=1)
                    if frames:
                        write_thumbnail(root, sha, frames[0][1])
                    generate_hover_preview(full_path, root, sha)
                else:
                    img, meta = decode_image(full_path)
                    write_thumbnail(root, sha, img)
                    if meta.get("animated"):
                        generate_hover_preview(full_path, root, sha)
            except Exception:
                # Non-fatal for already-verified tag import
                pass

        return True, item_id
    finally:
        if owns_db:
            conn_db.close()
