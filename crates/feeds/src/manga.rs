use std::sync::OnceLock;

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use url::Url;

use crate::client::{FeedClient, FeedError};
use crate::parsers::{parse_timestamp_str, FeedPost, ParseError, Rating, SiteTags};
use crate::query::CompiledQuery;
use crate::safety::SafetyError;
use crate::sites::{find_site, Engine, SiteDef};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteMangaChapter {
    pub id: String,
    pub label: String,
    pub pages: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteMangaInfo {
    pub site: String,
    pub post_id: String,
    pub title: String,
    pub page_count: u32,
    pub chapters: Vec<RemoteMangaChapter>,
    pub page_urls: Vec<String>,
    pub referer: String,
}

fn html_unescape(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#039;", "'")
        .replace("&#39;", "'")
        .replace("&#x27;", "'")
}

fn clean_tag(raw: &str) -> String {
    let cleaned: String = raw
        .replace("()", "")
        .trim()
        .to_ascii_lowercase()
        .replace([' ', '-'], "_")
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '(' | ')' | '/' | '.' | '\''))
        .take(80)
        .collect();
    cleaned
        .replace("_()", "")
        .replace("()", "")
        .trim_matches('_')
        .to_string()
}

fn validate_mangadex_id(id: &str) -> Result<&str, FeedError> {
    let s = id.trim();
    if s.is_empty()
        || s.len() > 64
        || !s.chars().all(|c| c.is_ascii_hexdigit() || c == '-')
    {
        return Err(FeedError::Parse(ParseError::UnexpectedShape(
            "invalid MangaDex identifier".into(),
        )));
    }
    Ok(s)
}

fn validate_weebcentral_id(id: &str) -> Result<&str, FeedError> {
    let s = id.trim();
    if s.is_empty()
        || s.len() > 48
        || !s.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
    {
        return Err(FeedError::Parse(ParseError::UnexpectedShape(
            "invalid WeebCentral identifier".into(),
        )));
    }
    Ok(s)
}

fn validate_ehentai_id(id: &str) -> Result<(&str, &str), FeedError> {
    let s = id.trim();
    let Some((gid, tok)) = s.split_once('/') else {
        return Err(FeedError::Parse(ParseError::UnexpectedShape(
            "invalid E-Hentai gallery id".into(),
        )));
    };
    if gid.is_empty()
        || gid.len() > 20
        || !gid.chars().all(|c| c.is_ascii_digit())
        || tok.is_empty()
        || tok.len() > 32
        || !tok.chars().all(|c| c.is_ascii_hexdigit())
    {
        return Err(FeedError::Parse(ParseError::UnexpectedShape(
            "invalid E-Hentai gallery id".into(),
        )));
    }
    Ok((gid, tok))
}

fn validate_asmhentai_gid(id: &str) -> Result<&str, FeedError> {
    let s = id.trim();
    if s.is_empty() || s.len() > 20 || !s.chars().all(|c| c.is_ascii_digit()) {
        return Err(FeedError::Parse(ParseError::UnexpectedShape(
            "invalid ASMHentai gallery id".into(),
        )));
    }
    Ok(s)
}

fn validate_url_segment(seg: &str) -> Result<&str, FeedError> {
    let s = seg.trim();
    if s.is_empty()
        || s.len() > 64
        || !s
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        return Err(FeedError::Parse(ParseError::UnexpectedShape(
            "invalid remote path segment".into(),
        )));
    }
    Ok(s)
}

fn push_tag(vec: &mut Vec<String>, raw: &str) {
    let t = clean_tag(raw);
    if !t.is_empty() && !vec.contains(&t) {
        vec.push(t);
    }
}

fn json_str<'a>(v: Option<&'a Value>) -> Option<&'a str> {
    v.and_then(|x| x.as_str()).map(|s| s.trim()).filter(|s| !s.is_empty())
}

fn pick_localized_title(obj: Option<&Value>) -> String {
    let Some(map) = obj.and_then(|v| v.as_object()) else {
        return String::new();
    };
    for key in ["en", "ja-ro", "ko-ro", "zh-ro", "ja"] {
        if let Some(s) = map.get(key).and_then(|v| v.as_str()) {
            let t = s.trim();
            if !t.is_empty() {
                return t.to_string();
            }
        }
    }
    for v in map.values() {
        if let Some(s) = v.as_str() {
            let t = s.trim();
            if !t.is_empty() {
                return t.to_string();
            }
        }
    }
    String::new()
}

