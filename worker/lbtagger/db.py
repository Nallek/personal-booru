"""SQLite index helper matching crates/store/src/schema.rs 100%."""

from __future__ import annotations

import json
import os
import shutil
import sqlite3
import time
from pathlib import Path
from typing import Any, Iterable

import numpy as np

from .config import (
    INDEX_DB_REL,
    PREVIEWS_REL,
    PROMPT_CACHE_REL,
    SET_ASIDE_REL,
    THUMBS_REL,
    normalize_rel,
)
from .query import build_where_clause, parse_query

SCHEMA_SQL = """
CREATE TABLE IF NOT EXISTS items (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    sha256 TEXT UNIQUE NOT NULL,
    path TEXT NOT NULL,
    kind TEXT NOT NULL,
    media TEXT NOT NULL DEFAULT '2d',
    rating TEXT NOT NULL DEFAULT 'general',
    width INTEGER NOT NULL DEFAULT 0,
    height INTEGER NOT NULL DEFAULT 0,
    duration REAL NOT NULL DEFAULT 0.0,
    size INTEGER NOT NULL DEFAULT 0,
    mtime REAL NOT NULL DEFAULT 0.0,
    added_at INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS idx_items_added ON items(added_at DESC, id DESC);
CREATE INDEX IF NOT EXISTS idx_items_kind_media_rating ON items(kind, media, rating);
CREATE INDEX IF NOT EXISTS idx_items_path ON items(path);

CREATE TABLE IF NOT EXISTS tags (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    name TEXT UNIQUE NOT NULL,
    category TEXT NOT NULL DEFAULT 'general',
    count INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS idx_tags_count ON tags(count DESC, name ASC);

CREATE TABLE IF NOT EXISTS item_tags (
    item_id INTEGER NOT NULL,
    tag_id INTEGER NOT NULL,
    score REAL NOT NULL DEFAULT 1.0,
    source TEXT NOT NULL DEFAULT 'wd',
    PRIMARY KEY (item_id, tag_id),
    FOREIGN KEY (item_id) REFERENCES items(id) ON DELETE CASCADE,
    FOREIGN KEY (tag_id) REFERENCES tags(id) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS idx_item_tags_tag ON item_tags(tag_id, item_id);
CREATE INDEX IF NOT EXISTS idx_item_tags_item_score ON item_tags(item_id, score DESC);

CREATE TABLE IF NOT EXISTS frames (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    item_id INTEGER NOT NULL,
    frame_idx INTEGER NOT NULL,
    t REAL NOT NULL,
    UNIQUE(item_id, frame_idx),
    FOREIGN KEY (item_id) REFERENCES items(id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS frame_tags (
    frame_id INTEGER NOT NULL,
    tag_id INTEGER NOT NULL,
    score REAL NOT NULL,
    PRIMARY KEY (frame_id, tag_id),
    FOREIGN KEY (frame_id) REFERENCES frames(id) ON DELETE CASCADE,
    FOREIGN KEY (tag_id) REFERENCES tags(id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS timelines (
    item_id INTEGER PRIMARY KEY,
    fps REAL NOT NULL,
    frame_count INTEGER NOT NULL,
    FOREIGN KEY (item_id) REFERENCES items(id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS curves (
    item_id INTEGER PRIMARY KEY,
    sample_dt REAL NOT NULL,
    data BLOB NOT NULL,
    FOREIGN KEY (item_id) REFERENCES items(id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS bookmarks (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    item_id INTEGER NOT NULL,
    t REAL NOT NULL,
    label TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    auto INTEGER NOT NULL DEFAULT 0,
    FOREIGN KEY (item_id) REFERENCES items(id) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS idx_bookmarks_item ON bookmarks(item_id, t);

CREATE TABLE IF NOT EXISTS bookmark_gone (
    item_id INTEGER NOT NULL,
    t REAL NOT NULL,
    PRIMARY KEY (item_id, t),
    FOREIGN KEY (item_id) REFERENCES items(id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS loops (
    item_id INTEGER PRIMARY KEY,
    a REAL NOT NULL,
    b REAL NOT NULL,
    FOREIGN KEY (item_id) REFERENCES items(id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS votes (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    item_id INTEGER NOT NULL,
    view TEXT UNIQUE NOT NULL,
    value INTEGER NOT NULL DEFAULT 1,
    query TEXT NOT NULL DEFAULT '',
    at INTEGER NOT NULL,
    FOREIGN KEY (item_id) REFERENCES items(id) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS idx_votes_item ON votes(item_id);

CREATE TABLE IF NOT EXISTS emphasis (
    item_id INTEGER NOT NULL,
    tag_id INTEGER NOT NULL,
    level INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (item_id, tag_id),
    FOREIGN KEY (item_id) REFERENCES items(id) ON DELETE CASCADE,
    FOREIGN KEY (tag_id) REFERENCES tags(id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS rotation (
    item_id INTEGER PRIMARY KEY,
    deg INTEGER NOT NULL DEFAULT 0,
    FOREIGN KEY (item_id) REFERENCES items(id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS tag_removed (
    item_id INTEGER NOT NULL,
    tag_name TEXT NOT NULL,
    PRIMARY KEY (item_id, tag_name),
    FOREIGN KEY (item_id) REFERENCES items(id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS folders (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    name TEXT UNIQUE NOT NULL,
    rule TEXT NOT NULL DEFAULT '',
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_folders_name_lower ON folders(lower(name));

CREATE TABLE IF NOT EXISTS folder_items (
    folder_id INTEGER NOT NULL,
    item_id INTEGER NOT NULL,
    added_at INTEGER NOT NULL,
    how TEXT NOT NULL DEFAULT 'manual',
    PRIMARY KEY (folder_id, item_id),
    FOREIGN KEY (folder_id) REFERENCES folders(id) ON DELETE CASCADE,
    FOREIGN KEY (item_id) REFERENCES items(id) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS idx_folder_items_item ON folder_items(item_id);
CREATE INDEX IF NOT EXISTS idx_folder_items_folder_added ON folder_items(folder_id, added_at DESC, item_id DESC);

CREATE TABLE IF NOT EXISTS folder_removed (
    folder_id INTEGER NOT NULL,
    item_id INTEGER NOT NULL,
    PRIMARY KEY (folder_id, item_id),
    FOREIGN KEY (folder_id) REFERENCES folders(id) ON DELETE CASCADE,
    FOREIGN KEY (item_id) REFERENCES items(id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS unreadable (
    path TEXT PRIMARY KEY,
    size INTEGER NOT NULL,
    mtime REAL NOT NULL,
    error TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS meta (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS site_posts (
    sha256 TEXT NOT NULL,
    site TEXT NOT NULL,
    post TEXT NOT NULL,
    rating TEXT NOT NULL DEFAULT '',
    at INTEGER NOT NULL,
    PRIMARY KEY (sha256, site, post)
);

CREATE TABLE IF NOT EXISTS item_pages (
    sha256 TEXT NOT NULL,
    page TEXT NOT NULL,
    file TEXT NOT NULL,
    at INTEGER NOT NULL,
    PRIMARY KEY (sha256, page, file)
);

CREATE TABLE IF NOT EXISTS item_md5 (
    sha256 TEXT PRIMARY KEY,
    md5 TEXT NOT NULL,
    sha512 TEXT NOT NULL DEFAULT ''
);
CREATE INDEX IF NOT EXISTS idx_item_md5_md5 ON item_md5(md5);
CREATE INDEX IF NOT EXISTS idx_item_md5_sha512 ON item_md5(sha512);

CREATE TABLE IF NOT EXISTS feeds (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    name TEXT NOT NULL,
    pos INTEGER NOT NULL,
    sfw INTEGER NOT NULL DEFAULT 1,
    sources TEXT NOT NULL DEFAULT '[]',
    query TEXT NOT NULL DEFAULT '',
    at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS site_accounts (
    site TEXT PRIMARY KEY,
    user TEXT NOT NULL,
    key TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS phash (
    item_id INTEGER PRIMARY KEY,
    hash INTEGER NOT NULL,
    width INTEGER NOT NULL,
    height INTEGER NOT NULL,
    lossless INTEGER NOT NULL DEFAULT 0,
    size INTEGER NOT NULL DEFAULT 0,
    FOREIGN KEY (item_id) REFERENCES items(id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS vhash (
    item_id INTEGER NOT NULL,
    idx INTEGER NOT NULL,
    t REAL NOT NULL,
    hash INTEGER NOT NULL,
    PRIMARY KEY (item_id, idx),
    FOREIGN KEY (item_id) REFERENCES items(id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS vdense (
    item_id INTEGER NOT NULL,
    idx INTEGER NOT NULL,
    t REAL NOT NULL,
    hash INTEGER NOT NULL,
    PRIMARY KEY (item_id, idx),
    FOREIGN KEY (item_id) REFERENCES items(id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS similar (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    a_id INTEGER NOT NULL,
    b_id INTEGER NOT NULL,
    kind TEXT NOT NULL,
    distance REAL NOT NULL,
    status TEXT NOT NULL DEFAULT 'open',
    created_at INTEGER NOT NULL,
    UNIQUE (a_id, b_id, kind),
    FOREIGN KEY (a_id) REFERENCES items(id) ON DELETE CASCADE,
    FOREIGN KEY (b_id) REFERENCES items(id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS similar_extra (
    similar_id INTEGER PRIMARY KEY,
    info TEXT NOT NULL,
    FOREIGN KEY (similar_id) REFERENCES similar(id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS set_aside (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    kept_item_id INTEGER NOT NULL,
    orig_path TEXT NOT NULL,
    aside_path TEXT NOT NULL,
    sha256 TEXT NOT NULL,
    reason TEXT NOT NULL DEFAULT 'auto_dupe',
    at INTEGER NOT NULL,
    FOREIGN KEY (kept_item_id) REFERENCES items(id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS restored_dupes (
    sha_a TEXT NOT NULL,
    sha_b TEXT NOT NULL,
    PRIMARY KEY (sha_a, sha_b)
);

CREATE TABLE IF NOT EXISTS emb (
    item_id INTEGER PRIMARY KEY,
    vec BLOB NOT NULL,
    FOREIGN KEY (item_id) REFERENCES items(id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS manga_meta (
    series_id INTEGER PRIMARY KEY,
    title TEXT NOT NULL,
    last_page INTEGER NOT NULL DEFAULT 0,
    read_mode TEXT NOT NULL DEFAULT 'single',
    read_dir TEXT NOT NULL DEFAULT 'rtl',
    cover_offset INTEGER NOT NULL DEFAULT 1,
    cover_item_id INTEGER,
    FOREIGN KEY (series_id) REFERENCES items(id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS manga_pages (
    series_id INTEGER NOT NULL,
    page_item_id INTEGER NOT NULL,
    page_order INTEGER NOT NULL,
    chapter TEXT NOT NULL DEFAULT '',
    PRIMARY KEY (series_id, page_item_id),
    FOREIGN KEY (series_id) REFERENCES items(id) ON DELETE CASCADE,
    FOREIGN KEY (page_item_id) REFERENCES items(id) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS idx_manga_pages_order ON manga_pages(series_id, page_order);
CREATE INDEX IF NOT EXISTS idx_manga_pages_item ON manga_pages(page_item_id);
"""

