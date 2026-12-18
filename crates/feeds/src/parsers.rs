use std::sync::OnceLock;

use base64::Engine as _;
use chrono::{DateTime, NaiveDateTime};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;

use crate::sites::{Engine, SiteDef};

/// Normalized post rating across all engines.
/// Ordered from safest (`General`) to most explicit (`Explicit`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Rating {
    #[serde(rename = "g")]
    General,
    #[serde(rename = "s")]
    Sensitive,
    #[serde(rename = "q")]
    Questionable,
    #[serde(rename = "e")]
    Explicit,
}

impl Rating {
    pub fn as_str(&self) -> &'static str {
        match self {
            Rating::General => "g",
            Rating::Sensitive => "s",
            Rating::Questionable => "q",
            Rating::Explicit => "e",
        }
    }

    pub fn is_general(&self) -> bool {
        *self == Rating::General
    }
}

/// Categorized booru tags (meta tags intentionally excluded).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SiteTags {
    pub general: Vec<String>,
    pub character: Vec<String>,
    pub copyright: Vec<String>,
    pub artist: Vec<String>,
}

impl SiteTags {
    /// Merges any tags from `other` into `self` without duplicates.
    pub fn merge_from(&mut self, other: &SiteTags) {
        merge_tag_vec(&mut self.general, &other.general);
        merge_tag_vec(&mut self.character, &other.character);
        merge_tag_vec(&mut self.copyright, &other.copyright);
        merge_tag_vec(&mut self.artist, &other.artist);
    }
}

fn merge_tag_vec(target: &mut Vec<String>, extra: &[String]) {
    for tag in extra {
        if !tag.is_empty() && !target.iter().any(|t| t == tag) {
            target.push(tag.clone());
        }
    }
}

/// Badge identifying one source site where a (possibly merged) post appeared.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SiteBadge {
    pub site_id: String,
    pub icon_letter: char,
    pub post_id: String,
    pub post_url: String,
}

/// Normalized feed post shared across all booru engines and 4chan boards.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeedPost {
    pub site: String,
    pub post_id: String,
    pub created_at: i64,
    pub rating: Rating,
    pub md5: Option<String>,
    pub sha512: Option<String>,
    pub width: u32,
    pub height: u32,
    pub file_size: u64,
    pub file_ext: String,
    pub preview_url: String,
    pub sample_url: String,
    pub file_url: String,
    pub post_url: String,
    pub tags: SiteTags,
    pub thread_id: Option<String>,
    pub sources: Vec<SiteBadge>,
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

impl FeedPost {
    pub fn primary_badge(site: &SiteDef, post_id: &str, post_url: &str) -> SiteBadge {
        SiteBadge {
            site_id: site.id.to_string(),
            icon_letter: site.icon_letter,
            post_id: post_id.to_string(),
            post_url: post_url.to_string(),
        }
    }
}

#[derive(Debug, Error)]
pub enum ParseError {
    #[error("invalid JSON payload: {0}")]
    InvalidJson(#[from] serde_json::Error),
    #[error("unexpected response structure: {0}")]
    UnexpectedShape(String),
}

/// Rewrites a user search query for the target engine when `sfw == true`.
/// Returns `None` if the site itself is disallowed in SFW mode (e.g. NSFW 4chan boards).
pub fn rewrite_query_for_sfw(site: &SiteDef, raw_query: &str, sfw: bool) -> Option<String> {
    let trimmed = raw_query.trim();
    if !sfw {
        return Some(trimmed.to_string());
    }
    if !site.allowed_in_sfw() {
        return None;
    }

    match site.engine {
        Engine::Danbooru => {
            let mut tokens = strip_booru_rating_tokens(trimmed);
            tokens.push("rating:general".to_string());
            Some(tokens.join(" "))
        }
        Engine::Gelbooru02 => {
            let mut tokens = strip_booru_rating_tokens(trimmed);
            if !site.is_sfw_only {
                let sfw_tag = if site.id == "gelbooru" {
                    "rating:general"
                } else {
                    "rating:safe"
                };
                tokens.push(sfw_tag.to_string());
            }
            Some(tokens.join(" "))
        }
        Engine::Moebooru | Engine::E621 => {
            let mut tokens = strip_booru_rating_tokens(trimmed);
            tokens.push("rating:safe".to_string());
            Some(tokens.join(" "))
        }
        Engine::Philomena => {
            let mut parts: Vec<String> = trimmed
                .split(',')
                .map(|p| p.trim())
                .filter(|p| {
                    if p.is_empty() {
                        return false;
                    }
                    let lower = p.to_ascii_lowercase();
                    !matches!(
                        lower.as_str(),
                        "safe"
                            | "-safe"
                            | "!safe"
                            | "suggestive"
                            | "questionable"
                            | "explicit"
                            | "grimdark"
                            | "semi-grimdark"
                            | "nsfw"
                    )
                })
                .map(|p| p.to_string())
                .collect();
            parts.push("safe".to_string());
            Some(parts.join(", "))
        }
        Engine::FourChan
        | Engine::MangaDex
        | Engine::WeebCentral
        | Engine::EHentai
        | Engine::AsmHentai => Some(trimmed.to_string()),
    }
}

fn strip_booru_rating_tokens(query: &str) -> Vec<String> {
    query
        .split_whitespace()
        .filter(|tok| {
            let lower = tok.to_ascii_lowercase();
            let bare = lower.trim_start_matches(['-', '~']);
            !bare.starts_with("rating:")
        })
        .map(|s| s.to_string())
        .collect()
}

/// Drops any post rated above `Rating::General` when `sfw == true`.
pub fn filter_posts_sfw(posts: Vec<FeedPost>, sfw: bool) -> Vec<FeedPost> {
    if !sfw {
        return posts;
    }
    posts.into_iter().filter(|p| p.rating.is_general()).collect()
}

/// Dispatches parsing for a site's main feed page response body.
pub fn parse_site_page(
    site: &SiteDef,
    body: &str,
    query: &str,
    sfw: bool,
) -> Result<Vec<FeedPost>, ParseError> {
    if sfw && !site.allowed_in_sfw() {
        return Ok(Vec::new());
    }
    let posts = match site.engine {
        Engine::Danbooru => parse_danbooru_json(site, body, sfw)?,
        Engine::Gelbooru02 => parse_gelbooru_json_or_html(site, body, sfw)?,
        Engine::Moebooru => parse_moebooru_json(site, body, sfw)?,
        Engine::E621 => parse_e621_json(site, body, sfw)?,
        Engine::Philomena => parse_philomena_json(site, body, sfw)?,
        Engine::FourChan => parse_fourchan_catalog_json(site, body, query, sfw)?,
        Engine::MangaDex | Engine::WeebCentral | Engine::EHentai | Engine::AsmHentai => Vec::new(),
    };
    Ok(filter_posts_sfw(posts, sfw))
}

// ============================================================================
// Danbooru JSON parser
// ============================================================================

pub fn parse_danbooru_json(
    site: &SiteDef,
    body: &str,
    sfw: bool,
) -> Result<Vec<FeedPost>, ParseError> {
    let val: Value = serde_json::from_str(body)?;
    let arr = val
        .as_array()
        .ok_or_else(|| ParseError::UnexpectedShape("expected Danbooru post array".into()))?;
    let base = site.effective_base_url(sfw).trim_end_matches('/');

    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let Some(id) = json_id_string(item.get("id")) else {
            continue;
        };

        let mut preview_url = json_str(item.get("preview_file_url")).unwrap_or_default();
        let mut sample_url = json_str(item.get("large_file_url")).unwrap_or_default();
        let mut file_url = json_str(item.get("file_url")).unwrap_or_default();

        // Danbooru v2 sometimes stores URLs under `media_asset.variants`.
        if (preview_url.is_empty() || sample_url.is_empty() || file_url.is_empty())
            && item.get("media_asset").is_some()
        {
            if let Some(variants) = item
                .get("media_asset")
                .and_then(|m| m.get("variants"))
                .and_then(|v| v.as_array())
            {
                for v in variants {
                    let vtype = json_str(v.get("type")).unwrap_or_default();
                    let vurl = json_str(v.get("url")).unwrap_or_default();
                    if vurl.is_empty() {
                        continue;
                    }
                    match vtype.as_str() {
                        "360x360" | "180x180" if preview_url.is_empty() => preview_url = vurl,
                        "720x720" | "sample" if sample_url.is_empty() => sample_url = vurl,
                        "original" if file_url.is_empty() => file_url = vurl,
                        _ => {}
                    }
                }
            }
        }

        preview_url = normalize_url(base, &preview_url);
        sample_url = normalize_url(base, &sample_url);
        file_url = normalize_url(base, &file_url);

        if file_url.is_empty() && preview_url.is_empty() {
            // Censored/deleted post without media URLs.
            continue;
        }
        if sample_url.is_empty() {
            sample_url = if !file_url.is_empty() {
                file_url.clone()
            } else {
                preview_url.clone()
            };
        }
        if preview_url.is_empty() {
            preview_url = sample_url.clone();
        }
        if file_url.is_empty() {
            file_url = sample_url.clone();
        }

        let rating = map_danbooru_rating(json_str(item.get("rating")).as_deref());
        let created_at = parse_timestamp_value(item.get("created_at")).unwrap_or(0);
        let md5 = json_str(item.get("md5"))
            .map(|s| s.to_ascii_lowercase())
            .filter(|s| !s.is_empty());
        let mut file_ext = json_str(item.get("file_ext"))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| infer_ext(&file_url));

