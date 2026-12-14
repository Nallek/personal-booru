//! Unified Browse Query Language compiler & client-side post-filter.
//!
//! Translates one consistent Personal Booru query (e.g.
//! `scenery score:>50 order:score type:video rating:s -sketch`)
//! into the native query string + extra URL parameters of every supported feed engine
//! (Danbooru, Gelbooru 0.2, e621, Moebooru, Philomena, 4chan, MangaDex, WeebCentral,
//! E-Hentai, ASMHentai), and applies exact client-side post-filtering for any constraints
//! a given engine does not support natively (or that exceed Danbooru's anonymous tag cap).

use serde::Serialize;

use crate::parsers::{FeedPost, Rating};
use crate::sites::{Engine, SiteDef};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SortOrder {
    Newest,
    Oldest,
    ScoreDesc,
    ScoreAsc,
    FavsDesc,
    Popular,
    Random,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NumOp {
    Eq(i64),
    Gt(i64),
    Gte(i64),
    Lt(i64),
    Lte(i64),
    Between(i64, i64),
}

impl NumOp {
    pub fn parse(raw: &str) -> Option<Self> {
        let s = raw.trim();
        if s.is_empty() {
            return None;
        }
        if let Some((a, b)) = s.split_once("..") {
            let lo = a.trim().parse::<i64>().ok();
            let hi = b.trim().parse::<i64>().ok();
            return match (lo, hi) {
                (Some(l), Some(h)) => Some(NumOp::Between(l.min(h), l.max(h))),
                (Some(l), None) => Some(NumOp::Gte(l)),
                (None, Some(h)) => Some(NumOp::Lte(h)),
                (None, None) => None,
            };
        }
        if let Some(rest) = s.strip_prefix(">=") {
            return rest.trim().parse::<i64>().ok().map(NumOp::Gte);
        }
        if let Some(rest) = s.strip_prefix("<=") {
            return rest.trim().parse::<i64>().ok().map(NumOp::Lte);
        }
        if let Some(rest) = s.strip_prefix('>') {
            return rest.trim().parse::<i64>().ok().map(NumOp::Gt);
        }
        if let Some(rest) = s.strip_prefix('<') {
            return rest.trim().parse::<i64>().ok().map(NumOp::Lt);
        }
        if let Some(rest) = s.strip_prefix('=') {
            return rest.trim().parse::<i64>().ok().map(NumOp::Eq);
        }
        s.parse::<i64>().ok().map(NumOp::Eq)
    }

    pub fn matches(&self, val: i64) -> bool {
        match *self {
            NumOp::Eq(n) => val == n,
            NumOp::Gt(n) => val > n,
            NumOp::Gte(n) => val >= n,
            NumOp::Lt(n) => val < n,
            NumOp::Lte(n) => val <= n,
            NumOp::Between(lo, hi) => val >= lo && val <= hi,
        }
    }

    /// Standard booru syntax (`score:>50`, `score:>=50`, `score:10..50`).
    pub fn to_booru_token(&self, key: &str, supports_range: bool) -> String {
        match *self {
            NumOp::Eq(n) => format!("{key}:{n}"),
            NumOp::Gt(n) => format!("{key}:>{n}"),
            NumOp::Gte(n) => format!("{key}:>={n}"),
            NumOp::Lt(n) => format!("{key}:<{n}"),
            NumOp::Lte(n) => format!("{key}:<={n}"),
            NumOp::Between(lo, hi) => {
                if supports_range {
                    format!("{key}:{lo}..{hi}")
                } else {
                    format!("{key}:>={lo}")
                }
            }
        }
    }

    /// Philomena dot-operator syntax (`score.gt:50`, `score.gte:50`, `score.gte:10, score.lte:50`).
    pub fn to_philomena_tokens(&self, key: &str) -> Vec<String> {
        match *self {
            NumOp::Eq(n) => vec![format!("{key}:{n}")],
            NumOp::Gt(n) => vec![format!("{key}.gt:{n}")],
            NumOp::Gte(n) => vec![format!("{key}.gte:{n}")],
            NumOp::Lt(n) => vec![format!("{key}.lt:{n}")],
            NumOp::Lte(n) => vec![format!("{key}.lte:{n}")],
            NumOp::Between(lo, hi) => vec![format!("{key}.gte:{lo}"), format!("{key}.lte:{hi}")],
        }
    }

    pub fn min_bound(&self) -> Option<i64> {
        match *self {
            NumOp::Eq(n) | NumOp::Gte(n) | NumOp::Between(n, _) => Some(n),
            NumOp::Gt(n) => Some(n.saturating_add(1)),
            NumOp::Lt(_) | NumOp::Lte(_) => None,
        }
    }

    pub fn max_bound(&self) -> Option<i64> {
        match *self {
            NumOp::Eq(n) | NumOp::Lte(n) | NumOp::Between(_, n) => Some(n),
            NumOp::Lt(n) => Some(n.saturating_sub(1)),
            NumOp::Gt(_) | NumOp::Gte(_) => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum FloatOp {
    Gt(f64),
    Gte(f64),
    Lt(f64),
    Lte(f64),
    Between(f64, f64),
}

impl FloatOp {
    pub fn parse(raw: &str) -> Option<Self> {
        let s = raw.trim();
        if s.is_empty() {
            return None;
        }
        if let Some((a, b)) = s.split_once("..") {
            let lo = a.trim().parse::<f64>().ok().filter(|v| v.is_finite());
            let hi = b.trim().parse::<f64>().ok().filter(|v| v.is_finite());
            return match (lo, hi) {
                (Some(l), Some(h)) => Some(FloatOp::Between(l.min(h), l.max(h))),
                (Some(l), None) => Some(FloatOp::Gte(l)),
                (None, Some(h)) => Some(FloatOp::Lte(h)),
                (None, None) => None,
            };
        }
        if let Some(rest) = s.strip_prefix(">=") {
            return rest.trim().parse::<f64>().ok().filter(|v| v.is_finite()).map(FloatOp::Gte);
        }
        if let Some(rest) = s.strip_prefix("<=") {
            return rest.trim().parse::<f64>().ok().filter(|v| v.is_finite()).map(FloatOp::Lte);
        }
        if let Some(rest) = s.strip_prefix('>') {
            return rest.trim().parse::<f64>().ok().filter(|v| v.is_finite()).map(FloatOp::Gt);
        }
        if let Some(rest) = s.strip_prefix('<') {
            return rest.trim().parse::<f64>().ok().filter(|v| v.is_finite()).map(FloatOp::Lt);
        }
        if let Ok(v) = s.parse::<f64>() {
            if v.is_finite() {
                return Some(FloatOp::Between((v - 0.05).max(0.0), v + 0.05));
            }
        }
        None
    }

    pub fn matches(&self, val: f64) -> bool {
        match *self {
            FloatOp::Gt(n) => val > n,
            FloatOp::Gte(n) => val >= n,
            FloatOp::Lt(n) => val < n,
            FloatOp::Lte(n) => val <= n,
            FloatOp::Between(lo, hi) => val >= lo && val <= hi,
        }
    }

    pub fn to_booru_token(&self, key: &str) -> String {
        match *self {
            FloatOp::Gt(n) => format!("{key}:>{n:.2}"),
            FloatOp::Gte(n) => format!("{key}:>={n:.2}"),
            FloatOp::Lt(n) => format!("{key}:<{n:.2}"),
            FloatOp::Lte(n) => format!("{key}:<={n:.2}"),
            FloatOp::Between(lo, hi) => format!("{key}:{lo:.2}..{hi:.2}"),
        }
    }

    pub fn to_philomena_tokens(&self, key: &str) -> Vec<String> {
        match *self {
            FloatOp::Gt(n) => vec![format!("{key}.gt:{n:.2}")],
            FloatOp::Gte(n) => vec![format!("{key}.gte:{n:.2}")],
            FloatOp::Lt(n) => vec![format!("{key}.lt:{n:.2}")],
            FloatOp::Lte(n) => vec![format!("{key}.lte:{n:.2}")],
            FloatOp::Between(lo, hi) => {
                vec![format!("{key}.gte:{lo:.2}"), format!("{key}.lte:{hi:.2}")]
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MediaFilter {
    Video,
    Gif,
    Animated,
    Image,
    Ext(String),
}

impl MediaFilter {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "video" | "vid" => Some(MediaFilter::Video),
            "gif" | "animated_gif" => Some(MediaFilter::Gif),
            "animated" | "anim" => Some(MediaFilter::Animated),
            "image" | "still" | "img" | "picture" => Some(MediaFilter::Image),
            "mp4" | "webm" | "mkv" | "png" | "jpg" | "jpeg" | "webp" | "avif" | "swf" => {
                let norm = if raw.eq_ignore_ascii_case("jpeg") {
                    "jpg".to_string()
                } else {
                    raw.trim().to_ascii_lowercase()
                };
                Some(MediaFilter::Ext(norm))
            }
            _ => None,
        }
    }

    pub fn matches_ext(&self, ext: &str) -> bool {
        let e = ext.trim().trim_start_matches('.').to_ascii_lowercase();
        let norm = if e == "jpeg" { "jpg" } else { e.as_str() };
        match self {
            MediaFilter::Video => matches!(norm, "mp4" | "webm" | "mkv" | "mov" | "m4v"),
            MediaFilter::Gif => matches!(norm, "gif" | "apng"),
            MediaFilter::Animated => matches!(norm, "mp4" | "webm" | "mkv" | "mov" | "m4v" | "gif" | "apng"),
            MediaFilter::Image => matches!(norm, "jpg" | "png" | "webp" | "avif" | "bmp" | "tiff"),
            MediaFilter::Ext(want) => norm == want.as_str(),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct UnifiedQuery {
    pub include_tags: Vec<String>,
    pub exclude_tags: Vec<String>,
    pub artists: Vec<String>,
    pub order: Option<SortOrder>,
    pub score: Option<NumOp>,
    pub favs: Option<NumOp>,
    pub width: Option<NumOp>,
    pub height: Option<NumOp>,
    pub ratio: Option<FloatOp>,
    pub pages: Option<NumOp>,
    pub media: Option<MediaFilter>,
    pub include_ratings: Vec<Rating>,
    pub exclude_ratings: Vec<Rating>,
    pub raw_passthrough: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CompiledQuery {
    pub query: String,
    pub extra_params: Vec<(String, String)>,
    pub notes: Vec<String>,
}

fn parse_rating_token(raw: &str) -> Option<Rating> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "g" | "general" | "safe" | "s_safe" => Some(Rating::General),
        "s" | "sensitive" | "suggestive" => Some(Rating::Sensitive),
        "q" | "questionable" => Some(Rating::Questionable),
        "e" | "explicit" | "nsfw" => Some(Rating::Explicit),
        _ => None,
    }
}

fn parse_sort_token(raw: &str) -> Option<SortOrder> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "newest" | "date" | "new" | "id" | "id_desc" | "id:desc" | "latest" => Some(SortOrder::Newest),
        "oldest" | "old" | "id_asc" | "id:asc" | "date_asc" => Some(SortOrder::Oldest),
        "score" | "score_desc" | "score:desc" | "top" | "best" => Some(SortOrder::ScoreDesc),
        "score_asc" | "score:asc" | "worst" => Some(SortOrder::ScoreAsc),
        "fav" | "favs" | "faves" | "favcount" | "favcount_desc" | "favcount:desc" | "likes" => {
            Some(SortOrder::FavsDesc)
        }
        "popular" | "pop" | "rank" | "hot" | "trending" => Some(SortOrder::Popular),
        "random" | "rand" | "shuffle" => Some(SortOrder::Random),
        _ => None,
    }
}

/// Tokenizes a query respecting double-quoted phrases (`"blue sky"`, `-"bad anatomy"`)
/// and comma separators (so users pasting Derpibooru-style comma queries also work!).
fn tokenize_raw(input: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    let chars: Vec<char> = input.chars().collect();
    let mut i = 0;

    while i < chars.len() {
        let c = chars[i];
        if c == '"' {
            in_quotes = !in_quotes;
            i += 1;
            continue;
        }
        if !in_quotes && (c.is_whitespace() || c == ',') {
            if !cur.is_empty() {
                tokens.push(std::mem::take(&mut cur));
            }
            i += 1;
            continue;
        }
        cur.push(c);
        i += 1;
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    tokens
}

impl UnifiedQuery {
    pub fn parse(raw: &str) -> Self {
        let mut q = UnifiedQuery::default();
        for tok in tokenize_raw(raw.trim()) {
            let trimmed = tok.trim();
            if trimmed.is_empty() {
                continue;
            }
            let (neg, body) = if let Some(rest) = trimmed.strip_prefix('-') {
                (true, rest)
            } else if let Some(rest) = trimmed.strip_prefix('!') {
                (true, rest)
            } else {
                (false, trimmed)
            };
            if body.is_empty() {
                continue;
            }

            if let Some((k_raw, v_raw)) = body.split_once(':') {
                let key = k_raw.trim().to_ascii_lowercase();
                let val = v_raw.trim();
                if !val.is_empty() {
                    match key.as_str() {
                        "order" | "sort" if !neg => {
                            if let Some(ord) = parse_sort_token(val) {
                                q.order = Some(ord);
                                continue;
                            }
                        }
                        "score" if !neg => {
                            if let Some(op) = NumOp::parse(val) {
                                q.score = Some(op);
                                continue;
                            }
                        }
                        "score.gt" | "score.gte" | "score.lt" | "score.lte" if !neg => {
                            let prefix = match key.as_str() {
                                "score.gt" => ">",
                                "score.gte" => ">=",
                                "score.lt" => "<",
                                _ => "<=",
                            };
                            if let Some(op) = NumOp::parse(&format!("{prefix}{val}")) {
                                q.score = Some(op);
                                continue;
                            }
                        }
                        "favs" | "faves" | "favcount" | "fav" if !neg => {
                            if let Some(op) = NumOp::parse(val) {
                                q.favs = Some(op);
                                continue;
                            }
                        }
                        "faves.gt" | "faves.gte" | "faves.lt" | "faves.lte" if !neg => {
                            let prefix = match key.as_str() {
                                "faves.gt" => ">",
                                "faves.gte" => ">=",
                                "faves.lt" => "<",
                                _ => "<=",
                            };
                            if let Some(op) = NumOp::parse(&format!("{prefix}{val}")) {
                                q.favs = Some(op);
                                continue;
                            }
                        }
                        "width" | "w" if !neg => {
                            if let Some(op) = NumOp::parse(val) {
                                q.width = Some(op);
                                continue;
                            }
                        }
                        "height" | "h" if !neg => {
                            if let Some(op) = NumOp::parse(val) {
                                q.height = Some(op);
                                continue;
                            }
                        }
                        "ratio" | "aspect_ratio" if !neg => {
                            if let Some(op) = FloatOp::parse(val) {
                                q.ratio = Some(op);
                                continue;
                            }
                        }
                        "pages" | "page_count" if !neg => {
                            if let Some(op) = NumOp::parse(val) {
                                q.pages = Some(op);
                                continue;
                            }
                        }
                        "type" | "filetype" | "ext" | "media" if !neg => {
                            if let Some(mf) = MediaFilter::parse(val) {
                                q.media = Some(mf);
                                continue;
                            }
                        }
                        "rating" | "r" => {
                            if let Some(rt) = parse_rating_token(val) {
                                if neg {
                                    if !q.exclude_ratings.contains(&rt) {
                                        q.exclude_ratings.push(rt);
                                    }
                                } else if !q.include_ratings.contains(&rt) {
                                    q.include_ratings.push(rt);
                                }
                                continue;
                            }
                        }
                        "artist" if !neg => {
                            let norm = val.replace(' ', "_");
                            if !q.artists.iter().any(|a| a.eq_ignore_ascii_case(&norm)) {
                                q.artists.push(norm);
                            }
                            continue;
                        }
                        _ => {
                            // Preserve unknown site-native metatags (e.g. `pool:123`, `user:foo`)
                            q.raw_passthrough.push(trimmed.to_string());
                            continue;
                        }
                    }
                }
            }

            let tag_booru = body.replace(' ', "_");
            if neg {
                if !q.exclude_tags.iter().any(|t| t.eq_ignore_ascii_case(&tag_booru)) {
                    q.exclude_tags.push(tag_booru);
                }
            } else if !q.include_tags.iter().any(|t| t.eq_ignore_ascii_case(&tag_booru)) {
                q.include_tags.push(tag_booru);
            }
        }
        q
    }

    pub fn is_empty(&self) -> bool {
        self.include_tags.is_empty()
            && self.exclude_tags.is_empty()
            && self.artists.is_empty()
            && self.order.is_none()
            && self.score.is_none()
            && self.favs.is_none()
            && self.width.is_none()
            && self.height.is_none()
            && self.ratio.is_none()
            && self.pages.is_none()
            && self.media.is_none()
            && self.include_ratings.is_empty()
            && self.exclude_ratings.is_empty()
            && self.raw_passthrough.is_empty()
    }

    /// Compiles this unified query into the exact native query string + extra URL params
    /// for `site` (respecting `sfw` and whether the user has credentials for `site`).
    /// Returns `None` if `sfw == true` and `site` is not allowed in SFW mode.
    pub fn compile_for_site(
        &self,
        site: &SiteDef,
        sfw: bool,
        has_creds: bool,
    ) -> Option<CompiledQuery> {
        if sfw && !site.allowed_in_sfw() {
            return None;
        }
        match site.engine {
            Engine::Danbooru => Some(self.compile_danbooru(site, sfw, has_creds)),
            Engine::Gelbooru02 => Some(self.compile_gelbooru(site, sfw)),
            Engine::E621 => Some(self.compile_e621(sfw)),
            Engine::Moebooru => Some(self.compile_moebooru(sfw)),
            Engine::Philomena => Some(self.compile_philomena(sfw)),
            Engine::FourChan => Some(self.compile_fourchan()),
            Engine::MangaDex => Some(self.compile_mangadex(sfw)),
            Engine::WeebCentral => Some(self.compile_weebcentral()),
            Engine::EHentai => Some(self.compile_ehentai()),
            Engine::AsmHentai => Some(self.compile_asmhentai()),
        }
    }

    fn compile_danbooru(&self, site: &SiteDef, sfw: bool, has_creds: bool) -> CompiledQuery {
        let mut tokens: Vec<String> = Vec::new();
        let mut notes: Vec<String> = Vec::new();

        // Priority 1: positive tags & artists
        for t in &self.include_tags {
            tokens.push(t.clone());
        }
        for a in &self.artists {
            tokens.push(a.clone());
        }

        // Priority 2: sort order
        if let Some(ord) = self.order {
            let tok = match ord {
                SortOrder::Newest => None, // default
                SortOrder::Oldest => Some("order:id_asc"),
                SortOrder::ScoreDesc => Some("order:score"),
                SortOrder::ScoreAsc => Some("order:score_asc"),
                SortOrder::FavsDesc => Some("order:favcount"),
                SortOrder::Popular => Some("order:rank"),
                SortOrder::Random => Some("order:random"),
            };
            if let Some(t) = tok {
                tokens.push(t.to_string());
            }
        }

        // Priority 3: rating (skip explicit `rating:general` when safebooru.donmai.us already enforces SFW!)
        if sfw {
            if !site.is_sfw_only && site.sfw_base_url.is_none() {
                tokens.push("rating:general".to_string());
            }
        } else {
            for r in &self.include_ratings {
                tokens.push(format!("rating:{}", r.as_str()));
            }
            for r in &self.exclude_ratings {
                tokens.push(format!("-rating:{}", r.as_str()));
            }
        }

        // Priority 4: numeric & media metatags
        if let Some(sc) = self.score {
            tokens.push(sc.to_booru_token("score", true));
        }
        if let Some(fv) = self.favs {
            tokens.push(fv.to_booru_token("favcount", true));
        }
        if let Some(ref mf) = self.media {
            match mf {
                MediaFilter::Video => tokens.push("video".to_string()),
                MediaFilter::Gif => tokens.push("filetype:gif".to_string()),
                MediaFilter::Animated => tokens.push("animated".to_string()),
                MediaFilter::Image => tokens.push("-animated".to_string()),
                MediaFilter::Ext(e) => tokens.push(format!("filetype:{e}")),
            }
        }
        if let Some(w) = self.width {
            tokens.push(w.to_booru_token("width", true));
        }
        if let Some(h) = self.height {
            tokens.push(h.to_booru_token("height", true));
        }
        if let Some(r) = self.ratio {
            tokens.push(r.to_booru_token("ratio"));
        }
        for t in &self.exclude_tags {
            tokens.push(format!("-{t}"));
        }
        for p in &self.raw_passthrough {
            tokens.push(p.clone());
        }

        // Danbooru anonymous API hard cap: 2 tags max (including metatags).
        // Truncate safely and let `matches_post` enforce overflow filters client-side!
        if !has_creds && tokens.len() > 2 {
            let dropped = tokens.len() - 2;
            tokens.truncate(2);
            notes.push(format!(
                "Anonymous Danbooru allows 2 tags ({dropped} extra filter{} applied locally; add an API key in Settings for more)",
                if dropped == 1 { "" } else { "s" }
            ));
        }

        CompiledQuery {
            query: tokens.join(" "),
            extra_params: Vec::new(),
            notes,
        }
    }

    fn compile_gelbooru(&self, site: &SiteDef, sfw: bool) -> CompiledQuery {
        let mut tokens: Vec<String> = Vec::new();
        let mut notes: Vec<String> = Vec::new();

        for t in &self.include_tags {
            tokens.push(t.clone());
        }
        for a in &self.artists {
            tokens.push(a.clone());
        }
        for t in &self.exclude_tags {
            tokens.push(format!("-{t}"));
        }

        if let Some(ord) = self.order {
            let tok = match ord {
                SortOrder::Newest => None,
                SortOrder::Oldest => Some("sort:id:asc"),
                SortOrder::ScoreDesc | SortOrder::FavsDesc | SortOrder::Popular => {
                    Some("sort:score:desc")
                }
                SortOrder::ScoreAsc => Some("sort:score:asc"),
                SortOrder::Random => Some("sort:random"),
            };
            if let Some(t) = tok {
                tokens.push(t.to_string());
            }
        }

        if let Some(sc) = self.score {
            tokens.push(sc.to_booru_token("score", false));
        }
        if self.favs.is_some() {
            notes.push("favs filter applied locally".into());
        }
        if let Some(w) = self.width {
            tokens.push(w.to_booru_token("width", false));
        }
        if let Some(h) = self.height {
            tokens.push(h.to_booru_token("height", false));
        }
        if let Some(ref mf) = self.media {
            match mf {
                MediaFilter::Video => tokens.push("video".to_string()),
                MediaFilter::Gif => tokens.push("animated_gif".to_string()),
                MediaFilter::Animated => tokens.push("animated".to_string()),
                MediaFilter::Image => tokens.push("-animated".to_string()),
                MediaFilter::Ext(e) => {
                    if e == "mp4" || e == "webm" {
                        tokens.push("video".to_string());
                    } else if e == "gif" {
                        tokens.push("animated_gif".to_string());
                    }
                    notes.push(format!("exact .{e} filter applied locally"));
                }
            }
        }

        if sfw {
            if !site.is_sfw_only {
                let sfw_tag = if site.id == "gelbooru" {
                    "rating:general"
                } else {
                    "rating:safe"
                };
                tokens.push(sfw_tag.to_string());
            }
        } else {
            for r in &self.include_ratings {
                tokens.push(gelbooru_rating_token(site, *r));
            }
            for r in &self.exclude_ratings {
                tokens.push(format!("-{}", gelbooru_rating_token(site, *r)));
            }
        }

        for p in &self.raw_passthrough {
            tokens.push(p.clone());
        }

        CompiledQuery {
            query: tokens.join(" "),
            extra_params: Vec::new(),
            notes,
        }
    }

    fn compile_e621(&self, sfw: bool) -> CompiledQuery {
        let mut tokens: Vec<String> = Vec::new();
        for t in &self.include_tags {
            tokens.push(t.clone());
        }
        for a in &self.artists {
            tokens.push(a.clone());
        }
        for t in &self.exclude_tags {
            tokens.push(format!("-{t}"));
        }
        if let Some(ord) = self.order {
            let tok = match ord {
                SortOrder::Newest => None,
                SortOrder::Oldest => Some("order:id_asc"),
                SortOrder::ScoreDesc => Some("order:score"),
                SortOrder::ScoreAsc => Some("order:score_asc"),
                SortOrder::FavsDesc | SortOrder::Popular => Some("order:favcount"),
                SortOrder::Random => Some("order:random"),
            };
            if let Some(t) = tok {
                tokens.push(t.to_string());
            }
        }
        if let Some(sc) = self.score {
            tokens.push(sc.to_booru_token("score", true));
        }
        if let Some(fv) = self.favs {
            tokens.push(fv.to_booru_token("favcount", true));
        }
        if let Some(w) = self.width {
            tokens.push(w.to_booru_token("width", true));
        }
        if let Some(h) = self.height {
            tokens.push(h.to_booru_token("height", true));
        }
        if let Some(r) = self.ratio {
            tokens.push(r.to_booru_token("ratio"));
        }
        if let Some(ref mf) = self.media {
            match mf {
                MediaFilter::Video => tokens.push("type:webm".to_string()),
                MediaFilter::Gif => tokens.push("type:gif".to_string()),
                MediaFilter::Animated => tokens.push("animated".to_string()),
                MediaFilter::Image => tokens.push("-animated".to_string()),
                MediaFilter::Ext(e) => tokens.push(format!("type:{e}")),
            }
        }
        if sfw {
            tokens.push("rating:safe".to_string());
        } else {
            for r in &self.include_ratings {
                tokens.push(three_tier_rating_token(*r));
            }
            for r in &self.exclude_ratings {
                tokens.push(format!("-{}", three_tier_rating_token(*r)));
            }
        }
        for p in &self.raw_passthrough {
            tokens.push(p.clone());
        }
        CompiledQuery {
            query: tokens.join(" "),
            extra_params: Vec::new(),
            notes: Vec::new(),
        }
    }

    fn compile_moebooru(&self, sfw: bool) -> CompiledQuery {
        let mut tokens: Vec<String> = Vec::new();
        let mut notes: Vec<String> = Vec::new();
        for t in &self.include_tags {
            tokens.push(t.clone());
        }
        for a in &self.artists {
            tokens.push(a.clone());
        }
        for t in &self.exclude_tags {
            tokens.push(format!("-{t}"));
        }
        if let Some(ord) = self.order {
            let tok = match ord {
                SortOrder::Newest => None,
                SortOrder::Oldest => Some("order:id_asc"),
                SortOrder::ScoreDesc | SortOrder::FavsDesc | SortOrder::Popular => {
                    Some("order:score")
                }
                SortOrder::ScoreAsc => Some("order:score_asc"),
                SortOrder::Random => Some("order:random"),
            };
            if let Some(t) = tok {
                tokens.push(t.to_string());
            }
        }
        if let Some(sc) = self.score {
            tokens.push(sc.to_booru_token("score", true));
        }
        if let Some(w) = self.width {
            tokens.push(w.to_booru_token("width", true));
        }
        if let Some(h) = self.height {
            tokens.push(h.to_booru_token("height", true));
        }
        if self.media.is_some() {
            notes.push("media/filetype filter applied locally".into());
        }
        if sfw {
            tokens.push("rating:safe".to_string());
        } else {
            for r in &self.include_ratings {
                tokens.push(three_tier_rating_token(*r));
            }
            for r in &self.exclude_ratings {
                tokens.push(format!("-{}", three_tier_rating_token(*r)));
            }
        }
        for p in &self.raw_passthrough {
            tokens.push(p.clone());
        }
        CompiledQuery {
            query: tokens.join(" "),
            extra_params: Vec::new(),
            notes,
        }
    }

    fn compile_philomena(&self, sfw: bool) -> CompiledQuery {
        let mut parts: Vec<String> = Vec::new();
        let mut extra: Vec<(String, String)> = Vec::new();

        for t in &self.include_tags {
            parts.push(t.replace('_', " "));
        }
        for a in &self.artists {
            parts.push(format!("artist:{}", a.replace('_', " ")));
        }
        for t in &self.exclude_tags {
            parts.push(format!("-{}", t.replace('_', " ")));
        }
        if let Some(sc) = self.score {
            parts.extend(sc.to_philomena_tokens("score"));
        }
        if let Some(fv) = self.favs {
            parts.extend(fv.to_philomena_tokens("faves"));
        }
        if let Some(w) = self.width {
            parts.extend(w.to_philomena_tokens("width"));
        }
        if let Some(h) = self.height {
            parts.extend(h.to_philomena_tokens("height"));
        }
        if let Some(r) = self.ratio {
            parts.extend(r.to_philomena_tokens("aspect_ratio"));
        }
        if let Some(ref mf) = self.media {
            match mf {
                MediaFilter::Video => parts.push("(webm OR mp4)".to_string()),
                MediaFilter::Gif => parts.push("gif".to_string()),
                MediaFilter::Animated => parts.push("animated".to_string()),
                MediaFilter::Image => parts.push("-animated".to_string()),
                MediaFilter::Ext(e) => {
                    if e == "webm" || e == "mp4" || e == "gif" || e == "png" || e == "jpg" {
                        parts.push(format!("orig_format:{e}"));
                    }
                }
            }
        }

        if sfw {
            parts.push("safe".to_string());
            parts.push("-suggestive".to_string());
            parts.push("-questionable".to_string());
            parts.push("-explicit".to_string());
            parts.push("-grimdark".to_string());
            parts.push("-semi-grimdark".to_string());
        } else {
            for r in &self.include_ratings {
                parts.push(philomena_rating_tag(*r).to_string());
            }
            for r in &self.exclude_ratings {
                parts.push(format!("-{}", philomena_rating_tag(*r)));
            }
        }

        for p in &self.raw_passthrough {
            parts.push(p.replace('_', " "));
        }

        if let Some(ord) = self.order {
            match ord {
                SortOrder::Newest => {
                    extra.push(("sf".into(), "created_at".into()));
                    extra.push(("sd".into(), "desc".into()));
                }
                SortOrder::Oldest => {
                    extra.push(("sf".into(), "created_at".into()));
                    extra.push(("sd".into(), "asc".into()));
                }
                SortOrder::ScoreDesc | SortOrder::Popular => {
                    extra.push(("sf".into(), "score".into()));
                    extra.push(("sd".into(), "desc".into()));
                }
                SortOrder::ScoreAsc => {
                    extra.push(("sf".into(), "score".into()));
                    extra.push(("sd".into(), "asc".into()));
                }
                SortOrder::FavsDesc => {
                    extra.push(("sf".into(), "faves".into()));
                    extra.push(("sd".into(), "desc".into()));
                }
                SortOrder::Random => {
                    extra.push(("sf".into(), "random".into()));
                }
            }
        }

        CompiledQuery {
            query: if parts.is_empty() {
                "*".to_string()
            } else {
                parts.join(", ")
            },
            extra_params: extra,
            notes: Vec::new(),
        }
    }

    fn compile_fourchan(&self) -> CompiledQuery {
        let mut terms: Vec<String> = Vec::new();
        let mut notes: Vec<String> = Vec::new();
        for t in &self.include_tags {
            terms.push(t.replace('_', " "));
        }
        for a in &self.artists {
            terms.push(a.replace('_', " "));
        }
        for t in &self.exclude_tags {
            terms.push(format!("-{}", t.replace('_', " ")));
        }
        if self.score.is_some() || self.favs.is_some() {
            notes.push("4chan has no post scores (score/favs ignored)".into());
        }
        if self.media.is_some() || self.width.is_some() || self.height.is_some() || self.ratio.is_some() {
            notes.push("media & dimension filters applied locally".into());
        }
        CompiledQuery {
            query: terms.join(" "),
            extra_params: Vec::new(),
            notes,
        }
    }

    fn compile_mangadex(&self, sfw: bool) -> CompiledQuery {
        let mut text_terms: Vec<String> = Vec::new();
        let mut extra: Vec<(String, String)> = Vec::new();
        for t in &self.include_tags {
            text_terms.push(t.replace('_', " "));
        }
        for a in &self.artists {
            text_terms.push(a.replace('_', " "));
        }
        let q = text_terms.join(" ");

        let ord = self.order.unwrap_or_else(|| {
            if q.is_empty() {
                SortOrder::Popular
            } else {
                SortOrder::Newest
            }
        });
        match ord {
            SortOrder::ScoreDesc => extra.push(("order[rating]".into(), "desc".into())),
            SortOrder::ScoreAsc => extra.push(("order[rating]".into(), "asc".into())),
            SortOrder::FavsDesc | SortOrder::Popular => {
                extra.push(("order[followedCount]".into(), "desc".into()));
            }
            SortOrder::Oldest => extra.push(("order[createdAt]".into(), "asc".into())),
            SortOrder::Newest => {
                if q.is_empty() {
                    extra.push(("order[latestUploadedChapter]".into(), "desc".into()));
                } else {
                    extra.push(("order[relevance]".into(), "desc".into()));
                }
            }
            SortOrder::Random => extra.push(("order[updatedAt]".into(), "desc".into())),
        }

        if sfw {
            extra.push(("contentRating[]".into(), "safe".into()));
        } else if !self.include_ratings.is_empty() {
            for r in &self.include_ratings {
                match r {
                    Rating::General => extra.push(("contentRating[]".into(), "safe".into())),
                    Rating::Sensitive => extra.push(("contentRating[]".into(), "suggestive".into())),
                    Rating::Questionable => extra.push(("contentRating[]".into(), "erotica".into())),
                    Rating::Explicit => extra.push(("contentRating[]".into(), "pornographic".into())),
                }
            }
        } else {
            for r in ["safe", "suggestive", "erotica", "pornographic"] {
                let mapped = match r {
                    "safe" => Rating::General,
                    "suggestive" => Rating::Sensitive,
                    "erotica" => Rating::Questionable,
                    _ => Rating::Explicit,
                };
                if !self.exclude_ratings.contains(&mapped) {
                    extra.push(("contentRating[]".into(), r.into()));
                }
            }
        }

        CompiledQuery {
            query: q,
            extra_params: extra,
            notes: Vec::new(),
        }
    }

    fn compile_weebcentral(&self) -> CompiledQuery {
        let mut text_terms: Vec<String> = Vec::new();
        let mut extra: Vec<(String, String)> = Vec::new();
        for t in &self.include_tags {
            text_terms.push(t.replace('_', " "));
        }
        for a in &self.artists {
            text_terms.push(a.replace('_', " "));
        }
        let q = text_terms.join(" ");
        let (sort, dir) = match self.order {
            Some(SortOrder::ScoreDesc | SortOrder::FavsDesc | SortOrder::Popular) => {
                ("Popularity", "Descending")
            }
            Some(SortOrder::ScoreAsc) => ("Popularity", "Ascending"),
            Some(SortOrder::Newest) => ("Latest Updates", "Descending"),
            Some(SortOrder::Oldest) => ("Latest Updates", "Ascending"),
            _ => ("Best Match", "Descending"),
        };
        extra.push(("sort".into(), sort.into()));
        extra.push(("order".into(), dir.into()));
        CompiledQuery {
            query: q,
            extra_params: extra,
            notes: Vec::new(),
        }
    }

    fn compile_ehentai(&self) -> CompiledQuery {
        let mut parts: Vec<String> = Vec::new();
        let mut extra: Vec<(String, String)> = Vec::new();
        for t in &self.include_tags {
            let s = t.replace('_', " ");
            if s.contains(' ') {
                parts.push(format!("\"{s}\""));
            } else {
                parts.push(s);
            }
        }
        for a in &self.artists {
            parts.push(format!("artist:\"{}\"", a.replace('_', " ")));
        }
        for t in &self.exclude_tags {
            let s = t.replace('_', " ");
            if s.contains(' ') {
                parts.push(format!("-\"{s}\""));
            } else {
                parts.push(format!("-{s}"));
            }
        }
        if let Some(pg) = self.pages {
            extra.push(("f_sp".into(), "on".into()));
            if let Some(min_p) = pg.min_bound() {
                extra.push(("f_spf".into(), min_p.max(1).to_string()));
            }
            if let Some(max_p) = pg.max_bound() {
                extra.push(("f_spt".into(), max_p.max(1).to_string()));
            }
        }
        CompiledQuery {
            query: parts.join(" "),
            extra_params: extra,
            notes: Vec::new(),
        }
    }

    fn compile_asmhentai(&self) -> CompiledQuery {
        let mut parts: Vec<String> = Vec::new();
        for t in &self.include_tags {
            parts.push(t.replace('_', " "));
        }
        for a in &self.artists {
            parts.push(a.replace('_', " "));
        }
        CompiledQuery {
            query: parts.join(" "),
            extra_params: Vec::new(),
            notes: Vec::new(),
        }
    }

    /// Applies exact client-side post-filtering for any constraints that an engine didn't
    /// enforce natively (e.g. `type:video` on 4chan/Moebooru, `score:>50` on Gelbooru forks,
    /// overflow tags on anonymous Danbooru, `width:`/`height:`/`ratio:`/`pages:`).
    pub fn matches_post(&self, post: &FeedPost, site: &SiteDef, sfw: bool) -> bool {
        if sfw && post.rating != Rating::General {
            return false;
        }
        if !sfw {
            if !self.include_ratings.is_empty() && !self.include_ratings.contains(&post.rating) {
                return false;
            }
            if self.exclude_ratings.contains(&post.rating) {
                return false;
            }
        }
        if let Some(ref mf) = self.media {
            if !post.is_manga && !post.file_ext.is_empty() && !mf.matches_ext(&post.file_ext) {
                return false;
            }
        }
        if let Some(sc) = self.score {
            if let Some(post_score) = post.score {
                if !sc.matches(post_score) {
                    return false;
                }
            }
        }
        if let Some(fv) = self.favs {
            if let Some(post_favs) = post.fav_count {
                if !fv.matches(post_favs) {
                    return false;
                }
            }
        }
        if let Some(w) = self.width {
            if post.width > 0 && !w.matches(post.width as i64) {
                return false;
            }
        }
        if let Some(h) = self.height {
            if post.height > 0 && !h.matches(post.height as i64) {
                return false;
            }
        }
        if let Some(r) = self.ratio {
            if post.width > 0 && post.height > 0 {
                let ar = post.width as f64 / post.height as f64;
                if !r.matches(ar) {
                    return false;
                }
            }
        }
        if let Some(pg) = self.pages {
            if post.is_manga && post.page_count > 0 && !pg.matches(post.page_count as i64) {
                return false;
            }
        }
        // Client-side tag exclusion (catches anonymous Danbooru overflow & Manga sites)
        if !self.exclude_tags.is_empty() && site.engine != Engine::FourChan {
            let all_post_tags = collect_post_tag_haystack(post);
            if !all_post_tags.is_empty() {
                for ex in &self.exclude_tags {
                    let norm_ex = ex.to_ascii_lowercase().replace('_', " ");
                    let norm_ex_u = ex.to_ascii_lowercase();
                    if all_post_tags
                        .iter()
                        .any(|t| t == &norm_ex || t == &norm_ex_u)
                    {
                        return false;
                    }
                }
            }
        }
        true
    }
}

fn collect_post_tag_haystack(post: &FeedPost) -> Vec<String> {
    let mut out = Vec::new();
    for t in post
        .tags
        .general
        .iter()
        .chain(post.tags.character.iter())
        .chain(post.tags.copyright.iter())
        .chain(post.tags.artist.iter())
    {
        out.push(t.to_ascii_lowercase());
    }
    out
}

fn gelbooru_rating_token(site: &SiteDef, r: Rating) -> String {
    match r {
        Rating::General => {
            if site.id == "gelbooru" {
                "rating:general".to_string()
            } else {
                "rating:safe".to_string()
            }
        }
        Rating::Sensitive => "rating:sensitive".to_string(),
        Rating::Questionable => "rating:questionable".to_string(),
        Rating::Explicit => "rating:explicit".to_string(),
    }
}

fn three_tier_rating_token(r: Rating) -> String {
    match r {
        Rating::General | Rating::Sensitive => "rating:safe".to_string(),
        Rating::Questionable => "rating:questionable".to_string(),
        Rating::Explicit => "rating:explicit".to_string(),
    }
}

fn philomena_rating_tag(r: Rating) -> &'static str {
    match r {
        Rating::General => "safe",
        Rating::Sensitive => "suggestive",
        Rating::Questionable => "questionable",
        Rating::Explicit => "explicit",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sites::find_site;

    #[test]
    fn translates_unified_query_across_booru_engines() {
        let uq = UnifiedQuery::parse("blue_sky score:>50 order:score type:video -sketch");

        // Danbooru with API key (full tags)
        let dan = find_site("danbooru").unwrap();
        let c_dan = uq.compile_for_site(dan, false, true).unwrap();
        assert!(c_dan.query.contains("blue_sky"));
        assert!(c_dan.query.contains("order:score"));
        assert!(c_dan.query.contains("score:>50"));
        assert!(c_dan.query.contains("video"));
        assert!(c_dan.query.contains("-sketch"));

        // Danbooru anonymous caps at 2 tags + adds note
        let c_dan_anon = uq.compile_for_site(dan, false, false).unwrap();
        assert_eq!(c_dan_anon.query.split_whitespace().count(), 2);
        assert!(!c_dan_anon.notes.is_empty());

        // Gelbooru translates order:score -> sort:score:desc
        let gel = find_site("gelbooru").unwrap();
        let c_gel = uq.compile_for_site(gel, false, false).unwrap();
        assert!(c_gel.query.contains("sort:score:desc"));
        assert!(c_gel.query.contains("score:>50"));
        assert!(c_gel.query.contains("video"));
        assert!(c_gel.query.contains("-sketch"));

        // e621 uses type:webm and order:score
        let e6 = find_site("e621").unwrap();
        let c_e6 = uq.compile_for_site(e6, false, false).unwrap();
        assert!(c_e6.query.contains("order:score"));
        assert!(c_e6.query.contains("score:>50"));
        assert!(c_e6.query.contains("type:webm"));

        // Philomena (Derpibooru) uses comma-separated space tags, dot operators, and URL sf/sd params
        let derp = find_site("derpibooru").unwrap();
        let c_derp = uq.compile_for_site(derp, false, false).unwrap();
        assert!(c_derp.query.contains("blue sky"));
        assert!(c_derp.query.contains("score.gt:50"));
        assert!(c_derp.query.contains("-sketch"));
        assert!(c_derp.extra_params.contains(&("sf".into(), "score".into())));
        assert!(c_derp.extra_params.contains(&("sd".into(), "desc".into())));

        // 4chan strips metatags so thread catalog search only matches actual keywords
        let fc = find_site("4chan-wsg").unwrap();
        let c_fc = uq.compile_for_site(fc, true, false).unwrap();
        assert_eq!(c_fc.query, "blue sky -sketch");

        // MangaDex maps order:score -> order[rating]=desc & keeps clean title
        let md = find_site("mangadex").unwrap();
        let c_md = uq.compile_for_site(md, true, false).unwrap();
        assert_eq!(c_md.query, "blue sky");
        assert!(c_md.extra_params.contains(&("order[rating]".into(), "desc".into())));
        assert!(c_md.extra_params.contains(&("contentRating[]".into(), "safe".into())));
    }

    #[test]
    fn sfw_override_always_wins_and_blocks_nsfw_sites() {
        let uq = UnifiedQuery::parse("scenery rating:explicit");
        let dan = find_site("danbooru").unwrap();
        let c = uq.compile_for_site(dan, true, true).unwrap();
        assert!(!c.query.contains("rating:e"));

        let eh = find_site("ehentai").unwrap();
        assert!(uq.compile_for_site(eh, true, false).is_none());
    }

    #[test]
    fn accepts_site_specific_aliases_in_unified_input() {
        let uq = UnifiedQuery::parse("sort:score:desc faves.gte:25 filetype:webm");
        assert_eq!(uq.order, Some(SortOrder::ScoreDesc));
        assert_eq!(uq.favs, Some(NumOp::Gte(25)));
        assert_eq!(uq.media, Some(MediaFilter::Ext("webm".into())));
    }
}