_START_OVER_TABLES = (
    "frame_tags",
    "frames",
    "timelines",
    "curves",
    "bookmarks",
    "bookmark_gone",
    "loops",
    "votes",
    "emphasis",
    "rotation",
    "tag_removed",
    "folder_items",
    "folder_removed",
    "folders",
    "unreadable",
    "site_posts",
    "item_pages",
    "item_md5",
    "phash",
    "vhash",
    "vdense",
    "similar_extra",
    "similar",
    "set_aside",
    "restored_dupes",
    "emb",
    "manga_pages",
    "manga_meta",
    "item_tags",
    "tags",
    "items",
)

_SYMMETRIC_SIMILAR_KINDS = frozenset({"near", "aspect", "mirror", "rot", "video"})


def now_unix() -> int:
    return int(time.time())


def u64_to_i64(val: int) -> int:
    val &= (1 << 64) - 1
    return val - (1 << 64) if val >= (1 << 63) else val


def i64_to_u64(val: int) -> int:
    return val & ((1 << 64) - 1)


def _split_stem_ext(name: str) -> tuple[str, str]:
    dot = name.rfind(".")
    if dot > 0:
        return name[:dot], name[dot:]
    return name, ""


def numbered_collision_path(rel_path: str, n: int) -> str:
    norm = normalize_rel(rel_path)
    if "/" in norm:
        parent, name = norm.rsplit("/", 1)
        stem, ext = _split_stem_ext(name)
        return f"{parent}/{stem} ({n}){ext}"
    stem, ext = _split_stem_ext(norm)
    return f"{stem} ({n}){ext}"