        // For video & ugoira ("zip") posts on Danbooru v2, prefer a lightweight playable mp4/webm variant.
        let ext_lc = file_ext.to_ascii_lowercase();
        if matches!(ext_lc.as_str(), "mp4" | "webm" | "mkv" | "zip") {
            let mut found_vid: Option<(String, String)> = None;
            if let Some(variants) = item
                .get("media_asset")
                .and_then(|m| m.get("variants"))
                .and_then(|v| v.as_array())
            {
                for pref in ["sample", "720x720", "original"] {
                    if let Some((vu, ve)) = variants.iter().find_map(|v| {
                        let vt = json_str(v.get("type")).unwrap_or_default();
                        let vu = json_str(v.get("url")).unwrap_or_default();
                        let ve = json_str(v.get("file_ext"))
                            .unwrap_or_default()
                            .to_ascii_lowercase();
                        if vt == pref && matches!(ve.as_str(), "mp4" | "webm") && !vu.is_empty() {
                            Some((vu, ve))
                        } else {
                            None
                        }
                    }) {
                        found_vid = Some((normalize_url(base, &vu), ve));
                        break;
                    }
                }
            }
            if let Some((vid_url, vid_ext)) = found_vid {
                sample_url = vid_url.clone();
                if ext_lc == "zip" {
                    file_url = vid_url;
                    file_ext = vid_ext;
                }
            } else if ext_lc == "zip" {
                let s_lc = sample_url.to_ascii_lowercase();
                if s_lc.ends_with(".webm") {
                    file_url = sample_url.clone();
                    file_ext = "webm".to_string();
                } else if s_lc.ends_with(".mp4") {
                    file_url = sample_url.clone();
                    file_ext = "mp4".to_string();
                }
            } else if !sample_url.ends_with(".mp4")
                && !sample_url.ends_with(".webm")
                && !file_url.is_empty()
            {
                sample_url = file_url.clone();
            }
        }

        // Intentionally ignore `tag_string_meta`.
        let tags = SiteTags {
            general: split_tags(json_str(item.get("tag_string_general")).as_deref()),
            character: split_tags(json_str(item.get("tag_string_character")).as_deref()),
            copyright: split_tags(json_str(item.get("tag_string_copyright")).as_deref()),
            artist: split_tags(json_str(item.get("tag_string_artist")).as_deref()),
        };

        let post_url = format!("{}/posts/{}", base, id);
        let badge = FeedPost::primary_badge(site, &id, &post_url);

        out.push(FeedPost {
            site: site.id.to_string(),
            post_id: id,
            created_at,
            rating,
            md5,
            sha512: None,
            width: json_u32(item.get("image_width")).unwrap_or(0),
            height: json_u32(item.get("image_height")).unwrap_or(0),
            file_size: json_u64(item.get("file_size")).unwrap_or(0),
            file_ext,
            preview_url,
            sample_url,
            file_url,
            post_url,
            tags,
            thread_id: None,
            sources: vec![badge],
            is_manga: false,
            title: None,
            page_count: 0,
            score: json_i64(item.get("score")),
            fav_count: json_i64(item.get("fav_count")),
        });
    }

    Ok(filter_posts_sfw(out, sfw))
}

