"""Booru search query parser — 100% parity port of crates/store/src/query.rs."""

from __future__ import annotations

import json
import sys
from typing import Any

PAGE_SIZE = 60

_KNOWN_KEYS = frozenset({"folder", "rating", "media", "type", "show", "order"})
_RATING_MAP = {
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
_MEDIA_SET = frozenset({"2d", "photo", "3d"})
_TYPE_MAP = {
    "image": "image",
    "video": "video",
    "bundle": "bundle",
    "game": "bundle",
    "app": "bundle",
    "manga": "manga",
    "series": "manga",
    "comic": "manga",
    "page": "page",
    "pages": "page",
}
_ORDER_SET = frozenset({"date", "score", "likes"})


def _ascii_lower(s: str) -> str:
    """Lowercase ASCII letters only, matching Rust's str::to_ascii_lowercase."""
    return "".join(chr(ord(c) + 32) if "A" <= c <= "Z" else c for c in s)


def _is_valid_tag(tag: str) -> bool:
    b_len = len(tag.encode("utf-8"))
    if b_len == 0 or b_len > 100:
        return False
    if tag.startswith("-"):
        return False
    for c in tag:
        if c.isspace() or ord(c) < 0x20 or ord(c) == 0x7F:
            return False
    return True


def _push_unique(lst: list[str], val: str) -> None:
    if val not in lst:
        lst.append(val)


def _tokenize_query(text: str) -> tuple[list[str] | None, str | None]:
    tokens: list[str] = []
    cur: list[str] = []
    in_quotes = False
    for ch in text:
        if ch == '"':
            in_quotes = not in_quotes
            cur.append(ch)
        elif ch.isspace() and not in_quotes:
            if cur:
                tokens.append("".join(cur))
                cur = []
        else:
            cur.append(ch)
    if in_quotes:
        return None, "invalid tag token: unclosed quote"
    if cur:
        tokens.append("".join(cur))
    return tokens, None


def parse_query(text: str) -> dict[str, Any]:
    """Parse a booru search query string into a canonical dict.

    Matches `crates/store/src/query.rs::parse_query` and
    `crates/store/examples/query_cli.rs` output 100%.
    """
    tokens, tok_err = _tokenize_query(text)
    if tok_err is not None or tokens is None:
        return {"ok": False, "error": tok_err or "invalid query"}

    include_tags: list[str] = []
    exclude_tags: list[str] = []
    rating: str | None = None
    media: str | None = None
    kind: str | None = None
    include_folders: list[str] = []
    exclude_folders: list[str] = []
    order: str = "date"
    show_pages: bool = False

    for raw in tokens:
        if raw.startswith("-"):
            rest = raw[1:]
            if not rest:
                return {"ok": False, "error": "empty negation token"}
            negated = True
            token = rest
        else:
            negated = False
            token = raw

        if ":" in token:
            key_raw, val_part = token.split(":", 1)
            key = _ascii_lower(key_raw)
            if key in _KNOWN_KEYS:
                if len(val_part) >= 2 and val_part.startswith('"') and val_part.endswith('"'):
                    val_raw = val_part[1:-1]
                else:
                    val_raw = val_part
                val_lower = _ascii_lower(val_raw)
                if val_raw == "":
                    return {"ok": False, "error": f"invalid value for {key}: "}

                if key == "folder":
                    if len(val_raw.encode("utf-8")) > 64:
                        return {"ok": False, "error": f"invalid value for {key}: {val_raw}"}
                    if negated:
                        _push_unique(exclude_folders, val_lower)
                    else:
                        _push_unique(include_folders, val_lower)
                elif key == "rating":
                    if negated:
                        return {"ok": False, "error": f"negated key:value is not allowed: {raw}"}
                    norm = _RATING_MAP.get(val_lower)
                    if norm is None:
                        return {"ok": False, "error": f"invalid value for {key}: {val_raw}"}
                    rating = norm
                elif key == "media":
                    if negated:
                        return {"ok": False, "error": f"negated key:value is not allowed: {raw}"}
                    if val_lower not in _MEDIA_SET:
                        return {"ok": False, "error": f"invalid value for {key}: {val_raw}"}
                    media = val_lower
                elif key == "type":
                    if negated:
                        return {"ok": False, "error": f"negated key:value is not allowed: {raw}"}
                    norm_t = _TYPE_MAP.get(val_lower)
                    if norm_t is None:
                        return {"ok": False, "error": f"invalid value for {key}: {val_raw}"}
                    kind = norm_t
                elif key == "order":
                    if negated:
                        return {"ok": False, "error": f"negated key:value is not allowed: {raw}"}
                    if val_lower not in _ORDER_SET:
                        return {"ok": False, "error": f"invalid value for {key}: {val_raw}"}
                    order = val_lower
                elif key == "show":
                    if negated:
                        return {"ok": False, "error": f"negated key:value is not allowed: {raw}"}
                    if val_lower in ("pages", "all"):
                        show_pages = True
                    else:
                        return {"ok": False, "error": f"invalid value for {key}: {val_raw}"}
                continue
        tag = _ascii_lower(token)
        if not _is_valid_tag(tag):
            return {"ok": False, "error": f"invalid tag token: {raw}"}
        if negated:
            _push_unique(exclude_tags, tag)
        else:
            _push_unique(include_tags, tag)

    return {
        "ok": True,
        "include_tags": include_tags,
        "exclude_tags": exclude_tags,
        "rating": rating,
        "media": media,
        "kind": kind,
        "include_folders": include_folders,
        "exclude_folders": exclude_folders,
        "order": order,
        "show_pages": show_pages,
    }


def build_where_clause(parsed: dict[str, Any]) -> tuple[str, list[Any]]:
    """Build SQL WHERE clause + bind parameters matching crates/store/src/store.rs."""
    clauses: list[str] = ["1=1"]
    binds: list[Any] = []

    if parsed.get("rating") is not None:
        clauses.append("i.rating = ?")
        binds.append(parsed["rating"])
    if parsed.get("media") is not None:
        clauses.append("i.media = ?")
        binds.append(parsed["media"])
    if parsed.get("kind") is not None:
        if parsed["kind"] == "page":
            clauses.append("i.id IN (SELECT mp.page_item_id FROM manga_pages mp)")
        else:
            clauses.append("i.kind = ?")
            binds.append(parsed["kind"])
    if not parsed.get("show_pages") and parsed.get("kind") != "page" and not parsed.get("include_folders"):
        clauses.append("i.id NOT IN (SELECT mp.page_item_id FROM manga_pages mp)")
    for t in parsed.get("include_tags", []):
        clauses.append(
            "EXISTS(SELECT 1 FROM item_tags it JOIN tags tg ON tg.id = it.tag_id "
            "WHERE it.item_id = i.id AND tg.name = ?)"
        )
        binds.append(t)
    for t in parsed.get("exclude_tags", []):
        clauses.append(
            "NOT EXISTS(SELECT 1 FROM item_tags it JOIN tags tg ON tg.id = it.tag_id "
            "WHERE it.item_id = i.id AND tg.name = ?)"
        )
        binds.append(t)
    for f in parsed.get("include_folders", []):
        clauses.append(
            "EXISTS(SELECT 1 FROM folder_items fi JOIN folders fl ON fl.id = fi.folder_id "
            "WHERE fi.item_id = i.id AND lower(fl.name) = ?)"
        )
        binds.append(f)
    for f in parsed.get("exclude_folders", []):
        clauses.append(
            "NOT EXISTS(SELECT 1 FROM folder_items fi JOIN folders fl ON fl.id = fi.folder_id "
            "WHERE fi.item_id = i.id AND lower(fl.name) = ?)"
        )
        binds.append(f)

    return " AND ".join(clauses), binds


def main(argv: list[str] | None = None) -> int:
    args = sys.argv[1:] if argv is None else argv
    text = " ".join(args)
    result = parse_query(text)
    print(json.dumps(result, separators=(",", ":"), ensure_ascii=False))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
