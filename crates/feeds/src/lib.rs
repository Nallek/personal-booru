pub mod cache;
pub mod client;
pub mod manga;
pub mod merge;
pub mod parsers;
pub mod query;
pub mod safety;
pub mod sites;

pub use cache::{CachedAsset, RamCache, RAM_CACHE_MAX_BYTES};
pub use client::{
    build_gelbooru_html_url, build_site_request, build_site_request_with_params, CachedMediaRef,
    FeedClient, FeedError, MergedPage, SiteCredentials, SiteFetchIssue,
};
pub use manga::{resolve_ehentai_page_image, RemoteMangaChapter, RemoteMangaInfo};
pub use merge::{merge_posts, merge_posts_ordered};
pub use parsers::{
    filter_posts_sfw, parse_danbooru_json, parse_e621_json, parse_fourchan_catalog_json,
    parse_fourchan_thread_json, parse_gelbooru_html, parse_gelbooru_json,
    parse_gelbooru_json_or_html, parse_moebooru_json, parse_philomena_json, parse_site_page,
    rewrite_query_for_sfw, FeedPost, ParseError, Rating, SiteBadge, SiteTags,
};
pub use query::{CompiledQuery, FloatOp, MediaFilter, NumOp, SortOrder, UnifiedQuery};
pub use safety::{
    resolve_and_validate_host, validate_ip, validate_raw_host_token, validate_url_and_resolve,
    validate_url_syntax, SafeResolver, SafetyError, MAX_FETCH_BYTES, MAX_REDIRECTS, MAX_URL_LEN,
    MAX_VIDEO_DIRECT_ADD_BYTES,
};
pub use sites::{find_site, search_sites, search_sites_for_mode, Engine, SiteDef, SITES};

#[cfg(test)]
mod tests {
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
    use std::time::Instant;

    use super::*;

    // ========================================================================
    // 1. Site catalog & picker ordering
    // ========================================================================

    #[test]
    fn site_catalog_contains_all_required_boorus_and_4chan_boards() {
        let required_boorus = [
            ("danbooru", Engine::Danbooru),
            ("safebooru-donmai", Engine::Danbooru),
            ("aibooru", Engine::Danbooru),
            ("gelbooru", Engine::Gelbooru02),
            ("rule34", Engine::Gelbooru02),
            ("tbib", Engine::Gelbooru02),
            ("safebooru", Engine::Gelbooru02),
            ("xbooru", Engine::Gelbooru02),
            ("realbooru", Engine::Gelbooru02),
            ("hypnohub", Engine::Gelbooru02),
            ("yandere", Engine::Moebooru),
            ("konachan", Engine::Moebooru),
            ("sakugabooru", Engine::Moebooru),
            ("e621", Engine::E621),
            ("derpibooru", Engine::Philomena),
            ("furbooru", Engine::Philomena),
        ];
        for (id, expected_engine) in required_boorus {
            let site = find_site(id).unwrap_or_else(|| panic!("missing booru site {id}"));
            assert_eq!(site.engine, expected_engine, "wrong engine for {id}");
        }

        // Check SFW mirrors and SFW-only flags.
        assert_eq!(
            find_site("konachan").unwrap().effective_base_url(true),
            "https://konachan.net"
        );
        assert_eq!(
            find_site("konachan").unwrap().effective_base_url(false),
            "https://konachan.com"
        );
        assert_eq!(
            find_site("e621").unwrap().effective_base_url(true),
            "https://e926.net"
        );
        assert_eq!(
            find_site("e621").unwrap().effective_base_url(false),
            "https://e621.net"
        );
        assert!(find_site("safebooru-donmai").unwrap().is_sfw_only);
        assert!(find_site("safebooru").unwrap().is_sfw_only);

        // All 17 required 4chan boards.
        let sfw_boards = ["w", "wg", "p", "c", "cm", "wsg"];
        let nsfw_boards = ["s", "hc", "hm", "h", "e", "u", "d", "y", "hr", "gif", "aco"];
        for b in sfw_boards {
            let s = find_site(b).unwrap_or_else(|| panic!("missing 4chan sfw board {b}"));
            assert_eq!(s.engine, Engine::FourChan);
            assert!(s.is_sfw_only, "4chan /{b}/ must be SFW");
            assert!(s.allowed_in_sfw());
        }
        for b in nsfw_boards {
            let s = find_site(b).unwrap_or_else(|| panic!("missing 4chan nsfw board {b}"));
            assert_eq!(s.engine, Engine::FourChan);
            assert!(!s.is_sfw_only, "4chan /{b}/ must be NSFW");
            assert!(!s.allowed_in_sfw());
        }
    }

