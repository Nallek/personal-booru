use std::collections::{HashMap, VecDeque};
use std::io::Read;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use parking_lot::{Condvar, Mutex, RwLock};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use url::Url;
use zeroize::Zeroize;

use crate::cache::{CachedAsset, RamCache};
use crate::merge::merge_posts_ordered;
use crate::parsers::{
    filter_posts_sfw, parse_fourchan_thread_json, parse_gelbooru_html, parse_site_page, FeedPost,
    ParseError,
};
use crate::query::UnifiedQuery;
use crate::safety::{
    validate_url_syntax, SafeResolver, SafetyError, MAX_FETCH_BYTES, MAX_REDIRECTS,
    MAX_VIDEO_DIRECT_ADD_BYTES,
};
use crate::sites::{find_site, Engine, SiteDef};

const USER_AGENT: &str = "PersonalBooru/0.1 (local desktop feed reader)";

/// Per-site API credentials (zeroized on drop).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SiteCredentials {
    pub user: String,
    pub key: String,
}

impl Drop for SiteCredentials {
    fn drop(&mut self) {
        self.user.zeroize();
        self.key.zeroize();
    }
}

/// Opaque reference to media bytes stored in the RAM-only LRU cache.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CachedMediaRef {
    pub key: String,
    pub mime: String,
    pub byte_len: usize,
}

/// Non-fatal per-site fetch error collected during a multi-site merged fetch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SiteFetchIssue {
    pub site_id: String,
    pub message: String,
}

/// Result of fetching and merging a page across one or more feed sources.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MergedPage {
    pub posts: Vec<FeedPost>,
    pub issues: Vec<SiteFetchIssue>,
}

#[derive(Debug, Error)]
pub enum FeedError {
    #[error("network access is disabled or vault is locked")]
    NetworkDisabled,
    #[error("unknown feed site: {0}")]
    UnknownSite(String),
    #[error("unsafe URL rejected: {0}")]
    UnsafeUrl(#[from] SafetyError),
    #[error("too many redirects (exceeded {MAX_REDIRECTS})")]
    TooManyRedirects,
    #[error("redirect response missing Location header")]
    MissingRedirectLocation,
    #[error("response exceeded maximum size of {limit} bytes")]
    ResponseTooLarge { limit: usize },
    #[error("HTTP error status {status}")]
    HttpStatus { status: u16 },
    #[error("HTTP transport error: {0}")]
    Transport(String),
    #[error("TLS initialization failed: {0}")]
    TlsInit(String),
    #[error("invalid response encoding")]
    InvalidUtf8,
    #[error("feed parse error: {0}")]
    Parse(#[from] ParseError),
    #[error("site is not a 4chan board")]
    NotFourChanBoard,
    #[error("site is disallowed in SFW mode")]
    DisallowedInSfw,
}

type InflightSlot = Arc<(Mutex<Option<Option<Arc<CachedAsset>>>>, Condvar)>;

struct PendingUrlTable {
    by_key: HashMap<String, (String, Option<String>)>,
    by_url: HashMap<String, String>,
    order: VecDeque<String>,
}

impl PendingUrlTable {
    fn new() -> Self {
        Self {
            by_key: HashMap::new(),
            by_url: HashMap::new(),
            order: VecDeque::new(),
        }
    }
}

struct InflightGuard<'a> {
    client: &'a FeedClient,
    key: String,
    slot: InflightSlot,
    finished: bool,
}

impl<'a> InflightGuard<'a> {
    fn complete(mut self, value: Option<Arc<CachedAsset>>) -> Option<Arc<CachedAsset>> {
        self.finished = true;
        {
            let mut guard = self.slot.0.lock();
            *guard = Some(value.clone());
            self.slot.1.notify_all();
        }
        self.client.inflight_fetches.lock().remove(&self.key);
        value
    }
}

impl<'a> Drop for InflightGuard<'a> {
    fn drop(&mut self) {
        if !self.finished {
            let mut guard = self.slot.0.lock();
            if guard.is_none() {
                *guard = Some(None);
                self.slot.1.notify_all();
            }
            self.client.inflight_fetches.lock().remove(&self.key);
        }
    }
}

/// Network-gated HTTP client for booru feeds, 4chan boards/threads, and RAM-cached media.
///
/// Strictly refuses all network activity whenever `network_enabled` is `false` (default or locked).
pub struct FeedClient {
    network_enabled: AtomicBool,
    agent: ureq::Agent,
    cache: RamCache,
    credentials: RwLock<HashMap<String, SiteCredentials>>,
    pending: RwLock<PendingUrlTable>,
    ehentai_cursors: RwLock<HashMap<(String, u32), u64>>,
    inflight_fetches: Mutex<HashMap<String, InflightSlot>>,
}

impl FeedClient {
    /// Creates a new `FeedClient` with network access initially set to `network_enabled`
    /// and a 512 MiB RAM-only LRU media cache.
    pub fn new(network_enabled: bool) -> Result<Self, FeedError> {
        let tls = ureq::native_tls::TlsConnector::new()
            .map_err(|e| FeedError::TlsInit(e.to_string()))?;
        let agent = ureq::AgentBuilder::new()
            .redirects(0) // Redirects are validated and followed manually per hop.
            .resolver(SafeResolver)
            .tls_connector(Arc::new(tls))
            .timeout_connect(Duration::from_secs(6))
            .timeout_read(Duration::from_secs(12))
            .timeout_write(Duration::from_secs(10))
            .user_agent(USER_AGENT)
            .build();

        Ok(Self {
            network_enabled: AtomicBool::new(network_enabled),
            agent,
            cache: RamCache::new(),
            credentials: RwLock::new(HashMap::new()),
            pending: RwLock::new(PendingUrlTable::new()),
            ehentai_cursors: RwLock::new(HashMap::new()),
            inflight_fetches: Mutex::new(HashMap::new()),
        })
    }

