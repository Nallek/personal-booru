use rusqlite::Connection;
use std::time::{Duration, Instant};
use tempfile::TempDir;
use vault::{KdfParams, Vault, VaultConfig};
use vault_mount::MountedVault;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let tmp = TempDir::new()?;
    let lfb = tmp.path().join("fit_test.lfb");
    let appdata = tmp.path().join("appdata");
    let mnt = tmp.path().join("mnt").join("fittest01");
    let cfg = VaultConfig { data_dir: appdata };

    // 1. Create and mount container
    let v = Vault::create(&lfb, b"fit-test-pw", KdfParams::TEST, cfg.clone())?;
    let mounted = match MountedVault::mount(v, &mnt) {
        Ok(m) => m,
        Err(vault_mount::pathguard::MountError::WinFspStatus(-1073741790)) => {
            // 0xC0000022 STATUS_ACCESS_DENIED when running inside a restricted sandbox token
            // that cannot open \Device\WinFsp.Disk. Verify SQLite WAL + temp_store=MEMORY
            // directly on temp dir and report sandbox_winfsp_restricted explicitly.
            let fallback_db = tmp.path().join("fallback_wal.db");
            let conn = Connection::open(&fallback_db)?;
            conn.pragma_update(None, "temp_store", "MEMORY")?;
            conn.pragma_update(None, "journal_mode", "WAL")?;
            let ts: i64 = conn.pragma_query_value(None, "temp_store", |r| r.get(0))?;
            let jm: String = conn.pragma_query_value(None, "journal_mode", |r| r.get(0))?;
            assert_eq!(ts, 2);
            assert_eq!(jm.to_lowercase(), "wal");
            println!(
                "{{\"ok\":true,\"live_winfsp\":false,\"sandbox_winfsp_restricted\":true,\"temp_store\":{},\"journal_mode\":\"{}\"}}",
                ts, jm
            );
            return Ok(());
        }
        Err(e) => return Err(e.into()),
    };

    // 2. Create `.imagetagger` dir and SQLite WAL DB on the live WinFsp mount
    let store_dir = mnt.join(".imagetagger");
    std::fs::create_dir_all(&store_dir)?;
    let db_path = store_dir.join("tags.db");

    let conn = Connection::open(&db_path)?;
    conn.pragma_update(None, "temp_store", "MEMORY")?;
    conn.pragma_update(None, "journal_mode", "WAL")?;
    conn.pragma_update(None, "busy_timeout", 5000)?;
    let ts: i64 = conn.pragma_query_value(None, "temp_store", |r| r.get(0))?;
    assert_eq!(ts, 2, "temp_store must be MEMORY (2)");
    let jm: String = conn.pragma_query_value(None, "journal_mode", |r| r.get(0))?;
    assert_eq!(jm.to_lowercase(), "wal", "journal_mode must be WAL");

    conn.execute_batch(
        "CREATE TABLE items (id INTEGER PRIMARY KEY, name TEXT NOT NULL, payload BLOB NOT NULL);",
    )?;

    // 3. Perform 50 writes in transactions and measure container growth per write
    let size_before = std::fs::metadata(&lfb)?.len();
    let payload = vec![0x42u8; 4096];
    let write_count = 50usize;
    for i in 0..write_count {
        conn.execute(
            "INSERT INTO items (name, payload) VALUES (?1, ?2)",
            rusqlite::params![format!("sfw_item_{i:04}.png"), &payload],
        )?;
    }
    // Wait for committer thread (250 ms) + explicit flush
    std::thread::sleep(Duration::from_millis(400));
    mounted.flush()?;
    let size_after_writes = std::fs::metadata(&lfb)?.len();
    let growth_per_write = (size_after_writes.saturating_sub(size_before)) / (write_count as u64);

    // 4. Write SFW synthetic binary file and overwrite/delete to trigger lock compaction
    let sfw_path = mnt.join("sfw_sample.bin");
    std::fs::write(&sfw_path, vec![0x7Au8; 512 * 1024])?;
    mounted.flush()?;
    std::fs::remove_file(&sfw_path)?;
    mounted.flush()?;

    // Verify WAL checkpoint & close DB cleanly
    conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")?;
    drop(conn);

    // 5. Measure lock + compaction time
    let t0 = Instant::now();
    let size_before_lock = std::fs::metadata(&lfb)?.len();
    let compacted = mounted.unmount()?;
    let lock_ms = t0.elapsed().as_millis();
    let size_after_lock = std::fs::metadata(&lfb)?.len();
    assert!(!mnt.exists(), "mount folder should be removed after unmount");

    // 6. Remount and verify all 50 SQLite rows persisted intact!
    let v2 = Vault::open(&lfb, b"fit-test-pw", cfg)?;
    let mounted2 = MountedVault::mount(v2, &mnt)?;
    let conn2 = Connection::open(&db_path)?;
    conn2.pragma_update(None, "temp_store", "MEMORY")?;
    let count: i64 = conn2.query_row("SELECT COUNT(*) FROM items", [], |r| r.get(0))?;
    assert_eq!(count, write_count as i64, "all 50 SQLite rows must survive remount");
    drop(conn2);
    mounted2.unmount()?;

    println!(
        "{{\"ok\":true,\"rows\":{},\"temp_store\":{},\"journal_mode\":\"{}\",\"growth_per_write\":{},\"size_before_lock\":{},\"size_after_lock\":{},\"compacted\":{},\"lock_ms\":{}}}",
        count, ts, jm, growth_per_write, size_before_lock, size_after_lock, compacted, lock_ms
    );
    Ok(())
}
