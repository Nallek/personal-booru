use serde::{Deserialize, Serialize};

/// Supported remote feed engines.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Engine {
    Danbooru,
    Gelbooru02,
    Moebooru,
    E621,
    Philomena,
    FourChan,
    MangaDex,
    WeebCentral,
    EHentai,
    AsmHentai,
}

impl Engine {
    pub fn as_str(&self) -> &'static str {
        match self {
            Engine::Danbooru => "danbooru",
            Engine::Gelbooru02 => "gelbooru02",
            Engine::Moebooru => "moebooru",
            Engine::E621 => "e621",
            Engine::Philomena => "philomena",
            Engine::FourChan => "fourchan",
            Engine::MangaDex => "mangadex",
            Engine::WeebCentral => "weebcentral",
            Engine::EHentai => "ehentai",
            Engine::AsmHentai => "asmhentai",
        }
    }

    pub fn is_manga(&self) -> bool {
        matches!(
            self,
            Engine::MangaDex | Engine::WeebCentral | Engine::EHentai | Engine::AsmHentai
        )
    }
}

/// Static catalog entry for a booru site or 4chan board.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct SiteDef {
    pub id: &'static str,
    pub name: &'static str,
    pub engine: Engine,
    pub base_url: &'static str,
    pub sfw_base_url: Option<&'static str>,
    /// Optional separate API host (e.g. `https://api.rule34.xxx` for `rule34`).
    pub api_base_url: Option<&'static str>,
    /// 4chan board slug (e.g. `"w"`, `"wg"`, `"h"`), `None` for boorus.
    pub board: Option<&'static str>,
    pub approx_posts: u64,
    pub is_sfw_only: bool,
    pub icon_letter: char,
}

impl SiteDef {
    /// Returns the effective base URL for the requested SFW mode.
    pub fn effective_base_url(&self, sfw: bool) -> &'static str {
        if sfw {
            self.sfw_base_url.unwrap_or(self.base_url)
        } else {
            self.base_url
        }
    }

    /// Returns the effective API base URL for JSON requests.
    pub fn effective_api_base_url(&self, sfw: bool) -> &'static str {
        if sfw {
            if let Some(sfw_url) = self.sfw_base_url {
                return sfw_url;
            }
        }
        self.api_base_url.unwrap_or(self.base_url)
    }

    /// Whether this site is permitted when SFW mode is active.
    /// Boorus, MangaDex, and WeebCentral can filter strictly to SFW; NSFW-only boards/doujin sites cannot.
    pub fn allowed_in_sfw(&self) -> bool {
        match self.engine {
            Engine::FourChan => self.is_sfw_only,
            Engine::EHentai | Engine::AsmHentai => false,
            _ => true,
        }
    }

    pub fn is_manga(&self) -> bool {
        self.engine.is_manga()
    }

    /// Canonical site favicon URL (fetched lazily through RAM-only proxy, never directly from WebView).
    pub fn favicon_url(&self) -> String {
        match self.engine {
            Engine::FourChan => "https://s.4cdn.org/image/favicon.ico".to_string(),
            Engine::MangaDex => "https://mangadex.org/favicon.ico".to_string(),
            Engine::WeebCentral => "https://weebcentral.com/static/images/favicon.ico".to_string(),
            Engine::EHentai => "https://e-hentai.org/favicon.ico".to_string(),
            _ => format!("{}/favicon.ico", self.base_url.trim_end_matches('/')),
        }
    }
}