    /// Enables or disables all outbound network calls.
    pub fn set_network_enabled(&self, enabled: bool) {
        self.network_enabled.store(enabled, Ordering::SeqCst);
    }

    pub fn is_network_enabled(&self) -> bool {
        self.network_enabled.load(Ordering::SeqCst)
    }

    /// Immediately disables network access, clears & zeroizes the entire RAM media cache,
    /// and wipes cached API credentials from memory. Designed to complete in < 1 s on lock.
    pub fn lock(&self) {
        self.network_enabled.store(false, Ordering::SeqCst);
        self.clear_cache();
        self.clear_credentials();
    }

    pub fn cache(&self) -> &RamCache {
        &self.cache
    }

    pub fn clear_cache(&self) {
        self.cache.clear();
        {
            let mut tbl = self.pending.write();
            for (mut k, (mut u, mut rf)) in tbl.by_key.drain() {
                k.zeroize();
                u.zeroize();
                if let Some(ref mut r) = rf {
                    r.zeroize();
                }
            }
            for (mut u, mut k) in tbl.by_url.drain() {
                u.zeroize();
                k.zeroize();
            }
            for mut k in tbl.order.drain(..) {
                k.zeroize();
            }
        }
        {
            let mut c = self.ehentai_cursors.write();
            for ((mut q, _), _) in c.drain() {
                q.zeroize();
            }
        }
    }

    pub(crate) fn get_ehentai_cursor(&self, key: &str, page: u32) -> Option<u64> {
        self.ehentai_cursors
            .read()
            .get(&(key.to_string(), page))
            .copied()
    }

    pub(crate) fn set_ehentai_cursor(&self, key: &str, next_page: u32, last_gid: u64) {
        let mut map = self.ehentai_cursors.write();
        if map.len() > 256 {
            map.clear();
        }
        map.insert((key.to_string(), next_page), last_gid);
    }

    pub fn set_credentials(&self, site_id: &str, user: String, key: String) {
        let norm = site_id.trim().to_ascii_lowercase();
        if norm.is_empty() {
            return;
        }
        self.credentials
            .write()
            .insert(norm, SiteCredentials { user, key });
    }

    pub fn remove_credentials(&self, site_id: &str) {
        let norm = site_id.trim().to_ascii_lowercase();
        self.credentials.write().remove(&norm);
    }

    pub fn clear_credentials(&self) {
        self.credentials.write().clear();
    }

    pub fn has_credentials(&self, site_id: &str) -> bool {
        self.credentials
            .read()
            .contains_key(&site_id.trim().to_ascii_lowercase())
    }

    fn credentials_for(&self, site_id: &str) -> Option<SiteCredentials> {
        self.credentials
            .read()
            .get(&site_id.to_ascii_lowercase())
            .cloned()
    }

    fn ensure_network_enabled(&self) -> Result<(), FeedError> {
        if !self.network_enabled.load(Ordering::SeqCst) {
            return Err(FeedError::NetworkDisabled);
        }
        Ok(())
    }