fn map_danbooru_rating(raw: Option<&str>) -> Rating {
    match raw.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some("g" | "general") => Rating::General,
        Some("s" | "sensitive") => Rating::Sensitive,
        Some("q" | "questionable") => Rating::Questionable,
        Some("e" | "explicit") => Rating::Explicit,
        _ => Rating::Explicit,
    }
}

// ============================================================================
// Gelbooru 0.2 JSON + HTML fallback parser
// ============================================================================

pub fn parse_gelbooru_json_or_html(
    site: &SiteDef,
    body: &str,
    sfw: bool,
) -> Result<Vec<FeedPost>, ParseError> {
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    if trimmed.starts_with('{') || trimmed.starts_with('[') {
        if let Ok(posts) = parse_gelbooru_json(site, trimmed, sfw) {
            return Ok(posts);
        }
    }
    parse_gelbooru_html(site, trimmed, sfw)
}

pub fn parse_gelbooru_json(
    site: &SiteDef,
    body: &str,
    sfw: bool,
) -> Result<Vec<FeedPost>, ParseError> {
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    let val: Value = serde_json::from_str(trimmed)?;
    let arr: Vec<&Value> = if let Some(list) = val.as_array() {
        list.iter().collect()
    } else if let Some(obj) = val.as_object() {
        match obj.get("post") {
            Some(Value::Array(list)) => list.iter().collect(),
            Some(single @ Value::Object(_)) => vec![single],
            None => {
                // Gelbooru returns `{"@attributes": {"count": 0}}` when no posts match.
                if obj.contains_key("@attributes") {
                    return Ok(Vec::new());
                }
                return Err(ParseError::UnexpectedShape(
                    "expected Gelbooru post array or wrapper object".into(),
                ));
            }
            _ => return Ok(Vec::new()),
        }
    } else {
        return Err(ParseError::UnexpectedShape(
            "expected Gelbooru JSON object or array".into(),
        ));
    };

    let base = site.effective_base_url(sfw).trim_end_matches('/');
    let mut out = Vec::with_capacity(arr.len());

    for item in arr {
        let Some(id) = json_id_string(item.get("id")) else {
            continue;
        };

        let directory = json_id_string(item.get("directory")).unwrap_or_default();
        let image = json_str(item.get("image")).unwrap_or_default();

        let mut file_url = json_str(item.get("file_url")).unwrap_or_default();
        if file_url.is_empty() && !directory.is_empty() && !image.is_empty() {
            file_url = format!("{}/images/{}/{}", base, directory, image);
        }
        let mut preview_url = json_str(item.get("preview_url")).unwrap_or_default();
        if preview_url.is_empty() && !directory.is_empty() && !image.is_empty() {
            let stem = image.rsplit_once('.').map(|(s, _)| s).unwrap_or(&image);
            preview_url = format!("{}/thumbnails/{}/thumbnail_{}.jpg", base, directory, stem);
        }
        let mut sample_url = json_str(item.get("sample_url")).unwrap_or_default();

        file_url = normalize_url(base, &file_url);
        preview_url = normalize_url(base, &preview_url);
        sample_url = normalize_url(base, &sample_url);

        if file_url.is_empty() && preview_url.is_empty() {
            continue;
        }
        if sample_url.is_empty() {
            sample_url = if !file_url.is_empty() {
                file_url.clone()
            } else {
                preview_url.clone()
            };
        }
        if preview_url.is_empty() {
            preview_url = sample_url.clone();
        }
        if file_url.is_empty() {
            file_url = sample_url.clone();
        }

        let created_at = parse_timestamp_value(item.get("created_at"))
            .or_else(|| parse_timestamp_value(item.get("change")))
            .unwrap_or(0);
        let rating = map_gelbooru_rating(json_str(item.get("rating")).as_deref(), site);
        let md5 = json_str(item.get("md5"))
            .or_else(|| json_str(item.get("hash")))
            .map(|s| s.to_ascii_lowercase())
            .filter(|s| !s.is_empty());
        let file_ext = infer_ext(if !image.is_empty() { &image } else { &file_url });

        let raw_tags = json_str(item.get("tags"))
            .map(|s| html_unescape(&s))
            .unwrap_or_default();
        let tags = SiteTags {
            general: split_tags(Some(&raw_tags)),
            ..SiteTags::default()
        };

        let post_url = format!("{}/index.php?page=post&s=view&id={}", base, id);
        let badge = FeedPost::primary_badge(site, &id, &post_url);

        out.push(FeedPost {
            site: site.id.to_string(),
            post_id: id,
            created_at,
            rating,
            md5,
            sha512: None,
            width: json_u32(item.get("width")).unwrap_or(0),
            height: json_u32(item.get("height")).unwrap_or(0),
            file_size: json_u64(item.get("file_size")).unwrap_or(0),
            file_ext,
            preview_url,
            sample_url,
            file_url,
            post_url,
            tags,
            thread_id: None,
            sources: vec![badge],
            is_manga: false,
            title: None,
            page_count: 0,
            score: json_i64(item.get("score")),
            fav_count: None,
        });
    }

    Ok(filter_posts_sfw(out, sfw))
}

fn map_gelbooru_rating(raw: Option<&str>, site: &SiteDef) -> Rating {
    // Only gelbooru.com itself uses the 4-tier rating system where `s` means `sensitive`.
    // Classic Gelbooru 0.2 forks (TBIB, XBooru, Realbooru, Hypnohub, Rule34, Safebooru)
    // use 3-tier ratings (`s` = Safe/General, `q` = Questionable, `e` = Explicit).
    let is_four_tier = site.id == "gelbooru";
    match raw.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some("g" | "general" | "safe") => Rating::General,
        Some("sensitive") => Rating::Sensitive,
        Some("s") => {
            if is_four_tier && !site.is_sfw_only {
                Rating::Sensitive
            } else {
                Rating::General
            }
        }
        Some("q" | "questionable") => Rating::Questionable,
        Some("e" | "explicit") => Rating::Explicit,
        _ => {
            if site.is_sfw_only {
                Rating::General
            } else {
                Rating::Explicit
            }
        }
    }
}

