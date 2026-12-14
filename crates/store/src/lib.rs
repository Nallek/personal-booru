pub mod query;
pub mod schema;
pub mod store;

pub use query::{parse_query, ParsedQuery, QueryError, PAGE_SIZE};
pub use store::{
    Bookmark, FeedLibraryMatch, FeedMatchIndex, FeedRecord, Folder, ItemDetail, ItemPageLink,
    ItemSummary, ItemTag, LoopRange, MangaDetail, MangaPageEntry, Result, SearchResult,
    SetAsideEntry, SimilarPair, SiteAccount, SitePost, Store, StoreError, TagCount,
    UnreadableEntry,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_parser_basics_and_rejections() {
        let q = parse_query("cat_ears -blurry rating:safe media:2d type:image folder:Favourites -folder:Archive order:likes").unwrap();
        assert_eq!(q.include_tags, vec!["cat_ears"]);
        assert_eq!(q.exclude_tags, vec!["blurry"]);
        assert_eq!(q.rating.as_deref(), Some("general"));
        assert_eq!(q.media.as_deref(), Some("2d"));
        assert_eq!(q.kind.as_deref(), Some("image"));
        assert_eq!(q.include_folders, vec!["favourites"]);
        assert_eq!(q.exclude_folders, vec!["archive"]);
        assert_eq!(q.order, "likes");

        // Real Danbooru / Unicode tags containing punctuation or non-filter colons are accepted as tags
        let special = parse_query("^_^ >_< :d re:zero steins;gate d&d").unwrap();
        assert_eq!(
            special.include_tags,
            vec!["^_^", ">_<", ":d", "re:zero", "steins;gate", "d&d"]
        );

        // Invalid queries
        assert!(parse_query("-").is_err());
        assert!(parse_query("-rating:g").is_err());
        assert!(parse_query("-media:photo").is_err());
        assert!(parse_query("-type:video").is_err());
        assert!(parse_query("-order:date").is_err());
        assert!(parse_query("show:invalid").is_err());
        assert!(parse_query("rating:invalid").is_err());
        assert!(parse_query("media:4d").is_err());
        assert!(parse_query("type:audio").is_err());
        assert!(parse_query("order:random").is_err());
    }

    #[test]
    fn store_crud_folders_rules_and_start_over() {
        let s = Store::open_in_memory().unwrap();
        s.conn()
            .execute(
                "INSERT INTO items (sha256, path, kind, media, rating, width, height, size, added_at)
                 VALUES ('aaa111', 'sfw/cat.png', 'image', '2d', 'general', 800, 600, 12345, 1000)",
                [],
            )
            .unwrap();
        let item_id = s.conn().last_insert_rowid();
        s.conn()
            .execute(
                "INSERT INTO item_md5 (sha256, md5, sha512) VALUES ('aaa111', 'deadbeef', 'cafebabe')",
                [],
            )
            .unwrap();
        assert!(s.has_md5_or_sha512(Some("DEADBEEF"), None).unwrap());
        assert!(s.has_md5_or_sha512(None, Some("cafebabe")).unwrap());

        s.add_manual_tag(item_id, "Blue Sky", "general").unwrap();
        s.set_emphasis(item_id, 1, 3).unwrap();
        assert_eq!(s.record_vote(item_id, "view-1", 1, "blue_sky").unwrap(), 1);
        assert_eq!(s.record_vote(item_id, "view-1", 1, "blue_sky").unwrap(), 1); // idempotent per view

        let res = s.search("blue_sky rating:g", 0, None).unwrap();
        assert_eq!(res.total, 1);

        // Folder auto-add rule & hand-removal stickiness
        let fid = s.create_folder("Skies", "blue_sky").unwrap();
        let det = s.get_item_detail(item_id).unwrap();
        assert!(det.folders.contains(&fid));
        s.remove_item_from_folder(fid, item_id).unwrap();
        s.apply_folder_rules_for_item(item_id).unwrap();
        let det2 = s.get_item_detail(item_id).unwrap();
        assert!(!det2.folders.contains(&fid), "hand removal must stick");
        s.add_item_to_folder(fid, item_id, "manual").unwrap();
        assert!(s.get_item_detail(item_id).unwrap().folders.contains(&fid));
        assert!(s.has_sha256("aaa111").unwrap());
        assert!(!s.has_sha256("zzz999").unwrap());

        // Renaming a folder rewrites smart-folder rules referencing it (quoting multi-word names)
        let ref_fid = s.create_folder("Derived", "folder:Skies rating:g").unwrap();
        s.rename_folder(fid, "Blue Skies").unwrap();
        let derived_rule = s
            .list_folders()
            .unwrap()
            .into_iter()
            .find(|f| f.id == ref_fid)
            .unwrap()
            .rule;
        assert_eq!(derived_rule, "folder:\"Blue Skies\" rating:g");

        // Feeds survive start_over while items/tags/custom folders are cleared
        let feed_id = s
            .upsert_feed(None, "SFW Art", true, &["safebooru".into()], "landscape")
            .unwrap();
        s.upsert_site_account("danbooru", "alice", "secretkey").unwrap();
        s.clear_for_start_over().unwrap();

        assert_eq!(s.search("", 0, None).unwrap().total, 0);
        assert_eq!(s.list_feeds().unwrap().len(), 1);
        assert_eq!(s.list_feeds().unwrap()[0].id, feed_id);
        assert_eq!(s.list_site_accounts().unwrap().len(), 1);
        let folders = s.list_folders().unwrap();
        assert_eq!(folders.len(), 1);
        assert_eq!(folders[0].name, "Favourites");
    }

    #[test]
    fn match_feed_post_exact_upgrade_and_check() {
        let s = Store::open_in_memory().unwrap();
        s.conn()
            .execute(
                "INSERT INTO items (sha256, path, kind, media, rating, width, height, size, added_at)
                 VALUES ('sha_local_1', 'art/a.jpg', 'image', '2d', 'general', 1000, 800, 120000, 1000)",
                [],
            )
            .unwrap();
        let id = s.conn().last_insert_rowid();
        s.conn()
            .execute(
                "INSERT INTO item_md5(sha256, md5, sha512) VALUES('sha_local_1','0123456789abcdef0123456789abcdef','')",
                [],
            )
            .unwrap();
        s.conn()
            .execute(
                "INSERT INTO site_posts(sha256, site, post, rating, at) VALUES('sha_local_1','danbooru','999','general',1)",
                [],
            )
            .unwrap();
        s.add_manual_tag(id, "hatsune_miku", "character").unwrap();
        s.add_manual_tag(id, "vocaloid", "copyright").unwrap();
        s.add_manual_tag(id, "sunset_beach", "general").unwrap();
        s.add_manual_tag(id, "lighthouse_tower", "general").unwrap();

        // 1. Exact MD5 match
        let m1 = s
            .match_feed_post(
                Some("0123456789abcdef0123456789abcdef"),
                None,
                &[],
                1000,
                800,
                120_000,
                "jpg",
                &[],
                &[],
            )
            .unwrap()
            .unwrap();
        assert_eq!(m1.status, "exact");
        assert_eq!(m1.item_id, id);

        // 2. Same source post with higher resolution -> upgrade!
        let m2 = s
            .match_feed_post(
                Some("ffffffffffffffffffffffffffffffff"),
                None,
                &[("danbooru".into(), "999".into())],
                2000,
                1600,
                900_000,
                "png",
                &[],
                &[],
            )
            .unwrap()
            .unwrap();
        assert_eq!(m2.status, "upgrade");
        assert_eq!(m2.item_id, id);

        // 3. Cross-site aspect ratio + specific tag overlap -> check!
        let m3 = s
            .match_feed_post(
                None,
                None,
                &[("gelbooru".into(), "555".into())],
                2000,
                1600,
                800_000,
                "jpg",
                &["sunset_beach".into(), "lighthouse_tower".into()],
                &["hatsune_miku".into(), "vocaloid".into()],
            )
            .unwrap()
            .unwrap();
        assert_eq!(m3.status, "check");
        assert_eq!(m3.item_id, id);
    }

    #[test]
    fn delete_item_cleans_db_files_and_tag_counts() {
        let dir = std::env::temp_dir().join(format!("lb_del_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sfw")).unwrap();
        std::fs::create_dir_all(dir.join(".imagetagger/thumbs")).unwrap();
        std::fs::create_dir_all(dir.join(".imagetagger/previews")).unwrap();

        let s = Store::open_in_memory().unwrap();
        s.conn()
            .execute(
                "INSERT INTO items (sha256, path, kind, media, rating, width, height, size, added_at)
                 VALUES ('sha_del_1', 'sfw/pic1.png', 'image', '2d', 'general', 800, 600, 1234, 1000)",
                [],
            )
            .unwrap();
        let id1 = s.conn().last_insert_rowid();
        s.conn()
            .execute(
                "INSERT INTO items (sha256, path, kind, media, rating, width, height, size, added_at)
                 VALUES ('sha_keep_2', 'sfw/pic2.png', 'image', '2d', 'general', 800, 600, 1234, 1001)",
                [],
            )
            .unwrap();
        let id2 = s.conn().last_insert_rowid();

        s.add_manual_tag(id1, "shared_tag", "general").unwrap();
        s.add_manual_tag(id1, "only_deleted", "general").unwrap();
        s.add_manual_tag(id2, "shared_tag", "general").unwrap();
        s.conn()
            .execute(
                "INSERT INTO item_md5(sha256, md5, sha512) VALUES('sha_del_1', 'deadbeef', '')",
                [],
            )
            .unwrap();
        s.conn()
            .execute(
                "INSERT INTO site_posts(sha256, site, post, rating, at) VALUES('sha_del_1', 'danbooru', '42', 'g', 1)",
                [],
            )
            .unwrap();

        let main_f = dir.join("sfw/pic1.png");
        let thumb_f = dir.join(".imagetagger/thumbs/sha_del_1.jpg");
        let prev_f = dir.join(".imagetagger/previews/sha_del_1.webm");
        std::fs::write(&main_f, b"img").unwrap();
        std::fs::write(&thumb_f, b"jpg").unwrap();
        std::fs::write(&prev_f, b"webm").unwrap();

        let deleted = s.delete_item(id1, Some(&dir)).unwrap();
        assert_eq!(deleted, "sfw/pic1.png");
        assert!(!main_f.exists());
        assert!(!thumb_f.exists());
        assert!(!prev_f.exists());
        assert_eq!(s.count_items().unwrap(), 1);
        assert!(!s.has_md5_or_sha512(Some("deadbeef"), None).unwrap());

        let shared_cnt: i64 = s
            .conn()
            .query_row("SELECT count FROM tags WHERE name = 'shared_tag'", [], |r| r.get(0))
            .unwrap();
        let only_cnt: i64 = s
            .conn()
            .query_row("SELECT count FROM tags WHERE name = 'only_deleted'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(shared_cnt, 1);
        assert_eq!(only_cnt, 0);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn session_tray_rotation_and_dedup() {
        let s = Store::open_in_memory().unwrap();
        for (i, sha) in ["sha_t1", "sha_t2", "sha_t3"].iter().enumerate() {
            s.conn()
                .execute(
                    "INSERT INTO items (sha256, path, kind, media, rating, width, height, size, added_at)
                     VALUES (?1, ?2, 'image', '2d', 'general', 640, 480, 1000, ?3)",
                    rusqlite::params![sha, format!("sfw/t{i}.png"), 1000 + i as i64],
                )
                .unwrap();
        }
        // Session 1 saves tray with duplicate IDs -> deduplicated preserving order
        s.set_meta_ids("tray_current", &[3, 1, 3, 2, 1]).unwrap();
        assert_eq!(s.get_meta_ids("tray_current").unwrap(), vec![3, 1, 2]);

        // Session 2 starts -> rotates [3,1,2] to last_session and clears current
        let last = s.rotate_session_tray().unwrap();
        assert_eq!(last, vec![3, 1, 2]);
        assert!(s.get_meta_ids("tray_current").unwrap().is_empty());

        // Session 3 starts with empty current -> preserves Session 1's last_session!
        let last_again = s.rotate_session_tray().unwrap();
        assert_eq!(last_again, vec![3, 1, 2]);

        // Deleting item 1 filters it out of valid last session IDs automatically
        s.delete_item(1, None).unwrap();
        assert_eq!(s.get_valid_last_session_tray().unwrap(), vec![3, 2]);
    }

    #[test]
    fn clear_item_tags_and_chapters_preserves_manual_bookmarks() {
        let s = Store::open_in_memory().unwrap();
        s.conn()
            .execute(
                "INSERT INTO items (sha256, path, kind, media, rating, width, height, duration, size, added_at)
                 VALUES ('sha_u1', 'sfw/vid.mp4', 'video', '2d', 'general', 1280, 720, 30.0, 5000, 1000)",
                [],
            )
            .unwrap();
        let id = s.conn().last_insert_rowid();
        s.add_manual_tag(id, "sky", "general").unwrap();
        s.add_manual_tag(id, "clouds", "general").unwrap();
        s.add_bookmark(id, 5.0, "Auto scene 1", true).unwrap();
        s.add_bookmark(id, 12.0, "My manual mark", false).unwrap();
        s.add_bookmark(id, 20.0, "Auto scene 2", true).unwrap();

        let cleared_tags = s.clear_item_tags(id).unwrap();
        assert_eq!(cleared_tags, 2);
        let det1 = s.get_item_detail(id).unwrap();
        assert!(det1.tags.is_empty());
        let sky_cnt: i64 = s
            .conn()
            .query_row("SELECT count FROM tags WHERE name = 'sky'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(sky_cnt, 0);

        let cleared_chaps = s.clear_item_chapters(id).unwrap();
        assert_eq!(cleared_chaps, 2);
        let det2 = s.get_item_detail(id).unwrap();
        assert_eq!(det2.bookmarks.len(), 1);
        assert_eq!(det2.bookmarks[0].label, "My manual mark");
        assert!(!det2.bookmarks[0].auto);
    }

    #[test]
    fn bundle_insert_query_and_delete() {
        let dir = std::env::temp_dir().join(format!("lb_bundle_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let bdir = dir.join("bundles/sample_game");
        std::fs::create_dir_all(&bdir).unwrap();
        std::fs::create_dir_all(dir.join(".imagetagger/thumbs")).unwrap();
        std::fs::write(bdir.join("game.exe"), b"MZ").unwrap();
        std::fs::write(dir.join(".imagetagger/thumbs/sha_bun_1.png"), b"PNG").unwrap();

        let s = Store::open_in_memory().unwrap();
        let id = s
            .insert_bundle_item(
                "sha_bun_1",
                "bundles/sample_game",
                "2d",
                "general",
                384,
                384,
                2048,
                &[("game", "general"), ("windows_app", "general")],
            )
            .unwrap();
        let res = s.search("type:bundle", 0, Some(20)).unwrap();
        assert_eq!(res.total, 1);
        assert_eq!(res.items[0].id, id);
        assert_eq!(res.items[0].kind, "bundle");

        // Alias type:game works identically
        let res2 = s.search("type:game", 0, Some(20)).unwrap();
        assert_eq!(res2.total, 1);

        s.delete_item(id, Some(&dir)).unwrap();
        assert!(!bdir.exists());
        assert!(!dir.join(".imagetagger/thumbs/sha_bun_1.png").exists());
        assert_eq!(s.count_items().unwrap(), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