    /// Fetches a single page from a supported booru site or 4chan board.
    pub fn fetch_site_page(
        &self,
        site_id: &str,
        query: &str,
        page: u32,
        limit: u32,
        sfw: bool,
    ) -> Result<Vec<FeedPost>, FeedError> {
        self.ensure_network_enabled()?;
        let site = find_site(site_id).ok_or_else(|| FeedError::UnknownSite(site_id.to_string()))?;

        if sfw && !site.allowed_in_sfw() {
            return Ok(Vec::new());
        }

        let uq = UnifiedQuery::parse(query);
        let creds = self.credentials_for(site.id);
        let has_creds = creds.is_some();
        let Some(compiled) = uq.compile_for_site(site, sfw, has_creds) else {
            return Ok(Vec::new());
        };

        if site.is_manga() {
            let mut posts =
                crate::manga::fetch_manga_site_page(self, site, &compiled, page, limit, sfw)?;
            posts.retain(|p| uq.matches_post(p, site, sfw));
            return Ok(posts);
        }

        // 4chan catalog.json returns all live threads in a single request; pages > 1 have no further data.
        if site.engine == Engine::FourChan && page > 1 {
            return Ok(Vec::new());
        }

        let effective_query = &compiled.query;
        let page_num = page.max(1);
        let page_limit = limit.clamp(1, 100);

        let (req_url, auth_header) = build_site_request_with_params(
            site,
            effective_query,
            &compiled.extra_params,
            page_num,
            page_limit,
            sfw,
            creds.as_ref(),
        )?;

        let mut posts = match self.fetch_text(&req_url, auth_header.as_deref(), None) {
            Ok(body) => parse_site_page(site, &body, effective_query, sfw)?,
            Err(err) if site.engine == Engine::Gelbooru02 => {
                // Automatic HTML listing fallback for Gelbooru 0.2 when DAPI fails
                // (e.g. missing API credentials or endpoint returning 401/403).
                match err {
                    FeedError::NetworkDisabled | FeedError::UnsafeUrl(_) => return Err(err),
                    _ => {
                        let html_url = build_gelbooru_html_url(
                            site,
                            effective_query,
                            page_num,
                            page_limit,
                            sfw,
                        )?;
                        let html = self.fetch_text(&html_url, None, None)?;
                        filter_posts_sfw(parse_gelbooru_html(site, &html, sfw)?, sfw)
                    }
                }
            }
            Err(err) => return Err(err),
        };
        posts.retain(|p| uq.matches_post(p, site, sfw));
        Ok(posts)
    }