pub fn fetch_manga_site_page(
    client: &FeedClient,
    site: &SiteDef,
    compiled: &CompiledQuery,
    page: u32,
    limit: u32,
    sfw: bool,
) -> Result<Vec<FeedPost>, FeedError> {
    if sfw && !site.allowed_in_sfw() {
        return Ok(Vec::new());
    }
    let page_num = page.max(1);
    let page_limit = limit.clamp(1, 40);
    let q = compiled.query.trim();

    match site.engine {
        Engine::MangaDex => {
            fetch_mangadex_page(client, site, q, &compiled.extra_params, page_num, page_limit, sfw)
        }
        Engine::WeebCentral => {
            fetch_weebcentral_page(client, site, q, &compiled.extra_params, page_num, page_limit)
        }
        Engine::EHentai => {
            fetch_ehentai_page(client, site, q, &compiled.extra_params, page_num, sfw)
        }
        Engine::AsmHentai => fetch_asmhentai_page(client, site, q, page_num),
        _ => Ok(Vec::new()),
    }
}

pub fn fetch_manga_detail(
    client: &FeedClient,
    site_id: &str,
    post_id: &str,
    chapter_id: Option<&str>,
) -> Result<RemoteMangaInfo, FeedError> {
    let site = find_site(site_id).ok_or_else(|| FeedError::UnknownSite(site_id.to_string()))?;
    match site.engine {
        Engine::MangaDex => fetch_mangadex_detail(client, post_id, chapter_id),
        Engine::WeebCentral => fetch_weebcentral_detail(client, post_id, chapter_id),
        Engine::EHentai => fetch_ehentai_detail(client, post_id),
        Engine::AsmHentai => fetch_asmhentai_detail(client, post_id),
        _ => Err(FeedError::Parse(ParseError::UnexpectedShape(
            "site is not a manga source".into(),
        ))),
    }
}