/// Complete catalog of supported booru sites and 4chan boards.
pub const SITES: &[SiteDef] = &[
    // --- Gelbooru 0.2 ---
    SiteDef {
        id: "gelbooru",
        name: "Gelbooru",
        engine: Engine::Gelbooru02,
        base_url: "https://gelbooru.com",
        sfw_base_url: None,
        api_base_url: None,
        board: None,
        approx_posts: 11_000_000,
        is_sfw_only: false,
        icon_letter: 'G',
    },
    SiteDef {
        id: "rule34",
        name: "Rule34",
        engine: Engine::Gelbooru02,
        base_url: "https://rule34.xxx",
        sfw_base_url: None,
        api_base_url: Some("https://api.rule34.xxx"),
        board: None,
        approx_posts: 10_500_000,
        is_sfw_only: false,
        icon_letter: 'R',
    },
    SiteDef {
        id: "tbib",
        name: "TBIB",
        engine: Engine::Gelbooru02,
        base_url: "https://tbib.org",
        sfw_base_url: None,
        api_base_url: None,
        board: None,
        approx_posts: 9_000_000,
        is_sfw_only: false,
        icon_letter: 'T',
    },
    // --- Danbooru ---
    SiteDef {
        id: "danbooru",
        name: "Danbooru",
        engine: Engine::Danbooru,
        base_url: "https://danbooru.donmai.us",
        sfw_base_url: Some("https://safebooru.donmai.us"),
        api_base_url: None,
        board: None,
        approx_posts: 8_500_000,
        is_sfw_only: false,
        icon_letter: 'D',
    },
    SiteDef {
        id: "safebooru-donmai",
        name: "Safebooru (Danbooru)",
        engine: Engine::Danbooru,
        base_url: "https://safebooru.donmai.us",
        sfw_base_url: Some("https://safebooru.donmai.us"),
        api_base_url: None,
        board: None,
        approx_posts: 6_000_000,
        is_sfw_only: true,
        icon_letter: 'S',
    },
    SiteDef {
        id: "safebooru",
        name: "Safebooru",
        engine: Engine::Gelbooru02,
        base_url: "https://safebooru.org",
        sfw_base_url: Some("https://safebooru.org"),
        api_base_url: None,
        board: None,
        approx_posts: 5_200_000,
        is_sfw_only: true,
        icon_letter: 'S',
    },
    // --- e621 ---
    SiteDef {
        id: "e621",
        name: "e621 / e926",
        engine: Engine::E621,
        base_url: "https://e621.net",
        sfw_base_url: Some("https://e926.net"),
        api_base_url: None,
        board: None,
        approx_posts: 5_000_000,
        is_sfw_only: false,
        icon_letter: 'E',
    },
    // --- Philomena ---
    SiteDef {
        id: "derpibooru",
        name: "Derpibooru",
        engine: Engine::Philomena,
        base_url: "https://derpibooru.org",
        sfw_base_url: None,
        api_base_url: None,
        board: None,
        approx_posts: 3_500_000,
        is_sfw_only: false,
        icon_letter: 'P',
    },
    // --- Moebooru ---
    SiteDef {
        id: "yandere",
        name: "yande.re",
        engine: Engine::Moebooru,
        base_url: "https://yande.re",
        sfw_base_url: None,
        api_base_url: None,
        board: None,
        approx_posts: 1_200_000,
        is_sfw_only: false,
        icon_letter: 'Y',
    },
    SiteDef {
        id: "xbooru",
        name: "XBooru",
        engine: Engine::Gelbooru02,
        base_url: "https://xbooru.com",
        sfw_base_url: None,
        api_base_url: None,
        board: None,
        approx_posts: 1_100_000,
        is_sfw_only: false,
        icon_letter: 'X',
    },
    SiteDef {
        id: "realbooru",
        name: "Realbooru",
        engine: Engine::Gelbooru02,
        base_url: "https://realbooru.com",
        sfw_base_url: None,
        api_base_url: None,
        board: None,
        approx_posts: 950_000,
        is_sfw_only: false,
        icon_letter: 'B',
    },
    SiteDef {
        id: "konachan",
        name: "Konachan",
        engine: Engine::Moebooru,
        base_url: "https://konachan.com",
        sfw_base_url: Some("https://konachan.net"),
        api_base_url: None,
        board: None,
        approx_posts: 380_000,
        is_sfw_only: false,
        icon_letter: 'K',
    },
    SiteDef {
        id: "furbooru",
        name: "Furbooru",
        engine: Engine::Philomena,
        base_url: "https://furbooru.org",
        sfw_base_url: None,
        api_base_url: None,
        board: None,
        approx_posts: 320_000,
        is_sfw_only: false,
        icon_letter: 'F',
    },
    SiteDef {
        id: "sakugabooru",
        name: "Sakugabooru",
        engine: Engine::Moebooru,
        base_url: "https://www.sakugabooru.com",
        sfw_base_url: None,
        api_base_url: None,
        board: None,
        approx_posts: 270_000,
        is_sfw_only: false,
        icon_letter: 'U',
    },
    SiteDef {
        id: "hypnohub",
        name: "Hypnohub",
        engine: Engine::Gelbooru02,
        base_url: "https://hypnohub.net",
        sfw_base_url: None,
        api_base_url: None,
        board: None,
        approx_posts: 220_000,
        is_sfw_only: false,
        icon_letter: 'H',
    },
    SiteDef {
        id: "aibooru",
        name: "AIBooru",
        engine: Engine::Danbooru,
        base_url: "https://aibooru.online",
        sfw_base_url: Some("https://safe.aibooru.online"),
        api_base_url: None,
        board: None,
        approx_posts: 150_000,
        is_sfw_only: false,
        icon_letter: 'A',
    },
    // --- Manga & Doujinshi Sites (SFW + NSFW) ---
    SiteDef {
        id: "ehentai",
        name: "E-Hentai",
        engine: Engine::EHentai,
        base_url: "https://e-hentai.org",
        sfw_base_url: None,
        api_base_url: Some("https://api.e-hentai.org"),
        board: None,
        approx_posts: 1_800_000,
        is_sfw_only: false,
        icon_letter: 'E',
    },
    SiteDef {
        id: "asmhentai",
        name: "ASMHentai",
        engine: Engine::AsmHentai,
        base_url: "https://asmhentai.com",
        sfw_base_url: None,
        api_base_url: None,
        board: None,
        approx_posts: 700_000,
        is_sfw_only: false,
        icon_letter: 'A',
    },
    SiteDef {
        id: "mangadex",
        name: "MangaDex",
        engine: Engine::MangaDex,
        base_url: "https://mangadex.org",
        sfw_base_url: None,
        api_base_url: Some("https://api.mangadex.org"),
        board: None,
        approx_posts: 120_000,
        is_sfw_only: false,
        icon_letter: 'M',
    },
    SiteDef {
        id: "weebcentral",
        name: "WeebCentral",
        engine: Engine::WeebCentral,
        base_url: "https://weebcentral.com",
        sfw_base_url: Some("https://weebcentral.com"),
        api_base_url: None,
        board: None,
        approx_posts: 45_000,
        is_sfw_only: true,
        icon_letter: 'W',
    },
    // --- 4chan boards (SFW) ---
    SiteDef {
        id: "4chan-wg",
        name: "4chan /wg/ - Wallpapers/General",
        engine: Engine::FourChan,
        base_url: "https://a.4cdn.org/wg",
        sfw_base_url: Some("https://a.4cdn.org/wg"),
        api_base_url: None,
        board: Some("wg"),
        approx_posts: 90_000,
        is_sfw_only: true,
        icon_letter: '4',
    },
    SiteDef {
        id: "4chan-wsg",
        name: "4chan /wsg/ - Worksafe GIF",
        engine: Engine::FourChan,
        base_url: "https://a.4cdn.org/wsg",
        sfw_base_url: Some("https://a.4cdn.org/wsg"),
        api_base_url: None,
        board: Some("wsg"),
        approx_posts: 85_000,
        is_sfw_only: true,
        icon_letter: '4',
    },
    SiteDef {
        id: "4chan-w",
        name: "4chan /w/ - Anime/Wallpapers",
        engine: Engine::FourChan,
        base_url: "https://a.4cdn.org/w",
        sfw_base_url: Some("https://a.4cdn.org/w"),
        api_base_url: None,
        board: Some("w"),
        approx_posts: 75_000,
        is_sfw_only: true,
        icon_letter: '4',
    },
    SiteDef {
        id: "4chan-p",
        name: "4chan /p/ - Photography",
        engine: Engine::FourChan,
        base_url: "https://a.4cdn.org/p",
        sfw_base_url: Some("https://a.4cdn.org/p"),
        api_base_url: None,
        board: Some("p"),
        approx_posts: 70_000,
        is_sfw_only: true,
        icon_letter: '4',
    },
    SiteDef {
        id: "4chan-c",
        name: "4chan /c/ - Anime/Cute",
        engine: Engine::FourChan,
        base_url: "https://a.4cdn.org/c",
        sfw_base_url: Some("https://a.4cdn.org/c"),
        api_base_url: None,
        board: Some("c"),
        approx_posts: 60_000,
        is_sfw_only: true,
        icon_letter: '4',
    },
    SiteDef {
        id: "4chan-cm",
        name: "4chan /cm/ - Cute/Male",
        engine: Engine::FourChan,
        base_url: "https://a.4cdn.org/cm",
        sfw_base_url: Some("https://a.4cdn.org/cm"),
        api_base_url: None,
        board: Some("cm"),
        approx_posts: 45_000,
        is_sfw_only: true,
        icon_letter: '4',
    },
    // --- 4chan boards (NSFW) ---
    SiteDef {
        id: "4chan-gif",
        name: "4chan /gif/ - Adult GIF",
        engine: Engine::FourChan,
        base_url: "https://a.4cdn.org/gif",
        sfw_base_url: None,
        api_base_url: None,
        board: Some("gif"),
        approx_posts: 110_000,
        is_sfw_only: false,
        icon_letter: '4',
    },
    SiteDef {
        id: "4chan-h",
        name: "4chan /h/ - Hentai",
        engine: Engine::FourChan,
        base_url: "https://a.4cdn.org/h",
        sfw_base_url: None,
        api_base_url: None,
        board: Some("h"),
        approx_posts: 100_000,
        is_sfw_only: false,
        icon_letter: '4',
    },
    SiteDef {
        id: "4chan-s",
        name: "4chan /s/ - Sexy Beautiful Women",
        engine: Engine::FourChan,
        base_url: "https://a.4cdn.org/s",
        sfw_base_url: None,
        api_base_url: None,
        board: Some("s"),
        approx_posts: 95_000,
        is_sfw_only: false,
        icon_letter: '4',
    },
    SiteDef {
        id: "4chan-aco",
        name: "4chan /aco/ - Adult Cartoons",
        engine: Engine::FourChan,
        base_url: "https://a.4cdn.org/aco",
        sfw_base_url: None,
        api_base_url: None,
        board: Some("aco"),
        approx_posts: 80_000,
        is_sfw_only: false,
        icon_letter: '4',
    },
    SiteDef {
        id: "4chan-hc",
        name: "4chan /hc/ - Hardcore",
        engine: Engine::FourChan,
        base_url: "https://a.4cdn.org/hc",
        sfw_base_url: None,
        api_base_url: None,
        board: Some("hc"),
        approx_posts: 78_000,
        is_sfw_only: false,
        icon_letter: '4',
    },
    SiteDef {
        id: "4chan-e",
        name: "4chan /e/ - Ecchi",
        engine: Engine::FourChan,
        base_url: "https://a.4cdn.org/e",
        sfw_base_url: None,
        api_base_url: None,
        board: Some("e"),
        approx_posts: 65_000,
        is_sfw_only: false,
        icon_letter: '4',
    },
    SiteDef {
        id: "4chan-d",
        name: "4chan /d/ - Hentai/Alternative",
        engine: Engine::FourChan,
        base_url: "https://a.4cdn.org/d",
        sfw_base_url: None,
        api_base_url: None,
        board: Some("d"),
        approx_posts: 62_000,
        is_sfw_only: false,
        icon_letter: '4',
    },
    SiteDef {
        id: "4chan-u",
        name: "4chan /u/ - Yuri",
        engine: Engine::FourChan,
        base_url: "https://a.4cdn.org/u",
        sfw_base_url: None,
        api_base_url: None,
        board: Some("u"),
        approx_posts: 55_000,
        is_sfw_only: false,
        icon_letter: '4',
    },
    SiteDef {
        id: "4chan-hr",
        name: "4chan /hr/ - High Resolution",
        engine: Engine::FourChan,
        base_url: "https://a.4cdn.org/hr",
        sfw_base_url: None,
        api_base_url: None,
        board: Some("hr"),
        approx_posts: 52_000,
        is_sfw_only: false,
        icon_letter: '4',
    },
    SiteDef {
        id: "4chan-y",
        name: "4chan /y/ - Yaoi",
        engine: Engine::FourChan,
        base_url: "https://a.4cdn.org/y",
        sfw_base_url: None,
        api_base_url: None,
        board: Some("y"),
        approx_posts: 48_000,
        is_sfw_only: false,
        icon_letter: '4',
    },
    SiteDef {
        id: "4chan-hm",
        name: "4chan /hm/ - Handsome Men",
        engine: Engine::FourChan,
        base_url: "https://a.4cdn.org/hm",
        sfw_base_url: None,
        api_base_url: None,
        board: Some("hm"),
        approx_posts: 42_000,
        is_sfw_only: false,
        icon_letter: '4',
    },
];