    /// Fetches a page across multiple sites in parallel and merges them
    /// with MD5 deduplication, unified sort order, and multi-site badges.
    pub fn fetch_merged_feed(
        &self,
        site_ids: &[String],
        query: &str,
        page: u32,
        limit: u32,
        sfw: bool,
    ) -> Result<MergedPage, FeedError> {
        self.ensure_network_enabled()?;
        let uq = UnifiedQuery::parse(query);
        if site_ids.len() <= 1 {
            let mut pages = Vec::with_capacity(site_ids.len());
            let mut issues = Vec::new();
            for site_id in site_ids {
                match self.fetch_site_page(site_id, query, page, limit, sfw) {
                    Ok(posts) => pages.push(posts),
                    Err(FeedError::NetworkDisabled) => return Err(FeedError::NetworkDisabled),
                    Err(err) => issues.push(SiteFetchIssue {
                        site_id: site_id.clone(),
                        message: err.to_string(),
                    }),
                }
            }
            let posts = merge_posts_ordered(pages, sfw, uq.order);
            return Ok(MergedPage { posts, issues });
        }

        let results: Vec<(String, Result<Vec<FeedPost>, FeedError>)> = std::thread::scope(|s| {
            let handles: Vec<_> = site_ids
                .iter()
                .map(|sid| {
                    s.spawn(move || {
                        (
                            sid.clone(),
                            self.fetch_site_page(sid, query, page, limit, sfw),
                        )
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|h| {
                    h.join().unwrap_or_else(|_| {
                        (
                            String::new(),
                            Err(FeedError::Transport("worker thread panicked".into())),
                        )
                    })
                })
                .collect()
        });

        let mut pages = Vec::with_capacity(site_ids.len());
        let mut issues = Vec::new();
        for (site_id, res) in results {
            match res {
                Ok(posts) => pages.push(posts),
                Err(FeedError::NetworkDisabled) => return Err(FeedError::NetworkDisabled),
                Err(err) => issues.push(SiteFetchIssue {
                    site_id,
                    message: err.to_string(),
                }),
            }
        }

        let posts = merge_posts_ordered(pages, sfw, uq.order);
        Ok(MergedPage { posts, issues })
    }

    /// Fetches all media posts inside a 4chan thread for the thread strip viewer.
    pub fn fetch_fourchan_thread(
        &self,
        site_or_board: &str,
        thread_id: &str,
        sfw: bool,
    ) -> Result<Vec<FeedPost>, FeedError> {
        self.ensure_network_enabled()?;
        let site = find_site(site_or_board)
            .ok_or_else(|| FeedError::UnknownSite(site_or_board.to_string()))?;
        if site.engine != Engine::FourChan {
            return Err(FeedError::NotFourChanBoard);
        }
        if sfw && !site.is_sfw_only {
            return Err(FeedError::DisallowedInSfw);
        }
        let clean_tid: String = thread_id
            .trim()
            .chars()
            .take_while(|c| c.is_ascii_digit())
            .collect();
        if clean_tid.is_empty() {
            return Err(FeedError::Parse(ParseError::UnexpectedShape(
                "invalid 4chan thread id".into(),
            )));
        }
        let board = site.board.ok_or(FeedError::NotFourChanBoard)?;
        let url = format!("https://a.4cdn.org/{}/thread/{}.json", board, clean_tid);
        let body = self.fetch_text(&url, None, None)?;
        Ok(parse_fourchan_thread_json(site, &clean_tid, &body, sfw)?)
    }

    /// Fetches preview/sample/original bytes (capped at `MAX_FETCH_BYTES` = 32 MiB)
    /// into the RAM-only LRU cache and returns an opaque random key reference.
    pub fn fetch_cached_media(
        &self,
        url: &str,
        referer: Option<&str>,
    ) -> Result<CachedMediaRef, FeedError> {
        let (mime, bytes) = self.fetch_bytes(url, referer, MAX_FETCH_BYTES)?;
        let byte_len = bytes.len();
        let key = self.cache.put(mime.clone(), bytes);
        Ok(CachedMediaRef {
            key,
            mime,
            byte_len,
        })
    }

    /// Retrieves `(mime, bytes)` from the RAM-only media cache by opaque key.
    pub fn get_cached_media(&self, key: &str) -> Option<(String, Vec<u8>)> {
        self.cache.get(key)
    }

    /// Registers a remote media URL under a random opaque key for lazy on-demand
    /// fetching when the UI requests `http://media.localhost/feed/<key>`.
    /// Performs zero network I/O.
    pub fn register_lazy_media(&self, url: &str) -> Option<String> {
        self.register_lazy_media_with_referer(url, None)
    }

    /// Registers a remote media URL + optional Referer header under a random opaque key.
    pub fn register_lazy_media_with_referer(
        &self,
        url: &str,
        referer: Option<&str>,
    ) -> Option<String> {
        let trimmed = url.trim();
        if trimmed.is_empty() || validate_url_syntax(trimmed).is_err() {
            return None;
        }
        if let Some(existing) = self.pending.read().by_url.get(trimmed) {
            return Some(existing.clone());
        }
        let key = RamCache::new_opaque_key();
        let ref_opt = referer
            .map(|s| s.trim())
            .filter(|s| !s.is_empty() && validate_url_syntax(s).is_ok())
            .map(|s| s.to_string());
        // Bound the URL table with FIFO eviction while preserving site favicons.
        {
            let mut tbl = self.pending.write();
            if let Some(existing) = tbl.by_url.get(trimmed) {
                return Some(existing.clone());
            }
            const MAX_PENDING: usize = 8000;
            let mut attempts = tbl.order.len();
            while tbl.by_key.len() >= MAX_PENDING && attempts > 0 {
                attempts -= 1;
                let Some(old_k) = tbl.order.pop_front() else {
                    break;
                };
                let is_favicon = tbl
                    .by_key
                    .get(&old_k)
                    .map(|(u, _)| u.ends_with("/favicon.ico"))
                    .unwrap_or(false);
                if is_favicon {
                    tbl.order.push_back(old_k);
                    continue;
                }
                if let Some((mut old_u, mut old_rf)) = tbl.by_key.remove(&old_k) {
                    tbl.by_url.remove(&old_u);
                    old_u.zeroize();
                    if let Some(ref mut r) = old_rf {
                        r.zeroize();
                    }
                }
            }
            tbl.by_key.insert(key.clone(), (trimmed.to_string(), ref_opt));
            tbl.by_url.insert(trimmed.to_string(), key.clone());
            tbl.order.push_back(key.clone());
        }
        Some(key)
    }

    /// Zero-copy cache lookup or single-flight network fetch for an opaque media key.
    /// Concurrent requests for the same key (e.g. 50 tiles requesting the same site favicon)
    /// coalesce into a single HTTP request and share the resulting `Arc<CachedAsset>`.
    pub fn get_or_fetch_cached_media_arc(&self, key: &str) -> Option<Arc<CachedAsset>> {
        if let Some(hit) = self.cache.get_arc(key) {
            return Some(hit);
        }

        let (slot, is_leader) = {
            let mut map = self.inflight_fetches.lock();
            if let Some(hit) = self.cache.get_arc(key) {
                return Some(hit);
            }
            if let Some(existing) = map.get(key) {
                (Arc::clone(existing), false)
            } else {
                let s: InflightSlot = Arc::new((Mutex::new(None), Condvar::new()));
                map.insert(key.to_string(), Arc::clone(&s));
                (s, true)
            }
        };

        if !is_leader {
            let mut guard = slot.0.lock();
            while guard.is_none() {
                slot.1.wait(&mut guard);
            }
            return guard.clone().flatten();
        }

        let guard = InflightGuard {
            client: self,
            key: key.to_string(),
            slot,
            finished: false,
        };

        let result: Option<Arc<CachedAsset>> = (|| {
            let (raw_url, referer) = self.pending.read().by_key.get(key)?.clone();
            let url = if raw_url.starts_with("https://e-hentai.org/s/") {
                crate::manga::resolve_ehentai_page_image(self, &raw_url).ok()?
            } else {
                raw_url
            };
            let mut fetched = self
                .fetch_bytes(&url, referer.as_deref(), MAX_FETCH_BYTES)
                .ok()
                .or_else(|| {
                    if referer.is_some() {
                        self.fetch_bytes(&url, None, MAX_FETCH_BYTES).ok()
                    } else {
                        None
                    }
                });
            // ASMHentai serves some pages as .png/.webp even when the predicted URL ends in .jpg.
            if fetched.is_none()
                && url.starts_with("https://images.asmhentai.com/")
                && url.ends_with(".jpg")
            {
                let stem = &url[..url.len() - 4];
                for alt in ["png", "webp"] {
                    let cand = format!("{stem}.{alt}");
                    if let Ok(ok) = self.fetch_bytes(&cand, referer.as_deref(), MAX_FETCH_BYTES) {
                        fetched = Some(ok);
                        break;
                    }
                }
            }
            // Gelbooru HTML-fallback derived /images/ URLs may use a different actual extension
            // (e.g. .webm instead of .mp4, or .png/.jpeg/.webp instead of .jpg).
            if fetched.is_none() && url.contains(".gelbooru.com/images/") {
                if let Some((stem, cur_ext)) = url.rsplit_once('.') {
                    let cur_lc = cur_ext.to_ascii_lowercase();
                    let alts: &[&str] = match cur_lc.as_str() {
                        "mp4" => &["webm", "gif", "webp", "jpg", "png"],
                        "webm" => &["mp4", "gif", "webp", "jpg", "png"],
                        "gif" => &["mp4", "webm", "webp", "jpg", "png"],
                        "jpg" | "jpeg" => &["png", "jpeg", "webp", "gif", "mp4", "webm"],
                        _ => &["png", "jpg", "jpeg", "webp", "gif", "mp4", "webm"],
                    };
                    for alt in alts {
                        if *alt == cur_lc {
                            continue;
                        }
                        let cand = format!("{stem}.{alt}");
                        if let Ok(ok) = self
                            .fetch_bytes(&cand, referer.as_deref(), MAX_FETCH_BYTES)
                            .or_else(|_| self.fetch_bytes(&cand, None, MAX_FETCH_BYTES))
                        {
                            fetched = Some(ok);
                            break;
                        }
                    }
                }
            }
            let (mime, bytes) = fetched?;
            if self.cache.put_with_key(key.to_string(), mime.clone(), bytes) {
                if let Some(arc) = self.cache.get_arc(key) {
                    return Some(arc);
                }
            }
            None
        })();

        guard.complete(result)
    }

    /// Returns `(mime, bytes)` from the RAM cache if already fetched, otherwise
    /// fetches the registered URL on demand through the safe HTTP client and caches it.
    pub fn get_or_fetch_cached_media(&self, key: &str) -> Option<(String, Vec<u8>)> {
        let asset = self.get_or_fetch_cached_media_arc(key)?;
        Some((asset.mime.clone(), asset.bytes.clone()))
    }

    /// Fetches direct-add media bytes (capped at 32 MiB for images, or 300 MiB for videos).
    pub fn fetch_direct_add_media(
        &self,
        url: &str,
        referer: Option<&str>,
        is_video: bool,
    ) -> Result<(String, Vec<u8>), FeedError> {
        let limit = if is_video {
            MAX_VIDEO_DIRECT_ADD_BYTES as usize
        } else {
            MAX_FETCH_BYTES
        };
        let res = self.fetch_bytes(url, referer, limit);
        if res.is_ok() {
            return res;
        }
        if url.contains(".gelbooru.com/images/") {
            if let Some((stem, cur_ext)) = url.rsplit_once('.') {
                let cur_lc = cur_ext.to_ascii_lowercase();
                let alts: &[&str] = match cur_lc.as_str() {
                    "mp4" => &["webm", "gif", "webp", "jpg", "png"],
                    "webm" => &["mp4", "gif", "webp", "jpg", "png"],
                    "gif" => &["mp4", "webm", "webp", "jpg", "png"],
                    "jpg" | "jpeg" => &["png", "jpeg", "webp", "gif", "mp4", "webm"],
                    _ => &["png", "jpg", "jpeg", "webp", "gif", "mp4", "webm"],
                };
                for alt in alts {
                    if *alt == cur_lc {
                        continue;
                    }
                    let cand = format!("{stem}.{alt}");
                    if let Ok(ok) = self
                        .fetch_bytes(&cand, referer, limit)
                        .or_else(|_| self.fetch_bytes(&cand, None, limit))
                    {
                        return Ok(ok);
                    }
                }
            }
        }
        res
    }

    /// Fetches chapters & page URLs for a remote manga / doujinshi item.
    pub fn fetch_manga_detail(
        &self,
        site_id: &str,
        post_id: &str,
        chapter_id: Option<&str>,
    ) -> Result<crate::manga::RemoteMangaInfo, FeedError> {
        self.ensure_network_enabled()?;
        crate::manga::fetch_manga_detail(self, site_id, post_id, chapter_id)
    }

    /// Performs a safe HTTP POST with a JSON body returning UTF-8 text, capped at `MAX_FETCH_BYTES`.
    pub fn post_json_text(&self, url: &str, json_body: &str) -> Result<String, FeedError> {
        self.ensure_network_enabled()?;
        let _ = validate_url_syntax(url)?;
        let resp = match self
            .agent
            .post(url)
            .set("Content-Type", "application/json")
            .send_string(json_body)
        {
            Ok(r) => r,
            Err(ureq::Error::Status(status, _)) => return Err(FeedError::HttpStatus { status }),
            Err(ureq::Error::Transport(t)) => return Err(FeedError::Transport(t.to_string())),
        };
        let mut buf = Vec::new();
        let mut reader = resp.into_reader().take((MAX_FETCH_BYTES as u64).saturating_add(1));
        if let Err(e) = reader.read_to_end(&mut buf) {
            buf.zeroize();
            return Err(FeedError::Transport(e.to_string()));
        }
        if buf.len() > MAX_FETCH_BYTES {
            buf.zeroize();
            return Err(FeedError::ResponseTooLarge {
                limit: MAX_FETCH_BYTES,
            });
        }
        match String::from_utf8(buf) {
            Ok(s) => Ok(s),
            Err(err) => {
                let mut b = err.into_bytes();
                b.zeroize();
                Err(FeedError::InvalidUtf8)
            }
        }
    }

    /// Performs a safe HTTP GET returning UTF-8 text, capped at `MAX_FETCH_BYTES`.
    pub fn fetch_text(
        &self,
        url: &str,
        auth_header: Option<&str>,
        referer: Option<&str>,
    ) -> Result<String, FeedError> {
        let (_mime, mut bytes) = self.fetch_bytes_inner(url, auth_header, referer, MAX_FETCH_BYTES)?;
        match String::from_utf8(bytes) {
            Ok(s) => Ok(s),
            Err(err) => {
                bytes = err.into_bytes();
                bytes.zeroize();
                Err(FeedError::InvalidUtf8)
            }
        }
    }

    /// Performs a safe HTTP GET returning `(content_type, bytes)`, capped at `max_bytes`.
    pub fn fetch_bytes(
        &self,
        url: &str,
        referer: Option<&str>,
        max_bytes: usize,
    ) -> Result<(String, Vec<u8>), FeedError> {
        self.fetch_bytes_inner(url, None, referer, max_bytes)
    }

    fn fetch_bytes_inner(
        &self,
        initial_url: &str,
        auth_header: Option<&str>,
        referer: Option<&str>,
        max_bytes: usize,
    ) -> Result<(String, Vec<u8>), FeedError> {
        self.ensure_network_enabled()?;

        let initial_parsed = validate_url_syntax(initial_url)?;
        let initial_origin = (
            initial_parsed.scheme().to_string(),
            initial_parsed.host_str().unwrap_or_default().to_ascii_lowercase(),
            initial_parsed.port_or_known_default(),
        );

        let mut current_url = initial_parsed;

        for hop in 0..=MAX_REDIRECTS {
            self.ensure_network_enabled()?;
            let current_str = current_url.as_str();
            let _ = validate_url_syntax(current_str)?;

            let mut req = self.agent.get(current_str);

            let same_origin = (
                current_url.scheme().to_string(),
                current_url.host_str().unwrap_or_default().to_ascii_lowercase(),
                current_url.port_or_known_default(),
            ) == initial_origin;

            // Only send Authorization to the initial origin (never across redirects).
            if let Some(auth) = auth_header {
                if same_origin {
                    req = req.set("Authorization", auth);
                }
            }
            // Strip Referer on cross-origin redirects or HTTPS -> HTTP downgrades.
            if let Some(ref_url) = referer {
                if let Ok(ref_parsed) = validate_url_syntax(ref_url) {
                    let downgrade = ref_parsed.scheme() == "https" && current_url.scheme() == "http";
                    if (hop == 0 || same_origin) && !downgrade {
                        req = req.set("Referer", ref_url);
                    }
                }
            }

            let resp = match req.call() {
                Ok(r) => r,
                Err(ureq::Error::Status(status, r)) => {
                    if is_redirect_status(status) {
                        r
                    } else {
                        return Err(FeedError::HttpStatus { status });
                    }
                }
                Err(ureq::Error::Transport(t)) => {
                    return Err(FeedError::Transport(t.to_string()));
                }
            };

            let status = resp.status();
            if is_redirect_status(status) {
                if hop == MAX_REDIRECTS {
                    return Err(FeedError::TooManyRedirects);
                }
                let loc = resp
                    .header("Location")
                    .ok_or(FeedError::MissingRedirectLocation)?;
                let next_url = current_url
                    .join(loc.trim())
                    .map_err(|e| FeedError::UnsafeUrl(SafetyError::InvalidUrl(e.to_string())))?;
                // Re-validate redirect target immediately before next hop.
                current_url = validate_url_syntax(next_url.as_str())?;
                continue;
            }

            if !(200..300).contains(&status) {
                return Err(FeedError::HttpStatus { status });
            }

            if let Some(cl) = resp
                .header("Content-Length")
                .and_then(|v| v.trim().parse::<usize>().ok())
            {
                if cl > max_bytes {
                    return Err(FeedError::ResponseTooLarge { limit: max_bytes });
                }
            }

            let mime = resp
                .header("Content-Type")
                .map(|ct| ct.split(';').next().unwrap_or(ct).trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "application/octet-stream".to_string());

            let mut buf = Vec::new();
            let mut reader = resp.into_reader().take((max_bytes as u64).saturating_add(1));
            if let Err(e) = reader.read_to_end(&mut buf) {
                buf.zeroize();
                return Err(FeedError::Transport(e.to_string()));
            }
            if buf.len() > max_bytes {
                buf.zeroize();
                return Err(FeedError::ResponseTooLarge { limit: max_bytes });
            }

            return Ok((mime, buf));
        }

        Err(FeedError::TooManyRedirects)
    }
}

fn is_redirect_status(status: u16) -> bool {
    matches!(status, 301 | 302 | 303 | 307 | 308)
}

/// Builds the feed API URL and optional HTTP Authorization header for a site.
pub fn build_site_request(
    site: &SiteDef,
    effective_query: &str,
    page: u32,
    limit: u32,
    sfw: bool,
    creds: Option<&SiteCredentials>,
) -> Result<(String, Option<String>), FeedError> {
    build_site_request_with_params(site, effective_query, &[], page, limit, sfw, creds)
}

/// Builds the feed API URL (including engine-specific extra query params such as Philomena `sf`/`sd`)
/// and optional HTTP Authorization header for a site.
pub fn build_site_request_with_params(
    site: &SiteDef,
    effective_query: &str,
    extra_params: &[(String, String)],
    page: u32,
    limit: u32,
    sfw: bool,
    creds: Option<&SiteCredentials>,
) -> Result<(String, Option<String>), FeedError> {
    let api_base = site.effective_api_base_url(sfw).trim_end_matches('/');

    match site.engine {
        Engine::Danbooru => {
            let mut url = Url::parse(&format!("{}/posts.json", api_base))
                .map_err(|e| FeedError::UnsafeUrl(SafetyError::InvalidUrl(e.to_string())))?;
            {
                let mut pairs = url.query_pairs_mut();
                if !effective_query.is_empty() {
                    pairs.append_pair("tags", effective_query);
                }
                pairs.append_pair("page", &page.to_string());
                pairs.append_pair("limit", &limit.to_string());
            }
            let auth = creds.and_then(basic_auth_header);
            Ok((url.into(), auth))
        }
        Engine::Gelbooru02 => {
            let mut url = Url::parse(&format!("{}/index.php", api_base))
                .map_err(|e| FeedError::UnsafeUrl(SafetyError::InvalidUrl(e.to_string())))?;
            let pid = page.saturating_sub(1);
            {
                let mut pairs = url.query_pairs_mut();
                pairs.append_pair("page", "dapi");
                pairs.append_pair("s", "post");
                pairs.append_pair("q", "index");
                pairs.append_pair("json", "1");
                if !effective_query.is_empty() {
                    pairs.append_pair("tags", effective_query);
                }
                pairs.append_pair("pid", &pid.to_string());
                pairs.append_pair("limit", &limit.to_string());
                if let Some(c) = creds {
                    if !c.key.is_empty() {
                        pairs.append_pair("api_key", &c.key);
                    }
                    if !c.user.is_empty() {
                        pairs.append_pair("user_id", &c.user);
                    }
                }
            }
            Ok((url.into(), None))
        }
        Engine::Moebooru => {
            let mut url = Url::parse(&format!("{}/post.json", api_base))
                .map_err(|e| FeedError::UnsafeUrl(SafetyError::InvalidUrl(e.to_string())))?;
            {
                let mut pairs = url.query_pairs_mut();
                if !effective_query.is_empty() {
                    pairs.append_pair("tags", effective_query);
                }
                pairs.append_pair("page", &page.to_string());
                pairs.append_pair("limit", &limit.to_string());
            }
            Ok((url.into(), None))
        }
        Engine::E621 => {
            let mut url = Url::parse(&format!("{}/posts.json", api_base))
                .map_err(|e| FeedError::UnsafeUrl(SafetyError::InvalidUrl(e.to_string())))?;
            {
                let mut pairs = url.query_pairs_mut();
                if !effective_query.is_empty() {
                    pairs.append_pair("tags", effective_query);
                }
                pairs.append_pair("page", &page.to_string());
                pairs.append_pair("limit", &limit.to_string());
            }
            let auth = creds.and_then(basic_auth_header);
            Ok((url.into(), auth))
        }
        Engine::Philomena => {
            let mut url = Url::parse(&format!("{}/api/v1/json/search/images", api_base))
                .map_err(|e| FeedError::UnsafeUrl(SafetyError::InvalidUrl(e.to_string())))?;
            let q = if effective_query.is_empty() {
                "*"
            } else {
                effective_query
            };
            {
                let mut pairs = url.query_pairs_mut();
                pairs.append_pair("q", q);
                pairs.append_pair("page", &page.to_string());
                pairs.append_pair("per_page", &limit.to_string());
                for (k, v) in extra_params {
                    pairs.append_pair(k, v);
                }
                if let Some(c) = creds {
                    if !c.key.is_empty() {
                        pairs.append_pair("key", &c.key);
                    }
                }
            }
            Ok((url.into(), None))
        }
        Engine::FourChan => {
            let board = site.board.ok_or(FeedError::NotFourChanBoard)?;
            Ok((format!("https://a.4cdn.org/{}/catalog.json", board), None))
        }
        Engine::MangaDex | Engine::WeebCentral | Engine::EHentai | Engine::AsmHentai => {
            Ok((site.base_url.to_string(), None))
        }
    }
}

/// Builds the HTML listing fallback URL for Gelbooru 0.2 sites.
pub fn build_gelbooru_html_url(
    site: &SiteDef,
    effective_query: &str,
    page: u32,
    limit: u32,
    sfw: bool,
) -> Result<String, FeedError> {
    let base = site.effective_base_url(sfw).trim_end_matches('/');
    let mut url = Url::parse(&format!("{}/index.php", base))
        .map_err(|e| FeedError::UnsafeUrl(SafetyError::InvalidUrl(e.to_string())))?;
    let offset = page.saturating_sub(1).saturating_mul(limit);
    {
        let mut pairs = url.query_pairs_mut();
        pairs.append_pair("page", "post");
        pairs.append_pair("s", "list");
        if !effective_query.is_empty() {
            pairs.append_pair("tags", effective_query);
        }
        if offset > 0 {
            pairs.append_pair("pid", &offset.to_string());
        }
    }
    Ok(url.into())
}

fn basic_auth_header(creds: &SiteCredentials) -> Option<String> {
    if creds.user.is_empty() || creds.key.is_empty() {
        return None;
    }
    let mut raw = format!("{}:{}", creds.user, creds.key);
    let encoded = base64::engine::general_purpose::STANDARD.encode(raw.as_bytes());
    raw.zeroize();
    Some(format!("Basic {}", encoded))
}