def _move_file_within_mount(src: Path, dst: Path) -> bool:
    if not src.exists():
        return False
    dst.parent.mkdir(parents=True, exist_ok=True)
    try:
        os.replace(src, dst)
    except OSError:
        shutil.copy2(src, dst)
        src.unlink(missing_ok=True)
    return True


def init_connection(conn: sqlite3.Connection) -> None:
    """Configure mandatory safety PRAGMAs and initialize schema without unnecessary writes."""
    conn.execute("PRAGMA temp_store = MEMORY")
    conn.execute("PRAGMA cache_size = -65536")
    conn.execute("PRAGMA busy_timeout = 10000")
    conn.execute("PRAGMA foreign_keys = ON")
    conn.execute("PRAGMA synchronous = NORMAL")
    cur_mode = str((conn.execute("PRAGMA journal_mode").fetchone() or [""])[0]).lower()
    if cur_mode != "wal":
        conn.execute("PRAGMA journal_mode = WAL")
    ready_cnt = int(
        (
            conn.execute(
                "SELECT COUNT(*) FROM sqlite_master WHERE name IN ("
                "'restored_dupes', 'idx_item_tags_item_score', "
                "'idx_folder_items_folder_added', 'idx_folders_name_lower', "
                "'manga_meta', 'manga_pages')"
            ).fetchone()
            or [0]
        )[0]
    )
    if ready_cnt < 6:
        conn.executescript(SCHEMA_SQL)
    ensure_favourites(conn)


def ensure_favourites(conn: sqlite3.Connection) -> int:
    row = conn.execute(
        "SELECT id FROM folders WHERE lower(name) = 'favourites'"
    ).fetchone()
    if row is not None:
        return int(row[0])
    conn.execute(
        "INSERT OR IGNORE INTO folders (name, rule, created_at) "
        "VALUES ('Favourites', '', strftime('%s','now'))"
    )
    row = conn.execute(
        "SELECT id FROM folders WHERE lower(name) = 'favourites'"
    ).fetchone()
    return int(row[0])


def open_connection(db_path: Path | str) -> sqlite3.Connection:
    if str(db_path) != ":memory:":
        p = Path(db_path)
        p.parent.mkdir(parents=True, exist_ok=True)
    conn = sqlite3.connect(str(db_path), timeout=10.0)
    conn.row_factory = sqlite3.Row
    init_connection(conn)
    return conn