/// Resolves an E-Hentai `/s/<hash>/<gid>-<page>` viewer page URL into its direct image URL.
pub fn resolve_ehentai_page_image(client: &FeedClient, page_url: &str) -> Result<String, FeedError> {
    static RE_IMG: OnceLock<Regex> = OnceLock::new();
    let html = client.fetch_text(page_url, None, Some("https://e-hentai.org/"))?;
    let re = RE_IMG.get_or_init(|| Regex::new(r#"<img[^>]+id="img"[^>]+src="([^"]+)""#).unwrap());
    let cap = re.captures(&html).ok_or_else(|| {
        FeedError::Parse(ParseError::UnexpectedShape(
            "could not locate image on E-Hentai page".into(),
        ))
    })?;
    Ok(html_unescape(&cap[1]))
}

// ============================================================================
// 1. MangaDex (SFW & NSFW official JSON API)
// ============================================================================

fn fetch_mangadex_page(
    client: &FeedClient,
    site: &SiteDef,
    q: &str,
    extra_params: &[(String, String)],
    page: u32,
    limit: u32,
    sfw: bool,
) -> Result<Vec<FeedPost>, FeedError> {
    let offset = page.saturating_sub(1).saturating_mul(limit);
    let mut url = Url::parse("https://api.mangadex.org/manga")
        .map_err(|e| FeedError::UnsafeUrl(SafetyError::InvalidUrl(e.to_string())))?;
    {
        let mut pairs = url.query_pairs_mut();
        pairs.append_pair("limit", &limit.to_string());
        pairs.append_pair("offset", &offset.to_string());
        pairs.append_pair("includes[]", "cover_art");
        pairs.append_pair("includes[]", "author");
        pairs.append_pair("hasAvailableChapters", "true");
        let has_rating_param = extra_params.iter().any(|(k, _)| k == "contentRating[]");
        let has_order_param = extra_params.iter().any(|(k, _)| k.starts_with("order["));
        if !q.is_empty() {
            pairs.append_pair("title", q);
        }
        for (k, v) in extra_params {
            pairs.append_pair(k, v);
        }
        if !has_rating_param {
            pairs.append_pair("contentRating[]", "safe");
            if !sfw {
                pairs.append_pair("contentRating[]", "suggestive");
                pairs.append_pair("contentRating[]", "erotica");
                pairs.append_pair("contentRating[]", "pornographic");
            }
        }
        if !has_order_param {
            if !q.is_empty() {
                pairs.append_pair("order[relevance]", "desc");
            } else {
                pairs.append_pair("order[followedCount]", "desc");
            }
        }
    }

    let body = client.fetch_text(url.as_str(), None, None)?;
    let val: Value = serde_json::from_str(&body).map_err(ParseError::InvalidJson)?;
    let arr = val
        .get("data")
        .and_then(|v| v.as_array())
        .ok_or_else(|| ParseError::UnexpectedShape("expected MangaDex data array".into()))?;

    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let Some(id) = json_str(item.get("id")) else {
            continue;
        };
        let attrs = item.get("attributes");
        let title = pick_localized_title(attrs.and_then(|a| a.get("title")));
        if title.is_empty() {
            continue;
        }
        let cr = json_str(attrs.and_then(|a| a.get("contentRating"))).unwrap_or("safe");
        let rating = match cr {
            "safe" => Rating::General,
            "suggestive" => Rating::Sensitive,
            "erotica" => Rating::Questionable,
            "pornographic" => Rating::Explicit,
            _ => Rating::General,
        };
        if sfw && !rating.is_general() {
            continue;
        }

        let mut cover_file = String::new();
        let mut tags = SiteTags::default();
        if let Some(rels) = item.get("relationships").and_then(|r| r.as_array()) {
            for rel in rels {
                let rtype = json_str(rel.get("type")).unwrap_or_default();
                if rtype == "cover_art" && cover_file.is_empty() {
                    if let Some(fnm) = json_str(rel.get("attributes").and_then(|a| a.get("fileName"))) {
                        cover_file = fnm.to_string();
                    }
                } else if rtype == "author" {
                    if let Some(nm) = json_str(rel.get("attributes").and_then(|a| a.get("name"))) {
                        push_tag(&mut tags.artist, nm);
                    }
                }
            }
        }
        if let Some(tarr) = attrs.and_then(|a| a.get("tags")).and_then(|t| t.as_array()) {
            for t in tarr {
                if let Some(nm) = json_str(t.get("attributes").and_then(|a| a.get("name")).and_then(|n| n.get("en"))) {
                    push_tag(&mut tags.general, nm);
                }
            }
        }
        if cover_file.is_empty() {
            continue;
        }
        let preview_url = format!("https://uploads.mangadex.org/covers/{id}/{cover_file}.256.jpg");
        let sample_url = format!("https://uploads.mangadex.org/covers/{id}/{cover_file}.512.jpg");
        let file_url = format!("https://uploads.mangadex.org/covers/{id}/{cover_file}");
        let post_url = format!("https://mangadex.org/title/{id}");
        let created_at = json_str(attrs.and_then(|a| a.get("updatedAt")))
            .and_then(parse_timestamp_str)
            .unwrap_or(0);

        out.push(FeedPost {
            site: site.id.to_string(),
            post_id: id.to_string(),
            created_at,
            rating,
            md5: None,
            sha512: None,
            width: 512,
            height: 728,
            file_size: 0,
            file_ext: "jpg".to_string(),
            preview_url,
            sample_url,
            file_url,
            post_url: post_url.clone(),
            tags,
            thread_id: None,
            sources: vec![FeedPost::primary_badge(site, id, &post_url)],
            is_manga: true,
            title: Some(title),
            page_count: 0,
            score: None,
            fav_count: None,
        });
    }
    Ok(out)
}

fn fetch_mangadex_detail(
    client: &FeedClient,
    manga_id: &str,
    chapter_id: Option<&str>,
) -> Result<RemoteMangaInfo, FeedError> {
    let manga_id = validate_mangadex_id(manga_id)?;
    let chapter_id = match chapter_id {
        Some(c) => Some(validate_mangadex_id(c)?),
        None => None,
    };
    let mut chapters = Vec::new();
    let mut feed_url = format!(
        "https://api.mangadex.org/manga/{manga_id}/feed?limit=50&translatedLanguage[]=en&order[chapter]=desc&includeEmptyPages=0&contentRating[]=safe&contentRating[]=suggestive&contentRating[]=erotica&contentRating[]=pornographic"
    );
    let mut body = client.fetch_text(&feed_url, None, None)?;
    let mut val: Value = serde_json::from_str(&body).map_err(ParseError::InvalidJson)?;
    let mut data = val
        .get("data")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();

    // Fallback to any language if there are no English chapters
    if data.is_empty() {
        feed_url = format!(
            "https://api.mangadex.org/manga/{manga_id}/feed?limit=50&order[chapter]=desc&includeEmptyPages=0&contentRating[]=safe&contentRating[]=suggestive&contentRating[]=erotica&contentRating[]=pornographic"
        );
        body = client.fetch_text(&feed_url, None, None)?;
        val = serde_json::from_str(&body).map_err(ParseError::InvalidJson)?;
        data = val
            .get("data")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
    }

    for ch in &data {
        let Some(cid) = json_str(ch.get("id")) else {
            continue;
        };
        let attrs = ch.get("attributes");
        let pages = attrs
            .and_then(|a| a.get("pages"))
            .and_then(|p| p.as_u64())
            .unwrap_or(0) as u32;
        if pages == 0 {
            continue;
        }
        let ch_num = json_str(attrs.and_then(|a| a.get("chapter"))).unwrap_or("");
        let ch_title = json_str(attrs.and_then(|a| a.get("title"))).unwrap_or("");
        let lang = json_str(attrs.and_then(|a| a.get("translatedLanguage"))).unwrap_or("");
        let label = match (ch_num.is_empty(), ch_title.is_empty()) {
            (false, false) => format!("Ch. {ch_num} — {ch_title} ({pages}p)"),
            (false, true) => format!("Chapter {ch_num} ({pages}p)"),
            (true, false) => format!("{ch_title} ({pages}p)"),
            (true, true) => format!("Oneshot [{lang}] ({pages}p)"),
        };
        chapters.push(RemoteMangaChapter {
            id: cid.to_string(),
            label,
            pages,
        });
    }

    let chosen_cid = chapter_id
        .map(|s| s.to_string())
        .or_else(|| chapters.first().map(|c| c.id.clone()));

    let mut page_urls = Vec::new();
    if let Some(cid) = chosen_cid {
        let ah_url = format!("https://api.mangadex.org/at-home/server/{cid}");
        let ah_body = client.fetch_text(&ah_url, None, None)?;
        let ah: Value = serde_json::from_str(&ah_body).map_err(ParseError::InvalidJson)?;
        let base_url = json_str(ah.get("baseUrl")).unwrap_or_default().trim_end_matches('/');
        let hash = json_str(ah.get("chapter").and_then(|c| c.get("hash"))).unwrap_or_default();
        if !base_url.is_empty() && !hash.is_empty() {
            if let Some(arr) = ah
                .get("chapter")
                .and_then(|c| c.get("data"))
                .and_then(|d| d.as_array())
            {
                for f in arr {
                    if let Some(fnm) = f.as_str() {
                        page_urls.push(format!("{base_url}/data/{hash}/{fnm}"));
                    }
                }
            }
        }
    }

    Ok(RemoteMangaInfo {
        site: "mangadex".to_string(),
        post_id: manga_id.to_string(),
        title: String::new(),
        page_count: page_urls.len() as u32,
        chapters,
        page_urls,
        referer: format!("https://mangadex.org/title/{manga_id}"),
    })
}

// ============================================================================
// 2. WeebCentral (SFW Manga)
// ============================================================================

fn fetch_weebcentral_page(
    client: &FeedClient,
    site: &SiteDef,
    q: &str,
    extra_params: &[(String, String)],
    page: u32,
    limit: u32,
) -> Result<Vec<FeedPost>, FeedError> {
    static RE_CARD: OnceLock<Regex> = OnceLock::new();
    static RE_SERIES: OnceLock<Regex> = OnceLock::new();
    static RE_IMG: OnceLock<Regex> = OnceLock::new();

    let offset = page.saturating_sub(1).saturating_mul(limit);
    let mut url = Url::parse("https://weebcentral.com/search/data")
        .map_err(|e| FeedError::UnsafeUrl(SafetyError::InvalidUrl(e.to_string())))?;
    {
        let mut pairs = url.query_pairs_mut();
        pairs.append_pair("limit", &limit.to_string());
        pairs.append_pair("offset", &offset.to_string());
        let sort_val = extra_params
            .iter()
            .find(|(k, _)| k == "sort")
            .map(|(_, v)| v.as_str())
            .unwrap_or("Best Match");
        let order_val = extra_params
            .iter()
            .find(|(k, _)| k == "order")
            .map(|(_, v)| v.as_str())
            .unwrap_or("Descending");
        pairs.append_pair("sort", sort_val);
        pairs.append_pair("order", order_val);
        pairs.append_pair("display_mode", "Full Display");
        if !q.is_empty() {
            pairs.append_pair("text", q);
        }
    }

    let html = client.fetch_text(url.as_str(), None, Some("https://weebcentral.com/search"))?;
    let re_card = RE_CARD.get_or_init(|| Regex::new(r#"(?s)<article class="bg-base-300.*?<section class="w-full.*?</article>"#).unwrap());
    let re_series = RE_SERIES.get_or_init(|| Regex::new(r#"https://weebcentral\.com/series/([A-Z0-9]+)/([^"'\s<>]+)"#).unwrap());
    let re_img = RE_IMG.get_or_init(|| Regex::new(r#"<img[^>]+src="([^"]+)"[^>]+alt="([^"]*)""#).unwrap());

    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for m in re_card.find_iter(&html) {
        let block = m.as_str();
        let Some(sc) = re_series.captures(block) else {
            continue;
        };
        let sid = sc[1].to_string();
        if !seen.insert(sid.clone()) {
            continue;
        }
        let slug = sc[2].to_string();
        let post_url = format!("https://weebcentral.com/series/{sid}/{slug}");
        let (cover_url, raw_alt) = if let Some(ic) = re_img.captures(block) {
            (html_unescape(&ic[1]), html_unescape(&ic[2]))
        } else {
            (
                format!("https://temp.compsci88.com/cover/fallback/{sid}.jpg"),
                slug.replace('-', " "),
            )
        };
        let title = raw_alt
            .strip_suffix(" cover")
            .unwrap_or(&raw_alt)
            .trim()
            .to_string();
        let title = if title.is_empty() {
            slug.replace('-', " ")
        } else {
            title
        };

        out.push(FeedPost {
            site: site.id.to_string(),
            post_id: sid.clone(),
            created_at: 0,
            rating: Rating::General,
            md5: None,
            sha512: None,
            width: 400,
            height: 600,
            file_size: 0,
            file_ext: "jpg".to_string(),
            preview_url: cover_url.clone(),
            sample_url: cover_url.clone(),
            file_url: cover_url,
            post_url: post_url.clone(),
            tags: SiteTags::default(),
            thread_id: None,
            sources: vec![FeedPost::primary_badge(site, &sid, &post_url)],
            is_manga: true,
            title: Some(title),
            page_count: 0,
            score: None,
            fav_count: None,
        });
    }
    Ok(out)
}

fn fetch_weebcentral_detail(
    client: &FeedClient,
    series_id: &str,
    chapter_id: Option<&str>,
) -> Result<RemoteMangaInfo, FeedError> {
    static RE_CH: OnceLock<Regex> = OnceLock::new();
    static RE_IMG: OnceLock<Regex> = OnceLock::new();

    let series_id = validate_weebcentral_id(series_id)?;
    let chapter_id = match chapter_id {
        Some(c) => Some(validate_weebcentral_id(c)?),
        None => None,
    };

    let list_url = format!("https://weebcentral.com/series/{series_id}/full-chapter-list");
    let ch_html = client.fetch_text(&list_url, None, Some("https://weebcentral.com/"))?;
    let re_ch = RE_CH.get_or_init(|| {
        Regex::new(r#"(?s)href="https://weebcentral\.com/chapters/([A-Z0-9]+)".*?<span class="">([^<]+)</span>"#).unwrap()
    });
    let mut chapters = Vec::new();
    for cap in re_ch.captures_iter(&ch_html) {
        let cid = cap[1].to_string();
        let label = html_unescape(cap[2].trim());
        if !chapters.iter().any(|c: &RemoteMangaChapter| c.id == cid) {
            chapters.push(RemoteMangaChapter {
                id: cid,
                label,
                pages: 0,
            });
        }
        if chapters.len() >= 80 {
            break;
        }
    }

    let chosen_cid = chapter_id
        .map(|s| s.to_string())
        .or_else(|| chapters.first().map(|c| c.id.clone()));

    let mut page_urls = Vec::new();
    if let Some(cid) = chosen_cid {
        let img_url = format!(
            "https://weebcentral.com/chapters/{cid}/images?is_prev=False&current_page=1&reading_style=long_strip"
        );
        let im_html = client.fetch_text(&img_url, None, Some("https://weebcentral.com/"))?;
        let re_img = RE_IMG.get_or_init(|| Regex::new(r#"<img[^>]+src="([^"]+)""#).unwrap());
        for cap in re_img.captures_iter(&im_html) {
            let u = html_unescape(&cap[1]);
            if u.starts_with("http://") || u.starts_with("https://") {
                page_urls.push(u);
            }
        }
    }

    Ok(RemoteMangaInfo {
        site: "weebcentral".to_string(),
        post_id: series_id.to_string(),
        title: String::new(),
        page_count: page_urls.len() as u32,
        chapters,
        page_urls,
        referer: format!("https://weebcentral.com/series/{series_id}"),
    })
}

// ============================================================================
// 3. E-Hentai (SFW Non-H & NSFW Doujinshi/Manga via official gdata API)
// ============================================================================

fn fetch_ehentai_page(
    client: &FeedClient,
    site: &SiteDef,
    q: &str,
    extra_params: &[(String, String)],
    page: u32,
    sfw: bool,
) -> Result<Vec<FeedPost>, FeedError> {
    static RE_GLINK: OnceLock<Regex> = OnceLock::new();
    let extra_sig: String = extra_params
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("&");
    let cursor_key = format!("{}|{}|{}", if sfw { "sfw" } else { "all" }, q, extra_sig);
    let mut url = Url::parse("https://e-hentai.org/")
        .map_err(|e| FeedError::UnsafeUrl(SafetyError::InvalidUrl(e.to_string())))?;
    {
        let mut pairs = url.query_pairs_mut();
        if page > 1 {
            if let Some(next_gid) = client.get_ehentai_cursor(&cursor_key, page) {
                pairs.append_pair("next", &next_gid.to_string());
            } else {
                // No cursor for this page (e.g. end of results or unvisited page); return empty to avoid repeating page 1.
                return Ok(Vec::new());
            }
        }
        // f_cats bitmask: 767 keeps ONLY Non-H (256); 0 enables all categories
        if sfw {
            pairs.append_pair("f_cats", "767");
        } else {
            pairs.append_pair("f_cats", "0");
        }
        if !q.is_empty() {
            pairs.append_pair("f_search", q);
        }
        for (k, v) in extra_params {
            pairs.append_pair(k, v);
        }
    }

    let html = client.fetch_text(url.as_str(), None, None)?;
    let re = RE_GLINK.get_or_init(|| Regex::new(r#"https://e-hentai\.org/g/(\d+)/([0-9a-f]+)/"#).unwrap());
    let mut gidlist: Vec<(u64, String)> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for cap in re.captures_iter(&html) {
        let Ok(gid) = cap[1].parse::<u64>() else {
            continue;
        };
        let tok = cap[2].to_string();
        if seen.insert(gid) {
            gidlist.push((gid, tok));
            if gidlist.len() >= 25 {
                break;
            }
        }
    }
    if gidlist.is_empty() {
        return Ok(Vec::new());
    }
    if let Some((last_gid, _)) = gidlist.last() {
        client.set_ehentai_cursor(&cursor_key, page.saturating_add(1), *last_gid);
    }

    let payload = serde_json::json!({
        "method": "gdata",
        "gidlist": gidlist.iter().map(|(g, t)| serde_json::json!([g, t])).collect::<Vec<_>>(),
        "namespace": 1,
    });
    let api_body = client.post_json_text("https://api.e-hentai.org/api.php", &payload.to_string())?;
    let val: Value = serde_json::from_str(&api_body).map_err(ParseError::InvalidJson)?;
    let arr = val
        .get("gmetadata")
        .and_then(|v| v.as_array())
        .ok_or_else(|| ParseError::UnexpectedShape("expected E-Hentai gmetadata array".into()))?;

    let mut out = Vec::with_capacity(arr.len());
    for gm in arr {
        let Some(gid) = gm.get("gid").and_then(|v| v.as_u64()) else {
            continue;
        };
        let Some(tok) = json_str(gm.get("token")) else {
            continue;
        };
        let title = html_unescape(json_str(gm.get("title")).unwrap_or("Untitled"));
        let cat = json_str(gm.get("category")).unwrap_or("");
        let rating = if cat.eq_ignore_ascii_case("Non-H") {
            Rating::General
        } else {
            Rating::Explicit
        };
        if sfw && !rating.is_general() {
            continue;
        }
        let thumb = json_str(gm.get("thumb")).unwrap_or_default().to_string();
        if thumb.is_empty() {
            continue;
        }
        let filecount = json_str(gm.get("filecount"))
            .and_then(|s| s.parse::<u32>().ok())
            .unwrap_or(0);
        let posted = json_str(gm.get("posted"))
            .and_then(|s| s.parse::<i64>().ok())
            .unwrap_or(0);

        let mut tags = SiteTags::default();
        if let Some(tarr) = gm.get("tags").and_then(|v| v.as_array()) {
            for tv in tarr {
                let Some(ts) = tv.as_str() else { continue };
                if let Some((ns, name)) = ts.split_once(':') {
                    match ns {
                        "artist" | "group" => push_tag(&mut tags.artist, name),
                        "character" => push_tag(&mut tags.character, name),
                        "parody" => push_tag(&mut tags.copyright, name),
                        _ => push_tag(&mut tags.general, name),
                    }
                } else {
                    push_tag(&mut tags.general, ts);
                }
            }
        }

        let post_id = format!("{gid}/{tok}");
        let post_url = format!("https://e-hentai.org/g/{gid}/{tok}/");
        out.push(FeedPost {
            site: site.id.to_string(),
            post_id: post_id.clone(),
            created_at: posted,
            rating,
            md5: None,
            sha512: None,
            width: 250,
            height: 354,
            file_size: 0,
            file_ext: "jpg".to_string(),
            preview_url: thumb.clone(),
            sample_url: thumb.clone(),
            file_url: thumb,
            post_url: post_url.clone(),
            tags,
            thread_id: None,
            sources: vec![FeedPost::primary_badge(site, &post_id, &post_url)],
            is_manga: true,
            title: Some(title),
            page_count: filecount,
            score: None,
            fav_count: None,
        });
    }
    Ok(out)
}

fn fetch_ehentai_detail(client: &FeedClient, post_id: &str) -> Result<RemoteMangaInfo, FeedError> {
    static RE_SLINK: OnceLock<Regex> = OnceLock::new();
    static RE_TITLE: OnceLock<Regex> = OnceLock::new();
    let (gid, tok) = validate_ehentai_id(post_id)?;
    let canonical_id = format!("{gid}/{tok}");
    let re_s = RE_SLINK.get_or_init(|| Regex::new(r#"https://e-hentai\.org/s/[0-9a-f]+/\d+-\d+"#).unwrap());
    let re_t = RE_TITLE.get_or_init(|| Regex::new(r#"<h1 id="gn">([^<]+)</h1>"#).unwrap());

    let mut slinks: Vec<String> = Vec::new();
    let mut title = String::new();
    // Fetch up to 4 gallery index pages (up to ~160 image viewer URLs)
    for pg in 0..4u32 {
        let url = if pg == 0 {
            format!("https://e-hentai.org/g/{canonical_id}/")
        } else {
            format!("https://e-hentai.org/g/{canonical_id}/?p={pg}")
        };
        let Ok(html) = client.fetch_text(&url, None, Some("https://e-hentai.org/")) else {
            break;
        };
        if pg == 0 {
            if let Some(cap) = re_t.captures(&html) {
                title = html_unescape(cap[1].trim());
            }
        }
        let before = slinks.len();
        for m in re_s.find_iter(&html) {
            let s = m.as_str().to_string();
            if !slinks.contains(&s) {
                slinks.push(s);
            }
        }
        if slinks.len() == before || slinks.len() >= 150 {
            break;
        }
    }

    Ok(RemoteMangaInfo {
        site: "ehentai".to_string(),
        post_id: canonical_id.clone(),
        title,
        page_count: slinks.len() as u32,
        chapters: Vec::new(),
        // Note: For E-Hentai these are `/s/<hash>/<gid>-<p>` viewer URLs resolved lazily to direct images!
        page_urls: slinks,
        referer: format!("https://e-hentai.org/g/{canonical_id}/"),
    })
}

// ============================================================================
// 4. ASMHentai (NSFW Manga / Doujinshi)
// ============================================================================

fn fetch_asmhentai_page(
    client: &FeedClient,
    site: &SiteDef,
    q: &str,
    page: u32,
) -> Result<Vec<FeedPost>, FeedError> {
    static RE_CARD: OnceLock<Regex> = OnceLock::new();
    let url = if q.is_empty() {
        format!("https://asmhentai.com/?page={page}")
    } else {
        let mut u = Url::parse("https://asmhentai.com/search/")
            .map_err(|e| FeedError::UnsafeUrl(SafetyError::InvalidUrl(e.to_string())))?;
        u.query_pairs_mut()
            .append_pair("q", q)
            .append_pair("page", &page.to_string());
        u.into()
    };

    let html = client.fetch_text(&url, None, Some("https://asmhentai.com/"))?;
    let re = RE_CARD.get_or_init(|| {
        Regex::new(r#"(?s)<a href="/g/(\d+)/"[^>]*>\s*<img[^>]+data-src="([^"]+)"[^>]*>.*?<h2 class="caption">([^<]+)</h2>"#).unwrap()
    });
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for cap in re.captures_iter(&html) {
        let gid = cap[1].to_string();
        if !seen.insert(gid.clone()) {
            continue;
        }
        let mut thumb = html_unescape(cap[2].trim());
        if thumb.starts_with("//") {
            thumb = format!("https:{thumb}");
        }
        let title = html_unescape(cap[3].trim());
        let post_url = format!("https://asmhentai.com/g/{gid}/");
        out.push(FeedPost {
            site: site.id.to_string(),
            post_id: gid.clone(),
            created_at: 0,
            rating: Rating::Explicit,
            md5: None,
            sha512: None,
            width: 350,
            height: 500,
            file_size: 0,
            file_ext: "jpg".to_string(),
            preview_url: thumb.clone(),
            sample_url: thumb.clone(),
            file_url: thumb,
            post_url: post_url.clone(),
            tags: SiteTags::default(),
            thread_id: None,
            sources: vec![FeedPost::primary_badge(site, &gid, &post_url)],
            is_manga: true,
            title: Some(title),
            page_count: 0,
            score: None,
            fav_count: None,
        });
    }
    Ok(out)
}

fn fetch_asmhentai_detail(client: &FeedClient, gid: &str) -> Result<RemoteMangaInfo, FeedError> {
    static RE_DIR: OnceLock<Regex> = OnceLock::new();
    static RE_ID: OnceLock<Regex> = OnceLock::new();
    static RE_PAGES: OnceLock<Regex> = OnceLock::new();
    static RE_TITLE: OnceLock<Regex> = OnceLock::new();

    let gid = validate_asmhentai_gid(gid)?;
    let url = format!("https://asmhentai.com/g/{gid}/");
    let html = client.fetch_text(&url, None, Some("https://asmhentai.com/"))?;
    let raw_dir = RE_DIR
        .get_or_init(|| Regex::new(r#"id="load_dir"[^>]*value="([^"]+)""#).unwrap())
        .captures(&html)
        .map(|c| c[1].to_string())
        .ok_or_else(|| ParseError::UnexpectedShape("ASMHentai missing load_dir".into()))?;
    let raw_lid = RE_ID
        .get_or_init(|| Regex::new(r#"id="load_id"[^>]*value="([^"]+)""#).unwrap())
        .captures(&html)
        .map(|c| c[1].to_string())
        .ok_or_else(|| ParseError::UnexpectedShape("ASMHentai missing load_id".into()))?;
    let dir = validate_url_segment(&raw_dir)?;
    let lid = validate_url_segment(&raw_lid)?;
    let total_pages = RE_PAGES
        .get_or_init(|| Regex::new(r#"id="t_pages"[^>]*value="(\d+)""#).unwrap())
        .captures(&html)
        .and_then(|c| c[1].parse::<u32>().ok())
        .unwrap_or(0)
        .min(300);
    let title = RE_TITLE
        .get_or_init(|| Regex::new(r#"<h1[^>]*>([^<]+)</h1>"#).unwrap())
        .captures(&html)
        .map(|c| html_unescape(c[1].trim()))
        .unwrap_or_default();

    let page_urls: Vec<String> = (1..=total_pages)
        .map(|n| format!("https://images.asmhentai.com/{dir}/{lid}/{n}.jpg"))
        .collect();

    Ok(RemoteMangaInfo {
        site: "asmhentai".to_string(),
        post_id: gid.to_string(),
        title,
        page_count: page_urls.len() as u32,
        chapters: Vec::new(),
        page_urls,
        referer: url,
    })
}
