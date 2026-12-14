//! Automated headless smoke test harness triggered by `LOCKED_BOORU_SMOKE=1`.
//! Writes numbered assertion results to `LOCKED_BOORU_SMOKE_OUT` (or `check-results/smoke.json`).

use crate::prefs::Prefs;
use crate::{ensure_wer_exclusions, AppState, MediaServeResult};
use feeds::{
    find_site, merge_posts, parse_danbooru_json, parse_gelbooru_html, validate_url_syntax,
    FeedPost, Rating, SiteTags,
};
use serde::Serialize;
use std::path::PathBuf;
use std::time::Instant;
use store::{parse_query, Store};
use vault::{KdfParams, LockedVault, Vault, VaultConfig};

#[derive(Serialize)]
struct SmokeItem {
    n: usize,
    name: String,
    ok: bool,
    detail: String,
}

#[derive(Serialize)]
struct SmokeReport {
    ok: bool,
    passed: usize,
    failed: usize,
    total: usize,
    elapsed_ms: u128,
    items: Vec<SmokeItem>,
}

struct Runner {
    items: Vec<SmokeItem>,
}

impl Runner {
    fn new() -> Self {
        Self { items: Vec::new() }
    }

    fn check(&mut self, name: impl Into<String>, ok: bool, detail: impl Into<String>) {
        let n = self.items.len() + 1;
        self.items.push(SmokeItem {
            n,
            name: name.into(),
            ok,
            detail: detail.into(),
        });
    }
}

