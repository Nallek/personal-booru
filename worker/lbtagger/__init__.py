"""Personal Booru Python tagger package (`lbtagger`)."""

from .config import (
    ASPECT_TOL,
    AUTO_BITS,
    CHARACTER_TAG_MIN,
    FLORENCE_MODEL_ID,
    GENERAL_TAG_MIN,
    PICTURE_TYPES,
    SIGLIP_MODEL_ID,
    UNSURE_MAX_BITS,
    UPSCALE_CAP,
    UPSCALE_MIN_LINEAR,
    UPSCALE_RATIO,
    VIDEO_FPS,
    VIDEO_MAX_FRAMES,
    VIDEO_MAX_SIDE,
    VIDEO_TYPES,
    WD_MODEL_ID,
)
from .query import parse_query

__all__ = [
    "ASPECT_TOL",
    "AUTO_BITS",
    "CHARACTER_TAG_MIN",
    "FLORENCE_MODEL_ID",
    "GENERAL_TAG_MIN",
    "PICTURE_TYPES",
    "SIGLIP_MODEL_ID",
    "UNSURE_MAX_BITS",
    "UPSCALE_CAP",
    "UPSCALE_MIN_LINEAR",
    "UPSCALE_RATIO",
    "VIDEO_FPS",
    "VIDEO_MAX_FRAMES",
    "VIDEO_MAX_SIDE",
    "VIDEO_TYPES",
    "WD_MODEL_ID",
    "parse_query",
]