    #[test]
    fn search_sites_ordered_by_approx_posts_descending() {
        let all = search_sites("");
        assert_eq!(all.len(), SITES.len());
        for pair in all.windows(2) {
            assert!(
                pair[0].approx_posts >= pair[1].approx_posts,
                "{} ({}) should come before {} ({})",
                pair[0].id,
                pair[0].approx_posts,
                pair[1].id,
                pair[1].approx_posts
            );
        }

        let boorus = search_sites("booru");
        assert!(boorus.len() >= 10);
        for pair in boorus.windows(2) {
            assert!(pair[0].approx_posts >= pair[1].approx_posts);
        }

        let sfw_only = search_sites_for_mode("4chan", true);
        assert_eq!(sfw_only.len(), 6);
        assert!(sfw_only.iter().all(|s| s.is_sfw_only));
    }

    // ========================================================================
    // 2. All 6 engine parsers + Gelbooru HTML fallback + SFW filtering
    // ========================================================================

    #[test]
    fn parse_danbooru_drops_meta_and_filters_above_general_in_sfw() {
        let site = find_site("danbooru").unwrap();
        let json = r#"[
            {
                "id": 1001,
                "created_at": "2026-01-15T12:00:00.000-05:00",
                "rating": "g",
                "md5": "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
                "image_width": 1920,
                "image_height": 1080,
                "file_size": 524288,
                "file_ext": "png",
                "preview_file_url": "https://cdn.donmai.us/180x180/aa/aa/aaa.jpg",
                "large_file_url": "https://cdn.donmai.us/sample/aa/aa/sample-aaa.jpg",
                "file_url": "https://cdn.donmai.us/original/aa/aa/aaa.png",
                "tag_string_general": "sky clouds",
                "tag_string_character": "hatsune_miku",
                "tag_string_copyright": "vocaloid",
                "tag_string_artist": "some_artist",
                "tag_string_meta": "highres commentary_request"
            },
            {
                "id": 1002,
                "created_at": "2026-01-15T12:05:00.000-05:00",
                "rating": "s",
                "md5": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
                "image_width": 800,
                "image_height": 1200,
                "file_size": 100000,
                "file_ext": "jpg",
                "preview_file_url": "https://cdn.donmai.us/180x180/bb/bb/bbb.jpg",
                "large_file_url": "https://cdn.donmai.us/sample/bb/bb/bbb.jpg",
                "file_url": "https://cdn.donmai.us/original/bb/bb/bbb.jpg",
                "tag_string_general": "swimsuit",
                "tag_string_character": "",
                "tag_string_copyright": "",
                "tag_string_artist": "",
                "tag_string_meta": "absurdres"
            },
            {
                "id": 1003,
                "created_at": "2026-01-15T12:10:00.000-05:00",
                "rating": "e",
                "md5": "cccccccccccccccccccccccccccccccc",
                "file_url": "https://cdn.donmai.us/original/cc/cc/ccc.jpg"
            }
        ]"#;

        let sfw_posts = parse_danbooru_json(site, json, true).unwrap();
        assert_eq!(sfw_posts.len(), 1);
        let p = &sfw_posts[0];
        assert_eq!(p.post_id, "1001");
        assert_eq!(p.rating, Rating::General);
        assert_eq!(p.md5.as_deref(), Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"));
        assert_eq!(p.tags.general, vec!["sky", "clouds"]);
        assert_eq!(p.tags.character, vec!["hatsune_miku"]);
        assert_eq!(p.tags.copyright, vec!["vocaloid"]);
        assert_eq!(p.tags.artist, vec!["some_artist"]);
        // Meta tags dropped!
        assert!(!p.tags.general.contains(&"highres".to_string()));
        assert_eq!(p.post_url, "https://safebooru.donmai.us/posts/1001");

        let all_posts = parse_danbooru_json(site, json, false).unwrap();
        assert_eq!(all_posts.len(), 3);
        assert_eq!(all_posts[1].rating, Rating::Sensitive);
        assert_eq!(all_posts[2].rating, Rating::Explicit);
    }