/// HTML fallback parser for Gelbooru 0.2 listing pages (`index.php?page=post&s=list`).
pub fn parse_gelbooru_html(
    site: &SiteDef,
    html: &str,
    sfw: bool,
) -> Result<Vec<FeedPost>, ParseError> {
    static BLOCK_RE: OnceLock<Regex> = OnceLock::new();
    static ID_RE: OnceLock<Regex> = OnceLock::new();
    static IMG_RE: OnceLock<Regex> = OnceLock::new();
    static ATTR_SRC_RE: OnceLock<Regex> = OnceLock::new();
    static ATTR_DATA_ORIG_RE: OnceLock<Regex> = OnceLock::new();
    static ATTR_TITLE_RE: OnceLock<Regex> = OnceLock::new();
    static ATTR_ALT_RE: OnceLock<Regex> = OnceLock::new();
    static MD5_RE: OnceLock<Regex> = OnceLock::new();

    let block_re = BLOCK_RE.get_or_init(|| {
        Regex::new(
            r#"(?is)<(?:article|span)[^>]*class\s*=\s*["'][^"']*(?:thumbnail-preview|thumb)[^"']*["'][^>]*>.*?</(?:article|span)>"#,
        )
        .expect("valid gelbooru block regex")
    });
    let id_re = ID_RE.get_or_init(|| {
        Regex::new(r#"(?i)(?:[?&]id=|id=["'][ps])(\d+)"#).expect("valid gelbooru id regex")
    });
    let img_re = IMG_RE.get_or_init(|| Regex::new(r#"(?is)<img\b[^>]*>"#).expect("valid img regex"));
    let src_re = ATTR_SRC_RE
        .get_or_init(|| Regex::new(r#"(?i)\bsrc\s*=\s*["']([^"']+)["']"#).expect("valid src regex"));
    let data_orig_re = ATTR_DATA_ORIG_RE.get_or_init(|| {
        Regex::new(r#"(?i)\bdata-original\s*=\s*["']([^"']+)["']"#).expect("valid data-orig regex")
    });
    let title_re = ATTR_TITLE_RE.get_or_init(|| {
        Regex::new(r#"(?i)\btitle\s*=\s*["']([^"']*)["']"#).expect("valid title regex")
    });
    let alt_re = ATTR_ALT_RE
        .get_or_init(|| Regex::new(r#"(?i)\balt\s*=\s*["']([^"']*)["']"#).expect("valid alt regex"));
    let md5_re = MD5_RE
        .get_or_init(|| Regex::new(r#"(?i)\b(?:thumbnail_)?([0-9a-f]{32})\b"#).expect("md5 regex"));

    let base = site.effective_base_url(sfw).trim_end_matches('/');
    let mut out = Vec::new();

    for cap in block_re.find_iter(html) {
        let block = cap.as_str();
        let Some(id_cap) = id_re.captures(block) else {
            continue;
        };
        let id = id_cap[1].to_string();
        let Some(img_match) = img_re.find(block) else {
            continue;
        };
        let img_tag = img_match.as_str();

        let raw_src = data_orig_re
            .captures(img_tag)
            .or_else(|| src_re.captures(img_tag))
            .map(|c| html_unescape(&c[1]))
            .unwrap_or_default();
        let preview_url = normalize_url(base, &raw_src);
        if preview_url.is_empty() {
            continue;
        }

        let raw_meta = title_re
            .captures(img_tag)
            .or_else(|| alt_re.captures(img_tag))
            .map(|c| html_unescape(&c[1]))
            .unwrap_or_default();

        let mut rating_token: Option<String> = None;
        let mut score_val: Option<i64> = None;
        let mut general_tags = Vec::new();
        for tok in raw_meta.split_whitespace() {
            let lower = tok.to_ascii_lowercase();
            if let Some(r) = lower.strip_prefix("rating:") {
                rating_token = Some(r.to_string());
            } else if let Some(s) = lower.strip_prefix("score:") {
                score_val = s.parse::<i64>().ok();
            } else if lower.starts_with("source:")
                || lower.starts_with("user:")
            {
                continue;
            } else if !tok.is_empty() {
                general_tags.push(tok.to_string());
            }
        }

        let rating = map_gelbooru_rating(rating_token.as_deref(), site);
        let md5 = md5_re
            .captures(&preview_url)
            .map(|c| c[1].to_ascii_lowercase());
        // Gelbooru HTML listings only expose thumbnail_<md5>.jpg, so infer animated/video/full media
        // from tag metadata + thumbnail path so hover playback, modal previews, and saves work without an API key.
        let has_tag = |needle: &str| {
            general_tags
                .iter()
                .any(|t| t.eq_ignore_ascii_case(needle))
        };
        let is_webm_cls = img_tag.to_ascii_lowercase().contains("webm-border");
        let is_video_post = is_webm_cls
            || has_tag("video")
            || has_tag("mp4")
            || has_tag("webm")
            || has_tag("sound");
        let is_gif_post = !is_video_post
            && (has_tag("animated_gif") || has_tag("gif"));
        let is_any_anim = is_video_post || is_gif_post || has_tag("animated");

        let derive_gelbooru_media = |ext: &str| -> Option<String> {
            let replaced = preview_url
                .replace("/thumbnails/", "/images/")
                .replace("/thumbnail_", "/");
            if replaced == preview_url {
                return None;
            }
            let stem = replaced
                .rsplit_once('.')
                .map(|(s, _)| s)
                .unwrap_or(&replaced);
            Some(format!("{stem}.{ext}"))
        };

        let (file_ext, sample_url, file_url) = if is_video_post {
            if let Some(u) = derive_gelbooru_media("mp4") {
                ("mp4".to_string(), u.clone(), u)
            } else {
                (infer_ext(&preview_url), preview_url.clone(), preview_url.clone())
            }
        } else if is_gif_post {
            if let Some(u) = derive_gelbooru_media("gif") {
                ("gif".to_string(), u.clone(), u)
            } else {
                (infer_ext(&preview_url), preview_url.clone(), preview_url.clone())
            }
        } else if is_any_anim {
            if let Some(u) = derive_gelbooru_media("mp4") {
                ("mp4".to_string(), u.clone(), u)
            } else {
                (infer_ext(&preview_url), preview_url.clone(), preview_url.clone())
            }
        } else if let Some(u) = derive_gelbooru_media("jpg") {
            ("jpg".to_string(), u.clone(), u)
        } else {
            (infer_ext(&preview_url), preview_url.clone(), preview_url.clone())
        };
        let post_url = format!("{}/index.php?page=post&s=view&id={}", base, id);
        let badge = FeedPost::primary_badge(site, &id, &post_url);

        out.push(FeedPost {
            site: site.id.to_string(),
            post_id: id,
            created_at: 0,
            rating,
            md5,
            sha512: None,
            width: 0,
            height: 0,
            file_size: 0,
            file_ext,
            sample_url,
            file_url,
            preview_url,
            post_url,
            tags: SiteTags {
                general: general_tags,
                ..SiteTags::default()
            },
            thread_id: None,
            sources: vec![badge],
            is_manga: false,
            title: None,
            page_count: 0,
            score: score_val,
            fav_count: None,
        });
    }

    Ok(filter_posts_sfw(out, sfw))
}

// ============================================================================
// Moebooru JSON parser (yande.re, Konachan, Sakugabooru)
// ============================================================================

pub fn parse_moebooru_json(
    site: &SiteDef,
    body: &str,
    sfw: bool,
) -> Result<Vec<FeedPost>, ParseError> {
    let val: Value = serde_json::from_str(body)?;
    let arr = val
        .as_array()
        .ok_or_else(|| ParseError::UnexpectedShape("expected Moebooru post array".into()))?;
    let base = site.effective_base_url(sfw).trim_end_matches('/');

    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let Some(id) = json_id_string(item.get("id")) else {
            continue;
        };

        let mut preview_url = normalize_url(base, &json_str(item.get("preview_url")).unwrap_or_default());
        let mut sample_url = normalize_url(base, &json_str(item.get("sample_url")).unwrap_or_default());
        let mut file_url = normalize_url(base, &json_str(item.get("file_url")).unwrap_or_default());

        if file_url.is_empty() && preview_url.is_empty() {
            continue;
        }
        if sample_url.is_empty() {
            sample_url = if !file_url.is_empty() {
                file_url.clone()
            } else {
                preview_url.clone()
            };
        }
        if preview_url.is_empty() {
            preview_url = sample_url.clone();
        }
        if file_url.is_empty() {
            file_url = sample_url.clone();
        }

        let rating = map_moebooru_or_e621_rating(json_str(item.get("rating")).as_deref());
        let created_at = parse_timestamp_value(item.get("created_at")).unwrap_or(0);
        let md5 = json_str(item.get("md5"))
            .map(|s| s.to_ascii_lowercase())
            .filter(|s| !s.is_empty());
        let mut file_ext = json_str(item.get("file_ext"))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| infer_ext(&file_url));

        // For video & ugoira ("zip") posts on Danbooru v2, prefer a lightweight playable mp4/webm variant.
        let ext_lc = file_ext.to_ascii_lowercase();
        if matches!(ext_lc.as_str(), "mp4" | "webm" | "mkv" | "zip") {
            let mut found_vid: Option<(String, String)> = None;
            if let Some(variants) = item
                .get("media_asset")
                .and_then(|m| m.get("variants"))
                .and_then(|v| v.as_array())
            {
                for pref in ["sample", "720x720", "original"] {
                    if let Some((vu, ve)) = variants.iter().find_map(|v| {
                        let vt = json_str(v.get("type")).unwrap_or_default();
                        let vu = json_str(v.get("url")).unwrap_or_default();
                        let ve = json_str(v.get("file_ext"))
                            .unwrap_or_default()
                            .to_ascii_lowercase();
                        if vt == pref && matches!(ve.as_str(), "mp4" | "webm") && !vu.is_empty() {
                            Some((vu, ve))
                        } else {
                            None
                        }
                    }) {
                        found_vid = Some((normalize_url(base, &vu), ve));
                        break;
                    }
                }
            }
            if let Some((vid_url, vid_ext)) = found_vid {
                sample_url = vid_url.clone();
                if ext_lc == "zip" {
                    file_url = vid_url;
                    file_ext = vid_ext;
                }
            } else if ext_lc == "zip" {
                let s_lc = sample_url.to_ascii_lowercase();
                if s_lc.ends_with(".webm") {
                    file_url = sample_url.clone();
                    file_ext = "webm".to_string();
                } else if s_lc.ends_with(".mp4") {
                    file_url = sample_url.clone();
                    file_ext = "mp4".to_string();
                }
            } else if !sample_url.ends_with(".mp4")
                && !sample_url.ends_with(".webm")
                && !file_url.is_empty()
            {
                sample_url = file_url.clone();
            }
        }

        let tags = SiteTags {
            general: split_tags(json_str(item.get("tags")).as_deref()),
            ..SiteTags::default()
        };

        let post_url = format!("{}/post/show/{}", base, id);
        let badge = FeedPost::primary_badge(site, &id, &post_url);

        out.push(FeedPost {
            site: site.id.to_string(),
            post_id: id,
            created_at,
            rating,
            md5,
            sha512: None,
            width: json_u32(item.get("width")).unwrap_or(0),
            height: json_u32(item.get("height")).unwrap_or(0),
            file_size: json_u64(item.get("file_size")).unwrap_or(0),
            file_ext,
            preview_url,
            sample_url,
            file_url,
            post_url,
            tags,
            thread_id: None,
            sources: vec![badge],
            is_manga: false,
            title: None,
            page_count: 0,
            score: json_i64(item.get("score")),
            fav_count: None,
        });
    }

    Ok(filter_posts_sfw(out, sfw))
}

fn map_moebooru_or_e621_rating(raw: Option<&str>) -> Rating {
    match raw.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some("s" | "safe" | "g" | "general") => Rating::General,
        Some("q" | "questionable") => Rating::Questionable,
        Some("e" | "explicit") => Rating::Explicit,
        _ => Rating::Explicit,
    }
}

// ============================================================================
// e621 / e926 JSON parser
// ============================================================================

pub fn parse_e621_json(
    site: &SiteDef,
    body: &str,
    sfw: bool,
) -> Result<Vec<FeedPost>, ParseError> {
    let val: Value = serde_json::from_str(body)?;
    let arr = val
        .get("posts")
        .and_then(|v| v.as_array())
        .ok_or_else(|| ParseError::UnexpectedShape("expected e621 { posts: [...] }".into()))?;
    let base = site.effective_base_url(sfw).trim_end_matches('/');

    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let Some(id) = json_id_string(item.get("id")) else {
            continue;
        };

        let file_obj = item.get("file");
        let preview_obj = item.get("preview");
        let sample_obj = item.get("sample");

        let mut file_url = normalize_url(
            base,
            &json_str(file_obj.and_then(|o| o.get("url"))).unwrap_or_default(),
        );
        let mut preview_url = normalize_url(
            base,
            &json_str(preview_obj.and_then(|o| o.get("url"))).unwrap_or_default(),
        );
        let mut sample_url = normalize_url(
            base,
            &json_str(sample_obj.and_then(|o| o.get("url"))).unwrap_or_default(),
        );
        // For e621 videos, prefer a lightweight 480p/720p MP4/WebM alternate stream for instant hover/preview
        let e621_ext = json_str(file_obj.and_then(|o| o.get("ext")))
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_default();
        if matches!(e621_ext.as_str(), "webm" | "mp4" | "mkv") {
            if let Some(alts) = sample_obj.and_then(|o| o.get("alternates")) {
                let samples_obj = alts.get("samples").unwrap_or(alts);
                for key in ["480p", "720p", "original"] {
                    if let Some(entry) = samples_obj.get(key) {
                        let cand = json_str(entry.get("url")).or_else(|| {
                            entry
                                .get("urls")
                                .and_then(|u| u.as_array())
                                .and_then(|arr| arr.iter().find_map(|v| json_str(Some(v))))
                        });
                        if let Some(u) = cand {
                            let nu = normalize_url(base, &u);
                            if !nu.is_empty() {
                                sample_url = nu;
                                break;
                            }
                        }
                    }
                }
            }
            if !sample_url.ends_with(".mp4")
                && !sample_url.ends_with(".webm")
                && !file_url.is_empty()
            {
                sample_url = file_url.clone();
            }
        }

        if file_url.is_empty() && preview_url.is_empty() {
            continue;
        }
        if sample_url.is_empty() {
            sample_url = if !file_url.is_empty() {
                file_url.clone()
            } else {
                preview_url.clone()
            };
        }
        if preview_url.is_empty() {
            preview_url = sample_url.clone();
        }
        if file_url.is_empty() {
            file_url = sample_url.clone();
        }

        let rating = map_moebooru_or_e621_rating(json_str(item.get("rating")).as_deref());
        let created_at = parse_timestamp_value(item.get("created_at")).unwrap_or(0);
        let md5 = json_str(file_obj.and_then(|o| o.get("md5")))
            .map(|s| s.to_ascii_lowercase())
            .filter(|s| !s.is_empty());
        let file_ext = json_str(file_obj.and_then(|o| o.get("ext")))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| infer_ext(&file_url));

        // Drop `meta`, `invalid`, and `lore`; fold `species` into `general`.
        let tags_obj = item.get("tags");
        let mut general = json_string_array(tags_obj.and_then(|t| t.get("general")));
        let species = json_string_array(tags_obj.and_then(|t| t.get("species")));
        merge_tag_vec(&mut general, &species);

        let tags = SiteTags {
            general,
            character: json_string_array(tags_obj.and_then(|t| t.get("character"))),
            copyright: json_string_array(tags_obj.and_then(|t| t.get("copyright"))),
            artist: json_string_array(tags_obj.and_then(|t| t.get("artist"))),
        };

        let post_url = format!("{}/posts/{}", base, id);
        let badge = FeedPost::primary_badge(site, &id, &post_url);

        out.push(FeedPost {
            site: site.id.to_string(),
            post_id: id,
            created_at,
            rating,
            md5,
            sha512: None,
            width: json_u32(file_obj.and_then(|o| o.get("width"))).unwrap_or(0),
            height: json_u32(file_obj.and_then(|o| o.get("height"))).unwrap_or(0),
            file_size: json_u64(file_obj.and_then(|o| o.get("size"))).unwrap_or(0),
            file_ext,
            preview_url,
            sample_url,
            file_url,
            post_url,
            tags,
            thread_id: None,
            sources: vec![badge],
            is_manga: false,
            title: None,
            page_count: 0,
            score: json_i64(
                item.get("score")
                    .and_then(|s| s.get("total"))
                    .or_else(|| item.get("score")),
            ),
            fav_count: json_i64(item.get("fav_count")),
        });
    }

    Ok(filter_posts_sfw(out, sfw))
}

// ============================================================================
// Philomena JSON parser (Derpibooru, Furbooru)
// ============================================================================

pub fn parse_philomena_json(
    site: &SiteDef,
    body: &str,
    sfw: bool,
) -> Result<Vec<FeedPost>, ParseError> {
    let val: Value = serde_json::from_str(body)?;
    let arr = val
        .get("images")
        .and_then(|v| v.as_array())
        .ok_or_else(|| ParseError::UnexpectedShape("expected Philomena { images: [...] }".into()))?;
    let base = site.effective_base_url(sfw).trim_end_matches('/');

    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let Some(id) = json_id_string(item.get("id")) else {
            continue;
        };

        let reps = item.get("representations");
        let mut preview_url = normalize_url(
            base,
            &json_str(reps.and_then(|r| r.get("thumb")))
                .or_else(|| json_str(reps.and_then(|r| r.get("thumb_small"))))
                .or_else(|| json_str(reps.and_then(|r| r.get("small"))))
                .unwrap_or_default(),
        );
        let mut file_url = normalize_url(
            base,
            &json_str(reps.and_then(|r| r.get("full")))
                .or_else(|| json_str(item.get("view_url")))
                .unwrap_or_default(),
        );
        let file_ext = json_str(item.get("format"))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| infer_ext(&file_url));
        // For GIF posts, avoid mapping sample_url to transcoded mp4/webm so GIF decoders receive real GIF bytes.
        let mut sample_url = if file_ext.eq_ignore_ascii_case("gif") {
            normalize_url(
                base,
                &json_str(reps.and_then(|r| r.get("large")))
                    .or_else(|| json_str(reps.and_then(|r| r.get("medium"))))
                    .or_else(|| json_str(reps.and_then(|r| r.get("full"))))
                    .unwrap_or_default(),
            )
        } else {
            normalize_url(
                base,
                &json_str(reps.and_then(|r| r.get("mp4")))
                    .or_else(|| json_str(reps.and_then(|r| r.get("webm"))))
                    .or_else(|| json_str(reps.and_then(|r| r.get("large"))))
                    .or_else(|| json_str(reps.and_then(|r| r.get("medium"))))
                    .or_else(|| json_str(reps.and_then(|r| r.get("full"))))
                    .unwrap_or_default(),
            )
        };

        if file_url.is_empty() && preview_url.is_empty() {
            continue;
        }
        if sample_url.is_empty() {
            sample_url = if !file_url.is_empty() {
                file_url.clone()
            } else {
                preview_url.clone()
            };
        }
        if preview_url.is_empty() {
            preview_url = sample_url.clone();
        }
        if file_url.is_empty() {
            file_url = sample_url.clone();
        }

        let raw_tags = json_string_array(item.get("tags"));
        let (rating, tags) = classify_philomena_tags(&raw_tags);
        let created_at = parse_timestamp_value(item.get("created_at")).unwrap_or(0);
        let sha512 = json_str(item.get("sha512_hash"))
            .or_else(|| json_str(item.get("orig_sha512_hash")))
            .map(|s| s.to_ascii_lowercase())
            .filter(|s| !s.is_empty());

        let post_url = format!("{}/images/{}", base, id);
        let badge = FeedPost::primary_badge(site, &id, &post_url);

        out.push(FeedPost {
            site: site.id.to_string(),
            post_id: id,
            created_at,
            rating,
            md5: None,
            sha512,
            width: json_u32(item.get("width")).unwrap_or(0),
            height: json_u32(item.get("height")).unwrap_or(0),
            file_size: json_u64(item.get("size")).unwrap_or(0),
            file_ext,
            preview_url,
            sample_url,
            file_url,
            post_url,
            tags,
            thread_id: None,
            sources: vec![badge],
            is_manga: false,
            title: None,
            page_count: 0,
            score: json_i64(item.get("score")),
            fav_count: json_i64(item.get("faves")),
        });
    }

    Ok(filter_posts_sfw(out, sfw))
}

fn classify_philomena_tags(raw_tags: &[String]) -> (Rating, SiteTags) {
    let mut has_explicit = false;
    let mut has_questionable = false;
    let mut has_suggestive = false;
    let mut has_safe = false;

    let mut tags = SiteTags::default();
    for raw in raw_tags {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let lower = trimmed.to_ascii_lowercase();
        match lower.as_str() {
            "explicit" | "nsfw" | "grimdark" => {
                has_explicit = true;
                continue;
            }
            "questionable" | "semi-grimdark" => {
                has_questionable = true;
                continue;
            }
            "suggestive" => {
                has_suggestive = true;
                continue;
            }
            "safe" => {
                has_safe = true;
                continue;
            }
            _ => {}
        }

        // Drop Philomena meta/spoiler tags.
        if lower.starts_with("meta:") || lower.starts_with("spoiler:") {
            continue;
        }

        if let Some(artist) = trimmed.strip_prefix("artist:") {
            let a = artist.trim();
            if !a.is_empty() {
                tags.artist.push(a.to_string());
            }
        } else if let Some(oc) = trimmed.strip_prefix("oc:") {
            let c = oc.trim();
            if !c.is_empty() {
                tags.character.push(c.to_string());
            }
        } else {
            tags.general.push(trimmed.to_string());
        }
    }

    let rating = if has_explicit {
        Rating::Explicit
    } else if has_questionable {
        Rating::Questionable
    } else if has_suggestive {
        Rating::Sensitive
    } else if has_safe {
        Rating::General
    } else {
        Rating::Explicit
    };

    (rating, tags)
}

// ============================================================================
// 4chan Catalog & Thread JSON parsers
// ============================================================================

pub fn parse_fourchan_catalog_json(
    site: &SiteDef,
    body: &str,
    query: &str,
    sfw: bool,
) -> Result<Vec<FeedPost>, ParseError> {
    if sfw && !site.is_sfw_only {
        return Ok(Vec::new());
    }
    let board = site
        .board
        .ok_or_else(|| ParseError::UnexpectedShape("site is not a 4chan board".into()))?;
    let val: Value = serde_json::from_str(body)?;
    let pages = val
        .as_array()
        .ok_or_else(|| ParseError::UnexpectedShape("expected 4chan catalog page array".into()))?;

    let (pos_terms, neg_terms) = split_fourchan_query(query);
    let rating = if site.is_sfw_only {
        Rating::General
    } else {
        Rating::Explicit
    };

    let mut out = Vec::new();
    for page in pages {
        let Some(threads) = page.get("threads").and_then(|t| t.as_array()) else {
            continue;
        };
        for th in threads {
            if !matches_fourchan_query(th, &pos_terms, &neg_terms) {
                continue;
            }
            let Some(no) = json_id_string(th.get("no")) else {
                continue;
            };
            if let Some(post) = build_fourchan_post(site, board, &no, th, rating, true) {
                out.push(post);
            }
        }
    }

    Ok(filter_posts_sfw(out, sfw))
}

pub fn parse_fourchan_thread_json(
    site: &SiteDef,
    thread_id: &str,
    body: &str,
    sfw: bool,
) -> Result<Vec<FeedPost>, ParseError> {
    if sfw && !site.is_sfw_only {
        return Ok(Vec::new());
    }
    let board = site
        .board
        .ok_or_else(|| ParseError::UnexpectedShape("site is not a 4chan board".into()))?;
    let val: Value = serde_json::from_str(body)?;
    let posts = val
        .get("posts")
        .and_then(|p| p.as_array())
        .ok_or_else(|| ParseError::UnexpectedShape("expected 4chan thread { posts: [...] }".into()))?;

    let rating = if site.is_sfw_only {
        Rating::General
    } else {
        Rating::Explicit
    };

    let mut out = Vec::new();
    for item in posts {
        if let Some(post) = build_fourchan_post(site, board, thread_id, item, rating, false) {
            out.push(post);
        }
    }

    Ok(filter_posts_sfw(out, sfw))
}

fn build_fourchan_post(
    site: &SiteDef,
    board: &str,
    thread_id: &str,
    item: &Value,
    rating: Rating,
    is_catalog_op: bool,
) -> Option<FeedPost> {
    let no = json_id_string(item.get("no"))?;
    let tim = json_id_string(item.get("tim"))?;
    let ext_raw = json_str(item.get("ext"))?;
    if tim.is_empty() || ext_raw.is_empty() {
        return None;
    }

    let file_url = format!("https://i.4cdn.org/{}/{}{}", board, tim, ext_raw);
    let preview_url = format!("https://i.4cdn.org/{}/{}s.jpg", board, tim);
    let file_ext = ext_raw.trim_start_matches('.').to_ascii_lowercase();
    let sample_url = file_url.clone();

    let post_url = if is_catalog_op || no == thread_id {
        format!("https://boards.4chan.org/{}/thread/{}", board, thread_id)
    } else {
        format!(
            "https://boards.4chan.org/{}/thread/{}#p{}",
            board, thread_id, no
        )
    };

    let md5 = json_str(item.get("md5")).and_then(|b64| decode_base64_md5(&b64));
    let created_at = parse_timestamp_value(item.get("time")).unwrap_or(0);
    let badge = FeedPost::primary_badge(site, &no, &post_url);

    Some(FeedPost {
        site: site.id.to_string(),
        post_id: no,
        created_at,
        rating,
        md5,
        sha512: None,
        width: json_u32(item.get("w")).unwrap_or(0),
        height: json_u32(item.get("h")).unwrap_or(0),
        file_size: json_u64(item.get("fsize")).unwrap_or(0),
        file_ext,
        preview_url,
        sample_url,
        file_url,
        post_url,
        tags: SiteTags::default(),
        thread_id: Some(thread_id.to_string()),
        sources: vec![badge],
        is_manga: false,
        title: None,
        page_count: 0,
        score: None,
        fav_count: None,
    })
}

fn decode_base64_md5(b64: &str) -> Option<String> {
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(b64.trim())
        .ok()?;
    if bytes.len() == 16 {
        Some(hex::encode(bytes))
    } else {
        None
    }
}

fn split_fourchan_query(query: &str) -> (Vec<String>, Vec<String>) {
    let mut pos = Vec::new();
    let mut neg = Vec::new();
    for tok in query.split_whitespace() {
        let lower = tok.to_ascii_lowercase();
        if let Some(rest) = lower.strip_prefix('-') {
            if !rest.is_empty() {
                neg.push(rest.to_string());
            }
        } else if !lower.is_empty() {
            pos.push(lower);
        }
    }
    (pos, neg)
}

fn matches_fourchan_query(thread: &Value, pos: &[String], neg: &[String]) -> bool {
    if pos.is_empty() && neg.is_empty() {
        return true;
    }
    let mut haystack = String::new();
    for field in ["sub", "com", "filename"] {
        if let Some(s) = json_str(thread.get(field)) {
            haystack.push(' ');
            haystack.push_str(&s.to_ascii_lowercase());
        }
    }
    pos.iter().all(|term| haystack.contains(term))
        && neg.iter().all(|term| !haystack.contains(term))
}

// ============================================================================
// Shared parsing helpers
// ============================================================================

fn json_str(val: Option<&Value>) -> Option<String> {
    val.and_then(|v| v.as_str()).map(|s| s.trim().to_string())
}

fn json_id_string(val: Option<&Value>) -> Option<String> {
    match val? {
        Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_string()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn json_u32(val: Option<&Value>) -> Option<u32> {
    match val? {
        Value::Number(n) => n.as_u64().and_then(|v| u32::try_from(v).ok()),
        Value::String(s) => s.trim().parse::<u32>().ok(),
        _ => None,
    }
}

fn json_u64(val: Option<&Value>) -> Option<u64> {
    match val? {
        Value::Number(n) => n.as_u64(),
        Value::String(s) => s.trim().parse::<u64>().ok(),
        _ => None,
    }
}

fn json_i64(val: Option<&Value>) -> Option<i64> {
    match val? {
        Value::Number(n) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)),
        Value::String(s) => s.trim().parse::<i64>().ok(),
        _ => None,
    }
}

fn json_string_array(val: Option<&Value>) -> Vec<String> {
    let Some(arr) = val.and_then(|v| v.as_array()) else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

fn split_tags(raw: Option<&str>) -> Vec<String> {
    let Some(s) = raw else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for tok in s.split_whitespace() {
        if !tok.is_empty() && !out.iter().any(|t| t == tok) {
            out.push(tok.to_string());
        }
    }
    out
}

fn normalize_url(base: &str, raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if trimmed.starts_with("https://") || trimmed.starts_with("http://") {
        return trimmed.to_string();
    }
    if trimmed.starts_with("//") {
        return format!("https:{}", trimmed);
    }
    if trimmed.starts_with('/') {
        return format!("{}{}", base.trim_end_matches('/'), trimmed);
    }
    trimmed.to_string()
}

fn infer_ext(url_or_name: &str) -> String {
    let path = url_or_name.split(['?', '#']).next().unwrap_or(url_or_name);
    let fname = path.rsplit('/').next().unwrap_or(path);
    match fname.rsplit_once('.') {
        Some((_, ext)) if !ext.is_empty() && ext.len() <= 8 => ext.to_ascii_lowercase(),
        _ => String::new(),
    }
}

fn parse_timestamp_value(val: Option<&Value>) -> Option<i64> {
    match val? {
        Value::Number(n) => n.as_i64(),
        Value::String(s) => parse_timestamp_str(s),
        _ => None,
    }
}

pub fn parse_timestamp_str(raw: &str) -> Option<i64> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    if let Ok(ts) = s.parse::<i64>() {
        return Some(ts);
    }
    if let Ok(dt) = DateTime::parse_from_rfc3339(s) {
        return Some(dt.timestamp());
    }
    if let Ok(dt) = DateTime::parse_from_rfc2822(s) {
        return Some(dt.timestamp());
    }
    // Gelbooru format: "Mon Jan 15 12:34:56 -0600 2026"
    if let Ok(dt) = DateTime::parse_from_str(s, "%a %b %d %H:%M:%S %z %Y") {
        return Some(dt.timestamp());
    }
    if let Ok(dt) = DateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S %z") {
        return Some(dt.timestamp());
    }
    if let Ok(ndt) = NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S") {
        return Some(ndt.and_utc().timestamp());
    }
    None
}

fn html_unescape(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#039;", "'")
        .replace("&#39;", "'")
}
