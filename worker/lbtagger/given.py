"""Parsing and persisting `.lockedbooru/given/<sha256>.json` sidecar metadata."""

from __future__ import annotations

import json
from pathlib import Path
from typing import Any

from .config import GIVEN_SUBDIR_REL
from .db import IndexDB

_VALID_GIVEN_CATS = ("general", "character", "copyright", "artist")
_RATING_NORM = {
    "g": "general",
    "general": "general",
    "safe": "general",
    "s": "sensitive",
    "sensitive": "sensitive",
    "q": "questionable",
    "questionable": "questionable",
    "e": "explicit",
    "explicit": "explicit",
}


def load_given_from_mount(mount_root: Path | str, sha256: str) -> Any | None:
    """Read `.lockedbooru/given/<sha256>.json` if present."""
    p = Path(mount_root) / GIVEN_SUBDIR_REL / f"{sha256}.json"
    if not p.is_file():
        return None
    try:
        return json.loads(p.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError):
        return None


def _norm_tag(raw: Any) -> str:
    if not isinstance(raw, str):
        return ""
    return raw.strip().lower().replace(" ", "_")


def normalize_given(raw: Any) -> dict[str, Any]:
    """Normalize site blocks and source-only blocks, dropping `meta` tags.

    Accepts a single dict block or a list of dict blocks.
    Returns:
        {
            "site_posts": [{"site": ..., "post": ..., "rating": ...}],
            "pages": [{"page": ..., "file": ...}],
            "tags": [(name, category, 1.0, "given"), ...],
            "rating": str | None,
        }
    """
    site_posts: list[dict[str, str]] = []
    pages: list[dict[str, str]] = []
    seen_tags: dict[str, str] = {}  # name -> category
    rating_out: str | None = None

    if raw is None:
        return {"site_posts": [], "pages": [], "tags": [], "rating": None}

    blocks = raw if isinstance(raw, list) else ([raw] if isinstance(raw, dict) else [])
    for blk in blocks:
        if not isinstance(blk, dict):
            continue

        # Site block: {site, post, rating, tags: {general, character, copyright, artist}}
        site = blk.get("site")
        post = blk.get("post")
        if site and post is not None and str(post).strip() != "":
            raw_rating = str(blk.get("rating") or "").strip().lower()
            norm_rating = _RATING_NORM.get(raw_rating, "")
            if norm_rating and rating_out is None:
                rating_out = norm_rating
            site_posts.append(
                {
                    "site": str(site).strip().lower(),
                    "post": str(post).strip(),
                    "rating": norm_rating,
                }
            )

        tags_obj = blk.get("tags")
        if isinstance(tags_obj, dict):
            # Explicitly drop `meta` category tags; only keep general/character/copyright/artist
            for cat in _VALID_GIVEN_CATS:
                vals = tags_obj.get(cat)
                if not isinstance(vals, list):
                    continue
                for v in vals:
                    t = _norm_tag(v)
                    if t and len(t) <= 100:
                        if t not in seen_tags or seen_tags[t] == "general":
                            seen_tags[t] = cat

        # Source-only block: {page, file}
        page = blk.get("page")
        file_url = blk.get("file")
        if (isinstance(page, str) and page.strip()) or (isinstance(file_url, str) and file_url.strip()):
            pages.append(
                {
                    "page": str(page or "").strip(),
                    "file": str(file_url or "").strip(),
                }
            )

    tags_list = [(name, cat, 1.0, "given") for name, cat in sorted(seen_tags.items())]
    return {
        "site_posts": site_posts,
        "pages": pages,
        "tags": tags_list,
        "rating": rating_out,
    }


def persist_given(
    db: IndexDB,
    sha256: str,
    item_id: int,
    raw: Any,
) -> dict[str, Any]:
    """Persist normalized given metadata into `site_posts`, `item_pages`, and `item_tags`."""
    norm = normalize_given(raw)
    for sp in norm["site_posts"]:
        db.upsert_site_post(sha256, sp["site"], sp["post"], sp["rating"])
    for pg in norm["pages"]:
        db.upsert_item_page(sha256, pg["page"], pg["file"])
    if norm["tags"]:
        db.upsert_item_tags(item_id, norm["tags"])
    if norm["rating"]:
        db.conn.execute(
            "UPDATE items SET rating = ? WHERE id = ?",
            (norm["rating"], item_id),
        )
    return norm