    #[test]
    fn parse_gelbooru_json_and_html_fallback() {
        let site = find_site("gelbooru").unwrap();
        let json = r#"{
            "@attributes": {"limit": 10, "offset": 0, "count": 2},
            "post": [
                {
                    "id": 55501,
                    "created_at": "Thu Jan 15 17:00:00 +0000 2026",
                    "rating": "general",
                    "md5": "11111111111111111111111111111111",
                    "width": 1200,
                    "height": 900,
                    "image": "11111111111111111111111111111111.jpg",
                    "file_url": "https://img3.gelbooru.com/images/11/11/1111.jpg",
                    "sample_url": "https://img3.gelbooru.com/samples/11/11/sample_1111.jpg",
                    "preview_url": "https://img3.gelbooru.com/thumbnails/11/11/thumbnail_1111.jpg",
                    "tags": "scenery mountain &amp; lake"
                },
                {
                    "id": 55502,
                    "change": 1768496500,
                    "rating": "sensitive",
                    "md5": "22222222222222222222222222222222",
                    "width": 800,
                    "height": 800,
                    "file_url": "https://img3.gelbooru.com/images/22/22/2222.png",
                    "tags": "portrait"
                }
            ]
        }"#;

        let sfw_posts = parse_gelbooru_json_or_html(site, json, true).unwrap();
        assert_eq!(sfw_posts.len(), 1);
        assert_eq!(sfw_posts[0].post_id, "55501");
        assert_eq!(sfw_posts[0].created_at, 1768496400);
        assert_eq!(sfw_posts[0].rating, Rating::General);

        let all_posts = parse_gelbooru_json_or_html(site, json, false).unwrap();
        assert_eq!(all_posts.len(), 2);
        assert_eq!(all_posts[1].created_at, 1768496500);

        // HTML fallback (Gelbooru article + classic span.thumb).
        let html = r#"
        <html><body>
        <article class="thumbnail-preview">
            <a id="p77701" href="index.php?page=post&amp;s=view&amp;id=77701">
                <img src="https://img3.gelbooru.com/thumbnails/ab/cd/thumbnail_abcdef0123456789abcdef0123456789.jpg"
                     title="forest sunset score:12 rating:general" />
            </a>
        </article>
        <span class="thumb" id="s77702">
            <a href="index.php?page=post&amp;s=view&amp;id=77702">
                <img src="//img3.gelbooru.com/thumbnails/de/ad/thumbnail_deadbeef0123456789abcdef01234567.jpg"
                     alt="beach score:5 rating:questionable" />
            </a>
        </span>
        </body></html>
        "#;

        let html_sfw = parse_gelbooru_json_or_html(site, html, true).unwrap();
        assert_eq!(html_sfw.len(), 1);
        assert_eq!(html_sfw[0].post_id, "77701");
        assert_eq!(
            html_sfw[0].md5.as_deref(),
            Some("abcdef0123456789abcdef0123456789")
        );
        assert_eq!(html_sfw[0].tags.general, vec!["forest", "sunset"]);