class IndexDB:
    """High-level SQLite wrapper for a mount's `.imagetagger/index.db`."""

    def __init__(self, conn: sqlite3.Connection) -> None:
        self.conn = conn

    @classmethod
    def open_mount(cls, mount_root: Path | str) -> "IndexDB":
        db_path = Path(mount_root) / INDEX_DB_REL
        return cls(open_connection(db_path))

    @classmethod
    def open_path(cls, db_path: Path | str) -> "IndexDB":
        return cls(open_connection(db_path))

    @classmethod
    def open_in_memory(cls) -> "IndexDB":
        return cls(open_connection(":memory:"))

    def close(self) -> None:
        self.conn.close()

    def commit(self) -> None:
        self.conn.commit()

    def __enter__(self) -> "IndexDB":
        return self

    def __exit__(self, exc_type, exc, tb) -> None:
        try:
            if exc_type is None:
                self.conn.commit()
            else:
                self.conn.rollback()
        finally:
            self.conn.close()

    # ---- Meta ----

    def get_meta(self, key: str, default: str | None = None) -> str | None:
        row = self.conn.execute("SELECT value FROM meta WHERE key = ?", (key,)).fetchone()
        return row[0] if row else default

    def set_meta(self, key: str, value: str) -> None:
        self.conn.execute(
            "INSERT INTO meta (key, value) VALUES (?, ?) "
            "ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            (key, value),
        )

    # ---- Items & Hashes ----

    def get_item_by_sha(self, sha256: str) -> sqlite3.Row | None:
        return self.conn.execute(
            "SELECT * FROM items WHERE sha256 = ?", (sha256,)
        ).fetchone()

    def get_item_by_id(self, item_id: int) -> sqlite3.Row | None:
        return self.conn.execute(
            "SELECT * FROM items WHERE id = ?", (item_id,)
        ).fetchone()

    def get_item_by_path(self, rel_path: str) -> sqlite3.Row | None:
        return self.conn.execute(
            "SELECT * FROM items WHERE path = ?", (normalize_rel(rel_path),)
        ).fetchone()

    def all_items(self) -> list[sqlite3.Row]:
        return self.conn.execute("SELECT * FROM items ORDER BY id ASC").fetchall()

    def is_unreadable_unchanged(self, rel_path: str, size: int, mtime: float) -> bool:
        row = self.conn.execute(
            "SELECT size, mtime FROM unreadable WHERE path = ?",
            (normalize_rel(rel_path),),
        ).fetchone()
        if not row:
            return False
        return int(row[0]) == int(size) and abs(float(row[1]) - float(mtime)) < 1e-3

    def record_unreadable(self, rel_path: str, size: int, mtime: float, error: str) -> None:
        self.conn.execute(
            "INSERT INTO unreadable (path, size, mtime, error) VALUES (?, ?, ?, ?) "
            "ON CONFLICT(path) DO UPDATE SET size = excluded.size, mtime = excluded.mtime, error = excluded.error",
            (normalize_rel(rel_path), int(size), float(mtime), str(error)[:500]),
        )

    def clear_unreadable(self, rel_path: str) -> None:
        self.conn.execute("DELETE FROM unreadable WHERE path = ?", (normalize_rel(rel_path),))

    def upsert_item(
        self,
        *,
        sha256: str,
        path: str,
        kind: str,
        media: str = "2d",
        rating: str = "general",
        width: int = 0,
        height: int = 0,
        duration: float = 0.0,
        size: int = 0,
        mtime: float = 0.0,
        added_at: int | None = None,
    ) -> int:
        norm_path = normalize_rel(path)
        ts = now_unix() if added_at is None else int(added_at)
        self.conn.execute(
            """
            INSERT INTO items (sha256, path, kind, media, rating, width, height, duration, size, mtime, added_at)
            VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            ON CONFLICT(sha256) DO UPDATE SET
                path = excluded.path,
                kind = excluded.kind,
                media = excluded.media,
                rating = excluded.rating,
                width = excluded.width,
                height = excluded.height,
                duration = excluded.duration,
                size = excluded.size,
                mtime = excluded.mtime
            """,
            (
                sha256,
                norm_path,
                kind,
                media,
                rating,
                int(width),
                int(height),
                float(duration),
                int(size),
                float(mtime),
                ts,
            ),
        )
        row = self.conn.execute(
            "SELECT id FROM items WHERE sha256 = ?", (sha256,)
        ).fetchone()
        self.clear_unreadable(norm_path)
        return int(row[0])

    def upsert_item_hashes(self, sha256: str, md5: str, sha512: str = "") -> None:
        self.conn.execute(
            """
            INSERT INTO item_md5 (sha256, md5, sha512) VALUES (?, ?, ?)
            ON CONFLICT(sha256) DO UPDATE SET
                md5 = excluded.md5,
                sha512 = CASE WHEN excluded.sha512 != '' THEN excluded.sha512 ELSE item_md5.sha512 END
            """,
            (sha256, md5.lower(), sha512.lower()),
        )

    # ---- Tags ----

    def get_removed_tags(self, item_id: int) -> set[str]:
        rows = self.conn.execute(
            "SELECT tag_name FROM tag_removed WHERE item_id = ?", (item_id,)
        ).fetchall()
        return {str(r[0]) for r in rows}

    def get_or_create_tag(self, name: str, category: str = "general") -> int:
        clean = name.strip().lower().replace(" ", "_")
        cat = category if category in ("general", "character", "copyright", "artist") else "general"
        self.conn.execute(
            "INSERT OR IGNORE INTO tags (name, category, count) VALUES (?, ?, 0)",
            (clean, cat),
        )
        # Upgrade category if currently 'general' and a more specific category is provided
        if cat != "general":
            self.conn.execute(
                "UPDATE tags SET category = ? WHERE name = ? AND category = 'general'",
                (cat, clean),
            )
        row = self.conn.execute("SELECT id FROM tags WHERE name = ?", (clean,)).fetchone()
        return int(row[0])

    def upsert_item_tags(
        self,
        item_id: int,
        tags: Iterable[tuple[str, str, float, str]],
        replace_source: str | None = None,
    ) -> int:
        """Upsert `(name, category, score, source)` tags while respecting `tag_removed` and manual tags."""
        removed = self.get_removed_tags(item_id)
        if replace_source is not None:
            self.conn.execute(
                "DELETE FROM item_tags WHERE item_id = ? AND source = ?",
                (item_id, replace_source),
            )

        written = 0
        for name, category, score, source in tags:
            clean = name.strip().lower().replace(" ", "_")
            if not clean or len(clean) > 100:
                continue
            if source != "manual" and clean in removed:
                continue
            tag_id = self.get_or_create_tag(clean, category)
            # Never downgrade a 'manual' tag with 'wd' or 'given'; never downgrade 'given' with 'wd'
            self.conn.execute(
                """
                INSERT INTO item_tags (item_id, tag_id, score, source)
                VALUES (?, ?, ?, ?)
                ON CONFLICT(item_id, tag_id) DO UPDATE SET
                    score = CASE
                        WHEN item_tags.source = 'manual' AND excluded.source != 'manual' THEN item_tags.score
                        WHEN item_tags.source = 'given' AND excluded.source = 'wd' THEN item_tags.score
                        ELSE excluded.score
                    END,
                    source = CASE
                        WHEN item_tags.source = 'manual' THEN 'manual'
                        WHEN item_tags.source = 'given' AND excluded.source = 'wd' THEN 'given'
                        ELSE excluded.source
                    END
                """,
                (item_id, tag_id, float(score), source),
            )
            written += 1
        return written

    def recompute_all_tag_counts(self) -> None:
        self.conn.execute(
            "UPDATE tags SET count = (SELECT COUNT(*) FROM item_tags WHERE tag_id = tags.id)"
        )

    # ---- Frames, Timelines, Curves, Bookmarks ----

    def upsert_frames_and_timeline(
        self,
        item_id: int,
        fps: float,
        frames_data: list[tuple[int, float, list[tuple[str, str, float]]]],
    ) -> None:
        """Replace frames, frame_tags, and timeline row for a video item."""
        self.conn.execute("DELETE FROM frames WHERE item_id = ?", (item_id,))
        for frame_idx, t_sec, f_tags in frames_data:
            cur = self.conn.execute(
                "INSERT INTO frames (item_id, frame_idx, t) VALUES (?, ?, ?)",
                (item_id, int(frame_idx), float(t_sec)),
            )
            frame_id = int(cur.lastrowid)
            for name, category, score in f_tags:
                tag_id = self.get_or_create_tag(name, category)
                self.conn.execute(
                    "INSERT OR REPLACE INTO frame_tags (frame_id, tag_id, score) VALUES (?, ?, ?)",
                    (frame_id, tag_id, float(score)),
                )
        self.conn.execute(
            """
            INSERT INTO timelines (item_id, fps, frame_count) VALUES (?, ?, ?)
            ON CONFLICT(item_id) DO UPDATE SET fps = excluded.fps, frame_count = excluded.frame_count
            """,
            (item_id, float(fps), len(frames_data)),
        )

    def upsert_curve(self, item_id: int, sample_dt: float, values: Iterable[float]) -> None:
        arr = np.asarray(list(values), dtype="<f2")
        self.conn.execute(
            """
            INSERT INTO curves (item_id, sample_dt, data) VALUES (?, ?, ?)
            ON CONFLICT(item_id) DO UPDATE SET sample_dt = excluded.sample_dt, data = excluded.data
            """,
            (item_id, float(sample_dt), arr.tobytes()),
        )

    def upsert_auto_bookmarks(
        self,
        item_id: int,
        chapters: list[tuple[float, str]],
        guard_s: float = 1.0,
    ) -> int:
        """Replace auto bookmarks while respecting 1s guards around user bookmarks and bookmark_gone."""
        user_ts = [
            float(r[0])
            for r in self.conn.execute(
                "SELECT t FROM bookmarks WHERE item_id = ? AND auto = 0", (item_id,)
            ).fetchall()
        ]
        gone_ts = [
            float(r[0])
            for r in self.conn.execute(
                "SELECT t FROM bookmark_gone WHERE item_id = ?", (item_id,)
            ).fetchall()
        ]
        blocked = user_ts + gone_ts

        self.conn.execute(
            "DELETE FROM bookmarks WHERE item_id = ? AND auto = 1", (item_id,)
        )

        inserted = 0
        now = now_unix()
        for t_sec, label in chapters:
            t_val = max(0.0, float(t_sec))
            if any(abs(t_val - bt) <= guard_s for bt in blocked):
                continue
            lbl = label.strip()[:100] or "Scene"
            self.conn.execute(
                "INSERT INTO bookmarks (item_id, t, label, created_at, auto) VALUES (?, ?, ?, ?, 1)",
                (item_id, t_val, lbl, now),
            )
            inserted += 1
        return inserted

    # ---- Given metadata ----

    def upsert_site_post(self, sha256: str, site: str, post: str, rating: str = "") -> None:
        self.conn.execute(
            """
            INSERT INTO site_posts (sha256, site, post, rating, at) VALUES (?, ?, ?, ?, ?)
            ON CONFLICT(sha256, site, post) DO UPDATE SET rating = excluded.rating, at = excluded.at
            """,
            (sha256, site.strip().lower(), str(post).strip(), rating.strip().lower(), now_unix()),
        )

    def upsert_item_page(self, sha256: str, page: str, file_url: str) -> None:
        self.conn.execute(
            """
            INSERT INTO item_pages (sha256, page, file, at) VALUES (?, ?, ?, ?)
            ON CONFLICT(sha256, page, file) DO UPDATE SET at = excluded.at
            """,
            (sha256, page.strip(), file_url.strip(), now_unix()),
        )

    # ---- Perceptual hashes & embeddings ----

    def upsert_phash(
        self,
        item_id: int,
        hash_u64: int,
        width: int,
        height: int,
        lossless: bool,
        size: int,
    ) -> None:
        self.conn.execute(
            """
            INSERT INTO phash (item_id, hash, width, height, lossless, size)
            VALUES (?, ?, ?, ?, ?, ?)
            ON CONFLICT(item_id) DO UPDATE SET
                hash = excluded.hash,
                width = excluded.width,
                height = excluded.height,
                lossless = excluded.lossless,
                size = excluded.size
            """,
            (
                item_id,
                u64_to_i64(hash_u64),
                int(width),
                int(height),
                1 if lossless else 0,
                int(size),
            ),
        )

    def upsert_vhash(self, item_id: int, entries: list[tuple[int, float, int]]) -> None:
        self.conn.execute("DELETE FROM vhash WHERE item_id = ?", (item_id,))
        self.conn.executemany(
            "INSERT INTO vhash (item_id, idx, t, hash) VALUES (?, ?, ?, ?)",
            [(item_id, int(idx), float(t), u64_to_i64(h)) for idx, t, h in entries],
        )

    def upsert_vdense(self, item_id: int, entries: list[tuple[int, float, int]]) -> None:
        self.conn.execute("DELETE FROM vdense WHERE item_id = ?", (item_id,))
        self.conn.executemany(
            "INSERT INTO vdense (item_id, idx, t, hash) VALUES (?, ?, ?, ?)",
            [(item_id, int(idx), float(t), u64_to_i64(h)) for idx, t, h in entries],
        )

    def upsert_emb(self, item_id: int, vec: np.ndarray) -> None:
        arr = np.asarray(vec, dtype="<f4").reshape(-1)
        norm = float(np.linalg.norm(arr))
        if norm > 0.0:
            arr = arr / norm
        self.conn.execute(
            """
            INSERT INTO emb (item_id, vec) VALUES (?, ?)
            ON CONFLICT(item_id) DO UPDATE SET vec = excluded.vec
            """,
            (item_id, arr.tobytes()),
        )

    def get_all_embeddings(self) -> list[tuple[int, np.ndarray]]:
        rows = self.conn.execute("SELECT item_id, vec FROM emb").fetchall()
        out: list[tuple[int, np.ndarray]] = []
        for item_id, blob in rows:
            vec = np.frombuffer(blob, dtype="<f4").copy()
            out.append((int(item_id), vec))
        return out

    # ---- Similar & Set-aside ----

    def record_similar(
        self,
        a_id: int,
        b_id: int,
        kind: str,
        distance: float,
        extra: dict[str, Any] | None = None,
    ) -> int | None:
        if a_id == b_id:
            return None
        if kind in _SYMMETRIC_SIMILAR_KINDS and a_id > b_id:
            a_id, b_id = b_id, a_id

        # Respect owner decisions ('not_dup' or 'both') in either direction
        existing = self.conn.execute(
            """
            SELECT id, status FROM similar
            WHERE ((a_id = ? AND b_id = ?) OR (a_id = ? AND b_id = ?)) AND kind = ?
            """,
            (a_id, b_id, b_id, a_id, kind),
        ).fetchone()
        if existing:
            if existing[1] in ("not_dup", "both", "keep_a", "keep_b"):
                return None
            sim_id = int(existing[0])
            self.conn.execute(
                "UPDATE similar SET distance = ? WHERE id = ?",
                (float(distance), sim_id),
            )
            if extra is not None:
                self.conn.execute(
                    """
                    INSERT INTO similar_extra (similar_id, info) VALUES (?, ?)
                    ON CONFLICT(similar_id) DO UPDATE SET info = excluded.info
                    """,
                    (sim_id, json.dumps(extra, separators=(",", ":"))),
                )
            return None
        else:
            # Also check if owner marked this exact pair as not_dup / both under any kind
            dismissed = self.conn.execute(
                """
                SELECT 1 FROM similar
                WHERE ((a_id = ? AND b_id = ?) OR (a_id = ? AND b_id = ?))
                  AND status IN ('not_dup', 'both')
                LIMIT 1
                """,
                (a_id, b_id, b_id, a_id),
            ).fetchone()
            if dismissed:
                return None
            cur = self.conn.execute(
                """
                INSERT INTO similar (a_id, b_id, kind, distance, status, created_at)
                VALUES (?, ?, ?, ?, 'open', ?)
                """,
                (a_id, b_id, kind, float(distance), now_unix()),
            )
            sim_id = int(cur.lastrowid)

        if extra is not None:
            self.conn.execute(
                """
                INSERT INTO similar_extra (similar_id, info) VALUES (?, ?)
                ON CONFLICT(similar_id) DO UPDATE SET info = excluded.info
                """,
                (sim_id, json.dumps(extra, separators=(",", ":"))),
            )
        return sim_id

    def set_aside_item(
        self,
        kept_id: int,
        drop_id: int,
        reason: str = "auto_dupe",
        mount_root: Path | None = None,
    ) -> str:
        """Migrate owner metadata from drop_id to kept_id, move file to set-aside, delete drop_id."""
        if kept_id == drop_id:
            raise ValueError("kept_id and drop_id must differ")

        self.conn.execute(
            """
            INSERT OR IGNORE INTO folder_items (folder_id, item_id, added_at, how)
            SELECT folder_id, ?, added_at, how FROM folder_items WHERE item_id = ?
            """,
            (kept_id, drop_id),
        )
        self.conn.execute(
            "UPDATE votes SET item_id = ? WHERE item_id = ?",
            (kept_id, drop_id),
        )
        self.conn.execute(
            """
            INSERT INTO emphasis (item_id, tag_id, level)
            SELECT ?, tag_id, level FROM emphasis WHERE item_id = ?
            ON CONFLICT(item_id, tag_id) DO UPDATE SET level = MAX(emphasis.level, excluded.level)
            """,
            (kept_id, drop_id),
        )
        self.conn.execute(
            """
            INSERT INTO item_tags (item_id, tag_id, score, source)
            SELECT ?, tag_id, score, source FROM item_tags WHERE item_id = ? AND source = 'manual'
            ON CONFLICT(item_id, tag_id) DO UPDATE SET source = 'manual', score = 1.0
            """,
            (kept_id, drop_id),
        )

        row = self.conn.execute(
            "SELECT sha256, path FROM items WHERE id = ?", (drop_id,)
        ).fetchone()
        if not row:
            raise LookupError(f"item {drop_id} not found")
        sha256, orig_path = str(row[0]), str(row[1])
        fname = Path(orig_path).name or "file"
        aside_rel = f"{SET_ASIDE_REL}/{sha256[:12]}_{fname}"

        if mount_root is not None:
            root = Path(mount_root)
            src = root / orig_path
            dst = root / aside_rel
            if dst.exists():
                n = 2
                while True:
                    cand = numbered_collision_path(aside_rel, n)
                    if not (root / cand).exists():
                        aside_rel = cand
                        dst = root / cand
                        break
                    n += 1
            _move_file_within_mount(src, dst)

        self.conn.execute(
            """
            INSERT INTO set_aside (kept_item_id, orig_path, aside_path, sha256, reason, at)
            VALUES (?, ?, ?, ?, ?, ?)
            """,
            (kept_id, orig_path, aside_rel, sha256, reason, now_unix()),
        )
        self.conn.execute("DELETE FROM items WHERE id = ?", (drop_id,))
        self.recompute_all_tag_counts()
        return aside_rel

    def restore_set_aside(self, set_aside_id: int, mount_root: Path | str | None = None) -> str:
        """Restore a set-aside file to its original path (with collision numbering) and remember the pair."""
        row = self.conn.execute(
            "SELECT kept_item_id, orig_path, aside_path, sha256 FROM set_aside WHERE id = ?",
            (set_aside_id,),
        ).fetchone()
        if not row:
            raise LookupError(f"set_aside {set_aside_id} not found")
        kept_id, orig_path, aside_path, restored_sha = int(row[0]), str(row[1]), str(row[2]), str(row[3])
        krow = self.conn.execute("SELECT sha256 FROM items WHERE id = ?", (kept_id,)).fetchone()
        kept_sha = str(krow[0]) if krow else None

        restored_rel = orig_path
        if mount_root is not None:
            root = Path(mount_root)
            src = root / aside_path
            dst = root / orig_path
            if dst.exists():
                n = 2
                while True:
                    cand = numbered_collision_path(orig_path, n)
                    if not (root / cand).exists():
                        restored_rel = cand
                        dst = root / cand
                        break
                    n += 1
            if src.exists():
                _move_file_within_mount(src, dst)

        if kept_sha:
            sha_a, sha_b = (kept_sha, restored_sha) if kept_sha <= restored_sha else (restored_sha, kept_sha)
            self.conn.execute(
                "INSERT OR IGNORE INTO restored_dupes (sha_a, sha_b) VALUES (?, ?)",
                (sha_a, sha_b),
            )
        self.conn.execute("DELETE FROM set_aside WHERE id = ?", (set_aside_id,))
        return restored_rel

    # ---- Folder Auto-Add Rules ----

    def apply_folder_rules_for_item(self, item_id: int) -> int:
        """Evaluate every folder with a non-empty rule for a single item, respecting folder_removed."""
        rules = self.conn.execute(
            "SELECT id, rule FROM folders WHERE rule != ''"
        ).fetchall()
        added = 0
        now = now_unix()
        for folder_id, rule in rules:
            parsed = parse_query(str(rule))
            if not parsed.get("ok"):
                continue
            where_sql, binds = build_where_clause(parsed)
            sql = (
                f"SELECT 1 FROM items i "
                f"WHERE i.id = ? AND ({where_sql}) "
                f"AND NOT EXISTS (SELECT 1 FROM folder_removed fr WHERE fr.folder_id = ? AND fr.item_id = i.id)"
            )
            matched = self.conn.execute(sql, [item_id, *binds, folder_id]).fetchone()
            if matched is not None:
                cur = self.conn.execute(
                    "INSERT OR IGNORE INTO folder_items (folder_id, item_id, added_at, how) "
                    "VALUES (?, ?, ?, 'rule')",
                    (folder_id, item_id, now),
                )
                added += cur.rowcount
        return added

    def apply_all_folder_rules(self) -> int:
        """Evaluate all folder rules across all items, respecting folder_removed."""
        rules = self.conn.execute(
            "SELECT id, rule FROM folders WHERE rule != ''"
        ).fetchall()
        added = 0
        now = now_unix()
        for folder_id, rule in rules:
            parsed = parse_query(str(rule))
            if not parsed.get("ok"):
                continue
            where_sql, binds = build_where_clause(parsed)
            sql = (
                f"SELECT i.id FROM items i "
                f"WHERE ({where_sql}) "
                f"AND NOT EXISTS (SELECT 1 FROM folder_removed fr WHERE fr.folder_id = ? AND fr.item_id = i.id) "
                f"AND NOT EXISTS (SELECT 1 FROM folder_items fi WHERE fi.folder_id = ? AND fi.item_id = i.id)"
            )
            rows = self.conn.execute(sql, [*binds, folder_id, folder_id]).fetchall()
            for (iid,) in rows:
                cur = self.conn.execute(
                    "INSERT OR IGNORE INTO folder_items (folder_id, item_id, added_at, how) "
                    "VALUES (?, ?, ?, 'rule')",
                    (folder_id, int(iid), now),
                )
                added += cur.rowcount
        return added

    # ---- Start Over (True Zero) ----

    def start_over(self, mount_root: Path | str | None = None) -> dict[str, int]:
        """Restore set-aside files, clear derived caches, wipe all tables except feeds/site_accounts/meta."""
        restored_aside = 0
        if mount_root is not None:
            root = Path(mount_root)
            rows = self.conn.execute(
                "SELECT orig_path, aside_path FROM set_aside ORDER BY id ASC"
            ).fetchall()
            for orig_path, aside_path in rows:
                src = root / str(aside_path)
                if not src.exists():
                    continue
                target_rel = normalize_rel(str(orig_path))
                dst = root / target_rel
                if dst.exists():
                    n = 2
                    while True:
                        cand = numbered_collision_path(target_rel, n)
                        if not (root / cand).exists():
                            dst = root / cand
                            break
                        n += 1
                if _move_file_within_mount(src, dst):
                    restored_aside += 1

            # Also restore any orphaned files left in .imagetagger/set-aside/
            aside_dir = root / SET_ASIDE_REL
            if aside_dir.is_dir():
                for child in sorted(aside_dir.iterdir()):
                    if not child.is_file():
                        continue
                    name = child.name
                    # Strip leading `<12hex>_` prefix if present
                    if len(name) > 13 and name[12] == "_":
                        name = name[13:]
                    dst = root / name
                    if dst.exists():
                        n = 2
                        while True:
                            cand = numbered_collision_path(name, n)
                            if not (root / cand).exists():
                                dst = root / cand
                                break
                            n += 1
                    if _move_file_within_mount(child, dst):
                        restored_aside += 1

            # Clear thumbs, previews, and prompt caches
            for cache_rel in (THUMBS_REL, PREVIEWS_REL):
                cdir = root / cache_rel
                if cdir.is_dir():
                    for p in cdir.iterdir():
                        if p.is_file():
                            p.unlink(missing_ok=True)
                        elif p.is_dir():
                            shutil.rmtree(p, ignore_errors=True)
            prompt_cache = root / PROMPT_CACHE_REL
            if prompt_cache.exists():
                prompt_cache.unlink(missing_ok=True)
            idx_dir = root / ".imagetagger"
            if idx_dir.is_dir():
                for npz in idx_dir.glob("prompt_cache*.npz"):
                    npz.unlink(missing_ok=True)

        cleared_items = int(
            self.conn.execute("SELECT COUNT(*) FROM items").fetchone()[0]
        )

        # Must commit any open transaction before VACUUM
        self.conn.commit()
        self.conn.execute("PRAGMA foreign_keys = OFF")
        for tbl in _START_OVER_TABLES:
            self.conn.execute(f"DELETE FROM {tbl}")
        try:
            self.conn.execute("DELETE FROM sqlite_sequence WHERE name NOT IN ('feeds')")
        except sqlite3.OperationalError:
            pass
        self.conn.execute("PRAGMA foreign_keys = ON")
        ensure_favourites(self.conn)
        self.conn.commit()
        self.conn.execute("PRAGMA wal_checkpoint(TRUNCATE)")
        self.conn.execute("VACUUM")

        return {
            "restored_aside": restored_aside,
            "cleared_items": cleared_items,
        }

    def sync_dirty_manga_tags(
        self,
        series_ids: set[int] | list[int] | None = None,
        *,
        recompute_counts: bool = True,
    ) -> int:
        """Recompute merged tags, max rating, and total size for affected manga series from their pages.

        Respects explicit `tag_removed` entries on the series and preserves any higher rating already set.
        """
        if series_ids is not None:
            sids = sorted({int(x) for x in series_ids})
        else:
            rows = self.conn.execute("SELECT series_id FROM manga_meta").fetchall()
            sids = [int(r[0]) for r in rows]
        if not sids:
            return 0
        rating_rank = {"general": 1, "sensitive": 2, "questionable": 3, "explicit": 4}
        for sid in sids:
            self.conn.execute(
                "DELETE FROM item_tags WHERE item_id = ? AND source != 'manual'",
                (sid,),
            )
            self.conn.execute(
                """INSERT INTO item_tags (item_id, tag_id, score, source)
                   SELECT ?, it.tag_id, MAX(it.score), 'manga_merged'
                   FROM manga_pages mp
                   JOIN item_tags it ON it.item_id = mp.page_item_id
                   JOIN tags tg ON tg.id = it.tag_id
                   WHERE mp.series_id = ?
                     AND NOT EXISTS (
                         SELECT 1 FROM tag_removed tr
                         WHERE tr.item_id = ? AND tr.tag_name = tg.name
                     )
                   GROUP BY it.tag_id
                   ON CONFLICT(item_id, tag_id) DO UPDATE SET
                     score = MAX(item_tags.score, excluded.score)""",
                (sid, sid, sid),
            )
            row_agg = self.conn.execute(
                """SELECT COALESCE(SUM(p.size), 0),
                          CASE MAX(CASE p.rating
                              WHEN 'explicit' THEN 4
                              WHEN 'questionable' THEN 3
                              WHEN 'sensitive' THEN 2
                              ELSE 1 END)
                            WHEN 4 THEN 'explicit'
                            WHEN 3 THEN 'questionable'
                            WHEN 2 THEN 'sensitive'
                            ELSE 'general'
                          END
                   FROM manga_pages mp
                   JOIN items p ON p.id = mp.page_item_id
                   WHERE mp.series_id = ?""",
                (sid,),
            ).fetchone()
            cur_row = self.conn.execute(
                "SELECT rating FROM items WHERE id = ?",
                (sid,),
            ).fetchone()
            cur_rating = str(cur_row[0]) if cur_row else "general"
            if row_agg:
                page_rating = str(row_agg[1] or "general")
                final_rating = (
                    cur_rating
                    if rating_rank.get(cur_rating, 1) >= rating_rank.get(page_rating, 1)
                    else page_rating
                )
                self.conn.execute(
                    "UPDATE items SET size = ?, rating = ? WHERE id = ?",
                    (int(row_agg[0] or 0), final_rating, sid),
                )
            self.apply_folder_rules_for_item(sid)
        if recompute_counts:
            self.recompute_all_tag_counts()
        return len(sids)
