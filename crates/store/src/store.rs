use crate::query::{parse_query, ParsedQuery, QueryError, PAGE_SIZE};
use crate::schema::{ensure_favourites, init_connection};
use rusqlite::{params, Connection, OptionalExtension, ToSql};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum StoreError {
    #[error("SQLite error: {0}")]
    Sql(#[from] rusqlite::Error),
    #[error("query error: {0}")]
    Query(#[from] QueryError),
    #[error("validation error: {0}")]
    Validation(String),
    #[error("not found: {0}")]
    NotFound(String),
}

pub type Result<T> = std::result::Result<T, StoreError>;

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ItemSummary {
    pub id: i64,
    pub sha256: String,
    pub path: String,
    pub kind: String,
    pub media: String,
    pub rating: String,
    pub width: i64,
    pub height: i64,
    pub duration: f64,
    pub size: i64,
    pub mtime: f64,
    pub added_at: i64,
    pub likes: i64,
    pub is_fav: bool,
    #[serde(default)]
    pub page_count: i64,
    #[serde(default)]
    pub cover_sha256: String,
    #[serde(default)]
    pub cover_path: String,
    #[serde(default)]
    pub series_id: Option<i64>,
    #[serde(default)]
    pub series_title: String,
    #[serde(default)]
    pub is_tagged: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MangaPageEntry {
    pub item_id: i64,
    pub sha256: String,
    pub path: String,
    pub width: i64,
    pub height: i64,
    pub size: i64,
    pub page_order: i64,
    pub chapter: String,
    pub is_fav: bool,
    pub likes: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MangaDetail {
    pub series: ItemSummary,
    pub title: String,
    pub last_page: i64,
    pub read_mode: String,
    pub read_dir: String,
    pub cover_offset: bool,
    pub cover_item_id: Option<i64>,
    pub pages: Vec<MangaPageEntry>,
    pub merged_tags: Vec<ItemTag>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TagCount {
    pub id: i64,
    pub name: String,
    pub category: String,
    pub count: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ItemTag {
    pub tag_id: i64,
    pub name: String,
    pub category: String,
    pub score: f64,
    pub source: String,
    pub stars: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Bookmark {
    pub id: i64,
    pub item_id: i64,
    pub t: f64,
    pub label: String,
    pub created_at: i64,
    pub auto: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LoopRange {
    pub a: f64,
    pub b: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SitePost {
    pub site: String,
    pub post: String,
    pub rating: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ItemPageLink {
    pub page: String,
    pub file: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Folder {
    pub id: i64,
    pub name: String,
    pub rule: String,
    pub count: i64,
    pub builtin: bool,
    #[serde(default)]
    pub preview_shas: Vec<String>,
    #[serde(default)]
    pub preview_paths: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SimilarPair {
    pub id: i64,
    pub a_id: i64,
    pub b_id: i64,
    pub a_sha256: String,
    pub b_sha256: String,
    pub a_path: String,
    pub b_path: String,
    pub a_width: i64,
    pub a_height: i64,
    pub b_width: i64,
    pub b_height: i64,
    #[serde(default)]
    pub a_size: i64,
    #[serde(default)]
    pub b_size: i64,
    #[serde(default)]
    pub a_kind: String,
    #[serde(default)]
    pub b_kind: String,
    pub kind: String,
    pub distance: f64,
    pub status: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SetAsideEntry {
    pub id: i64,
    pub kept_item_id: i64,
    pub orig_path: String,
    pub aside_path: String,
    pub sha256: String,
    pub reason: String,
    pub at: i64,
    #[serde(default)]
    pub kept_path: String,
    #[serde(default)]
    pub kept_sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ItemDetail {
    pub item: ItemSummary,
    pub tags: Vec<ItemTag>,
    pub folders: Vec<i64>,
    pub bookmarks: Vec<Bookmark>,
    pub loop_range: Option<LoopRange>,
    pub rotation: i64,
    pub site_posts: Vec<SitePost>,
    pub pages: Vec<ItemPageLink>,
    pub similar_count: i64,
    pub set_aside: Vec<SetAsideEntry>,
    pub curve: Option<(f64, Vec<f32>)>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FeedLibraryMatch {
    /// `"exact"` (already have same/better), `"upgrade"` (same post, feed is higher quality),
    /// or `"check"` (possible cross-site/local duplicate needing visual confirmation).
    pub status: String,
    pub item_id: i64,
    pub local_width: i64,
    pub local_height: i64,
    pub local_size: i64,
    pub local_path: String,
    pub local_sha256: String,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchResult {
    pub items: Vec<ItemSummary>,
    pub total: i64,
    pub page: usize,
    pub page_size: usize,
    pub tags: Vec<TagCount>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FeedRecord {
    pub id: i64,
    pub name: String,
    pub pos: i64,
    pub sfw: bool,
    pub sources: Vec<String>,
    pub query: String,
    pub at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SiteAccount {
    pub site: String,
    pub user: String,
    pub key: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UnreadableEntry {
    pub path: String,
    pub size: i64,
    pub mtime: f64,
    pub error: String,
}

pub struct Store {
    conn: Connection,
}

impl Store {
    pub fn open(db_path: impl AsRef<Path>) -> Result<Self> {
        if let Some(parent) = db_path.as_ref().parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let conn = Connection::open(db_path)?;
        init_connection(&conn)?;
        Ok(Self { conn })
    }

    /// Opens a concurrent read-only connection (SQLite WAL allows readers to run
    /// completely lock-free alongside bulk import writes and background AI tagging).
    pub fn open_readonly(db_path: impl AsRef<Path>) -> Result<Self> {
        let flags = rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY
            | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let conn = Connection::open_with_flags(db_path, flags)?;
        conn.pragma_update(None, "temp_store", "MEMORY")?;
        conn.pragma_update(None, "cache_size", -32768i64)?;
        conn.pragma_update(None, "busy_timeout", 10_000)?;
        conn.pragma_update(None, "query_only", "ON")?;
        Ok(Self { conn })
    }

    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory()?;
        init_connection(&conn)?;
        Ok(Self { conn })
    }

    pub fn conn(&self) -> &Connection {
        &self.conn
    }

    pub fn search(&self, query_str: &str, page: usize, page_size: Option<usize>) -> Result<SearchResult> {
        let parsed = parse_query(query_str)?;
        let limit = page_size.unwrap_or(PAGE_SIZE).clamp(1, 2000);
        let offset = page.saturating_mul(limit);

        let Some((where_sql, mut bind_vals)) = build_resolved_where_clause(&self.conn, &parsed)? else {
            return Ok(SearchResult {
                items: Vec::new(),
                total: 0,
                page,
                page_size: limit,
                tags: Vec::new(),
            });
        };

        let count_sql = format!("SELECT COUNT(*) FROM items i WHERE {where_sql}");
        let total: i64 = {
            let refs: Vec<&dyn ToSql> = bind_vals.iter().map(|b| b.as_ref()).collect();
            self.conn.query_row(&count_sql, refs.as_slice(), |r| r.get(0))?
        };
        if total == 0 {
            return Ok(SearchResult {
                items: Vec::new(),
                total: 0,
                page,
                page_size: limit,
                tags: Vec::new(),
            });
        }

        let fav_id = ensure_favourites(&self.conn)?;
        let items_sql = match parsed.order.as_str() {
            "likes" => format!(
                "SELECT i.id, i.sha256, i.path, i.kind, i.media, i.rating, i.width, i.height, i.duration, i.size, i.mtime, i.added_at,
                        COALESCE(v.likes, 0) AS likes,
                        EXISTS(SELECT 1 FROM folder_items fi WHERE fi.item_id = i.id AND fi.folder_id = ?) AS is_fav,
                        (EXISTS(SELECT 1 FROM item_tags it WHERE it.item_id = i.id AND it.source != 'manual')
                         OR EXISTS(SELECT 1 FROM emb e WHERE e.item_id = i.id)) AS is_tagged
                 FROM items i
                 LEFT JOIN (SELECT item_id, SUM(value) AS likes FROM votes GROUP BY item_id) v ON v.item_id = i.id
                 WHERE {where_sql}
                 ORDER BY COALESCE(v.likes, 0) DESC, i.added_at DESC, i.id DESC
                 LIMIT ? OFFSET ?"
            ),
            "score" => format!(
                "SELECT i.id, i.sha256, i.path, i.kind, i.media, i.rating, i.width, i.height, i.duration, i.size, i.mtime, i.added_at,
                        (SELECT COALESCE(SUM(v.value),0) FROM votes v WHERE v.item_id = i.id) AS likes,
                        EXISTS(SELECT 1 FROM folder_items fi WHERE fi.item_id = i.id AND fi.folder_id = ?) AS is_fav,
                        (EXISTS(SELECT 1 FROM item_tags it WHERE it.item_id = i.id AND it.source != 'manual')
                         OR EXISTS(SELECT 1 FROM emb e WHERE e.item_id = i.id)) AS is_tagged
                 FROM items i
                 LEFT JOIN (SELECT item_id, MAX(score) AS max_sc FROM item_tags GROUP BY item_id) ms ON ms.item_id = i.id
                 WHERE {where_sql}
                 ORDER BY COALESCE(ms.max_sc, 0.0) DESC, i.added_at DESC, i.id DESC
                 LIMIT ? OFFSET ?"
            ),
            _ => format!(
                "SELECT i.id, i.sha256, i.path, i.kind, i.media, i.rating, i.width, i.height, i.duration, i.size, i.mtime, i.added_at,
                        (SELECT COALESCE(SUM(v.value),0) FROM votes v WHERE v.item_id = i.id) AS likes,
                        EXISTS(SELECT 1 FROM folder_items fi WHERE fi.item_id = i.id AND fi.folder_id = ?) AS is_fav,
                        (EXISTS(SELECT 1 FROM item_tags it WHERE it.item_id = i.id AND it.source != 'manual')
                         OR EXISTS(SELECT 1 FROM emb e WHERE e.item_id = i.id)) AS is_tagged
                 FROM items i
                 WHERE {where_sql}
                 ORDER BY i.added_at DESC, i.id DESC
                 LIMIT ? OFFSET ?"
            ),
        };

        let mut full_binds: Vec<Box<dyn ToSql>> = Vec::with_capacity(bind_vals.len() + 3);
        full_binds.push(Box::new(fav_id));
        for v in bind_vals.drain(..) {
            full_binds.push(v);
        }
        full_binds.push(Box::new(limit as i64));
        full_binds.push(Box::new(offset as i64));

        let refs: Vec<&dyn ToSql> = full_binds.iter().map(|b| b.as_ref()).collect();
        let mut stmt = self.conn.prepare(&items_sql)?;
        let mut items = stmt
            .query_map(refs.as_slice(), |r| {
                Ok(ItemSummary {
                    id: r.get(0)?,
                    sha256: r.get(1)?,
                    path: r.get(2)?,
                    kind: r.get(3)?,
                    media: r.get(4)?,
                    rating: r.get(5)?,
                    width: r.get(6)?,
                    height: r.get(7)?,
                    duration: r.get(8)?,
                    size: r.get(9)?,
                    mtime: r.get(10)?,
                    added_at: r.get(11)?,
                    likes: r.get(12)?,
                    is_fav: r.get::<_, i64>(13)? != 0,
                    page_count: 0,
                    cover_sha256: String::new(),
                    cover_path: String::new(),
                    series_id: None,
                    series_title: String::new(),
                    is_tagged: r.get::<_, i64>(14)? != 0,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        self.enrich_manga_summaries(&mut items)?;

        // Sidebar tag counts over matching items (top 80).
        // Fast path: when no filters are active, use indexed `tags.count` directly (O(1) via idx_tags_count).
        let is_unfiltered = parsed.rating.is_none()
            && parsed.media.is_none()
            && parsed.kind.is_none()
            && parsed.include_tags.is_empty()
            && parsed.exclude_tags.is_empty()
            && parsed.include_folders.is_empty()
            && parsed.exclude_folders.is_empty();

        let tags = if is_unfiltered {
            let mut tstmt = self.conn.prepare(
                "SELECT id, name, category, count FROM tags WHERE count > 0 ORDER BY count DESC, name ASC LIMIT 80",
            )?;
            let rows = tstmt
                .query_map([], |r| {
                    Ok(TagCount {
                        id: r.get(0)?,
                        name: r.get(1)?,
                        category: r.get(2)?,
                        count: r.get(3)?,
                    })
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            rows
        } else {
            let (where_sql2, tag_binds) =
                build_resolved_where_clause(&self.conn, &parsed)?.unwrap();
            // Cap tag aggregation sample to 1,000 most recent matches when a broad filter hits thousands of items
            let sample_clause = if total > 1200 {
                "ORDER BY i.added_at DESC, i.id DESC LIMIT 1000"
            } else {
                ""
            };
            let tag_sql = format!(
                "WITH matched AS MATERIALIZED (SELECT i.id FROM items i WHERE {where_sql2} {sample_clause})
                 SELECT t.id, t.name, t.category, COUNT(*) AS cnt
                 FROM matched m
                 JOIN item_tags it ON it.item_id = m.id
                 JOIN tags t ON t.id = it.tag_id
                 GROUP BY t.id
                 ORDER BY cnt DESC, t.name ASC
                 LIMIT 80"
            );
            let tag_refs: Vec<&dyn ToSql> = tag_binds.iter().map(|b| b.as_ref()).collect();
            let mut tstmt = self.conn.prepare(&tag_sql)?;
            let rows = tstmt
                .query_map(tag_refs.as_slice(), |r| {
                    Ok(TagCount {
                        id: r.get(0)?,
                        name: r.get(1)?,
                        category: r.get(2)?,
                        count: r.get(3)?,
                    })
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            rows
        };

        Ok(SearchResult {
            items,
            total,
            page,
            page_size: limit,
            tags,
        })
    }

    /// Returns the 0-based position of `item_id` within the current search query & sort order,
    /// or `None` if the item no longer matches the query. Used for item-anchored scroll restoration
    /// that stays locked onto the user's item even when new files are imported at the top.
    pub fn find_item_rank(&self, query_str: &str, item_id: i64) -> Result<Option<usize>> {
        let parsed = parse_query(query_str)?;
        let Some((where_sql, bind_vals)) = build_resolved_where_clause(&self.conn, &parsed)? else {
            return Ok(None);
        };

        // Fast O(log N) path for default newest-added ordering (`ORDER BY added_at DESC, id DESC`).
        if parsed.order != "likes" && parsed.order != "score" {
            let check_sql = format!(
                "SELECT i.added_at FROM items i WHERE i.id = ? AND ({where_sql}) LIMIT 1"
            );
            let mut check_binds: Vec<Box<dyn ToSql>> = Vec::with_capacity(bind_vals.len() + 1);
            check_binds.push(Box::new(item_id));
            for b in &bind_vals {
                // Re-run via second build below for rank binds cleanly
                let _ = b;
            }
            let (where_sql_chk, mut chk_binds) =
                build_resolved_where_clause(&self.conn, &parsed)?.unwrap();
            let mut all_chk: Vec<Box<dyn ToSql>> = Vec::with_capacity(chk_binds.len() + 1);
            all_chk.push(Box::new(item_id));
            all_chk.append(&mut chk_binds);
            let chk_refs: Vec<&dyn ToSql> = all_chk.iter().map(|b| b.as_ref()).collect();
            let added_at_opt: Option<i64> = self
                .conn
                .query_row(
                    &format!("SELECT i.added_at FROM items i WHERE i.id = ? AND ({where_sql_chk}) LIMIT 1"),
                    chk_refs.as_slice(),
                    |r| r.get(0),
                )
                .optional()?;
            let Some(anchor_added) = added_at_opt else {
                return Ok(None);
            };
            let _ = check_sql;
            let mut rank_binds = bind_vals;
            rank_binds.push(Box::new(anchor_added));
            rank_binds.push(Box::new(anchor_added));
            rank_binds.push(Box::new(item_id));
            let rank_refs: Vec<&dyn ToSql> = rank_binds.iter().map(|b| b.as_ref()).collect();
            let rank_sql = format!(
                "SELECT COUNT(*) FROM items i WHERE ({where_sql}) AND (i.added_at > ? OR (i.added_at = ? AND i.id > ?))"
            );
            let rank: i64 = self.conn.query_row(&rank_sql, rank_refs.as_slice(), |r| r.get(0))?;
            return Ok(Some(rank.max(0) as usize));
        }

        // Likes / score order: scan ordered IDs (capped at 5,000 for instant response)
        let id_sql = if parsed.order == "likes" {
            format!(
                "SELECT i.id FROM items i
                 LEFT JOIN (SELECT item_id, SUM(value) AS likes FROM votes GROUP BY item_id) v ON v.item_id = i.id
                 WHERE {where_sql}
                 ORDER BY COALESCE(v.likes, 0) DESC, i.added_at DESC, i.id DESC
                 LIMIT 5000"
            )
        } else {
            format!(
                "SELECT i.id FROM items i
                 LEFT JOIN (SELECT item_id, MAX(score) AS max_sc FROM item_tags GROUP BY item_id) ms ON ms.item_id = i.id
                 WHERE {where_sql}
                 ORDER BY COALESCE(ms.max_sc, 0.0) DESC, i.added_at DESC, i.id DESC
                 LIMIT 5000"
            )
        };
        let refs: Vec<&dyn ToSql> = bind_vals.iter().map(|b| b.as_ref()).collect();
        let mut stmt = self.conn.prepare(&id_sql)?;
        let mut rows = stmt.query(refs.as_slice())?;
        let mut idx = 0usize;
        while let Some(row) = rows.next()? {
            if row.get::<_, i64>(0)? == item_id {
                return Ok(Some(idx));
            }
            idx += 1;
        }
        Ok(None)
    }

    pub fn get_item_detail(&self, item_id: i64) -> Result<ItemDetail> {
        let fav_id = ensure_favourites(&self.conn)?;
        let mut item = self
            .conn
            .query_row(
                "SELECT i.id, i.sha256, i.path, i.kind, i.media, i.rating, i.width, i.height, i.duration, i.size, i.mtime, i.added_at,
                        (SELECT COALESCE(SUM(v.value),0) FROM votes v WHERE v.item_id = i.id) AS likes,
                        EXISTS(SELECT 1 FROM folder_items fi WHERE fi.item_id = i.id AND fi.folder_id = ?2) AS is_fav,
                        (EXISTS(SELECT 1 FROM item_tags it WHERE it.item_id = i.id AND it.source != 'manual')
                         OR EXISTS(SELECT 1 FROM emb e WHERE e.item_id = i.id)) AS is_tagged
                 FROM items i WHERE i.id = ?1",
                params![item_id, fav_id],
                |r| {
                    Ok(ItemSummary {
                        id: r.get(0)?,
                        sha256: r.get(1)?,
                        path: r.get(2)?,
                        kind: r.get(3)?,
                        media: r.get(4)?,
                        rating: r.get(5)?,
                        width: r.get(6)?,
                        height: r.get(7)?,
                        duration: r.get(8)?,
                        size: r.get(9)?,
                        mtime: r.get(10)?,
                        added_at: r.get(11)?,
                        likes: r.get(12)?,
                        is_fav: r.get::<_, i64>(13)? != 0,
                        page_count: 0,
                        cover_sha256: String::new(),
                        cover_path: String::new(),
                        series_id: None,
                        series_title: String::new(),
                        is_tagged: r.get::<_, i64>(14)? != 0,
                    })
                },
            )
            .optional()?
            .ok_or_else(|| StoreError::NotFound(format!("item {item_id}")))?;
        let mut single = vec![item];
        self.enrich_manga_summaries(&mut single)?;
        item = single.remove(0);

        let mut tstmt = self.conn.prepare(
            "SELECT t.id, t.name, t.category, it.score, it.source, COALESCE(e.level, 0)
             FROM item_tags it
             JOIN tags t ON t.id = it.tag_id
             LEFT JOIN emphasis e ON e.item_id = it.item_id AND e.tag_id = it.tag_id
             WHERE it.item_id = ?1
             ORDER BY COALESCE(e.level,0) DESC, t.category ASC, it.score DESC, t.name ASC",
        )?;
        let tags = tstmt
            .query_map([item_id], |r| {
                Ok(ItemTag {
                    tag_id: r.get(0)?,
                    name: r.get(1)?,
                    category: r.get(2)?,
                    score: r.get(3)?,
                    source: r.get(4)?,
                    stars: r.get(5)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;

        let mut fstmt = self
            .conn
            .prepare("SELECT folder_id FROM folder_items WHERE item_id = ?1")?;
        let folders = fstmt
            .query_map([item_id], |r| r.get(0))?
            .collect::<rusqlite::Result<Vec<i64>>>()?;

        let mut bstmt = self.conn.prepare(
            "SELECT id, item_id, t, label, created_at, auto FROM bookmarks WHERE item_id = ?1 ORDER BY t ASC",
        )?;
        let bookmarks = bstmt
            .query_map([item_id], |r| {
                Ok(Bookmark {
                    id: r.get(0)?,
                    item_id: r.get(1)?,
                    t: r.get(2)?,
                    label: r.get(3)?,
                    created_at: r.get(4)?,
                    auto: r.get::<_, i64>(5)? != 0,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;

        let loop_range = self
            .conn
            .query_row(
                "SELECT a, b FROM loops WHERE item_id = ?1",
                [item_id],
                |r| Ok(LoopRange { a: r.get(0)?, b: r.get(1)? }),
            )
            .optional()?;

        let rotation: i64 = self
            .conn
            .query_row("SELECT deg FROM rotation WHERE item_id = ?1", [item_id], |r| r.get(0))
            .optional()?
            .unwrap_or(0);

        let mut sp_stmt = self.conn.prepare(
            "SELECT site, post, rating FROM site_posts WHERE sha256 = ?1 ORDER BY at DESC",
        )?;
        let site_posts = sp_stmt
            .query_map([&item.sha256], |r| {
                Ok(SitePost {
                    site: r.get(0)?,
                    post: r.get(1)?,
                    rating: r.get(2)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;

        let mut ip_stmt = self
            .conn
            .prepare("SELECT page, file FROM item_pages WHERE sha256 = ?1 ORDER BY at DESC")?;
        let pages = ip_stmt
            .query_map([&item.sha256], |r| {
                Ok(ItemPageLink {
                    page: r.get(0)?,
                    file: r.get(1)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;

        let similar_count: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM similar WHERE status = 'open' AND (a_id = ?1 OR b_id = ?1)",
            [item_id],
            |r| r.get(0),
        )?;

        let mut sa_stmt = self.conn.prepare(
            "SELECT sa.id, sa.kept_item_id, sa.orig_path, sa.aside_path, sa.sha256, sa.reason, sa.at,
                    COALESCE(k.path, ''), COALESCE(k.sha256, '')
             FROM set_aside sa
             LEFT JOIN items k ON k.id = sa.kept_item_id
             WHERE sa.kept_item_id = ?1",
        )?;
        let set_aside = sa_stmt
            .query_map([item_id], |r| {
                Ok(SetAsideEntry {
                    id: r.get(0)?,
                    kept_item_id: r.get(1)?,
                    orig_path: r.get(2)?,
                    aside_path: r.get(3)?,
                    sha256: r.get(4)?,
                    reason: r.get(5)?,
                    at: r.get(6)?,
                    kept_path: r.get(7)?,
                    kept_sha256: r.get(8)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;

        let curve = self
            .conn
            .query_row(
                "SELECT sample_dt, data FROM curves WHERE item_id = ?1",
                [item_id],
                |r| {
                    let dt: f64 = r.get(0)?;
                    let blob: Vec<u8> = r.get(1)?;
                    Ok((dt, decode_f16_le(&blob)))
                },
            )
            .optional()?;

        Ok(ItemDetail {
            item,
            tags,
            folders,
            bookmarks,
            loop_range,
            rotation,
            site_posts,
            pages,
            similar_count,
            set_aside,
            curve,
        })
    }

    pub fn add_manual_tag(&self, item_id: i64, raw_tag: &str, category: &str) -> Result<()> {
        let tag = raw_tag.trim().to_ascii_lowercase().replace(' ', "_");
        if tag.is_empty() || tag.len() > 100 {
            return Err(StoreError::Validation(
                "tag must be 1..=100 characters".into(),
            ));
        }
        let cat = match category {
            "character" | "copyright" | "artist" => category,
            _ => "general",
        };
        self.conn.execute(
            "INSERT OR IGNORE INTO tags (name, category, count) VALUES (?1, ?2, 0)",
            params![&tag, cat],
        )?;
        let tag_id: i64 =
            self.conn
                .query_row("SELECT id FROM tags WHERE name = ?1", [&tag], |r| r.get(0))?;
        self.conn.execute(
            "DELETE FROM tag_removed WHERE item_id = ?1 AND tag_name = ?2",
            params![item_id, &tag],
        )?;
        self.conn.execute(
            "INSERT INTO item_tags (item_id, tag_id, score, source) VALUES (?1, ?2, 1.0, 'manual')
             ON CONFLICT(item_id, tag_id) DO UPDATE SET score = 1.0, source = 'manual'",
            params![item_id, tag_id],
        )?;
        self.refresh_tag_count(tag_id)?;
        self.apply_folder_rules_for_item(item_id)?;
        let _ = self.sync_parent_manga_for_page(item_id);
        Ok(())
    }

    /// Applies one or more manual pre-tags to a batch of newly imported items in a single pass,
    /// refreshing each tag's count once and evaluating smart folder rules per item.
    pub fn add_manual_tags_batch(&self, item_ids: &[i64], tags: &[(String, String)]) -> Result<()> {
        if item_ids.is_empty() || tags.is_empty() {
            return Ok(());
        }
        let mut resolved: Vec<(String, i64)> = Vec::with_capacity(tags.len());
        for (raw_tag, raw_cat) in tags {
            let tag = raw_tag.trim().to_ascii_lowercase().replace(' ', "_");
            if tag.is_empty() || tag.len() > 100 {
                continue;
            }
            if resolved.iter().any(|(existing, _)| existing == &tag) {
                continue;
            }
            let cat = match raw_cat.as_str() {
                "character" | "copyright" | "artist" => raw_cat.as_str(),
                _ => "general",
            };
            self.conn.execute(
                "INSERT OR IGNORE INTO tags (name, category, count) VALUES (?1, ?2, 0)",
                params![&tag, cat],
            )?;
            if cat != "general" {
                let _ = self.conn.execute(
                    "UPDATE tags SET category = ?1 WHERE name = ?2 AND category = 'general'",
                    params![cat, &tag],
                );
            }
            let tag_id: i64 =
                self.conn
                    .query_row("SELECT id FROM tags WHERE name = ?1", [&tag], |r| r.get(0))?;
            resolved.push((tag, tag_id));
        }
        if resolved.is_empty() {
            return Ok(());
        }
        for &item_id in item_ids {
            for (tag, tag_id) in &resolved {
                self.conn.execute(
                    "DELETE FROM tag_removed WHERE item_id = ?1 AND tag_name = ?2",
                    params![item_id, tag],
                )?;
                self.conn.execute(
                    "INSERT INTO item_tags (item_id, tag_id, score, source) VALUES (?1, ?2, 1.0, 'manual')
                     ON CONFLICT(item_id, tag_id) DO UPDATE SET score = 1.0, source = 'manual'",
                    params![item_id, tag_id],
                )?;
            }
            let _ = self.apply_folder_rules_for_item(item_id);
        }
        for (_, tag_id) in &resolved {
            let _ = self.refresh_tag_count(*tag_id);
        }
        Ok(())
    }

    /// Returns existing tags matching `prefix` (ordered by count desc) for fast autocomplete.
    pub fn list_matching_tags(&self, prefix: &str, limit: usize) -> Result<Vec<TagCount>> {
        let clean = prefix.trim().to_ascii_lowercase().replace(' ', "_");
        let lim = limit.clamp(1, 50) as i64;
        if clean.is_empty() {
            let mut stmt = self.conn.prepare(
                "SELECT id, name, category, count FROM tags WHERE count > 0 ORDER BY count DESC, name ASC LIMIT ?1",
            )?;
            let rows = stmt
                .query_map([lim], |r| {
                    Ok(TagCount {
                        id: r.get(0)?,
                        name: r.get(1)?,
                        category: r.get(2)?,
                        count: r.get(3)?,
                    })
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            return Ok(rows);
        }
        let like_pat = format!(
            "%{}%",
            clean
                .replace('\\', "\\\\")
                .replace('%', "\\%")
                .replace('_', "\\_")
        );
        let prefix_pat = format!(
            "{}%",
            clean
                .replace('\\', "\\\\")
                .replace('%', "\\%")
                .replace('_', "\\_")
        );
        let mut stmt = self.conn.prepare(
            "SELECT id, name, category, count FROM tags
             WHERE name LIKE ?1 ESCAPE '\\'
             ORDER BY CASE WHEN name LIKE ?2 ESCAPE '\\' THEN 0 ELSE 1 END, count DESC, name ASC
             LIMIT ?3",
        )?;
        let rows = stmt
            .query_map(params![like_pat, prefix_pat, lim], |r| {
                Ok(TagCount {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    category: r.get(2)?,
                    count: r.get(3)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// Loads all indexed item SHA-256 hashes in one fast query so bulk imports avoid per-file DB hits.
    pub fn list_all_sha256(&self) -> Result<std::collections::HashSet<String>> {
        let mut out = std::collections::HashSet::new();
        let mut stmt = self.conn.prepare("SELECT sha256 FROM items")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        for r in rows.flatten() {
            out.insert(r);
        }
        Ok(out)
    }

    pub fn remove_tag(&self, item_id: i64, tag_name: &str) -> Result<()> {
        let tag = tag_name.trim().to_ascii_lowercase();
        let tag_id: Option<i64> = self
            .conn
            .query_row("SELECT id FROM tags WHERE name = ?1", [&tag], |r| r.get(0))
            .optional()?;
        if let Some(tid) = tag_id {
            self.conn.execute(
                "DELETE FROM item_tags WHERE item_id = ?1 AND tag_id = ?2",
                params![item_id, tid],
            )?;
            self.conn.execute(
                "DELETE FROM emphasis WHERE item_id = ?1 AND tag_id = ?2",
                params![item_id, tid],
            )?;
            self.refresh_tag_count(tid)?;
        }
        self.conn.execute(
            "INSERT OR IGNORE INTO tag_removed (item_id, tag_name) VALUES (?1, ?2)",
            params![item_id, &tag],
        )?;
        let _ = self.sync_parent_manga_for_page(item_id);
        Ok(())
    }

    /// Removes all tags (AI and manual) from an individual item and updates tag counts.
    pub fn clear_item_tags(&self, item_id: i64) -> Result<usize> {
        self.conn.execute(
            "UPDATE tags SET count = MAX(0, count - 1)
             WHERE id IN (SELECT tag_id FROM item_tags WHERE item_id = ?1)",
            [item_id],
        )?;
        let cleared = self
            .conn
            .execute("DELETE FROM item_tags WHERE item_id = ?1", [item_id])?;
        self.conn
            .execute("DELETE FROM emphasis WHERE item_id = ?1", [item_id])?;
        self.conn
            .execute("DELETE FROM tag_removed WHERE item_id = ?1", [item_id])?;
        let _ = self.sync_parent_manga_for_page(item_id);
        Ok(cleared)
    }

    /// Removes auto-generated chapters, suppressed chapter guards, and activity curve for an item
    /// while preserving any manual bookmarks added by the user.
    pub fn clear_item_chapters(&self, item_id: i64) -> Result<usize> {
        let cleared = self.conn.execute(
            "DELETE FROM bookmarks WHERE item_id = ?1 AND auto = 1",
            [item_id],
        )?;
        self.conn
            .execute("DELETE FROM bookmark_gone WHERE item_id = ?1", [item_id])?;
        self.conn
            .execute("DELETE FROM curves WHERE item_id = ?1", [item_id])?;
        Ok(cleared)
    }

    /// Updates an existing item's file metadata after a clip trim/edit and clears all derived
    /// tags, frames, chapters, hashes, and embeddings so the AI Tagger cleanly retags it
    /// while preserving the item ID, folders (including Favourites), and vote count.
    pub fn reset_item_after_clip_edit(
        &self,
        item_id: i64,
        new_sha256: &str,
        new_path: &str,
        width: i64,
        height: i64,
        duration: f64,
        size: i64,
        mtime: f64,
    ) -> Result<()> {
        let _ = self.clear_item_tags(item_id);
        let _ = self.clear_item_chapters(item_id);
        let _ = self
            .conn
            .execute("DELETE FROM bookmarks WHERE item_id = ?1", [item_id]);
        let _ = self
            .conn
            .execute("DELETE FROM loops WHERE item_id = ?1", [item_id]);
        let _ = self
            .conn
            .execute("DELETE FROM frames WHERE item_id = ?1", [item_id]);
        let _ = self
            .conn
            .execute("DELETE FROM timelines WHERE item_id = ?1", [item_id]);
        let _ = self
            .conn
            .execute("DELETE FROM phash WHERE item_id = ?1", [item_id]);
        let _ = self
            .conn
            .execute("DELETE FROM vhash WHERE item_id = ?1", [item_id]);
        let _ = self
            .conn
            .execute("DELETE FROM vdense WHERE item_id = ?1", [item_id]);
        let _ = self
            .conn
            .execute("DELETE FROM emb WHERE item_id = ?1", [item_id]);
        let _ = self.conn.execute(
            "DELETE FROM similar WHERE a_id = ?1 OR b_id = ?1",
            [item_id],
        );
        self.conn.execute(
            "UPDATE items SET sha256 = ?1, path = ?2, width = ?3, height = ?4, duration = ?5, size = ?6, mtime = ?7
             WHERE id = ?8",
            rusqlite::params![new_sha256, new_path, width, height, duration, size, mtime, item_id],
        )?;
        Ok(())
    }

    pub fn set_emphasis(&self, item_id: i64, tag_id: i64, level: i64) -> Result<()> {
        if !(0..=3).contains(&level) {
            return Err(StoreError::Validation("stars must be 0..=3".into()));
        }
        if level == 0 {
            self.conn.execute(
                "DELETE FROM emphasis WHERE item_id = ?1 AND tag_id = ?2",
                params![item_id, tag_id],
            )?;
        } else {
            self.conn.execute(
                "INSERT INTO emphasis (item_id, tag_id, level) VALUES (?1, ?2, ?3)
                 ON CONFLICT(item_id, tag_id) DO UPDATE SET level = excluded.level",
                params![item_id, tag_id, level],
            )?;
        }
        Ok(())
    }

    pub fn record_vote(&self, item_id: i64, view_id: &str, value: i64, query: &str) -> Result<i64> {
        if view_id.trim().is_empty() {
            return Err(StoreError::Validation("view id required".into()));
        }
        self.conn.execute(
            "INSERT OR IGNORE INTO votes (item_id, view, value, query, at) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![item_id, view_id, value.clamp(-1, 1), query, now_unix()],
        )?;
        let likes: i64 = self.conn.query_row(
            "SELECT COALESCE(SUM(value), 0) FROM votes WHERE item_id = ?1",
            [item_id],
            |r| r.get(0),
        )?;
        Ok(likes)
    }

    pub fn add_bookmark(&self, item_id: i64, t: f64, label: &str, auto: bool) -> Result<i64> {
        let lbl = label.trim();
        if lbl.is_empty() || lbl.len() > 100 {
            return Err(StoreError::Validation("bookmark label must be 1..=100 chars".into()));
        }
        self.conn.execute(
            "INSERT INTO bookmarks (item_id, t, label, created_at, auto) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![item_id, t.max(0.0), lbl, now_unix(), if auto { 1 } else { 0 }],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    pub fn delete_bookmark(&self, bookmark_id: i64) -> Result<()> {
        let info: Option<(i64, f64, i64)> = self
            .conn
            .query_row(
                "SELECT item_id, t, auto FROM bookmarks WHERE id = ?1",
                [bookmark_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        if let Some((item_id, t, auto)) = info {
            self.conn
                .execute("DELETE FROM bookmarks WHERE id = ?1", [bookmark_id])?;
            if auto != 0 {
                self.conn.execute(
                    "INSERT OR IGNORE INTO bookmark_gone (item_id, t) VALUES (?1, ?2)",
                    params![item_id, t],
                )?;
            }
        }
        Ok(())
    }

    pub fn set_loop(&self, item_id: i64, a: f64, b: f64) -> Result<()> {
        if b <= a || a < 0.0 {
            return Err(StoreError::Validation("loop requires 0 <= a < b".into()));
        }
        self.conn.execute(
            "INSERT INTO loops (item_id, a, b) VALUES (?1, ?2, ?3)
             ON CONFLICT(item_id) DO UPDATE SET a = excluded.a, b = excluded.b",
            params![item_id, a, b],
        )?;
        Ok(())
    }

    pub fn clear_loop(&self, item_id: i64) -> Result<()> {
        self.conn
            .execute("DELETE FROM loops WHERE item_id = ?1", [item_id])?;
        Ok(())
    }

    pub fn get_items_summary(&self, ids: &[i64]) -> Result<Vec<ItemSummary>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let fav_id = ensure_favourites(&self.conn)?;
        let placeholders = vec!["?"; ids.len()].join(",");
        let sql = format!(
            "SELECT i.id, i.sha256, i.path, i.kind, i.media, i.rating, i.width, i.height, i.duration, i.size, i.mtime, i.added_at,
                    (SELECT COALESCE(SUM(v.value),0) FROM votes v WHERE v.item_id = i.id) AS likes,
                    EXISTS(SELECT 1 FROM folder_items fi WHERE fi.item_id = i.id AND fi.folder_id = ?) AS is_fav,
                    (EXISTS(SELECT 1 FROM item_tags it WHERE it.item_id = i.id AND it.source != 'manual')
                     OR EXISTS(SELECT 1 FROM emb e WHERE e.item_id = i.id)) AS is_tagged
             FROM items i WHERE i.id IN ({placeholders})"
        );
        let mut binds: Vec<Box<dyn ToSql>> = Vec::with_capacity(ids.len() + 1);
        binds.push(Box::new(fav_id));
        for &id in ids {
            binds.push(Box::new(id));
        }
        let refs: Vec<&dyn ToSql> = binds.iter().map(|b| b.as_ref()).collect();
        let mut stmt = self.conn.prepare(&sql)?;
        let mut by_id = std::collections::HashMap::new();
        for row in stmt.query_map(refs.as_slice(), |r| {
            Ok(ItemSummary {
                id: r.get(0)?,
                sha256: r.get(1)?,
                path: r.get(2)?,
                kind: r.get(3)?,
                media: r.get(4)?,
                rating: r.get(5)?,
                width: r.get(6)?,
                height: r.get(7)?,
                duration: r.get(8)?,
                size: r.get(9)?,
                mtime: r.get(10)?,
                added_at: r.get(11)?,
                likes: r.get(12)?,
                is_fav: r.get::<_, i64>(13)? != 0,
                page_count: 0,
                cover_sha256: String::new(),
                cover_path: String::new(),
                series_id: None,
                series_title: String::new(),
                is_tagged: r.get::<_, i64>(14)? != 0,
            })
        })? {
            let item = row?;
            by_id.insert(item.id, item);
        }
        let mut ordered: Vec<ItemSummary> = ids.iter().filter_map(|id| by_id.remove(id)).collect();
        self.enrich_manga_summaries(&mut ordered)?;
        Ok(ordered)
    }

    pub fn set_item_meta(&self, item_id: i64, rating: Option<&str>, media: Option<&str>) -> Result<()> {
        if let Some(r) = rating {
            let norm = match r.trim().to_ascii_lowercase().as_str() {
                "g" | "general" | "safe" => "general",
                "s" | "sensitive" => "sensitive",
                "q" | "questionable" => "questionable",
                "e" | "explicit" => "explicit",
                other => return Err(StoreError::Validation(format!("invalid rating: {other}"))),
            };
            self.conn.execute("UPDATE items SET rating = ?1 WHERE id = ?2", params![norm, item_id])?;
        }
        if let Some(m) = media {
            let norm = match m.trim().to_ascii_lowercase().as_str() {
                "2d" => "2d",
                "3d" => "3d",
                "photo" => "photo",
                other => return Err(StoreError::Validation(format!("invalid media style: {other}"))),
            };
            self.conn.execute("UPDATE items SET media = ?1 WHERE id = ?2", params![norm, item_id])?;
        }
        self.apply_folder_rules_for_item(item_id)?;
        let _ = self.sync_parent_manga_for_page(item_id);
        Ok(())
    }

    pub fn count_items(&self) -> Result<usize> {
        let c: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM items WHERE id NOT IN (SELECT page_item_id FROM manga_pages)",
            [],
            |r| r.get(0),
        )?;
        Ok(c.max(0) as usize)
    }

    pub fn count_set_aside(&self) -> Result<usize> {
        let c: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM set_aside", [], |r| r.get(0))?;
        Ok(c.max(0) as usize)
    }

    pub fn has_sha256(&self, sha256: &str) -> Result<bool> {
        let c: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM items WHERE sha256 = ?1",
            [sha256],
            |r| r.get(0),
        )?;
        Ok(c > 0)
    }

    pub fn count_open_similar(&self) -> Result<i64> {
        Ok(self.conn.query_row("SELECT COUNT(*) FROM similar WHERE status = 'open'", [], |r| r.get(0))?)
    }

    pub fn list_all_set_aside(&self) -> Result<Vec<SetAsideEntry>> {
        let mut stmt = self.conn.prepare(
            "SELECT sa.id, sa.kept_item_id, sa.orig_path, sa.aside_path, sa.sha256, sa.reason, sa.at,
                    COALESCE(k.path, ''), COALESCE(k.sha256, '')
             FROM set_aside sa
             LEFT JOIN items k ON k.id = sa.kept_item_id
             ORDER BY sa.at DESC, sa.id DESC",
        )?;
        let out = stmt
            .query_map([], |r| {
                Ok(SetAsideEntry {
                    id: r.get(0)?,
                    kept_item_id: r.get(1)?,
                    orig_path: r.get(2)?,
                    aside_path: r.get(3)?,
                    sha256: r.get(4)?,
                    reason: r.get(5)?,
                    at: r.get(6)?,
                    kept_path: r.get(7)?,
                    kept_sha256: r.get(8)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(out)
    }

    pub fn set_rotation(&self, item_id: i64, deg: i64) -> Result<()> {
        let norm = ((deg % 360) + 360) % 360;
        let snapped = (norm / 90) * 90;
        self.conn.execute(
            "INSERT INTO rotation (item_id, deg) VALUES (?1, ?2)
             ON CONFLICT(item_id) DO UPDATE SET deg = excluded.deg",
            params![item_id, snapped],
        )?;
        Ok(())
    }

    // ---- Folders ----

    pub fn list_folders(&self) -> Result<Vec<Folder>> {
        let fav_id = ensure_favourites(&self.conn)?;
        let mut stmt = self.conn.prepare(
            "SELECT f.id, f.name, f.rule, (SELECT COUNT(*) FROM folder_items fi WHERE fi.folder_id = f.id)
             FROM folders f
             ORDER BY CASE WHEN f.id = ?1 THEN 0 ELSE 1 END, lower(f.name) ASC",
        )?;
        let mut out = stmt
            .query_map([fav_id], |r| {
                let id: i64 = r.get(0)?;
                Ok(Folder {
                    id,
                    name: r.get(1)?,
                    rule: r.get(2)?,
                    count: r.get(3)?,
                    builtin: id == fav_id,
                    preview_shas: Vec::new(),
                    preview_paths: Vec::new(),
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut prev_stmt = self.conn.prepare(
            "SELECT COALESCE(cp.sha256, fp.sha256, i.sha256), COALESCE(cp.path, fp.path, i.path)
             FROM folder_items fi
             JOIN items i ON i.id = fi.item_id
             LEFT JOIN manga_meta mm ON mm.series_id = i.id
             LEFT JOIN items cp ON cp.id = mm.cover_item_id
             LEFT JOIN items fp ON fp.id = (
                 SELECT mp.page_item_id FROM manga_pages mp
                 WHERE mp.series_id = i.id
                 ORDER BY mp.page_order ASC LIMIT 1
             )
             WHERE fi.folder_id = ?1
             ORDER BY fi.added_at DESC, i.id DESC
             LIMIT 4",
        )?;
        for fl in &mut out {
            let pairs: Vec<(String, String)> = prev_stmt
                .query_map([fl.id], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            fl.preview_shas = pairs.iter().map(|(s, _)| s.clone()).collect();
            fl.preview_paths = pairs.into_iter().map(|(_, p)| p).collect();
        }
        Ok(out)
    }

    pub fn create_folder(&self, name: &str, rule: &str) -> Result<i64> {
        let n = name.trim();
        if n.is_empty() || n.len() > 64 {
            return Err(StoreError::Validation("folder name must be 1..=64 chars".into()));
        }
        if n.contains('"') {
            return Err(StoreError::Validation("folder name cannot contain double quotes".into()));
        }
        let r = rule.trim();
        if !r.is_empty() {
            parse_query(r)?;
        }
        self.conn.execute(
            "INSERT INTO folders (name, rule, created_at) VALUES (?1, ?2, ?3)",
            params![n, r, now_unix()],
        )?;
        let fid = self.conn.last_insert_rowid();
        if !r.is_empty() {
            self.apply_folder_rule_all(fid, r)?;
        }
        Ok(fid)
    }

    pub fn rename_folder(&self, folder_id: i64, new_name: &str) -> Result<()> {
        let fav_id = ensure_favourites(&self.conn)?;
        if folder_id == fav_id {
            return Err(StoreError::Validation("cannot rename Favourites".into()));
        }
        let n = new_name.trim();
        if n.is_empty() || n.len() > 64 {
            return Err(StoreError::Validation("folder name must be 1..=64 chars".into()));
        }
        if n.contains('"') {
            return Err(StoreError::Validation("folder name cannot contain double quotes".into()));
        }
        let old_name: Option<String> = self
            .conn
            .query_row("SELECT name FROM folders WHERE id = ?1", [folder_id], |r| {
                r.get(0)
            })
            .optional()?;
        self.conn.execute(
            "UPDATE folders SET name = ?1 WHERE id = ?2",
            params![n, folder_id],
        )?;
        // Rewrite smart-folder rules referencing `folder:<old>` or `folder:"<old>"`
        if let Some(old) = old_name {
            if !old.eq_ignore_ascii_case(n) {
                let mut stmt = self
                    .conn
                    .prepare("SELECT id, rule FROM folders WHERE rule != ''")?;
                let rules: Vec<(i64, String)> = stmt
                    .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                drop(stmt);
                for (other_id, rule) in rules {
                    let updated = rewrite_folder_ref_in_rule(&rule, &old, n);
                    if updated != rule {
                        self.conn.execute(
                            "UPDATE folders SET rule = ?1 WHERE id = ?2",
                            params![updated, other_id],
                        )?;
                    }
                }
            }
        }
        Ok(())
    }

    pub fn delete_folder(&self, folder_id: i64) -> Result<()> {
        let fav_id = ensure_favourites(&self.conn)?;
        if folder_id == fav_id {
            return Err(StoreError::Validation("cannot delete Favourites".into()));
        }
        self.conn
            .execute("DELETE FROM folders WHERE id = ?1", [folder_id])?;
        Ok(())
    }

    pub fn set_folder_rule(&self, folder_id: i64, rule: &str) -> Result<usize> {
        let r = rule.trim();
        if !r.is_empty() {
            parse_query(r)?;
        }
        self.conn.execute(
            "UPDATE folders SET rule = ?1 WHERE id = ?2",
            params![r, folder_id],
        )?;
        if r.is_empty() {
            Ok(0)
        } else {
            self.apply_folder_rule_all(folder_id, r)
        }
    }

    pub fn add_item_to_folder(&self, folder_id: i64, item_id: i64, how: &str) -> Result<()> {
        if how == "manual" {
            self.conn.execute(
                "DELETE FROM folder_removed WHERE folder_id = ?1 AND item_id = ?2",
                params![folder_id, item_id],
            )?;
        }
        self.conn.execute(
            "INSERT OR IGNORE INTO folder_items (folder_id, item_id, added_at, how) VALUES (?1, ?2, ?3, ?4)",
            params![folder_id, item_id, now_unix(), how],
        )?;
        Ok(())
    }

    pub fn remove_item_from_folder(&self, folder_id: i64, item_id: i64) -> Result<()> {
        self.conn.execute(
            "DELETE FROM folder_items WHERE folder_id = ?1 AND item_id = ?2",
            params![folder_id, item_id],
        )?;
        self.conn.execute(
            "INSERT OR IGNORE INTO folder_removed (folder_id, item_id) VALUES (?1, ?2)",
            params![folder_id, item_id],
        )?;
        Ok(())
    }

    pub fn toggle_favourite(&self, item_id: i64) -> Result<bool> {
        let fav_id = ensure_favourites(&self.conn)?;
        let exists: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM folder_items WHERE folder_id = ?1 AND item_id = ?2",
            params![fav_id, item_id],
            |r| r.get(0),
        )?;
        if exists > 0 {
            self.remove_item_from_folder(fav_id, item_id)?;
            Ok(false)
        } else {
            self.add_item_to_folder(fav_id, item_id, "manual")?;
            Ok(true)
        }
    }

    fn apply_folder_rule_all(&self, folder_id: i64, rule: &str) -> Result<usize> {
        let parsed = parse_query(rule)?;
        let (where_sql, binds) = build_where_clause(&parsed);
        let sql = format!(
            "SELECT i.id FROM items i
             WHERE {where_sql}
               AND NOT EXISTS (SELECT 1 FROM folder_removed fr WHERE fr.folder_id = ? AND fr.item_id = i.id)
               AND NOT EXISTS (SELECT 1 FROM folder_items fi WHERE fi.folder_id = ? AND fi.item_id = i.id)"
        );
        let mut all_binds = binds;
        all_binds.push(Box::new(folder_id));
        all_binds.push(Box::new(folder_id));
        let refs: Vec<&dyn ToSql> = all_binds.iter().map(|b| b.as_ref()).collect();
        let mut stmt = self.conn.prepare(&sql)?;
        let ids: Vec<i64> = stmt
            .query_map(refs.as_slice(), |r| r.get(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let now = now_unix();
        if !ids.is_empty() {
            self.conn.execute_batch("SAVEPOINT lb_apply_rule;")?;
            let res: rusqlite::Result<()> = (|| {
                let mut ins = self.conn.prepare(
                    "INSERT OR IGNORE INTO folder_items (folder_id, item_id, added_at, how) VALUES (?1, ?2, ?3, 'rule')",
                )?;
                for id in &ids {
                    ins.execute(params![folder_id, id, now])?;
                }
                Ok(())
            })();
            match res {
                Ok(()) => self.conn.execute_batch("RELEASE SAVEPOINT lb_apply_rule;")?,
                Err(e) => {
                    let _ = self
                        .conn
                        .execute_batch("ROLLBACK TO SAVEPOINT lb_apply_rule; RELEASE SAVEPOINT lb_apply_rule;");
                    return Err(e.into());
                }
            }
        }
        Ok(ids.len())
    }

    pub fn apply_folder_rules_for_item(&self, item_id: i64) -> Result<usize> {
        let mut stmt = self
            .conn
            .prepare("SELECT id, rule FROM folders WHERE rule != ''")?;
        let rules: Vec<(i64, String)> = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut added = 0usize;
        let now = now_unix();
        for (fid, rule) in rules {
            let Ok(parsed) = parse_query(&rule) else { continue };
            let (where_sql, mut binds) = build_where_clause(&parsed);
            let sql = format!(
                "SELECT 1 FROM items i
                 WHERE i.id = ? AND ({where_sql})
                   AND NOT EXISTS (SELECT 1 FROM folder_removed fr WHERE fr.folder_id = ? AND fr.item_id = i.id)"
            );
            let mut full: Vec<Box<dyn ToSql>> = Vec::with_capacity(binds.len() + 2);
            full.push(Box::new(item_id));
            full.append(&mut binds);
            full.push(Box::new(fid));
            let refs: Vec<&dyn ToSql> = full.iter().map(|b| b.as_ref()).collect();
            let matched: Option<i64> = self
                .conn
                .query_row(&sql, refs.as_slice(), |r| r.get(0))
                .optional()?;
            if matched.is_some() {
                let n = self.conn.execute(
                    "INSERT OR IGNORE INTO folder_items (folder_id, item_id, added_at, how) VALUES (?1, ?2, ?3, 'rule')",
                    params![fid, item_id, now],
                )?;
                added += n;
            }
        }
        Ok(added)
    }

    // ---- Similar & Set-aside ----

    pub fn list_open_similar(&self) -> Result<Vec<SimilarPair>> {
        let mut stmt = self.conn.prepare(
            "SELECT s.id, s.a_id, s.b_id, a.sha256, b.sha256, a.path, b.path,
                    a.width, a.height, b.width, b.height, a.size, b.size, a.kind, b.kind,
                    s.kind, s.distance, s.status
             FROM similar s
             JOIN items a ON a.id = s.a_id
             JOIN items b ON b.id = s.b_id
             WHERE s.status = 'open'
             ORDER BY s.distance ASC, s.id ASC",
        )?;
        let out = stmt
            .query_map([], |r| {
                Ok(SimilarPair {
                    id: r.get(0)?,
                    a_id: r.get(1)?,
                    b_id: r.get(2)?,
                    a_sha256: r.get(3)?,
                    b_sha256: r.get(4)?,
                    a_path: r.get(5)?,
                    b_path: r.get(6)?,
                    a_width: r.get(7)?,
                    a_height: r.get(8)?,
                    b_width: r.get(9)?,
                    b_height: r.get(10)?,
                    a_size: r.get(11)?,
                    b_size: r.get(12)?,
                    a_kind: r.get(13)?,
                    b_kind: r.get(14)?,
                    kind: r.get(15)?,
                    distance: r.get(16)?,
                    status: r.get(17)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(out)
    }

    pub fn resolve_similar(&self, similar_id: i64, action: &str, mount_root: Option<&Path>) -> Result<()> {
        let (a_id, b_id): (i64, i64) = self
            .conn
            .query_row(
                "SELECT a_id, b_id FROM similar WHERE id = ?1",
                [similar_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?
            .ok_or_else(|| StoreError::NotFound(format!("similar {similar_id}")))?;

        match action {
            "not_dup" | "both" => {
                self.conn.execute(
                    "UPDATE similar SET status = ?1 WHERE id = ?2",
                    params![action, similar_id],
                )?;
            }
            "keep_a" | "keep_b" => {
                let (keep, drop_id) = if action == "keep_a" {
                    (a_id, b_id)
                } else {
                    (b_id, a_id)
                };
                self.set_aside_item(keep, drop_id, "owner_choice", mount_root)?;
                self.conn.execute(
                    "UPDATE similar SET status = ?1 WHERE id = ?2",
                    params![action, similar_id],
                )?;
            }
            _ => return Err(StoreError::Validation(format!("unknown similar action: {action}"))),
        }
        Ok(())
    }

    pub fn set_aside_item(
        &self,
        kept_id: i64,
        drop_id: i64,
        reason: &str,
        mount_root: Option<&Path>,
    ) -> Result<()> {
        // Move owner's folders, votes, stars and hand tags from drop_id to kept_id
        self.conn.execute(
            "INSERT OR IGNORE INTO folder_items (folder_id, item_id, added_at, how)
             SELECT folder_id, ?1, added_at, how FROM folder_items WHERE item_id = ?2",
            params![kept_id, drop_id],
        )?;
        self.conn.execute(
            "UPDATE votes SET item_id = ?1 WHERE item_id = ?2",
            params![kept_id, drop_id],
        )?;
        self.conn.execute(
            "INSERT INTO emphasis (item_id, tag_id, level)
             SELECT ?1, tag_id, level FROM emphasis WHERE item_id = ?2
             ON CONFLICT(item_id, tag_id) DO UPDATE SET level = MAX(emphasis.level, excluded.level)",
            params![kept_id, drop_id],
        )?;
        self.conn.execute(
            "INSERT INTO item_tags (item_id, tag_id, score, source)
             SELECT ?1, tag_id, score, source FROM item_tags WHERE item_id = ?2 AND source = 'manual'
             ON CONFLICT(item_id, tag_id) DO UPDATE SET source = 'manual', score = 1.0",
            params![kept_id, drop_id],
        )?;

        let (sha256, orig_path): (String, String) = self.conn.query_row(
            "SELECT sha256, path FROM items WHERE id = ?1",
            [drop_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;

        let aside_rel = format!(
            ".imagetagger/set-aside/{}_{}",
            &sha256[..sha256.len().min(12)],
            Path::new(&orig_path)
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("file")
        );

        if let Some(root) = mount_root {
            let src = root.join(&orig_path);
            let dst = root.join(&aside_rel);
            if let Some(p) = dst.parent() {
                let _ = std::fs::create_dir_all(p);
            }
            if src.exists() {
                let _ = std::fs::rename(&src, &dst).or_else(|_| {
                    std::fs::copy(&src, &dst)?;
                    std::fs::remove_file(&src)
                });
            }
        }

        self.conn.execute(
            "INSERT INTO set_aside (kept_item_id, orig_path, aside_path, sha256, reason, at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![kept_id, orig_path, aside_rel, sha256, reason, now_unix()],
        )?;
        self.conn.execute("DELETE FROM items WHERE id = ?1", [drop_id])?;
        self.recompute_all_tag_counts()?;
        Ok(())
    }

    /// Inserts or updates a complex media bundle item (`kind = 'bundle'`) in the index.
    pub fn insert_bundle_item(
        &self,
        sha256: &str,
        rel_path: &str,
        media: &str,
        rating: &str,
        width: i64,
        height: i64,
        size: i64,
        initial_tags: &[(&str, &str)],
    ) -> Result<i64> {
        let now = now_unix();
        self.conn.execute(
            "INSERT INTO items (sha256, path, kind, media, rating, width, height, duration, size, mtime, added_at)
             VALUES (?1, ?2, 'bundle', ?3, ?4, ?5, ?6, 0.0, ?7, ?8, ?9)
             ON CONFLICT(sha256) DO UPDATE SET
               path = excluded.path,
               width = excluded.width,
               height = excluded.height,
               size = excluded.size,
               mtime = excluded.mtime",
            params![sha256, rel_path, media, rating, width, height, size, now as f64, now],
        )?;
        let id: i64 = self.conn.query_row(
            "SELECT id FROM items WHERE sha256 = ?1",
            [sha256],
            |r| r.get(0),
        )?;
        for (tag, cat) in initial_tags {
            let _ = self.add_manual_tag(id, tag, cat);
        }
        let _ = self.apply_folder_rules_for_item(id);
        Ok(id)
    }

    /// Permanently removes an item from the vault database (including cascaded metadata,
    /// `site_posts`, `item_md5`, and tag counts) and deletes its file (or bundle folder),
    /// thumbnail, preview, and any linked set-aside copies under `mount_root`.
    pub fn delete_item(&self, item_id: i64, mount_root: Option<&Path>) -> Result<String> {
        let (sha256, rel_path, kind): (String, String, String) = self
            .conn
            .query_row(
                "SELECT sha256, path, kind FROM items WHERE id = ?1",
                [item_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?
            .ok_or_else(|| StoreError::NotFound(format!("item {item_id}")))?;

        let mut aside_paths: Vec<String> = Vec::new();
        {
            let mut stmt = self
                .conn
                .prepare("SELECT aside_path FROM set_aside WHERE kept_item_id = ?1")?;
            let rows = stmt.query_map([item_id], |r| r.get::<_, String>(0))?;
            for r in rows {
                if let Ok(p) = r {
                    aside_paths.push(p);
                }
            }
        }

        // Clear any dangling manga cover reference before deleting the item
        self.conn.execute(
            "UPDATE manga_meta SET cover_item_id = NULL WHERE cover_item_id = ?1",
            [item_id],
        )?;
        // Fast O(tags_on_item) count decrement before CASCADE removes item_tags
        self.conn.execute(
            "UPDATE tags SET count = MAX(0, count - 1)
             WHERE id IN (SELECT tag_id FROM item_tags WHERE item_id = ?1)",
            [item_id],
        )?;
        self.conn.execute("DELETE FROM items WHERE id = ?1", [item_id])?;
        self.conn.execute("DELETE FROM site_posts WHERE sha256 = ?1", [&sha256])?;
        self.conn.execute("DELETE FROM item_pages WHERE sha256 = ?1", [&sha256])?;
        self.conn.execute("DELETE FROM item_md5 WHERE sha256 = ?1", [&sha256])?;
        self.conn.execute(
            "DELETE FROM restored_dupes WHERE sha_a = ?1 OR sha_b = ?1",
            [&sha256],
        )?;
        self.conn.execute("DELETE FROM unreadable WHERE path = ?1", [&rel_path])?;

        if let Some(root) = mount_root {
            let safe_remove = |rel: &str| {
                let mut full = root.to_path_buf();
                let mut valid = false;
                for comp in Path::new(rel).components() {
                    match comp {
                        std::path::Component::Normal(seg) => {
                            full.push(seg);
                            valid = true;
                        }
                        _ => return,
                    }
                }
                if valid && full.is_file() {
                    let _ = std::fs::remove_file(&full);
                }
            };
            let safe_remove_dir = |rel: &str| {
                let mut full = root.to_path_buf();
                let mut depth = 0usize;
                for comp in Path::new(rel).components() {
                    match comp {
                        std::path::Component::Normal(seg) => {
                            full.push(seg);
                            depth += 1;
                        }
                        _ => return,
                    }
                }
                if depth >= 2 && full.is_dir() {
                    let _ = std::fs::remove_dir_all(&full);
                }
            };
            if kind == "bundle" {
                safe_remove_dir(&rel_path);
                let save_slug = &sha256[..sha256.len().min(12)];
                safe_remove_dir(&format!(".lockedbooru/saves/{save_slug}"));
                safe_remove_dir(&format!(".lockedbooru/bundle_shots/{sha256}"));
            } else {
                safe_remove(&rel_path);
            }
            safe_remove(&format!(".imagetagger/thumbs/{sha256}.jpg"));
            safe_remove(&format!(".imagetagger/thumbs/{sha256}.png"));
            safe_remove(&format!(".imagetagger/thumbs/{sha256}.webp"));
            safe_remove(&format!(".imagetagger/thumbs/{sha256}.svg"));
            safe_remove(&format!(".imagetagger/previews/{sha256}.webm"));
            for ap in &aside_paths {
                safe_remove(ap);
            }
        }

        Ok(rel_path)
    }

    pub fn restore_set_aside(&self, set_aside_id: i64, mount_root: Option<&Path>) -> Result<String> {
        let (kept_item_id, orig_path, aside_path, restored_sha): (i64, String, String, String) = self
            .conn
            .query_row(
                "SELECT kept_item_id, orig_path, aside_path, sha256 FROM set_aside WHERE id = ?1",
                [set_aside_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?
            .ok_or_else(|| StoreError::NotFound(format!("set_aside {set_aside_id}")))?;

        let kept_sha: Option<String> = self
            .conn
            .query_row(
                "SELECT sha256 FROM items WHERE id = ?1",
                [kept_item_id],
                |r| r.get(0),
            )
            .optional()?;

        let mut restored_rel = orig_path.clone();
        if let Some(root) = mount_root {
            let src = root.join(&aside_path);
            let mut dst = root.join(&orig_path);
            if dst.exists() {
                let mut n = 2u32;
                loop {
                    let cand = numbered_collision(&orig_path, n);
                    let p = root.join(&cand);
                    if !p.exists() {
                        restored_rel = cand;
                        dst = p;
                        break;
                    }
                    n += 1;
                }
            }
            if let Some(p) = dst.parent() {
                let _ = std::fs::create_dir_all(p);
            }
            if src.exists() {
                let _ = std::fs::rename(&src, &dst).or_else(|_| {
                    std::fs::copy(&src, &dst)?;
                    std::fs::remove_file(&src)
                });
            }
        }
        if let Some(ksha) = kept_sha {
            let (sha_a, sha_b) = if ksha <= restored_sha {
                (ksha, restored_sha)
            } else {
                (restored_sha, ksha)
            };
            let _ = self.conn.execute(
                "INSERT OR IGNORE INTO restored_dupes (sha_a, sha_b) VALUES (?1, ?2)",
                params![sha_a, sha_b],
            );
        }
        self.conn
            .execute("DELETE FROM set_aside WHERE id = ?1", [set_aside_id])?;
        Ok(restored_rel)
    }

    // ---- Feeds & Accounts ----

    pub fn list_feeds(&self) -> Result<Vec<FeedRecord>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, name, pos, sfw, sources, query, at FROM feeds ORDER BY pos ASC, id ASC",
        )?;
        let out = stmt
            .query_map([], |r| {
                let src_json: String = r.get(4)?;
                let sources: Vec<String> = serde_json::from_str(&src_json).unwrap_or_default();
                Ok(FeedRecord {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    pos: r.get(2)?,
                    sfw: r.get::<_, i64>(3)? != 0,
                    sources,
                    query: r.get(5)?,
                    at: r.get(6)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(out)
    }

    pub fn upsert_feed(
        &self,
        id: Option<i64>,
        name: &str,
        sfw: bool,
        sources: &[String],
        query: &str,
    ) -> Result<i64> {
        let src_json = serde_json::to_string(sources).unwrap_or_else(|_| "[]".into());
        let now = now_unix();
        if let Some(fid) = id {
            self.conn.execute(
                "UPDATE feeds SET name = ?1, sfw = ?2, sources = ?3, query = ?4, at = ?5 WHERE id = ?6",
                params![name.trim(), if sfw { 1 } else { 0 }, src_json, query.trim(), now, fid],
            )?;
            Ok(fid)
        } else {
            let next_pos: i64 = self
                .conn
                .query_row("SELECT COALESCE(MAX(pos) + 1, 0) FROM feeds", [], |r| r.get(0))?;
            self.conn.execute(
                "INSERT INTO feeds (name, pos, sfw, sources, query, at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![name.trim(), next_pos, if sfw { 1 } else { 0 }, src_json, query.trim(), now],
            )?;
            Ok(self.conn.last_insert_rowid())
        }
    }

    pub fn reorder_feeds(&self, ordered_ids: &[i64]) -> Result<()> {
        for (pos, fid) in ordered_ids.iter().enumerate() {
            self.conn.execute(
                "UPDATE feeds SET pos = ?1 WHERE id = ?2",
                params![pos as i64, fid],
            )?;
        }
        Ok(())
    }

    pub fn delete_feed(&self, feed_id: i64) -> Result<()> {
        self.conn
            .execute("DELETE FROM feeds WHERE id = ?1", [feed_id])?;
        Ok(())
    }

    pub fn list_site_accounts(&self) -> Result<Vec<SiteAccount>> {
        let mut stmt = self
            .conn
            .prepare("SELECT site, user, key FROM site_accounts ORDER BY site ASC")?;
        let out = stmt
            .query_map([], |r| {
                Ok(SiteAccount {
                    site: r.get(0)?,
                    user: r.get(1)?,
                    key: r.get(2)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(out)
    }

    pub fn upsert_site_account(&self, site: &str, user: &str, key: &str) -> Result<()> {
        self.conn.execute(
            "INSERT INTO site_accounts (site, user, key) VALUES (?1, ?2, ?3)
             ON CONFLICT(site) DO UPDATE SET user = excluded.user, key = excluded.key",
            params![site.trim().to_ascii_lowercase(), user.trim(), key.trim()],
        )?;
        Ok(())
    }

    pub fn delete_site_account(&self, site: &str) -> Result<()> {
        self.conn.execute(
            "DELETE FROM site_accounts WHERE site = ?1",
            [site.trim().to_ascii_lowercase()],
        )?;
        Ok(())
    }

    pub fn has_md5_or_sha512(&self, md5: Option<&str>, sha512: Option<&str>) -> Result<bool> {
        if let Some(m) = md5 {
            if !m.is_empty() {
                let c: i64 = self.conn.query_row(
                    "SELECT COUNT(*) FROM item_md5 WHERE lower(md5) = lower(?1)",
                    [m],
                    |r| r.get(0),
                )?;
                if c > 0 {
                    return Ok(true);
                }
            }
        }
        if let Some(s) = sha512 {
            if !s.is_empty() {
                let c: i64 = self.conn.query_row(
                    "SELECT COUNT(*) FROM item_md5 WHERE lower(sha512) = lower(?1)",
                    [s],
                    |r| r.get(0),
                )?;
                if c > 0 {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    /// Fast metadata-only library duplicate & quality-upgrade matcher for Browse feed posts.
    /// Zero AI/pixel decoding: checks (1) exact MD5/SHA512, (2) same `(site, post_id)` in `site_posts`
    /// with resolution/lossless/size comparison, and (3) cross-site aspect-ratio + shared-tag overlap.
    #[allow(clippy::too_many_arguments)]
    pub fn match_feed_post(
        &self,
        md5: Option<&str>,
        sha512: Option<&str>,
        site_pairs: &[(String, String)],
        feed_width: u32,
        feed_height: u32,
        feed_size: u64,
        feed_ext: &str,
        feed_tags: &[String],
        strong_tags: &[String],
    ) -> Result<Option<FeedLibraryMatch>> {
        let is_lossless_ext = |ext: &str| {
            matches!(
                ext.trim_start_matches('.').to_ascii_lowercase().as_str(),
                "png" | "bmp" | "tif" | "tiff"
            )
        };
        let is_lossless_path = |p: &str| {
            p.rsplit_once('.')
                .map(|(_, e)| is_lossless_ext(e))
                .unwrap_or(false)
        };
        let feed_px = (feed_width as i64).saturating_mul(feed_height as i64);
        let feed_sz = feed_size as i64;
        let feed_lossless = is_lossless_ext(feed_ext);

        let is_feed_higher_quality = |lw: i64, lh: i64, lsz: i64, lpath: &str| -> bool {
            let local_px = lw.saturating_mul(lh);
            if feed_px > 0 && local_px > 0 {
                if feed_px > local_px.saturating_mul(115) / 100 {
                    return true;
                }
                if feed_px >= local_px {
                    if feed_lossless && !is_lossless_path(lpath) {
                        return true;
                    }
                    if feed_sz > 0 && lsz > 0 && feed_sz > lsz.saturating_mul(125) / 100 {
                        return true;
                    }
                }
            }
            false
        };

        // Tier 1: Exact hash match in `item_md5`
        if let Some(m) = md5.filter(|s| !s.is_empty()) {
            let hit = self
                .conn
                .query_row(
                    "SELECT i.id, i.width, i.height, i.size, i.path, i.sha256
                     FROM item_md5 m JOIN items i ON i.sha256 = m.sha256
                     WHERE lower(m.md5) = lower(?1) LIMIT 1",
                    [m],
                    |r| {
                        Ok(FeedLibraryMatch {
                            status: "exact".into(),
                            item_id: r.get(0)?,
                            local_width: r.get(1)?,
                            local_height: r.get(2)?,
                            local_size: r.get(3)?,
                            local_path: r.get(4)?,
                            local_sha256: r.get(5)?,
                            reason: "Exact match already in your library".into(),
                        })
                    },
                )
                .optional()?;
            if hit.is_some() {
                return Ok(hit);
            }
        }
        if let Some(s) = sha512.filter(|s| !s.is_empty()) {
            let hit = self
                .conn
                .query_row(
                    "SELECT i.id, i.width, i.height, i.size, i.path, i.sha256
                     FROM item_md5 m JOIN items i ON i.sha256 = m.sha256
                     WHERE lower(m.sha512) = lower(?1) LIMIT 1",
                    [s],
                    |r| {
                        Ok(FeedLibraryMatch {
                            status: "exact".into(),
                            item_id: r.get(0)?,
                            local_width: r.get(1)?,
                            local_height: r.get(2)?,
                            local_size: r.get(3)?,
                            local_path: r.get(4)?,
                            local_sha256: r.get(5)?,
                            reason: "Exact match already in your library".into(),
                        })
                    },
                )
                .optional()?;
            if hit.is_some() {
                return Ok(hit);
            }
        }

        // Tier 2: Same source `(site, post_id)` in `site_posts` -> check if feed version is higher quality!
        for (site, post_id) in site_pairs {
            if site.is_empty() || post_id.is_empty() {
                continue;
            }
            let hit: Option<(i64, i64, i64, i64, String, String)> = self
                .conn
                .query_row(
                    "SELECT i.id, i.width, i.height, i.size, i.path, i.sha256
                     FROM site_posts sp JOIN items i ON i.sha256 = sp.sha256
                     WHERE lower(sp.site) = lower(?1) AND sp.post = ?2 LIMIT 1",
                    params![site, post_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
                )
                .optional()?;
            if let Some((item_id, lw, lh, lsz, lpath, lsha)) = hit {
                let hq = is_feed_higher_quality(lw, lh, lsz, &lpath);
                return Ok(Some(FeedLibraryMatch {
                    status: if hq { "upgrade".into() } else { "exact".into() },
                    item_id,
                    local_width: lw,
                    local_height: lh,
                    local_size: lsz,
                    local_path: lpath,
                    local_sha256: lsha,
                    reason: if hq {
                        format!(
                            "Higher quality available ({feed_width}×{feed_height} vs your {lw}×{lh})"
                        )
                    } else {
                        "Already saved from this post".into()
                    },
                }));
            }
        }

        // Tier 3: Fast cross-site candidate check via aspect ratio + shared specific tags
        if feed_width > 0 && feed_height > 0 && (!feed_tags.is_empty() || !strong_tags.is_empty()) {
            const STOP_TAGS: &[&str] = &[
                "1girl", "1boy", "solo", "no_humans", "highres", "absurdres", "scenery", "sky",
                "outdoors", "day", "night", "simple_background", "white_background",
                "looking_at_viewer", "smile", "open_mouth", "long_hair", "short_hair", "blush",
                "blue_sky", "cloud", "clouds", "tree", "water", "grass", "still_life", "monochrome",
            ];
            let mut clean_tags: Vec<String> = Vec::new();
            let mut strong_set: std::collections::HashSet<String> =
                std::collections::HashSet::new();
            for t in strong_tags {
                let n = t.trim().to_ascii_lowercase().replace(' ', "_");
                if n.len() >= 2 && strong_set.insert(n.clone()) {
                    clean_tags.push(n);
                }
            }
            for t in feed_tags {
                let n = t.trim().to_ascii_lowercase().replace(' ', "_");
                if n.len() >= 2
                    && !STOP_TAGS.contains(&n.as_str())
                    && !strong_set.contains(&n)
                    && !clean_tags.contains(&n)
                {
                    clean_tags.push(n);
                    if clean_tags.len() >= 24 {
                        break;
                    }
                }
            }
            if clean_tags.len() >= 2 {
                let feed_ar = (feed_width as f64) / (feed_height as f64);
                let ar_min = feed_ar * 0.96;
                let ar_max = feed_ar * 1.04;
                let placeholders: Vec<String> =
                    (0..clean_tags.len()).map(|i| format!("?{}", i + 3)).collect();
                let sql = format!(
                    "SELECT i.id, i.width, i.height, i.size, i.path, i.sha256,
                            COUNT(DISTINCT t.id) AS shared_cnt,
                            GROUP_CONCAT(t.name, ',') AS matched_names
                     FROM items i
                     JOIN item_tags it ON it.item_id = i.id
                     JOIN tags t ON t.id = it.tag_id
                     WHERE i.width > 0 AND i.height > 0
                       AND (CAST(i.width AS REAL) / i.height) BETWEEN ?1 AND ?2
                       AND t.name IN ({})
                     GROUP BY i.id
                     HAVING shared_cnt >= 2
                     ORDER BY shared_cnt DESC
                     LIMIT 3",
                    placeholders.join(",")
                );
                let mut stmt = self.conn.prepare(&sql)?;
                let mut bind_vals: Vec<rusqlite::types::Value> =
                    Vec::with_capacity(clean_tags.len() + 2);
                bind_vals.push(rusqlite::types::Value::Real(ar_min));
                bind_vals.push(rusqlite::types::Value::Real(ar_max));
                for t in &clean_tags {
                    bind_vals.push(rusqlite::types::Value::Text(t.clone()));
                }
                let rows = stmt.query_map(rusqlite::params_from_iter(bind_vals), |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, i64>(1)?,
                        r.get::<_, i64>(2)?,
                        r.get::<_, i64>(3)?,
                        r.get::<_, String>(4)?,
                        r.get::<_, String>(5)?,
                        r.get::<_, i64>(6)?,
                        r.get::<_, String>(7)?,
                    ))
                })?;

                for row in rows.flatten() {
                    let (item_id, lw, lh, lsz, lpath, lsha, shared_cnt, matched_csv) = row;
                    let has_strong = matched_csv
                        .split(',')
                        .any(|nm| strong_set.contains(nm));
                    let exact_dims = lw == feed_width as i64 && lh == feed_height as i64;
                    let confident =
                        shared_cnt >= 4 || (has_strong && shared_cnt >= 3) || (exact_dims && shared_cnt >= 3);
                    if confident {
                        let hq = is_feed_higher_quality(lw, lh, lsz, &lpath);
                        let reason = if hq {
                            format!(
                                "Possible higher-quality match ({feed_width}×{feed_height} vs {lw}×{lh} · {shared_cnt} shared tags)"
                            )
                        } else {
                            format!("Possible duplicate in library ({shared_cnt} shared tags — click to compare)")
                        };
                        return Ok(Some(FeedLibraryMatch {
                            status: "check".into(),
                            item_id,
                            local_width: lw,
                            local_height: lh,
                            local_size: lsz,
                            local_path: lpath,
                            local_sha256: lsha,
                            reason,
                        }));
                    }
                }
            }
        }

        Ok(None)
    }

    /// Cheap fingerprint `(item_count, max_item_id, tag_link_count)` for caching `FeedMatchIndex`.
    pub fn library_fingerprint(&self) -> Result<(i64, i64, i64)> {
        let (cnt, max_id): (i64, i64) = self.conn.query_row(
            "SELECT COUNT(*), COALESCE(MAX(id), 0) FROM items",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let tag_sum: i64 = self.conn.query_row(
            "SELECT COALESCE(SUM(count), 0) FROM tags",
            [],
            |r| r.get(0),
        )?;
        Ok((cnt, max_id, tag_sum))
    }

    /// Builds a fast in-memory snapshot for matching hundreds of feed posts against the library
    /// in ~1ms total (instead of thousands of per-post SQL queries).
    pub fn build_feed_match_index(&self) -> Result<FeedMatchIndex> {
        let mut items: Vec<FeedLocalItem> = Vec::new();
        let mut by_id: HashMap<i64, usize> = HashMap::new();
        {
            let mut stmt = self
                .conn
                .prepare("SELECT id, width, height, size, path, sha256 FROM items")?;
            let rows = stmt.query_map([], |r| {
                let w: i64 = r.get(1)?;
                let h: i64 = r.get(2)?;
                let ar = if w > 0 && h > 0 {
                    (w as f64) / (h as f64)
                } else {
                    0.0
                };
                Ok(FeedLocalItem {
                    id: r.get(0)?,
                    width: w,
                    height: h,
                    size: r.get(3)?,
                    path: r.get(4)?,
                    sha256: r.get(5)?,
                    ar,
                })
            })?;
            for r in rows.flatten() {
                let idx = items.len();
                by_id.insert(r.id, idx);
                items.push(r);
            }
        }

        let mut by_sha: HashMap<String, usize> = HashMap::with_capacity(items.len());
        for (idx, it) in items.iter().enumerate() {
            by_sha.insert(it.sha256.to_ascii_lowercase(), idx);
        }

        let mut by_md5: HashMap<String, usize> = HashMap::new();
        let mut by_sha512: HashMap<String, usize> = HashMap::new();
        {
            let mut stmt = self
                .conn
                .prepare("SELECT sha256, md5, sha512 FROM item_md5")?;
            let rows = stmt.query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, Option<String>>(2)?,
                ))
            })?;
            for (sha, md5, sha512) in rows.flatten() {
                if let Some(&idx) = by_sha.get(&sha.to_ascii_lowercase()) {
                    if let Some(m) = md5.filter(|s| !s.is_empty()) {
                        by_md5.entry(m.to_ascii_lowercase()).or_insert(idx);
                    }
                    if let Some(s) = sha512.filter(|s| !s.is_empty()) {
                        by_sha512.entry(s.to_ascii_lowercase()).or_insert(idx);
                    }
                }
            }
        }

        let mut by_site_post: HashMap<(String, String), usize> = HashMap::new();
        {
            let mut stmt = self
                .conn
                .prepare("SELECT sha256, site, post FROM site_posts")?;
            let rows = stmt.query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })?;
            for (sha, site, post) in rows.flatten() {
                if let Some(&idx) = by_sha.get(&sha.to_ascii_lowercase()) {
                    by_site_post
                        .entry((site.to_ascii_lowercase(), post))
                        .or_insert(idx);
                }
            }
        }

        // Inverted tag index for fast Tier-3 cross-site candidate checks (skip ultra-common tags >30% of library)
        let max_tag_df = ((items.len() as i64) * 3 / 10).max(50);
        let mut tag_to_items: HashMap<String, Vec<usize>> = HashMap::new();
        {
            let mut stmt = self.conn.prepare(
                "SELECT t.name, it.item_id
                 FROM tags t
                 JOIN item_tags it ON it.tag_id = t.id
                 WHERE t.count > 0 AND t.count <= ?1",
            )?;
            let rows = stmt.query_map([max_tag_df], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
            })?;
            for (tname, item_id) in rows.flatten() {
                if let Some(&idx) = by_id.get(&item_id) {
                    if items[idx].ar > 0.0 {
                        tag_to_items
                            .entry(tname.to_ascii_lowercase())
                            .or_default()
                            .push(idx);
                    }
                }
            }
        }

        Ok(FeedMatchIndex {
            items,
            by_md5,
            by_sha512,
            by_site_post,
            tag_to_items,
        })
    }

    // ---- Start over (true zero) ----

    /// Clears every table except `feeds`, `site_accounts`, and `meta`, resets autoincrement IDs,
    /// recreates an empty `Favourites`, checkpoints WAL, and vacuums.
    pub fn clear_for_start_over(&self) -> Result<()> {
        let tables = [
            "frame_tags",
            "frames",
            "timelines",
            "curves",
            "bookmarks",
            "bookmark_gone",
            "loops",
            "votes",
            "emphasis",
            "rotation",
            "tag_removed",
            "folder_items",
            "folder_removed",
            "folders",
            "unreadable",
            "site_posts",
            "item_pages",
            "item_md5",
            "phash",
            "vhash",
            "vdense",
            "similar_extra",
            "similar",
            "set_aside",
            "restored_dupes",
            "emb",
            "manga_pages",
            "manga_meta",
            "item_tags",
            "tags",
            "items",
        ];
        self.conn.execute_batch("PRAGMA foreign_keys = OFF;")?;
        for t in tables {
            self.conn.execute(&format!("DELETE FROM {t}"), [])?;
        }
        let _ = self.conn.execute(
            "DELETE FROM sqlite_sequence WHERE name NOT IN ('feeds')",
            [],
        );
        self.conn.execute_batch("PRAGMA foreign_keys = ON;")?;
        ensure_favourites(&self.conn)?;
        self.conn
            .execute_batch("PRAGMA wal_checkpoint(TRUNCATE); VACUUM;")?;
        Ok(())
    }

    fn refresh_tag_count(&self, tag_id: i64) -> Result<()> {
        self.conn.execute(
            "UPDATE tags SET count = (SELECT COUNT(*) FROM item_tags WHERE tag_id = ?1) WHERE id = ?1",
            [tag_id],
        )?;
        Ok(())
    }

    pub fn recompute_all_tag_counts(&self) -> Result<()> {
        self.conn.execute(
            "UPDATE tags SET count = (SELECT COUNT(*) FROM item_tags WHERE tag_id = tags.id)",
            [],
        )?;
        Ok(())
    }

    pub fn get_meta_ids(&self, key: &str) -> Result<Vec<i64>> {
        let raw: Option<String> = self
            .conn
            .query_row("SELECT value FROM meta WHERE key = ?1", [key], |r| r.get(0))
            .optional()?;
        let Some(txt) = raw else {
            return Ok(Vec::new());
        };
        let parsed: Vec<i64> = serde_json::from_str(&txt).unwrap_or_default();
        let mut seen = std::collections::HashSet::with_capacity(parsed.len());
        Ok(parsed.into_iter().filter(|id| seen.insert(*id)).collect())
    }

    pub fn set_meta_ids(&self, key: &str, ids: &[i64]) -> Result<()> {
        let mut seen = std::collections::HashSet::with_capacity(ids.len());
        let dedup: Vec<i64> = ids.iter().copied().filter(|id| seen.insert(*id)).collect();
        let json = serde_json::to_string(&dedup).unwrap_or_else(|_| "[]".into());
        self.conn.execute(
            "INSERT INTO meta (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, json],
        )?;
        Ok(())
    }

    /// Rotates any non-empty `tray_current` into `tray_last_session` and clears `tray_current`
    /// for the new session, returning the valid (still-existing) item IDs from `tray_last_session`.
    pub fn rotate_session_tray(&self) -> Result<Vec<i64>> {
        let cur = self.get_meta_ids("tray_current")?;
        if !cur.is_empty() {
            self.set_meta_ids("tray_last_session", &cur)?;
            self.set_meta_ids("tray_current", &[])?;
        }
        self.get_valid_last_session_tray()
    }

    pub fn get_valid_last_session_tray(&self) -> Result<Vec<i64>> {
        let last = self.get_meta_ids("tray_last_session")?;
        if last.is_empty() {
            return Ok(Vec::new());
        }
        let existing = self.get_items_summary(&last)?;
        Ok(existing.into_iter().map(|it| it.id).collect())
    }

    // ---- Manga / Image Series ----

    fn enrich_manga_summaries(&self, items: &mut [ItemSummary]) -> Result<()> {
        if items.is_empty() {
            return Ok(());
        }
        let manga_ids: Vec<i64> = items
            .iter()
            .filter(|it| it.kind == "manga")
            .map(|it| it.id)
            .collect();
        let image_ids: Vec<i64> = items
            .iter()
            .filter(|it| it.kind == "image")
            .map(|it| it.id)
            .collect();

        if !manga_ids.is_empty() {
            let ph = vec!["?"; manga_ids.len()].join(",");
            let sql = format!(
                "SELECT mm.series_id,
                        mm.title,
                        (SELECT COUNT(*) FROM manga_pages mp WHERE mp.series_id = mm.series_id) AS cnt,
                        COALESCE(cp.sha256, fp.sha256, '') AS cov_sha,
                        COALESCE(cp.path, fp.path, '') AS cov_path
                 FROM manga_meta mm
                 LEFT JOIN items cp ON cp.id = mm.cover_item_id
                 LEFT JOIN items fp ON fp.id = (
                     SELECT mp2.page_item_id FROM manga_pages mp2
                     WHERE mp2.series_id = mm.series_id
                     ORDER BY mp2.page_order ASC LIMIT 1
                 )
                 WHERE mm.series_id IN ({ph})"
            );
            let mut stmt = self.conn.prepare(&sql)?;
            let binds: Vec<rusqlite::types::Value> = manga_ids
                .iter()
                .map(|&id| rusqlite::types::Value::Integer(id))
                .collect();
            let mut meta_map: HashMap<i64, (String, i64, String, String)> = HashMap::new();
            for row in stmt.query_map(rusqlite::params_from_iter(binds), |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                ))
            })? {
                let (sid, title, cnt, csha, cpath) = row?;
                meta_map.insert(sid, (title, cnt, csha, cpath));
            }
            for it in items.iter_mut() {
                if it.kind == "manga" {
                    if let Some((title, cnt, csha, cpath)) = meta_map.get(&it.id) {
                        it.series_title = title.clone();
                        it.page_count = *cnt;
                        it.cover_sha256 = csha.clone();
                        it.cover_path = cpath.clone();
                    }
                }
            }
        }

        if !image_ids.is_empty() {
            let ph = vec!["?"; image_ids.len()].join(",");
            let sql = format!(
                "SELECT mp.page_item_id, mp.series_id, COALESCE(mm.title, '')
                 FROM manga_pages mp
                 LEFT JOIN manga_meta mm ON mm.series_id = mp.series_id
                 WHERE mp.page_item_id IN ({ph})
                 ORDER BY mp.series_id ASC"
            );
            let mut stmt = self.conn.prepare(&sql)?;
            let binds: Vec<rusqlite::types::Value> = image_ids
                .iter()
                .map(|&id| rusqlite::types::Value::Integer(id))
                .collect();
            let mut parent_map: HashMap<i64, (i64, String)> = HashMap::new();
            for row in stmt.query_map(rusqlite::params_from_iter(binds), |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })? {
                let (pid, sid, stitle) = row?;
                parent_map.entry(pid).or_insert((sid, stitle));
            }
            for it in items.iter_mut() {
                if it.kind == "image" {
                    if let Some((sid, stitle)) = parent_map.get(&it.id) {
                        it.series_id = Some(*sid);
                        it.series_title = stitle.clone();
                    }
                }
            }
        }
        Ok(())
    }

    pub fn insert_manga_page_item(
        &self,
        sha256: &str,
        rel_path: &str,
        width: i64,
        height: i64,
        size: i64,
        mtime: f64,
    ) -> Result<i64> {
        self.insert_imported_item(sha256, rel_path, "image", width, height, size, mtime)
    }

    pub fn insert_imported_item(
        &self,
        sha256: &str,
        rel_path: &str,
        kind: &str,
        width: i64,
        height: i64,
        size: i64,
        mtime: f64,
    ) -> Result<i64> {
        if let Some(existing_id) = self
            .conn
            .query_row("SELECT id FROM items WHERE sha256 = ?1", [sha256], |r| r.get::<_, i64>(0))
            .optional()?
        {
            return Ok(existing_id);
        }
        let norm_kind = if kind == "video" { "video" } else { "image" };
        self.conn.execute(
            "INSERT INTO items (sha256, path, kind, media, rating, width, height, duration, size, mtime, added_at)
             VALUES (?1, ?2, ?3, '2d', 'general', ?4, ?5, 0.0, ?6, ?7, ?8)",
            params![sha256, rel_path, norm_kind, width, height, size, mtime, now_unix()],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    pub fn create_manga_series(
        &self,
        title: &str,
        rel_dir: &str,
        series_sha: &str,
        pages: &[(i64, String)], // (page_item_id, chapter)
        read_dir: &str,
    ) -> Result<i64> {
        let clean_title = title.trim();
        if clean_title.is_empty() {
            return Err(StoreError::Validation("manga title cannot be empty".into()));
        }
        if pages.is_empty() {
            return Err(StoreError::Validation("manga series needs at least one page".into()));
        }
        let dir_norm = match read_dir {
            "ltr" => "ltr",
            _ => "rtl",
        };
        let now = now_unix();
        self.conn.execute_batch("SAVEPOINT lb_create_manga;")?;
        let res: Result<i64> = (|| {
            self.conn.execute(
                "INSERT INTO items (sha256, path, kind, media, rating, width, height, duration, size, mtime, added_at)
                 VALUES (?1, ?2, 'manga', '2d', 'general', 800, 1200, 0.0, 0, ?3, ?4)",
                params![series_sha, rel_dir, now as f64, now],
            )?;
            let series_id = self.conn.last_insert_rowid();
            let cover_id = pages[0].0;
            self.conn.execute(
                "INSERT INTO manga_meta (series_id, title, last_page, read_mode, read_dir, cover_offset, cover_item_id)
                 VALUES (?1, ?2, 0, 'single', ?3, 1, ?4)",
                params![series_id, clean_title, dir_norm, cover_id],
            )?;
            {
                let mut ins = self.conn.prepare(
                    "INSERT OR IGNORE INTO manga_pages (series_id, page_item_id, page_order, chapter)
                     VALUES (?1, ?2, ?3, ?4)",
                )?;
                for (idx, (pid, chap)) in pages.iter().enumerate() {
                    ins.execute(params![series_id, pid, idx as i64, chap])?;
                }
            }
            self.sync_manga_merged_tags(series_id)?;
            Ok(series_id)
        })();
        match res {
            Ok(sid) => {
                self.conn.execute_batch("RELEASE SAVEPOINT lb_create_manga;")?;
                Ok(sid)
            }
            Err(e) => {
                let _ = self
                    .conn
                    .execute_batch("ROLLBACK TO SAVEPOINT lb_create_manga; RELEASE SAVEPOINT lb_create_manga;");
                Err(e)
            }
        }
    }

    pub fn sync_parent_manga_for_page(&self, page_item_id: i64) -> Result<()> {
        let mut stmt = self
            .conn
            .prepare("SELECT series_id FROM manga_pages WHERE page_item_id = ?1")?;
        let sids: Vec<i64> = stmt
            .query_map([page_item_id], |r| r.get(0))?
            .filter_map(|r| r.ok())
            .collect();
        drop(stmt);
        for sid in sids {
            self.sync_manga_merged_tags(sid)?;
        }
        Ok(())
    }

    /// Recomputes merged tags, max rating, total size, and cover dimensions for a manga series
    /// directly from all of its constituent pages (preserving manual tags and explicit higher ratings).
    pub fn sync_manga_merged_tags(&self, series_id: i64) -> Result<()> {
        // Collect tag IDs currently attached to series so we can refresh only affected tag counts (O(tags_on_series)).
        let mut affected: std::collections::HashSet<i64> = {
            let mut stmt = self
                .conn
                .prepare("SELECT tag_id FROM item_tags WHERE item_id = ?1")?;
            let rows: std::collections::HashSet<i64> = stmt
                .query_map([series_id], |r| r.get(0))?
                .filter_map(|r| r.ok())
                .collect();
            rows
        };

        // 1. Replace auto-merged tags on the series with the union of all page tags (MAX score),
        //    respecting any tags explicitly removed from the series (`tag_removed`).
        self.conn.execute(
            "DELETE FROM item_tags WHERE item_id = ?1 AND source != 'manual'",
            [series_id],
        )?;
        self.conn.execute(
            "INSERT INTO item_tags (item_id, tag_id, score, source)
             SELECT ?1, it.tag_id, MAX(it.score), 'manga_merged'
             FROM manga_pages mp
             JOIN item_tags it ON it.item_id = mp.page_item_id
             JOIN tags tg ON tg.id = it.tag_id
             WHERE mp.series_id = ?1
               AND NOT EXISTS (
                   SELECT 1 FROM tag_removed tr
                   WHERE tr.item_id = ?1 AND tr.tag_name = tg.name
               )
             GROUP BY it.tag_id
             ON CONFLICT(item_id, tag_id) DO UPDATE SET
               score = MAX(item_tags.score, excluded.score)",
            [series_id],
        )?;
        {
            let mut stmt = self
                .conn
                .prepare("SELECT tag_id FROM item_tags WHERE item_id = ?1")?;
            for tid in stmt.query_map([series_id], |r| r.get::<_, i64>(0))?.flatten() {
                affected.insert(tid);
            }
        }

        // 2. Sync max rating (preserving any higher rating already set on the series), total size, and cover dims.
        let (total_sz, page_max_rating): (i64, String) = self
            .conn
            .query_row(
                "SELECT COALESCE(SUM(p.size), 0),
                        CASE MAX(CASE p.rating
                            WHEN 'explicit' THEN 4
                            WHEN 'questionable' THEN 3
                            WHEN 'sensitive' THEN 2
                            ELSE 1 END)
                          WHEN 4 THEN 'explicit'
                          WHEN 3 THEN 'questionable'
                          WHEN 2 THEN 'sensitive'
                          ELSE 'general'
                        END
                 FROM manga_pages mp
                 JOIN items p ON p.id = mp.page_item_id
                 WHERE mp.series_id = ?1",
                [series_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap_or((0, "general".into()));

        let cur_rating: String = self
            .conn
            .query_row(
                "SELECT rating FROM items WHERE id = ?1",
                [series_id],
                |r| r.get(0),
            )
            .unwrap_or_else(|_| "general".into());
        let rating_rank = |r: &str| -> u8 {
            match r {
                "explicit" => 4,
                "questionable" => 3,
                "sensitive" => 2,
                _ => 1,
            }
        };
        let final_rating = if rating_rank(&cur_rating) >= rating_rank(&page_max_rating) {
            cur_rating
        } else {
            page_max_rating
        };

        let cov_dims: Option<(i64, i64)> = self
            .conn
            .query_row(
                "SELECT p.width, p.height FROM manga_meta mm
                 JOIN items p ON p.id = COALESCE(
                   mm.cover_item_id,
                   (SELECT mp.page_item_id FROM manga_pages mp WHERE mp.series_id = mm.series_id ORDER BY mp.page_order ASC LIMIT 1)
                 )
                 WHERE mm.series_id = ?1",
                [series_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let (cw, ch) = cov_dims.unwrap_or((800, 1200));
        self.conn.execute(
            "UPDATE items SET size = ?1, rating = ?2, width = ?3, height = ?4 WHERE id = ?5",
            params![total_sz, final_rating, cw.max(1), ch.max(1), series_id],
        )?;
        for tid in affected {
            let _ = self.refresh_tag_count(tid);
        }
        self.apply_folder_rules_for_item(series_id)?;
        Ok(())
    }

    pub fn get_manga_detail(&self, series_id: i64) -> Result<MangaDetail> {
        let det = self.get_item_detail(series_id)?;
        if det.item.kind != "manga" {
            return Err(StoreError::Validation("item is not a manga series".into()));
        }
        let (title, last_page, read_mode, read_dir, cover_offset, cover_item_id): (
            String,
            i64,
            String,
            String,
            i64,
            Option<i64>,
        ) = self
            .conn
            .query_row(
                "SELECT title, last_page, read_mode, read_dir, cover_offset, cover_item_id
                 FROM manga_meta WHERE series_id = ?1",
                [series_id],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                    ))
                },
            )
            .optional()?
            .ok_or_else(|| StoreError::NotFound(format!("manga {series_id}")))?;

        let fav_id = ensure_favourites(&self.conn)?;
        let mut pstmt = self.conn.prepare(
            "SELECT p.id, p.sha256, p.path, p.width, p.height, p.size, mp.page_order, mp.chapter,
                    EXISTS(SELECT 1 FROM folder_items fi WHERE fi.item_id = p.id AND fi.folder_id = ?2) AS is_fav,
                    (SELECT COALESCE(SUM(v.value),0) FROM votes v WHERE v.item_id = p.id) AS likes
             FROM manga_pages mp
             JOIN items p ON p.id = mp.page_item_id
             WHERE mp.series_id = ?1
             ORDER BY mp.page_order ASC",
        )?;
        let pages = pstmt
            .query_map(params![series_id, fav_id], |r| {
                Ok(MangaPageEntry {
                    item_id: r.get(0)?,
                    sha256: r.get(1)?,
                    path: r.get(2)?,
                    width: r.get(3)?,
                    height: r.get(4)?,
                    size: r.get(5)?,
                    page_order: r.get(6)?,
                    chapter: r.get(7)?,
                    is_fav: r.get::<_, i64>(8)? != 0,
                    likes: r.get(9)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;

        Ok(MangaDetail {
            series: det.item,
            title,
            last_page,
            read_mode,
            read_dir,
            cover_offset: cover_offset != 0,
            cover_item_id,
            pages,
            merged_tags: det.tags,
        })
    }

    pub fn update_manga_meta(
        &self,
        series_id: i64,
        last_page: Option<i64>,
        read_mode: Option<&str>,
        read_dir: Option<&str>,
        cover_offset: Option<bool>,
        cover_item_id: Option<i64>,
        title: Option<&str>,
    ) -> Result<()> {
        if let Some(lp) = last_page {
            self.conn.execute(
                "UPDATE manga_meta SET last_page = ?1 WHERE series_id = ?2",
                params![lp.max(0), series_id],
            )?;
        }
        if let Some(rm) = read_mode {
            if matches!(rm, "single" | "spread" | "webtoon") {
                self.conn.execute(
                    "UPDATE manga_meta SET read_mode = ?1 WHERE series_id = ?2",
                    params![rm, series_id],
                )?;
            }
        }
        if let Some(rd) = read_dir {
            if matches!(rd, "rtl" | "ltr") {
                self.conn.execute(
                    "UPDATE manga_meta SET read_dir = ?1 WHERE series_id = ?2",
                    params![rd, series_id],
                )?;
            }
        }
        if let Some(co) = cover_offset {
            self.conn.execute(
                "UPDATE manga_meta SET cover_offset = ?1 WHERE series_id = ?2",
                params![if co { 1 } else { 0 }, series_id],
            )?;
        }
        if let Some(cid) = cover_item_id {
            self.conn.execute(
                "UPDATE manga_meta SET cover_item_id = ?1 WHERE series_id = ?2",
                params![cid, series_id],
            )?;
            let _ = self.sync_manga_merged_tags(series_id);
        }
        if let Some(t) = title {
            let clean = t.trim();
            if !clean.is_empty() {
                self.conn.execute(
                    "UPDATE manga_meta SET title = ?1 WHERE series_id = ?2",
                    params![clean, series_id],
                )?;
            }
        }
        Ok(())
    }

    pub fn reorder_manga_pages(&self, series_id: i64, ordered_page_ids: &[i64]) -> Result<()> {
        if ordered_page_ids.is_empty() {
            return Ok(());
        }
        self.conn.execute_batch("SAVEPOINT lb_reorder_manga;")?;
        let res: rusqlite::Result<()> = (|| {
            let mut stmt = self.conn.prepare(
                "UPDATE manga_pages SET page_order = ?1 WHERE series_id = ?2 AND page_item_id = ?3",
            )?;
            for (idx, pid) in ordered_page_ids.iter().enumerate() {
                stmt.execute(params![idx as i64, series_id, pid])?;
            }
            Ok(())
        })();
        match res {
            Ok(()) => {
                self.conn.execute_batch("RELEASE SAVEPOINT lb_reorder_manga;")?;
                Ok(())
            }
            Err(e) => {
                let _ = self
                    .conn
                    .execute_batch("ROLLBACK TO SAVEPOINT lb_reorder_manga; RELEASE SAVEPOINT lb_reorder_manga;");
                Err(e.into())
            }
        }
    }

    pub fn count_other_manga_refs(&self, page_item_id: i64, exclude_series_id: i64) -> Result<i64> {
        Ok(self.conn.query_row(
            "SELECT COUNT(*) FROM manga_pages WHERE page_item_id = ?1 AND series_id != ?2",
            params![page_item_id, exclude_series_id],
            |r| r.get(0),
        )?)
    }

    pub fn get_manga_page_ids(&self, series_id: i64) -> Result<Vec<i64>> {
        let mut stmt = self
            .conn
            .prepare("SELECT page_item_id FROM manga_pages WHERE series_id = ?1 ORDER BY page_order ASC")?;
        let ids: Vec<i64> = stmt
            .query_map([series_id], |r| r.get(0))?
            .filter_map(|r| r.ok())
            .collect();
        Ok(ids)
    }

    // ---- Unreadable / Unrecognized File Quarantine ----

    pub fn record_unreadable(&self, path: &str, size: i64, mtime: f64, error: &str) -> Result<()> {
        let clean_err: String = error.trim().chars().take(300).collect();
        self.conn.execute(
            "INSERT INTO unreadable (path, size, mtime, error) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(path) DO UPDATE SET size = excluded.size, mtime = excluded.mtime, error = excluded.error",
            params![path, size, mtime, clean_err],
        )?;
        Ok(())
    }

    pub fn list_unreadable(&self) -> Result<Vec<UnreadableEntry>> {
        let mut stmt = self
            .conn
            .prepare("SELECT path, size, mtime, error FROM unreadable ORDER BY path ASC LIMIT 500")?;
        let rows = stmt
            .query_map([], |r| {
                Ok(UnreadableEntry {
                    path: r.get(0)?,
                    size: r.get(1)?,
                    mtime: r.get(2)?,
                    error: r.get(3)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn count_unreadable(&self) -> Result<i64> {
        Ok(self.conn.query_row("SELECT COUNT(*) FROM unreadable", [], |r| r.get(0))?)
    }

    pub fn dismiss_unreadable(&self, path: &str) -> Result<()> {
        self.conn.execute("DELETE FROM unreadable WHERE path = ?1", [path])?;
        Ok(())
    }

    pub fn clear_all_unreadable(&self) -> Result<usize> {
        Ok(self.conn.execute("DELETE FROM unreadable", [])?)
    }
}

fn format_folder_token(neg: bool, name: &str) -> String {
    let prefix = if neg { "-folder:" } else { "folder:" };
    if name.contains(char::is_whitespace) || name.contains('"') {
        format!("{prefix}\"{}\"", name.replace('"', "\\\""))
    } else {
        format!("{prefix}{name}")
    }
}

/// Rewrites `folder:<old>`, `folder:"<old>"`, `-folder:<old>`, `-folder:"<old>"` tokens
/// inside a smart-folder rule string when a folder is renamed.
fn rewrite_folder_ref_in_rule(rule: &str, old_name: &str, new_name: &str) -> String {
    let mut out = String::with_capacity(rule.len());
    let bytes = rule.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i].is_ascii_whitespace() {
            out.push(bytes[i] as char);
            i += 1;
            continue;
        }
        let start = i;
        let mut in_quotes = false;
        while i < bytes.len() {
            let b = bytes[i];
            if b == b'"' {
                in_quotes = !in_quotes;
                i += 1;
            } else if !in_quotes && b.is_ascii_whitespace() {
                break;
            } else {
                i += 1;
            }
        }
        let tok = &rule[start..i];
        let (neg, rest) = if let Some(r) = tok.strip_prefix('-') {
            (true, r)
        } else {
            (false, tok)
        };
        let lower_rest = rest.to_ascii_lowercase();
        if let Some(after_colon) = lower_rest.strip_prefix("folder:") {
            let raw_val = &rest[(rest.len() - after_colon.len())..];
            let unquoted = raw_val
                .strip_prefix('"')
                .and_then(|s| s.strip_suffix('"'))
                .unwrap_or(raw_val);
            if unquoted.eq_ignore_ascii_case(old_name) {
                out.push_str(&format_folder_token(neg, new_name));
                continue;
            }
        }
        out.push_str(tok);
    }
    out
}

/// Pre-resolves tag names and folder names to integer IDs once so SQLite uses direct B-tree seeks
/// on `idx_item_tags_tag(tag_id, item_id)` and `idx_folder_items_folder_added(folder_id, ...)`.
/// Returns `Ok(None)` when an included tag or folder doesn't exist (instant 0-result short-circuit).
fn build_resolved_where_clause(
    conn: &Connection,
    q: &ParsedQuery,
) -> Result<Option<(String, Vec<Box<dyn ToSql>>)>> {
    let mut clauses: Vec<String> = vec!["1=1".into()];
    let mut binds: Vec<Box<dyn ToSql>> = Vec::new();

    if let Some(ref r) = q.rating {
        clauses.push("i.rating = ?".into());
        binds.push(Box::new(r.clone()));
    }
    if let Some(ref m) = q.media {
        clauses.push("i.media = ?".into());
        binds.push(Box::new(m.clone()));
    }
    if let Some(ref k) = q.kind {
        if k == "page" {
            clauses.push("i.id IN (SELECT mp.page_item_id FROM manga_pages mp)".into());
        } else {
            clauses.push("i.kind = ?".into());
            binds.push(Box::new(k.clone()));
        }
    }
    // Collapsed by default: hide individual manga pages in the main library grid unless
    // explicitly browsing pages (`type:page` / `show:pages`) or viewing a folder (e.g. `folder:Favourites`).
    if !q.show_pages && q.kind.as_deref() != Some("page") && q.include_folders.is_empty() {
        clauses.push("i.id NOT IN (SELECT mp.page_item_id FROM manga_pages mp)".into());
    }
    for t in &q.include_tags {
        let tid: Option<i64> = conn
            .query_row("SELECT id FROM tags WHERE name = ?1", [t], |r| r.get(0))
            .optional()?;
        match tid {
            Some(id) => {
                clauses.push("i.id IN (SELECT it.item_id FROM item_tags it WHERE it.tag_id = ?)".into());
                binds.push(Box::new(id));
            }
            None => return Ok(None),
        }
    }
    for t in &q.exclude_tags {
        let tid: Option<i64> = conn
            .query_row("SELECT id FROM tags WHERE name = ?1", [t], |r| r.get(0))
            .optional()?;
        if let Some(id) = tid {
            clauses.push("i.id NOT IN (SELECT it.item_id FROM item_tags it WHERE it.tag_id = ?)".into());
            binds.push(Box::new(id));
        }
    }
    for f in &q.include_folders {
        let fid: Option<i64> = conn
            .query_row("SELECT id FROM folders WHERE lower(name) = ?1", [f], |r| r.get(0))
            .optional()?;
        match fid {
            Some(id) => {
                clauses.push("i.id IN (SELECT fi.item_id FROM folder_items fi WHERE fi.folder_id = ?)".into());
                binds.push(Box::new(id));
            }
            None => return Ok(None),
        }
    }
    for f in &q.exclude_folders {
        let fid: Option<i64> = conn
            .query_row("SELECT id FROM folders WHERE lower(name) = ?1", [f], |r| r.get(0))
            .optional()?;
        if let Some(id) = fid {
            clauses.push("i.id NOT IN (SELECT fi.item_id FROM folder_items fi WHERE fi.folder_id = ?)".into());
            binds.push(Box::new(id));
        }
    }
    Ok(Some((clauses.join(" AND "), binds)))
}

fn build_where_clause(q: &ParsedQuery) -> (String, Vec<Box<dyn ToSql>>) {
    let mut clauses: Vec<String> = vec!["1=1".into()];
    let mut binds: Vec<Box<dyn ToSql>> = Vec::new();

    if let Some(ref r) = q.rating {
        clauses.push("i.rating = ?".into());
        binds.push(Box::new(r.clone()));
    }
    if let Some(ref m) = q.media {
        clauses.push("i.media = ?".into());
        binds.push(Box::new(m.clone()));
    }
    if let Some(ref k) = q.kind {
        if k == "page" {
            clauses.push("i.id IN (SELECT mp.page_item_id FROM manga_pages mp)".into());
        } else {
            clauses.push("i.kind = ?".into());
            binds.push(Box::new(k.clone()));
        }
    }
    // Collapsed by default: hide individual manga pages in the main library grid unless
    // explicitly browsing pages (`type:page` / `show:pages`) or viewing a folder (e.g. `folder:Favourites`).
    if !q.show_pages && q.kind.as_deref() != Some("page") && q.include_folders.is_empty() {
        clauses.push("i.id NOT IN (SELECT mp.page_item_id FROM manga_pages mp)".into());
    }
    for t in &q.include_tags {
        clauses.push(
            "i.id IN (SELECT it.item_id FROM item_tags it WHERE it.tag_id = (SELECT id FROM tags WHERE name = ?))".into(),
        );
        binds.push(Box::new(t.clone()));
    }
    for t in &q.exclude_tags {
        clauses.push(
            "i.id NOT IN (SELECT it.item_id FROM item_tags it WHERE it.tag_id = (SELECT id FROM tags WHERE name = ?))".into(),
        );
        binds.push(Box::new(t.clone()));
    }
    for f in &q.include_folders {
        clauses.push(
            "EXISTS(SELECT 1 FROM folder_items fi JOIN folders fl ON fl.id = fi.folder_id WHERE fi.item_id = i.id AND lower(fl.name) = ?)".into(),
        );
        binds.push(Box::new(f.clone()));
    }
    for f in &q.exclude_folders {
        clauses.push(
            "NOT EXISTS(SELECT 1 FROM folder_items fi JOIN folders fl ON fl.id = fi.folder_id WHERE fi.item_id = i.id AND lower(fl.name) = ?)".into(),
        );
        binds.push(Box::new(f.clone()));
    }
    (clauses.join(" AND "), binds)
}

fn numbered_collision(path: &str, n: u32) -> String {
    match path.rsplit_once('/') {
        Some((dir, name)) => {
            let (stem, ext) = split_stem_ext(name);
            format!("{dir}/{stem} ({n}){ext}")
        }
        None => {
            let (stem, ext) = split_stem_ext(path);
            format!("{stem} ({n}){ext}")
        }
    }
}

fn split_stem_ext(name: &str) -> (&str, &str) {
    if let Some(dot) = name.rfind('.') {
        if dot > 0 {
            return (&name[..dot], &name[dot..]);
        }
    }
    (name, "")
}

/// Decodes IEEE-754 little-endian float16 bytes to `Vec<f32>`.
fn decode_f16_le(bytes: &[u8]) -> Vec<f32> {
    bytes
        .chunks_exact(2)
        .map(|c| f16_to_f32(u16::from_le_bytes([c[0], c[1]])))
        .collect()
}

fn f16_to_f32(bits: u16) -> f32 {
    let sign = ((bits >> 15) as u32) << 31;
    let exp = ((bits >> 10) & 0x1F) as u32;
    let frac = (bits & 0x03FF) as u32;
    let f32_bits = if exp == 0 {
        if frac == 0 {
            sign
        } else {
            let mut e = -14i32;
            let mut f = frac;
            while (f & 0x0400) == 0 {
                f <<= 1;
                e -= 1;
            }
            f &= 0x03FF;
            sign | (((e + 127) as u32) << 23) | (f << 13)
        }
    } else if exp == 31 {
        sign | 0x7F80_0000 | (frac << 13)
    } else {
        sign | ((exp + 112) << 23) | (frac << 13)
    };
    f32::from_bits(f32_bits)
}

#[derive(Debug, Clone)]
struct FeedLocalItem {
    id: i64,
    width: i64,
    height: i64,
    size: i64,
    path: String,
    sha256: String,
    ar: f64,
}

/// Fast in-memory snapshot for matching an entire page of feed posts against the library in ~1 ms.
pub struct FeedMatchIndex {
    items: Vec<FeedLocalItem>,
    by_md5: HashMap<String, usize>,
    by_sha512: HashMap<String, usize>,
    by_site_post: HashMap<(String, String), usize>,
    tag_to_items: HashMap<String, Vec<usize>>,
}

impl FeedMatchIndex {
    #[allow(clippy::too_many_arguments)]
    pub fn match_post(
        &self,
        md5: Option<&str>,
        sha512: Option<&str>,
        site_pairs: &[(String, String)],
        feed_width: u32,
        feed_height: u32,
        feed_size: u64,
        feed_ext: &str,
        feed_tags: &[String],
        strong_tags: &[String],
    ) -> Option<FeedLibraryMatch> {
        let is_lossless_ext = |ext: &str| {
            matches!(
                ext.trim_start_matches('.').to_ascii_lowercase().as_str(),
                "png" | "bmp" | "tif" | "tiff"
            )
        };
        let is_lossless_path = |p: &str| {
            p.rsplit_once('.')
                .map(|(_, e)| is_lossless_ext(e))
                .unwrap_or(false)
        };
        let feed_px = (feed_width as i64).saturating_mul(feed_height as i64);
        let feed_sz = feed_size as i64;
        let feed_lossless = is_lossless_ext(feed_ext);

        let is_feed_higher_quality = |it: &FeedLocalItem| -> bool {
            let local_px = it.width.saturating_mul(it.height);
            if feed_px > 0 && local_px > 0 {
                if feed_px > local_px.saturating_mul(115) / 100 {
                    return true;
                }
                if feed_px >= local_px {
                    if feed_lossless && !is_lossless_path(&it.path) {
                        return true;
                    }
                    if feed_sz > 0 && it.size > 0 && feed_sz > it.size.saturating_mul(125) / 100 {
                        return true;
                    }
                }
            }
            false
        };

        let make_match = |it: &FeedLocalItem, status: &str, reason: String| FeedLibraryMatch {
            status: status.into(),
            item_id: it.id,
            local_width: it.width,
            local_height: it.height,
            local_size: it.size,
            local_path: it.path.clone(),
            local_sha256: it.sha256.clone(),
            reason,
        };

        // Tier 1: O(1) exact hash match
        if let Some(m) = md5.filter(|s| !s.is_empty()) {
            if let Some(&idx) = self.by_md5.get(&m.to_ascii_lowercase()) {
                return Some(make_match(
                    &self.items[idx],
                    "exact",
                    "Exact match already in your library".into(),
                ));
            }
        }
        if let Some(s) = sha512.filter(|s| !s.is_empty()) {
            if let Some(&idx) = self.by_sha512.get(&s.to_ascii_lowercase()) {
                return Some(make_match(
                    &self.items[idx],
                    "exact",
                    "Exact match already in your library".into(),
                ));
            }
        }

        // Tier 2: O(1) same (site, post_id) -> quality upgrade or exact
        for (site, post_id) in site_pairs {
            if site.is_empty() || post_id.is_empty() {
                continue;
            }
            if let Some(&idx) = self
                .by_site_post
                .get(&(site.to_ascii_lowercase(), post_id.clone()))
            {
                let it = &self.items[idx];
                let hq = is_feed_higher_quality(it);
                return Some(make_match(
                    it,
                    if hq { "upgrade" } else { "exact" },
                    if hq {
                        format!(
                            "Higher quality available ({feed_width}×{feed_height} vs your {}×{})",
                            it.width, it.height
                        )
                    } else {
                        "Already saved from this post".into()
                    },
                ));
            }
        }

        // Tier 3: O(matched postings) inverted-tag + aspect-ratio cross-site candidate check
        if feed_width > 0 && feed_height > 0 && (!feed_tags.is_empty() || !strong_tags.is_empty()) {
            const STOP_TAGS: &[&str] = &[
                "1girl", "1boy", "solo", "no_humans", "highres", "absurdres", "scenery", "sky",
                "outdoors", "day", "night", "simple_background", "white_background",
                "looking_at_viewer", "smile", "open_mouth", "long_hair", "short_hair", "blush",
                "blue_sky", "cloud", "clouds", "tree", "water", "grass", "still_life", "monochrome",
            ];
            let feed_ar = (feed_width as f64) / (feed_height as f64);
            let ar_min = feed_ar * 0.96;
            let ar_max = feed_ar * 1.04;

            let mut seen_tags: std::collections::HashSet<String> = std::collections::HashSet::new();
            let mut counts: HashMap<usize, (u32, bool)> = HashMap::new();
            let mut used_tags = 0usize;

            for t in strong_tags {
                let n = t.trim().to_ascii_lowercase().replace(' ', "_");
                if n.len() >= 2 && seen_tags.insert(n.clone()) {
                    if let Some(list) = self.tag_to_items.get(&n) {
                        for &idx in list {
                            let ar = self.items[idx].ar;
                            if ar >= ar_min && ar <= ar_max {
                                let entry = counts.entry(idx).or_insert((0, false));
                                entry.0 += 1;
                                entry.1 = true;
                            }
                        }
                    }
                    used_tags += 1;
                }
            }
            for t in feed_tags {
                if used_tags >= 24 {
                    break;
                }
                let n = t.trim().to_ascii_lowercase().replace(' ', "_");
                if n.len() >= 2 && !STOP_TAGS.contains(&n.as_str()) && seen_tags.insert(n.clone()) {
                    if let Some(list) = self.tag_to_items.get(&n) {
                        for &idx in list {
                            let ar = self.items[idx].ar;
                            if ar >= ar_min && ar <= ar_max {
                                let entry = counts.entry(idx).or_insert((0, false));
                                entry.0 += 1;
                            }
                        }
                    }
                    used_tags += 1;
                }
            }

            let mut best: Option<(usize, u32)> = None;
            for (idx, (shared_cnt, has_strong)) in counts {
                if shared_cnt < 3 {
                    continue;
                }
                let it = &self.items[idx];
                let exact_dims = it.width == feed_width as i64 && it.height == feed_height as i64;
                let confident =
                    shared_cnt >= 4 || (has_strong && shared_cnt >= 3) || (exact_dims && shared_cnt >= 3);
                if confident && best.map(|(_, b)| shared_cnt > b).unwrap_or(true) {
                    best = Some((idx, shared_cnt));
                }
            }
            if let Some((idx, shared_cnt)) = best {
                let it = &self.items[idx];
                let hq = is_feed_higher_quality(it);
                let reason = if hq {
                    format!(
                        "Possible higher-quality match ({feed_width}×{feed_height} vs {}×{} · {shared_cnt} shared tags)",
                        it.width, it.height
                    )
                } else {
                    format!(
                        "Possible duplicate in library ({shared_cnt} shared tags — click to compare)"
                    )
                };
                return Some(make_match(it, "check", reason));
            }
        }

        None
    }
}
