use std::path::{Path, PathBuf};
use std::time::{Instant, UNIX_EPOCH};
use vault::{KdfParams, Vault, VaultConfig};

fn walk_dir(root: &Path, cur: &Path, out: &mut Vec<(String, PathBuf, u64)>) {
    let mut entries: Vec<_> = std::fs::read_dir(cur)
        .expect("read_dir")
        .filter_map(|e| e.ok())
        .collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let p = entry.path();
        let meta = entry.metadata().expect("metadata");
        if meta.is_dir() {
            walk_dir(root, &p, out);
        } else if meta.is_file() {
            let rel = p
                .strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            let mtime_ms = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0);
            out.push((rel, p, mtime_ms));
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 4 {
        eprintln!("Usage: pack_dir_to_lfb <staging_dir> <out_lfb> <password>");
        std::process::exit(2);
    }
    let stage = PathBuf::from(&args[1]);
    let out_lfb = PathBuf::from(&args[2]);
    let password = args[3].as_bytes();

    let t0 = Instant::now();
    if out_lfb.exists() {
        std::fs::remove_file(&out_lfb).expect("remove existing lfb");
    }

    let mut files = Vec::new();
    walk_dir(&stage, &stage, &mut files);
    println!(
        "Discovered {} files in {:.2}s",
        files.len(),
        t0.elapsed().as_secs_f64()
    );

    let mut v = Vault::create(&out_lfb, password, KdfParams::default(), VaultConfig::default())
        .expect("Vault::create");

    // Pack in chunks of 4,000 files per transaction (keeps RAM low & finishes in ~4s)
    const BATCH: usize = 4000;
    let mut packed = 0usize;
    for chunk in files.chunks(BATCH) {
        let loaded: Vec<(String, Vec<u8>, Option<u64>)> = chunk
            .iter()
            .map(|(rel, p, mt)| (rel.clone(), std::fs::read(p).expect("read"), Some(*mt)))
            .collect();
        let refs: Vec<(&str, &[u8], Option<u64>)> = loaded
            .iter()
            .map(|(r, b, mt)| (r.as_str(), b.as_slice(), *mt))
            .collect();
        v.write_files_batch(&refs, false)
            .expect("write_files_batch");
        packed += refs.len();
        println!(
            "Packed {}/{} files ({:.2}s)",
            packed,
            files.len(),
            t0.elapsed().as_secs_f64()
        );
    }

    let _ = v.lock().expect("vault.lock");
    let sz = std::fs::metadata(&out_lfb).unwrap().len();
    println!(
        "DONE: {} -> {:.1} MiB in {:.2}s",
        out_lfb.display(),
        sz as f64 / (1024.0 * 1024.0),
        t0.elapsed().as_secs_f64()
    );
}
