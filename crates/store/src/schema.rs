use rusqlite::Connection;

pub const SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS items (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    sha256 TEXT UNIQUE NOT NULL,
    path TEXT NOT NULL,
    kind TEXT NOT NULL,
    media TEXT NOT NULL DEFAULT '2d',
    rating TEXT NOT NULL DEFAULT 'general',
    width INTEGER NOT NULL DEFAULT 0,
    height INTEGER NOT NULL DEFAULT 0,
    duration REAL NOT NULL DEFAULT 0.0,
    size INTEGER NOT NULL DEFAULT 0,
    mtime REAL NOT NULL DEFAULT 0.0,
    added_at INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS idx_items_added ON items(added_at DESC, id DESC);
CREATE INDEX IF NOT EXISTS idx_items_kind_media_rating ON items(kind, media, rating);
CREATE INDEX IF NOT EXISTS idx_items_path ON items(path);

CREATE TABLE IF NOT EXISTS tags (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    name TEXT UNIQUE NOT NULL,
    category TEXT NOT NULL DEFAULT 'general',
    count INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS idx_tags_count ON tags(count DESC, name ASC);

CREATE TABLE IF NOT EXISTS item_tags (
    item_id INTEGER NOT NULL,
    tag_id INTEGER NOT NULL,
    score REAL NOT NULL DEFAULT 1.0,
    source TEXT NOT NULL DEFAULT 'wd',
    PRIMARY KEY (item_id, tag_id),
    FOREIGN KEY (item_id) REFERENCES items(id) ON DELETE CASCADE,
    FOREIGN KEY (tag_id) REFERENCES tags(id) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS idx_item_tags_tag ON item_tags(tag_id, item_id);
CREATE INDEX IF NOT EXISTS idx_item_tags_item_score ON item_tags(item_id, score DESC);

CREATE TABLE IF NOT EXISTS frames (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    item_id INTEGER NOT NULL,
    frame_idx INTEGER NOT NULL,
    t REAL NOT NULL,
    UNIQUE(item_id, frame_idx),
    FOREIGN KEY (item_id) REFERENCES items(id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS frame_tags (
    frame_id INTEGER NOT NULL,
    tag_id INTEGER NOT NULL,
    score REAL NOT NULL,
    PRIMARY KEY (frame_id, tag_id),
    FOREIGN KEY (frame_id) REFERENCES frames(id) ON DELETE CASCADE,
    FOREIGN KEY (tag_id) REFERENCES tags(id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS timelines (
    item_id INTEGER PRIMARY KEY,
    fps REAL NOT NULL,
    frame_count INTEGER NOT NULL,
    FOREIGN KEY (item_id) REFERENCES items(id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS curves (
    item_id INTEGER PRIMARY KEY,
    sample_dt REAL NOT NULL,
    data BLOB NOT NULL,
    FOREIGN KEY (item_id) REFERENCES items(id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS bookmarks (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    item_id INTEGER NOT NULL,
    t REAL NOT NULL,
    label TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    auto INTEGER NOT NULL DEFAULT 0,
    FOREIGN KEY (item_id) REFERENCES items(id) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS idx_bookmarks_item ON bookmarks(item_id, t);

CREATE TABLE IF NOT EXISTS bookmark_gone (
    item_id INTEGER NOT NULL,
    t REAL NOT NULL,
    PRIMARY KEY (item_id, t),
    FOREIGN KEY (item_id) REFERENCES items(id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS loops (
    item_id INTEGER PRIMARY KEY,
    a REAL NOT NULL,
    b REAL NOT NULL,
    FOREIGN KEY (item_id) REFERENCES items(id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS votes (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    item_id INTEGER NOT NULL,
    view TEXT UNIQUE NOT NULL,
    value INTEGER NOT NULL DEFAULT 1,
    query TEXT NOT NULL DEFAULT '',
    at INTEGER NOT NULL,
    FOREIGN KEY (item_id) REFERENCES items(id) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS idx_votes_item ON votes(item_id);
CREATE INDEX IF NOT EXISTS idx_votes_item_val ON votes(item_id, value);

CREATE TABLE IF NOT EXISTS emphasis (
    item_id INTEGER NOT NULL,
    tag_id INTEGER NOT NULL,
    level INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (item_id, tag_id),
    FOREIGN KEY (item_id) REFERENCES items(id) ON DELETE CASCADE,
    FOREIGN KEY (tag_id) REFERENCES tags(id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS rotation (
    item_id INTEGER PRIMARY KEY,
    deg INTEGER NOT NULL DEFAULT 0,
    FOREIGN KEY (item_id) REFERENCES items(id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS tag_removed (
    item_id INTEGER NOT NULL,
    tag_name TEXT NOT NULL,
    PRIMARY KEY (item_id, tag_name),
    FOREIGN KEY (item_id) REFERENCES items(id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS folders (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    name TEXT UNIQUE NOT NULL,
    rule TEXT NOT NULL DEFAULT '',
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_folders_name_lower ON folders(lower(name));

CREATE TABLE IF NOT EXISTS folder_items (
    folder_id INTEGER NOT NULL,
    item_id INTEGER NOT NULL,
    added_at INTEGER NOT NULL,
    how TEXT NOT NULL DEFAULT 'manual',
    PRIMARY KEY (folder_id, item_id),
    FOREIGN KEY (folder_id) REFERENCES folders(id) ON DELETE CASCADE,
    FOREIGN KEY (item_id) REFERENCES items(id) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS idx_folder_items_item ON folder_items(item_id);
CREATE INDEX IF NOT EXISTS idx_folder_items_folder_added ON folder_items(folder_id, added_at DESC, item_id DESC);

CREATE TABLE IF NOT EXISTS folder_removed (
    folder_id INTEGER NOT NULL,
    item_id INTEGER NOT NULL,
    PRIMARY KEY (folder_id, item_id),
    FOREIGN KEY (folder_id) REFERENCES folders(id) ON DELETE CASCADE,
    FOREIGN KEY (item_id) REFERENCES items(id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS unreadable (
    path TEXT PRIMARY KEY,
    size INTEGER NOT NULL,
    mtime REAL NOT NULL,
    error TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS meta (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS site_posts (
    sha256 TEXT NOT NULL,
    site TEXT NOT NULL,
    post TEXT NOT NULL,
    rating TEXT NOT NULL DEFAULT '',
    at INTEGER NOT NULL,
    PRIMARY KEY (sha256, site, post)
);
CREATE INDEX IF NOT EXISTS idx_site_posts_site_post ON site_posts(lower(site), post);

CREATE TABLE IF NOT EXISTS item_pages (
    sha256 TEXT NOT NULL,
    page TEXT NOT NULL,
    file TEXT NOT NULL,
    at INTEGER NOT NULL,
    PRIMARY KEY (sha256, page, file)
);

CREATE TABLE IF NOT EXISTS item_md5 (
    sha256 TEXT PRIMARY KEY,
    md5 TEXT NOT NULL,
    sha512 TEXT NOT NULL DEFAULT ''
);
CREATE INDEX IF NOT EXISTS idx_item_md5_md5 ON item_md5(md5);
CREATE INDEX IF NOT EXISTS idx_item_md5_sha512 ON item_md5(sha512);

CREATE TABLE IF NOT EXISTS feeds (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    name TEXT NOT NULL,
    pos INTEGER NOT NULL,
    sfw INTEGER NOT NULL DEFAULT 1,
    sources TEXT NOT NULL DEFAULT '[]',
    query TEXT NOT NULL DEFAULT '',
    at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS site_accounts (
    site TEXT PRIMARY KEY,
    user TEXT NOT NULL,
    key TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS phash (
    item_id INTEGER PRIMARY KEY,
    hash INTEGER NOT NULL,
    width INTEGER NOT NULL,
    height INTEGER NOT NULL,
    lossless INTEGER NOT NULL DEFAULT 0,
    size INTEGER NOT NULL DEFAULT 0,
    FOREIGN KEY (item_id) REFERENCES items(id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS vhash (
    item_id INTEGER NOT NULL,
    idx INTEGER NOT NULL,
    t REAL NOT NULL,
    hash INTEGER NOT NULL,
    PRIMARY KEY (item_id, idx),
    FOREIGN KEY (item_id) REFERENCES items(id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS vdense (
    item_id INTEGER NOT NULL,
    idx INTEGER NOT NULL,
    t REAL NOT NULL,
    hash INTEGER NOT NULL,
    PRIMARY KEY (item_id, idx),
    FOREIGN KEY (item_id) REFERENCES items(id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS similar (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    a_id INTEGER NOT NULL,
    b_id INTEGER NOT NULL,
    kind TEXT NOT NULL,
    distance REAL NOT NULL,
    status TEXT NOT NULL DEFAULT 'open',
    created_at INTEGER NOT NULL,
    UNIQUE (a_id, b_id, kind),
    FOREIGN KEY (a_id) REFERENCES items(id) ON DELETE CASCADE,
    FOREIGN KEY (b_id) REFERENCES items(id) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS idx_similar_status_dist ON similar(status, distance, id);
CREATE INDEX IF NOT EXISTS idx_similar_b ON similar(b_id, status);

CREATE TABLE IF NOT EXISTS similar_extra (
    similar_id INTEGER PRIMARY KEY,
    info TEXT NOT NULL,
    FOREIGN KEY (similar_id) REFERENCES similar(id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS set_aside (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    kept_item_id INTEGER NOT NULL,
    orig_path TEXT NOT NULL,
    aside_path TEXT NOT NULL,
    sha256 TEXT NOT NULL,
    reason TEXT NOT NULL DEFAULT 'auto_dupe',
    at INTEGER NOT NULL,
    FOREIGN KEY (kept_item_id) REFERENCES items(id) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS idx_set_aside_kept ON set_aside(kept_item_id);

CREATE TABLE IF NOT EXISTS restored_dupes (
    sha_a TEXT NOT NULL,
    sha_b TEXT NOT NULL,
    PRIMARY KEY (sha_a, sha_b)
);

CREATE TABLE IF NOT EXISTS emb (
    item_id INTEGER PRIMARY KEY,
    vec BLOB NOT NULL,
    FOREIGN KEY (item_id) REFERENCES items(id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS manga_meta (
    series_id INTEGER PRIMARY KEY,
    title TEXT NOT NULL,
    last_page INTEGER NOT NULL DEFAULT 0,
    read_mode TEXT NOT NULL DEFAULT 'single',
    read_dir TEXT NOT NULL DEFAULT 'rtl',
    cover_offset INTEGER NOT NULL DEFAULT 1,
    cover_item_id INTEGER,
    FOREIGN KEY (series_id) REFERENCES items(id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS manga_pages (
    series_id INTEGER NOT NULL,
    page_item_id INTEGER NOT NULL,
    page_order INTEGER NOT NULL,
    chapter TEXT NOT NULL DEFAULT '',
    PRIMARY KEY (series_id, page_item_id),
    FOREIGN KEY (series_id) REFERENCES items(id) ON DELETE CASCADE,
    FOREIGN KEY (page_item_id) REFERENCES items(id) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS idx_manga_pages_order ON manga_pages(series_id, page_order);
CREATE INDEX IF NOT EXISTS idx_manga_pages_item ON manga_pages(page_item_id);
"#;

pub fn init_connection(conn: &Connection) -> rusqlite::Result<()> {
    conn.pragma_update(None, "temp_store", "MEMORY")?;
    conn.pragma_update(None, "cache_size", -65536i64)?; // 64 MiB page cache (keeps 10k-item DB hot in RAM)
    conn.pragma_update(None, "busy_timeout", 10_000)?;
    conn.pragma_update(None, "foreign_keys", "ON")?;
    conn.pragma_update(None, "synchronous", "NORMAL")?;

    // Only switch journal_mode if not already WAL (avoids dirtying DB header on read-only opens)
    let cur_mode: String = conn
        .query_row("PRAGMA journal_mode", [], |r| r.get(0))
        .unwrap_or_default();
    if !cur_mode.eq_ignore_ascii_case("wal") {
        let _ = conn.pragma_update(None, "journal_mode", "WAL");
    }

    // Fast-path: skip running DDL batch when latest schema & performance indexes already exist
    let schema_ready: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE name IN ('restored_dupes', 'idx_item_tags_item_score', 'idx_folder_items_folder_added', 'idx_folders_name_lower', 'manga_meta', 'manga_pages', 'idx_site_posts_site_post', 'idx_similar_b', 'idx_set_aside_kept')",
            [],
            |r| r.get(0),
        )
        .unwrap_or(0);
    if schema_ready < 9 {
        conn.execute_batch(SCHEMA_SQL)?;
    }
    ensure_favourites(conn)?;
    Ok(())
}

pub fn ensure_favourites(conn: &Connection) -> rusqlite::Result<i64> {
    if let Ok(id) = conn.query_row(
        "SELECT id FROM folders WHERE lower(name) = 'favourites'",
        [],
        |r| r.get::<_, i64>(0),
    ) {
        return Ok(id);
    }
    conn.execute(
        "INSERT OR IGNORE INTO folders (name, rule, created_at) VALUES ('Favourites', '', strftime('%s','now'))",
        [],
    )?;
    conn.query_row(
        "SELECT id FROM folders WHERE lower(name) = 'favourites'",
        [],
        |r| r.get(0),
    )
}
