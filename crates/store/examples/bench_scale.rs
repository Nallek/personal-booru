use rusqlite::params;
use std::time::Instant;
use store::Store;
use tempfile::TempDir;

fn bench_n(n: usize) -> serde_json::Value {
    let tmp = TempDir::new().unwrap();
    let db_path = tmp.path().join("tags.db");
    let st = Store::open(&db_path).unwrap();

    let t_ins = Instant::now();
    let conn = st.conn();
    conn.execute_batch("BEGIN TRANSACTION;").unwrap();

    let tag_names: Vec<String> = (0..120).map(|i| format!("sfw_tag_{i:03}")).collect();
    for (idx, t) in tag_names.iter().enumerate() {
        let cat = if idx % 10 == 0 { "character" } else { "general" };
        conn.execute(
            "INSERT INTO tags (name, category, count) VALUES (?1, ?2, 0)",
            params![t, cat],
        )
        .unwrap();
    }

    let ratings = ["general", "sensitive", "questionable", "explicit"];
    let medias = ["2d", "photo", "3d"];
    let kinds = ["image", "image", "image", "video"];

    for i in 0..n {
        let sha = format!("{i:064x}");
        let path = format!("sfw/dir_{}/item_{i:06}.jpg", i % 50);
        let kind = kinds[i % kinds.len()];
        let media = medias[i % medias.len()];
        let rating = ratings[i % ratings.len()];
        conn.execute(
            "INSERT INTO items (sha256, path, kind, media, rating, width, height, duration, size, mtime, added_at)
             VALUES (?1, ?2, ?3, ?4, ?5, 1024, 768, 0.0, 65536, 1700000000.0, ?6)",
            params![sha, path, kind, media, rating, 1_700_000_000i64 + (i as i64)],
        )
        .unwrap();
        let item_id = conn.last_insert_rowid();
        for k in 0..5 {
            let tid = ((i * 7 + k * 13) % tag_names.len()) as i64 + 1;
            conn.execute(
                "INSERT OR IGNORE INTO item_tags (item_id, tag_id, score, source) VALUES (?1, ?2, 0.91, 'wd')",
                params![item_id, tid],
            )
            .unwrap();
        }
    }
    conn.execute_batch("COMMIT;").unwrap();
    st.recompute_all_tag_counts().unwrap();
    let insert_ms = t_ins.elapsed().as_millis();

    let t_q1 = Instant::now();
    let r1 = st.search("", 0, None).unwrap();
    let q_all_ms = t_q1.elapsed().as_millis();

    let t_q2 = Instant::now();
    let r2 = st
        .search("sfw_tag_007 -sfw_tag_013 rating:g media:2d type:image", 0, None)
        .unwrap();
    let q_filtered_ms = t_q2.elapsed().as_millis();

    let t_q3 = Instant::now();
    let r3 = st.search("sfw_tag_001 order:likes", 0, None).unwrap();
    let q_likes_ms = t_q3.elapsed().as_millis();

    let db_bytes = std::fs::metadata(&db_path).map(|m| m.len()).unwrap_or(0);

    serde_json::json!({
        "n": n,
        "insert_ms": insert_ms,
        "q_all_ms": q_all_ms,
        "q_all_total": r1.total,
        "q_filtered_ms": q_filtered_ms,
        "q_filtered_total": r2.total,
        "q_likes_ms": q_likes_ms,
        "q_likes_total": r3.total,
        "db_bytes": db_bytes,
    })
}

fn main() {
    let mut results = Vec::new();
    for n in [200usize, 2_000, 10_000] {
        results.push(bench_n(n));
    }
    println!(
        "{}",
        serde_json::json!({
            "ok": true,
            "scales": results,
        })
    );
}