/// Look up a site by exact ID (case-insensitive), or by 4chan board alias
/// (`"4chan/w"`, `"/w/"`, or bare `"w"`).
pub fn find_site(id: &str) -> Option<&'static SiteDef> {
    let norm = id.trim().to_ascii_lowercase();
    if norm.is_empty() {
        return None;
    }

    // Exact ID match first.
    if let Some(site) = SITES.iter().find(|s| s.id == norm) {
        return Some(site);
    }

    // Common aliases (e.g. `e926` -> `e621`, `yande.re` -> `yandere`, `4chan/<board>`, `/<board>/`, `<board>`).
    match norm.as_str() {
        "e926" => return find_site("e621"),
        "yande.re" => return find_site("yandere"),
        "konachan.net" | "konachan.com" => return find_site("konachan"),
        "safebooru.donmai.us" => return find_site("safebooru-donmai"),
        "safebooru.org" => return find_site("safebooru"),
        _ => {}
    }

    let board_candidate = norm
        .strip_prefix("4chan/")
        .or_else(|| norm.strip_prefix("4chan-"))
        .unwrap_or(&norm)
        .trim_matches('/');

    SITES
        .iter()
        .find(|s| s.engine == Engine::FourChan && s.board == Some(board_candidate))
}

/// Search the site catalog by case-insensitive substring match against ID, name,
/// engine, base URL, or 4chan board slug, ordered by `approx_posts` descending.
pub fn search_sites(filter: &str) -> Vec<&'static SiteDef> {
    let q = filter.trim().to_ascii_lowercase();
    let mut matches: Vec<&'static SiteDef> = SITES
        .iter()
        .filter(|s| {
            if q.is_empty() {
                return true;
            }
            s.id.to_ascii_lowercase().contains(&q)
                || s.name.to_ascii_lowercase().contains(&q)
                || s.engine.as_str().contains(&q)
                || (s.is_manga() && ("manga".contains(&q) || "doujin".contains(&q) || "comic".contains(&q)))
                || s.base_url.to_ascii_lowercase().contains(&q)
                || s.sfw_base_url
                    .map(|u| u.to_ascii_lowercase().contains(&q))
                    .unwrap_or(false)
                || s.board
                    .map(|b| b == q || format!("/{}/", b).contains(&q))
                    .unwrap_or(false)
        })
        .collect();

    matches.sort_by(|a, b| {
        b.approx_posts
            .cmp(&a.approx_posts)
            .then_with(|| a.id.cmp(b.id))
    });
    matches
}

/// Search sites filtered to those allowed in SFW mode when `sfw_only == true`.
pub fn search_sites_for_mode(filter: &str, sfw_only: bool) -> Vec<&'static SiteDef> {
    search_sites(filter)
        .into_iter()
        .filter(|s| !sfw_only || s.allowed_in_sfw())
        .collect()
}
