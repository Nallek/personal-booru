"""Deterministic model & pipeline fingerprint for sealed `.lbt` verification."""

from __future__ import annotations

import hashlib
import json

from .config import (
    CHARACTER_TAG_MIN,
    FLORENCE_MODEL_ID,
    GENERAL_TAG_MIN,
    SIGLIP_MODEL_ID,
    VIDEO_FPS,
    VIDEO_MAX_FRAMES,
    VIDEO_MAX_SIDE,
    WD_MODEL_ID,
)


def compute_fingerprint(is_mock: bool = False) -> str:
    """Compute a deterministic SHA-256 fingerprint combining model IDs and thresholds."""
    payload = {
        "v": 1,
        "mode": "mock" if is_mock else "live",
        "wd_model": WD_MODEL_ID,
        "siglip_model": SIGLIP_MODEL_ID,
        "florence_model": FLORENCE_MODEL_ID,
        "general_tag_min": GENERAL_TAG_MIN,
        "character_tag_min": CHARACTER_TAG_MIN,
        "video_fps": VIDEO_FPS,
        "video_max_frames": VIDEO_MAX_FRAMES,
        "video_max_side": VIDEO_MAX_SIDE,
    }
    raw = json.dumps(payload, sort_keys=True, separators=(",", ":")).encode("utf-8")
    return hashlib.sha256(raw).hexdigest()