        let html_all = parse_gelbooru_html(site, html, false).unwrap();
        assert_eq!(html_all.len(), 2);
        assert_eq!(html_all[1].rating, Rating::Questionable);
        assert!(html_all[1].preview_url.starts_with("https://"));
    }

    #[test]
    fn parse_moebooru_json_works() {
        let site = find_site("konachan").unwrap();
        let json = r#"[
            {
                "id": 3001,
                "created_at": 1768400000,
                "rating": "s",
                "md5": "33333333333333333333333333333333",
                "width": 2560,
                "height": 1440,
                "file_size": 1500000,
                "file_ext": "png",
                "preview_url": "https://konachan.net/data/preview/33/33/3333.jpg",
                "sample_url": "https://konachan.net/sample/3333/sample.jpg",
                "file_url": "https://konachan.net/image/3333/full.png",
                "tags": "landscape night stars"
            },
            {
                "id": 3002,
                "created_at": 1768400100,
                "rating": "q",
                "md5": "44444444444444444444444444444444",
                "preview_url": "//konachan.com/data/preview/44.jpg",
                "file_url": "//konachan.com/image/44.jpg",
                "tags": "bikini"
            }
        ]"#;

        let sfw = parse_moebooru_json(site, json, true).unwrap();
        assert_eq!(sfw.len(), 1);
        assert_eq!(sfw[0].rating, Rating::General);
        assert_eq!(sfw[0].post_url, "https://konachan.net/post/show/3001");

        let all = parse_moebooru_json(site, json, false).unwrap();
        assert_eq!(all.len(), 2);
        assert_eq!(all[1].post_url, "https://konachan.com/post/show/3002");
    }

    #[test]
    fn parse_e621_json_works_and_drops_meta() {
        let site = find_site("e621").unwrap();
        let json = r#"{
            "posts": [
                {
                    "id": 4001,
                    "created_at": "2026-01-15T10:00:00.000-05:00",
                    "rating": "s",
                    "file": {
                        "width": 1600,
                        "height": 1200,
                        "ext": "png",
                        "size": 900000,
                        "md5": "55555555555555555555555555555555",
                        "url": "https://static1.e926.net/data/55/55/5555.png"
                    },
                    "preview": { "url": "https://static1.e926.net/data/preview/55/55/5555.jpg" },
                    "sample": { "url": "https://static1.e926.net/data/sample/55/55/5555.jpg" },
                    "tags": {
                        "general": ["forest", "river"],
                        "species": ["fox"],
                        "character": ["renamon"],
                        "copyright": ["digimon"],
                        "artist": ["brush_master"],
                        "meta": ["hi_res", "2026"],
                        "invalid": ["bad_tag"],
                        "lore": ["lore_tag"]
                    }
                },
                {
                    "id": 4002,
                    "created_at": "2026-01-15T10:05:00.000-05:00",
                    "rating": "e",
                    "file": {
                        "width": 800,
                        "height": 800,
                        "ext": "jpg",
                        "size": 120000,
                        "md5": "66666666666666666666666666666666",
                        "url": "https://static1.e621.net/data/66/66/6666.jpg"
                    },
                    "preview": { "url": "https://static1.e621.net/data/preview/66/66/6666.jpg" },
                    "sample": { "url": "https://static1.e621.net/data/sample/66/66/6666.jpg" },
                    "tags": { "general": ["nsfw"] }
                }
            ]
        }"#;

        let sfw = parse_e621_json(site, json, true).unwrap();
        assert_eq!(sfw.len(), 1);
        assert_eq!(sfw[0].post_url, "https://e926.net/posts/4001");
        assert!(sfw[0].tags.general.contains(&"fox".to_string()));
        assert!(!sfw[0].tags.general.contains(&"hi_res".to_string()));
        assert_eq!(sfw[0].tags.artist, vec!["brush_master"]);
    }

    #[test]
    fn parse_philomena_json_works() {
        let site = find_site("derpibooru").unwrap();
        let json = r#"{
            "images": [
                {
                    "id": 9001,
                    "created_at": "2026-01-15T15:00:00Z",
                    "sha512_hash": "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
                    "width": 1920,
                    "height": 1080,
                    "size": 450000,
                    "format": "png",
                    "representations": {
                        "thumb": "https://derpicdn.net/img/2026/1/15/9001/thumb.png",
                        "large": "https://derpicdn.net/img/2026/1/15/9001/large.png",
                        "full": "https://derpicdn.net/img/2026/1/15/9001/full.png"
                    },
                    "tags": ["safe", "artist:alice", "oc:spark", "meta:test", "clouds"]
                },
                {
                    "id": 9002,
                    "created_at": "2026-01-15T15:10:00Z",
                    "width": 1000,
                    "height": 1000,
                    "size": 200000,
                    "format": "jpg",
                    "representations": {
                        "thumb": "https://derpicdn.net/img/9002/thumb.jpg",
                        "full": "https://derpicdn.net/img/9002/full.jpg"
                    },
                    "tags": ["suggestive", "beach"]
                }
            ]
        }"#;

        let sfw = parse_philomena_json(site, json, true).unwrap();
        assert_eq!(sfw.len(), 1);
        let p = &sfw[0];
        assert_eq!(p.rating, Rating::General);
        assert!(p.sha512.is_some());
        assert_eq!(p.tags.artist, vec!["alice"]);
        assert_eq!(p.tags.character, vec!["spark"]);
        assert_eq!(p.tags.general, vec!["clouds"]);

        let all = parse_philomena_json(site, json, false).unwrap();
        assert_eq!(all.len(), 2);
        assert_eq!(all[1].rating, Rating::Sensitive);
    }

    #[test]
    fn parse_fourchan_catalog_and_thread_json() {
        let sfw_board = find_site("4chan-wg").unwrap();
        let nsfw_board = find_site("4chan-h").unwrap();

        // Base64 MD5 of empty byte slice `d41d8cd98f00b204e9800998ecf8427e` is `1B2M2Y8AsgTpgAmY7PhCfg==`.
        let catalog = r#"[
            {
                "page": 1,
                "threads": [
                    {
                        "no": 80001,
                        "time": 1768500000,
                        "tim": 1768500000123456,
                        "ext": ".jpg",
                        "md5": "1B2M2Y8AsgTpgAmY7PhCfg==",
                        "w": 3840,
                        "h": 2160,
                        "fsize": 2048000,
                        "sub": "Nature Wallpapers",
                        "com": "Share crisp 4K mountain views"
                    },
                    {
                        "no": 80002,
                        "time": 1768500100,
                        "sub": "Text-only sticky"
                    }
                ]
            }
        ]"#;

        let posts = parse_fourchan_catalog_json(sfw_board, catalog, "mountain", true).unwrap();
        assert_eq!(posts.len(), 1);
        assert_eq!(posts[0].thread_id.as_deref(), Some("80001"));
        assert_eq!(
            posts[0].md5.as_deref(),
            Some("d41d8cd98f00b204e9800998ecf8427e")
        );
        assert_eq!(
            posts[0].preview_url,
            "https://i.4cdn.org/wg/1768500000123456s.jpg"
        );
        assert_eq!(
            posts[0].file_url,
            "https://i.4cdn.org/wg/1768500000123456.jpg"
        );
        assert_eq!(posts[0].post_url, "https://boards.4chan.org/wg/thread/80001");

        // Negative query term filters it out.
        let excluded = parse_fourchan_catalog_json(sfw_board, catalog, "-mountain", true).unwrap();
        assert!(excluded.is_empty());

        // NSFW board strictly returns empty in SFW mode.
        let nsfw_in_sfw = parse_fourchan_catalog_json(nsfw_board, catalog, "", true).unwrap();
        assert!(nsfw_in_sfw.is_empty());

        // Thread strip JSON parsing.
        let thread_json = r#"{
            "posts": [
                {"no": 80001, "time": 1768500000, "tim": 1768500000123456, "ext": ".jpg", "w": 1920, "h": 1080, "fsize": 500000},
                {"no": 80005, "time": 1768500050, "com": "Nice!"},
                {"no": 80009, "time": 1768500090, "tim": 1768500090654321, "ext": ".webm", "w": 1280, "h": 720, "fsize": 3000000}
            ]
        }"#;
        let strip = parse_fourchan_thread_json(sfw_board, "80001", thread_json, true).unwrap();
        assert_eq!(strip.len(), 2);
        assert_eq!(strip[1].post_id, "80009");
        assert_eq!(strip[1].file_ext, "webm");
        assert_eq!(
            strip[1].post_url,
            "https://boards.4chan.org/wg/thread/80001#p80009"
        );
    }

    #[test]
    fn sfw_query_rewrites_strip_overrides_and_apply_engine_syntax() {
        let danbooru = find_site("danbooru").unwrap();
        assert_eq!(
            rewrite_query_for_sfw(danbooru, "landscape rating:explicit -rating:general", true),
            Some("landscape rating:general".to_string())
        );

        let gelbooru = find_site("gelbooru").unwrap();
        assert_eq!(
            rewrite_query_for_sfw(gelbooru, "sky", true),
            Some("sky rating:general".to_string())
        );

        let rule34 = find_site("rule34").unwrap();
        assert_eq!(
            rewrite_query_for_sfw(rule34, "sky", true),
            Some("sky rating:safe".to_string())
        );

        let e621 = find_site("e621").unwrap();
        assert_eq!(
            rewrite_query_for_sfw(e621, "fox rating:e", true),
            Some("fox rating:safe".to_string())
        );

        let derpi = find_site("derpibooru").unwrap();
        assert_eq!(
            rewrite_query_for_sfw(derpi, "explicit, twilight sparkle", true),
            Some("twilight sparkle, safe".to_string())
        );
        assert_eq!(
            rewrite_query_for_sfw(derpi, "", true),
            Some("safe".to_string())
        );

        let nsfw_4chan = find_site("4chan-h").unwrap();
        assert_eq!(rewrite_query_for_sfw(nsfw_4chan, "", true), None);
    }

    // ========================================================================
    // 3. SSRF / URL / IP / bare-number / 2048-char safety rejection
    // ========================================================================

    #[test]
    fn safety_constants_match_spec() {
        assert_eq!(MAX_REDIRECTS, 5);
        assert_eq!(MAX_FETCH_BYTES, 32 * 1024 * 1024);
        assert_eq!(MAX_URL_LEN, 2048);
        assert_eq!(MAX_VIDEO_DIRECT_ADD_BYTES, 300 * 1024 * 1024);
    }

    #[test]
    fn safety_rejects_bad_schemes_long_urls_and_numeric_hosts() {
        // Non-http(s) schemes.
        for bad in [
            "file:///C:/Windows/System32/drivers/etc/hosts",
            "ftp://example.com/file.png",
            "javascript:alert(1)",
            "data:image/png;base64,AAAA",
            "gopher://127.0.0.1:70/",
            "https://user:pass@danbooru.donmai.us/posts.json",
        ] {
            assert!(
                validate_url_syntax(bad).is_err(),
                "expected rejection for {bad}"
            );
        }

        // URL length boundary: 2048 OK, 2049 rejected.
        let prefix = "https://danbooru.donmai.us/posts.json?q=";
        let exact_2048 = format!("{}{}", prefix, "a".repeat(MAX_URL_LEN - prefix.len()));
        assert_eq!(exact_2048.len(), MAX_URL_LEN);
        assert!(validate_url_syntax(&exact_2048).is_ok());

        let too_long = format!("{}a", exact_2048);
        assert_eq!(
            validate_url_syntax(&too_long),
            Err(SafetyError::UrlTooLong)
        );

        // Bare numeric, hex, octal, shorthand IPv4 forms.
        for numeric in [
            "http://2130706433/",
            "http://134744072/",
            "http://0x7f000001/",
            "http://0x7f.0.0.1/",
            "http://0177.0.0.1/",
            "http://010.0.0.1/",
            "http://127.1/",
            "http://192.168.1/",
            "http://1.1.1.1./",
        ] {
            assert_eq!(
                validate_url_syntax(numeric),
                Err(SafetyError::DisallowedNumericHost),
                "expected DisallowedNumericHost for {numeric}"
            );
        }

        // Local hostnames.
        for local in [
            "http://localhost/test",
            "http://sub.localhost/test",
            "http://mybox.local/test",
            "http://metadata.google.internal/computeMetadata/v1/",
            "http://router.home.arpa/",
        ] {
            assert_eq!(
                validate_url_syntax(local),
                Err(SafetyError::DisallowedHostname),
                "expected DisallowedHostname for {local}"
            );
        }
    }

    #[test]
    fn safety_rejects_all_private_and_special_ip_ranges() {
        let blocked_v4 = [
            Ipv4Addr::new(0, 0, 0, 0),
            Ipv4Addr::new(0, 10, 20, 30),
            Ipv4Addr::new(10, 0, 0, 1),
            Ipv4Addr::new(100, 64, 0, 1),
            Ipv4Addr::new(100, 127, 255, 254),
            Ipv4Addr::new(127, 0, 0, 1),
            Ipv4Addr::new(127, 10, 20, 30),
            Ipv4Addr::new(169, 254, 169, 254),
            Ipv4Addr::new(172, 16, 0, 1),
            Ipv4Addr::new(172, 31, 255, 255),
            Ipv4Addr::new(192, 0, 0, 1),
            Ipv4Addr::new(192, 0, 2, 1),
            Ipv4Addr::new(192, 168, 0, 1),
            Ipv4Addr::new(198, 18, 0, 1),
            Ipv4Addr::new(198, 51, 100, 1),
            Ipv4Addr::new(203, 0, 113, 1),
            Ipv4Addr::new(224, 0, 0, 1),
            Ipv4Addr::new(240, 0, 0, 1),
            Ipv4Addr::new(255, 255, 255, 255),
        ];
        for ip in blocked_v4 {
            assert_eq!(
                validate_ip(IpAddr::V4(ip)),
                Err(SafetyError::DisallowedIp),
                "IPv4 {ip} must be blocked"
            );
            let url = format!("https://{ip}/");
            assert!(validate_url_syntax(&url).is_err());
        }

        let blocked_v6: [&str; 12] = [
            "::",
            "::1",
            "fc00::1",
            "fd12:3456:789a::1",
            "fe80::1",
            "fec0::1",
            "ff02::1",
            "2001:db8::1",
            "::ffff:127.0.0.1",
            "::ffff:169.254.169.254",
            "64:ff9b::10.0.0.1",
            "2002:c0a8:0101::1",
        ];
        for s in blocked_v6 {
            let ip: Ipv6Addr = s.parse().unwrap();
            assert_eq!(
                validate_ip(IpAddr::V6(ip)),
                Err(SafetyError::DisallowedIp),
                "IPv6 {s} must be blocked"
            );
            let url = format!("https://[{s}]/");
            assert!(validate_url_syntax(&url).is_err());
        }

        // Public IPs and valid booru URLs pass syntax validation.
        assert!(validate_ip(IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1))).is_ok());
        assert!(validate_ip(IpAddr::V4(Ipv4Addr::new(100, 63, 255, 255))).is_ok());
        assert!(validate_ip(IpAddr::V4(Ipv4Addr::new(172, 32, 0, 1))).is_ok());
        assert!(validate_ip(IpAddr::V6("2606:4700:4700::1111".parse().unwrap())).is_ok());
        assert!(validate_url_syntax("https://danbooru.donmai.us/posts.json?limit=20").is_ok());
    }

    // ========================================================================
    // 4. Merged date interleaving + MD5 multi-site deduplication
    // ========================================================================

    fn sample_post(
        site_id: &str,
        post_id: &str,
        created_at: i64,
        rating: Rating,
        md5: Option<&str>,
    ) -> FeedPost {
        let site = find_site(site_id).unwrap();
        let post_url = format!("{}/post/{}", site.base_url, post_id);
        let badge = FeedPost::primary_badge(site, post_id, &post_url);
        FeedPost {
            site: site.id.to_string(),
            post_id: post_id.to_string(),
            created_at,
            rating,
            md5: md5.map(|s| s.to_string()),
            sha512: None,
            width: 1000,
            height: 800,
            file_size: 12345,
            file_ext: "png".to_string(),
            preview_url: format!("{}/thumb/{}.jpg", site.base_url, post_id),
            sample_url: format!("{}/sample/{}.jpg", site.base_url, post_id),
            file_url: format!("{}/orig/{}.png", site.base_url, post_id),
            post_url,
            tags: SiteTags::default(),
            thread_id: None,
            sources: vec![badge],
            is_manga: false,
            title: None,
            page_count: 0,
            score: None,
            fav_count: None,
        }
    }

    #[test]
    fn merge_posts_interleaves_by_date_dedups_md5_and_attaches_site_badges() {
        let shared_md5 = "abcdefabcdefabcdefabcdefabcdefab";

        let mut dan_shared = sample_post("danbooru", "10", 1_700_000_200, Rating::General, Some(shared_md5));
        dan_shared.tags.artist.push("cool_artist".into());

        let gel_shared = sample_post("gelbooru", "20", 1_700_000_250, Rating::General, Some(shared_md5));
        let moe_newest = sample_post("yandere", "30", 1_700_000_500, Rating::General, Some("11111111111111111111111111111111"));
        let dan_oldest = sample_post("danbooru", "11", 1_700_000_100, Rating::General, None);
        let gel_nomd5 = sample_post("gelbooru", "21", 1_700_000_300, Rating::General, None);

        // Cross-site rating disagreement: general on one, sensitive on another -> dropped in SFW!
        let conflict_md5 = "99999999999999999999999999999999";
        let conflict_a = sample_post("danbooru", "12", 1_700_000_400, Rating::General, Some(conflict_md5));
        let conflict_b = sample_post("gelbooru", "22", 1_700_000_405, Rating::Sensitive, Some(conflict_md5));

        let merged = merge_posts(
            vec![
                vec![dan_shared, dan_oldest, conflict_a],
                vec![gel_shared, gel_nomd5, conflict_b],
                vec![moe_newest],
            ],
            true,
        );

        // Expect 4 posts: conflict dropped, shared_md5 deduped into 1 tile with 2 badges.
        assert_eq!(merged.len(), 4);
        assert_eq!(merged[0].site, "yandere"); // ts 500
        assert_eq!(merged[1].site, "gelbooru"); // ts 300 (no MD5)
        assert_eq!(merged[2].created_at, 1_700_000_250); // shared MD5 kept newest ts
        assert_eq!(merged[3].site, "danbooru"); // ts 100

        // Shared MD5 tile carries BOTH Danbooru ('D') and Gelbooru ('G') badges + merged artist tag.
        let shared = &merged[2];
        assert_eq!(shared.sources.len(), 2);
        assert_eq!(shared.sources[0].site_id, "danbooru");
        assert_eq!(shared.sources[0].icon_letter, 'D');
        assert_eq!(shared.sources[1].site_id, "gelbooru");
        assert_eq!(shared.sources[1].icon_letter, 'G');
        assert_eq!(shared.tags.artist, vec!["cool_artist"]);
    }

    // ========================================================================
    // 5. 512 MB RAM cache LRU eviction, opaque keys & instant clear
    // ========================================================================

    #[test]
    fn ram_cache_default_cap_lru_eviction_and_instant_clear() {
        let default_cache = RamCache::new();
        assert_eq!(default_cache.max_bytes(), 512 * 1024 * 1024);

        // Small bounded cache to verify strict LRU eviction order.
        let cache = RamCache::with_capacity(100);
        let k1 = cache.put("image/jpeg", vec![1u8; 40]);
        let k2 = cache.put("image/png", vec![2u8; 40]);
        assert_eq!(k1.len(), 32);
        assert_ne!(k1, k2);
        assert!(k1.bytes().all(|b| b.is_ascii_hexdigit()));
        assert_eq!(cache.total_bytes(), 80);

        // Touch k1 so k2 becomes LRU.
        let (mime1, data1) = cache.get(&k1).unwrap();
        assert_eq!(mime1, "image/jpeg");
        assert_eq!(data1.len(), 40);

        // Inserting 40 bytes evicts k2 (LRU), retaining k1 + k3 = 80 bytes.
        let k3 = cache.put("image/webp", vec![3u8; 40]);
        assert!(cache.get(&k2).is_none());
        assert!(cache.get(&k1).is_some());
        assert!(cache.get(&k3).is_some());
        assert_eq!(cache.total_bytes(), 80);

        // Oversized entry (> max_bytes) is rejected without corrupting existing entries.
        assert!(cache.try_put("video/webm", vec![9u8; 101]).is_none());
        assert_eq!(cache.total_bytes(), 80);

        // Instant clear timing check on 16 MiB payload (must finish far under 1 s).
        let big = RamCache::new();
        for _ in 0..16 {
            big.put("application/octet-stream", vec![0xABu8; 1024 * 1024]);
        }
        assert_eq!(big.total_bytes(), 16 * 1024 * 1024);

        let started = Instant::now();
        big.clear();
        let elapsed = started.elapsed();
        assert_eq!(big.total_bytes(), 0);
        assert!(big.is_empty());
        assert!(
            elapsed.as_millis() < 1000,
            "cache clear took {:?}, must be < 1 s",
            elapsed
        );
    }

    // ========================================================================
    // 6. FeedClient network gating, lock wipe & request builders
    // ========================================================================

    #[test]
    fn client_refuses_all_network_calls_when_disabled_and_lock_clears_state() {
        let client = FeedClient::new(false).unwrap();
        assert!(!client.is_network_enabled());

        assert!(matches!(
            client.fetch_site_page("danbooru", "landscape", 1, 20, true),
            Err(FeedError::NetworkDisabled)
        ));
        assert!(matches!(
            client.fetch_merged_feed(&["danbooru".into()], "", 1, 20, true),
            Err(FeedError::NetworkDisabled)
        ));
        assert!(matches!(
            client.fetch_fourchan_thread("wg", "12345", true),
            Err(FeedError::NetworkDisabled)
        ));
        assert!(matches!(
            client.fetch_cached_media("https://danbooru.donmai.us/favicon.ico", None),
            Err(FeedError::NetworkDisabled)
        ));

        // Populate cache and credentials, enable network, then lock().
        client.set_network_enabled(true);
        client.set_credentials("danbooru", "alice".into(), "secret".into());
        let key = client.cache().put("image/png", vec![42u8; 1024]);
        assert!(client.get_cached_media(&key).is_some());

        client.lock();
        assert!(!client.is_network_enabled());
        assert!(client.get_cached_media(&key).is_none());
        assert_eq!(client.cache().total_bytes(), 0);

        // Even with network enabled, unsafe URLs fail before touching any socket.
        client.set_network_enabled(true);
        assert!(matches!(
            client.fetch_bytes("http://127.0.0.1/secret", None, MAX_FETCH_BYTES),
            Err(FeedError::UnsafeUrl(SafetyError::DisallowedIp))
        ));
        assert!(matches!(
            client.fetch_bytes("http://2130706433/secret", None, MAX_FETCH_BYTES),
            Err(FeedError::UnsafeUrl(SafetyError::DisallowedNumericHost))
        ));
    }

    #[test]
    fn request_builder_handles_credentials_and_sfw_mirrors() {
        let dan = find_site("danbooru").unwrap();
        let creds = SiteCredentials {
            user: "alice".into(),
            key: "apikey123".into(),
        };
        let (url, auth) = build_site_request(dan, "sky rating:general", 2, 40, true, Some(&creds)).unwrap();
        assert!(url.starts_with("https://safebooru.donmai.us/posts.json?"));
        assert!(url.contains("page=2"));
        assert!(url.contains("limit=40"));
        assert!(auth.unwrap().starts_with("Basic "));

        let gel = find_site("gelbooru").unwrap();
        let (g_url, g_auth) = build_site_request(gel, "sky", 1, 25, false, Some(&creds)).unwrap();
        assert!(g_url.contains("pid=0"));
        assert!(g_url.contains("api_key=apikey123"));
        assert!(g_url.contains("user_id=alice"));
        assert!(g_auth.is_none());

        let r34 = find_site("rule34").unwrap();
        let (r_url, _) = build_site_request(r34, "sky rating:safe", 1, 20, true, None).unwrap();
        assert!(r_url.starts_with("https://api.rule34.xxx/index.php?"));

        let e621 = find_site("e621").unwrap();
        let (e_url, e_auth) = build_site_request(e621, "fox rating:safe", 1, 20, true, Some(&creds)).unwrap();
        assert!(e_url.starts_with("https://e926.net/posts.json?"));
        assert!(e_auth.unwrap().starts_with("Basic "));

        let derpi = find_site("derpibooru").unwrap();
        let (p_url, _) = build_site_request(derpi, "safe", 1, 20, true, Some(&creds)).unwrap();
        assert!(p_url.starts_with("https://derpibooru.org/api/v1/json/search/images?"));
        assert!(p_url.contains("key=apikey123"));
    }
}
