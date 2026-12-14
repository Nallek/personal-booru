"""Configuration constants and path helpers for lbtagger."""

from __future__ import annotations

import os
from pathlib import Path

# WD tagger thresholds
GENERAL_TAG_MIN: float = 0.35
CHARACTER_TAG_MIN: float = 0.85
CHAPTER_SPARSE_TAG_MIN: float = 0.05

# Supported media extensions (lowercase with leading dot)
PICTURE_TYPES: frozenset[str] = frozenset(
    {
        ".jpg",
        ".jpeg",
        ".png",
        ".webp",
        ".bmp",
        ".tif",
        ".tiff",
        ".gif",
        ".avif",
        ".jfif",
    }
)

VIDEO_TYPES: frozenset[str] = frozenset(
    {
        ".mp4",
        ".webm",
        ".mkv",
        ".mov",
        ".avi",
        ".m4v",
        ".wmv",
        ".flv",
        ".mpg",
        ".mpeg",
        ".ts",
        ".m2ts",
        ".3gp",
        ".ogv",
    }
)

LOSSLESS_EXTENSIONS: frozenset[str] = frozenset({".png", ".bmp", ".tif", ".tiff"})

# Video sampling & preview settings
VIDEO_FPS: float = 1.0
VIDEO_MAX_FRAMES: int = 16
VIDEO_MAX_SIDE: int = 448
THUMB_MAX_SIDE: int = 384
PREVIEW_MAX_SIDE: int = 384
PREVIEW_MAX_SECONDS: float = 4.0
NATIVE_VIDEO_PREVIEW_EXTS: frozenset[str] = frozenset({".webm", ".mp4", ".m4v"})

# Near-duplicate & similarity thresholds
AUTO_BITS: int = 10
UNSURE_MAX_BITS: int = 13
ASPECT_TOL: float = 0.03
UPSCALE_MIN_LINEAR: float = 1.15
UPSCALE_RATIO: float = 0.35
UPSCALE_CAP: int = 3000

VIDEO_DUP_INTERVAL_S: float = 2.0
VIDEO_DUP_START_S: float = 1.0
VIDEO_DUP_MAX_FRAMES: int = 32
VIDEO_DUP_DUR_TOL_S: float = 1.0
VIDEO_DUP_MATCH_RATIO: float = 0.90
VIDEO_DENSE_INTERVAL_S: float = 1.0
VIDEO_DENSE_MAX_FRAMES: int = 120
CROP_SIGLIP_MIN: float = 0.50
CROP_TOP_K: int = 5

# Batching & concurrency settings
GPU_BATCH_SIZE: int = 24
GPU_BATCH_FRAME_BUDGET: int = 48
UNLOCK_BATCH_SIZE: int = 2
UNLOCK_PAUSE_S: float = 0.1
DB_BATCH_SIZE: int = 64
READ_AHEAD_QUEUE: int = 32
PREP_WORKERS: int = 4
GPU_TURN_MUTEX_NAME: str = r"Local\LockedBooruGpuTurn"

# Model identifiers
WD_MODEL_ID: str = "SmilingWolf/wd-eva02-large-tagger-v3"
SIGLIP_MODEL_ID: str = "google/siglip2-so400m-patch14-384"
FLORENCE_MODEL_ID: str = "florence-community/Florence-2-base"

# Container-internal directories (never written outside the mount)
INDEX_DIR_NAME: str = ".imagetagger"
GIVEN_DIR_NAME: str = ".lockedbooru"
INDEX_DB_REL: str = ".imagetagger/index.db"
THUMBS_REL: str = ".imagetagger/thumbs"
PREVIEWS_REL: str = ".imagetagger/previews"
SET_ASIDE_REL: str = ".imagetagger/set-aside"
PROMPT_CACHE_REL: str = ".imagetagger/prompt_cache.npz"
GIVEN_SUBDIR_REL: str = ".lockedbooru/given"

RESERVED_TOP_DIRS: frozenset[str] = frozenset({".imagetagger", ".lockedbooru"})


def get_model_dir() -> Path:
    """Return the read-only local model weights directory."""
    override = os.environ.get("LB_MODEL_DIR")
    if override:
        return Path(override)
    local_app_data = os.environ.get("LOCALAPPDATA")
    if local_app_data:
        return Path(local_app_data) / "LockedBooru" / "models"
    return Path.home() / "AppData" / "Local" / "LockedBooru" / "models"


def use_mock_models() -> bool:
    """Whether mock model mode was explicitly requested via environment."""
    val = os.environ.get("LB_MOCK_MODELS", "").strip().lower()
    return val in ("1", "true", "yes", "on")


def normalize_rel(rel: str) -> str:
    """Normalize a relative container path to forward slashes without leading slash."""
    return rel.replace("\\", "/").lstrip("/")


def is_reserved_rel(rel: str) -> bool:
    """Return True if the relative path lives inside a reserved metadata directory."""
    norm = normalize_rel(rel)
    if not norm:
        return True
    first = norm.split("/", 1)[0].lower()
    return first in RESERVED_TOP_DIRS


def classify_media_ext(path_or_rel: str | Path) -> str | None:
    """Classify a file path by extension into 'image', 'video', or None."""
    ext = Path(str(path_or_rel)).suffix.lower()
    if ext in PICTURE_TYPES:
        return "image"
    if ext in VIDEO_TYPES:
        return "video"
    return None
