use feeds::{
    find_site, search_sites, FeedClient, FeedPost, SiteDef, SiteTags, UnifiedQuery,
    MAX_VIDEO_DIRECT_ADD_BYTES,
};
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use store::{FeedLibraryMatch, SiteAccount, Store};

#[derive(Debug, Clone, Serialize)]
pub struct SiteInfoDto {
    pub id: String,
    pub name: String,
    pub engine: String,
    pub approx_posts: u64,
    pub is_sfw_only: bool,
    pub icon_letter: String,
    pub icon_key: Option<String>,
    pub board: Option<String>,
    pub is_manga: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UiSiteBadge {
    pub site_id: String,
    pub icon_letter: char,
    pub post_id: String,
    pub post_url: String,
    #[serde(default)]
    pub icon_key: Option<String>,
    #[serde(default)]
    pub board: Option<String>,
}

impl From<&SiteDef> for SiteInfoDto {
    fn from(s: &SiteDef) -> Self {
        Self {
            id: s.id.to_string(),
            name: s.name.to_string(),
            engine: format!("{:?}", s.engine),
            approx_posts: s.approx_posts,
            is_sfw_only: s.is_sfw_only,
            icon_letter: s.icon_letter.to_string(),
            icon_key: None,
            board: s.board.map(|b| b.to_string()),
            is_manga: s.is_manga(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UiFeedPost {
    pub site: String,
    pub post_id: String,
    pub created_at: i64,
    pub rating: String,
    pub md5: Option<String>,
    pub sha512: Option<String>,
    pub width: u32,
    pub height: u32,
    pub file_size: u64,
    pub file_ext: String,
    pub post_url: String,
    pub file_url: String,
    pub preview_key: Option<String>,
    pub sample_key: Option<String>,
    #[serde(default)]
    pub anim_key: Option<String>,
    pub tags: SiteTags,
    pub thread_id: Option<String>,
    pub sources: Vec<UiSiteBadge>,
    pub in_library: bool,
    #[serde(default)]
    pub library_match: Option<FeedLibraryMatch>,
    pub too_big_for_direct_add: bool,
    #[serde(default)]
    pub is_manga: bool,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub page_count: u32,
    #[serde(default)]
    pub score: Option<i64>,
    #[serde(default)]
    pub fav_count: Option<i64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SiteQueryPreviewDto {
    pub site_id: String,
    pub site_name: String,
    pub engine: String,
    pub skipped_sfw: bool,
    pub query: String,
    pub extra_params: Vec<(String, String)>,
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UiFeedMangaDetail {
    pub site: String,
    pub post_id: String,
    pub title: String,
    pub page_count: u32,
    pub chapters: Vec<feeds::RemoteMangaChapter>,
    pub page_keys: Vec<String>,
}

pub struct FeedManager {
    pub client: Arc<FeedClient>,
    pub inflight: Arc<AtomicUsize>,
}

impl Default for FeedManager {
    fn default() -> Self {
        Self {
            client: Arc::new(FeedClient::new(false).expect("FeedClient TLS init")),
            inflight: Arc::new(AtomicUsize::new(0)),
        }
    }
}

impl FeedManager {
    pub fn set_network_enabled(&self, enabled: bool) {
        self.client.set_network_enabled(enabled);
        if !enabled {
            self.client.clear_cache();
        }
    }

    pub fn is_busy(&self) -> bool {
        self.inflight.load(Ordering::Relaxed) > 0
    }

    pub fn lock(&self) {
        self.client.lock();
    }

    pub fn sync_accounts(&self, accounts: &[SiteAccount]) {
        self.client.clear_credentials();
        for ac in accounts {
            self.client
                .set_credentials(&ac.site, ac.user.clone(), ac.key.clone());
        }
    }

    pub fn get_cached_media(&self, key: &str) -> Option<(String, Vec<u8>)> {
        self.client.get_cached_media(key)
    }

    pub fn get_or_fetch_media_arc(&self, key: &str) -> Option<Arc<feeds::CachedAsset>> {
        self.client.get_or_fetch_cached_media_arc(key)
    }

    pub fn get_or_fetch_media(&self, key: &str) -> Option<(String, Vec<u8>)> {
        self.client.get_or_fetch_cached_media(key)
    }

    pub fn list_sites(&self, filter: &str) -> Vec<SiteInfoDto> {
        search_sites(filter)
            .into_iter()
            .map(|s| {
                let mut dto = SiteInfoDto::from(s);
                dto.icon_key = self.client.register_lazy_media(&s.favicon_url());
                dto
            })
            .collect()
    }

    pub fn preview_query(
        &self,
        sources: &[String],
        query: &str,
        sfw: bool,
    ) -> Vec<SiteQueryPreviewDto> {
        let uq = UnifiedQuery::parse(query);
        let mut out = Vec::with_capacity(sources.len());
        for sid in sources {
            let Some(site) = find_site(sid) else {
                continue;
            };
            let has_creds = self.client.has_credentials(site.id);
            match uq.compile_for_site(site, sfw, has_creds) {
                Some(compiled) => out.push(SiteQueryPreviewDto {
                    site_id: site.id.to_string(),
                    site_name: site.name.to_string(),
                    engine: format!("{:?}", site.engine),
                    skipped_sfw: false,
                    query: compiled.query,
                    extra_params: compiled.extra_params,
                    notes: compiled.notes,
                }),
                None => out.push(SiteQueryPreviewDto {
                    site_id: site.id.to_string(),
                    site_name: site.name.to_string(),
                    engine: format!("{:?}", site.engine),
                    skipped_sfw: true,
                    query: String::new(),
                    extra_params: Vec::new(),
                    notes: vec!["skipped while SFW only is checked".into()],
                }),
            }
        }
        out
    }

    fn site_icon_and_board(&self, site_id: &str) -> (Option<String>, Option<String>) {
        if let Some(s) = find_site(site_id) {
            let icon_key = self.client.register_lazy_media(&s.favicon_url());
            let board = s.board.map(|b| b.to_string());
            (icon_key, board)
        } else {
            (None, None)
        }
    }

    pub fn fetch_feed_page(
        &self,
        store: Option<&Store>,
        sources: &[String],
        query: &str,
        page: u32,
        sfw: bool,
    ) -> Result<Vec<UiFeedPost>, String> {
        self.inflight.fetch_add(1, Ordering::Relaxed);
        let res = (|| {
            let merged = self
                .client
                .fetch_merged_feed(sources, query, page, 40, sfw)
                .map_err(|e| e.to_string())?;
            if merged.posts.is_empty() && !merged.issues.is_empty() {
                let summary: Vec<String> = merged
                    .issues
                    .iter()
                    .map(|i| format!("{}: {}", i.site_id, i.message))
                    .collect();
                return Err(summary.join(" · "));
            }

            let mut out = Vec::with_capacity(merged.posts.len());
            for p in merged.posts {
                // Register opaque keys lazily (zero image downloads during page load!).
                // Thumbnails stream in parallel on demand via http://media.localhost/feed/<key>,
                // and sample previews only download when the user clicks a post.
                let ref_url = (!p.post_url.is_empty()).then_some(p.post_url.as_str());
                let preview_key = self
                    .client
                    .register_lazy_media_with_referer(&p.preview_url, ref_url);
                let sample_key = self
                    .client
                    .register_lazy_media_with_referer(&p.sample_url, ref_url);
                let ext_low = p.file_ext.to_ascii_lowercase();
                let is_video = matches!(ext_low.as_str(), "mp4" | "webm" | "mkv");
                let is_anim = is_video || matches!(ext_low.as_str(), "gif" | "apng");
                let anim_key = if is_anim {
                    let s_low = p.sample_url.to_ascii_lowercase();
                    let sample_is_anim = s_low.contains(".mp4")
                        || s_low.contains(".webm")
                        || s_low.contains(".gif");
                    let best_anim_url = if sample_is_anim {
                        &p.sample_url
                    } else {
                        &p.file_url
                    };
                    self.client
                        .register_lazy_media_with_referer(best_anim_url, ref_url)
                } else {
                    None
                };
                let ui_sources: Vec<UiSiteBadge> = p
                    .sources
                    .iter()
                    .map(|b| {
                        let (icon_key, board) = self.site_icon_and_board(&b.site_id);
                        UiSiteBadge {
                            site_id: b.site_id.clone(),
                            icon_letter: b.icon_letter,
                            post_id: b.post_id.clone(),
                            post_url: b.post_url.clone(),
                            icon_key,
                            board,
                        }
                    })
                    .collect();
                let in_library = store
                    .and_then(|s| s.has_md5_or_sha512(p.md5.as_deref(), p.sha512.as_deref()).ok())
                    .unwrap_or(false);
                let too_big = is_video && p.file_size > MAX_VIDEO_DIRECT_ADD_BYTES as u64;
                out.push(to_ui_post(
                    p,
                    preview_key,
                    sample_key,
                    anim_key,
                    ui_sources,
                    in_library,
                    None,
                    too_big,
                ));
            }
            Ok(out)
        })();
        self.inflight.fetch_sub(1, Ordering::Relaxed);
        res
    }

    pub fn fetch_manga_detail(
        &self,
        site: &str,
        post_id: &str,
        chapter_id: Option<&str>,
    ) -> Result<UiFeedMangaDetail, String> {
        self.inflight.fetch_add(1, Ordering::Relaxed);
        let res = (|| {
            let info = self
                .client
                .fetch_manga_detail(site, post_id, chapter_id)
                .map_err(|e| e.to_string())?;
            let ref_opt = (!info.referer.is_empty()).then_some(info.referer.as_str());
            let mut page_keys = Vec::with_capacity(info.page_urls.len());
            for u in &info.page_urls {
                if let Some(k) = self.client.register_lazy_media_with_referer(u, ref_opt) {
                    page_keys.push(k);
                }
            }
            Ok(UiFeedMangaDetail {
                site: info.site,
                post_id: info.post_id,
                title: info.title,
                page_count: info.page_count,
                chapters: info.chapters,
                page_keys,
            })
        })();
        self.inflight.fetch_sub(1, Ordering::Relaxed);
        res
    }

    pub fn download_manga_pages(
        &self,
        site: &str,
        post_id: &str,
        chapter_id: Option<&str>,
    ) -> Result<(feeds::RemoteMangaInfo, Vec<(usize, String, Vec<u8>)>), String> {
        self.inflight.fetch_add(1, Ordering::Relaxed);
        let res = (|| {
            let info = self
                .client
                .fetch_manga_detail(site, post_id, chapter_id)
                .map_err(|e| e.to_string())?;
            if info.page_urls.is_empty() {
                return Err("No downloadable pages found for this manga/chapter.".into());
            }
            let max_pages = info.page_urls.len().min(150);
            let urls: Vec<(usize, String)> = info.page_urls[..max_pages]
                .iter()
                .cloned()
                .enumerate()
                .collect();
            let referer = info.referer.clone();
            let client = Arc::clone(&self.client);
            let next_idx = std::sync::atomic::AtomicUsize::new(0);
            let collected: parking_lot::Mutex<Vec<(usize, String, Vec<u8>)>> =
                parking_lot::Mutex::new(Vec::with_capacity(urls.len()));
            let workers = 4usize.min(urls.len().max(1));

            std::thread::scope(|s| {
                for _ in 0..workers {
                    s.spawn(|| loop {
                        let i = next_idx.fetch_add(1, Ordering::Relaxed);
                        if i >= urls.len() {
                            break;
                        }
                        let (page_idx, raw_url) = &urls[i];
                        let target_url = if raw_url.starts_with("https://e-hentai.org/s/") {
                            match feeds::resolve_ehentai_page_image(&client, raw_url) {
                                Ok(u) => u,
                                Err(_) => continue,
                            }
                        } else {
                            raw_url.clone()
                        };
                        let ref_opt = (!referer.is_empty()).then_some(referer.as_str());
                        let mut fetched = client
                            .fetch_direct_add_media(&target_url, ref_opt, false)
                            .or_else(|_| client.fetch_direct_add_media(&target_url, None, false));
                        // Fallback extension probe (e.g. ASMHentai uses .png/.webp on some pages)
                        if fetched.is_err() && target_url.ends_with(".jpg") {
                            let stem = &target_url[..target_url.len() - 4];
                            for alt in ["png", "webp"] {
                                let cand = format!("{stem}.{alt}");
                                if let Ok(ok) = client.fetch_direct_add_media(&cand, ref_opt, false) {
                                    fetched = Ok(ok);
                                    break;
                                }
                            }
                        }
                        if let Ok((mime, bytes)) = fetched {
                            if bytes.len() >= 128 {
                                let ext = if mime.contains("png") {
                                    "png"
                                } else if mime.contains("webp") {
                                    "webp"
                                } else if mime.contains("gif") {
                                    "gif"
                                } else {
                                    "jpg"
                                };
                                collected.lock().push((*page_idx, ext.to_string(), bytes));
                            }
                        }
                    });
                }
            });

            let mut pages = collected.into_inner();
            pages.sort_by_key(|(idx, _, _)| *idx);
            if pages.is_empty() {
                return Err("Could not download any pages from source.".into());
            }
            Ok((info, pages))
        })();
        self.inflight.fetch_sub(1, Ordering::Relaxed);
        res
    }

    pub fn download_post_original(&self, post: &UiFeedPost) -> Result<Vec<u8>, String> {
        if post.too_big_for_direct_add {
            return Err("Video exceeds 300 MB; use Open Source instead.".into());
        }
        let is_video = matches!(
            post.file_ext.to_ascii_lowercase().as_str(),
            "mp4" | "webm" | "mkv"
        );
        let ref_url = (!post.post_url.is_empty()).then_some(post.post_url.as_str());
        self.inflight.fetch_add(1, Ordering::Relaxed);
        let res = (|| {
            if !post.file_url.is_empty() {
                if let Ok((_, bytes)) = self
                    .client
                    .fetch_direct_add_media(&post.file_url, ref_url, is_video)
                {
                    if !bytes.is_empty() {
                        return Ok(bytes);
                    }
                }
                if ref_url.is_some() {
                    if let Ok((_, bytes)) = self
                        .client
                        .fetch_direct_add_media(&post.file_url, None, is_video)
                    {
                        if !bytes.is_empty() {
                            return Ok(bytes);
                        }
                    }
                }
            }
            // Fallback to already-registered/cached anim, sample, or preview media
            for opt_key in [&post.anim_key, &post.sample_key, &post.preview_key] {
                if let Some(k) = opt_key.as_deref() {
                    if let Some((_, bytes)) = self.client.get_or_fetch_cached_media(k) {
                        if !bytes.is_empty() {
                            return Ok(bytes);
                        }
                    }
                }
            }
            Err("Could not download media from source (site blocked or unavailable). Try Open Source.".to_string())
        })();
        self.inflight.fetch_sub(1, Ordering::Relaxed);
        res
    }
}

#[allow(clippy::too_many_arguments)]
fn to_ui_post(
    p: FeedPost,
    preview_key: Option<String>,
    sample_key: Option<String>,
    anim_key: Option<String>,
    sources: Vec<UiSiteBadge>,
    in_library: bool,
    library_match: Option<FeedLibraryMatch>,
    too_big: bool,
) -> UiFeedPost {
    UiFeedPost {
        site: p.site,
        post_id: p.post_id,
        created_at: p.created_at,
        rating: p.rating.as_str().to_string(),
        md5: p.md5,
        sha512: p.sha512,
        width: p.width,
        height: p.height,
        file_size: p.file_size,
        file_ext: p.file_ext,
        post_url: p.post_url,
        file_url: p.file_url,
        preview_key,
        sample_key,
        anim_key,
        tags: p.tags,
        thread_id: p.thread_id,
        sources,
        in_library,
        library_match,
        too_big_for_direct_add: too_big,
        is_manga: p.is_manga,
        title: p.title,
        page_count: p.page_count,
        score: p.score,
        fav_count: p.fav_count,
    }
}