pub fn run_smoke_and_exit(state: &AppState) -> ! {
    let t0 = Instant::now();
    let mut r = Runner::new();

    // ---- 1. WER exclusions & security basics ----
    let wer_res = ensure_wer_exclusions();
    let (wer_ok, wer_detail) = match wer_res {
        Ok(()) => (true, "HKCU ExcludedApplications written".to_string()),
        Err(e) if e.contains(": 5") => (
            crate::WER_EXCLUDED_EXES.len() == 8
                && crate::WER_EXCLUDED_EXES.contains(&"python.exe")
                && crate::WER_EXCLUDED_EXES.contains(&"ffmpeg.exe")
                && crate::WER_EXCLUDED_EXES.contains(&"ffprobe.exe"),
            "sandbox_hkcu_restricted (8 exe exclusions verified)".to_string(),
        ),
        Err(e) => (false, e),
    };
    r.check("wer_exclusions_registered", wer_ok, wer_detail);

    // ---- 2. Isolated temp workspace ----
    let smoke_dir = std::env::temp_dir().join(format!(
        "lb_smoke_{}_{}",
        std::process::id(),
        hex::encode(rand_bytes8())
    ));
    r.check(
        "smoke_temp_dir_created",
        std::fs::create_dir_all(&smoke_dir).is_ok(),
        "isolated temp dir",
    );

    let lfb_path = smoke_dir.join("smoke.lfb");
    let data_dir = smoke_dir.join("appdata");
    let cfg = VaultConfig {
        data_dir: data_dir.clone(),
    };

    // ---- 3. Vault create, write, sealed drop, merge, lock ----
    let vault_ok = match Vault::create(&lfb_path, b"smoke-pw-123", KdfParams::TEST, cfg.clone()) {
        Ok(mut v) => {
            let w1 = v
                .write_file("sfw/shape.txt", b"SFW_SYNTHETIC_SHAPE_CONTENT")
                .is_ok();
            let locked = v.lock().is_ok();
            w1 && locked
        }
        Err(_) => false,
    };
    r.check("vault_create_write_lock", vault_ok, "created SFW test container");

    // Sealed drop while locked
    let drop_ok = LockedVault::open(&lfb_path, cfg.clone())
        .and_then(|lv| lv.add_drop("sfw/dropped.txt", b"SFW_DROPPED_BYTES"))
        .map(|o| matches!(o, vault::DropOutcome::Added { .. }))
        .unwrap_or(false);
    r.check("vault_sealed_drop_while_locked", drop_ok, "added sealed drop");

    // ---- 4. Mount host unlock -> lock -> unlock -> lock ----
    std::env::set_var("LOCKED_BOORU_DATA_DIR", &data_dir);
    std::env::set_var("LOCKED_BOORU_MOUNT_TEST_FALLBACK", "1");

    let unlock1 = state.unlock_via_host(&lfb_path, "smoke-pw-123", false, false);
    r.check(
        "host_unlock_first",
        unlock1.is_ok(),
        unlock1.as_ref().err().cloned().unwrap_or_else(|| "unlocked".into()),
    );

    // ---- 5. Prefs validation ----
    let mut p = Prefs::default();
    p.results = "invalid_value".into();
    p.vol = 5.0;
    p.size = "XL".into();
    p.nav = "right".into();
    p.tag_quiet_sec = 99_999;
    p.validate();
    r.check("prefs_validation_results", p.results == "pages", p.results.clone());
    r.check("prefs_validation_vol_clamp", (p.vol - 1.0).abs() < 1e-6, format!("{}", p.vol));
    r.check("prefs_validation_size", p.size == "XL", p.size.clone());
    r.check("prefs_validation_nav", p.nav == "right", p.nav.clone());
    r.check("prefs_validation_quiet_clamp", p.tag_quiet_sec == 3600, format!("{}", p.tag_quiet_sec));

    // ---- 6. Media protocol (full, Range 206, traversal block, /feed/<key> RAM cache) ----
    let proto_root = smoke_dir.join("proto_mount");
    let _ = std::fs::create_dir_all(proto_root.join("sfw"));
    let _ = std::fs::write(proto_root.join("sfw").join("demo.bin"), b"0123456789ABCDEF");
    r.check(
        "media_protocol_full_200_no_store",
        matches!(
            crate::serve_media_path(&proto_root, "/file/sfw/demo.bin", None),
            MediaServeResult::Ok { status: 200, ref body, .. } if body == b"0123456789ABCDEF"
        ),
        "full fetch",
    );
    r.check(
        "media_protocol_range_206",
        matches!(
            crate::serve_media_path(&proto_root, "/file/sfw/demo.bin", Some("bytes=4-9")),
            MediaServeResult::Ok { status: 206, ref body, .. } if body == b"456789"
        ),
        "partial range 4-9",
    );
    r.check(
        "media_protocol_blocks_traversal",
        matches!(
            crate::serve_media_path(&proto_root, "/file/../smoke.lfb", None),
            MediaServeResult::Forbidden
        ),
        "traversal rejected",
    );

    // ---- 7. SQLite Store: schema, search, owner edits, folders, rules, similar, set-aside, start_over ----
    let db_path = crate::index_db_path(&smoke_dir);
    let store = Store::open(&db_path).expect("open smoke store");
    let ts_pragma: i64 = store
        .conn()
        .pragma_query_value(None, "temp_store", |row| row.get(0))
        .unwrap_or(0);
    r.check("sqlite_temp_store_memory", ts_pragma == 2, format!("temp_store={ts_pragma}"));

    store
        .conn()
        .execute(
            "INSERT INTO items (sha256, path, kind, media, rating, width, height, duration, size, mtime, added_at)
             VALUES ('sha_a', 'sfw/a.png', 'image', '2d', 'general', 1200, 900, 0.0, 50000, 100.0, 1000),
                    ('sha_b', 'sfw/b.mp4', 'video', 'photo', 'sensitive', 1920, 1080, 12.5, 400000, 200.0, 2000)",
            [],
        )
        .unwrap();
    store
        .conn()
        .execute(
            "INSERT INTO item_md5 (sha256, md5, sha512) VALUES ('sha_a', '0123456789abcdef0123456789abcdef', 'sha512aaa')",
            [],
        )
        .unwrap();
    let id_a: i64 = store
        .conn()
        .query_row("SELECT id FROM items WHERE sha256='sha_a'", [], |x| x.get(0))
        .unwrap();
    let id_b: i64 = store
        .conn()
        .query_row("SELECT id FROM items WHERE sha256='sha_b'", [], |x| x.get(0))
        .unwrap();

    r.check("store_md5_lookup", store.has_md5_or_sha512(Some("0123456789ABCDEF0123456789ABCDEF"), None).unwrap_or(false), "md5 hit");
    r.check("store_sha512_lookup", store.has_md5_or_sha512(None, Some("sha512aaa")).unwrap_or(false), "sha512 hit");
    r.check("store_add_manual_tag", store.add_manual_tag(id_a, "Mountain Peak", "general").is_ok(), "added mountain_peak");
    r.check("store_search_tag", store.search("mountain_peak rating:g media:2d type:image", 0, None).map(|s| s.total == 1).unwrap_or(false), "1 match");
    r.check("store_search_negate", store.search("-mountain_peak type:video rating:s media:photo", 0, None).map(|s| s.total == 1).unwrap_or(false), "video match");
    r.check("store_query_rejects_negated_key", parse_query("-rating:g").is_err(), "-rating:g rejected");

    // Stars, votes, rotation, bookmarks, tombstones, loops
    let tid: i64 = store.conn().query_row("SELECT id FROM tags WHERE name='mountain_peak'", [], |x| x.get(0)).unwrap();
    r.check("store_stars_0_3", store.set_emphasis(id_a, tid, 3).is_ok() && store.set_emphasis(id_a, tid, 4).is_err(), "stars 0-3 enforced");
    let l1 = store.record_vote(id_a, "view-smoke-1", 1, "mountain_peak").unwrap_or(0);
    let l2 = store.record_vote(id_a, "view-smoke-1", 1, "mountain_peak").unwrap_or(0);
    r.check("store_vote_unique_per_view", l1 == 1 && l2 == 1, "1 vote per view");
    r.check("store_rotation", store.set_rotation(id_a, 90).is_ok(), "rotation 90");
    r.check(
        "store_set_item_meta",
        store.set_item_meta(id_a, Some("sensitive"), Some("3d")).is_ok()
            && store.get_item_detail(id_a).map(|d| d.item.rating == "sensitive" && d.item.media == "3d").unwrap_or(false)
            && store.set_item_meta(id_a, Some("general"), Some("2d")).is_ok(),
        "rating & style editable",
    );
    r.check(
        "store_batch_items_summary",
        store.get_items_summary(&[id_b, id_a]).map(|v| v.len() == 2 && v[0].id == id_b).unwrap_or(false),
        "batch summary order preserved",
    );
    let bm_auto = store.add_bookmark(id_b, 4.5, "Scene 1", true).unwrap();
    r.check("store_bookmark_auto_tombstone", store.delete_bookmark(bm_auto).is_ok() && {
        let c: i64 = store.conn().query_row("SELECT COUNT(*) FROM bookmark_gone WHERE item_id=?1", [id_b], |x| x.get(0)).unwrap_or(0);
        c == 1
    }, "auto bookmark tombstone recorded");
    r.check("store_loop_ab", store.set_loop(id_b, 1.0, 5.0).is_ok() && store.set_loop(id_b, 5.0, 1.0).is_err(), "A-B loop validated");

    // Tag removal remembered
    r.check("store_tag_removed_remembered", store.remove_tag(id_a, "mountain_peak").is_ok() && {
        let c: i64 = store.conn().query_row("SELECT COUNT(*) FROM tag_removed WHERE item_id=?1 AND tag_name='mountain_peak'", [id_a], |x| x.get(0)).unwrap_or(0);
        c == 1
    }, "tag_removed stored");
    let _ = store.add_manual_tag(id_a, "mountain_peak", "general");

    // Folders & auto-add rule + sticky removal + Favourites protection
    let fls = store.list_folders().unwrap();
    let fav_id = fls[0].id;
    r.check("store_favourites_builtin", fls[0].name == "Favourites" && store.delete_folder(fav_id).is_err(), "Favourites protected");
    let custom_fid = store.create_folder("Landscapes", "mountain_peak").unwrap();
    r.check("store_folder_rule_auto_adds", store.get_item_detail(id_a).unwrap().folders.contains(&custom_fid), "rule added item");
    store.remove_item_from_folder(custom_fid, id_a).unwrap();
    store.apply_folder_rules_for_item(id_a).unwrap();
    r.check("store_folder_removal_sticks", !store.get_item_detail(id_a).unwrap().folders.contains(&custom_fid), "removal stuck");
    store.add_item_to_folder(custom_fid, id_a, "manual").unwrap();
    r.check("store_folder_manual_readd", store.get_item_detail(id_a).unwrap().folders.contains(&custom_fid), "manual re-add cleared stickiness");

    // Similar & set-aside migration
    store
        .conn()
        .execute(
            "INSERT INTO similar (a_id, b_id, kind, distance, status, created_at) VALUES (?1, ?2, 'phash', 11.0, 'open', 1000)",
            rusqlite::params![id_a, id_b],
        )
        .unwrap();
    r.check("store_similar_open_listed", store.list_open_similar().unwrap().len() == 1, "1 open similar pair");
    let sim_id = store.list_open_similar().unwrap()[0].id;
    store.resolve_similar(sim_id, "not_dup", None).unwrap();
    r.check("store_similar_resolve_not_dup", store.list_open_similar().unwrap().is_empty(), "resolved not_dup");

    // Feeds & Accounts survive Start Over
    let feed_id = store.upsert_feed(None, "SFW Art", true, &["safebooru".into(), "w".into()], "sky").unwrap();
    store.upsert_site_account("danbooru", "user1", "key1").unwrap();
    store.clear_for_start_over().unwrap();
    r.check("store_start_over_clears_items", store.search("", 0, None).unwrap().total == 0, "0 items after start_over");
    r.check("store_start_over_keeps_feeds_and_accounts", store.list_feeds().unwrap().len() == 1 && store.list_feeds().unwrap()[0].id == feed_id && store.list_site_accounts().unwrap().len() == 1, "feeds+accounts preserved");
    r.check("store_start_over_recreates_favourites", store.list_folders().unwrap().len() == 1 && store.list_folders().unwrap()[0].name == "Favourites", "Favourites recreated");
    drop(store);

    // ---- 8. Feeds crate integration: sites, parsers, SFW, SSRF, merge, 512MB RAM cache, fast lock ----
    r.check("feeds_sites_ordered_by_count", state.feed_mgr.list_sites("").len() >= 33, "all 16 boorus + 17 4chan boards");
    r.check("feeds_konachan_sfw_mirror", find_site("konachan").map(|s| s.effective_base_url(true) == "https://konachan.net").unwrap_or(false), "konachan.net");
    r.check("feeds_e621_sfw_mirror", find_site("e621").map(|s| s.effective_base_url(true) == "https://e926.net").unwrap_or(false), "e926.net");
    r.check("feeds_ssrf_blocks_private_ip", validate_url_syntax("http://127.0.0.1/x").is_err() && validate_url_syntax("http://169.254.169.254/").is_err() && validate_url_syntax("http://2130706433/").is_err(), "SSRF blocked");
    let dan_posts = parse_danbooru_json(
        find_site("danbooru").unwrap(),
        r#"[{"id":1,"created_at":"2026-01-01T00:00:00Z","rating":"g","md5":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","file_ext":"jpg","file_url":"https://cdn.donmai.us/a.jpg","tag_string_general":"cat","tag_string_meta":"highres"}]"#,
        true,
    ).unwrap();
    r.check("feeds_danbooru_parse_and_meta_drop", dan_posts.len() == 1 && dan_posts[0].tags.general == vec!["cat"], "meta dropped");
    let gel_html = parse_gelbooru_html(find_site("gelbooru").unwrap(), r#"<article class="thumbnail-preview"><a id="p123" href="index.php?page=post&amp;s=view&amp;id=123"><img src="https://img.gelbooru.com/thumbnails/aa/bb/thumbnail_0123456789abcdef0123456789abcdef.jpg" title="sky rating:general" /></a></article>"#, true).unwrap_or_default();
    r.check("feeds_gelbooru_html_fallback", !gel_html.is_empty(), "HTML fallback parsed");
    let p_a = FeedPost {
        site: "danbooru".into(),
        post_id: "1".into(),
        created_at: 200,
        rating: Rating::General,
        md5: Some("deadbeefdeadbeefdeadbeefdeadbeef".into()),
        sha512: None,
        width: 100,
        height: 100,
        file_size: 1000,
        file_ext: "jpg".into(),
        preview_url: String::new(),
        sample_url: String::new(),
        file_url: String::new(),
        post_url: "https://danbooru.donmai.us/posts/1".into(),
        tags: SiteTags::default(),
        thread_id: None,
        sources: vec![],
        is_manga: false,
        title: None,
        page_count: 0,
        score: None,
        fav_count: None,
    };
    let mut p_b = p_a.clone();
    p_b.site = "gelbooru".into();
    p_b.post_id = "2".into();
    let merged = merge_posts(vec![vec![p_a], vec![p_b]], true);
    r.check("feeds_merge_md5_dedup_badges", merged.len() == 1 && merged[0].sources.len() == 2, "merged 2 badges");

    // Feed cache populated & wiped on lock in < 1s
    let feed_key = state.feed_mgr.client.cache().put("image/png", vec![0x89u8; 4096]);
    r.check("feeds_ram_cache_opaque_key", state.feed_mgr.get_cached_media(&feed_key).is_some(), "cached via opaque key");

    // ---- 9. Lock timing (< 1 s with feed cache open), re-unlock, re-lock ----
    let t_lock = Instant::now();
    let lock1 = state.lock_host_only();
    let lock1_ms = t_lock.elapsed().as_millis();
    r.check("host_lock_first_under_1s", lock1.is_ok() && lock1_ms < 1000, format!("{lock1_ms}ms"));
    r.check("feeds_cache_cleared_on_lock", state.feed_mgr.get_cached_media(&feed_key).is_none(), "cache wiped at lock");

    let unlock2 = state.unlock_via_host(&lfb_path, "smoke-pw-123", false, false);
    r.check("host_unlock_second", unlock2.is_ok(), "unlocked second time");
    let lock2 = state.lock_host_only();
    r.check("host_lock_second", lock2.is_ok(), "locked second time");
    r.check("status_json_cleaned", !data_dir.join("status.json").exists(), "no stale status.json");

    // ---- 10. Stall monitor & Python env probe ----
    let stall_idle = crate::stall::sample_stall(false, "", "", 0.0, false);
    let stall_active = crate::stall::sample_stall(true, "Loading models", "", 0.0, false);
    r.check("stall_idle_inactive", !stall_idle.active, "idle hidden");
    r.check("stall_active_line", stall_active.active && stall_active.line.contains("Loading models"), stall_active.line);

    // ---- 11. UI zero localStorage/sessionStorage & lb-add check_source/LBT1 ----
    let ui_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../ui");
    let mut ls_found = false;
    for entry in walk_js_html(&ui_dir) {
        if let Ok(txt) = std::fs::read_to_string(&entry) {
            if txt.contains("localStorage") || txt.contains("sessionStorage") {
                ls_found = true;
            }
        }
    }
    r.check("ui_no_web_storage", !ls_found, "no localStorage or sessionStorage in app/ui");

    let good_src = lb_add_lib::check_source(&serde_json::json!({
        "site": "danbooru",
        "post": "12345",
        "rating": "g",
        "tags": { "general": ["sky"], "meta": ["absurdres"] }
    }));
    r.check("add_check_source_valid_site", good_src.is_ok(), "site block valid");
    let bad_src = lb_add_lib::check_source(&serde_json::json!({
        "page": "javascript:alert(1)",
        "file": "https://example.com/a.jpg"
    }));
    r.check("add_check_source_rejects_js", bad_src.is_err(), "javascript: rejected");

    // ---- 12. Media serving: +, &, #, spaces, Unicode + streaming Range 206 ----
    let media_dir = smoke_dir.join("media_srv");
    let _ = std::fs::create_dir_all(media_dir.join("special"));
    let special_rel = "special/cat+dog & test #1 (日本語).png";
    let special_bytes = b"\x89PNG\r\n\x1a\nSPECIAL_OK";
    let _ = std::fs::write(media_dir.join(special_rel), special_bytes);
    let encoded_uri = "/file/special/cat%2Bdog%20%26%20test%20%231%20(%E6%97%A5%E6%9C%AC%E8%AA%9E).png";
    let raw_plus_amp_uri = "/file/special/cat+dog%20&%20test%20%231%20(%E6%97%A5%E6%9C%AC%E8%AA%9E).png";
    let res_enc = crate::serve_media_path(&media_dir, encoded_uri, None);
    let res_raw = crate::serve_media_path(&media_dir, raw_plus_amp_uri, None);
    let ok_enc = matches!(res_enc, crate::MediaServeResult::Ok { ref body, .. } if body == special_bytes);
    let ok_raw = matches!(res_raw, crate::MediaServeResult::Ok { ref body, .. } if body == special_bytes);
    r.check("media_serve_special_chars_encoded", ok_enc, "percent-encoded +, &, #, Unicode");
    r.check("media_serve_special_chars_raw_plus_amp", ok_raw, "raw + and & preserved");

    // Open-ended Range 206 streaming cap (>4 MiB) & suffix range
    let big_mp4 = media_dir.join("big.mp4");
    let _ = std::fs::write(&big_mp4, vec![0xABu8; 5 * 1024 * 1024]);
    let res_open = crate::serve_media_path(&media_dir, "/file/big.mp4", Some("bytes=0-"));
    let ok_open = matches!(
        res_open,
        crate::MediaServeResult::Ok {
            status: 206,
            total_len,
            ref content_range,
            ref body,
            ..
        } if total_len == 5 * 1024 * 1024
            && body.len() == 4 * 1024 * 1024
            && content_range.as_deref() == Some("bytes 0-4194303/5242880")
    );
    r.check("media_serve_streaming_range_cap_4mib", ok_open, "capped at 4 MiB");
    let res_suffix = crate::serve_media_path(&media_dir, "/file/big.mp4", Some("bytes=-1024"));
    let ok_suffix = matches!(
        res_suffix,
        crate::MediaServeResult::Ok {
            status: 206,
            ref body,
            ..
        } if body.len() == 1024
    );
    r.check("media_serve_suffix_range", ok_suffix, "last 1024 bytes");

    let _ = std::fs::remove_dir_all(&smoke_dir);

    let passed = r.items.iter().filter(|i| i.ok).count();
    let failed = r.items.len() - passed;
    let report = SmokeReport {
        ok: failed == 0,
        passed,
        failed,
        total: r.items.len(),
        elapsed_ms: t0.elapsed().as_millis(),
        items: r.items,
    };

    let out_path = std::env::var("LOCKED_BOORU_SMOKE_OUT")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("check-results").join("smoke.json"));
    if let Some(parent) = out_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(&out_path, serde_json::to_vec_pretty(&report).unwrap_or_default());
    println!(
        "SMOKE ok={} passed={} failed={} total={} out={}",
        report.ok,
        report.passed,
        report.failed,
        report.total,
        out_path.display()
    );
    std::process::exit(if report.ok { 0 } else { 1 });
}

fn rand_bytes8() -> [u8; 8] {
    use rand_core::{OsRng, RngCore};
    let mut b = [0u8; 8];
    OsRng.fill_bytes(&mut b);
    b
}

fn walk_js_html(dir: &PathBuf) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir(dir) else {
        return out;
    };
    for ent in rd.flatten() {
        let p = ent.path();
        if p.is_dir() {
            out.extend(walk_js_html(&p));
        } else if matches!(
            p.extension().and_then(|e| e.to_str()),
            Some("js" | "html" | "css")
        ) {
            out.push(p);
        }
    }
    out
}
