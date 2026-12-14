"""Unit tests for lbtagger.db and lbtagger.given."""

from __future__ import annotations

import tempfile
import unittest
from pathlib import Path

from lbtagger.config import PREVIEWS_REL, PROMPT_CACHE_REL, THUMBS_REL
from lbtagger.db import IndexDB
from lbtagger.given import normalize_given, persist_given


class TestIndexDB(unittest.TestCase):
    def test_pragmas_and_schema(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            with IndexDB.open_mount(root) as db:
                temp_store = db.conn.execute("PRAGMA temp_store").fetchone()[0]
                journal = db.conn.execute("PRAGMA journal_mode").fetchone()[0]
                fk = db.conn.execute("PRAGMA foreign_keys").fetchone()[0]
                busy = db.conn.execute("PRAGMA busy_timeout").fetchone()[0]

                self.assertEqual(int(temp_store), 2)  # MEMORY
                self.assertEqual(str(journal).lower(), "wal")
                self.assertEqual(int(fk), 1)
                self.assertEqual(int(busy), 10000)

                fav = db.conn.execute(
                    "SELECT name FROM folders WHERE lower(name) = 'favourites'"
                ).fetchone()
                self.assertIsNotNone(fav)

    def test_tags_precedence_and_tag_removed(self) -> None:
        with IndexDB.open_in_memory() as db:
            item_id = db.upsert_item(sha256="a" * 64, path="pic.png", kind="image")
            db.upsert_item_tags(
                item_id,
                [
                    ("sky", "general", 0.8, "wd"),
                    ("hero", "character", 0.9, "wd"),
                ],
            )
            # Manual tag overrides wd and is not downgraded by subsequent wd run
            db.upsert_item_tags(item_id, [("sky", "general", 1.0, "manual")])
            db.upsert_item_tags(item_id, [("sky", "general", 0.4, "wd")])
            row = db.conn.execute(
                "SELECT it.score, it.source FROM item_tags it JOIN tags t ON t.id = it.tag_id "
                "WHERE it.item_id = ? AND t.name = 'sky'",
                (item_id,),
            ).fetchone()
            self.assertEqual(row[1], "manual")
            self.assertAlmostEqual(float(row[0]), 1.0)

            # Tombstone in tag_removed blocks re-adding non-manual tag
            db.conn.execute(
                "INSERT INTO tag_removed (item_id, tag_name) VALUES (?, ?)",
                (item_id, "blocked_tag"),
            )
            db.upsert_item_tags(item_id, [("blocked_tag", "general", 0.95, "wd")])
            exists = db.conn.execute(
                "SELECT 1 FROM item_tags it JOIN tags t ON t.id = it.tag_id "
                "WHERE it.item_id = ? AND t.name = 'blocked_tag'",
                (item_id,),
            ).fetchone()
            self.assertIsNone(exists)

    def test_given_drops_meta_and_persists_blocks(self) -> None:
        raw = [
            {
                "site": "Danbooru",
                "post": "12345",
                "rating": "s",
                "tags": {
                    "general": ["Blue Sky", "clouds"],
                    "character": ["mascot"],
                    "copyright": ["original"],
                    "artist": ["painter_one"],
                    "meta": ["highres", "commentary_request"],
                },
            },
            {
                "page": "https://example.test/post/12345",
                "file": "https://cdn.example.test/image.png",
            },
        ]
        norm = normalize_given(raw)
        tag_names = {t[0] for t in norm["tags"]}
        self.assertIn("blue_sky", tag_names)
        self.assertIn("mascot", tag_names)
        self.assertIn("original", tag_names)
        self.assertIn("painter_one", tag_names)
        self.assertNotIn("highres", tag_names)
        self.assertNotIn("commentary_request", tag_names)

        with IndexDB.open_in_memory() as db:
            sha = "b" * 64
            item_id = db.upsert_item(sha256=sha, path="x.png", kind="image")
            persist_given(db, sha, item_id, raw)
            sp = db.conn.execute(
                "SELECT site, post, rating FROM site_posts WHERE sha256 = ?", (sha,)
            ).fetchone()
            self.assertEqual((sp[0], sp[1], sp[2]), ("danbooru", "12345", "sensitive"))
            pg = db.conn.execute(
                "SELECT page, file FROM item_pages WHERE sha256 = ?", (sha,)
            ).fetchone()
            self.assertEqual(pg[0], "https://example.test/post/12345")
            item = db.get_item_by_id(item_id)
            self.assertEqual(item["rating"], "sensitive")

    def test_folder_rules_and_folder_removed(self) -> None:
        with IndexDB.open_in_memory() as db:
            cur = db.conn.execute(
                "INSERT INTO folders (name, rule, created_at) VALUES ('Skies', 'sky rating:g', 100)"
            )
            fid = int(cur.lastrowid)
            id1 = db.upsert_item(sha256="1" * 64, path="a.png", kind="image", rating="general")
            id2 = db.upsert_item(sha256="2" * 64, path="b.png", kind="image", rating="general")
            db.upsert_item_tags(id1, [("sky", "general", 0.9, "wd")])
            db.upsert_item_tags(id2, [("sky", "general", 0.9, "wd")])
            # Mark id2 as removed from Skies folder
            db.conn.execute(
                "INSERT INTO folder_removed (folder_id, item_id) VALUES (?, ?)", (fid, id2)
            )
            added = db.apply_all_folder_rules()
            self.assertEqual(added, 1)
            members = [
                r[0]
                for r in db.conn.execute(
                    "SELECT item_id FROM folder_items WHERE folder_id = ?", (fid,)
                ).fetchall()
            ]
            self.assertEqual(members, [id1])

    def test_start_over_restores_aside_with_collision_and_preserves_feeds(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            (root / "pic.png").write_bytes(b"kept-image")
            (root / "dup.png").write_bytes(b"aside-image")
            (root / THUMBS_REL).mkdir(parents=True, exist_ok=True)
            (root / THUMBS_REL / "dummy.jpg").write_bytes(b"thumb")
            (root / PREVIEWS_REL).mkdir(parents=True, exist_ok=True)
            (root / PREVIEWS_REL / "dummy.webm").write_bytes(b"prev")
            (root / PROMPT_CACHE_REL).write_bytes(b"npz")

            with IndexDB.open_mount(root) as db:
                db.set_meta("schema_v", "1")
                db.conn.execute(
                    "INSERT INTO feeds (name, pos, sfw, sources, query, at) VALUES ('Main', 0, 1, '[]', 'sky', 1)"
                )
                db.conn.execute(
                    "INSERT INTO site_accounts (site, user, key) VALUES ('danbooru', 'u', 'k')"
                )
                id_keep = db.upsert_item(sha256="c" * 64, path="pic.png", kind="image")
                id_drop = db.upsert_item(sha256="d" * 64, path="dup.png", kind="image")
                db.set_aside_item(id_keep, id_drop, reason="auto_dupe", mount_root=root)
                self.assertFalse((root / "dup.png").exists())

                # Create a collision at original path `dup.png` before start_over
                (root / "dup.png").write_bytes(b"new-file-at-dup")

                res = db.start_over(root)
                self.assertEqual(res["restored_aside"], 1)
                self.assertTrue((root / "dup.png").exists())
                self.assertTrue((root / "dup (2).png").exists())
                self.assertEqual((root / "dup (2).png").read_bytes(), b"aside-image")

                # Derived caches cleared
                self.assertFalse((root / THUMBS_REL / "dummy.jpg").exists())
                self.assertFalse((root / PREVIEWS_REL / "dummy.webm").exists())
                self.assertFalse((root / PROMPT_CACHE_REL).exists())

                # Items wiped, feeds/site_accounts/meta preserved, Favourites recreated
                self.assertEqual(db.conn.execute("SELECT COUNT(*) FROM items").fetchone()[0], 0)
                self.assertEqual(db.conn.execute("SELECT COUNT(*) FROM feeds").fetchone()[0], 1)
                self.assertEqual(
                    db.conn.execute("SELECT COUNT(*) FROM site_accounts").fetchone()[0], 1
                )
                self.assertEqual(db.get_meta("schema_v"), "1")
                self.assertIsNotNone(
                    db.conn.execute(
                        "SELECT id FROM folders WHERE lower(name) = 'favourites'"
                    ).fetchone()
                )


if __name__ == "__main__":
    unittest.main()
